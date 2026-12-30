//! The heads of the merged pull requests (ARCHITECTURE 8.9).
//!
//! A squash merge or a rebase merge on the git host puts new commits on the
//! base branch, so the commits of the session branch never get into the
//! history of the base branch. But the head commit of the merged pull request
//! stays known: a commit in its history is merged work. [`merged_heads`] runs
//! `gh pr list --state merged` in the project root with the `gh` login of the
//! user. [`MergedHeads`] keeps the result, so the worktree checks call `gh`
//! at most once in [`MERGED_INTERVAL`]. The removal of a worktree uses the
//! same heads to delete the branch of a merged pull request
//! ([`MergedHeads::delete_branch`]).
//!
//! The heads come from the git host, so they are untrusted text. Only full
//! commit ids stay, so a head never becomes a flag of git.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::config::PrScope;
use crate::delegate::HostMerges;
use crate::pr_list::is_unavailable;
use crate::pull_request::{Call, Program, PullRequestError, Runner};
use crate::runtime::Runtime;
use crate::worktree::{self, REMOTE, STATE_TIMEOUT, StateCheck, is_commit_id};

/// The most merged pull requests that [`merged_heads`] reads.
pub const MERGED_LIMIT: u32 = 100;
/// The shortest time between two `gh` calls of [`MergedHeads::get`].
pub const MERGED_INTERVAL: Duration = Duration::from_secs(60);

/// The heads of the pull requests that were merged into one base branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Merged {
    /// The base branch as a git revision, for example `main` or
    /// `origin/main`. Empty when no `gh` call ran.
    pub base: String,
    /// The head commits: full commit ids.
    pub heads: Vec<String>,
}

/// The head commits of the last [`MERGED_LIMIT`] pull requests that were
/// merged into the base branch `base`. `base` is a git revision:
/// [`host_branch`] gives the branch on the git host. A head that is not a
/// full commit id does not stay. The call has the time limit of a state
/// check, because the worktree checks wait for it.
pub async fn merged_heads<R: Runner>(
    runner: &R,
    dir: &Path,
    base: &str,
) -> Result<Vec<String>, PullRequestError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Head {
        #[serde(default)]
        head_ref_oid: String,
    }
    let limit = MERGED_LIMIT.to_string();
    // One element, so a base that starts with `-` stays a value.
    let base = format!("--base={}", host_branch(base));
    let call = Call {
        timeout: STATE_TIMEOUT,
        ..Call::new(
            Program::Gh,
            dir,
            &[
                "pr",
                "list",
                "--state",
                "merged",
                &base,
                "--limit",
                &limit,
                "--json",
                "headRefOid",
            ],
        )
    };
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let raw: Vec<Head> = serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))?;
    Ok(raw
        .into_iter()
        .map(|head| head.head_ref_oid)
        .filter(|oid| is_commit_id(oid))
        .collect())
}

/// The merge commits of the merged pull requests from the branch `branch` whose
/// head is exactly `head`, a full commit id. The base branch does not matter:
/// the caller looks for the merge commit in its own base.
pub async fn merge_commits<R: Runner>(
    runner: &R,
    dir: &Path,
    branch: &str,
    head: &str,
) -> Result<Vec<String>, PullRequestError> {
    #[derive(Deserialize)]
    struct Commit {
        oid: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Pull {
        head_ref_oid: String,
        #[serde(default)]
        merge_commit: Option<Commit>,
    }
    let limit = MERGED_LIMIT.to_string();
    // One element, so a branch that starts with `-` stays a value.
    let branch = format!("--head={branch}");
    let fields = "headRefOid,mergeCommit";
    let args = [
        "pr", "list", "--state", "merged", &branch, "--limit", &limit, "--json", fields,
    ];
    let call = Call {
        timeout: STATE_TIMEOUT,
        ..Call::new(Program::Gh, dir, &args)
    };
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let pulls: Vec<Pull> = serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))?;
    let mut merges = Vec::new();
    for pull in pulls.into_iter().filter(|pull| pull.head_ref_oid == head) {
        match pull.merge_commit {
            Some(merge) if is_commit_id(&merge.oid) => merges.push(merge.oid),
            _ => {
                return Err(call.unexpected("a merged pull request has no merge commit".to_owned()));
            }
        }
    }
    Ok(merges)
}

/// The results of [`merge_commits`] for each branch and head. The status of a
/// run asks again and again, so a result stays for [`MERGED_INTERVAL`].
#[derive(Debug, Default)]
pub(crate) struct MergeCommits {
    last: tokio::sync::Mutex<HashMap<(String, String), (Instant, HostAnswer)>>,
}

type HostAnswer = Result<Vec<String>, String>;

impl MergeCommits {
    /// The result for the head `head` of `branch`. [`PrScope::Off`] runs no
    /// `gh`, and is an error: the git host gives no answer.
    pub(crate) async fn get<R: Runner>(
        &self,
        runner: &R,
        dir: &Path,
        scope: PrScope,
        (branch, head): (&str, &str),
        now: Instant,
    ) -> HostAnswer {
        if scope == PrScope::Off {
            return Err("the setting ui.pull_requests is off".to_owned());
        }
        // The lock stays during the call, so a second caller waits for the
        // result.
        let mut last = self.last.lock().await;
        last.retain(|_, (at, _)| now.saturating_duration_since(*at) < MERGED_INTERVAL);
        let key = (branch.to_owned(), head.to_owned());
        if let Some((_, answer)) = last.get(&key) {
            return answer.clone();
        }
        let answer = merge_commits(runner, dir, branch, head).await;
        let answer = answer.map_err(|err| err.to_string());
        last.insert(key, (now, answer.clone()));
        answer
    }
}

/// `None`: `bdm` has no agent runtime, and so no `gh`.
impl HostMerges for Option<&Runtime> {
    async fn merge_commits(&self, branch: &str, head: &str) -> HostAnswer {
        match self {
            Some(runtime) => runtime.merge_commits(branch, head).await,
            None => Err("the agent runtime is not available".to_owned()),
        }
    }
}

/// The branch on the git host of the base revision `base`: without
/// `refs/heads/`, or without `refs/remotes/origin/` or `origin/`.
pub fn host_branch(base: &str) -> &str {
    if let Some(branch) = base.strip_prefix("refs/heads/") {
        return branch;
    }
    base.strip_prefix("refs/remotes/")
        .unwrap_or(base)
        .strip_prefix(REMOTE)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(base)
}

/// The result of the last `gh` call of [`MergedHeads::get`].
#[derive(Debug, Clone)]
struct Loaded {
    merged: Merged,
    at: Instant,
    /// The error of the call, so that the log gets one entry for each new
    /// error and not one each minute.
    error: Option<String>,
}

/// The heads of the merged pull requests from the last `gh` call for each
/// base branch. The sessions can have different base branches (ARCHITECTURE
/// 8.25).
#[derive(Debug, Default)]
pub(crate) struct MergedHeads {
    last: Mutex<HashMap<String, Loaded>>,
    /// Orders the `gh` calls: a second caller waits and uses the result of
    /// the first.
    load: tokio::sync::Mutex<()>,
}

impl MergedHeads {
    /// The heads of the pull requests that were merged into `base`. `gh` runs
    /// in `dir` when there is no result for this base, or when it is
    /// [`MERGED_INTERVAL`] older than `now`. A failed call keeps the heads of
    /// the last call for the same base until the next call.
    pub(crate) async fn get<R: Runner>(
        &self,
        runner: &R,
        dir: &Path,
        base: &str,
        now: Instant,
    ) -> Merged {
        let _load = self.load.lock().await;
        let old = self.lock().get(base).cloned();
        if let Some(old) = &old
            && now.saturating_duration_since(old.at) < MERGED_INTERVAL
        {
            return old.merged.clone();
        }
        let (heads, error) = match merged_heads(runner, dir, base).await {
            Ok(heads) => (heads, None),
            Err(err) => {
                let text = err.to_string();
                if old.as_ref().and_then(|old| old.error.as_ref()) != Some(&text) {
                    // A project without gh or without a GitHub remote is a
                    // normal case.
                    if is_unavailable(&err) {
                        tracing::debug!(%err, "no heads of merged pull requests");
                    } else {
                        tracing::warn!(%err, "cannot read the merged pull requests");
                    }
                }
                let heads = old.map(|old| old.merged.heads).unwrap_or_default();
                (heads, Some(text))
            }
        };
        let merged = Merged {
            base: base.to_owned(),
            heads,
        };
        let loaded = Loaded {
            merged: merged.clone(),
            at: now,
            error,
        };
        self.lock().insert(base.to_owned(), loaded);
        merged
    }

    /// Reads the base branch and the worktrees for a round of worktree
    /// checks ([`StateCheck::load`]), and gives the check the heads of the
    /// pull requests that were merged into the base branch ([`Self::get`]).
    /// `base` is the base in the records of the sessions, else the setting
    /// `agent.base_branch`. [`PrScope::Off`] runs no
    /// `gh`. When git cannot select the heads that the repository has, the
    /// count does not use them.
    pub(crate) async fn state_check<R: Runner>(
        &self,
        runner: &R,
        project_root: &Path,
        base: Option<&str>,
        scope: PrScope,
    ) -> crate::Result<StateCheck> {
        let mut check = StateCheck::load(project_root, base).await?;
        if scope == PrScope::Off {
            return Ok(check);
        }
        let merged = self
            .get(runner, project_root, check.base(), Instant::now())
            .await;
        if let Err(err) = check.use_merged(project_root, &merged).await {
            tracing::debug!(%err, "the commit count does not use the merged pull requests");
        }
        Ok(check)
    }

    /// Deletes the branch `branch` when the head of a pull request that was
    /// merged into the base branch has the branch head in its history
    /// ([`worktree::delete_merged_branch`]). The heads come from
    /// [`Self::get`], so they agree with the commit count of the worktree
    /// checks. `base` is the base in the record of the session, else the
    /// setting `agent.base_branch`. `chosen`: the
    /// operator chose the branch at the start. [`PrScope::Off`] runs no
    /// `gh` and keeps the branch. Returns false when the branch stays.
    pub(crate) async fn delete_branch<R: Runner>(
        &self,
        runner: &R,
        project_root: &Path,
        base: Option<&str>,
        scope: PrScope,
        branch: &str,
        chosen: bool,
    ) -> crate::Result<bool> {
        if scope == PrScope::Off {
            return Ok(false);
        }
        let base = worktree::base_branch(project_root, base).await?;
        let merged = self.get(runner, project_root, &base, Instant::now()).await;
        worktree::delete_merged_branch(project_root, branch, chosen, &merged.heads).await
    }

    /// The heads of the last call for `base`, without a call of `gh`.
    pub(crate) fn last(&self, base: &str) -> Merged {
        self.lock()
            .get(base)
            .map(|loaded| loaded.merged.clone())
            .unwrap_or_default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Loaded>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pull_request::{Finished, SystemRunner};
    use crate::session::model::Worktree;
    use crate::worktree::{DEFAULT_WORKTREE_DIR, prepare};

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";

    /// Gives the answers in order and keeps the calls.
    struct Fake {
        answers: Mutex<Vec<Finished>>,
        calls: Mutex<Vec<Call>>,
    }

    impl Fake {
        fn new(answers: &[(bool, &str)]) -> Self {
            let answers = answers
                .iter()
                .rev()
                .map(|(success, text)| Finished {
                    success: *success,
                    stdout: if *success { text } else { "" }.to_owned(),
                    stderr: if *success { "" } else { text }.to_owned(),
                    ..Finished::default()
                })
                .collect();
            Self {
                answers: Mutex::new(answers),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn lines(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(Call::shown).collect()
        }
    }

    impl Runner for Fake {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.calls.lock().unwrap().push(call.clone());
            Ok(self.answers.lock().unwrap().pop().expect("an answer"))
        }
    }

    fn output(heads: &[&str]) -> String {
        let items: Vec<String> = heads
            .iter()
            .map(|oid| format!("{{\"headRefOid\":\"{oid}\"}}"))
            .collect();
        format!("[{}]\n", items.join(","))
    }

    #[tokio::test]
    async fn the_heads_are_the_full_commit_ids_of_the_merged_pull_requests() {
        let text = output(&[A, "--exec=x", "abc", ""]);
        let fake = Fake::new(&[(true, &text)]);
        let heads = merged_heads(&fake, Path::new("/repo"), "origin/main")
            .await
            .unwrap();
        assert_eq!(heads, [A]);
        assert_eq!(
            fake.lines(),
            ["gh pr list --state merged --base=main --limit 100 --json headRefOid"]
        );
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls[0].dir, Path::new("/repo"));
        assert_eq!(calls[0].timeout, STATE_TIMEOUT);

        let fake = Fake::new(&[(true, "{")]);
        let err = merged_heads(&fake, Path::new("/repo"), "main")
            .await
            .unwrap_err();
        assert!(matches!(err, PullRequestError::Output { .. }), "{err:?}");
    }

    #[test]
    fn the_host_branch_has_no_ref_prefix_and_no_remote() {
        assert_eq!(host_branch("main"), "main");
        assert_eq!(host_branch("refs/heads/main"), "main");
        assert_eq!(host_branch("origin/main"), "main");
        assert_eq!(host_branch("refs/remotes/origin/release/1"), "release/1");
        assert_eq!(host_branch("upstream/main"), "upstream/main");
        assert_eq!(host_branch("originals"), "originals");
    }

    #[tokio::test]
    async fn gh_runs_once_in_the_interval_and_a_failure_keeps_the_heads() {
        let fake = Fake::new(&[
            (true, &output(&[A])),
            (false, "HTTP 502: Bad Gateway"),
            (true, &output(&[B])),
            (true, "[]"),
        ]);
        let cache = MergedHeads::default();
        let dir = Path::new("/repo");
        let start = Instant::now();
        let merged = |heads: &[&str]| Merged {
            base: "main".to_owned(),
            heads: heads.iter().map(|oid| (*oid).to_owned()).collect(),
        };
        assert_eq!(cache.last("main"), Merged::default());
        assert_eq!(cache.get(&fake, dir, "main", start).await, merged(&[A]));
        let later = start + MERGED_INTERVAL / 2;
        assert_eq!(cache.get(&fake, dir, "main", later).await, merged(&[A]));
        assert_eq!(fake.lines().len(), 1);

        // A failed call keeps the heads.
        let next = start + MERGED_INTERVAL;
        assert_eq!(cache.get(&fake, dir, "main", next).await, merged(&[A]));
        assert_eq!(fake.lines().len(), 2);
        let next = next + MERGED_INTERVAL;
        assert_eq!(cache.get(&fake, dir, "main", next).await, merged(&[B]));
        assert_eq!(cache.last("main"), merged(&[B]));

        // Another base calls gh at once and does not get the old heads.
        let other = cache.get(&fake, dir, "release", next).await;
        assert_eq!(other.base, "release");
        assert!(other.heads.is_empty());
        assert_eq!(fake.lines().len(), 4);
        assert!(fake.lines()[3].contains("--base=release"));
        // The two bases keep their results, so gh does not run again.
        assert_eq!(cache.get(&fake, dir, "main", next).await, merged(&[B]));
        assert_eq!(cache.get(&fake, dir, "release", next).await, other);
        assert_eq!(fake.lines().len(), 4);
    }

    #[tokio::test]
    async fn only_a_merged_pull_request_of_the_exact_head_gives_its_merge_commit() {
        let merge = "3".repeat(40);
        let text = format!(
            r#"[{{"headRefOid":"{A}","mergeCommit":{{"oid":"{merge}"}}}},
                {{"headRefOid":"{B}","mergeCommit":null}}]"#
        );
        let answers = [(true, text.as_str()), (true, &text), (true, &text)];
        let fake = Fake::new(&answers);
        let dir = Path::new("/repo");
        let found = merge_commits(&fake, dir, "bead/x-1", A).await.unwrap();
        assert_eq!(found, [merge]);
        assert_eq!(
            fake.lines(),
            ["gh pr list --state merged --head=bead/x-1 --limit 100 --json headRefOid,mergeCommit"]
        );
        let other = "4".repeat(40);
        let found = merge_commits(&fake, dir, "bead/x-1", &other).await.unwrap();
        assert!(found.is_empty());
        // Without a merge commit, bdm cannot examine the base.
        let err = merge_commits(&fake, dir, "bead/x-1", B).await.unwrap_err();
        assert!(err.to_string().contains("no merge commit"), "{err}");
    }

    #[tokio::test]
    async fn the_merge_of_a_head_is_read_once_in_the_interval() {
        let fake = Fake::new(&[(false, "HTTP 502: Bad Gateway"), (true, "[]"), (true, "[]")]);
        let (cache, dir, start) = (MergeCommits::default(), Path::new("/repo"), Instant::now());
        let get = |scope, head, now| cache.get(&fake, dir, scope, ("bead/x-1", head), now);
        let off = get(PrScope::Off, A, start).await.unwrap_err();
        assert!(off.contains("ui.pull_requests"), "{off}");
        assert!(fake.lines().is_empty());
        for _ in 0..2 {
            let err = get(PrScope::Mine, A, start).await.unwrap_err();
            assert!(err.contains("502"), "{err}");
        }
        assert_eq!(fake.lines().len(), 1);
        // Another head and a later time ask again.
        assert_eq!(get(PrScope::Mine, B, start).await, Ok(Vec::new()));
        let later = start + MERGED_INTERVAL;
        assert_eq!(get(PrScope::Mine, A, later).await, Ok(Vec::new()));
        assert_eq!(fake.lines().len(), 3);
    }

    /// A `gh` that writes its arguments to `gh.log` and gives the merged
    /// pull requests of the file `merged.json`.
    const FAKE_GH: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
printf '%s\n' "$*" >> "$dir/gh.log"
case "$1 $2 $3 $4" in
  "pr list --state merged") cat "$dir/merged.json" ;;
  *) echo "fake gh: unknown command $*" >&2; exit 1 ;;
esac
"#;

    #[tokio::test]
    async fn the_system_runner_reads_the_heads_from_a_fake_gh() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        beadmux_testutil::write_executable(&gh, FAKE_GH);
        std::fs::write(dir.path().join("merged.json"), output(&[A, B])).unwrap();
        let runner = SystemRunner::with_gh(&gh);
        let heads = merged_heads(&runner, dir.path(), "main").await.unwrap();
        assert_eq!(heads, [A, B]);
        let log = std::fs::read_to_string(dir.path().join("gh.log")).unwrap();
        assert_eq!(
            log,
            "pr list --state merged --base=main --limit 100 --json headRefOid\n"
        );

        // A missing gh is not available, and the cache has no heads.
        let missing = SystemRunner::with_gh(dir.path().join("no-gh"));
        let err = merged_heads(&missing, dir.path(), "main")
            .await
            .unwrap_err();
        assert!(is_unavailable(&err), "{err:?}");
        let cache = MergedHeads::default();
        let merged = cache
            .get(&missing, dir.path(), "main", Instant::now())
            .await;
        assert!(merged.heads.is_empty());
    }

    /// Runs git in `dir` and returns its stdout. The test fails when git
    /// fails.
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
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// The commit count of `tree` in a round of checks.
    async fn count<R: Runner>(
        cache: &MergedHeads,
        runner: &R,
        root: &Path,
        scope: PrScope,
        tree: &Worktree,
    ) -> u32 {
        let check = cache.state_check(runner, root, None, scope).await.unwrap();
        check.run(tree, &[], None).await.unwrap().unmerged_commits
    }

    /// Makes a worktree for the bead `id` with one commit for each text.
    async fn worktree_with(root: &Path, id: &str, texts: &[&str]) -> Worktree {
        let name = format!("bdm-{id}");
        let tree = prepare(root, Path::new(DEFAULT_WORKTREE_DIR), &name, id, None, None)
            .await
            .unwrap()
            .worktree;
        for text in texts {
            std::fs::write(tree.path.join(format!("{id}.txt")), text).unwrap();
            git(&tree.path, &["add", "-A"]);
            git(&tree.path, &["commit", "-q", "-m", text]);
        }
        tree
    }

    #[tokio::test]
    async fn a_round_of_checks_does_not_count_the_commits_of_a_merged_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("README.md"), "test\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let merged_tree = worktree_with(&root, "x", &["one", "two"]).await;
        let open_tree = worktree_with(&root, "y", &["work"]).await;
        // The pull request of bead/x was squash-merged on the git host, and
        // the user pulled main.
        let head = git(&merged_tree.path, &["rev-parse", "HEAD"]);
        git(&root, &["merge", "-q", "--squash", &merged_tree.branch]);
        git(&root, &["commit", "-q", "-m", "x (#1)"]);
        let gh = base.join("gh");
        beadmux_testutil::write_executable(&gh, FAKE_GH);
        std::fs::write(base.join("merged.json"), output(&[&head])).unwrap();
        let runner = SystemRunner::with_gh(&gh);
        let gh_calls = || {
            std::fs::read_to_string(base.join("gh.log"))
                .unwrap_or_default()
                .lines()
                .count()
        };

        let cache = MergedHeads::default();
        let mine = PrScope::Mine;
        assert_eq!(count(&cache, &runner, &root, mine, &merged_tree).await, 0);
        assert_eq!(count(&cache, &runner, &root, mine, &open_tree).await, 1);
        assert_eq!(gh_calls(), 1, "the second round uses the last heads");

        // Without gh, and with `ui.pull_requests = "off"`, the count stays.
        let missing = SystemRunner::with_gh(base.join("no-gh"));
        let fresh = MergedHeads::default();
        assert_eq!(count(&fresh, &missing, &root, mine, &merged_tree).await, 2);
        let off = PrScope::Off;
        let fresh = MergedHeads::default();
        assert_eq!(count(&fresh, &runner, &root, off, &merged_tree).await, 2);
        assert_eq!(gh_calls(), 1, "off runs no gh");

        // A commit after the merge counts again.
        std::fs::write(merged_tree.path.join("x.txt"), "three").unwrap();
        git(&merged_tree.path, &["commit", "-q", "-a", "-m", "three"]);
        assert_eq!(count(&cache, &runner, &root, mine, &merged_tree).await, 1);
    }

    #[tokio::test]
    async fn the_removal_deletes_the_branch_of_a_squash_merged_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("README.md"), "test\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        // Both pull requests were squash-merged. The branch of y got a commit
        // after the merge.
        let merged_tree = worktree_with(&root, "x", &["one", "two"]).await;
        let later_tree = worktree_with(&root, "y", &["one", "two"]).await;
        let mut heads = Vec::new();
        for tree in [&merged_tree, &later_tree] {
            heads.push(git(&tree.path, &["rev-parse", "HEAD"]));
            git(&root, &["merge", "-q", "--squash", &tree.branch]);
            git(&root, &["commit", "-q", "-m", &tree.branch]);
        }
        std::fs::write(later_tree.path.join("y.txt"), "three").unwrap();
        git(&later_tree.path, &["commit", "-q", "-a", "-m", "three"]);
        for tree in [&merged_tree, &later_tree] {
            worktree::remove(&root, &tree.path, &[]).await.unwrap();
            let err = worktree::delete_branch(&root, &tree.branch, false).await;
            assert!(err.is_err(), "git branch -d refuses {}", tree.branch);
        }
        let gh = base.join("gh");
        beadmux_testutil::write_executable(&gh, FAKE_GH);
        let heads: Vec<&str> = heads.iter().map(String::as_str).collect();
        std::fs::write(base.join("merged.json"), output(&heads)).unwrap();
        let runner = SystemRunner::with_gh(&gh);
        let branches = || {
            git(
                &root,
                &["branch", "--list", "bead/*", "--format=%(refname:short)"],
            )
        };
        let both = "bead/x\nbead/y";
        let mine = PrScope::Mine;

        // Without gh, and with `ui.pull_requests = "off"`, the branch stays.
        let missing = SystemRunner::with_gh(base.join("no-gh"));
        let cache = MergedHeads::default();
        let deleted = cache
            .delete_branch(&missing, &root, None, mine, &merged_tree.branch, false)
            .await;
        assert!(!deleted.unwrap());
        let deleted = cache
            .delete_branch(
                &runner,
                &root,
                None,
                PrScope::Off,
                &merged_tree.branch,
                false,
            )
            .await;
        assert!(!deleted.unwrap());
        assert!(!base.join("gh.log").exists(), "off runs no gh");
        assert_eq!(branches(), both);

        // With the heads of gh, the branch of the merged pull request goes,
        // and the branch with a commit after the merge stays.
        let cache = MergedHeads::default();
        let deleted = cache
            .delete_branch(&runner, &root, None, mine, &later_tree.branch, false)
            .await;
        assert!(!deleted.unwrap());
        let deleted = cache
            .delete_branch(&runner, &root, None, mine, &merged_tree.branch, false)
            .await;
        assert!(deleted.unwrap());
        assert_eq!(branches(), "bead/y");
        let log = std::fs::read_to_string(base.join("gh.log")).unwrap();
        assert_eq!(
            log, "pr list --state merged --base=main --limit 100 --json headRefOid\n",
            "the second deletion uses the last heads"
        );
    }
}
