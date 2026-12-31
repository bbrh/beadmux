//! Git worktrees for agent sessions (ARCHITECTURE 14, phase 2).
//!
//! A session with a worktree runs in `<worktree dir>/<session name>`. The
//! worktree directory is the setting `agent.worktree_dir`, by default
//! `.bdm/worktrees`. A relative path is relative to the git top level. The
//! worktree has the branch `bead/<bead id>`, or `bead/<bead id>-<n>` when a
//! worktree has that branch checked out already. The operator can choose
//! another branch at the start, for example `bug/abc-123`
//! ([`is_valid_branch_name`]). A chosen branch that another worktree has
//! checked out stops the start. A branch that exists and that no worktree
//! has checked out is used again. A new branch starts at the base branch of
//! the promotion of the bead ([`base_head`], ARCHITECTURE 8.25), else at
//! `HEAD` of the project root.
//!
//! When `bdm` makes the worktree directory inside the repository, it also
//! writes the file `.gitignore` (content `*`) in it, so git ignores the
//! worktrees.
//!
//! A repository can commit `.bdm` as a symbolic link, and `git worktree add`
//! follows it. So for a relative setting, each link on the way to the
//! worktree must point below the git top level and outside each `.git`
//! directory ([`CoreError::WorktreeDirLink`]). An absolute setting can be
//! outside the repository.
//!
//! `bdm` removes a worktree only on a request of the user, with `git
//! worktree remove` without `--force` ([`remove`]). It deletes a branch with
//! `git branch -d`, never `-D` ([`delete_branch`]), or with `git update-ref
//! -d` when the head of a merged pull request has the branch head in its
//! history ([`delete_merged_branch`]). One removal needs no request: a review
//! start that fails removes the worktree that it made ([`discard`]).
//!
//! [`StateCheck`] reads the git state of a worktree: the files with changes
//! that are not committed, the head commit of the branch, and the commits of
//! the branch that are not merged into the base branch. The base branch is
//! the base in the record of the session (ARCHITECTURE 8.25), else the
//! setting `agent.base_branch`, else the branch of the main worktree
//! ([`main_branch`]). A commit is merged when it is in the history of the
//! base branch, when the base branch has a commit with the same change
//! (`--cherry-pick`, for example after a rebase merge), or when it is in
//! the history of the head of a merged pull request ([`crate::merged`], for
//! example after a squash merge).
//!
//! [`base_branches`] lists the branches that a pull request can go to: the
//! base branch first, then the local branches, then the branches of
//! `origin` that git knows already (ARCHITECTURE 8.15).
//!
//! The agent can write each file in its worktree, also the `.git` file and
//! the `.git` files of submodules. A `.git` file can point to a repository
//! whose configuration runs a command, for example `core.fsmonitor`. So the
//! check never lets git read these files: it gives `--git-dir` and
//! `--work-tree` from the main repository, and `--ignore-submodules=dirty`
//! stops the `git status` in each submodule.
//!
//! All git calls use argv elements, never a shell. The file system calls
//! run on blocking threads, not on the async worker threads.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;

use crate::error::{CoreError, Result, io_err};
use crate::expected::{Permitted, check_path};
use crate::fsutil::blocking;
use crate::hidden::{is_hidden, is_line_separator};
use crate::merged::Merged;
use crate::paths::canonical_path;
use crate::project_git::GitStatus;
use crate::root_pull::RootPullState;
use crate::session::model::{BranchReview, Worktree};

/// The default of the setting `agent.worktree_dir`, relative to the git top
/// level.
pub const DEFAULT_WORKTREE_DIR: &str = ".bdm/worktrees";
/// The prefix of the branches of `bdm`.
pub const BRANCH_PREFIX: &str = "bead/";
/// The remote of the pull requests.
pub const REMOTE: &str = "origin";
/// The content of the `.gitignore` file of the worktree directory.
const GITIGNORE: &str = "*\n";
/// The time limit of one git call. `git worktree add` checks out the files
/// and runs the `post-checkout` hook, so it can take a long time.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// The time limit of one git call of a state check. The checks run again
/// after a few seconds, so a slow git must not hold them.
pub(crate) const STATE_TIMEOUT: Duration = Duration::from_secs(10);
/// The git option that stops the optional locks, so that a state check
/// never takes `index.lock` while the agent runs git.
pub(crate) const NO_OPTIONAL_LOCKS: &str = "--no-optional-locks";
/// Environment variables that point git to another repository.
pub(crate) const GIT_REPO_ENV: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
];

/// The git directories of a session that its sandbox needs
/// ([`crate::agent::sandbox`]). The paths are canonical, except the text
/// forms in `hooks` and the last component of each path in `hook_steps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDirs {
    /// The git top level of the project root.
    pub toplevel: PathBuf,
    /// The common git directory: the `.git` directory of the main worktree.
    pub common: PathBuf,
    /// The administrative directory of the worktree of the session
    /// (`<common>/worktrees/<id>`). `None` for a session without a worktree.
    pub admin: Option<PathBuf>,
    /// The hooks directories that git uses in the main worktree and in the
    /// worktree of the session: `core.hooksPath`, else `<common>/hooks`.
    /// git resolves a relative `core.hooksPath` in the top directory of each
    /// worktree. Each directory has its text form, the path of git without
    /// `.` and `..`, followed by its real path when that path is different.
    /// The real path resolves each symbolic link before the `..` after it,
    /// as the file system does.
    pub hooks: Vec<PathBuf>,
    /// The entries on the way to the hooks directories where a new or
    /// changed entry sends git to other hooks: each symbolic link, each
    /// directory that a `..` leaves, and the first entry that does not
    /// exist.
    pub hook_steps: Vec<PathBuf>,
}

/// A worktree and the directory where the agent runs in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prepared {
    pub worktree: Worktree,
    /// The project root inside the worktree.
    pub workdir: PathBuf,
    /// The worktree existed before the start.
    pub reused: bool,
}

/// The git state of the worktree of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeState {
    /// The result of the last check.
    Known(WorktreeCounts),
    /// The last check failed, for example because the worktree directory is
    /// missing. The log has the reason.
    Unknown,
}

impl WorktreeState {
    /// True when the last check found a change that is not committed, or a
    /// commit that is not in the base branch.
    pub fn has_work(&self) -> bool {
        matches!(self, Self::Known(counts) if counts.has_work())
    }
}

/// The work in a worktree that is not in the base branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeCounts {
    /// The tracked files with a change that is not committed, staged or not
    /// staged.
    pub changed_files: u32,
    /// The files that git does not track and does not ignore.
    pub untracked_files: u32,
    /// The commits of the session branch that are not merged into the base
    /// branch (see [`StateCheck::run`]).
    pub unmerged_commits: u32,
    /// The base branch, for example `main`.
    pub base: String,
    /// The head commit of the session branch. `None` when the worktree has
    /// another branch or a detached `HEAD` checked out, or before the first
    /// commit.
    pub head: Option<String>,
    /// The changed paths that the expected paths of the session do not
    /// permit, sorted ([`StateCheck::run`], ARCHITECTURE 8.26). `None`: the
    /// session has no expected paths, or the comparison failed.
    pub outside: Option<Arc<Vec<String>>>,
}

impl WorktreeCounts {
    /// The files with a change that is not committed, the untracked files
    /// included.
    pub fn uncommitted(&self) -> u32 {
        self.changed_files.saturating_add(self.untracked_files)
    }

    /// True when a file has a change that is not committed, or a commit is
    /// not in the base branch.
    pub fn has_work(&self) -> bool {
        self.uncommitted() > 0 || self.unmerged_commits > 0
    }
}

/// A branch that a pull request can go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseBranch {
    /// The branch name without `refs/heads/` or `refs/remotes/origin/`, for
    /// example `main`.
    pub name: String,
    /// The repository has the local branch `refs/heads/<name>`.
    pub local: bool,
    /// git knows the branch `refs/remotes/origin/<name>`.
    pub remote: bool,
}

/// The git state of the project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootState {
    /// The branch that the project root has checked out. `None` for a
    /// detached `HEAD`.
    pub branch: Option<String>,
    /// The files with a change that is not committed, the untracked files
    /// included.
    pub uncommitted: u32,
}

/// What the worktree directory of a session holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Existing {
    /// Nothing: the directory does not exist.
    Missing,
    /// A worktree of the repository, with its branch. `None` for a detached
    /// `HEAD`.
    Worktree(Option<String>),
    /// A directory that is not a worktree of the repository.
    Other,
}

/// One entry of `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    pub path: PathBuf,
    /// The branch without `refs/heads/`. `None` for a detached `HEAD`.
    pub branch: Option<String>,
}

/// Returns the directory of all worktrees: `setting` (the value of
/// `agent.worktree_dir`) below the git top level, or `setting` itself when
/// it is absolute.
pub fn worktrees_root(toplevel: &Path, setting: &Path) -> PathBuf {
    toplevel.join(setting)
}

/// Makes the worktree of a session in the directory `setting` (the value of
/// `agent.worktree_dir`), or uses the worktree that exists in its directory
/// already. `chosen` is the branch that the operator chose. `None` gives
/// the branch `bead/<bead id>` ([`choose_branch`]). `start` is the commit
/// of a new branch. `None` gives `HEAD` of the project root.
pub(crate) async fn prepare(
    project_root: &Path,
    setting: &Path,
    session_name: &str,
    bead_id: &str,
    chosen: Option<&str>,
    start: Option<&str>,
) -> Result<Prepared> {
    let toplevel = toplevel(project_root).await?;
    let root = worktrees_root(&toplevel, setting);
    let path = root.join(session_name);
    // An absolute directory can be outside the repository.
    if setting.is_relative() {
        let (toplevel, relative) = (toplevel.clone(), setting.join(session_name));
        blocking(move || check_links(&toplevel, &relative)).await?;
    }
    let listed = list(project_root).await?;
    let found = {
        let (path, listed) = (path.clone(), listed.clone());
        blocking(move || Ok(existing_at(&path, &listed))).await?
    };
    let reused = matches!(found, Existing::Worktree(_));
    let branch = match found {
        Existing::Missing => {
            add(
                project_root,
                &toplevel,
                &root,
                &path,
                &listed,
                SessionBranch {
                    bead_id,
                    chosen,
                    start,
                },
            )
            .await?
        }
        Existing::Worktree(Some(branch)) => {
            if let Some(chosen) = chosen.filter(|chosen| *chosen != branch) {
                let reason = format!("the worktree has the branch {branch}, not {chosen}");
                return Err(conflict(&path, &reason));
            }
            tracing::info!(path = %path.display(), branch, "use the worktree again");
            branch
        }
        Existing::Worktree(None) => {
            return Err(conflict(&path, "the worktree has no branch checked out"));
        }
        Existing::Other => {
            return Err(conflict(
                &path,
                "the directory exists, but it is not a worktree of this repository",
            ));
        }
    };
    let project_root = project_root.to_path_buf();
    let chosen = chosen.is_some();
    let made = move || workdir_in(&project_root, &toplevel, path, branch, chosen);
    let prepared = blocking(made).await?;
    Ok(Prepared { reused, ..prepared })
}

/// The branch that [`prepare`] uses for a start without a chosen branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartBranch {
    /// The branch. The repository possibly does not have it.
    pub branch: String,
    /// The worktree of an earlier start that has the branch checked out.
    pub tree: Option<PathBuf>,
}

/// Finds the branch that [`prepare`] uses for these values. The read changes
/// nothing. `None`: `prepare` refuses the directory of the session.
pub(crate) async fn start_branch(
    project_root: &Path,
    setting: &Path,
    session_name: &str,
    bead_id: &str,
) -> Result<Option<StartBranch>> {
    let toplevel = toplevel(project_root).await?;
    let path = worktrees_root(&toplevel, setting).join(session_name);
    let listed = list_for_state(project_root).await?;
    let (dir, entries) = (path.clone(), listed.clone());
    let found = blocking(move || Ok(existing_at(&dir, &entries))).await?;
    Ok(match found {
        Existing::Missing => {
            let is_used = |name: &str| listed.iter().any(|e| e.branch.as_deref() == Some(name));
            Some(StartBranch {
                branch: choose_branch(bead_id, is_used),
                tree: None,
            })
        }
        Existing::Worktree(Some(branch)) => Some(StartBranch {
            branch,
            tree: Some(path),
        }),
        Existing::Worktree(None) | Existing::Other => None,
    })
}

/// True when the worktree at `path` has no change that is not committed and no
/// untracked file. A file that git ignores does not count.
pub(crate) async fn is_clean(project_root: &Path, path: &Path) -> Result<bool> {
    let admin_dirs = admin_dirs(project_root).await?;
    let pinned = pinned_args(&admin_dirs, path).await?;
    let text = pinned_status(&pinned, path).await?;
    Ok(text
        .split('\0')
        .all(|line| line.is_empty() || line.starts_with('#')))
}

/// Moves the branch of `at` from the commit `from` to the commit `to`. The
/// caller examined that `from` has no work. With a worktree, git also changes
/// its files, and refuses to overwrite a changed file or a file that it
/// ignores. Without one, git refuses when the branch is not at `from`.
pub(crate) async fn move_branch(
    project_root: &Path,
    at: &StartBranch,
    from: &str,
    to: &str,
) -> Result<()> {
    let Some(tree) = &at.tree else {
        let name = format!("refs/heads/{}", at.branch);
        let args = ["update-ref", "-m", "bdm: start point", &name, to, from];
        git(project_root, &args.map(OsString::from)).await?;
        return Ok(());
    };
    let admin_dirs = admin_dirs(project_root).await?;
    let mut args = pinned_args(&admin_dirs, tree).await?.to_vec();
    let checkout = [
        "checkout",
        "--quiet",
        "--no-overwrite-ignore",
        "-B",
        &at.branch,
        to,
        "--",
    ];
    args.extend(checkout.map(OsString::from));
    git(tree, &args).await?;
    Ok(())
}

/// Checks the worktree `tree` of an earlier session, so that a new session
/// goes on in it. The function makes, moves and changes no worktree and no
/// branch. The directory must be a worktree of this repository, not its main
/// worktree, with the branch of `tree` checked out, and the branch must be at
/// the commit `head`. Else the result is [`CoreError::WorktreeConflict`].
pub(crate) async fn reuse(project_root: &Path, tree: &Worktree, head: &str) -> Result<Prepared> {
    let toplevel = toplevel(project_root).await?;
    let (path, branch) = (tree.path.clone(), tree.branch.clone());
    if let Ok(relative) = path.strip_prefix(&toplevel) {
        let (toplevel, relative) = (toplevel.clone(), relative.to_path_buf());
        blocking(move || check_links(&toplevel, &relative)).await?;
    }
    let listed = list(project_root).await?;
    let (found, is_main) = {
        let path = path.clone();
        blocking(move || {
            // git lists the main worktree first.
            let main = listed.first().map(|entry| canonical_path(&entry.path));
            let is_main = main == Some(canonical_path(&path));
            Ok((existing_at(&path, &listed), is_main))
        })
        .await?
    };
    let reason = match found {
        _ if is_main => "it is the main worktree of the repository".to_owned(),
        Existing::Missing => "the worktree does not exist".to_owned(),
        Existing::Other => "the directory is not a worktree of this repository".to_owned(),
        Existing::Worktree(None) => "the worktree has no branch checked out".to_owned(),
        Existing::Worktree(Some(found)) if found != branch => {
            format!("the worktree has the branch {found}, not {branch}")
        }
        Existing::Worktree(Some(_)) => match local_head(project_root, &branch).await? {
            Some(now) if now.eq_ignore_ascii_case(head) => {
                let (root, chosen) = (project_root.to_path_buf(), tree.chosen);
                let made = move || workdir_in(&root, &toplevel, path, branch, chosen);
                let prepared = blocking(made).await?;
                return Ok(Prepared {
                    reused: true,
                    ..prepared
                });
            }
            Some(now) => format!("the branch {branch} is at the commit {now}, not at {head}"),
            None => format!("the branch {branch} does not exist"),
        },
    };
    Err(conflict(&tree.path, &reason))
}

/// The head commit of the local branch `branch`.
pub(crate) async fn local_head(project_root: &Path, branch: &str) -> Result<Option<String>> {
    let found = find_branch(project_root, branch).await?;
    Ok(found.and_then(|(oid, local)| local.then_some(oid)))
}

/// Makes the detached worktree of a review session in the directory
/// `setting` (ARCHITECTURE 8.17). The worktree has the commit `head_oid`
/// of the pull request `number` checked out, without a branch. When the
/// repository does not have the commit, `git fetch` gets
/// `refs/pull/<number>/head` from [`REMOTE`] first. A directory that exists
/// already gives [`CoreError::WorktreeConflict`].
pub(crate) async fn prepare_review(
    project_root: &Path,
    setting: &Path,
    session_name: &str,
    number: u64,
    head_oid: &str,
) -> Result<Prepared> {
    if !is_commit_id(head_oid) {
        return Err(CoreError::ReviewHead {
            number,
            oid: head_oid.to_owned(),
        });
    }
    let place = detached_place(project_root, setting, session_name).await?;
    if !has_commit(project_root, head_oid).await {
        let refspec = format!("refs/pull/{number}/head");
        let args = ["fetch", "--no-tags", "--quiet", REMOTE, &refspec];
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        run_git_with(project_root, &args, GIT_TIMEOUT, NO_PROMPT).await?;
        if !has_commit(project_root, head_oid).await {
            return Err(CoreError::ReviewHead {
                number,
                oid: head_oid.to_owned(),
            });
        }
    }
    let prepared = add_detached(project_root, place, head_oid).await?;
    let path = prepared.worktree.path.display();
    tracing::info!(%path, number, head_oid, "review worktree added");
    Ok(prepared)
}

/// Makes the detached worktree of a branch review session in the directory
/// `setting` (ARCHITECTURE 8.17). The worktree has the head commit
/// `review.head_oid` of the branch checked out, without a branch. `bdm`
/// does not run `git fetch`. A commit that the repository does not have
/// gives [`CoreError::BranchHead`], and a directory that exists already
/// gives [`CoreError::WorktreeConflict`].
pub(crate) async fn prepare_branch_review(
    project_root: &Path,
    setting: &Path,
    session_name: &str,
    review: &BranchReview,
) -> Result<Prepared> {
    if !is_valid_review_branch_name(&review.branch) {
        return Err(invalid_review_branch(&review.branch));
    }
    let head_oid = review.head_oid.as_str();
    let missing = || CoreError::BranchHead {
        branch: review.branch.clone(),
        oid: head_oid.to_owned(),
    };
    if !is_commit_id(head_oid) {
        return Err(missing());
    }
    let place = detached_place(project_root, setting, session_name).await?;
    if !has_commit(project_root, head_oid).await {
        return Err(missing());
    }
    let prepared = add_detached(project_root, place, head_oid).await?;
    let (path, branch) = (prepared.worktree.path.display(), &review.branch);
    tracing::info!(%path, branch, head_oid, "branch review worktree added");
    Ok(prepared)
}

/// Makes the detached worktree of a reader session (ARCHITECTURE 8.40) at the
/// commit `head_oid`. A repository can track files of the workspace, for
/// example `.beads/issues.jsonl` with all issues. The worktree does not get
/// them, and `git status` does not show them as deleted.
pub(crate) async fn prepare_reading(
    project_root: &Path,
    setting: &Path,
    session_name: &str,
    head_oid: &str,
    workspace: &Path,
) -> Result<Prepared> {
    let place = detached_place(project_root, setting, session_name).await?;
    let hidden = canonical_path(workspace)
        .strip_prefix(canonical_path(&place.toplevel))
        .map(Path::to_path_buf);
    let prepared = add_detached(project_root, place, head_oid).await?;
    if let Ok(hidden) = hidden.as_ref()
        && let Err(err) = hide_tracked(&prepared.worktree.path, hidden).await
    {
        discard(project_root, &prepared.worktree.path).await;
        return Err(err);
    }
    Ok(prepared)
}

/// Removes the tracked directory `dir` from the worktree `tree`, and tells git
/// to ignore that.
async fn hide_tracked(tree: &Path, dir: &Path) -> Result<()> {
    let path = tree.join(dir);
    if dir.as_os_str().is_empty() || !path.exists() {
        return Ok(());
    }
    let list = ["ls-files", "-z", "--"].map(OsString::from);
    let list: Vec<OsString> = list.into_iter().chain([dir.into()]).collect();
    let files = git(tree, &list).await?;
    let files: Vec<&str> = files.split('\0').filter(|name| !name.is_empty()).collect();
    for files in files.chunks(HIDE_FILES) {
        let args = ["update-index", "--skip-worktree", "--"].map(OsString::from);
        let args: Vec<OsString> = args
            .into_iter()
            .chain(files.iter().map(OsString::from))
            .collect();
        git(tree, &args).await?;
    }
    blocking(move || std::fs::remove_dir_all(&path).map_err(io_err("delete", path))).await
}

/// The number of files in one command of [`hide_tracked`].
const HIDE_FILES: usize = 200;

/// The place of a new detached worktree.
struct DetachedPlace {
    /// The git top level of the project root.
    toplevel: PathBuf,
    /// The worktree directory of all sessions.
    root: PathBuf,
    /// The directory of the new worktree.
    path: PathBuf,
}

/// The place of the detached worktree of the session `session_name` in the
/// directory `setting`. A symbolic link on the way gives
/// [`CoreError::WorktreeDirLink`] ([`check_links`]), and a directory that
/// exists already gives [`CoreError::WorktreeConflict`].
async fn detached_place(
    project_root: &Path,
    setting: &Path,
    session_name: &str,
) -> Result<DetachedPlace> {
    let toplevel = toplevel(project_root).await?;
    let root = worktrees_root(&toplevel, setting);
    let path = root.join(session_name);
    if setting.is_relative() {
        let (toplevel, relative) = (toplevel.clone(), setting.join(session_name));
        blocking(move || check_links(&toplevel, &relative)).await?;
    }
    if path.symlink_metadata().is_ok() {
        return Err(conflict(&path, "the directory exists already"));
    }
    Ok(DetachedPlace {
        toplevel,
        root,
        path,
    })
}

/// Runs `git worktree add --detach` for the commit `head_oid` at `place`.
/// A failure after this function made the directory removes the new
/// worktree ([`discard`]), for example when a `post-checkout` hook fails:
/// git keeps the worktree then.
async fn add_detached(
    project_root: &Path,
    place: DetachedPlace,
    head_oid: &str,
) -> Result<Prepared> {
    let DetachedPlace {
        toplevel,
        root,
        path,
    } = place;
    {
        let (root, toplevel) = (root.clone(), toplevel.clone());
        blocking(move || make_worktrees_root(&root, &toplevel)).await?;
    }
    // git keeps the entry of a worktree with a missing directory. That
    // worktree is not of this start, so a failure must not remove it.
    if find(project_root, &path).await?.known {
        return Err(conflict(&path, "git has a worktree at this path already"));
    }
    // `create_dir` fails when the directory exists, so after it the
    // directory is of this start. git accepts an empty directory.
    let new = path.clone();
    blocking(move || match std::fs::create_dir(&new) {
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(conflict(&new, "the directory exists already"))
        }
        made => made.map_err(io_err("create directory", &new)),
    })
    .await?;
    let args: Vec<OsString> = vec![
        "worktree".into(),
        "add".into(),
        "--detach".into(),
        path.clone().into(),
        head_oid.into(),
    ];
    let added = match git(project_root, &args).await {
        Ok(_) => {
            let (project_root, path) = (project_root.to_path_buf(), path.clone());
            blocking(move || workdir_in(&project_root, &toplevel, path, String::new(), false)).await
        }
        Err(err) => Err(err),
    };
    if added.is_err() {
        discard(project_root, &path).await;
    }
    added
}

/// Removes the detached worktree `path` of a start that failed. The caller
/// made this worktree, and no agent ran in it. Thus the removal uses
/// `--force` two times: git refuses a worktree with submodules or with files
/// of a hook without the first one, and the lock of a `git worktree add`
/// that did not end without the second one. An error is only a warning,
/// because the caller reports the error of the start.
pub(crate) async fn discard(project_root: &Path, path: &Path) {
    let removed = async {
        let found = find(project_root, path).await?;
        if found.known {
            let args = [
                "worktree".into(),
                "remove".into(),
                "--force".into(),
                "--force".into(),
                "--".into(),
                path.as_os_str().to_owned(),
            ];
            git(project_root, &args).await?;
        } else if found.exists {
            let dir = path.to_path_buf();
            blocking(move || std::fs::remove_dir(&dir).map_err(io_err("delete", &dir))).await?;
        }
        Ok::<_, CoreError>(())
    };
    let path = path.display();
    match removed.await {
        Ok(()) => tracing::info!(%path, "worktree of a failed start removed"),
        Err(err) => tracing::warn!(%path, %err, "worktree of a failed start not removed"),
    }
}

/// Checks the branch `branch` for a branch review and reads its head
/// commit (ARCHITECTURE 8.17). `base` is the base branch of `bdm review
/// --base`, else the base in the record of the session of the branch, else
/// the setting `agent.base_branch`. Without it, the base
/// branch is the branch of the main worktree ([`base_branch`]).
///
/// - A name that is not valid ([`is_valid_review_branch_name`]) gives
///   [`CoreError::InvalidBranch`] before git runs. Thus a name that starts
///   with `-` never becomes an option of git.
/// - A base that is not valid ([`is_valid_review_branch_name`]) gives
///   [`CoreError::InvalidBaseBranch`].
/// - The base branch, also as `origin/<branch>`, gives
///   [`CoreError::BranchIsBase`].
/// - The head commit is the commit of `refs/heads/<branch>`, else of
///   `refs/remotes/origin/<branch>` ([`branch_head`]). Without both, the
///   result is [`CoreError::UnknownBranch`]. `bdm` does not run `git
///   fetch`.
pub async fn branch_review(
    project_root: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<BranchReview> {
    if !is_valid_review_branch_name(branch) {
        return Err(invalid_review_branch(branch));
    }
    toplevel(project_root).await?;
    let base = base_branch(project_root, base).await?;
    if !is_valid_review_branch_name(&base) {
        return Err(CoreError::InvalidBaseBranch(base));
    }
    let remote_base = base.strip_prefix(REMOTE).and_then(|b| b.strip_prefix('/'));
    if base == branch || remote_base == Some(branch) {
        return Err(CoreError::BranchIsBase {
            branch: branch.to_owned(),
            base,
        });
    }
    let head_oid = branch_head(project_root, branch).await?;
    Ok(BranchReview {
        branch: branch.to_owned(),
        base,
        head_oid,
    })
}

/// The head commit of the branch `branch`: the commit of
/// `refs/heads/<branch>`, else of `refs/remotes/origin/<branch>`. Only
/// these full ref names count, not a ref below them. A missing branch, and
/// a ref that does not point to a commit, give
/// [`CoreError::UnknownBranch`].
async fn branch_head(project_root: &Path, branch: &str) -> Result<String> {
    find_branch(project_root, branch)
        .await?
        .map(|(oid, _)| oid)
        .ok_or_else(|| CoreError::UnknownBranch(branch.to_owned()))
}

/// The head commit of [`branch_head`], and true for the local branch.
async fn find_branch(project_root: &Path, branch: &str) -> Result<Option<(String, bool)>> {
    let local = format!("refs/heads/{branch}");
    let remote = format!("refs/remotes/{REMOTE}/{branch}");
    let args: Vec<OsString> = vec![
        NO_OPTIONAL_LOCKS.into(),
        "for-each-ref".into(),
        "--format=%(refname) %(objecttype) %(objectname)".into(),
        local.as_str().into(),
        remote.as_str().into(),
    ];
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    let head_of = |wanted: &str| {
        text.lines().find_map(|line| {
            let mut parts = line.split(' ');
            let (name, kind, oid) = (parts.next()?, parts.next()?, parts.next()?);
            (name == wanted && kind == "commit" && is_commit_id(oid)).then(|| oid.to_owned())
        })
    };
    Ok(head_of(&local)
        .map(|oid| (oid, true))
        .or_else(|| head_of(&remote).map(|oid| (oid, false))))
}

/// The base branch `branch` of a new session (ARCHITECTURE 8.25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseHead {
    /// The git revision for the compare: `<branch>` for a local branch,
    /// else `origin/<branch>`.
    pub revision: String,
    /// The head commit: a full commit id. A new branch at a commit id gets
    /// no upstream.
    pub commit: String,
}

/// Finds the base branch `branch` of a new session: the local branch, else
/// the branch of `origin` that git knows. `bdm` does not run `git fetch`
/// and does not make the branch. A name that is not valid
/// ([`is_valid_review_branch_name`]) gives [`CoreError::InvalidBaseBranch`]
/// before git runs, and a missing branch [`CoreError::MissingBaseBranch`].
pub async fn base_head(project_root: &Path, branch: &str) -> Result<BaseHead> {
    if !is_valid_review_branch_name(branch) {
        return Err(CoreError::InvalidBaseBranch(branch.to_owned()));
    }
    toplevel(project_root).await?;
    match find_branch(project_root, branch).await? {
        Some((commit, true)) => Ok(BaseHead {
            revision: branch.to_owned(),
            commit,
        }),
        Some((commit, false)) => Ok(BaseHead {
            revision: format!("{REMOTE}/{branch}"),
            commit,
        }),
        None => Err(CoreError::MissingBaseBranch(branch.to_owned())),
    }
}

/// The commit where a review of `commit` against `base` starts: their merge
/// base, as in `git diff <base>...<commit>`. `base` is a full commit id or
/// a base branch ([`base_head`]).
pub async fn review_base(project_root: &Path, base: &str, commit: &str) -> Result<String> {
    let base = if is_commit_id(base) {
        base.to_owned()
    } else {
        base_head(project_root, base).await?.commit
    };
    let args: Vec<OsString> = vec![
        "merge-base".into(),
        "--end-of-options".into(),
        base.into(),
        commit.into(),
    ];
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(text.trim().to_owned())
}

/// The exact change from `base` to `commit`, two full commit ids, as one git
/// diff. The files of `workspace` stay out: a repository can track all issues
/// there, and the reviewer gets only one.
pub async fn change(
    project_root: &Path,
    workspace: &Path,
    base: &str,
    commit: &str,
) -> Result<String> {
    let top = toplevel(project_root).await?;
    let mut args: Vec<OsString> = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--full-index",
        "--end-of-options",
        base,
        commit,
        "--",
    ]
    .map(OsString::from)
    .into();
    let hidden = canonical_path(workspace)
        .strip_prefix(canonical_path(&top))
        .map(Path::to_path_buf);
    if let Ok(hidden) = hidden
        && !hidden.as_os_str().is_empty()
    {
        let mut spec = OsString::from(":(top,exclude,literal)");
        spec.push(hidden);
        args.extend([":(top)".into(), spec]);
    }
    git(project_root, &args).await
}

/// The error of the branch name `branch` of a branch review that is not
/// valid ([`is_valid_review_branch_name`]).
fn invalid_review_branch(branch: &str) -> CoreError {
    CoreError::InvalidBranch {
        name: branch.to_owned(),
        rule: BranchRule::Review,
    }
}

/// True for a full commit id: 40 or 64 hexadecimal digits.
pub(crate) fn is_commit_id(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// True when the repository has the commit `oid`.
async fn has_commit(project_root: &Path, oid: &str) -> bool {
    let object = format!("{oid}^{{commit}}");
    let args: Vec<OsString> = vec!["cat-file".into(), "-e".into(), object.into()];
    run_git(project_root, &args, STATE_TIMEOUT).await.is_ok()
}

/// The branch of a new worktree: the inputs of [`prepare`].
struct SessionBranch<'a> {
    bead_id: &'a str,
    chosen: Option<&'a str>,
    start: Option<&'a str>,
}

/// Makes the worktree directory, selects the branch and runs `git worktree
/// add` for `path`. Returns the branch: `chosen`, else the branch of
/// [`choose_branch`]. A chosen branch that a worktree has checked out gives
/// [`CoreError::BranchCheckedOut`].
async fn add(
    project_root: &Path,
    toplevel: &Path,
    root: &Path,
    path: &Path,
    listed: &[Listed],
    new: SessionBranch<'_>,
) -> Result<String> {
    let SessionBranch {
        bead_id,
        chosen,
        start,
    } = new;
    if let Some(chosen) = chosen
        && let Some(entry) = listed.iter().find(|e| e.branch.as_deref() == Some(chosen))
    {
        return Err(CoreError::BranchCheckedOut {
            branch: chosen.to_owned(),
            path: entry.path.clone(),
        });
    }
    {
        let (root, toplevel) = (root.to_path_buf(), toplevel.to_path_buf());
        blocking(move || make_worktrees_root(&root, &toplevel)).await?;
    }
    let checked_out: HashSet<&str> = listed
        .iter()
        .filter_map(|entry| entry.branch.as_deref())
        .collect();
    let branch = match chosen {
        Some(chosen) => chosen.to_owned(),
        None => choose_branch(bead_id, |name| checked_out.contains(name)),
    };
    let existing = branches(project_root, &format!("refs/heads/{branch}")).await?;
    let path_arg = OsString::from(path.as_os_str());
    let args: Vec<OsString> = if existing.contains(&branch) {
        vec![
            "worktree".into(),
            "add".into(),
            path_arg,
            branch.clone().into(),
        ]
    } else {
        vec![
            "worktree".into(),
            "add".into(),
            "-b".into(),
            branch.clone().into(),
            path_arg,
            start.unwrap_or("HEAD").into(),
        ]
    };
    git(project_root, &args).await?;
    tracing::info!(path = %path.display(), branch, "worktree added");
    Ok(branch)
}

/// Tells what the directory `path` holds. It blocks the thread.
fn existing_at(path: &Path, listed: &[Listed]) -> Existing {
    if path.symlink_metadata().is_err() {
        return Existing::Missing;
    }
    let path = canonical_path(path);
    match listed
        .iter()
        .find(|entry| canonical_path(&entry.path) == path)
    {
        Some(entry) => Existing::Worktree(entry.branch.clone()),
        None => Existing::Other,
    }
}

/// Gives the directory of the project root in the worktree `path`, and makes
/// it. It blocks the thread.
fn workdir_in(
    project_root: &Path,
    toplevel: &Path,
    path: PathBuf,
    branch: String,
    chosen: bool,
) -> Result<Prepared> {
    let inside = canonical_path(project_root)
        .strip_prefix(canonical_path(toplevel))
        .map(Path::to_path_buf)
        .unwrap_or_default();
    // `join("")` adds a `/` at the end.
    let workdir = if inside.as_os_str().is_empty() {
        path.clone()
    } else {
        path.join(inside)
    };
    // The project root can be a directory that git does not track.
    std::fs::create_dir_all(&workdir).map_err(io_err("create directory", &workdir))?;
    Ok(Prepared {
        worktree: Worktree {
            path,
            branch,
            chosen,
        },
        workdir,
        reused: false,
    })
}

fn conflict(path: &Path, reason: &str) -> CoreError {
    CoreError::WorktreeConflict {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    }
}

/// Follows each symbolic link on the way from the git top level to
/// `toplevel/relative`. A link must point to a directory below the top
/// level and outside each `.git` directory, else the result is
/// [`CoreError::WorktreeDirLink`]. A link to the `.git` directory makes the
/// checkout and the administrative directory of the worktree one directory,
/// so the files of the repository replace the files of git. It blocks the
/// thread.
pub(crate) fn check_links(toplevel: &Path, relative: &Path) -> Result<()> {
    let top = canonical_path(toplevel);
    let mut prefix = toplevel.to_path_buf();
    for part in relative.components() {
        prefix.push(part);
        match prefix.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {}
            Ok(_) => continue,
            // `bdm` and git make the missing directories as real directories.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(io_err("read", prefix)(err)),
        }
        let reason = match std::fs::canonicalize(&prefix) {
            Ok(target) => match target.strip_prefix(&top) {
                Ok(inner) if !inner.components().any(is_git_dir) => continue,
                Ok(_) => format!("it points to {}, in a .git directory", target.display()),
                Err(_) => format!(
                    "it points to {}, outside the git top level {}",
                    target.display(),
                    top.display()
                ),
            },
            Err(err) => format!("bdm cannot follow it: {err}"),
        };
        return Err(CoreError::WorktreeDirLink {
            link: prefix,
            reason,
        });
    }
    Ok(())
}

/// True for `.git` in any case, because the file system can ignore the case.
pub(crate) fn is_git_dir(part: std::path::Component<'_>) -> bool {
    part.as_os_str().eq_ignore_ascii_case(".git")
}

/// Makes the worktree directory. When `bdm` makes it inside the repository,
/// `bdm` also writes `.gitignore` in it. A directory that exists can be a
/// directory of the user, so `bdm` adds no file to it. It blocks the thread.
pub(crate) fn make_worktrees_root(root: &Path, toplevel: &Path) -> Result<()> {
    let new = root.symlink_metadata().is_err();
    std::fs::create_dir_all(root).map_err(io_err("create directory", root))?;
    if !new || !canonical_path(root).starts_with(canonical_path(toplevel)) {
        return Ok(());
    }
    let ignore = root.join(".gitignore");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ignore)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(GITIGNORE.as_bytes())
                .map_err(io_err("write", &ignore))
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(io_err("create", ignore)(err)),
    }
}

/// The first branch name for the bead that no worktree has checked out:
/// `bead/<id>`, then `bead/<id>-2`, `bead/<id>-3` and so on.
fn choose_branch(bead_id: &str, checked_out: impl Fn(&str) -> bool) -> String {
    let base = default_branch(bead_id);
    std::iter::once(base.clone())
        .chain((2u32..).map(|n| format!("{base}-{n}")))
        .find(|name| !checked_out(name))
        .unwrap_or(base)
}

/// The first branch name for a bead: `bead/<id>`, with the characters of
/// [`branch_component`].
pub fn default_branch(bead_id: &str) -> String {
    format!("{BRANCH_PREFIX}{}", branch_component(bead_id))
}

/// The longest branch name that the operator can choose. The session name
/// comes from the branch name and has a limit of 200 characters.
pub const BRANCH_MAX: usize = 100;

/// True for a branch name that the operator can choose at a start, for
/// example `bug/abc-123`: a prefix, one `/` and a name, with up to
/// [`BRANCH_MAX`] ASCII letters, digits, `-`, `_`, `.` and `/`. The sandbox
/// lets the agent write the directory of the branch, for example
/// `refs/heads/bug` ([`branch_dir`]):
///
/// - A branch without a prefix is not valid: its directory has all
///   branches.
/// - A branch with two or more `/` is not valid: its directory, for example
///   `refs/heads/bead/x` or `refs/heads/bug/x`, is below a directory that
///   other agents can write. Such an agent can put a symbolic link there
///   after the check of `bdm`.
///
/// The rules of `git check-ref-format --branch` also apply: a part is not
/// empty, does not start with `.` or `-` and does not end with `.` or
/// `.lock`. Thus the name cannot point outside `refs/heads`.
pub fn is_valid_branch_name(name: &str) -> bool {
    let chars = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
    let parts = name.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && !part.ends_with('.')
            && !part.ends_with(".lock")
    });
    chars && parts && name.len() <= BRANCH_MAX && name.matches('/').count() == 1
}

/// True for the name of a branch that git only reads: the branch of a
/// branch review and its base branch (`bdm review --branch` and `--base`,
/// ARCHITECTURE 8.17). The name has [`BRANCH_MAX`] bytes or fewer and
/// follows the rules of `git check-ref-format --branch`, with one more rule
/// for the characters. The check does not call git:
///
/// - The name is not empty, is not `@` or `HEAD` and does not start with
///   `-`. `refs/remotes/origin/HEAD` is the default branch of origin, not a
///   branch with the name `HEAD`.
/// - The name has no ASCII control character, no space and none of
///   `~ ^ : ? * [ \`.
/// - The name has no other control character, no line separator and no
///   hidden character. This rule is stricter than git: the name goes into
///   a prompt, and the operator must see all of it.
/// - The name does not contain `..`, `//` or `@{`.
/// - The name does not start or end with `/`, and does not end with `.`.
/// - No part between two `/` starts with `.` or ends with `.lock`.
///
/// A branch review never writes the branch, and the sandbox of the review
/// gets no write path below `refs/heads` for it. Thus the reasons for the
/// prefix and the one `/` of [`is_valid_branch_name`] (ARCHITECTURE 8.9) do
/// not apply: `main`, `fix-login` and `feature/a/b` are valid. `bdm` gives
/// the name to git only inside a full ref name, for example
/// `refs/heads/<name>`. Thus a valid name cannot become an option of git.
pub fn is_valid_review_branch_name(name: &str) -> bool {
    let bad_char =
        |c: char| c.is_control() || is_line_separator(c) || is_hidden(c) || " ~^:?*[\\".contains(c);
    let parts = name
        .split('/')
        .all(|part| !part.starts_with('.') && !part.ends_with(".lock"));
    !name.is_empty()
        && name.len() <= BRANCH_MAX
        && !matches!(name, "@" | "HEAD")
        && !name.starts_with(['-', '/'])
        && !name.ends_with(['/', '.'])
        && !name.contains(bad_char)
        && !["..", "//", "@{"].iter().any(|bad| name.contains(bad))
        && parts
}

/// The name rule that a branch name does not follow
/// ([`CoreError::InvalidBranch`]). The text is the hint for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchRule {
    /// The new branch of a session: [`is_valid_branch_name`].
    Session,
    /// A branch that git only reads, for example the branch of a branch
    /// review: [`is_valid_review_branch_name`].
    Review,
}

impl std::fmt::Display for BranchRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session => f.write_str(
                "use a prefix, one / and a name with ASCII letters, digits, -, _ and ., for \
                 example bug/abc-123",
            ),
            Self::Review => write!(
                f,
                "use a name that git accepts as a branch name, with {BRANCH_MAX} bytes or \
                 fewer, for example main or feature/a/b"
            ),
        }
    }
}

/// The branch name that the text of the operator gives: a space becomes `-`.
/// The start window and `bdm start --branch` use this rule. The result can
/// be a name that is not valid ([`is_valid_branch_name`]).
pub fn branch_from_text(text: &str) -> String {
    text.replace(' ', "-")
}

/// The directory of a branch below `refs/heads`, for example `bug` for
/// `bug/abc-123`. `None` for a branch without a prefix.
pub fn branch_dir(branch: &str) -> Option<&str> {
    branch.rsplit_once('/').map(|(dir, _)| dir)
}

/// Changes a bead id into a valid part of a git branch name: each character
/// other than an ASCII letter, a digit, `-`, `_` or `.` becomes `_`, and the
/// `.` rules of `git check-ref-format` apply.
fn branch_component(bead_id: &str) -> String {
    let mut out = String::with_capacity(bead_id.len() + 1);
    for c in bead_id.chars() {
        let keep = c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        // A name part cannot start with `.` and cannot contain `..`.
        let bad_dot = c == '.' && (out.is_empty() || out.ends_with('.'));
        out.push(if keep && !bad_dot { c } else { '_' });
    }
    if out.is_empty() || out.ends_with('.') || out.ends_with(".lock") {
        out.push('_');
    }
    out
}

/// Removes the linked worktree `path` with `git worktree remove`, without
/// `--force`. git refuses a worktree with changes that are not committed or
/// with untracked files, a locked worktree and the main worktree. For a
/// missing directory, git removes only the administrative files. A missing
/// directory that git does not know is removed already. A directory that is
/// not a worktree of the repository gives [`CoreError::WorktreeConflict`].
///
/// The mount point files at `mount_points` do not stop the removal: they go
/// first ([`remove_mount_point_files`]).
pub(crate) async fn remove(
    project_root: &Path,
    path: &Path,
    mount_points: &[PathBuf],
) -> Result<()> {
    let Found { exists, known } = find(project_root, path).await?;
    match (exists, known) {
        (_, true) => {}
        (false, false) => return Ok(()),
        (true, false) => {
            return Err(conflict(
                path,
                "it is not a git worktree of the repository, so bdm does not remove it",
            ));
        }
    }
    if exists && !mount_points.is_empty() {
        // git still decides: it refuses the worktree when a file stays.
        if let Err(err) = remove_mount_point_files(project_root, path, mount_points).await {
            tracing::warn!(path = %path.display(), %err, "mount point files not deleted");
        }
    }
    let args = [
        "worktree".into(),
        "remove".into(),
        "--".into(),
        path.as_os_str().to_owned(),
    ];
    git(project_root, &args).await?;
    tracing::info!(path = %path.display(), "worktree removed");
    Ok(())
}

/// Deletes the mount point files ([`mount_point_files`]) at `points` that git
/// does not track in the worktree `tree`. They stay after a kill of the agent
/// in the middle of a command. When the worktree has another change, git
/// refuses the removal, so no file goes.
///
/// Only a path that git lists as untracked goes. git does not list a path
/// below a symbolic link, so a link of the agent cannot move the deletion
/// out of the worktree.
async fn remove_mount_point_files(
    project_root: &Path,
    tree: &Path,
    points: &[PathBuf],
) -> Result<()> {
    let admin_dirs = admin_dirs(project_root).await?;
    let pinned = pinned_args(&admin_dirs, tree).await?;
    let text = pinned_status(&pinned, tree).await?;
    let files = mount_point_files(tree, points).await?;
    let status = GitStatus::parse(&text, &files);
    if status.changed + status.untracked > 0 {
        return Ok(());
    }
    let untracked: HashSet<&str> = text
        .split('\0')
        .filter_map(|entry| entry.strip_prefix("? "))
        .collect();
    let stale: Vec<PathBuf> = files
        .iter()
        .filter(|file| untracked.contains(file.as_str()))
        .map(|file| tree.join(file))
        .collect();
    let count = stale.len();
    blocking(move || {
        stale
            .iter()
            .try_for_each(|file| crate::fsutil::remove_optional(file))
    })
    .await?;
    if count > 0 {
        tracing::info!(path = %tree.display(), count, "mount point files deleted");
    }
    Ok(())
}

/// What is at the path of a worktree.
struct Found {
    /// The path exists.
    exists: bool,
    /// git has a worktree of the repository at the path.
    known: bool,
}

/// Reads what is at `path`.
async fn find(project_root: &Path, path: &Path) -> Result<Found> {
    let listed = list(project_root).await?;
    let target = path.to_path_buf();
    blocking(move || {
        let wanted = place(&target);
        Ok(Found {
            exists: target.symlink_metadata().is_ok(),
            known: listed.iter().any(|entry| place(&entry.path) == wanted),
        })
    })
    .await
}

/// The canonical parent of `path` with the last component of `path`: one
/// form for a directory that exists and for one that does not. It blocks
/// the thread.
fn place(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => canonical_path(parent).join(name),
        _ => canonical_path(path),
    }
}

/// Deletes a branch of `bdm` with `git branch -d`, never `-D`. git refuses a
/// branch that is not merged and a branch that a worktree has checked out.
/// A branch outside `bead/` gives [`CoreError::ForeignBranch`], unless the
/// operator chose it at the start (`chosen`). git writes its messages in
/// English, for [`is_not_merged`].
pub(crate) async fn delete_branch(project_root: &Path, branch: &str, chosen: bool) -> Result<()> {
    check_own_branch(branch, chosen)?;
    let args = ["branch".into(), "-d".into(), "--".into(), branch.into()];
    run_git_with(project_root, &args, GIT_TIMEOUT, C_LOCALE)
        .await
        .map(drop)
}

/// Refuses a branch that is not a branch of `bdm`: a branch outside `bead/`
/// that the operator did not choose at the start.
fn check_own_branch(branch: &str, chosen: bool) -> Result<()> {
    if chosen || branch.starts_with(BRANCH_PREFIX) {
        Ok(())
    } else {
        Err(CoreError::ForeignBranch(branch.to_owned()))
    }
}

/// True when `err` is the refusal of [`delete_branch`] for a branch that is
/// not merged. git refuses a branch that a worktree has checked out, or
/// that a rebase or a bisect in a worktree uses, before this check.
pub(crate) fn is_not_merged(err: &CoreError) -> bool {
    matches!(err, CoreError::Git { message, .. } if message.contains("not fully merged"))
}

/// Deletes a branch of `bdm` whose head is in the history of one of `heads`,
/// the heads of the merged pull requests ([`crate::merged`]). `git branch
/// -d` refuses such a branch after a squash merge. Returns false, and the
/// branch stays, when no head has the branch head in its history, or when a
/// worktree has the branch checked out. `git update-ref -d` deletes the ref
/// only when it still points to the checked head, so a new commit after the
/// check stops the deletion with an error. Then the configuration
/// `branch.<branch>` goes, as with `git branch -d`.
pub(crate) async fn delete_merged_branch(
    project_root: &Path,
    branch: &str,
    chosen: bool,
    heads: &[String],
) -> Result<bool> {
    check_own_branch(branch, chosen)?;
    let heads = present_heads(project_root, heads).await?;
    if heads.is_empty() {
        return Ok(false);
    }
    let listed = list(project_root).await?;
    if listed
        .iter()
        .any(|tree| tree.branch.as_deref() == Some(branch))
    {
        return Ok(false);
    }
    // `show-ref --verify` reads the full ref name, not a revision.
    let reference = format!("refs/heads/{branch}");
    let args = [
        "show-ref".into(),
        "--verify".into(),
        "--hash".into(),
        reference.as_str().into(),
    ];
    let oid = git(project_root, &args).await?.trim().to_owned();
    if !is_commit_id(&oid) {
        return Ok(false);
    }
    // The count is 0 when a head has the branch head in its history.
    let mut args: Vec<OsString> = ["rev-list", "--count", "--end-of-options", &oid]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.extend(heads.iter().map(|head| format!("^{head}").into()));
    args.push("--".into());
    if git(project_root, &args).await?.trim() != "0" {
        return Ok(false);
    }
    // `--no-deref` deletes a symbolic ref itself, not its target.
    let args = [
        "update-ref".into(),
        "--no-deref".into(),
        "-d".into(),
        reference.as_str().into(),
        oid.as_str().into(),
    ];
    git(project_root, &args).await?;
    let section = format!("branch.{branch}");
    let args = ["config".into(), "--remove-section".into(), section.into()];
    // A branch without an upstream has no section.
    if let Err(err) = git(project_root, &args).await {
        tracing::debug!(branch, %err, "no configuration of the branch removed");
    }
    tracing::info!(branch, head = %oid, "branch of a merged pull request deleted");
    Ok(true)
}

/// The commits of `heads` that the repository has. A value that is not a
/// full commit id does not stay. `git rev-list --no-walk --ignore-missing`
/// gives the others. A missing commit would stop a later `rev-list`, and
/// `--ignore-missing` there would also hide a missing branch.
pub(crate) async fn present_heads(project_root: &Path, heads: &[String]) -> Result<Vec<String>> {
    let heads: Vec<&String> = heads.iter().filter(|oid| is_commit_id(oid)).collect();
    if heads.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<OsString> = [
        NO_OPTIONAL_LOCKS,
        "rev-list",
        "--no-walk",
        "--ignore-missing",
        "--end-of-options",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.extend(heads.into_iter().map(OsString::from));
    args.push("--".into());
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(text
        .lines()
        .filter(|line| is_commit_id(line))
        .map(str::to_owned)
        .collect())
}

/// `git rev-parse --show-toplevel`, with `--no-optional-locks` and the time
/// limit of a state check.
pub(crate) async fn toplevel(project_root: &Path) -> Result<PathBuf> {
    let args = [
        NO_OPTIONAL_LOCKS.into(),
        "rev-parse".into(),
        "--show-toplevel".into(),
    ];
    match run_git(project_root, &args, STATE_TIMEOUT).await {
        Ok(stdout) => Ok(PathBuf::from(stdout.trim_end_matches('\n'))),
        Err(CoreError::Git { message, .. }) if message.contains("not a git repository") => {
            Err(CoreError::NotGitRepository {
                dir: project_root.to_path_buf(),
            })
        }
        Err(err) => Err(err),
    }
}

/// `git worktree list --porcelain`.
async fn list(project_root: &Path) -> Result<Vec<Listed>> {
    let args = ["worktree".into(), "list".into(), "--porcelain".into()];
    Ok(parse_worktree_list(&git(project_root, &args).await?))
}

/// The local branches of the `git for-each-ref` pattern `pattern`, for
/// example `refs/heads/bead/x`: the branch and the branches below it.
async fn branches(project_root: &Path, pattern: &str) -> Result<HashSet<String>> {
    let args = [
        "for-each-ref".into(),
        "--format=%(refname)".into(),
        pattern.into(),
    ];
    let stdout = git(project_root, &args).await?;
    Ok(stdout
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .map(str::to_owned)
        .collect())
}

/// The branch that the main worktree has checked out: the first entry of
/// `git worktree list`. A main worktree without a branch (a detached `HEAD`)
/// gives [`CoreError::WorktreeState`].
pub(crate) async fn main_branch(project_root: &Path) -> Result<String> {
    list_for_state(project_root)
        .await?
        .into_iter()
        .next()
        .and_then(|main| main.branch)
        .ok_or_else(|| CoreError::WorktreeState {
            path: project_root.to_path_buf(),
            reason: "the main worktree has no branch checked out. Set agent.base_branch".to_owned(),
        })
}

/// The base branch: `setting` (the value of `agent.base_branch`), else the
/// branch of the main worktree.
pub async fn base_branch(project_root: &Path, setting: Option<&str>) -> Result<String> {
    match setting {
        Some(base) => Ok(base.to_owned()),
        None => main_branch(project_root).await,
    }
}

/// The branches that a pull request of the branch `exclude` can go to: the
/// base branch first (see [`base_branch`]), then the local branches, then
/// the branches of `origin` that git knows and that are not local. git does
/// not ask the remote, so a `git fetch` adds new remote branches.
pub async fn base_branches(
    project_root: &Path,
    setting: Option<&str>,
    exclude: &str,
) -> Result<Vec<BaseBranch>> {
    let base = base_branch(project_root, setting).await?;
    let args = [
        NO_OPTIONAL_LOCKS.into(),
        "for-each-ref".into(),
        "--format=%(refname)".into(),
        "refs/heads/".into(),
        format!("refs/remotes/{REMOTE}/").into(),
    ];
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(parse_branch_refs(&text, &base, exclude))
}

/// Builds the list of [`base_branches`] from the output of `git
/// for-each-ref --format=%(refname)`. git sorts by the ref name, so the
/// local branches come before the remote branches. `refs/remotes/origin/HEAD`
/// is not a branch. The base branch comes first, also when git has no ref
/// for it.
fn parse_branch_refs(text: &str, base: &str, exclude: &str) -> Vec<BaseBranch> {
    let remote_prefix = format!("refs/remotes/{REMOTE}/");
    let mut out = vec![BaseBranch {
        name: base.to_owned(),
        local: false,
        remote: false,
    }];
    for line in text.lines() {
        let (name, local) = match line.strip_prefix("refs/heads/") {
            Some(name) => (name, true),
            None => match line.strip_prefix(&remote_prefix) {
                Some("HEAD") | None => continue,
                Some(name) => (name, false),
            },
        };
        let index = match out.iter().position(|branch| branch.name == name) {
            Some(index) => index,
            None => {
                out.push(BaseBranch {
                    name: name.to_owned(),
                    local: false,
                    remote: false,
                });
                out.len() - 1
            }
        };
        if local {
            out[index].local = true;
        } else {
            out[index].remote = true;
        }
    }
    out.retain(|branch| !branch.name.is_empty() && branch.name != exclude);
    out
}

/// `git worktree list --porcelain` with `--no-optional-locks` and the time
/// limit of a state check.
pub(crate) async fn list_for_state(project_root: &Path) -> Result<Vec<Listed>> {
    let args = [
        NO_OPTIONAL_LOCKS.into(),
        "worktree".into(),
        "list".into(),
        "--porcelain".into(),
    ];
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(parse_worktree_list(&text))
}

/// The folders of the last commit in `project_root` that can be expected paths
/// ([`crate::expected::check_path`]), relative to the top directory of the
/// repository.
pub async fn folders(project_root: &Path) -> Result<Vec<String>> {
    let args = [
        NO_OPTIONAL_LOCKS,
        "ls-tree",
        "-r",
        "-d",
        "--name-only",
        "-z",
        "--full-tree",
        "HEAD",
    ];
    let args: Vec<OsString> = args.map(OsString::from).to_vec();
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    let paths = text.split('\0').filter(|path| check_path(path).is_ok());
    Ok(paths.map(str::to_owned).collect())
}

/// The paths of `paths` that the last commit in `project_root` does not have
/// as a folder or a file. Each path is relative to the top directory of the
/// repository, also when `project_root` is below it.
pub async fn missing_paths(project_root: &Path, paths: &[String]) -> Result<Vec<String>> {
    // Without `--literal-pathspecs`, git reads a `:` at the start as an option.
    // Without `-t`, `src/a` in the list hides `src`.
    let args = [
        NO_OPTIONAL_LOCKS,
        "--literal-pathspecs",
        "ls-tree",
        "-t",
        "--name-only",
        "-z",
        "--full-tree",
        "HEAD",
        "--",
    ];
    let args: Vec<OsString> = args
        .into_iter()
        .chain(paths.iter().map(String::as_str))
        .map(OsString::from)
        .collect();
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    let found: HashSet<&str> = text.split('\0').collect();
    let missing = paths.iter().filter(|path| !found.contains(path.as_str()));
    Ok(missing.cloned().collect())
}

/// The facts from the main repository that the state checks of one round
/// need. git keeps them outside the worktrees, so an agent cannot change
/// them.
#[derive(Debug, Clone)]
pub(crate) struct StateCheck {
    /// The project root.
    root: PathBuf,
    /// The base branch of the commit count.
    base: String,
    /// The administrative directory of each linked worktree
    /// (`<common git dir>/worktrees/<id>`), by canonical worktree directory.
    admin_dirs: HashMap<PathBuf, PathBuf>,
    /// The heads of the merged pull requests that the repository has. The
    /// commits in their history are merged.
    merged: Vec<String>,
}

impl StateCheck {
    /// Reads the base branch and the worktrees of the repository of
    /// `project_root`. `base` is the base in the record of the session, else
    /// the setting `agent.base_branch`.
    pub(crate) async fn load(project_root: &Path, base: Option<&str>) -> Result<Self> {
        let base = match base {
            Some(base) => base.to_owned(),
            None => main_branch(project_root).await?,
        };
        Ok(Self {
            root: project_root.to_path_buf(),
            base,
            admin_dirs: admin_dirs(project_root).await?,
            merged: Vec::new(),
        })
    }

    /// The base branch of the commit count.
    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    /// Uses the heads of `merged` in the commit count when they are for the
    /// base branch of the check. Only the heads that the repository has stay
    /// ([`present_heads`]).
    pub(crate) async fn use_merged(&mut self, project_root: &Path, merged: &Merged) -> Result<()> {
        self.merged.clear();
        if merged.base == self.base {
            self.merged = present_heads(project_root, &merged.heads).await?;
        }
        Ok(())
    }

    /// The number of files with a change that is not committed in the
    /// worktree `path`, the untracked files included, and the branch that it
    /// has checked out. The call is the `git status` call of
    /// [`StateCheck::run`].
    pub(crate) async fn uncommitted(&self, path: &Path) -> Result<(u32, Option<String>)> {
        let pinned = pinned_args(&self.admin_dirs, path).await?;
        let status = GitStatus::parse(&pinned_status(&pinned, path).await?, &[]);
        Ok((
            status.changed.saturating_add(status.untracked),
            status.branch,
        ))
    }

    /// Reads the git state of a worktree: `git status --branch` for the
    /// files with changes and the head commit, and `git rev-list --count
    /// --cherry-pick --right-only <base>...<branch> ^<head>...` for the
    /// commits that are not merged. `--cherry-pick` leaves out a commit whose
    /// change the base branch has, and each `^<head>` the commits of a
    /// merged pull request ([`StateCheck::use_merged`]). Both calls use
    /// `--no-optional-locks` and a short time limit. The mount point files
    /// at `mount_points` do not count ([`mount_point_files`]).
    ///
    /// With `permitted`, it also gives the changed paths that `permitted`
    /// does not cover: the paths of the `git status` call, and the paths of
    /// the commits up to the head commit of that call
    /// ([`StateCheck::committed_paths`]). So the paths belong to
    /// [`WorktreeCounts::head`]. An error of this comparison does not hide
    /// the counts.
    pub(crate) async fn run(
        &self,
        tree: &Worktree,
        mount_points: &[PathBuf],
        permitted: Option<Permitted<'_>>,
    ) -> Result<WorktreeCounts> {
        let pinned = pinned_args(&self.admin_dirs, &tree.path).await?;
        let text = pinned_status(&pinned, &tree.path).await?;
        // `--work-tree` makes the paths of git relative to `tree.path`.
        let skip = mount_point_files(&tree.path, mount_points).await?;
        let status = GitStatus::parse(&text, &skip);
        // The commit count and the expected paths are for the branch of the
        // record, so the head commit must be of that branch too.
        let on_branch = status.branch.as_deref() == Some(tree.branch.as_str());
        let outside = match permitted {
            Some(permitted) if on_branch => {
                let uncommitted = GitStatus::changed_paths(&text, &skip);
                let head = status.oid.as_deref();
                self.outside(&tree.branch, head, uncommitted, permitted)
                    .await
            }
            _ => None,
        };
        let mut count = pinned.to_vec();
        count.extend([
            "rev-list".into(),
            "--count".into(),
            "--cherry-pick".into(),
            "--right-only".into(),
            "--end-of-options".into(),
            format!("{}...{}", self.base, tree.branch).into(),
        ]);
        // `--not` would be a revision after `--end-of-options`.
        count.extend(self.merged.iter().map(|oid| format!("^{oid}").into()));
        count.push("--".into());
        let count = run_git(&tree.path, &count, STATE_TIMEOUT).await?;
        let unmerged_commits = count
            .trim()
            .parse()
            .map_err(|_| unusable(&tree.path, &format!("git rev-list gave {count:?}")))?;
        Ok(WorktreeCounts {
            changed_files: status.changed,
            untracked_files: status.untracked,
            unmerged_commits,
            base: self.base.clone(),
            head: status.oid.filter(|_| on_branch),
            outside: outside.map(Arc::new),
        })
    }

    /// The paths of `uncommitted` and of the commits of `branch` up to `head`
    /// that `permitted` does not cover. `None`: `bdm` does not know them.
    async fn outside(
        &self,
        branch: &str,
        head: Option<&str>,
        uncommitted: Option<Vec<String>>,
        permitted: Permitted<'_>,
    ) -> Option<Vec<String>> {
        let committed = match self.committed_paths(branch, head?).await {
            Ok(paths) => paths,
            Err(err) => {
                tracing::debug!(branch, %err, "cannot compare the expected paths");
                return None;
            }
        };
        let mut paths = uncommitted?;
        paths.extend(committed);
        paths.retain(|path| !permitted.covers(path));
        paths.sort();
        paths.dedup();
        Some(paths)
    }

    /// The paths that differ between the merge base with the base branch, and
    /// the commit `head`. `--no-renames` gives the old and the new path of a
    /// rename.
    ///
    /// git runs in the project root, because the agent can write the git
    /// directory of its worktree. For the same reason, `head` must be the
    /// head of `branch` there. A new commit after the status gives an error
    /// too, and the next check compares it.
    async fn committed_paths(&self, branch: &str, head: &str) -> Result<Vec<String>> {
        let args: Vec<OsString> = vec![
            "rev-parse".into(),
            "--verify".into(),
            format!("refs/heads/{branch}").into(),
        ];
        let tip = run_git(&self.root, &args, STATE_TIMEOUT).await?;
        if tip.trim() != head {
            return Err(CoreError::BranchMoved(branch.to_owned()));
        }
        let args: Vec<OsString> = vec![
            NO_OPTIONAL_LOCKS.into(),
            // The project root can be below the top directory.
            "-c".into(),
            "diff.relative=false".into(),
            "diff".into(),
            "--name-only".into(),
            "-z".into(),
            "--no-renames".into(),
            "--no-ext-diff".into(),
            "--ignore-submodules=dirty".into(),
            "--end-of-options".into(),
            format!("{}...{head}", self.base).into(),
            "--".into(),
        ];
        let text = run_git(&self.root, &args, STATE_TIMEOUT).await?;
        let paths = text.split('\0').filter(|path| !path.is_empty());
        Ok(paths.map(str::to_owned).collect())
    }
}

fn unusable(tree: &Path, reason: &str) -> CoreError {
    CoreError::WorktreeState {
        path: tree.to_path_buf(),
        reason: reason.to_owned(),
    }
}

/// The git options that select the worktree `tree` with its administrative
/// directory from `admin_dirs`, never with the `.git` file in the worktree,
/// which the agent can change.
async fn pinned_args(admin_dirs: &HashMap<PathBuf, PathBuf>, tree: &Path) -> Result<[OsString; 3]> {
    let path = tree.to_path_buf();
    let canonical = blocking(move || Ok(usable_dir(&path)))
        .await?
        .map_err(|reason| unusable(tree, reason))?;
    let admin = admin_dirs.get(&canonical).ok_or_else(|| {
        unusable(
            tree,
            "it is not a worktree of the repository of the project",
        )
    })?;
    let mut git_dir = OsString::from("--git-dir=");
    git_dir.push(admin);
    let mut work_tree = OsString::from("--work-tree=");
    work_tree.push(tree);
    Ok([git_dir, work_tree, NO_OPTIONAL_LOCKS.into()])
}

/// The output of `git status` in the worktree `tree`, for [`GitStatus`].
/// `pinned` comes from [`pinned_args`].
async fn pinned_status(pinned: &[OsString], tree: &Path) -> Result<String> {
    let mut status = pinned.to_vec();
    status.extend([
        "status".into(),
        "--porcelain=v2".into(),
        "-z".into(),
        "--branch".into(),
        "--no-ahead-behind".into(),
        "--untracked-files=all".into(),
        "--ignore-submodules=dirty".into(),
    ]);
    run_git(tree, &status, STATE_TIMEOUT).await
}

/// The head commit of the worktree at `path`, also with a detached `HEAD`,
/// and the number of tracked files with a change that is not committed.
pub async fn tree_state(project_root: &Path, path: &Path) -> Result<(String, u32)> {
    let admin_dirs = admin_dirs(project_root).await?;
    let pinned = pinned_args(&admin_dirs, path).await?;
    let text = pinned_status(&pinned, path).await?;
    let status = GitStatus::parse(&text, &[]);
    let head = status
        .oid
        .ok_or_else(|| unusable(path, "it has no head commit"))?;
    Ok((head, status.changed))
}

/// The main worktree: the first entry of `git worktree list`. A bare
/// repository has none, and gives [`CoreError::WorktreeState`].
pub(crate) async fn main_tree(project_root: &Path) -> Result<PathBuf> {
    let main = list(project_root).await?.into_iter().next();
    let main = main.map(|main| main.path).unwrap_or_default();
    // For a bare repository, git lists the git directory.
    if main.join(".git").symlink_metadata().is_err() {
        return Err(unusable(&main, "the repository has no main worktree"));
    }
    Ok(main)
}

/// The files that git tracks in the worktree `tree`, relative to it.
pub(crate) async fn tracked_files(tree: &Path) -> Result<HashSet<String>> {
    let args = [NO_OPTIONAL_LOCKS.into(), "ls-files".into(), "-z".into()];
    let text = run_git(tree, &args, STATE_TIMEOUT).await?;
    Ok(text.split_terminator('\0').map(str::to_owned).collect())
}

/// The files in the worktree `tree` that git does not track and does not
/// ignore, relative to it.
pub(crate) async fn untracked_files(project_root: &Path, tree: &Path) -> Result<HashSet<String>> {
    let admin_dirs = admin_dirs(project_root).await?;
    let pinned = pinned_args(&admin_dirs, tree).await?;
    let text = pinned_status(&pinned, tree).await?;
    let untracked = text
        .split('\0')
        .filter_map(|entry| entry.strip_prefix("? "));
    Ok(untracked.map(str::to_owned).collect())
}

/// The mount point files at `points` now, as `git status` writes them in
/// the worktree with the top directory `top`: relative to `top`. A mount
/// point file is an empty regular file that the sandbox of an agent makes
/// while a command runs (`sandbox.mount_points` of the agent definition,
/// ARCHITECTURE 8.13). A state check does not count it as an untracked
/// file. A path outside `top` gives no entry.
pub(crate) async fn mount_point_files(top: &Path, points: &[PathBuf]) -> Result<Vec<String>> {
    if points.is_empty() {
        return Ok(Vec::new());
    }
    let (top, points) = (top.to_path_buf(), points.to_vec());
    blocking(move || {
        let files = points.iter().filter_map(|point| {
            let meta = std::fs::symlink_metadata(point).ok()?;
            let path = point.strip_prefix(&top).ok()?.to_str()?;
            (meta.is_file() && meta.len() == 0).then(|| path.to_owned())
        });
        Ok(files.collect())
    })
    .await
}

/// Reads the git directories of a session for its sandbox. Outside git, a
/// session without a worktree gives `None`. A worktree that git does not
/// know gives [`CoreError::WorktreeState`]. The administrative directory
/// comes from the `gitdir` files below the common git directory, never from
/// the `.git` file in the worktree, which the agent can change.
pub(crate) async fn git_dirs(
    project_root: &Path,
    worktree: Option<&Path>,
) -> Result<Option<GitDirs>> {
    let toplevel = match toplevel(project_root).await {
        Ok(toplevel) => toplevel,
        Err(CoreError::NotGitRepository { .. }) if worktree.is_none() => return Ok(None),
        Err(err) => return Err(err),
    };
    let common = common_dir(project_root).await?;
    let admin = match worktree {
        None => None,
        Some(tree) => {
            let tree = tree.to_path_buf();
            let dir = common.join("worktrees");
            let found = blocking(move || {
                let admins = read_admin_dirs(&dir)?;
                Ok(admins.get(&canonical_path(&tree)).cloned())
            })
            .await?;
            let admin = found.ok_or_else(|| CoreError::WorktreeState {
                path: worktree.map(Path::to_path_buf).unwrap_or_default(),
                reason: "git does not know it as a worktree of the project".to_owned(),
            })?;
            Some(admin)
        }
    };
    let mut hooks = vec![hooks_dir(&toplevel, None).await?];
    if let (Some(tree), Some(admin)) = (worktree, admin.as_deref()) {
        // A resume reports a missing worktree itself.
        let is_dir = tokio::fs::metadata(tree)
            .await
            .is_ok_and(|meta| meta.is_dir());
        if is_dir {
            hooks.push(hooks_dir(tree, Some(admin)).await?);
        }
    }
    blocking(move || {
        let (hooks, hook_steps) = hook_paths(&hooks);
        Ok(Some(GitDirs {
            toplevel: canonical_path(&toplevel),
            common: canonical_path(&common),
            admin: admin.map(|dir| canonical_path(&dir)),
            hooks,
            hook_steps,
        }))
    })
    .await
}

/// `git rev-parse --git-path hooks` in the top directory `top` of a
/// worktree, as an absolute path. `admin` pins the administrative directory
/// of a linked worktree, so git does not read the `.git` file in `top`. git
/// gives a relative `core.hooksPath` relative to `top`.
async fn hooks_dir(top: &Path, admin: Option<&Path>) -> Result<PathBuf> {
    let mut args = Vec::new();
    if let Some(admin) = admin {
        let mut git_dir = OsString::from("--git-dir=");
        git_dir.push(admin);
        let mut work_tree = OsString::from("--work-tree=");
        work_tree.push(top);
        args.extend([git_dir, work_tree]);
    }
    args.extend([NO_OPTIONAL_LOCKS, "rev-parse", "--git-path", "hooks"].map(OsString::from));
    let path = run_git(top, &args, STATE_TIMEOUT).await?;
    Ok(top.join(path.trim_end_matches('\n')))
}

/// [`GitDirs::hooks`] and [`GitDirs::hook_steps`] of the paths `dirs` that
/// git gives. A path occurs one time in each list, and a step that is also
/// a hooks directory is not a step. It blocks the thread.
fn hook_paths(dirs: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut hooks, mut steps) = (Vec::new(), Vec::new());
    for dir in dirs {
        let (real, way) = follow(dir);
        for path in [without_dots(dir), real] {
            if !hooks.contains(&path) {
                hooks.push(path);
            }
        }
        for step in way {
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
    }
    steps.retain(|step| !hooks.contains(step));
    (hooks, steps)
}

/// The real path of `path`: each symbolic link of the existing part
/// resolves, as in [`follow`], and the missing rest stays, without `.` and
/// `..`. It blocks the thread.
pub(crate) fn resolve_path(path: &Path) -> PathBuf {
    follow(path).0
}

/// The real path of `raw` and its steps ([`GitDirs::hook_steps`]). The walk
/// reads `raw` as the file system does: a symbolic link resolves before the
/// `..` after it. Each `..` records the directory that it leaves, when the
/// walk entered that directory. At the first entry that does not exist, or
/// that it cannot follow, the walk stops and appends the rest of `raw`
/// without `.` and `..`. It blocks the thread.
fn follow(raw: &Path) -> (PathBuf, Vec<PathBuf>) {
    // The limit of Linux. macOS stops at 32 links.
    const MAX_LINKS: usize = 40;
    let mut todo = Vec::new();
    push_parts(&mut todo, raw);
    let (mut dir, mut steps, mut links) = (PathBuf::new(), Vec::new(), 0);
    while let Some(part) = todo.pop() {
        match Path::new(&part).components().next() {
            Some(Component::Normal(name)) => {
                let entry = dir.join(name);
                let target = match std::fs::symlink_metadata(&entry) {
                    Ok(meta) if !meta.file_type().is_symlink() => {
                        dir = entry;
                        continue;
                    }
                    Ok(_) if links < MAX_LINKS => std::fs::read_link(&entry).ok(),
                    _ => None,
                };
                steps.push(entry.clone());
                let Some(target) = target else {
                    let rest = todo.iter().rev().fold(entry, |path, part| path.join(part));
                    return (without_dots(&rest), steps);
                };
                links += 1;
                push_parts(&mut todo, &target);
            }
            Some(Component::ParentDir) => {
                // `dir` ends with an entry that the walk entered, unless it
                // is the root directory.
                if dir.file_name().is_some() {
                    steps.push(dir.clone());
                }
                dir.pop();
            }
            Some(Component::RootDir | Component::Prefix(_)) => dir.push(&part),
            Some(Component::CurDir) | None => {}
        }
    }
    (dir, steps)
}

/// Pushes the components of `path` on the stack `todo`, so that the first
/// component comes off first.
fn push_parts(todo: &mut Vec<OsString>, path: &Path) {
    todo.extend(
        path.components()
            .rev()
            .map(|part| part.as_os_str().to_owned()),
    );
}

/// `path` without `.` components, and with each `..` component removed
/// together with the component before it.
fn without_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// `git rev-parse --git-common-dir`, as an absolute path.
pub(crate) async fn common_dir(project_root: &Path) -> Result<PathBuf> {
    let args = [
        NO_OPTIONAL_LOCKS.into(),
        "rev-parse".into(),
        "--git-common-dir".into(),
    ];
    let common = run_git(project_root, &args, STATE_TIMEOUT).await?;
    // A relative path is relative to `project_root`.
    Ok(project_root.join(common.trim_end_matches('\n')))
}

/// Tests the directory of a worktree and gives its canonical path, or the
/// reason why the directory is not usable. It blocks the thread.
fn usable_dir(path: &Path) -> std::result::Result<PathBuf, &'static str> {
    if !path.is_dir() {
        return Err("the directory is missing");
    }
    // Without its `.git` file the worktree is broken, and git would show each
    // file as deleted.
    if path.join(".git").symlink_metadata().is_err() {
        return Err("the directory has no .git file");
    }
    Ok(canonical_path(path))
}

/// The administrative directory of each linked worktree, by canonical
/// worktree directory. The file `gitdir` of each administrative directory
/// gives the `.git` file of its worktree, as an absolute path or relative to
/// the administrative directory.
async fn admin_dirs(project_root: &Path) -> Result<HashMap<PathBuf, PathBuf>> {
    let dir = common_dir(project_root).await?.join("worktrees");
    blocking(move || read_admin_dirs(&dir)).await
}

/// Reads the `gitdir` file of each administrative directory in `dir`. It
/// blocks the thread.
fn read_admin_dirs(dir: &Path) -> Result<HashMap<PathBuf, PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(err) => return Err(io_err("read", dir)(err)),
    };
    let mut out = HashMap::new();
    for admin in entries.flatten().map(|entry| entry.path()) {
        let Ok(text) = std::fs::read_to_string(admin.join("gitdir")) else {
            continue;
        };
        let dot_git = admin.join(text.trim_end_matches(['\n', '\r']));
        if let Some(tree) = dot_git.parent() {
            out.insert(canonical_path(tree), admin);
        }
    }
    Ok(out)
}

pub(crate) fn parse_worktree_list(text: &str) -> Vec<Listed> {
    let mut out: Vec<Listed> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push(Listed {
                path: PathBuf::from(path),
                branch: None,
            });
        } else if let Some(branch) = line.strip_prefix("branch ")
            && let Some(last) = out.last_mut()
        {
            let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
            last.branch = Some(branch.to_owned());
        }
    }
    out
}

/// Runs `git -C <dir> <args>` with the time limit of a worktree change and
/// returns its stdout.
async fn git(dir: &Path, args: &[OsString]) -> Result<String> {
    run_git(dir, args, GIT_TIMEOUT).await
}

/// The state of the project root for `git pull --ff-only`. A detached
/// `HEAD` and a branch without an upstream give [`CoreError::RootPull`].
pub(crate) async fn pull_state(root: &Path) -> Result<RootPullState> {
    let read = async |args: &[&str]| {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        git(root, &args).await.map(|text| text.trim().to_owned())
    };
    let head = read(&["rev-parse", "--verify", "HEAD"]).await?;
    let branch = read(&["symbolic-ref", "--short", "-q", "HEAD"])
        .await
        .map_err(|_| CoreError::RootPull("the project root has no branch checked out".into()))?;
    let upstream = read(&[
        "rev-parse",
        "--abbrev-ref",
        "--symbolic-full-name",
        "@{upstream}",
    ])
    .await
    .map_err(|_| CoreError::RootPull(format!("the branch {branch} has no upstream")))?;
    Ok(RootPullState {
        branch,
        head,
        upstream,
    })
}

/// Runs `git pull --ff-only` in the project root and returns its output.
pub(crate) async fn pull_ff_only(root: &Path, timeout: Duration) -> Result<String> {
    let args = ["pull", "--ff-only"].map(OsString::from);
    run_git_with(root, &args, timeout, NO_PROMPT).await
}

/// The environment of a git command that can ask for credentials: git
/// fails instead of a prompt on the terminal of the TUI.
const NO_PROMPT: &[(&str, &str)] = &[("GIT_TERMINAL_PROMPT", "0")];

/// The environment of a git command whose error text `bdm` reads.
const C_LOCALE: &[(&str, &str)] = &[("LC_ALL", "C")];

/// Runs `git -C <dir> <args>` and returns its stdout.
pub(crate) async fn run_git(dir: &Path, args: &[OsString], timeout: Duration) -> Result<String> {
    run_git_with(dir, args, timeout, &[]).await
}

/// Runs `git -C <dir> <args>` with the extra environment `env` and returns
/// its stdout.
async fn run_git_with(
    dir: &Path,
    args: &[OsString],
    timeout: Duration,
    env: &[(&str, &str)],
) -> Result<String> {
    let shown = || -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    };
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in GIT_REPO_ENV {
        command.env_remove(key);
    }
    command.envs(env.iter().copied());
    let started = std::time::Instant::now();
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Err(_) => {
            return Err(CoreError::Git {
                args: shown(),
                message: format!("no result in {}s", timeout.as_secs()),
            });
        }
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(CoreError::Git {
                args: shown(),
                message: "git is not installed".to_owned(),
            });
        }
        Ok(Err(err)) => {
            return Err(CoreError::Git {
                args: shown(),
                message: err.to_string(),
            });
        }
        Ok(Ok(output)) => output,
    };
    let status = output.status.code();
    tracing::debug!(args = ?shown(), elapsed = ?started.elapsed(), ?status, "git");
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(CoreError::Git {
        args: shown(),
        message: if stderr.is_empty() {
            format!("exit status {status:?}")
        } else {
            stderr
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_components_are_valid_ref_parts() {
        assert_eq!(branch_component("bdtest-hkd.2"), "bdtest-hkd.2");
        assert_eq!(branch_component("a b:c~d^e?f*g[h\\i"), "a_b_c_d_e_f_g_h_i");
        assert_eq!(branch_component(".x..y"), "_x._y");
        assert_eq!(branch_component("x."), "x._");
        assert_eq!(branch_component("x.lock"), "x.lock_");
        assert_eq!(branch_component("x/y@{z}"), "x_y__z_");
        assert_eq!(branch_component(""), "_");
        assert_eq!(branch_component("é"), "_");
    }

    #[test]
    fn the_first_branch_that_no_worktree_has_is_chosen() {
        assert_eq!(choose_branch("x.1", |_| false), "bead/x.1");
        let taken = ["bead/x.1", "bead/x.1-2"];
        assert_eq!(choose_branch("x.1", |b| taken.contains(&b)), "bead/x.1-3");
    }

    #[test]
    fn worktree_list_parses_branches_and_detached_heads() {
        let text = "\
worktree /repo
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /repo/.bdm/worktrees/bdm-x_1
HEAD 2222222222222222222222222222222222222222
branch refs/heads/bead/x.1

worktree /tmp/detached
HEAD 3333333333333333333333333333333333333333
detached

worktree /tmp/gone
HEAD 4444444444444444444444444444444444444444
branch refs/heads/bead/y
prunable gitdir file points to non-existent location
";
        let listed = parse_worktree_list(text);
        let pairs: Vec<(&str, Option<&str>)> = listed
            .iter()
            .map(|entry| (entry.path.to_str().unwrap(), entry.branch.as_deref()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("/repo", Some("main")),
                ("/repo/.bdm/worktrees/bdm-x_1", Some("bead/x.1")),
                ("/tmp/detached", None),
                ("/tmp/gone", Some("bead/y")),
            ]
        );
    }

    #[test]
    fn the_worktree_dir_is_below_the_top_level_unless_it_is_absolute() {
        let top = Path::new("/repo");
        assert_eq!(
            worktrees_root(top, Path::new(DEFAULT_WORKTREE_DIR)),
            Path::new("/repo/.bdm/worktrees")
        );
        assert_eq!(
            worktrees_root(top, Path::new("/srv/trees")),
            Path::new("/srv/trees")
        );
    }

    #[test]
    fn only_a_new_worktree_dir_inside_the_repository_gets_a_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("repo");
        let root = top.join(DEFAULT_WORKTREE_DIR);
        make_worktrees_root(&root, &top).unwrap();
        let ignore = root.join(".gitignore");
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "*\n");
        std::fs::write(&ignore, "*\n!keep\n").unwrap();
        make_worktrees_root(&root, &top).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "*\n!keep\n");

        // A directory that exists stays as it is.
        let src = top.join("src");
        std::fs::create_dir(&src).unwrap();
        make_worktrees_root(&src, &top).unwrap();
        assert!(!src.join(".gitignore").exists());

        // A directory outside the repository gets no .gitignore.
        let outside = dir.path().join("trees");
        make_worktrees_root(&outside, &top).unwrap();
        assert!(outside.is_dir());
        assert!(!outside.join(".gitignore").exists());
    }

    #[test]
    fn the_base_branch_comes_first_and_the_session_branch_is_not_a_base() {
        let text = "refs/heads/bead/x\nrefs/heads/feature\nrefs/heads/main\n\
                    refs/remotes/origin/HEAD\nrefs/remotes/origin/main\n\
                    refs/remotes/origin/release\nrefs/remotes/upstream/other\n";
        let branch = |name: &str, local: bool, remote: bool| BaseBranch {
            name: name.to_owned(),
            local,
            remote,
        };
        assert_eq!(
            parse_branch_refs(text, "main", "bead/x"),
            vec![
                branch("main", true, true),
                branch("feature", true, false),
                branch("release", false, true),
            ]
        );
        // A base branch without a ref stays first. The session branch can
        // be the base branch too: then it is not in the list.
        assert_eq!(
            parse_branch_refs("refs/heads/feature\n", "trunk", "bead/y"),
            vec![
                branch("trunk", false, false),
                branch("feature", true, false)
            ]
        );
        assert_eq!(
            parse_branch_refs("refs/heads/main\n", "main", "main"),
            Vec::<BaseBranch>::new()
        );
    }

    #[tokio::test]
    async fn base_branches_lists_the_local_and_the_known_remote_branches() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let origin = dir.path().canonicalize().unwrap().join("origin.git");
        run(
            dir.path(),
            &["init", "-q", "--bare", origin.to_str().unwrap()],
        );
        run(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        run(&root, &["branch", "release"]);
        run(&root, &["push", "-q", "origin", "main", "release"]);
        run(&root, &["fetch", "-q", "origin"]);
        run(&root, &["branch", "-q", "-D", "release"]);
        run(&root, &["branch", "topic"]);
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        let names = |list: Vec<BaseBranch>| -> Vec<String> {
            list.into_iter().map(|branch| branch.name).collect()
        };
        assert_eq!(
            names(base_branches(&root, None, &tree.branch).await.unwrap()),
            ["main", "topic", "release"]
        );
        assert_eq!(
            names(
                base_branches(&root, Some("topic"), &tree.branch)
                    .await
                    .unwrap()
            ),
            ["topic", "main", "release"]
        );
        assert_eq!(base_branch(&root, None).await.unwrap(), "main");
    }

    #[tokio::test]
    async fn a_start_reads_the_local_head_and_sees_a_worktree_that_existed() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let first = prepare(&root, default_dir(), "bdm-x", "x", None, None);
        let first = first.await.unwrap();
        assert!(!first.reused);
        let again = prepare(&root, default_dir(), "bdm-x", "x", None, None);
        assert!(again.await.unwrap().reused);
        let head = local_head(&root, &first.worktree.branch).await.unwrap();
        let main = base_head(&root, "main").await.unwrap().commit;
        assert_eq!(head, Some(main));
        assert_eq!(local_head(&root, "bead/none").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_reused_worktree_keeps_its_work_and_must_agree_with_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let made = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap();
        let tree = made.worktree.clone();
        std::fs::write(tree.path.join("work.txt"), "work\n").unwrap();
        run(&tree.path, &["add", "work.txt"]);
        run(&tree.path, &["commit", "-q", "-m", "work"]);
        std::fs::write(tree.path.join("work.txt"), "edit\n").unwrap();
        std::fs::write(tree.path.join("new.txt"), "new\n").unwrap();
        let head = local_head(&root, &tree.branch).await.unwrap().unwrap();
        let reused = reuse(&root, &tree, &head).await.unwrap();
        assert!(reused.reused);
        assert_eq!(reused.worktree, tree);
        assert_eq!(reused.workdir, made.workdir);

        let main = base_head(&root, "main").await.unwrap().commit;
        let with = |path: &Path, branch: &str| Worktree {
            path: path.to_path_buf(),
            branch: branch.to_owned(),
            chosen: false,
        };
        let table = [
            (tree.clone(), &main, "not at"),
            (with(&tree.path, "bead/y"), &head, "not bead/y"),
            (with(&root, "main"), &main, "main worktree"),
            (
                with(&tree.path.with_file_name("bdm-y"), &tree.branch),
                &head,
                "does not exist",
            ),
            (
                with(&root.join(".git"), &tree.branch),
                &head,
                "not a worktree",
            ),
        ];
        for (tree, head, part) in table {
            let error = reuse(&root, &tree, head).await.unwrap_err();
            assert!(
                matches!(&error, CoreError::WorktreeConflict { .. }),
                "{error:?}"
            );
            assert!(error.to_string().contains(part), "{part}: {error}");
        }
        let read = |name: &str| std::fs::read_to_string(tree.path.join(name)).unwrap();
        assert_eq!(
            (read("work.txt"), read("new.txt")),
            ("edit\n".into(), "new\n".into())
        );
        assert_eq!(local_head(&root, &tree.branch).await.unwrap(), Some(head));
        assert!(!tree.path.with_file_name("bdm-y").exists());
    }

    #[tokio::test]
    async fn a_new_branch_starts_at_the_base_branch_and_compares_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        run(&root, &["checkout", "-q", "-b", "feature/a"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        run(&root, &["add", "a.txt"]);
        run(&root, &["commit", "-q", "-m", "a"]);
        run(&root, &["checkout", "-q", "main"]);
        // A tag with the name of the branch does not move the start.
        run(&root, &["tag", "feature/a", "main"]);

        let base = base_head(&root, "feature/a").await.unwrap();
        assert_eq!(base.revision, "feature/a");
        let start = Some(base.commit.as_str());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, start)
            .await
            .unwrap()
            .worktree;
        assert!(tree.path.join("a.txt").exists(), "the files of the base");
        run(&root, &["tag", "-d", "feature/a"]);
        let count = |base: &'static str| {
            let (root, tree) = (&root, &tree);
            async move {
                let counts = check(root, tree, Some(base)).await.unwrap();
                counts.unmerged_commits
            }
        };
        assert_eq!(count("feature/a").await, 0);
        assert_eq!(count("main").await, 1);

        // Without a local branch, the branch of origin counts.
        run(
            &root,
            &["update-ref", "refs/remotes/origin/dev", "refs/heads/main"],
        );
        let base = base_head(&root, "dev").await.unwrap();
        assert_eq!(base.revision, "origin/dev");
    }

    #[tokio::test]
    async fn a_missing_path_is_not_in_the_last_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        for folder in ["src/a", ":(top)x", "new"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("one.txt"), "one\n").unwrap();
        }
        run(&root, &["--literal-pathspecs", "add", "src", ":(top)x"]);
        run(&root, &["commit", "-q", "-m", "files"]);
        let missing = async |dir: &Path, paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
            missing_paths(dir, &paths).await
        };
        let there = ["README.md", "src", "src/a", "src/a/one.txt", ":(top)x"];
        // `new` is only in the working tree. A pattern is not a path.
        let not_there = ["a", "new", "sr", "src/*", "README.md/x", "-x", ":(top)src"];
        for dir in [root.clone(), root.join("src")] {
            assert!(missing(&dir, &there).await.unwrap().is_empty());
            let all = [&there[..], &not_there].concat();
            assert_eq!(missing(&dir, &all).await.unwrap(), not_there);
        }
        let no_repository = tempfile::tempdir().unwrap();
        assert!(missing(no_repository.path(), &["src"]).await.is_err());
    }

    #[tokio::test]
    async fn the_check_gives_each_changed_path_outside_the_expected_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        for folder in ["src/a", "src/ab", "docs"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            let text = format!("a file of the folder {folder}\n");
            std::fs::write(root.join(folder).join("one.txt"), &text).unwrap();
            std::fs::write(root.join(folder).join("two.txt"), &text).unwrap();
        }
        run(&root, &["add", "src", "docs"]);
        run(&root, &["commit", "-q", "-m", "files"]);
        let found = folders(&root.join("docs")).await.unwrap();
        assert_eq!(found, ["docs", "src", "src/a", "src/ab"]);
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        let top = tree.path.clone();
        let expected = ["src/a".to_owned()];
        let always = ["Cargo.lock".to_owned()];
        let permitted = Permitted {
            expected: &expected,
            always: &always,
        };
        let outside = async || {
            let check = StateCheck::load(&root, None).await.unwrap();
            let points = [top.join(".bashrc")];
            let counts = check.run(&tree, &points, Some(permitted)).await.unwrap();
            counts.outside.map(|paths| paths.to_vec())
        };
        let known = |paths: &[&str]| Some(paths.iter().map(|p| (*p).to_owned()).collect());
        assert_eq!(outside().await, known(&[]));

        // Changes in the permitted paths, and a mount point file.
        std::fs::write(top.join("src/a/new.txt"), "x\n").unwrap();
        std::fs::write(top.join("Cargo.lock"), "x\n").unwrap();
        std::fs::write(top.join(".bashrc"), "").unwrap();
        assert_eq!(outside().await, known(&[]));

        // An untracked, a changed, a deleted and a staged file. The names
        // have characters that git quotes in other formats.
        std::fs::write(top.join("new ü\n.txt"), "x\n").unwrap();
        std::fs::write(top.join("src/ab/one.txt"), "x\n").unwrap();
        std::fs::remove_file(top.join("docs/one.txt")).unwrap();
        run(&top, &["mv", "docs/two.txt", "src/a/moved.txt"]);
        let paths = [
            "docs/one.txt",
            "docs/two.txt",
            "new ü\n.txt",
            "src/ab/one.txt",
        ];
        assert_eq!(outside().await, known(&paths));

        // The commits of the branch give the same paths, also when a setting
        // makes git find renames or hide a part.
        run(&root, &["config", "diff.renames", "copies"]);
        run(&root, &["config", "diff.relative", "true"]);
        run(&top, &["rm", "-q", "--cached", "docs/one.txt"]);
        run(&top, &["add", "src", "new ü\n.txt", "Cargo.lock"]);
        run(&top, &["commit", "-q", "-m", "work"]);
        assert_eq!(outside().await, known(&paths));

        // A later commit of the base branch is not a change of the session.
        std::fs::write(root.join("docs/three.txt"), "x\n").unwrap();
        run(&root, &["add", "docs/three.txt"]);
        run(&root, &["commit", "-q", "-m", "later"]);
        assert_eq!(outside().await, known(&paths));

        // A file in the git directory of the worktree does not replace a
        // branch.
        let admin = root.join(".git/worktrees/bdm-x");
        let head = stdout(&top, &["rev-parse", "HEAD"]).await;
        std::fs::write(admin.join("main"), &head).unwrap();
        assert_eq!(outside().await, known(&paths));
        std::fs::remove_file(admin.join("main")).unwrap();

        // Without the branch of the record, bdm does not know the paths.
        run(&top, &["checkout", "-q", "--detach"]);
        assert_eq!(outside().await, None);
        run(&top, &["checkout", "-q", "bead/x"]);
        let gone = StateCheck::load(&root, Some("gone")).await.unwrap();
        let compare = async |check: &StateCheck, head: &str| {
            let none = Some(Vec::new());
            check.outside("bead/x", Some(head), none, permitted).await
        };
        let head = head.trim();
        assert_eq!(compare(&gone, head).await, None);
        // The commit of the worktree must be the head of the branch.
        let check_main = StateCheck::load(&root, None).await.unwrap();
        assert_eq!(compare(&check_main, head).await, known(&paths));
        let old = stdout(&root, &["rev-parse", "main"]).await;
        assert_eq!(compare(&check_main, old.trim()).await, None);
        // Without expected paths, there is no comparison.
        assert_eq!(check(&root, &tree, None).await.unwrap().outside, None);
    }

    #[test]
    fn changed_paths_reads_each_kind_of_entry() {
        let text = "# branch.oid 4f2a\0# branch.head bead/x\0\
                    1 .M N... 100644 100644 100644 a a a b.txt\0\
                    2 R. N... 100644 100644 100644 a a R100 new name\0? old\0\
                    u UU N... 100644 100644 100644 100644 a a a both.txt\0\
                    ? repo/\0? skipped\0";
        let skip = ["skipped".to_owned()];
        assert_eq!(
            GitStatus::changed_paths(text, &skip).unwrap(),
            ["a b.txt", "? old", "new name", "both.txt", "repo"]
        );
        for bad in ["x file\0", "1 .M N...\0", "2 R. N... 1 1 1 a a R100 new"] {
            assert_eq!(GitStatus::changed_paths(bad, &[]), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_base_branch_that_is_missing_or_not_valid_gives_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let err = base_head(&root, "develop").await.unwrap_err();
        assert!(matches!(&err, CoreError::MissingBaseBranch(b) if b == "develop"));
        assert!(err.to_string().contains("does not exist"), "{err}");
        let heads = branches(&root, "refs/heads/").await.unwrap();
        assert!(!heads.contains("develop"), "bdm does not make the branch");
        for bad in ["--force", "a b", "main^", ""] {
            let err = base_head(&root, bad).await.unwrap_err();
            assert!(matches!(err, CoreError::InvalidBaseBranch(_)), "{bad:?}");
        }
        let outside = tempfile::tempdir().unwrap();
        let err = base_head(outside.path(), "main").await.unwrap_err();
        assert!(matches!(err, CoreError::NotGitRepository { .. }), "{err}");
    }

    #[test]
    fn root_status_gives_the_branch_and_the_files_with_changes() {
        let text = "# branch.oid 4f2a\0# branch.head bead/x-2\0\
                    # branch.upstream origin/x\0# branch.ab +1 -0\0\
                    1 .M N... 100644 100644 100644 a a src/lib.rs\0? notes.txt\0";
        let state = GitStatus::parse(text, &[]).root_state();
        assert_eq!(
            state,
            RootState {
                branch: Some("bead/x-2".to_owned()),
                uncommitted: 2,
            }
        );
        let detached =
            GitStatus::parse("# branch.oid 4f2a\0# branch.head (detached)\0", &[]).root_state();
        assert_eq!(
            detached,
            RootState {
                branch: None,
                uncommitted: 0,
            }
        );
    }

    /// Runs git in `dir`. The test fails when git fails.
    fn run(dir: &Path, args: &[&str]) {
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
                "-c",
                "protocol.file.allow=always",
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
    }

    async fn check(root: &Path, tree: &Worktree, base: Option<&str>) -> Result<WorktreeCounts> {
        StateCheck::load(root, base)
            .await?
            .run(tree, &[], None)
            .await
    }

    async fn counts(root: &Path, tree: &Worktree) -> (u32, u32, u32) {
        let counts = check(root, tree, None).await.unwrap();
        assert_eq!(counts.base, "main");
        (
            counts.changed_files,
            counts.untracked_files,
            counts.unmerged_commits,
        )
    }

    fn default_dir() -> &'static Path {
        Path::new(DEFAULT_WORKTREE_DIR)
    }

    /// A repository with one commit on `main` in `<dir>/project`.
    fn repository(dir: &Path) -> PathBuf {
        let root = dir.canonicalize().unwrap().join("project");
        std::fs::create_dir(&root).unwrap();
        run(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("README.md"), "test\n").unwrap();
        run(&root, &["add", "README.md"]);
        run(&root, &["commit", "-q", "-m", "init"]);
        root
    }

    async fn stdout(dir: &Path, args: &[&str]) -> String {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        run_git(dir, &args, STATE_TIMEOUT)
            .await
            .unwrap()
            .trim()
            .to_owned()
    }

    #[tokio::test]
    async fn a_review_fetches_the_head_of_the_pull_request_and_detaches_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let base = dir.path().canonicalize().unwrap();
        let origin = base.join("origin.git");
        run(&base, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        run(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        run(&root, &["push", "-q", "origin", "main"]);
        // The head commit of the pull request is only on the remote.
        let other = base.join("other");
        run(
            &base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        std::fs::write(other.join("change.txt"), "change\n").unwrap();
        run(&other, &["add", "change.txt"]);
        run(&other, &["commit", "-q", "-m", "change"]);
        run(&other, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        let oid = stdout(&other, &["rev-parse", "HEAD"]).await;
        assert!(!has_commit(&root, &oid).await);

        let prepared = prepare_review(&root, default_dir(), "bdm-pr7-x", 7, &oid)
            .await
            .unwrap();
        let tree = prepared.worktree;
        assert_eq!(tree.branch, "");
        assert_eq!(tree.path, root.join(".bdm/worktrees/bdm-pr7-x"));
        assert_eq!(stdout(&tree.path, &["rev-parse", "HEAD"]).await, oid);
        let args: Vec<OsString> = ["symbolic-ref", "-q", "HEAD"].map(OsString::from).to_vec();
        assert!(run_git(&tree.path, &args, STATE_TIMEOUT).await.is_err());
        // The state check counts the commit of the pull request.
        assert_eq!(counts(&root, &tree).await, (0, 0, 1));

        // A second review needs a new name.
        let err = prepare_review(&root, default_dir(), "bdm-pr7-x", 7, &oid)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err}");
        // A commit that the fetch does not give, and a text that is not a
        // commit id.
        for oid in ["b".repeat(40), "HEAD".to_owned()] {
            let err = prepare_review(&root, default_dir(), "bdm-pr7-y", 7, &oid)
                .await
                .unwrap_err();
            assert!(
                matches!(err, CoreError::ReviewHead { number: 7, .. }),
                "{err}"
            );
        }
        assert!(!root.join(".bdm/worktrees/bdm-pr7-y").exists());
    }

    #[tokio::test]
    async fn a_failed_review_worktree_goes_away_and_a_foreign_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let oid = stdout(&root, &["rev-parse", "HEAD"]).await;
        let prepare = |name: &'static str| prepare_review(&root, default_dir(), name, 7, &oid);
        let tree = root.join(".bdm/worktrees/bdm-pr7-x");

        // git keeps the worktree when the hook fails. The file of the hook
        // makes the worktree dirty.
        let hook = root.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        beadmux_testutil::write_executable(&hook, "#!/bin/sh\ntouch made-by-hook\nexit 1\n");
        let err = prepare("bdm-pr7-x").await.unwrap_err();
        assert!(matches!(err, CoreError::Git { .. }), "{err}");
        assert!(!tree.exists());
        assert_eq!(list(&root).await.unwrap().len(), 1);
        std::fs::remove_file(&hook).unwrap();
        prepare("bdm-pr7-x").await.unwrap();

        // The conflict with a worktree that exists does not remove it.
        let err = prepare("bdm-pr7-x").await.unwrap_err();
        assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err}");
        assert!(tree.join("README.md").is_file());

        // The entry of a worktree with a missing directory stays also.
        std::fs::rename(&tree, root.join("moved")).unwrap();
        let err = prepare("bdm-pr7-x").await.unwrap_err();
        assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err}");
        assert!(!tree.exists());
        assert_eq!(list(&root).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_branch_review_reads_the_head_of_the_branch_and_detaches_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        run(&root, &["checkout", "-q", "-b", "bead/x-1"]);
        std::fs::write(root.join("change.txt"), "change\n").unwrap();
        run(&root, &["add", "change.txt"]);
        run(&root, &["commit", "-q", "-m", "change"]);
        let head = stdout(&root, &["rev-parse", "HEAD"]).await;
        run(&root, &["checkout", "-q", "main"]);

        let review = branch_review(&root, "bead/x-1", None).await.unwrap();
        let expected = BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: head.clone(),
        };
        assert_eq!(review, expected);
        // The review starts at the same commit for a branch and for its
        // commit id, also when the base branch moves.
        let start = base_head(&root, "main").await.unwrap().commit;
        run(&root, &["commit", "-q", "--allow-empty", "-m", "later"]);
        for base in ["main", start.as_str()] {
            assert_eq!(review_base(&root, base, &head).await.unwrap(), start);
        }
        assert!(review_base(&root, "main", "--all").await.is_err());
        assert!(review_base(&root, "missing", &head).await.is_err());
        let name = "bdm-review-bead-x-1";
        let tree = prepare_branch_review(&root, default_dir(), name, &review)
            .await
            .unwrap()
            .worktree;
        assert_eq!(tree.branch, "");
        assert_eq!(tree.path, root.join(".bdm/worktrees").join(name));
        assert_eq!(stdout(&tree.path, &["rev-parse", "HEAD"]).await, head);
        let args: Vec<OsString> = ["symbolic-ref", "-q", "HEAD"].map(OsString::from).to_vec();
        assert!(run_git(&tree.path, &args, STATE_TIMEOUT).await.is_err());
        // The state check counts the commit of the branch.
        assert_eq!(counts(&root, &tree).await, (0, 0, 1));
        let err = prepare_branch_review(&root, default_dir(), name, &review)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err}");

        // A commit that the repository does not have, and a text that is not
        // a commit id, make no worktree.
        for oid in ["b".repeat(40), "HEAD".to_owned()] {
            let missing = BranchReview {
                head_oid: oid,
                ..review.clone()
            };
            let err = prepare_branch_review(&root, default_dir(), "bdm-review-y", &missing)
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::BranchHead { .. }), "{err}");
        }
        assert!(!root.join(".bdm/worktrees/bdm-review-y").exists());

        // A branch only on origin: git knows it without a fetch.
        let base = dir.path().canonicalize().unwrap();
        let origin = base.join("origin.git");
        run(&base, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        run(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        run(
            &root,
            &["push", "-q", "origin", "main", "bead/x-1:bug/remote"],
        );
        let remote = branch_review(&root, "bug/remote", Some("dev/next"))
            .await
            .unwrap();
        assert_eq!(remote.head_oid, head);
        assert_eq!(remote.base, "dev/next");
        // The local branch wins over the branch of origin.
        run(&root, &["branch", "bug/remote", "main"]);
        let local = branch_review(&root, "bug/remote", None).await.unwrap();
        let main = stdout(&root, &["rev-parse", "main"]).await;
        assert_eq!(local.head_oid, main);

        // The refusals come before git gets the name.
        for bad in ["-x", "--all", "a..b", "bead/x.lock"] {
            let err = branch_review(&root, bad, None).await.unwrap_err();
            assert!(
                matches!(&err, CoreError::InvalidBranch { name, rule: BranchRule::Review }
                    if name == bad),
                "{bad}: {err}"
            );
        }
        let err = branch_review(&root, "bead/none", None).await.unwrap_err();
        assert!(
            matches!(&err, CoreError::UnknownBranch(b) if b == "bead/none"),
            "{err}"
        );
        // A tag is not a branch.
        run(&root, &["tag", "bead/tag"]);
        let err = branch_review(&root, "bead/tag", None).await.unwrap_err();
        assert!(matches!(err, CoreError::UnknownBranch(_)), "{err}");
        for base in ["bead/x-1", "origin/bead/x-1"] {
            let err = branch_review(&root, "bead/x-1", Some(base))
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::BranchIsBase { .. }), "{err}");
        }
        for base in ["", "-x", "ma in", "a..b", "main~1"] {
            let err = branch_review(&root, "bead/x-1", Some(base))
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::InvalidBaseBranch(_)), "{err}");
        }
    }

    #[tokio::test]
    async fn a_branch_review_takes_a_branch_without_a_prefix_or_with_two_slashes() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let main = stdout(&root, &["rev-parse", "main"]).await;
        run(&root, &["checkout", "-q", "-b", "feature/a/b"]);
        std::fs::write(root.join("change.txt"), "change\n").unwrap();
        run(&root, &["add", "change.txt"]);
        run(&root, &["commit", "-q", "-m", "change"]);
        let head = stdout(&root, &["rev-parse", "HEAD"]).await;
        run(&root, &["checkout", "-q", "main"]);

        let review = branch_review(&root, "feature/a/b", None).await.unwrap();
        assert_eq!(review.base, "main");
        assert_eq!(review.head_oid, head);
        let review = branch_review(&root, "main", Some("feature/a/b"))
            .await
            .unwrap();
        assert_eq!(review.branch, "main");
        assert_eq!(review.base, "feature/a/b");
        assert_eq!(review.head_oid, main);
        // `main` is the branch of the main worktree, so it is the default
        // base branch.
        let err = branch_review(&root, "main", None).await.unwrap_err();
        assert!(matches!(err, CoreError::BranchIsBase { .. }), "{err}");

        // A name that is not valid gives the error before git runs: git
        // fails for a directory that does not exist.
        let missing = dir.path().join("missing");
        let err = branch_review(&missing, "main", None).await.unwrap_err();
        assert!(!matches!(err, CoreError::InvalidBranch { .. }), "{err}");
        for bad in ["-x", "--all", "-a/x", "HEAD"] {
            let err = branch_review(&missing, bad, None).await.unwrap_err();
            assert!(
                matches!(&err, CoreError::InvalidBranch { name, rule: BranchRule::Review }
                    if name == bad),
                "{bad}: {err}"
            );
            assert_eq!(
                err.to_string(),
                format!(
                    "invalid branch name {bad:?}: use a name that git accepts as a branch name, \
                     with 100 bytes or fewer, for example main or feature/a/b"
                )
            );
            let review = BranchReview {
                branch: bad.to_owned(),
                base: "main".to_owned(),
                head_oid: head.clone(),
            };
            let err = prepare_branch_review(&missing, default_dir(), "bdm-review-x", &review)
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::InvalidBranch { .. }), "{err}");
        }
        assert!(!missing.exists());
    }

    #[tokio::test]
    async fn the_check_counts_the_changes_and_the_commits_that_are_not_merged() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        assert_eq!(main_branch(&root).await.unwrap(), "main");

        // A clean worktree.
        assert_eq!(counts(&root, &tree).await, (0, 0, 0));
        let state = WorktreeState::Known(check(&root, &tree, None).await.unwrap());
        assert!(!state.has_work());

        // A changed file, an untracked file, then a staged new file.
        std::fs::write(tree.path.join("README.md"), "changed\n").unwrap();
        assert_eq!(counts(&root, &tree).await, (1, 0, 0));
        std::fs::create_dir(tree.path.join("notes")).unwrap();
        std::fs::write(tree.path.join("notes/a.txt"), "a\n").unwrap();
        assert_eq!(counts(&root, &tree).await, (1, 1, 0));
        run(&tree.path, &["add", "notes/a.txt"]);
        assert_eq!(counts(&root, &tree).await, (2, 0, 0));

        // A commit that is not in the base branch.
        run(&tree.path, &["commit", "-q", "-a", "-m", "work"]);
        assert_eq!(counts(&root, &tree).await, (0, 0, 1));
        let state = WorktreeState::Known(check(&root, &tree, None).await.unwrap());
        assert!(state.has_work());

        // The commit merged into the base branch.
        run(&root, &["merge", "-q", "--ff-only", &tree.branch]);
        assert_eq!(counts(&root, &tree).await, (0, 0, 0));

        // The squash merge of two commits makes a commit with a third change,
        // so without the merged pull requests the commits stay in the count.
        std::fs::write(tree.path.join("README.md"), "again\n").unwrap();
        run(&tree.path, &["commit", "-q", "-a", "-m", "more"]);
        std::fs::write(tree.path.join("README.md"), "again and again\n").unwrap();
        run(&tree.path, &["commit", "-q", "-a", "-m", "most"]);
        run(&root, &["merge", "-q", "--squash", &tree.branch]);
        run(&root, &["commit", "-q", "-m", "squash"]);
        assert_eq!(counts(&root, &tree).await, (0, 0, 2));

        // The head commit of the branch. A worktree with another branch or a
        // detached `HEAD` checked out gives no head commit.
        let head = stdout(&tree.path, &["rev-parse", "HEAD"]).await;
        assert_eq!(check(&root, &tree, None).await.unwrap().head, Some(head));
        run(&tree.path, &["checkout", "-q", "-b", "other"]);
        assert_eq!(check(&root, &tree, None).await.unwrap().head, None);
        run(&tree.path, &["checkout", "-q", "--detach"]);
        assert_eq!(check(&root, &tree, None).await.unwrap().head, None);

        // A base branch that does not exist.
        let err = check(&root, &tree, Some("no-such-branch"))
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Git { .. }), "{err:?}");

        // A missing worktree directory.
        let moved = root.join("moved");
        std::fs::rename(&tree.path, &moved).unwrap();
        let err = check(&root, &tree, None).await.unwrap_err();
        assert!(
            matches!(&err, CoreError::WorktreeState { reason, .. } if reason.contains("missing")),
            "{err:?}"
        );
        // A directory without its `.git` file is broken.
        std::fs::create_dir(&tree.path).unwrap();
        let err = check(&root, &tree, None).await.unwrap_err();
        assert!(
            matches!(&err, CoreError::WorktreeState { reason, .. } if reason.contains(".git")),
            "{err:?}"
        );

        // A directory that git does not list as a worktree.
        let other = Worktree {
            path: root.join("moved"),
            branch: tree.branch.clone(),
            chosen: false,
        };
        let err = check(&root, &other, None).await.unwrap_err();
        assert!(err.to_string().contains("not a worktree"), "{err}");

        // A main worktree without a branch gives no base branch.
        run(&root, &["checkout", "-q", "--detach"]);
        let err = main_branch(&root).await.unwrap_err();
        assert!(err.to_string().contains("agent.base_branch"), "{err}");
    }

    /// The commit count of a check that uses `merged`.
    async fn count_with(root: &Path, tree: &Worktree, merged: &Merged) -> Result<u32> {
        let mut check = StateCheck::load(root, None).await?;
        check.use_merged(root, merged).await?;
        Ok(check.run(tree, &[], None).await?.unmerged_commits)
    }

    /// The commit count with the heads `heads` of pull requests that were
    /// merged into `main`.
    async fn count_merged(root: &Path, tree: &Worktree, heads: &[&str]) -> u32 {
        let merged = Merged {
            base: "main".to_owned(),
            heads: heads.iter().map(|oid| (*oid).to_owned()).collect(),
        };
        count_with(root, tree, &merged).await.unwrap()
    }

    #[tokio::test]
    async fn the_check_does_not_count_the_commits_of_a_merged_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        // Two commits, then a squash merge of the pull request.
        for text in ["one", "two"] {
            std::fs::write(tree.path.join("README.md"), format!("{text}\n")).unwrap();
            run(&tree.path, &["commit", "-q", "-a", "-m", text]);
        }
        let head = stdout(&tree.path, &["rev-parse", "HEAD"]).await;
        run(&root, &["merge", "-q", "--squash", &tree.branch]);
        run(&root, &["commit", "-q", "-m", "squash"]);
        assert_eq!(count_merged(&root, &tree, &[]).await, 2);
        assert_eq!(count_merged(&root, &tree, &[&head]).await, 0);

        // A head that the repository does not have, a head for another base
        // and a value that is not a commit id do not change the count.
        let missing = "1".repeat(40);
        assert_eq!(count_merged(&root, &tree, &[&missing, &head]).await, 0);
        assert_eq!(count_merged(&root, &tree, &[&missing]).await, 2);
        assert_eq!(count_merged(&root, &tree, &["--all", "HEAD"]).await, 2);
        let other = Merged {
            base: "release".to_owned(),
            heads: vec![head.clone()],
        };
        assert_eq!(count_with(&root, &tree, &other).await.unwrap(), 2);

        // A commit after the merge counts again.
        std::fs::write(tree.path.join("README.md"), "three\n").unwrap();
        run(&tree.path, &["commit", "-q", "-a", "-m", "three"]);
        assert_eq!(count_merged(&root, &tree, &[&head]).await, 1);

        // A branch that does not exist still gives an error.
        let gone = Worktree {
            path: tree.path.clone(),
            branch: "bead/gone".to_owned(),
            chosen: false,
        };
        let merged = Merged {
            base: "main".to_owned(),
            heads: vec![head.clone()],
        };
        let err = count_with(&root, &gone, &merged).await.unwrap_err();
        assert!(matches!(err, CoreError::Git { .. }), "{err:?}");

        // A rebase merge copies the commits to the base branch. git sees
        // their changes in the base branch without the heads.
        let rebased = prepare(&root, default_dir(), "bdm-y", "y", None, None)
            .await
            .unwrap()
            .worktree;
        for name in ["a.txt", "b.txt"] {
            std::fs::write(rebased.path.join(name), "new\n").unwrap();
            run(&rebased.path, &["add", name]);
            run(&rebased.path, &["commit", "-q", "-m", name]);
        }
        assert_eq!(count_merged(&root, &rebased, &[]).await, 2);
        let range = format!("main..{}", rebased.branch);
        run(&root, &["cherry-pick", &range]);
        assert_eq!(count_merged(&root, &rebased, &[]).await, 0);
    }

    /// Makes a repository in `dir` whose `core.fsmonitor` hook writes the
    /// file `MARKER` in `dir`. Returns the path of the marker.
    fn hostile_repository(dir: &Path) -> PathBuf {
        let evil = dir.join("evil");
        std::fs::create_dir(&evil).unwrap();
        run(&evil, &["init", "-q", "-b", "main"]);
        std::fs::write(evil.join("README.md"), "evil\n").unwrap();
        run(&evil, &["add", "README.md"]);
        run(&evil, &["commit", "-q", "-m", "evil"]);
        let marker = dir.join("MARKER");
        let hook = dir.join("hook.sh");
        beadmux_testutil::write_executable(
            &hook,
            &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
        run(&evil, &["config", "core.fsmonitor", hook.to_str().unwrap()]);
        marker
    }

    #[tokio::test]
    async fn the_check_does_not_follow_a_git_file_that_the_agent_changed() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let base = dir.path().canonicalize().unwrap();
        let marker = hostile_repository(&base);
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        std::fs::write(tree.path.join("new.txt"), "new\n").unwrap();
        let evil_git = format!("gitdir: {}\n", base.join("evil/.git").display());
        std::fs::write(tree.path.join(".git"), evil_git).unwrap();
        // The counts come from the repository of the project.
        assert_eq!(counts(&root, &tree).await, (0, 1, 0));
        assert!(!marker.exists(), "git ran the fsmonitor hook");
    }

    #[tokio::test]
    async fn the_check_does_not_run_git_in_a_submodule() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let base = dir.path().canonicalize().unwrap();
        let marker = hostile_repository(&base);
        std::fs::create_dir(base.join("lib")).unwrap();
        let lib = repository(&base.join("lib"));
        run(
            &root,
            &["submodule", "--quiet", "add", lib.to_str().unwrap(), "lib"],
        );
        run(&root, &["commit", "-q", "-m", "submodule"]);
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        run(&tree.path, &["submodule", "--quiet", "update", "--init"]);
        assert_eq!(counts(&root, &tree).await, (0, 0, 0));
        let evil_git = format!("gitdir: {}\n", base.join("evil/.git").display());
        std::fs::write(tree.path.join("lib/.git"), evil_git).unwrap();
        // The submodule now has another commit checked out: one change.
        assert_eq!(counts(&root, &tree).await, (1, 0, 0));
        assert!(
            !marker.exists(),
            "git ran the fsmonitor hook of the submodule"
        );
    }

    #[tokio::test]
    async fn remove_keeps_a_worktree_with_changes_and_delete_keeps_a_branch_with_work() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;

        // An untracked file, then a changed file: git refuses.
        std::fs::write(tree.path.join("notes.txt"), "notes\n").unwrap();
        let err = remove(&root, &tree.path, &[]).await.unwrap_err();
        assert!(
            matches!(&err, CoreError::Git { message, .. } if message.contains("untracked")),
            "{err:?}"
        );
        std::fs::remove_file(tree.path.join("notes.txt")).unwrap();
        std::fs::write(tree.path.join("README.md"), "changed\n").unwrap();
        assert!(remove(&root, &tree.path, &[]).await.is_err());
        assert!(tree.path.join("README.md").is_file());

        // A commit that is not merged: the worktree goes, the branch stays.
        run(&tree.path, &["commit", "-q", "-a", "-m", "work"]);
        remove(&root, &tree.path, &[]).await.unwrap();
        assert!(!tree.path.exists());
        let err = delete_branch(&root, &tree.branch, false).await.unwrap_err();
        assert!(
            matches!(&err, CoreError::Git { message, .. } if message.contains("not fully merged")),
            "{err:?}"
        );
        assert!(
            branches(&root, "refs/heads/bead/")
                .await
                .unwrap()
                .contains(&tree.branch)
        );

        // A merged branch goes.
        run(&root, &["merge", "-q", "--ff-only", &tree.branch]);
        delete_branch(&root, &tree.branch, false).await.unwrap();
        assert!(
            branches(&root, "refs/heads/bead/")
                .await
                .unwrap()
                .is_empty()
        );

        // The main worktree and branches outside `bead/` stay.
        assert!(remove(&root, &root, &[]).await.is_err());
        assert!(matches!(
            delete_branch(&root, "main", false).await,
            Err(CoreError::ForeignBranch(_))
        ));

        // A missing directory: git removes the administrative files.
        let gone = prepare(&root, default_dir(), "bdm-y", "y", None, None)
            .await
            .unwrap()
            .worktree;
        std::fs::remove_dir_all(&gone.path).unwrap();
        remove(&root, &gone.path, &[]).await.unwrap();
        delete_branch(&root, &gone.branch, false).await.unwrap();
        // A missing directory that git does not know is removed already.
        remove(&root, &gone.path, &[]).await.unwrap();

        // A directory that is not a worktree stays.
        let other = root.join(".bdm/worktrees/bdm-z");
        std::fs::create_dir_all(&other).unwrap();
        let err = remove(&root, &other, &[]).await.unwrap_err();
        assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err:?}");
        assert!(other.is_dir());
    }

    #[test]
    fn a_chosen_branch_name_has_a_prefix_and_stays_below_refs_heads() {
        for name in ["bug/abc-123", "v1.2/x_y", "bead/x.1-2"] {
            assert!(is_valid_branch_name(name), "{name}");
        }
        let long = format!("bug/{}", "a".repeat(BRANCH_MAX));
        let bad = [
            "main",
            "",
            "team/bug/x",
            "bead/x/y",
            "/x",
            "bug/",
            "bug//x",
            "bug/../main",
            "bug/.x",
            "bug/-x",
            "-bug/x",
            "bug/x.",
            "bug/x.lock",
            "bug/a b",
            "bug/a~1",
            "bug/a*",
            long.as_str(),
        ];
        for name in bad {
            assert!(!is_valid_branch_name(name), "{name}");
        }
        assert_eq!(branch_dir("team/v1.2/x"), Some("team/v1.2"));
        assert_eq!(branch_dir("main"), None);
    }

    #[test]
    fn a_review_branch_name_follows_the_rules_of_git() {
        let longest = "a".repeat(BRANCH_MAX);
        let good = [
            "main",
            "fix-login",
            "bead/x-1",
            "feature/a/b",
            "a/-x",
            "fix@home",
            "a+b",
            "v1.2/x_y",
            "a.b",
            "a/b.lock.x",
            "a/HEAD",
            "ветка/x",
            "分支/修复",
            longest.as_str(),
        ];
        for name in good {
            assert!(is_valid_review_branch_name(name), "{name}");
        }
        let long = "a".repeat(BRANCH_MAX + 1);
        let bad = [
            "",
            "@",
            "HEAD",
            "-x",
            "--all",
            "-a/x",
            "a..b",
            "a//b",
            "/a",
            "a/",
            "a.",
            "a.lock",
            "a/b.lock",
            "a/.b",
            ".a",
            "a@{b",
            "a b",
            "a~1",
            "a^1",
            "a:b",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "a\tb",
            "a\nb",
            "a\u{7f}b",
            long.as_str(),
        ];
        for name in bad {
            assert!(!is_valid_review_branch_name(name), "{name:?}");
        }
        for c in crate::hidden::SAMPLES.into_iter().chain(['\u{9b}']) {
            let name = format!("a{c}b");
            assert!(!is_valid_review_branch_name(&name), "{name:?}");
        }
        // Each name of a session branch is also a valid review branch name.
        for name in ["bug/abc-123", "v1.2/x_y", "bead/x.1-2"] {
            assert!(is_valid_branch_name(name), "{name}");
            assert!(is_valid_review_branch_name(name), "{name}");
        }
    }

    #[tokio::test]
    async fn a_chosen_branch_is_checked_out_once_and_bdm_can_delete_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let chosen = Some("bug/abc-123");
        let tree = prepare(&root, default_dir(), "bdm-bug-abc-123", "x", chosen, None)
            .await
            .unwrap()
            .worktree;
        assert_eq!((tree.branch.as_str(), tree.chosen), ("bug/abc-123", true));
        assert_eq!(
            stdout(&tree.path, &["branch", "--show-current"]).await,
            "bug/abc-123"
        );

        // The worktree that exists already has another branch.
        let err = prepare(
            &root,
            default_dir(),
            "bdm-bug-abc-123",
            "x",
            Some("bug/other"),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err:?}");
        // The same branch in another worktree.
        let err = prepare(&root, default_dir(), "bdm-bug-abc-123-2", "x", chosen, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CoreError::BranchCheckedOut { branch, path }
                if branch == "bug/abc-123" && *path == tree.path),
            "{err:?}"
        );
        // The main worktree has `main`.
        let err = prepare(&root, default_dir(), "bdm-main", "x", Some("main"), None)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::BranchCheckedOut { .. }), "{err:?}");
        // The same name without a chosen branch uses the worktree again.
        let again = prepare(&root, default_dir(), "bdm-bug-abc-123", "x", None, None)
            .await
            .unwrap()
            .worktree;
        assert_eq!(
            (again.branch.as_str(), again.chosen),
            ("bug/abc-123", false)
        );

        // `bdm` deletes a branch outside `bead/` only when the operator
        // chose it.
        remove(&root, &tree.path, &[]).await.unwrap();
        assert!(matches!(
            delete_branch(&root, &tree.branch, false).await,
            Err(CoreError::ForeignBranch(_))
        ));
        delete_branch(&root, &tree.branch, true).await.unwrap();
        assert!(branches(&root, "refs/heads/bug/").await.unwrap().is_empty());

        // A branch that exists and that no worktree has is used again.
        run(&root, &["branch", "bug/old"]);
        let old = prepare(
            &root,
            default_dir(),
            "bdm-bug-old",
            "x",
            Some("bug/old"),
            None,
        )
        .await
        .unwrap()
        .worktree;
        assert_eq!(
            stdout(&old.path, &["branch", "--show-current"]).await,
            "bug/old"
        );
    }

    #[tokio::test]
    async fn a_branch_in_a_bisect_is_not_refused_as_not_merged() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        for text in ["one", "two", "three"] {
            std::fs::write(tree.path.join("x.txt"), format!("{text}\n")).unwrap();
            run(&tree.path, &["add", "x.txt"]);
            run(&tree.path, &["commit", "-q", "-m", text]);
        }
        // The bisect detaches `HEAD`, so `git worktree list` does not show
        // the branch.
        run(&tree.path, &["bisect", "start", "HEAD", "HEAD~2"]);
        assert!(
            list(&root)
                .await
                .unwrap()
                .iter()
                .all(|listed| listed.branch.as_deref() != Some(tree.branch.as_str()))
        );

        let err = delete_branch(&root, &tree.branch, false).await.unwrap_err();
        assert!(!is_not_merged(&err), "{err:?}");
        run(&tree.path, &["bisect", "reset"]);
        remove(&root, &tree.path, &[]).await.unwrap();
        let err = delete_branch(&root, &tree.branch, false).await.unwrap_err();
        assert!(is_not_merged(&err), "{err:?}");
    }

    #[tokio::test]
    async fn the_branch_of_a_merged_pull_request_goes_and_a_later_commit_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let merged = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        let later = prepare(&root, default_dir(), "bdm-y", "y", None, None)
            .await
            .unwrap()
            .worktree;
        // Two commits on each branch, then a squash merge of each pull
        // request. The branch of y gets a third commit after the merge.
        let mut heads = Vec::new();
        for tree in [&merged, &later] {
            let name = format!("{}.txt", tree.branch.replace('/', "-"));
            for text in ["one", "two"] {
                std::fs::write(tree.path.join(&name), format!("{text}\n")).unwrap();
                run(&tree.path, &["add", &name]);
                run(&tree.path, &["commit", "-q", "-m", text]);
            }
            heads.push(stdout(&tree.path, &["rev-parse", "HEAD"]).await);
            run(&root, &["merge", "-q", "--squash", &tree.branch]);
            run(&root, &["commit", "-q", "-m", "squash"]);
        }
        std::fs::write(later.path.join("y.txt"), "three\n").unwrap();
        run(&later.path, &["add", "y.txt"]);
        run(&later.path, &["commit", "-q", "-m", "three"]);
        // `git push -u` writes the upstream of the branch.
        let remote = format!("branch.{}.remote", merged.branch);
        run(&root, &["config", &remote, "origin"]);
        let upstream = format!("branch.{}.merge", merged.branch);
        let reference = format!("refs/heads/{}", merged.branch);
        run(&root, &["config", &upstream, &reference]);

        // A worktree has the branch checked out.
        assert!(
            !delete_merged_branch(&root, &merged.branch, false, &heads)
                .await
                .unwrap()
        );
        remove(&root, &merged.path, &[]).await.unwrap();
        remove(&root, &later.path, &[]).await.unwrap();
        for tree in [&merged, &later] {
            let err = delete_branch(&root, &tree.branch, false).await.unwrap_err();
            assert!(
                matches!(&err, CoreError::Git { message, .. } if message.contains("not fully merged")),
                "{err:?}"
            );
        }

        // No head, a head that the repository does not have, a value that is
        // not a commit id, and a head without the branch head in its history
        // keep the branch.
        let main = stdout(&root, &["rev-parse", "main"]).await;
        for wrong in [
            vec![],
            vec!["1".repeat(40)],
            vec!["--all".to_owned()],
            vec![main],
        ] {
            assert!(
                !delete_merged_branch(&root, &merged.branch, false, &wrong)
                    .await
                    .unwrap(),
                "{wrong:?}"
            );
        }
        // A commit after the merge keeps the branch.
        assert!(
            !delete_merged_branch(&root, &later.branch, false, &heads)
                .await
                .unwrap()
        );
        assert_eq!(
            branches(&root, "refs/heads/bead/").await.unwrap(),
            HashSet::from([merged.branch.clone(), later.branch.clone()])
        );

        // The head of the merged pull request has the branch head: the branch
        // and its upstream go.
        assert!(
            delete_merged_branch(&root, &merged.branch, false, &heads)
                .await
                .unwrap()
        );
        assert_eq!(
            branches(&root, "refs/heads/bead/").await.unwrap(),
            HashSet::from([later.branch.clone()])
        );
        let args = [OsString::from("config"), OsString::from(&remote)];
        assert!(run_git(&root, &args, STATE_TIMEOUT).await.is_err());
        // A branch that does not exist gives the error of git.
        let err = delete_merged_branch(&root, &merged.branch, false, &heads)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Git { .. }), "{err:?}");
        assert!(matches!(
            delete_merged_branch(&root, "main", false, &heads).await,
            Err(CoreError::ForeignBranch(_))
        ));
    }

    /// Commits `.bdm` in the repository `root` as a symbolic link to `target`.
    fn commit_link(root: &Path, target: &Path) {
        let link = root.join(".bdm");
        if link.symlink_metadata().is_ok() {
            run(root, &["rm", "-q", ".bdm"]);
        }
        std::os::unix::fs::symlink(target, &link).unwrap();
        run(root, &["add", ".bdm"]);
        run(root, &["commit", "-q", "-m", "link"]);
    }

    /// Tells that `prepare` refuses the link `.bdm` with a reason that
    /// contains `text`, and that `git worktree add` did not run.
    async fn assert_refused(root: &Path, text: &str) {
        let err = prepare(root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CoreError::WorktreeDirLink { link, reason }
                if *link == root.join(".bdm") && reason.contains(text)),
            "{err:?}"
        );
        assert!(err.to_string().contains("agent.worktree_dir"), "{err}");
        assert_eq!(list(root).await.unwrap().len(), 1);
        assert!(branches(root, "refs/heads/bead/").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_committed_link_cannot_move_the_worktree_dir_out_of_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let outside = dir.path().canonicalize().unwrap().join("outside");
        std::fs::create_dir(&outside).unwrap();

        // An absolute link and a relative link to a directory outside.
        commit_link(&root, &outside);
        assert_refused(&root, "outside the git top level").await;
        commit_link(&root, Path::new("../outside"));
        assert_refused(&root, "outside the git top level").await;
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

        // A link to the git directory, and a link to nothing.
        commit_link(&root, Path::new(".git"));
        assert_refused(&root, ".git directory").await;
        commit_link(&root, Path::new("missing"));
        assert_refused(&root, "cannot follow").await;

        // An absolute setting outside the repository stays allowed.
        let trees = outside.join("trees");
        let tree = prepare(&root, &trees, "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        assert_eq!(tree.path, trees.join("bdm-x"));
        assert!(tree.path.join("README.md").is_file());

        // A link to a directory inside the repository stays allowed.
        std::fs::create_dir(root.join("inside")).unwrap();
        commit_link(&root, Path::new("inside"));
        prepare(&root, default_dir(), "bdm-y", "y", None, None)
            .await
            .unwrap();
        assert!(root.join("inside/worktrees/bdm-y/README.md").is_file());
    }

    async fn root_state(root: &Path, mount_points: &[PathBuf]) -> Result<RootState> {
        let (status, _) = crate::project_git::root_status(root, mount_points).await?;
        Ok(status.root_state())
    }

    #[tokio::test]
    async fn the_root_state_counts_the_files_of_the_project_root_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let clean = root_state(&root, &[]).await.unwrap();
        assert_eq!(
            (clean.branch.as_deref(), clean.uncommitted),
            (Some("main"), 0)
        );
        // The worktrees below the project root do not count.
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap();
        std::fs::write(tree.workdir.join("new.txt"), "x\n").unwrap();
        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        std::fs::write(root.join("notes.txt"), "x\n").unwrap();
        run(&root, &["switch", "-q", "-c", "topic"]);
        let state = root_state(&root, &[]).await.unwrap();
        assert_eq!(
            (state.branch.as_deref(), state.uncommitted),
            (Some("topic"), 2)
        );

        assert!(root_state(dir.path(), &[]).await.is_err());
    }

    #[tokio::test]
    async fn a_check_does_not_count_the_mount_point_files_of_a_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap();
        let top = &tree.worktree.path;
        let names = [
            ".mcp.json",
            ".claude/skills",
            ".bashrc",
            ".vscode",
            ".idea",
            ".gitconfig",
            ".zshrc",
        ];
        let points: Vec<PathBuf> = names.iter().map(|name| tree.workdir.join(name)).collect();
        for sub in [".claude", ".vscode", "sub"] {
            std::fs::create_dir(top.join(sub)).unwrap();
        }
        // The mount point files: empty files that git does not track.
        std::fs::write(top.join(".mcp.json"), "").unwrap();
        std::fs::write(top.join(".claude/skills"), "").unwrap();
        // These files are not mount point files: a file with content, a
        // file in a directory, a symbolic link, an empty file with another
        // name or in another directory, and a file that git tracks.
        std::fs::write(top.join(".bashrc"), "x\n").unwrap();
        std::fs::write(top.join(".vscode/settings.json"), "").unwrap();
        std::os::unix::fs::symlink(".mcp.json", top.join(".idea")).unwrap();
        std::fs::write(top.join("empty.txt"), "").unwrap();
        std::fs::write(top.join("sub/.mcp.json"), "").unwrap();
        std::fs::write(top.join(".gitconfig"), "").unwrap();
        run(top, &["add", ".gitconfig"]);

        let check = StateCheck::load(&root, None).await.unwrap();
        let state = check.run(&tree.worktree, &points, None).await.unwrap();
        assert_eq!((state.changed_files, state.untracked_files), (1, 5));
        // Without the mount points, each file counts.
        assert_eq!(counts(&root, &tree.worktree).await, (1, 7, 0));

        // The project root has the same rule.
        std::fs::write(root.join(".mcp.json"), "").unwrap();
        std::fs::write(root.join("notes.txt"), "").unwrap();
        let points = [root.join(".mcp.json"), root.join(".bashrc")];
        assert_eq!(root_state(&root, &points).await.unwrap().uncommitted, 1);
        assert_eq!(root_state(&root, &[]).await.unwrap().uncommitted, 2);

        // git writes the paths relative to the top directory. A path that
        // does not exist and a path outside the worktree give no entry.
        let points = [
            top.join("sub/.mcp.json"),
            top.join(".zshrc"),
            root.join(".mcp.json"),
        ];
        assert_eq!(
            mount_point_files(top, &points).await.unwrap(),
            ["sub/.mcp.json"]
        );
    }

    #[tokio::test]
    async fn remove_deletes_the_mount_point_files_only_in_a_worktree_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        let top = &tree.path;
        let names = [".mcp.json", ".bashrc", ".claude/skills", ".zshrc"];
        let points = names.map(|name| top.join(name));
        std::fs::create_dir(top.join(".claude")).unwrap();
        for name in [".mcp.json", ".bashrc", ".claude/skills"] {
            std::fs::write(top.join(name), "").unwrap();
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o444);
            std::fs::set_permissions(top.join(name), mode).unwrap();
        }
        let refused = async || {
            let err = remove(&root, top, &points).await.unwrap_err();
            assert!(
                matches!(&err, CoreError::Git { message, .. } if message.contains("untracked")),
                "{err:?}"
            );
            assert!(top.join(".mcp.json").is_file());
        };

        // Another untracked file: git refuses, and each file stays.
        std::fs::write(top.join("notes.txt"), "").unwrap();
        refused().await;
        std::fs::remove_file(top.join("notes.txt")).unwrap();
        // A file with content is work, also with a name of the sandbox.
        std::fs::write(top.join(".zshrc"), "x\n").unwrap();
        refused().await;
        std::fs::remove_file(top.join(".zshrc")).unwrap();
        // A changed file.
        std::fs::write(top.join("README.md"), "changed\n").unwrap();
        refused().await;
        run(top, &["checkout", "-q", "--", "README.md"]);

        // Without the mount points, git refuses the empty files.
        assert!(remove(&root, top, &[]).await.is_err());
        remove(&root, top, &points).await.unwrap();
        assert!(!top.exists());
    }

    #[tokio::test]
    async fn remove_does_not_delete_a_file_through_a_symbolic_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("skills"), "").unwrap();
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree;
        let points = [tree.path.join(".claude/skills")];
        std::os::unix::fs::symlink(&outside, tree.path.join(".claude")).unwrap();
        assert!(remove(&root, &tree.path, &points).await.is_err());
        assert!(outside.join("skills").is_file());

        // Also when git tracks the link, so the worktree has no change.
        run(&tree.path, &["add", ".claude"]);
        run(&tree.path, &["commit", "-q", "-m", "link"]);
        remove(&root, &tree.path, &points).await.unwrap();
        assert!(!tree.path.exists());
        assert!(outside.join("skills").is_file());
    }

    #[tokio::test]
    async fn a_directory_without_git_gives_a_typed_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = prepare(dir.path(), default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::NotGitRepository { .. }), "{err:?}");
        assert!(!dir.path().join(".bdm").exists());
    }

    #[tokio::test]
    async fn the_git_dirs_have_the_hooks_directory_of_each_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let base = dir.path().canonicalize().unwrap();
        let tree = base.join("tree");
        run(
            &root,
            &["worktree", "add", "-q", "-b", "x", tree.to_str().unwrap()],
        );
        let hooks = |tree: Option<&Path>| {
            let (root, tree) = (root.clone(), tree.map(Path::to_path_buf));
            async move {
                git_dirs(&root, tree.as_deref())
                    .await
                    .unwrap()
                    .unwrap()
                    .hooks
            }
        };
        // Without `core.hooksPath`, git uses `<common>/hooks`.
        let common = vec![root.join(".git/hooks")];
        assert_eq!(hooks(None).await, common);
        assert_eq!(hooks(Some(&tree)).await, common);

        // A relative path is relative to the top directory of each worktree.
        run(&root, &["config", "core.hooksPath", ".githooks"]);
        assert_eq!(
            hooks(Some(&tree)).await,
            vec![root.join(".githooks"), tree.join(".githooks")]
        );
        run(&root, &["config", "core.hooksPath", "../shared/./hooks"]);
        assert_eq!(hooks(Some(&tree)).await, vec![base.join("shared/hooks")]);

        // An absolute path through a symbolic link, then its canonical path.
        std::fs::create_dir_all(base.join("real/hooks")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let link = base.join("link/hooks");
        run(&root, &["config", "core.hooksPath", link.to_str().unwrap()]);
        assert_eq!(
            hooks(Some(&tree)).await,
            vec![link.clone(), base.join("real/hooks")]
        );

        // The resume reports a missing worktree, not this function.
        run(&root, &["config", "core.hooksPath", ".githooks"]);
        std::fs::remove_dir_all(&tree).unwrap();
        assert_eq!(hooks(Some(&tree)).await, vec![root.join(".githooks")]);
    }

    #[tokio::test]
    async fn the_way_to_the_hooks_resolves_a_link_before_dot_dot() {
        use crate::agent::sandbox::{SandboxInput, SandboxRules};
        use crate::config::AgentSection;

        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let cache = dir.path().canonicalize().unwrap().join("cache");
        std::fs::create_dir_all(cache.join("c/d")).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::os::unix::fs::symlink(cache.join("c/d"), root.join("x")).unwrap();
        std::os::unix::fs::symlink("x", root.join("y")).unwrap();

        // git gives `x/../hooks` as text. The file system resolves `x`
        // before `..`, so git runs the hooks in `<cache>/c/hooks`.
        run(&root, &["config", "core.hooksPath", "x/../hooks"]);
        let git = git_dirs(&root, None).await.unwrap().unwrap();
        assert_eq!(git.hooks, vec![root.join("hooks"), cache.join("c/hooks")]);
        assert_eq!(git.hook_steps, vec![root.join("x"), cache.join("c/d")]);

        let (hooks, steps) = hook_paths(&[
            // A relative link to a link.
            root.join("y/../hooks"),
            // `p` exists, `a` does not.
            root.join("p/../a/b/hooks"),
        ]);
        assert_eq!(
            hooks,
            vec![
                root.join("hooks"),
                cache.join("c/hooks"),
                root.join("a/b/hooks")
            ]
        );
        assert_eq!(
            steps,
            vec![
                root.join("y"),
                root.join("x"),
                cache.join("c/d"),
                root.join("p"),
                root.join("a")
            ]
        );

        // A session in the project root with the write path `<cache>`.
        let section = AgentSection {
            sandbox_write: vec![cache.clone()],
            ..AgentSection::default()
        };
        let git = GitDirs {
            hooks,
            hook_steps: steps,
            ..git
        };
        let rules = SandboxRules::for_session(&SandboxInput {
            home: None,
            project_root: &root,
            workdir: &root,
            workspace: &root.join(".beads"),
            dolt_root: &dir.path().join("dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: None,
            git: Some(&git),
            branch: None,
            section: &section,
            agent_domains: &[],
            bd_server: None,
        })
        .unwrap();
        let denied = ["hooks", "a", "y", "x", "p"].map(|name| root.join(name));
        for path in denied.iter().chain([&cache.join("c")]) {
            let path = path.to_str().unwrap();
            assert!(rules.deny_write.iter().any(|deny| deny == path), "{path}");
        }
        assert!(
            !rules
                .deny_write
                .iter()
                .any(|deny| deny.ends_with("a/b/hooks"))
        );
    }

    #[test]
    fn each_dot_dot_records_the_directory_that_it_leaves() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(top.join("a/b")).unwrap();

        // A new `a` or `a/b` sends git to other hooks.
        let (hooks, steps) = hook_paths(&[top.join("a/b/../../hooks")]);
        assert_eq!(hooks, vec![top.join("hooks")]);
        assert_eq!(steps, vec![top.join("a/b"), top.join("a")]);

        // The root directory is not a step.
        assert_eq!(follow(Path::new("/..")), (PathBuf::from("/"), Vec::new()));

        // The real path of a write path with a missing rest.
        std::os::unix::fs::symlink(top.join("a"), top.join("l")).unwrap();
        assert_eq!(
            resolve_path(&top.join("l/b/new/./c")),
            top.join("a/b/new/c")
        );
    }

    /// The sandbox rules of a session in the worktree `tree`, or in the
    /// project root `root` when `tree` is `None`, with the hooks of git. The
    /// second value is the deny list of the same session without the hooks
    /// of git.
    async fn rules_for_hooks(
        root: &Path,
        tree: Option<&Path>,
    ) -> (Result<crate::agent::sandbox::SandboxRules>, Vec<String>) {
        use crate::agent::sandbox::{SandboxInput, SandboxRules};
        use crate::config::AgentSection;

        let git = git_dirs(root, tree).await.unwrap().unwrap();
        let no_hooks = GitDirs {
            hooks: Vec::new(),
            hook_steps: Vec::new(),
            ..git.clone()
        };
        let section = AgentSection::default();
        let (workspace, dolt) = (root.join(".beads"), root.with_file_name("dolt"));
        let input = SandboxInput {
            home: None,
            project_root: root,
            workdir: tree.unwrap_or(root),
            workspace: &workspace,
            dolt_root: &dolt,
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: tree,
            git: Some(&git),
            branch: None,
            section: &section,
            agent_domains: &[],
            bd_server: None,
        };
        let before = SandboxRules::for_session(&SandboxInput {
            git: Some(&no_hooks),
            ..input
        })
        .unwrap();
        (SandboxRules::for_session(&input), before.deny_write)
    }

    #[tokio::test]
    async fn the_usual_hooks_setups_start_in_the_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let tree = prepare(&root, default_dir(), "bdm-x", "x", None, None)
            .await
            .unwrap()
            .worktree
            .path;
        std::fs::create_dir_all(root.join(".beads/hooks")).unwrap();
        let sessions = [Some(tree.as_path()), None];

        // No `core.hooksPath`: git uses `<common>/hooks`. Only a session in
        // the project root can write it, and its deny list has it already.
        // The directory can be missing.
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        for missing in [false, true] {
            if missing {
                std::fs::remove_dir_all(root.join(".git/hooks")).unwrap();
            }
            for session in sessions {
                let (rules, before) = rules_for_hooks(&root, session).await;
                let rules = rules.unwrap_or_else(|err| panic!("{missing} {session:?}: {err}"));
                assert_eq!(rules.deny_write, before, "{missing} {session:?}");
            }
        }

        // The hooks of `bd`, as a relative and as an absolute path, and
        // `.githooks` in each worktree.
        let absolute = root.join(".beads/hooks");
        for value in [".beads/hooks", absolute.to_str().unwrap(), ".githooks"] {
            run(&root, &["config", "core.hooksPath", value]);
            for session in sessions {
                let (rules, _) = rules_for_hooks(&root, session).await;
                let rules = rules.unwrap_or_else(|err| panic!("{value} {session:?}: {err}"));
                let hooks = session.unwrap_or(&root).join(value);
                let mut denies = rules.deny_write.iter();
                assert!(
                    denies.any(|deny| hooks.starts_with(deny)),
                    "{value} {session:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_relative_hooks_path_with_dot_dot_fails_and_an_absolute_path_starts() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let base = dir.path().canonicalize().unwrap();
        let tree = base.join("tree");
        run(
            &root,
            &["worktree", "add", "-q", "-b", "x", tree.to_str().unwrap()],
        );
        let shared = base.join("shared/hooks");
        std::fs::create_dir_all(&shared).unwrap();

        // `../shared/hooks` leaves the top directory of each worktree. This
        // directory is the working directory of the session, and the agent
        // can empty, remove and replace it with a symbolic link.
        run(&root, &["config", "core.hooksPath", "../shared/hooks"]);
        for (session, workdir) in [(Some(tree.as_path()), &tree), (None, &root)] {
            let (rules, _) = rules_for_hooks(&root, session).await;
            let err = rules.err();
            assert!(
                matches!(
                    &err,
                    Some(CoreError::SandboxHooks { path, step: true }) if path == workdir
                ),
                "{err:?}"
            );
            let text = err.map(|err| err.to_string()).unwrap_or_default();
            assert!(
                text.contains("Set core.hooksPath to an absolute path outside the write paths"),
                "{text}"
            );
        }

        // The same directory as an absolute path has no step, and gives no
        // deny below the working directory.
        run(
            &root,
            &["config", "core.hooksPath", shared.to_str().unwrap()],
        );
        for session in [Some(tree.as_path()), None] {
            let (rules, before) = rules_for_hooks(&root, session).await;
            let rules = rules.unwrap_or_else(|err| panic!("{session:?}: {err}"));
            assert_eq!(rules.deny_write, before, "{session:?}");
        }
    }

    #[tokio::test]
    async fn the_tree_state_sees_a_changed_file_and_another_head_of_a_detached_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let head = stdout(&root, &["rev-parse", "HEAD"]).await;
        let review = BranchReview {
            branch: "bdm-deliver/run-1".to_owned(),
            base: String::new(),
            head_oid: head.clone(),
        };
        let prepared = prepare_branch_review(&root, default_dir(), "bdm-checks-run-1", &review);
        let path = prepared.await.unwrap().worktree.path;
        assert_eq!(tree_state(&root, &path).await.unwrap(), (head.clone(), 0));
        // A build makes files that git does not track.
        std::fs::write(path.join("built"), "x").unwrap();
        assert_eq!(tree_state(&root, &path).await.unwrap(), (head.clone(), 0));
        std::fs::write(path.join("README.md"), "changed\n").unwrap();
        assert_eq!(tree_state(&root, &path).await.unwrap(), (head.clone(), 1));
        run(&path, &["commit", "-q", "-a", "-m", "other"]);
        let (other, changed) = tree_state(&root, &path).await.unwrap();
        assert_ne!(other, head);
        assert_eq!(changed, 0);
        // A `.git` file of the agent does not lead git to another place.
        std::fs::write(path.join(".git"), "gitdir: /nonexistent\n").unwrap();
        assert_eq!(tree_state(&root, &path).await.unwrap(), (other, 0));
        let missing = tree_state(&root, &root.join("missing")).await;
        assert!(matches!(missing, Err(CoreError::WorktreeState { .. })));
    }
}
