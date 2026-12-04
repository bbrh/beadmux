//! Git worktrees for agent sessions (ARCHITECTURE 14, phase 2).
//!
//! A session with a worktree runs in `<project root>/.bdd/worktrees/<session
//! name>`. The worktree has the branch `bead/<bead id>`, or `bead/<bead
//! id>-<n>` when a worktree has that branch checked out already. A branch
//! that exists and that no worktree has checked out is used again. A new
//! branch starts at `HEAD` of the project root.
//!
//! `bdd` makes `.bdd/` with the file `.bdd/.gitignore` (content `*`), so git
//! ignores the directory. `bdd` never removes a worktree or a branch.
//!
//! All git calls use argv elements, never a shell.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::error::{CoreError, Result, io_err};
use crate::paths::canonical_path;
use crate::session::model::Worktree;

/// The directory of `bdd` in the project root.
pub const BDD_DIR: &str = ".bdd";
/// The prefix of the branches of `bdd`.
pub const BRANCH_PREFIX: &str = "bead/";
/// The content of `.bdd/.gitignore`.
const GITIGNORE: &str = "*\n";
/// The time limit of one git call. `git worktree add` checks out the files
/// and runs the `post-checkout` hook, so it can take a long time.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Environment variables that point git to another repository.
const GIT_REPO_ENV: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
];

/// A worktree and the directory where the agent runs in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prepared {
    pub worktree: Worktree,
    /// The project root inside the worktree.
    pub workdir: PathBuf,
}

/// One entry of `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    path: PathBuf,
    /// The branch without `refs/heads/`. `None` for a detached `HEAD`.
    branch: Option<String>,
}

/// Returns the worktree directory of a session.
pub fn worktree_dir(project_root: &Path, session_name: &str) -> PathBuf {
    project_root
        .join(BDD_DIR)
        .join("worktrees")
        .join(session_name)
}

/// Makes the worktree of a session, or uses the worktree that exists in its
/// directory already.
pub(crate) async fn prepare(
    project_root: &Path,
    session_name: &str,
    bead_id: &str,
) -> Result<Prepared> {
    let toplevel = toplevel(project_root).await?;
    let path = worktree_dir(project_root, session_name);
    let inside = canonical_path(project_root)
        .strip_prefix(canonical_path(&toplevel))
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let listed = list(project_root).await?;

    if path.symlink_metadata().is_ok() {
        let found = listed
            .iter()
            .find(|entry| canonical_path(&entry.path) == canonical_path(&path));
        let branch = match found {
            Some(Listed {
                branch: Some(branch),
                ..
            }) => branch.clone(),
            Some(_) => return Err(conflict(&path, "the worktree has no branch checked out")),
            None => {
                return Err(conflict(
                    &path,
                    "the directory exists, but it is not a worktree of this repository",
                ));
            }
        };
        tracing::info!(path = %path.display(), branch, "use the worktree again");
        return workdir_in(path, branch, &inside);
    }

    make_bdd_dir(project_root)?;
    let existing = branches(project_root).await?;
    let checked_out: HashSet<&str> = listed
        .iter()
        .filter_map(|entry| entry.branch.as_deref())
        .collect();
    let branch = choose_branch(bead_id, |name| checked_out.contains(name));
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
            "HEAD".into(),
        ]
    };
    git(project_root, &args).await?;
    tracing::info!(path = %path.display(), branch, "worktree added");
    workdir_in(path, branch, &inside)
}

fn workdir_in(path: PathBuf, branch: String, inside: &Path) -> Result<Prepared> {
    // `join("")` adds a `/` at the end.
    let workdir = if inside.as_os_str().is_empty() {
        path.clone()
    } else {
        path.join(inside)
    };
    // The project root can be a directory that git does not track.
    std::fs::create_dir_all(&workdir).map_err(io_err("create directory", &workdir))?;
    Ok(Prepared {
        worktree: Worktree { path, branch },
        workdir,
    })
}

fn conflict(path: &Path, reason: &str) -> CoreError {
    CoreError::WorktreeConflict {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    }
}

/// Makes `.bdd/` and `.bdd/.gitignore`. It does not change a `.gitignore`
/// that exists.
fn make_bdd_dir(project_root: &Path) -> Result<()> {
    let dir = project_root.join(BDD_DIR);
    std::fs::create_dir_all(dir.join("worktrees"))
        .map_err(io_err("create directory", dir.join("worktrees")))?;
    let ignore = dir.join(".gitignore");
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
    let base = format!("{BRANCH_PREFIX}{}", branch_component(bead_id));
    std::iter::once(base.clone())
        .chain((2u32..).map(|n| format!("{base}-{n}")))
        .find(|name| !checked_out(name))
        .unwrap_or(base)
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

/// `git rev-parse --show-toplevel`.
async fn toplevel(project_root: &Path) -> Result<PathBuf> {
    let args = ["rev-parse".into(), "--show-toplevel".into()];
    match git(project_root, &args).await {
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

/// The local branches under `bead/`.
async fn branches(project_root: &Path) -> Result<HashSet<String>> {
    let args = [
        "for-each-ref".into(),
        "--format=%(refname)".into(),
        format!("refs/heads/{BRANCH_PREFIX}").into(),
    ];
    let stdout = git(project_root, &args).await?;
    Ok(stdout
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .map(str::to_owned)
        .collect())
}

fn parse_worktree_list(text: &str) -> Vec<Listed> {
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

/// Runs `git -C <dir> <args>` and returns its stdout.
async fn git(dir: &Path, args: &[OsString]) -> Result<String> {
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
    let started = std::time::Instant::now();
    let output = match tokio::time::timeout(GIT_TIMEOUT, command.output()).await {
        Err(_) => {
            return Err(CoreError::Git {
                args: shown(),
                message: format!("no result in {}s", GIT_TIMEOUT.as_secs()),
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

worktree /repo/.bdd/worktrees/bdd-x_1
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
                ("/repo/.bdd/worktrees/bdd-x_1", Some("bead/x.1")),
                ("/tmp/detached", None),
                ("/tmp/gone", Some("bead/y")),
            ]
        );
    }

    #[test]
    fn worktree_dirs_are_under_the_bdd_dir() {
        assert_eq!(
            worktree_dir(Path::new("/repo"), "bdd-x_1-2"),
            Path::new("/repo/.bdd/worktrees/bdd-x_1-2")
        );
    }

    #[test]
    fn the_bdd_dir_gets_a_gitignore_once() {
        let dir = tempfile::tempdir().unwrap();
        make_bdd_dir(dir.path()).unwrap();
        let ignore = dir.path().join(".bdd/.gitignore");
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "*\n");
        std::fs::write(&ignore, "*\n!keep\n").unwrap();
        make_bdd_dir(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "*\n!keep\n");
        assert!(dir.path().join(".bdd/worktrees").is_dir());
    }

    #[tokio::test]
    async fn a_directory_without_git_gives_a_typed_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = prepare(dir.path(), "bdd-x", "x").await.unwrap_err();
        assert!(matches!(err, CoreError::NotGitRepository { .. }), "{err:?}");
        assert!(!dir.path().join(BDD_DIR).exists());
    }
}
