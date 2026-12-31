//! The summary file and the publishing of a proposal.
//!
//! [`Publisher::summary`] makes the local summary. It needs no permission
//! and makes no remote call.
//!
//! [`Publisher::publish`] is the only remote write of a deliver run. The
//! operator authorizes it one time, at the start of the run
//! ([`authorize`], [`PublishAuthority`]): one remote name, its push URL and
//! one target branch. The steps, under the step lock of the run:
//!
//! 1. Local checks: the run is active, it has an authorization, the
//!    proposal is ready, and git pushes to the authorized URL for the
//!    remote. Before the end of this step, there is no remote call, also no
//!    read.
//! 2. `gh pr list` for the proposal branch. A pull request that somebody
//!    closed or merged gives a hold. A pull request to another target is
//!    refused.
//! 3. `git ls-remote`. A remote branch with a commit that the proposal does
//!    not have is refused. A branch at the present head needs no push.
//! 4. When a hook would run on the host, `bdm` stops, as a promotion does.
//! 5. The verdict again, from facts that `bdm` reads again. Then the push of
//!    the exact commit, without force, to the authorized URL.
//! 6. The open pull request gets the new text, else `bdm` opens one.
//! 7. Each bead gets the comment `PR: <url>` one time. A failed comment is a
//!    warning.
//!
//! The record gets each step that is done ([`Publication`]). When a process
//! stops before such a write, the next try finds the remote branch and the
//! pull request in steps 2 and 3, so there is never a second pull request.
//! `bdm` never pushes the target branch and never merges.
//!
//! [`Publication`]: super::Publication

#[cfg(test)]
pub(crate) mod fake;
pub(crate) mod host;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use beadmux_beads::BeadId;
use chrono::{DateTime, Utc};

use super::check_active;
use super::facts::ProposalFacts;
use super::integrate::moved_base;
use super::public::Cleaner;
use super::record::{
    Hold, HoldKind, ProposalRecord, ProposalStore, PublishAuthority, PullRequestRef,
};
use super::review::head_of;
use super::summary::{Details, SUMMARY_FILE, Summary, render};
use super::verdict::Verdict;
use crate::agent::sandbox::home_dir;
use crate::agent::status::strip_ansi;
use crate::config::CheckConfig;
use crate::decisions::Backend;
use crate::delegate::run::RunStore;
use crate::delegate::text::clean_block;
use crate::delegate::{DelegateError, Result};
use crate::error::CoreError;
use crate::fsutil::{atomic_write, blocking};
use crate::promoter::repo::{PUSH_HOOKS, Repo};
use crate::pull_request::Runner;
use crate::session::model::AgentSession;
use crate::worktree::{BranchRule, is_valid_review_branch_name};
use host::{Pull, PullState, Repository};

/// The longest error in the record, in characters.
const ERROR_LIMIT: usize = 2000;

/// The steps of a deliver run that use the summary and the remote.
#[derive(Debug)]
pub struct Publisher<'a, R, B> {
    /// Runs git and `gh`.
    pub runner: &'a R,
    /// The run records of the workspace.
    pub runs: &'a RunStore,
    /// The beads, the decision records and the comments
    /// ([`BdCli`](beadmux_beads::BdCli)).
    pub beads: &'a B,
}

/// The facts that the caller reads for the summary and for the publishing.
#[derive(Debug, Clone, Copy)]
pub struct PublishInput<'a> {
    /// The present checks of the operator, also the optional checks
    /// ([`DelegateConfig::checks_for`](crate::config::DelegateConfig::checks_for)).
    pub checks: &'a [CheckConfig],
    /// All session records of the workspace. They have the expected paths.
    pub sessions: &'a [AgentSession],
}

/// The result of [`Publisher::summary`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryReport {
    /// The summary.
    pub summary: Summary,
    /// The file of the summary.
    pub path: PathBuf,
    /// The verdict of the proposal.
    pub verdict: Verdict,
}

/// What [`Publisher::publish`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Published {
    /// The pull request has the present head and its summary.
    Done {
        /// The pull request.
        pull_request: PullRequestRef,
        /// True when this call opened it.
        created: bool,
        /// True when this call pushed the commit.
        pushed: bool,
        /// The beads that did not get the comment, with the error. The next
        /// publish tries it again.
        failed_comments: Vec<(String, String)>,
    },
    /// Somebody closed or merged the pull request. `bdm` pushed nothing. A
    /// later publish removes the hold when the pull request is open again.
    Held(Hold),
}

/// The result of [`Publisher::publish`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishReport {
    /// The proposal record after the step.
    pub proposal: ProposalRecord,
    /// What the step did.
    pub result: Published,
}

/// Makes the publishing authorization of the operator for the remote
/// `remote` of the project `root` and the target branch `target`. The caller
/// asks the operator first, and shows the URL of the result.
///
/// It makes no remote call. It refuses a remote that `bdm` cannot publish to:
/// more than one push URL, a URL that is not of a GitHub repository or that
/// contains a login, and a URL that git changes in a second step.
pub async fn authorize<R: Runner>(
    runner: &R,
    root: &Path,
    remote: &str,
    target: &str,
) -> Result<PublishAuthority> {
    if !is_valid_review_branch_name(target) {
        return Err(CoreError::InvalidBranch {
            name: target.to_owned(),
            rule: BranchRule::Review,
        }
        .into());
    }
    Ok(PublishAuthority {
        remote: remote.to_owned(),
        url: publish_url(&Repo { runner, root }, remote).await?,
        target: target.to_owned(),
    })
}

/// The push URL of the remote `remote`, when `bdm` can publish to it.
async fn publish_url<R: Runner>(repo: &Repo<'_, R>, remote: &str) -> Result<String> {
    let refused = |reason: &str| DelegateError::PublishTarget {
        remote: remote.to_owned(),
        reason: reason.to_owned(),
    };
    let urls = repo.push_urls(remote).await?;
    let urls = urls.ok_or_else(|| refused("the project has no such remote"))?;
    let [url] = urls.as_slice() else {
        return Err(refused("it does not have exactly one push URL"));
    };
    Repository::of(url).map_err(refused)?;
    if !repo.is_final_url(url).await? {
        return Err(refused(REWRITTEN));
    }
    Ok(url.clone())
}

/// A remote of the project that the operator can choose for the publishing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishRemote {
    /// The name of the remote.
    pub name: String,
    /// The push URL. `Err`: the reason why [`authorize`] refuses the remote.
    pub url: std::result::Result<String, String>,
}

/// The remotes of the project `root` with the rules of [`authorize`]. It
/// makes no remote call.
pub async fn publish_remotes<R: Runner>(runner: &R, root: &Path) -> Result<Vec<PublishRemote>> {
    let repo = Repo { runner, root };
    let mut remotes = Vec::new();
    for name in repo.remotes().await? {
        let url = match publish_url(&repo, &name).await {
            Ok(url) => Ok(url),
            Err(error @ DelegateError::PublishTarget { .. }) => Err(error.to_string()),
            Err(error) => return Err(error),
        };
        remotes.push(PublishRemote { name, url });
    }
    Ok(remotes)
}

/// The hooks that a push of the project `root` would run on this computer.
/// [`Publisher::publish`] stops when the list is not empty, so the operator
/// must know them before the start of the run. It makes no remote call.
pub async fn publish_hooks<R: Runner>(runner: &R, root: &Path) -> Result<Vec<String>> {
    let repo = Repo { runner, root };
    let programs = repo.programs().await?;
    Ok(repo.hooks(&PUSH_HOOKS, &programs).await?)
}

const REWRITTEN: &str = "a remote with the name of its push URL, or a setting insteadOf or \
                         pushInsteadOf, changes this URL again";

impl<R: Runner, B: Backend> Publisher<'_, R, B> {
    /// Writes the summary of the present head of the proposal of the deliver
    /// run `id` to [`SUMMARY_FILE`] in the run directory. It works for a
    /// proposal that is not ready and for a run that is paused or ended.
    pub async fn summary(&self, id: &str, input: &PublishInput<'_>) -> Result<SummaryReport> {
        let _steps = self.runs.lock_steps_async(id).await?;
        let facts = ProposalFacts::load(self.runner, self.runs, self.beads, id).await?;
        self.write_summary(&facts, input).await
    }

    /// Publishes the present head of the proposal of the deliver run `id`.
    /// See the module text for the steps. An error keeps the local proposal
    /// and goes to the record, and a later call continues.
    pub async fn publish(
        &self,
        id: &str,
        input: &PublishInput<'_>,
        now: DateTime<Utc>,
    ) -> Result<PublishReport> {
        let _steps = self.runs.lock_steps_async(id).await?;
        check_active(&self.runs.load_async(id).await?)?;
        let authority = self.proposals().load_async(id).await?.authority;
        let authority =
            authority.ok_or_else(|| DelegateError::NotAuthorized { id: id.to_owned() })?;
        let result = self.steps(id, &authority, input, now).await;
        if let Err(err) = &result {
            let error = clean_block(&strip_ansi(&err.to_string()));
            let error: String = error.chars().take(ERROR_LIMIT).collect();
            let stored = self.change(id, now, |record| record.publication.error = Some(error));
            if let Err(err) = stored.await {
                tracing::warn!(run = id, %err, "cannot record the error of the publishing");
            }
        }
        result
    }

    async fn steps(
        &self,
        id: &str,
        authority: &PublishAuthority,
        input: &PublishInput<'_>,
        now: DateTime<Utc>,
    ) -> Result<PublishReport> {
        // Only step 2 can remove the hold of a closed pull request.
        let facts = self.ready(id, input, true).await?;
        let root = facts.run.project_root.as_path();
        let runner = self.runner;
        let repo = Repo { runner, root };
        let (branch, target) = (facts.proposal.branch.as_str(), authority.target.as_str());
        let head = head_of(&facts.proposal)?;
        let repository = check_remote(&repo, authority, branch).await?;

        let pulls = host::pulls(runner, root, &repository, branch).await?;
        let known = facts.proposal.publication.pull_request.as_ref();
        let open = match select(&pulls, known, target)? {
            Found::Open(pull) => Some(pull),
            Found::None => None,
            Found::Ended(ended) => {
                let hold = ended_hold(ended, head, now);
                let stored = hold.clone();
                let proposal = self
                    .change(id, now, move |record| {
                        set_hold(record, Some(stored));
                        record.publication.error = None;
                    })
                    .await?;
                let same = |hold: &&Hold| hold.kind == HoldKind::PullRequestClosed;
                let hold = proposal.holds.iter().find(same).cloned().unwrap_or(hold);
                return Ok(PublishReport {
                    proposal,
                    result: Published::Held(hold),
                });
            }
        };
        let found = open.clone();
        self.change(id, now, move |record| {
            set_hold(record, None);
            if let Some(pull) = found {
                set_pull(record, pull);
            }
        })
        .await?;

        let remote = repo.remote_head(&authority.url, branch).await?;
        if let Some(found) = &remote
            && !(repo.has_commit(found).await? && repo.is_ancestor(found, head).await?)
        {
            return Err(DelegateError::RemoteBranchMoved {
                branch: branch.to_owned(),
                found: found.clone(),
            });
        }
        let push = remote.as_deref() != Some(head);
        if push {
            let programs = repo.programs().await?;
            let hooks = repo.hooks(&PUSH_HOOKS, &programs).await?;
            if !hooks.is_empty() {
                return Err(DelegateError::PublishHooks {
                    hooks,
                    remote: authority.remote.clone(),
                    commit: head.to_owned(),
                    branch: branch.to_owned(),
                });
            }
        }
        let summary = self.write_summary(&facts, input).await?.summary;

        // The facts can change during the steps before.
        let fresh = self.ready(id, input, false).await?;
        if fresh.proposal.head != facts.proposal.head
            || fresh.proposal.authority.as_ref() != Some(authority)
        {
            return Err(DelegateError::ProposalMoved {
                branch: branch.to_owned(),
                expected: facts.proposal.head.clone(),
                found: fresh.proposal.head,
            });
        }
        check_remote(&repo, authority, branch).await?;
        if push {
            // The URL and not the name: a change of the remote has no effect
            // now, and git writes no ref for the remote branch.
            repo.push(&authority.url, head, branch).await?;
            tracing::info!(run = id, branch, head, "proposal branch pushed");
        }
        let pushed = head.to_owned();
        self.change(id, now, |record| record.publication.pushed = Some(pushed))
            .await?;

        let created = open.is_none();
        let pull = match open {
            Some(pull) => {
                host::edit(runner, root, &repository, pull.number, &summary).await?;
                pull
            }
            None => host::open(runner, root, &repository, branch, target, &summary, false).await?,
        };
        let (described, found) = (head.to_owned(), pull.clone());
        let proposal = self
            .change(id, now, move |record| {
                set_pull(record, found);
                record.publication.described = Some(described);
                record.publication.error = None;
            })
            .await?;
        let failed_comments = self.comment(id, &proposal, &pull, now).await?;
        Ok(PublishReport {
            proposal: self.proposals().load_async(id).await?,
            result: Published::Done {
                pull_request: pull,
                created,
                pushed: push,
                failed_comments,
            },
        })
    }

    /// The present facts of a proposal that is ready. With `reopen`, a hold
    /// for a closed pull request does not count, and the facts do not have
    /// it.
    async fn ready(
        &self,
        id: &str,
        input: &PublishInput<'_>,
        reopen: bool,
    ) -> Result<ProposalFacts> {
        let mut facts = ProposalFacts::load(self.runner, self.runs, self.beads, id).await?;
        check_active(&facts.run)?;
        if reopen {
            set_hold(&mut facts.proposal, None);
        }
        if let Verdict::NotReady(reasons) = facts.verdict(input.checks) {
            return Err(DelegateError::ProposalNotReady { reasons });
        }
        if facts.branch != facts.proposal.head {
            return Err(DelegateError::ProposalMoved {
                branch: facts.proposal.branch,
                expected: facts.proposal.head,
                found: facts.branch,
            });
        }
        Ok(facts)
    }

    async fn write_summary(
        &self,
        facts: &ProposalFacts,
        input: &PublishInput<'_>,
    ) -> Result<SummaryReport> {
        let proposal = &facts.proposal;
        let head = head_of(proposal)?;
        let root = facts.run.project_root.as_path();
        let repo = Repo {
            runner: self.runner,
            root,
        };
        let base = &proposal.base;
        let ids: Vec<BeadId> = proposal
            .beads
            .iter()
            .map(|bead| BeadId::new(&bead.bead))
            .collect();
        let beads = self.beads.beads(&ids).await?;
        let own: Vec<String> = proposal
            .beads
            .iter()
            .flat_map(|bead| bead.commits.iter().cloned())
            .collect();
        let known: BTreeSet<&String> = own.iter().collect();
        let mut merges = repo.range(&base.commit, head).await?;
        merges.retain(|commit| !known.contains(commit));
        let has_paths = |bead: &super::ProposalBead| {
            input.sessions.iter().any(|session| {
                session.bead_id == bead.bead
                    && Some(&session.name) == bead.session.as_ref()
                    && session.paths.is_some()
            })
        };
        let details = Details {
            titles: beads
                .into_iter()
                .map(|meta| (meta.bead.id.0, meta.bead.title))
                .collect(),
            subjects: repo.subjects_of(&own).await?,
            merges,
            without_paths: proposal
                .beads
                .iter()
                .filter(|bead| !has_paths(bead))
                .map(|bead| bead.bead.clone())
                .collect(),
            moved_to: moved_base(root, base).await?,
            workflows: repo.changes_workflows(&base.commit, head).await?,
        };
        let sessions = input.sessions.iter().map(|session| session.workdir.clone());
        let private = [root.to_path_buf(), self.runs.dir().to_path_buf()]
            .into_iter()
            .chain(home_dir())
            .chain(sessions);
        let cleaner = Cleaner::new(private.map(|path| path.to_string_lossy().into_owned()));
        let verdict = facts.verdict(input.checks);
        let summary = render(facts, head, &verdict, input.checks, &details, &cleaner);
        let path = self.runs.run_dir(&facts.run.id)?.join(SUMMARY_FILE);
        let (file, text) = (path.clone(), summary.file(&cleaner));
        blocking(move || atomic_write(&file, text.as_bytes())).await?;
        Ok(SummaryReport {
            summary,
            path,
            verdict,
        })
    }

    /// Adds the comment `PR: <url>` to each bead that does not have it, and
    /// gives the beads that did not get it.
    async fn comment(
        &self,
        id: &str,
        proposal: &ProposalRecord,
        pull: &PullRequestRef,
        now: DateTime<Utc>,
    ) -> Result<Vec<(String, String)>> {
        let text = format!("PR: {}", pull.url);
        let mut failed = Vec::new();
        for bead in proposal.beads.iter().map(|bead| &bead.bead) {
            if proposal.publication.commented.contains(bead) {
                continue;
            }
            let bead_id = BeadId::new(bead);
            // After a read error, a second comment is better than none.
            let comments = self.beads.comments(&bead_id).await.unwrap_or_default();
            if !comments.iter().any(|comment| comment.text.trim() == text)
                && let Err(err) = self.beads.comment(&bead_id, &text).await
            {
                failed.push((bead.clone(), err.to_string()));
                continue;
            }
            let bead = bead.clone();
            self.change(id, now, |record| record.publication.commented.push(bead))
                .await?;
        }
        Ok(failed)
    }

    fn proposals(&self) -> ProposalStore {
        ProposalStore::new(self.runs)
    }

    /// Changes the proposal record and gives it.
    async fn change<F>(&self, id: &str, now: DateTime<Utc>, change: F) -> Result<ProposalRecord>
    where
        F: FnOnce(&mut ProposalRecord) + Send + 'static,
    {
        let store = self.proposals();
        store
            .update_async(id, now, move |record| {
                change(record);
                Ok(())
            })
            .await?;
        store.load_async(id).await
    }
}

/// Checks that a push to the remote goes to the authorized URL and never to
/// the target branch, and gives the repository for `gh`. It makes no remote
/// call.
pub(crate) async fn check_remote<R: Runner>(
    repo: &Repo<'_, R>,
    authority: &PublishAuthority,
    branch: &str,
) -> Result<Repository> {
    let refused = |reason: &str| DelegateError::PublishTarget {
        remote: authority.remote.clone(),
        reason: reason.to_owned(),
    };
    let urls = repo.push_urls(&authority.remote).await?;
    if let Some(urls) = urls.filter(|urls| *urls != [authority.url.as_str()]) {
        let found: Vec<String> = urls.iter().map(|url| without_login(url)).collect();
        return Err(DelegateError::RemoteChanged {
            remote: authority.remote.clone(),
            expected: authority.url.clone(),
            found: found.join(", "),
        });
    }
    let now = authorize(repo.runner, repo.root, &authority.remote, &authority.target);
    if now.await? != *authority {
        return Err(refused("it changed during the check"));
    }
    if authority.target == branch {
        return Err(refused("the target branch is the proposal branch"));
    }
    Repository::of(&authority.url).map_err(refused)
}

/// The URL without its login part, which can be a secret.
fn without_login(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host = rest.find('/').unwrap_or(rest.len());
    match rest[..host].rfind('@') {
        Some(at) => format!("{scheme}://…{}", &rest[at..]),
        None => url.to_owned(),
    }
}

/// The pull request that decides.
pub(crate) enum Found<'a> {
    Open(PullRequestRef),
    /// Somebody closed or merged it, and none is open.
    Ended(&'a Pull),
    None,
}

/// Selects the pull request of the proposal from `pulls`, the newest first.
/// `known` is the pull request in the record.
pub(crate) fn select<'a>(
    pulls: &'a [Pull],
    known: Option<&PullRequestRef>,
    target: &str,
) -> Result<Found<'a>> {
    let is_known = |pull: &&Pull| known.is_some_and(|known| known.number == pull.pull.number);
    let open: Vec<&Pull> = pulls
        .iter()
        .filter(|pull| pull.state == PullState::Open)
        .collect();
    let chosen = open
        .iter()
        .copied()
        .find(is_known)
        .or_else(|| open.iter().copied().find(|pull| pull.base == target))
        .or_else(|| open.first().copied());
    if let Some(pull) = chosen {
        return if pull.base == target {
            Ok(Found::Open(pull.pull.clone()))
        } else {
            Err(DelegateError::PullRequestTarget {
                url: pull.pull.url.clone(),
                found: pull.base.clone(),
                target: target.to_owned(),
            })
        };
    }
    match (pulls.iter().find(is_known).or(pulls.first()), known) {
        (Some(pull), _) => Ok(Found::Ended(pull)),
        (None, Some(known)) => Err(DelegateError::PullRequestGone {
            url: known.url.clone(),
        }),
        (None, None) => Ok(Found::None),
    }
}

fn ended_hold(ended: &Pull, head: &str, now: DateTime<Utc>) -> Hold {
    let url = &ended.pull.url;
    let detail = if ended.state == PullState::Merged {
        format!("the pull request {url} is merged. bdm opens no second one")
    } else {
        format!(
            "somebody closed the pull request {url}. Open it again to continue. bdm opens no \
             second one"
        )
    };
    Hold {
        kind: HoldKind::PullRequestClosed,
        beads: Vec::new(),
        files: Vec::new(),
        commit: Some(head.to_owned()),
        detail,
        created_at: now,
    }
}

/// Replaces the hold for a closed pull request. The same hold keeps its time.
fn set_hold(record: &mut ProposalRecord, hold: Option<Hold>) {
    let same = |old: &Hold| {
        hold.as_ref()
            .is_some_and(|hold| (&old.detail, &old.commit) == (&hold.detail, &hold.commit))
    };
    let closed = |old: &Hold| old.kind == HoldKind::PullRequestClosed;
    if record.holds.iter().any(|old| closed(old) && same(old)) {
        return;
    }
    record.holds.retain(|old| !closed(old));
    record.holds.extend(hold);
}

/// Records the pull request. The comments are for one pull request.
fn set_pull(record: &mut ProposalRecord, pull: PullRequestRef) {
    let publication = &mut record.publication;
    if publication.pull_request.as_ref() != Some(&pull) {
        publication.commented.clear();
        publication.pull_request = Some(pull);
    }
}

#[cfg(test)]
mod tests;
