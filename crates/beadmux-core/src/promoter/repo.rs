//! The git calls of a promotion. All of them run in the project root on the
//! host, with full commit ids where a branch can move.
//!
//! The agents can write objects of the repository and the branches below
//! `bead/`. So git reads no replace object and no commit graph file, and
//! never uses the git directory of a worktree.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::pull_request::{Call, Finished, PUSH_TIMEOUT, Program, PullRequestError, Runner};
use crate::worktree::{BRANCH_PREFIX, REMOTE, is_commit_id, list_for_state};

/// The arguments before each git command.
const SAFE: [&str; 3] = ["--no-replace-objects", "-c", "core.commitGraph=false"];
/// The hooks that a push runs: git also writes the remote branch
/// `refs/remotes/origin/<branch>`.
pub(super) const PUSH_HOOKS: [&str; 2] = ["pre-push", "reference-transaction"];
/// The hook that the update of a local branch runs.
pub(super) const REF_HOOKS: [&str; 1] = ["reference-transaction"];

type Result<T> = std::result::Result<T, PullRequestError>;

/// The heads of one branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Heads {
    pub local: Option<String>,
    /// The head on `origin` now, not the last fetched head.
    pub remote: Option<String>,
}

/// How the two heads of a branch agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Newest {
    /// One head contains the other one.
    Commit(String),
    Missing,
    Diverged,
}

/// The programs of the git configuration that a promotion can start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Programs {
    /// The names of `merge.<name>.driver`.
    drivers: Vec<String>,
    /// The keys `hook.<name>.command`.
    hooks: Vec<String>,
}

pub(super) struct Repo<'a, R> {
    pub runner: &'a R,
    pub root: &'a Path,
}

impl<R: Runner> Repo<'_, R> {
    fn call(&self, args: &[&str]) -> Call {
        let args: Vec<&str> = SAFE.iter().chain(args).copied().collect();
        Call::new(Program::Git, self.root, &args)
    }

    async fn text(&self, args: &[&str]) -> Result<String> {
        self.stdout(&self.call(args)).await
    }

    async fn stdout(&self, call: &Call) -> Result<String> {
        let finished = self.runner.run(call).await?;
        if finished.success {
            Ok(finished.stdout)
        } else {
            Err(call.failed(&finished))
        }
    }

    /// Runs a command whose exit status 1 is an answer and not an error.
    /// `None`: the exit status is 1.
    async fn answer(&self, args: &[&str]) -> Result<Option<String>> {
        let call = self.call(args);
        match self.runner.run(&call).await? {
            Finished {
                success: true,
                stdout,
                ..
            } => Ok(Some(stdout)),
            Finished { code: Some(1), .. } => Ok(None),
            finished => Err(call.failed(&finished)),
        }
    }

    async fn commit_id(&self, args: &[&str]) -> Result<String> {
        let call = self.call(args);
        let text = self.stdout(&call).await?;
        let id = text.trim();
        if is_commit_id(id) {
            Ok(id.to_owned())
        } else {
            Err(call.unexpected("no object id in the output"))
        }
    }

    pub async fn has_remote(&self) -> Result<bool> {
        let text = self.text(&["remote"]).await?;
        Ok(text.lines().any(|line| line == REMOTE))
    }

    /// The heads of `branches`. With `remote`, git asks `origin`, and gets the
    /// commits that the repository does not have. It writes no ref.
    pub async fn heads(&self, branches: &[&str], remote: bool) -> Result<HashMap<String, Heads>> {
        let refs: Vec<String> = branches.iter().map(|b| format!("refs/heads/{b}")).collect();
        let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
        let mut out: HashMap<String, Heads> = branches
            .iter()
            .map(|branch| ((*branch).to_owned(), Heads::default()))
            .collect();
        let mut args = vec![
            "for-each-ref",
            "--format=%(objectname) %(refname) %(symref)",
        ];
        args.extend(&refs);
        for (oid, name) in parse_refs(&self.text(&args).await?) {
            if let Some(heads) = out.get_mut(name) {
                heads.local = Some(oid.to_owned());
            }
        }
        if !remote {
            return Ok(out);
        }
        let mut args = vec!["ls-remote", REMOTE];
        args.extend(&refs);
        let text = self.text(&args).await?;
        let mut missing = Vec::new();
        for (oid, name) in parse_refs(&text) {
            if let Some(heads) = out.get_mut(name) {
                heads.remote = Some(oid.to_owned());
                if !self.has_commit(oid).await? {
                    missing.push(format!("refs/heads/{name}"));
                }
            }
        }
        if !missing.is_empty() {
            let mut args = vec![
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                // Without it, git also writes refs/remotes/origin/*.
                "--refmap=",
                REMOTE,
            ];
            args.extend(missing.iter().map(String::as_str));
            let call = Call {
                timeout: PUSH_TIMEOUT,
                ..self.call(&args)
            };
            self.stdout(&call).await?;
        }
        Ok(out)
    }

    /// The heads of the branches below `bead/` and of `branches`.
    pub async fn session_heads(&self, branches: &[&str]) -> Result<BTreeMap<String, String>> {
        let mut refs = vec![format!("refs/heads/{BRANCH_PREFIX}")];
        refs.extend(branches.iter().map(|branch| format!("refs/heads/{branch}")));
        let mut args = vec![
            "for-each-ref",
            "--format=%(objectname) %(refname) %(symref)",
        ];
        args.extend(refs.iter().map(String::as_str));
        let text = self.text(&args).await?;
        Ok(parse_refs(&text)
            .map(|(oid, name)| (name.to_owned(), oid.to_owned()))
            .collect())
    }

    /// The commits of `head` that neither `base` nor `start` has. With
    /// `first_parent`, only the line of the first parents.
    pub async fn made(
        &self,
        head: &str,
        base: &str,
        start: Option<&str>,
        first_parent: bool,
    ) -> Result<Vec<String>> {
        let mut args = vec!["rev-list"];
        args.extend(first_parent.then_some("--first-parent"));
        args.extend([head, "--not", base]);
        args.extend(start);
        args.push("--");
        let text = self.text(&args).await?;
        Ok(text.lines().map(str::to_owned).collect())
    }

    pub async fn has_commit(&self, oid: &str) -> Result<bool> {
        let object = format!("{oid}^{{commit}}");
        let call = self.call(&["cat-file", "-e", &object]);
        Ok(self.runner.run(&call).await?.success)
    }

    pub async fn is_ancestor(&self, old: &str, new: &str) -> Result<bool> {
        if old == new {
            return Ok(true);
        }
        let args = ["merge-base", "--is-ancestor", old, new];
        Ok(self.answer(&args).await?.is_some())
    }

    pub async fn newest(&self, heads: &Heads) -> Result<Newest> {
        let (local, remote) = match (&heads.local, &heads.remote) {
            (Some(local), Some(remote)) => (local, remote),
            (Some(one), None) | (None, Some(one)) => return Ok(Newest::Commit(one.clone())),
            (None, None) => return Ok(Newest::Missing),
        };
        Ok(if self.is_ancestor(remote, local).await? {
            Newest::Commit(local.clone())
        } else if self.is_ancestor(local, remote).await? {
            Newest::Commit(remote.clone())
        } else {
            Newest::Diverged
        })
    }

    /// The commits of `head` that `base` does not have, the oldest first.
    pub async fn range(&self, base: &str, head: &str) -> Result<Vec<String>> {
        let range = format!("{base}..{head}");
        let text = self
            .text(&["rev-list", "--reverse", "--topo-order", &range, "--"])
            .await?;
        Ok(text.lines().map(str::to_owned).collect())
    }

    /// The subjects of the commits of [`Repo::range`].
    pub async fn subjects(&self, base: &str, head: &str) -> Result<String> {
        let range = format!("{base}..{head}");
        let args = [
            "log",
            "--reverse",
            "--no-show-signature",
            "--format=%s",
            &range,
            "--",
        ];
        self.text(&args).await
    }

    /// The complete patch between two trees. No attribute and no setting of
    /// the repository hides a change: `--text` also shows a file that
    /// `.gitattributes` calls binary.
    pub async fn patch(&self, old: &str, new: &str) -> Result<String> {
        self.text(&[
            "diff-tree",
            "-r",
            "--patch",
            "--text",
            "--unified=3",
            "--find-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--submodule=short",
            old,
            new,
            "--",
        ])
        .await
    }

    /// True when a commit of the range changes a file below `.github`, also
    /// when a later commit takes the change back.
    pub async fn changes_workflows(&self, base: &str, head: &str) -> Result<bool> {
        let range = format!("{base}..{head}");
        let args = [
            "log",
            "--full-history",
            "--no-follow",
            "--no-show-signature",
            "--no-ext-diff",
            "--no-renames",
            "--name-only",
            // The changes of a merge commit against all its parents.
            "-c",
            "--format=",
            &range,
            "--",
            ":(top).github",
        ];
        Ok(!self.text(&args).await?.trim().is_empty())
    }

    /// The commits of `merged` that have the same change as a commit of
    /// `head`: the commits of a rebase merge.
    pub async fn same_changes(&self, merged: &str, head: &str) -> Result<Vec<String>> {
        let range = format!("{merged}...{head}");
        let args = ["rev-list", "--left-only", "--cherry-mark", &range, "--"];
        let text = self.text(&args).await?;
        let same = text.lines().filter_map(|line| line.strip_prefix('='));
        Ok(same.map(str::to_owned).collect())
    }

    pub async fn programs(&self) -> Result<Programs> {
        let args = [
            "config",
            "--name-only",
            "-z",
            "--get-regexp",
            r"^(hook|merge)\..*\.(command|driver)$",
        ];
        let text = self.answer(&args).await?.unwrap_or_default();
        let mut found = Programs::default();
        for key in text.split('\0') {
            if let Some(name) = key.strip_prefix("merge.") {
                found
                    .drivers
                    .extend(name.strip_suffix(".driver").map(str::to_owned));
            } else if key.starts_with("hook.") {
                found.hooks.push(key.to_owned());
            }
        }
        Ok(found)
    }

    /// The hooks of `names` that git would run on the host.
    pub async fn hooks(&self, names: &[&str], programs: &Programs) -> Result<Vec<String>> {
        let dirs = crate::worktree::git_dirs(self.root, None).await?;
        let dirs = dirs.map(|dirs| dirs.hooks).unwrap_or_default();
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let found = crate::fsutil::blocking(move || {
            let active = |name: &String| dirs.iter().any(|dir| is_active(&dir.join(name)));
            Ok(names.into_iter().filter(active).collect::<Vec<_>>())
        });
        let mut found = found.await?;
        found.extend(programs.hooks.iter().cloned());
        Ok(found)
    }

    /// The tree of the merge of two commits. `None`: a conflict. git starts no
    /// merge driver of the configuration: a file that needs one is a conflict.
    pub async fn merge(
        &self,
        base: &str,
        head: &str,
        programs: &Programs,
    ) -> Result<Option<String>> {
        let mut args = Vec::new();
        for name in &programs.drivers {
            if name.contains(['=', '\n']) {
                return Ok(None);
            }
            args.push("-c".to_owned());
            args.push(format!("merge.{name}.driver=false"));
        }
        let command = ["merge-tree", "--write-tree", "--no-messages", base, head];
        args.extend(command.map(str::to_owned));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let Some(text) = self.answer(&args).await? else {
            return Ok(None);
        };
        let tree = text.trim();
        if is_commit_id(tree) {
            Ok(Some(tree.to_owned()))
        } else {
            Err(self.call(&args).unexpected("no tree id in the output"))
        }
    }

    pub async fn commit_merge(
        &self,
        tree: &str,
        base: &str,
        head: &str,
        message: &str,
    ) -> Result<String> {
        self.commit_id(&["commit-tree", tree, "-p", base, "-p", head, "-m", message])
            .await
    }

    /// Moves the local branch from `old` to `new`. git refuses it when the
    /// branch moved.
    pub async fn update(&self, branch: &str, old: &str, new: &str) -> Result<()> {
        let name = format!("refs/heads/{branch}");
        self.text(&["update-ref", "-m", "bdm promote", &name, new, old])
            .await?;
        Ok(())
    }

    /// Pushes the commit to the branch on `origin`, and nothing else.
    pub async fn push(&self, commit: &str, branch: &str) -> Result<()> {
        let refspec = format!("{commit}:refs/heads/{branch}");
        let args = [
            "push",
            "--no-follow-tags",
            "--recurse-submodules=no",
            REMOTE,
            &refspec,
        ];
        let call = Call {
            timeout: PUSH_TIMEOUT,
            ..self.call(&args)
        };
        self.stdout(&call).await?;
        Ok(())
    }

    /// The worktree that has the branch checked out.
    pub async fn checked_out(&self, branch: &str) -> Result<Option<PathBuf>> {
        let list = list_for_state(self.root).await?;
        let found = list
            .into_iter()
            .find(|tree| tree.branch.as_deref() == Some(branch));
        Ok(found.map(|tree| tree.path))
    }
}

/// The lines `<oid> <name>` of `for-each-ref` and `ls-remote`. The name has no
/// `refs/heads/`. A symbolic ref has a third field and does not count: an
/// update would move another branch.
fn parse_refs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let (oid, name) = (fields.next()?, fields.next()?);
        let name = name.strip_prefix("refs/heads/")?;
        (fields.next().is_none() && is_commit_id(oid)).then_some((oid, name))
    })
}

fn is_active(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}
