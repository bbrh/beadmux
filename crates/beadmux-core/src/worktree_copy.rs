//! The copy of files that git does not track into a new worktree (the
//! setting `agent.worktree_copy`, ARCHITECTURE 8.9).
//!
//! The source is the main worktree, the target is the same relative path in
//! the new worktree. The copy never overwrites a file, skips each file that
//! git tracks in the main worktree, and skips each symbolic link.
//!
//! The setting can come from the repository (`.bdm.toml`), so the copy
//! follows a link in a parent directory only when its target stays below the
//! main worktree, or below the new worktree, and outside each `.git`
//! directory ([`check_links`]).
//!
//! The files can hold secrets. No warning, error or log entry has their
//! content.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use rustix::fs::{Mode, OFlags};

use crate::error::{CoreError, Result};
use crate::fsutil::blocking;
use crate::hidden::strip_hidden;
use crate::paths::canonical_path;
use crate::worktree::{check_links, is_git_dir, main_tree, tracked_files, untracked_files};

/// A problem of the copy. It does not stop the start of the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyWarning {
    /// The copy of all entries failed.
    Failed(String),
    /// `bdm` did not copy a path of the entry `entry`.
    NotCopied {
        /// The entry of `agent.worktree_copy`.
        entry: PathBuf,
        /// The first path that `bdm` did not copy.
        path: PathBuf,
        /// The problem of `path`.
        reason: String,
        /// The number of other paths of the entry with a problem.
        more: usize,
    },
    /// git does not ignore the copied files of these entries.
    NotIgnored(Vec<PathBuf>),
}

impl fmt::Display for CopyWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(reason) => write!(f, "agent.worktree_copy failed: {reason}"),
            Self::NotCopied {
                entry,
                path,
                reason,
                more,
            } => {
                write!(f, "agent.worktree_copy: {path:?} is not copied: {reason}")?;
                match more {
                    0 => Ok(()),
                    more => write!(f, " (and {more} more in {entry:?})"),
                }
            }
            Self::NotIgnored(entries) => {
                let entries: Vec<String> = entries.iter().map(|e| format!("{e:?}")).collect();
                write!(
                    f,
                    "agent.worktree_copy: git does not ignore the copy of {}, so the worktree \
                     shows a change and the agent can commit the files. Add them to .gitignore",
                    entries.join(", ")
                )
            }
        }
    }
}

/// Tells why `path` cannot be an entry of `agent.worktree_copy`. The
/// configuration loader ignores such an entry.
pub(crate) fn refusal(path: &Path) -> Option<&'static str> {
    if path.as_os_str().is_empty() {
        Some("the path is empty")
    } else if path.is_absolute() {
        Some("the path is absolute")
    } else if path.starts_with("~") {
        Some("the path starts with ~")
    } else if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        Some("the path has a . or .. part")
    } else if path.components().any(is_git_dir) {
        Some("the path is in .git")
    } else {
        None
    }
}

/// Copies `entries` from the main worktree of the repository into the new
/// worktree `tree`. A missing source gives no warning.
pub(crate) async fn copy(
    project_root: &Path,
    tree: &Path,
    entries: &[PathBuf],
) -> Vec<CopyWarning> {
    if entries.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    if let Err(err) = copy_entries(project_root, tree, entries, &mut warnings).await {
        warnings.push(CopyWarning::Failed(strip_hidden(&err.to_string())));
    }
    warnings
}

async fn copy_entries(
    project_root: &Path,
    tree: &Path,
    entries: &[PathBuf],
    warnings: &mut Vec<CopyWarning>,
) -> Result<()> {
    let main = main_tree(project_root).await?;
    let tracked = tracked_files(&main).await?;
    let (target, entries) = (tree.to_path_buf(), entries.to_vec());
    let done = blocking(move || {
        let copier = Copier {
            main: canonical_path(&main),
            tree: canonical_path(&target),
            tracked,
        };
        let done = entries.into_iter().map(|entry| copier.entry(entry));
        Ok(done.collect::<Vec<_>>())
    })
    .await?;
    let mut copied = Vec::new();
    for entry in done {
        let mut problems = entry.problems.into_iter();
        if let Some((path, reason)) = problems.next() {
            warnings.push(CopyWarning::NotCopied {
                entry: entry.path.clone(),
                path,
                reason: strip_hidden(&reason),
                more: problems.len(),
            });
        }
        if !entry.copied.is_empty() {
            copied.push((entry.path, entry.copied));
        }
    }
    if copied.is_empty() {
        return Ok(());
    }
    let count: usize = copied.iter().map(|(_, files)| files.len()).sum();
    tracing::info!(tree = %tree.display(), count, "files copied into the worktree");
    let untracked = untracked_files(project_root, tree).await?;
    let shown: Vec<PathBuf> = copied
        .into_iter()
        .filter(|(_, files)| files.iter().any(|file| untracked.contains(file)))
        .map(|(entry, _)| entry)
        .collect();
    if !shown.is_empty() {
        warnings.push(CopyWarning::NotIgnored(shown));
    }
    Ok(())
}

/// The result of one entry.
struct Entry {
    path: PathBuf,
    /// The real paths of the new files, relative to the worktree, as git
    /// writes them.
    copied: Vec<String>,
    /// The paths that `bdm` did not copy, with the reasons.
    problems: Vec<(PathBuf, String)>,
}

/// Copies entries. Its functions block the thread.
struct Copier {
    /// The real path of the main worktree.
    main: PathBuf,
    /// The real path of the new worktree.
    tree: PathBuf,
    /// The files that git tracks in the main worktree.
    tracked: HashSet<String>,
}

impl Copier {
    fn entry(&self, path: PathBuf) -> Entry {
        let mut out = Entry {
            path,
            copied: Vec::new(),
            problems: Vec::new(),
        };
        let path = out.path.clone();
        if let Err(reason) = self.start(&path, &mut out) {
            out.problems.push((path, reason));
        }
        out
    }

    fn start(&self, path: &Path, out: &mut Entry) -> std::result::Result<(), String> {
        // The loader checks the files, but not a `Config` from code.
        if let Some(reason) = refusal(path) {
            return Err(reason.to_owned());
        }
        let source = self.main.join(path);
        match source.symlink_metadata() {
            Ok(_) => {}
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Ok(());
            }
            Err(err) => return Err(format!("bdm cannot read it: {err}")),
        }
        let (parent, name) = split(path)?;
        check_links(&self.main, parent).map_err(link_reason)?;
        let parent = self.main.join(parent);
        let parent = fs::canonicalize(parent).map_err(|err| err.to_string())?;
        self.walk(&parent.join(name), path, out)
    }

    /// Copies `source`, a real path below the main worktree, to `path` in
    /// the worktree.
    fn walk(&self, source: &Path, path: &Path, out: &mut Entry) -> std::result::Result<(), String> {
        let inner = source.strip_prefix(&self.main).unwrap_or(source);
        // Also a submodule: git tracks its directory.
        if self.tracked.contains(inner.to_string_lossy().as_ref()) {
            return Ok(());
        }
        let meta = source.symlink_metadata().map_err(|err| err.to_string())?;
        if inner.components().any(is_git_dir) {
            return Err("it is a .git directory or file".to_owned());
        }
        if meta.file_type().is_symlink() {
            return Err("it is a symbolic link".to_owned());
        }
        if meta.is_file() {
            return self.file(source, path, out);
        }
        if !meta.is_dir() {
            return Err("it is not a file or a directory".to_owned());
        }
        if self.tree.starts_with(source) {
            return Err("it contains the new worktree".to_owned());
        }
        self.target_dir(path)?;
        let mut names = Vec::new();
        for item in fs::read_dir(source).map_err(|err| format!("bdm cannot read it: {err}"))? {
            names.push(item.map_err(|err| err.to_string())?.file_name());
        }
        names.sort();
        for name in names {
            let path = path.join(&name);
            if let Err(reason) = self.walk(&source.join(&name), &path, out) {
                out.problems.push((path, reason));
            }
        }
        Ok(())
    }

    /// Copies one file with its permission bits. A file that exists in the
    /// worktree stays.
    fn file(&self, source: &Path, path: &Path, out: &mut Entry) -> std::result::Result<(), String> {
        let (parent, name) = split(path)?;
        if self.tree.join(path).symlink_metadata().is_ok() {
            // Through a link out of the worktree, the file is not in it.
            return check_links(&self.tree, parent).map_err(link_reason);
        }
        // With `NONBLOCK`, the open of a FIFO does not wait for a writer.
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let mut from = rustix::fs::open(source, flags, Mode::empty())
            .map(File::from)
            .map_err(|err| format!("bdm cannot read it: {err}"))?;
        let meta = from.metadata().map_err(|err| err.to_string())?;
        if !meta.is_file() {
            return Err("it is not a file".to_owned());
        }
        let target = self.target_dir(parent)?.join(name);
        let mut to = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(()),
            Err(err) => return Err(format!("bdm cannot create the copy: {err}")),
        };
        let mode = fs::Permissions::from_mode(meta.permissions().mode() & 0o777);
        let written = std::io::copy(&mut from, &mut to).and_then(|_| to.set_permissions(mode));
        if let Err(err) = written {
            // A part of a file is worse than no file.
            let _ = fs::remove_file(&target);
            return Err(format!("bdm cannot write the copy: {err}"));
        }
        let inner = target.strip_prefix(&self.tree).unwrap_or(&target);
        out.copied.push(inner.to_string_lossy().into_owned());
        Ok(())
    }

    /// Makes the directory `path` in the worktree and gives its real path.
    /// A new directory has the permission bits of its source, and its owner
    /// can always write it.
    fn target_dir(&self, path: &Path) -> std::result::Result<PathBuf, String> {
        check_links(&self.tree, path).map_err(link_reason)?;
        let mut inner = PathBuf::new();
        for part in path.components() {
            inner.push(part);
            let target = self.tree.join(&inner);
            if target.is_dir() {
                continue;
            }
            let mode = fs::metadata(self.main.join(&inner))
                .map_or(0o700, |meta| meta.permissions().mode() & 0o777 | 0o700);
            DirBuilder::new()
                .mode(mode)
                .create(&target)
                .map_err(|err| format!("bdm cannot make the directory {inner:?}: {err}"))?;
        }
        fs::canonicalize(self.tree.join(path)).map_err(|err| err.to_string())
    }
}

/// The parent directory and the name of a relative path.
fn split(path: &Path) -> std::result::Result<(&Path, &std::ffi::OsStr), String> {
    path.parent()
        .zip(path.file_name())
        .ok_or_else(|| "it has no file name".to_owned())
}

/// The problem of a link on the way to a source or to a target.
fn link_reason(err: CoreError) -> String {
    match err {
        CoreError::WorktreeDirLink { link, reason } => {
            format!("the symbolic link {link:?} is not safe: {reason}")
        }
        err => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use super::*;

    /// A repository with the tracked files `README.md` and `conf/base` and
    /// the ignore rules `.env*`, `/certs` and `/data`.
    struct Repo {
        _dir: tempfile::TempDir,
        base: PathBuf,
        root: PathBuf,
    }

    fn git(dir: &Path, args: &[&str]) {
        let mut command = Command::new("git");
        command.arg("-C").arg(dir).args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
        let output = command.args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    impl Repo {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = fs::canonicalize(dir.path()).unwrap();
            let root = base.join("project");
            write(root.join("README.md"), "tracked\n");
            write(root.join("conf/base"), "tracked\n");
            write(root.join(".gitignore"), ".env*\n/certs\n/data\n");
            git(&root, &["init", "-q", "-b", "main"]);
            let repo = Self {
                _dir: dir,
                base,
                root,
            };
            repo.commit();
            repo
        }

        fn commit(&self) {
            git(&self.root, &["add", "-A"]);
            git(&self.root, &["commit", "-q", "-m", "files"]);
        }

        /// A new worktree at `HEAD`.
        fn tree(&self) -> PathBuf {
            let tree = self.base.join("tree");
            let path = tree.to_str().unwrap();
            git(&self.root, &["worktree", "add", "-q", "--detach", path]);
            tree
        }

        async fn copy(&self, tree: &Path, entries: &[&str]) -> Vec<CopyWarning> {
            let entries: Vec<PathBuf> = entries.iter().map(PathBuf::from).collect();
            copy(&self.root, tree, &entries).await
        }
    }

    /// The path and the reason of the only warning, which is about one path.
    fn only(warnings: &[CopyWarning]) -> (&Path, &str) {
        match warnings {
            [
                CopyWarning::NotCopied {
                    path,
                    reason,
                    more: 0,
                    ..
                },
            ] => (path, reason),
            other => panic!("unexpected warnings {other:?}"),
        }
    }

    #[tokio::test]
    async fn files_and_directories_come_with_their_mode_and_a_missing_source_is_silent() {
        let repo = Repo::new();
        write(repo.root.join(".env"), "KEY=secret\n");
        write(repo.root.join("certs/dev/key"), "key\n");
        write(repo.root.join("certs/run.sh"), "run\n");
        write(repo.root.join("conf/.env.local"), "local\n");
        for (file, mode) in [
            (".env", 0o600),
            ("certs/dev/key", 0o400),
            ("certs/run.sh", 0o755),
        ] {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(repo.root.join(file), mode).unwrap();
        }
        fs::set_permissions(repo.root.join("certs"), fs::Permissions::from_mode(0o700)).unwrap();
        let tree = repo.tree();
        let entries = [
            ".env",
            "certs",
            "conf/.env.local",
            "missing",
            "README.md/x",
            ".env*",
        ];
        assert_eq!(repo.copy(&tree, &entries).await, []);
        assert_eq!(fs::read(tree.join(".env")).unwrap(), b"KEY=secret\n");
        assert_eq!(fs::read(tree.join("certs/dev/key")).unwrap(), b"key\n");
        assert_eq!(fs::read(tree.join("conf/.env.local")).unwrap(), b"local\n");
        assert_eq!(mode_of(&tree.join(".env")), 0o600);
        assert_eq!(mode_of(&tree.join("certs/dev/key")), 0o400);
        assert_eq!(mode_of(&tree.join("certs/run.sh")), 0o755);
        assert_eq!(mode_of(&tree.join("certs")), 0o700);
        // git ignores the copies, so the worktree is clean and git removes it.
        let untracked = untracked_files(&repo.root, &tree).await.unwrap();
        assert!(untracked.is_empty(), "{untracked:?}");
        crate::worktree::remove(&repo.root, &tree, &[])
            .await
            .unwrap();
        assert!(!tree.exists());
    }

    #[tokio::test]
    async fn a_file_in_the_worktree_and_a_tracked_file_stay() {
        let repo = Repo::new();
        let tree = repo.tree();
        write(repo.root.join(".env"), "main\n");
        write(repo.root.join("conf/base"), "changed in main\n");
        write(repo.root.join("conf/.env"), "main\n");
        write(tree.join(".env"), "worktree\n");
        // The branch of the worktree does not have this tracked file.
        write(repo.root.join("new.txt"), "tracked in main\n");
        git(&repo.root, &["add", "new.txt"]);
        assert_eq!(repo.copy(&tree, &[".env", "conf", "new.txt"]).await, []);
        assert_eq!(fs::read(tree.join(".env")).unwrap(), b"worktree\n");
        assert_eq!(fs::read(tree.join("conf/base")).unwrap(), b"tracked\n");
        assert_eq!(fs::read(tree.join("conf/.env")).unwrap(), b"main\n");
        assert!(!tree.join("new.txt").exists());
    }

    #[tokio::test]
    async fn a_file_that_git_does_not_ignore_gives_a_warning_without_its_content() {
        let repo = Repo::new();
        write(repo.root.join("local.key"), "secret-value\n");
        write(repo.root.join("extra/a/b"), "secret-value\n");
        write(repo.root.join(".env"), "secret-value\n");
        let tree = repo.tree();
        let warnings = repo.copy(&tree, &["local.key", ".env", "extra"]).await;
        let shown = vec![PathBuf::from("local.key"), PathBuf::from("extra")];
        assert_eq!(warnings, [CopyWarning::NotIgnored(shown)]);
        let text = warnings[0].to_string();
        assert!(text.contains("\"local.key\", \"extra\""), "{text}");
        assert!(!text.contains("secret-value"), "{text}");
        assert!(tree.join("extra/a/b").is_file());
    }

    #[tokio::test]
    async fn a_link_and_a_special_file_in_the_source_are_not_copied() {
        let repo = Repo::new();
        write(repo.root.join("data/file"), "data\n");
        symlink("file", repo.root.join("data/link")).unwrap();
        symlink("/etc", repo.root.join("data/other")).unwrap();
        symlink("data/file", repo.root.join(".env")).unwrap();
        let tree = repo.tree();
        let warnings = repo.copy(&tree, &[".env"]).await;
        assert_eq!(
            only(&warnings),
            (Path::new(".env"), "it is a symbolic link")
        );
        assert!(tree.join(".env").symlink_metadata().is_err());

        // The other files of the directory come.
        let warnings = repo.copy(&tree, &["data"]).await;
        assert_eq!(
            warnings[0].to_string(),
            "agent.worktree_copy: \"data/link\" is not copied: it is a symbolic link \
             (and 1 more in \"data\")"
        );
        assert!(tree.join("data/file").is_file());
        assert!(tree.join("data/link").symlink_metadata().is_err());

        // A FIFO does not block the start.
        let status = Command::new("mkfifo")
            .arg(repo.root.join(".env.fifo"))
            .status();
        assert!(status.unwrap().success());
        let warnings = repo.copy(&tree, &[".env.fifo"]).await;
        assert_eq!(only(&warnings).1, "it is not a file or a directory");
    }

    #[tokio::test]
    async fn a_link_on_the_way_to_the_source_must_stay_in_the_repository() {
        let repo = Repo::new();
        write(repo.base.join("outside/key"), "outside\n");
        write(repo.root.join("data/key"), "inside\n");
        for (link, target) in [
            (".env-out", repo.base.join("outside")),
            (".env-git", repo.root.join(".git")),
            (".env-in", repo.root.join("data")),
        ] {
            symlink(target, repo.root.join(link)).unwrap();
        }
        let tree = repo.tree();
        for (entry, reason) in [
            (".env-out/key", "outside the git top level"),
            (".env-git/config", "in a .git directory"),
        ] {
            let warnings = repo.copy(&tree, &[entry]).await;
            let (path, got) = only(&warnings);
            assert_eq!(path, Path::new(entry));
            assert!(got.contains(reason), "{got}");
            assert!(!tree.join(entry).exists());
        }
        assert_eq!(repo.copy(&tree, &[".env-in/key"]).await, []);
        assert_eq!(fs::read(tree.join(".env-in/key")).unwrap(), b"inside\n");
    }

    #[tokio::test]
    async fn a_committed_link_cannot_move_a_target_out_of_the_worktree() {
        let repo = Repo::new();
        let outside = repo.base.join("outside");
        fs::create_dir(&outside).unwrap();
        write(outside.join("old"), "outside\n");
        // The branch has links, the main worktree has directories.
        symlink(&outside, repo.root.join("out")).unwrap();
        symlink(".git", repo.root.join("dot")).unwrap();
        symlink("conf", repo.root.join("in")).unwrap();
        repo.commit();
        let tree = repo.tree();
        for dir in ["out", "dot", "in"] {
            fs::remove_file(repo.root.join(dir)).unwrap();
            write(repo.root.join(dir).join("sub/.env"), "main\n");
        }
        write(repo.root.join("out/old"), "main\n");
        git(&repo.root, &["rm", "-q", "--cached", "out", "dot", "in"]);
        for entry in ["out/sub/.env", "out/sub", "out", "out/old"] {
            let warnings = repo.copy(&tree, &[entry]).await;
            let (_, reason) = only(&warnings);
            assert!(reason.contains("outside the git top level"), "{reason}");
        }
        // The `.git` of a worktree is a file.
        let warnings = repo.copy(&tree, &["dot/sub/.env"]).await;
        let (_, reason) = only(&warnings);
        assert!(reason.contains("in a .git directory"), "{reason}");
        let names: Vec<_> = fs::read_dir(&outside).unwrap().flatten().collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert_eq!(fs::read(outside.join("old")).unwrap(), b"outside\n");
        assert_eq!(repo.copy(&tree, &["in/sub/.env"]).await, []);
        assert!(tree.join("conf/sub/.env").is_file());
    }

    #[tokio::test]
    async fn a_directory_with_a_git_directory_or_with_the_worktree_is_not_copied() {
        let repo = Repo::new();
        write(repo.root.join("data/lib/a"), "a\n");
        git(&repo.root.join("data/lib"), &["init", "-q"]);
        let tree = repo.root.join("data/trees/one");
        let path = tree.to_str().unwrap();
        git(&repo.root, &["worktree", "add", "-q", "--detach", path]);
        let warnings = repo.copy(&tree, &["data/lib"]).await;
        let (path, reason) = only(&warnings);
        assert_eq!(path, Path::new("data/lib/.git"));
        assert_eq!(reason, "it is a .git directory or file");
        assert!(tree.join("data/lib/a").is_file());
        assert!(!tree.join("data/lib/.git").exists());
        let warnings = repo.copy(&tree, &["data/trees"]).await;
        assert_eq!(only(&warnings).1, "it contains the new worktree");
        assert!(!tree.join("data/trees").exists());
    }

    #[tokio::test]
    async fn a_failed_copy_and_a_bare_repository_give_a_warning() {
        let repo = Repo::new();
        write(repo.root.join("data/sub/a"), "a\n");
        let tree = repo.tree();
        write(tree.join("data"), "a file\n");
        let warnings = repo.copy(&tree, &["data/sub", "data/sub/a"]).await;
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert_eq!(fs::read(tree.join("data")).unwrap(), b"a file\n");

        let bare = repo.base.join("bare.git");
        let (from, to) = (repo.root.to_str().unwrap(), bare.to_str().unwrap());
        git(&repo.base, &["clone", "-q", "--bare", from, to]);
        let linked = repo.base.join("linked");
        let path = linked.to_str().unwrap();
        git(&bare, &["worktree", "add", "-q", "--detach", path]);
        let warnings = copy(&linked, &linked, &[PathBuf::from("config")]).await;
        assert!(
            matches!(&warnings[..], [CopyWarning::Failed(text)] if text.contains("no main worktree")),
            "{warnings:?}"
        );
        assert!(!linked.join("config").exists());
        // Without entries, bdm does not run git.
        assert_eq!(copy(Path::new("/missing"), &linked, &[]).await, []);
    }
}
