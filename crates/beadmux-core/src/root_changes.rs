//! The changes of the project root during a project session (ARCHITECTURE
//! 8.12): the git state at the start of the run, and the comparison of a
//! later git state with it.
//!
//! The start state is in the session record
//! ([`crate::AgentSession::root_start`]), so it survives a restart of `bdm`.
//! The comparison uses only git and the file system, so it works for each
//! agent. It cannot tell who made a change.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::fsutil::blocking;
use crate::paths::fnv1a_64;
use crate::project_git::{self, GitStatus};
use crate::worktree::{self, RootState};

/// The largest number of files in a start state. The session store keeps
/// the files, and each monitor tick reads the store.
const FILES_LIMIT: usize = 1000;
/// The largest file whose content the start state has as a hash.
const HASH_LIMIT: u64 = 1024 * 1024;
/// The directories whose files do not count: the beads workspace and the
/// directory of `bdm`.
const SKIPPED_DIRS: [&str; 2] = [".beads", ".bdm"];

/// What the project root has checked out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootHead {
    /// A branch, for example `main`.
    Branch(String),
    /// A detached `HEAD` at this commit.
    Detached(String),
}

impl fmt::Display for RootHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Branch(branch) => f.write_str(branch),
            Self::Detached(oid) => {
                let short: String = oid.chars().take(7).collect();
                write!(f, "detached HEAD at {short}")
            }
        }
    }
}

/// The git state of the project root at the start of a project session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootStart {
    pub head: RootHead,
    /// The changed files and the untracked files at the start, relative to
    /// the git top level. `None`: more than [`FILES_LIMIT`] files, so only
    /// `head` counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<BTreeMap<String, StartFile>>,
}

/// A file that was changed or untracked at the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartFile {
    /// The file did not exist, for example a deleted file.
    Missing,
    /// A regular file.
    File {
        len: u64,
        /// The modification time in nanoseconds since the Unix epoch.
        modified: u64,
        /// The hash of the content. `None` for a file that is larger than
        /// [`HASH_LIMIT`] or that `bdm` cannot read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<u64>,
    },
    /// A symbolic link, with the hash of its target path.
    Link { hash: u64 },
    /// Another entry, for example the directory of a submodule.
    Other,
}

impl StartFile {
    fn read(path: &Path) -> Self {
        match Self::stat(path) {
            Self::File { len, modified, .. } => Self::File {
                len,
                modified,
                hash: (len <= HASH_LIMIT).then(|| hash_file(path)).flatten(),
            },
            other => other,
        }
    }

    /// The entry at `path`, without the hash of a regular file.
    fn stat(path: &Path) -> Self {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Self::Missing;
        };
        if meta.is_file() {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .and_then(|age| u64::try_from(age.as_nanos()).ok())
                .unwrap_or_default();
            Self::File {
                len: meta.len(),
                modified,
                hash: None,
            }
        } else if meta.is_symlink() {
            let target = fs::read_link(path).unwrap_or_default();
            Self::Link {
                hash: fnv1a_64(target.as_os_str().as_encoded_bytes()),
            }
        } else {
            Self::Other
        }
    }

    /// True when `path` has the same content now. The hash runs only for a
    /// file with the same length and another modification time.
    fn is_same(&self, path: &Path) -> bool {
        match (self, Self::stat(path)) {
            (
                Self::File {
                    len,
                    modified,
                    hash,
                },
                Self::File {
                    len: len_now,
                    modified: modified_now,
                    ..
                },
            ) => {
                *len == len_now
                    && (*modified == modified_now || (hash.is_some() && *hash == hash_file(path)))
            }
            (start, now) => *start == now,
        }
    }
}

/// The hash of at most [`HASH_LIMIT`] bytes of a file.
fn hash_file(path: &Path) -> Option<u64> {
    let mut bytes = Vec::new();
    let file = File::open(path).ok()?;
    file.take(HASH_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(fnv1a_64(&bytes))
}

/// The difference between the project root now and its start state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootChanges {
    /// The checkout at the start and now, when they differ.
    pub head: Option<(RootHead, RootHead)>,
    /// The files that changed since the start and are not committed, and the
    /// files of the start state with another content.
    pub files: usize,
}

impl RootChanges {
    fn is_empty(&self) -> bool {
        self.head.is_none() && self.files == 0
    }

    /// True when these changes need a new message after `old`: the project
    /// root has another checkout, or files changed for the first time. A
    /// new number of files gives no message, because an agent that works
    /// changes the number at almost each check.
    pub fn is_news_after(&self, old: Option<&Self>) -> bool {
        let new_head =
            self.head.is_some() && old.and_then(|old| old.head.as_ref()) != self.head.as_ref();
        let first_files = self.files > 0 && old.is_none_or(|old| old.files == 0);
        new_head || first_files
    }
}

/// For example `branch main → topic, 2 files changed`.
impl fmt::Display for RootChanges {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some((from, to)) = &self.head {
            write!(f, "branch {from} → {to}")?;
            if self.files > 0 {
                f.write_str(", ")?;
            }
        }
        match self.files {
            0 => Ok(()),
            1 => f.write_str("1 file changed"),
            n => write!(f, "{n} files changed"),
        }
    }
}

/// The git state of the project root from one `git status` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RootScan {
    /// The state of the title row of the project section.
    pub(crate) state: RootState,
    head: RootHead,
    /// The changed files and the untracked files that count, relative to the
    /// git top level.
    files: Vec<String>,
}

impl RootScan {
    fn new(status: &GitStatus, files: Vec<String>) -> Self {
        let head = match &status.branch {
            Some(branch) => RootHead::Branch(branch.clone()),
            None => RootHead::Detached(status.oid.clone().unwrap_or_default()),
        };
        let counts = |path: &String| !path.split('/').any(|part| SKIPPED_DIRS.contains(&part));
        Self {
            state: status.root_state(),
            head,
            files: files.into_iter().filter(counts).collect(),
        }
    }

    /// The start state from this scan. It reads the files, so it blocks.
    fn into_start(self, toplevel: &Path) -> RootStart {
        let files = (self.files.len() <= FILES_LIMIT).then(|| {
            let read = |path: String| {
                let file = StartFile::read(&toplevel.join(&path));
                (path, file)
            };
            self.files.into_iter().map(read).collect()
        });
        RootStart {
            head: self.head,
            files,
        }
    }

    /// The changes since `start`, `None` for no change. It reads the files
    /// of the start state, so it blocks.
    fn changes_since(&self, start: &RootStart, toplevel: &Path) -> Option<RootChanges> {
        let head = (self.head != start.head).then(|| (start.head.clone(), self.head.clone()));
        let files = start.files.as_ref().map_or(0, |files| {
            let new = self.files.iter().filter(|path| !files.contains_key(*path));
            // git does not list a file that is clean again, for example
            // after `git restore` or a commit, so the content decides.
            let other = files
                .iter()
                .filter(|(path, file)| !file.is_same(&toplevel.join(path)));
            new.count() + other.count()
        });
        Some(RootChanges { head, files }).filter(|changes| !changes.is_empty())
    }
}

/// Reads the git state of the project root with one `git status` call, with
/// `--no-optional-locks` and the time limit of a state check. The mount
/// point files at `mount_points` do not count
/// ([`worktree::mount_point_files`]).
pub(crate) async fn scan(project_root: &Path, mount_points: &[PathBuf]) -> Result<RootScan> {
    let (status, files) = project_git::root_status(project_root, mount_points).await?;
    Ok(RootScan::new(&status, files))
}

/// Reads the start state of a project session.
pub(crate) async fn read_start(project_root: &Path, mount_points: &[PathBuf]) -> Result<RootStart> {
    let scan = scan(project_root, mount_points).await?;
    let toplevel = worktree::toplevel(project_root).await?;
    blocking(move || Ok(scan.into_start(&toplevel))).await
}

/// The changes in `scan` since each start state, in the same order.
pub(crate) async fn compare(
    project_root: &Path,
    scan: RootScan,
    starts: Vec<RootStart>,
) -> Result<Vec<Option<RootChanges>>> {
    if starts.is_empty() {
        return Ok(Vec::new());
    }
    let toplevel = worktree::toplevel(project_root).await?;
    blocking(move || {
        let changes = starts
            .iter()
            .map(|start| scan.changes_since(start, &toplevel));
        Ok(changes.collect())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs git in `dir`. The test fails when git fails.
    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// A repository on `main` with the committed files `a.txt` and `b.txt`.
    fn repository(dir: &Path) -> PathBuf {
        let root = dir.canonicalize().unwrap().join("project");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("a.txt"), "a\n").unwrap();
        fs::write(root.join("b.txt"), "b\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        root
    }

    async fn start(root: &Path) -> RootStart {
        read_start(root, &[]).await.unwrap()
    }

    /// The text of the changes since `start`, empty for no change.
    async fn changes(root: &Path, start: &RootStart) -> String {
        let scan = scan(root, &[]).await.unwrap();
        let list = compare(root, scan, vec![start.clone()]).await.unwrap();
        list[0]
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn new_changes_count_until_the_state_is_the_start_state_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let start = start(&root).await;
        assert_eq!(changes(&root, &start).await, "");
        fs::write(root.join("a.txt"), "changed\n").unwrap();
        assert_eq!(changes(&root, &start).await, "1 file changed");
        fs::write(root.join("new.txt"), "x\n").unwrap();
        git(&root, &["switch", "-q", "-c", "topic"]);
        assert_eq!(
            changes(&root, &start).await,
            "branch main → topic, 2 files changed"
        );
        fs::remove_file(root.join("new.txt")).unwrap();
        git(&root, &["restore", "a.txt"]);
        assert_eq!(changes(&root, &start).await, "branch main → topic");
        git(&root, &["switch", "-q", "main"]);
        assert_eq!(changes(&root, &start).await, "");
    }

    #[tokio::test]
    async fn a_file_that_was_changed_at_the_start_counts_only_with_new_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        fs::write(root.join("a.txt"), "1\n").unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        fs::write(root.join("notes.txt"), "1\n").unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
        let start = start(&root).await;
        assert_eq!(start.files.as_ref().unwrap().len(), 4);
        assert_eq!(changes(&root, &start).await, "");
        // The stage does not change the content.
        git(&root, &["add", "a.txt"]);
        assert_eq!(changes(&root, &start).await, "");
        // The same length, and then the content of the start with a new time.
        fs::write(root.join("notes.txt"), "2\n").unwrap();
        assert_eq!(changes(&root, &start).await, "1 file changed");
        fs::write(root.join("notes.txt"), "1\n").unwrap();
        assert_eq!(changes(&root, &start).await, "");
        // git does not list these files after the change.
        fs::remove_file(root.join("notes.txt")).unwrap();
        git(&root, &["restore", "b.txt"]);
        assert_eq!(changes(&root, &start).await, "2 files changed");
        fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink("b.txt", root.join("link")).unwrap();
        assert_eq!(changes(&root, &start).await, "3 files changed");
    }

    #[tokio::test]
    async fn beads_files_ignored_files_and_worktrees_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        fs::create_dir_all(root.join(".beads")).unwrap();
        fs::write(root.join(".beads/issues.jsonl"), "1\n").unwrap();
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "beads"]);
        let start = start(&root).await;
        fs::write(root.join(".beads/issues.jsonl"), "2\n").unwrap();
        fs::write(root.join(".beads/new.json"), "x\n").unwrap();
        fs::create_dir_all(root.join("sub/.beads")).unwrap();
        fs::write(root.join("sub/.beads/x"), "x\n").unwrap();
        fs::write(root.join("x.log"), "x\n").unwrap();
        git(&root, &["worktree", "add", "-q", ".bdm/worktrees/bdm-x"]);
        assert_eq!(changes(&root, &start).await, "");
        // The name must match a full part of the path.
        fs::write(root.join(".beads.txt"), "x\n").unwrap();
        assert_eq!(changes(&root, &start).await, "1 file changed");
    }

    #[tokio::test]
    async fn a_fast_forward_and_a_commit_on_the_same_branch_give_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let clone = dir.path().join("clone");
        git(
            dir.path(),
            &["clone", "-q", "project", clone.to_str().unwrap()],
        );
        let start = start(&clone).await;
        fs::write(root.join("a.txt"), "merged\n").unwrap();
        git(&root, &["commit", "-q", "-am", "merge"]);
        git(&clone, &["pull", "-q", "--ff-only"]);
        assert_eq!(fs::read(clone.join("a.txt")).unwrap(), b"merged\n");
        assert_eq!(changes(&clone, &start).await, "");
        fs::write(clone.join("a.txt"), "x\n").unwrap();
        assert_eq!(changes(&clone, &start).await, "1 file changed");
        git(&clone, &["commit", "-q", "-am", "local"]);
        assert_eq!(changes(&clone, &start).await, "");
    }

    #[tokio::test]
    async fn a_detached_head_is_a_checkout_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let on_main = start(&root).await;
        git(&root, &["switch", "-q", "--detach"]);
        let detached = start(&root).await;
        let RootHead::Detached(oid) = &detached.head else {
            panic!("{detached:?}");
        };
        assert_eq!(
            changes(&root, &on_main).await,
            format!("branch main → detached HEAD at {}", &oid[..7])
        );
        assert_eq!(changes(&root, &detached).await, "");
        git(&root, &["commit", "-q", "--allow-empty", "-m", "next"]);
        assert!(
            changes(&root, &detached)
                .await
                .contains(" → detached HEAD at ")
        );
    }

    #[tokio::test]
    async fn a_directory_without_git_gives_an_error_and_no_start_state() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_start(dir.path(), &[]).await.is_err());
    }

    #[test]
    fn a_start_state_with_too_many_files_compares_only_the_checkout() {
        let scan = |branch: &str, count: usize| {
            let status = GitStatus {
                branch: Some(branch.to_owned()),
                ..GitStatus::default()
            };
            RootScan::new(&status, (0..count).map(|n| format!("f{n}")).collect())
        };
        let top = Path::new("/no/such/directory");
        let start = scan("main", FILES_LIMIT).into_start(top);
        assert_eq!(start.files.map(|files| files.len()), Some(FILES_LIMIT));
        let start = scan("main", FILES_LIMIT + 1).into_start(top);
        assert_eq!(start.files, None);
        assert_eq!(scan("main", 1).changes_since(&start, top), None);
        let changes = scan("x", 1).changes_since(&start, top).unwrap();
        assert_eq!(changes.to_string(), "branch main → x");
    }

    #[test]
    fn a_large_file_counts_with_a_new_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large");
        let content = vec![b'x'; usize::try_from(HASH_LIMIT).unwrap() + 1];
        fs::write(&path, &content).unwrap();
        let start = StartFile::read(&path);
        assert!(matches!(start, StartFile::File { hash: None, .. }));
        assert!(start.is_same(&path));
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(9);
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(later).unwrap();
        assert!(!start.is_same(&path));
    }

    #[test]
    fn only_a_new_checkout_and_the_first_files_are_news() {
        let head = |to: &str| {
            let branch = |name: &str| RootHead::Branch(name.to_owned());
            Some((branch("main"), branch(to)))
        };
        let changes = |head, files| RootChanges { head, files };
        let news = |new: &RootChanges, old: &RootChanges| new.is_news_after(Some(old));
        assert!(changes(None, 1).is_news_after(None));
        assert!(changes(head("x"), 0).is_news_after(None));
        assert!(!news(&changes(None, 1), &changes(None, 1)));
        assert!(!news(&changes(None, 5), &changes(None, 1)));
        assert!(news(&changes(head("x"), 1), &changes(None, 1)));
        assert!(news(&changes(head("y"), 1), &changes(head("x"), 1)));
        assert!(news(&changes(head("x"), 1), &changes(head("x"), 0)));
        assert!(!news(&changes(None, 1), &changes(head("x"), 1)));
    }
}
