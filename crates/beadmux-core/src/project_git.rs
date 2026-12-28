//! The git data of the project summary in the TUI (ARCHITECTURE 9.7): the
//! top level, the remotes, the branch and its upstream, the last commit, the
//! changes of the project root and the worktrees in the worktree directory.
//!
//! Each part has its own result, so one git error does not hide the other
//! parts. All git calls use argv elements, `--no-optional-locks` and the
//! time limit of a state check (see [`crate::worktree`]).

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::fsutil::blocking;
use crate::merged::Merged;
use crate::paths::canonical_path;
use crate::session::model::Worktree;
use crate::worktree::{
    self, NO_OPTIONAL_LOCKS, RootState, STATE_TIMEOUT, StateCheck, WorktreeState, run_git,
};

/// The git data of the project summary. `Err` holds the error text of the
/// part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectGit {
    /// The git top level of the project root.
    pub toplevel: PathBuf,
    /// The remotes with their fetch URLs, without user information.
    pub remotes: std::result::Result<Vec<Remote>, String>,
    /// The branch, the upstream and the files with changes.
    pub status: std::result::Result<GitStatus, String>,
    /// The last commit of `HEAD`.
    pub last_commit: std::result::Result<Commit, String>,
    /// The changed lines of the tracked files against `HEAD`.
    pub diff: std::result::Result<DiffStat, String>,
    /// The worktree directory: the setting `agent.worktree_dir` below the
    /// top level.
    pub worktree_dir: PathBuf,
    /// The worktrees in the worktree directory: the worktrees with work
    /// first, then by name.
    pub worktrees: std::result::Result<Vec<ListedWorktree>, String>,
}

/// A git remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    /// The fetch URL without user information (see [`clean_url`]).
    pub url: String,
}

/// The result of `git status --porcelain=v2 --branch` for the project root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    /// The branch that is checked out. `None` for a detached `HEAD`.
    pub branch: Option<String>,
    /// The commit of `HEAD`. `None` before the first commit.
    pub oid: Option<String>,
    /// The upstream branch, for example `origin/main`.
    pub upstream: Option<String>,
    /// The commits that are not in the upstream, and the commits of the
    /// upstream that are not in the branch. `None` when the branch has no
    /// upstream, or when the upstream branch is gone.
    pub ahead_behind: Option<(u32, u32)>,
    /// The tracked files with a change that is not committed, staged or not.
    pub changed: u32,
    /// The tracked files with a staged change.
    pub staged: u32,
    /// The files that git does not track and does not ignore.
    pub untracked: u32,
}

impl GitStatus {
    /// Parses `git status --porcelain=v2 -z --branch`. An untracked file
    /// whose path is in `skip` does not count
    /// ([`worktree::mount_point_files`]).
    pub(crate) fn parse(text: &str, skip: &[String]) -> Self {
        Self::parse_files(text, skip).0
    }

    /// Like [`GitStatus::parse`], with the path of each file that counts:
    /// the changed files and the untracked files. A rename has the new path.
    fn parse_files(text: &str, skip: &[String]) -> (Self, Vec<String>) {
        let mut status = Self::default();
        let mut files = Vec::new();
        let mut fields = text.split('\0');
        while let Some(entry) = fields.next() {
            if let Some(head) = entry.strip_prefix("# branch.head ") {
                status.branch = (head != "(detached)").then(|| head.to_owned());
            } else if let Some(oid) = entry.strip_prefix("# branch.oid ") {
                status.oid = (oid != "(initial)").then(|| oid.to_owned());
            } else if let Some(upstream) = entry.strip_prefix("# branch.upstream ") {
                status.upstream = Some(upstream.to_owned());
            } else if let Some(ab) = entry.strip_prefix("# branch.ab ") {
                status.ahead_behind = parse_ahead_behind(ab);
            }
            let Some((kind, rest)) = entry.split_once(' ') else {
                continue;
            };
            match kind {
                "1" | "2" | "u" => {
                    status.changed = status.changed.saturating_add(1);
                    // The path is the last field. It can contain spaces.
                    let count = match kind {
                        "1" => 8,
                        "2" => 9,
                        _ => 10,
                    };
                    files.extend(rest.splitn(count, ' ').nth(count - 1).map(str::to_owned));
                    // `XY`: X is the staged change, `.` for none. An
                    // unmerged entry has no staged change.
                    let staged = rest.chars().next().filter(|&x| x != '.' && kind != "u");
                    if staged.is_some() {
                        status.staged = status.staged.saturating_add(1);
                    }
                    if kind == "2" {
                        // The original path of a rename or a copy is a field
                        // of its own.
                        fields.next();
                    }
                }
                "?" if skip.iter().any(|path| path == rest) => {}
                "?" => {
                    status.untracked = status.untracked.saturating_add(1);
                    files.push(rest.to_owned());
                }
                _ => {}
            }
        }
        (status, files)
    }

    /// The paths with a change in the text of [`GitStatus::parse`]: staged,
    /// not staged and untracked. A rename gives the old and the new path.
    /// `None`: `bdm` cannot read an entry.
    pub(crate) fn changed_paths(text: &str, skip: &[String]) -> Option<Vec<String>> {
        let mut paths = Vec::new();
        let mut fields = text.split('\0');
        while let Some(entry) = fields.next() {
            if entry.is_empty() || entry.starts_with("# ") {
                continue;
            }
            let (kind, rest) = entry.split_once(' ')?;
            // The number of the fields before the path.
            let before = match kind {
                "1" => 7,
                "2" => 8,
                "u" => 9,
                "?" => 0,
                _ => return None,
            };
            let path = rest.splitn(before + 1, ' ').nth(before)?;
            if kind == "2" {
                paths.push(fields.next()?.to_owned());
            }
            if kind != "?" || !skip.iter().any(|skipped| skipped == path) {
                // A repository in the worktree is a directory: `a/`.
                paths.push(path.trim_end_matches('/').to_owned());
            }
        }
        Some(paths)
    }

    /// The state of the title row of the project section.
    pub(crate) fn root_state(&self) -> RootState {
        RootState {
            branch: self.branch.clone(),
            uncommitted: self.changed.saturating_add(self.untracked),
        }
    }
}

/// Parses `+<ahead> -<behind>`.
fn parse_ahead_behind(text: &str) -> Option<(u32, u32)> {
    let (ahead, behind) = text.split_once(' ')?;
    let ahead = ahead.strip_prefix('+')?.parse().ok()?;
    let behind = behind.strip_prefix('-')?.parse().ok()?;
    Some((ahead, behind))
}

/// One commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// The short hash.
    pub hash: String,
    /// The first line of the message, without control characters.
    pub subject: String,
}

/// The result of `git diff --shortstat`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffStat {
    pub files: u32,
    pub insertions: u32,
    pub deletions: u32,
}

impl DiffStat {
    /// Parses ` 2 files changed, 5 insertions(+), 1 deletion(-)`. Empty
    /// text gives no changes.
    fn parse(text: &str) -> Self {
        let mut stat = Self::default();
        for part in text.trim().split(", ") {
            let Some((count, what)) = part.split_once(' ') else {
                continue;
            };
            let Ok(count) = count.parse() else { continue };
            if what.starts_with("file") {
                stat.files = count;
            } else if what.starts_with("insertion") {
                stat.insertions = count;
            } else if what.starts_with("deletion") {
                stat.deletions = count;
            }
        }
        stat
    }
}

/// A worktree in the worktree directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedWorktree {
    /// The directory name: the name of the session that `bdm` made it for.
    pub name: String,
    /// The branch. `None` for a detached `HEAD`.
    pub branch: Option<String>,
    /// The git state: from the last worktree check of its session, else
    /// from a check of the summary.
    pub state: WorktreeState,
}

/// Reads the git data of the project summary for `project_root`.
/// `worktree_setting` is the setting `agent.worktree_dir` and `base` the
/// setting `agent.base_branch`. `known` gives the worktree states of the
/// sessions by session name, so that git does not check these worktrees
/// again. The commit count of the other worktrees uses the heads of
/// `merged`. The file counts of the project root do not have the mount
/// point files at `mount_points` ([`worktree::mount_point_files`]). Returns
/// an error only when git cannot find the top level, for example outside a
/// git repository.
pub async fn read(
    project_root: &Path,
    worktree_setting: &Path,
    base: Option<&str>,
    known: &HashMap<String, WorktreeState>,
    merged: &Merged,
    mount_points: &[PathBuf],
) -> Result<ProjectGit> {
    let toplevel = worktree::toplevel(project_root).await?;
    let worktree_dir = worktree::worktrees_root(&toplevel, worktree_setting);
    let (remotes, status, last_commit, diff, worktrees) = tokio::join!(
        remotes(project_root),
        root_status(project_root, mount_points),
        last_commit(project_root),
        diff_stat(project_root),
        worktrees(project_root, &worktree_dir, base, known, merged),
    );
    let text = |err: crate::CoreError| err.to_string();
    Ok(ProjectGit {
        toplevel,
        remotes: remotes.map_err(text),
        status: status.map(|(status, _)| status).map_err(text),
        last_commit: last_commit.map_err(text),
        diff: diff.map_err(text),
        worktree_dir,
        worktrees: worktrees.map_err(text),
    })
}

fn args(list: &[&str]) -> Vec<OsString> {
    std::iter::once(NO_OPTIONAL_LOCKS)
        .chain(list.iter().copied())
        .map(OsString::from)
        .collect()
}

/// `git status --porcelain=v2 -z --branch` of the project root, with the
/// paths of the files ([`GitStatus::parse_files`]). The mount point files at `mount_points` do not count
/// ([`worktree::mount_point_files`]).
pub(crate) async fn root_status(
    project_root: &Path,
    mount_points: &[PathBuf],
) -> Result<(GitStatus, Vec<String>)> {
    let args = args(&[
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--untracked-files=all",
        "--ignore-submodules=dirty",
    ]);
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    let skip = if mount_points.is_empty() {
        Vec::new()
    } else {
        // git writes the paths relative to the top level.
        let toplevel = worktree::toplevel(project_root).await?;
        worktree::mount_point_files(&toplevel, mount_points).await?
    };
    Ok(GitStatus::parse_files(&text, &skip))
}

/// `git remote -v`: the fetch URL of each remote.
async fn remotes(project_root: &Path) -> Result<Vec<Remote>> {
    let text = run_git(project_root, &args(&["remote", "-v"]), STATE_TIMEOUT).await?;
    Ok(parse_remotes(&text))
}

fn parse_remotes(text: &str) -> Vec<Remote> {
    let mut out: Vec<Remote> = Vec::new();
    for line in text.lines() {
        let Some((name, rest)) = line.split_once('\t') else {
            continue;
        };
        let Some(url) = rest.strip_suffix(" (fetch)") else {
            continue;
        };
        if !out.iter().any(|remote| remote.name == name) {
            out.push(Remote {
                name: clean_line(name),
                url: clean_url(url),
            });
        }
    }
    out
}

/// `git log -1`: the short hash and the subject of `HEAD`.
async fn last_commit(project_root: &Path) -> Result<Commit> {
    let args = args(&[
        "log",
        "-1",
        "--no-show-signature",
        "--no-color",
        "--format=%h%x00%s",
    ]);
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    let text = text.trim_end_matches('\n');
    let (hash, subject) = text.split_once('\0').unwrap_or((text, ""));
    Ok(Commit {
        hash: hash.to_owned(),
        subject: clean_line(subject),
    })
}

/// `git diff --shortstat HEAD`: the changed lines of the tracked files,
/// staged or not.
async fn diff_stat(project_root: &Path) -> Result<DiffStat> {
    let args = args(&[
        "diff",
        "--shortstat",
        "--no-color",
        "--ignore-submodules=dirty",
        "HEAD",
        "--",
    ]);
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(DiffStat::parse(&text))
}

/// The worktrees in `dir`, from `git worktree list`, so that a worktree
/// without a session record is in the list too.
async fn worktrees(
    project_root: &Path,
    dir: &Path,
    base: Option<&str>,
    known: &HashMap<String, WorktreeState>,
    merged: &Merged,
) -> Result<Vec<ListedWorktree>> {
    let listed = worktree::list_for_state(project_root).await?;
    let found = {
        let dir = dir.to_path_buf();
        blocking(move || Ok(in_dir(&dir, listed))).await?
    };
    let unknown = found.iter().any(|(_, name, _)| !known.contains_key(name));
    let check = match unknown {
        true => Some(load_check(project_root, base, merged).await),
        false => None,
    };
    let mut out = Vec::with_capacity(found.len());
    for (path, name, branch) in found {
        let state = match (known.get(&name), &check) {
            (Some(state), _) => state.clone(),
            (None, Some(check)) => check_one(check.as_ref(), path, branch.as_deref()).await,
            (None, None) => WorktreeState::Unknown,
        };
        out.push(ListedWorktree {
            name,
            branch,
            state,
        });
    }
    out.sort_by(|a, b| (!a.state.has_work(), &a.name).cmp(&(!b.state.has_work(), &b.name)));
    Ok(out)
}

/// Reads a state check that uses the heads of `merged`. When git cannot
/// select the heads that the repository has, the count does not use them.
async fn load_check(
    project_root: &Path,
    base: Option<&str>,
    merged: &Merged,
) -> Result<StateCheck> {
    let mut check = StateCheck::load(project_root, base).await?;
    if let Err(err) = check.use_merged(project_root, merged).await {
        tracing::debug!(%err, "the summary does not use the merged pull requests");
    }
    Ok(check)
}

/// The listed worktrees whose directory is a child of `dir`, with their
/// directory names. A missing worktree directory counts too. It blocks the
/// thread.
fn in_dir(dir: &Path, listed: Vec<worktree::Listed>) -> Vec<(PathBuf, String, Option<String>)> {
    let dir = canonical_path(dir);
    listed
        .into_iter()
        .filter_map(|entry| {
            let name = entry.path.file_name()?.to_string_lossy().into_owned();
            let parent = canonical_path(entry.path.parent()?);
            (parent == dir).then(|| (entry.path, clean_line(&name), entry.branch))
        })
        .collect()
}

/// The git state of a worktree without a session record. A detached
/// worktree counts the commits of its `HEAD`.
async fn check_one(
    check: std::result::Result<&StateCheck, &crate::CoreError>,
    path: PathBuf,
    branch: Option<&str>,
) -> WorktreeState {
    let check = match check {
        Ok(check) => check,
        Err(err) => {
            tracing::debug!(%err, "the summary cannot check the worktrees");
            return WorktreeState::Unknown;
        }
    };
    let tree = Worktree {
        branch: branch.unwrap_or("HEAD").to_owned(),
        path,
        chosen: false,
    };
    // A worktree without a session record has no mount points.
    match check.run(&tree, &[], None).await {
        Ok(counts) => WorktreeState::Known(counts),
        Err(err) => {
            tracing::debug!(path = %tree.path.display(), %err, "worktree state unknown");
            WorktreeState::Unknown
        }
    }
}

/// Removes the user information from a remote URL, because it can hold a
/// token: `https://user:token@host/x` gives `https://host/x`, and the scp
/// form `user@host:x` gives `host:x`. Control characters become spaces.
pub fn clean_url(url: &str) -> String {
    let url = url.trim();
    let cleaned = match url.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let (authority, path) = rest.split_at(end);
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        None => {
            // The scp form has a `:` before the first `/`. A local path has
            // no `:` there.
            let head = url.split('/').next().unwrap_or(url);
            match head.split_once(':') {
                Some((user_host, _)) => match user_host.rsplit_once('@') {
                    Some((user, _)) => url[user.len() + 1..].to_owned(),
                    None => url.to_owned(),
                },
                None => url.to_owned(),
            }
        }
    };
    clean_line(&cleaned)
}

/// Replaces the control characters of text from git with spaces.
fn clean_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_url_shows_without_the_user_and_the_token() {
        let cases = [
            (
                "https://user:ghp_secret@github.com/org/repo.git",
                "https://github.com/org/repo.git",
            ),
            ("https://token@example.com", "https://example.com"),
            ("https://a:b@c@host:8443/x?y#z", "https://host:8443/x?y#z"),
            ("ssh://git@host:22/org/repo", "ssh://host:22/org/repo"),
            ("git@github.com:org/repo.git", "github.com:org/repo.git"),
            (
                "https://github.com/org/repo.git",
                "https://github.com/org/repo.git",
            ),
            ("/srv/git/repo.git", "/srv/git/repo.git"),
            ("../repo@2", "../repo@2"),
            ("file:///srv/repo.git", "file:///srv/repo.git"),
            ("https://host/a\u{1b}[2Jb", "https://host/a [2Jb"),
        ];
        for (url, shown) in cases {
            assert_eq!(clean_url(url), shown, "{url}");
            assert!(!clean_url(url).contains("secret"));
        }
    }

    #[test]
    fn status_gives_the_branch_the_upstream_and_the_file_counts() {
        let text = "# branch.oid 4f2a\0# branch.head main\0\
                    # branch.upstream origin/main\0# branch.ab +2 -1\0\
                    1 .M N... 100644 100644 100644 a a src/lib.rs\0\
                    1 M. N... 100644 100644 100644 a a src/main.rs\0\
                    1 MM N... 100644 100644 100644 a a README.md\0\
                    2 R. N... 100644 100644 100644 a a R100 new.rs\0old.rs\0\
                    u UU N... 100644 100644 100644 100644 a b c both.rs\0\
                    ? notes.txt\0? 1 x.txt\0";
        let (status, files) = GitStatus::parse_files(text, &[]);
        let paths = [
            "src/lib.rs",
            "src/main.rs",
            "README.md",
            "new.rs",
            "both.rs",
            "notes.txt",
            "1 x.txt",
        ];
        assert_eq!(files, paths);
        assert_eq!(
            status,
            GitStatus {
                branch: Some("main".to_owned()),
                oid: Some("4f2a".to_owned()),
                upstream: Some("origin/main".to_owned()),
                ahead_behind: Some((2, 1)),
                changed: 5,
                staged: 3,
                untracked: 2,
            }
        );
        // An untracked file of the skip list does not count. A tracked
        // file with the same path counts.
        let text = "1 A. N... 000000 100644 100644 a a .gitmodules\0\
                    ? .mcp.json\0? sub/.mcp.json\0? .claude/skills\0";
        let skip = [".mcp.json", ".claude/skills", ".gitmodules"].map(str::to_owned);
        let status = GitStatus::parse(text, &skip);
        assert_eq!((status.changed, status.untracked), (1, 1));
        assert_eq!(GitStatus::parse(text, &[]).untracked, 3);
        // No upstream, and an upstream that is gone.
        let none = GitStatus::parse("# branch.oid 4f2a\0# branch.head x\0", &[]);
        assert_eq!((none.upstream, none.ahead_behind), (None, None));
        let gone = GitStatus::parse("# branch.head x\0# branch.upstream origin/x\0", &[]);
        assert_eq!(gone.upstream.as_deref(), Some("origin/x"));
        assert_eq!(gone.ahead_behind, None);
        let detached = GitStatus::parse("# branch.oid 4f2a\0# branch.head (detached)\0", &[]);
        assert_eq!(detached.branch, None);
        let initial = GitStatus::parse("# branch.oid (initial)\0# branch.head main\0", &[]);
        assert_eq!(initial.oid, None);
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

    fn commit(root: &Path, file: &str, message: &str) {
        std::fs::write(root.join(file), format!("{message}\n")).unwrap();
        run(root, &["add", file]);
        run(root, &["commit", "-q", "-m", message]);
    }

    fn setting() -> &'static Path {
        Path::new(worktree::DEFAULT_WORKTREE_DIR)
    }

    #[tokio::test]
    async fn read_gives_each_part_of_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("project");
        std::fs::create_dir(&root).unwrap();
        run(&root, &["init", "-q", "-b", "main"]);
        commit(&root, "README.md", "first");
        // The upstream has one commit that main does not have.
        run(&root, &["checkout", "-q", "-b", "side"]);
        commit(&root, "side.txt", "side");
        run(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&root, &["checkout", "-q", "main"]);
        run(&root, &["branch", "-q", "-D", "side"]);
        commit(&root, "main.txt", "Add the main file");
        let url = "https://user:secret@example.com/org/demo.git";
        run(&root, &["remote", "add", "origin", url]);
        run(&root, &["config", "branch.main.remote", "origin"]);
        run(&root, &["config", "branch.main.merge", "refs/heads/main"]);
        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        std::fs::write(root.join("notes.txt"), "new\n").unwrap();
        let trees = root.join(".bdm/worktrees");
        std::fs::create_dir_all(&trees).unwrap();
        std::fs::write(trees.join(".gitignore"), "*\n").unwrap();
        run(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "bead/x",
                ".bdm/worktrees/bdm-x",
            ],
        );
        run(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "bead/y",
                ".bdm/worktrees/stray",
            ],
        );
        std::fs::write(trees.join("stray/work.txt"), "work\n").unwrap();
        // A worktree outside the worktree directory is not in the list.
        run(&root, &["worktree", "add", "-q", "-b", "other", "../other"]);

        // The session of bdm-x has a known state: git does not check it.
        let known = HashMap::from([("bdm-x".to_owned(), WorktreeState::Unknown)]);
        let git = read(&root, setting(), None, &known, &Merged::default(), &[])
            .await
            .unwrap();
        assert_eq!(git.toplevel, root);
        assert_eq!(git.worktree_dir, trees);
        let remotes = git.remotes.unwrap();
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].url, "https://example.com/org/demo.git");
        let status = git.status.unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!(status.ahead_behind, Some((1, 1)));
        assert_eq!((status.changed, status.staged, status.untracked), (1, 0, 1));
        assert_eq!(git.last_commit.unwrap().subject, "Add the main file");
        assert_eq!(
            git.diff.unwrap(),
            DiffStat {
                files: 1,
                insertions: 1,
                deletions: 1,
            }
        );
        let worktrees = git.worktrees.unwrap();
        let names: Vec<&str> = worktrees.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["stray", "bdm-x"], "the worktree with work is first");
        let WorktreeState::Known(counts) = &worktrees[0].state else {
            panic!("{:?}", worktrees[0].state);
        };
        assert_eq!((counts.untracked_files, counts.base.as_str()), (1, "main"));
        assert_eq!(worktrees[0].branch.as_deref(), Some("bead/y"));
        assert_eq!(worktrees[1].state, WorktreeState::Unknown);
    }

    #[tokio::test]
    async fn a_git_error_is_the_result_of_its_part_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("empty");
        std::fs::create_dir(&root).unwrap();
        run(&root, &["init", "-q", "-b", "main"]);
        let git = read(
            &root,
            setting(),
            None,
            &HashMap::new(),
            &Merged::default(),
            &[],
        )
        .await
        .unwrap();
        // A repository without a commit has no last commit and no `HEAD` to
        // compare.
        assert!(git.last_commit.unwrap_err().contains("log"));
        assert!(git.diff.is_err());
        assert_eq!(git.remotes.unwrap(), Vec::new());
        let status = git.status.unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.upstream, None);
        assert_eq!(git.worktrees.unwrap(), Vec::new());

        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        assert!(matches!(
            read(
                &outside,
                setting(),
                None,
                &HashMap::new(),
                &Merged::default(),
                &[],
            )
            .await,
            Err(crate::CoreError::NotGitRepository { .. })
        ));
    }

    #[test]
    fn diff_stat_and_remotes_parse() {
        assert_eq!(
            DiffStat::parse(" 2 files changed, 5 insertions(+), 1 deletion(-)\n"),
            DiffStat {
                files: 2,
                insertions: 5,
                deletions: 1,
            }
        );
        assert_eq!(
            DiffStat::parse(" 1 file changed, 1 deletion(-)\n"),
            DiffStat {
                files: 1,
                insertions: 0,
                deletions: 1,
            }
        );
        assert_eq!(DiffStat::parse(""), DiffStat::default());
        let text = "origin\thttps://u:t@example.com/a.git (fetch)\n\
                    origin\thttps://u:t@example.com/a.git (push)\n\
                    backup\t/srv/a.git (fetch)\n\
                    backup\t/srv/b.git (push)\n";
        assert_eq!(
            parse_remotes(text),
            vec![
                Remote {
                    name: "origin".to_owned(),
                    url: "https://example.com/a.git".to_owned(),
                },
                Remote {
                    name: "backup".to_owned(),
                    url: "/srv/a.git".to_owned(),
                },
            ]
        );
    }
}
