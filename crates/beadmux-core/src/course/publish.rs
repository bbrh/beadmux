//! The adapter of the navpoints Push branch, Open PR, Open draft PR and Mark PR
//! ready (ARCHITECTURE 8.44).
//!
//! A voyage is local. Only the operator permits it to publish, at its start
//! ([`permit`]). The [`Permission`] is in its own file of the voyage, so a
//! definition, a snapshot, a bead and an agent cannot hold or change it.
//!
//! Each action first makes all its checks, then writes its intent, then checks
//! the local facts and the evidence again, and only then writes to the remote.
//! It always looks at the remote first, so a new try continues after a push or
//! a pull request that a stopped driver made. `bdm` never forces a push, never
//! writes the target branch and never merges.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use beadmux_beads::{Bead, BeadId, BeadStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::catalog::Effect;
use super::ci::{self, Judgment};
use super::question::Revision;
use super::runner::{Actions, Found, Observed, Outcome, Report, Voyage};
use super::verify::{Bench, Unverified, Verifier};
use super::{
    Action, ActionKind, CheckedStart, Course, CourseError, CourseStore, Fact, FailureKind, Result,
    StartInputs,
};
use crate::agent::sandbox::home_dir;
use crate::agent::status::strip_ansi;
use crate::decisions::{Backend, clean_block, scope_of};
use crate::delegate::deliver::public::Cleaner;
use crate::delegate::deliver::publish::{check_remote, host};
use crate::delegate::deliver::{PublishAuthority, PullRequestRef, Summary, authorize};
use crate::delegate::run::{read_versioned, write_record};
use crate::delegate::{DelegateError, GitQuery, TreeFact, read_git_facts};
use crate::expected::{self, Permitted, shown};
use crate::promote::{PromoteConfig, StartValues};
use crate::promoter::repo::{PUSH_HOOKS, Repo};
use crate::pull_request::{PullRequestError, Runner};
use crate::slots::StartSlot;
use crate::worktree::{BRANCH_PREFIX, default_branch};

const VERSION: u32 = 1;
const PERMISSION: &str = "permission.json";
const RECORD: &str = "publication.json";
/// The wait between two looks at a pull request that GitHub did not update yet.
const PULL_WAIT: Duration = Duration::from_secs(5);
/// The folder with the workflows. A change of it can run code with the secrets
/// of the repository.
const WORKFLOWS: &str = ".github";
const TITLE_LIMIT: usize = 200;
const LINE_LIMIT: usize = 200;
const ERROR_LIMIT: usize = 2000;
/// The most commits in the text of a pull request, and names in a message.
const COMMIT_LIMIT: usize = 50;
const NAME_LIMIT: usize = 10;

/// The files that the voyage can publish.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Files {
    /// Only these files and folders.
    Only(Vec<String>),
    /// Each file outside `.github`. The operator accepted it.
    Any,
}

/// The permission of the operator for one voyage. `bdm` writes it one time.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permission {
    pub version: u32,
    pub at: DateTime<Utc>,
    pub by: String,
    /// The remote with its URL, and the target branch.
    pub authority: PublishAuthority,
    /// The branch that `bdm` pushes. `None`: the branch of the bead that the
    /// import finds.
    pub source: Option<String>,
    /// The ids of the actions that can publish.
    pub actions: BTreeSet<String>,
    pub files: Files,
    /// A draft pull request can come before the CI result.
    pub draft: bool,
    /// A later commit can update the remote branch and its pull request.
    pub update: bool,
    /// The commit whose whole history after the target the operator accepts.
    /// `bdm` knows the origin of the commits only after its own worker.
    pub accepted: Option<String>,
}

/// The choices of the operator for [`permit`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Grant {
    pub remote: String,
    /// The files and folders. Empty: the expected paths of the bead.
    pub paths: Vec<String>,
    /// Accept each file outside `.github`.
    pub any_path: bool,
    pub draft: bool,
    pub update: bool,
    /// Accept each commit of the start commit that the target does not have.
    pub accept_commits: bool,
}

/// The rules of the project that can hold a publication. They can change while
/// a voyage runs.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub promote: PromoteConfig,
    /// The settings of the bead now.
    pub values: StartValues,
    /// The agent sessions of the bead that work, or whose status is unknown.
    pub working: Vec<String>,
}

/// Reads the [`Rules`]. The publisher asks immediately before each write to the
/// remote. An error holds the action.
pub trait HostRules: Send + Sync {
    fn rules(
        &self,
        bead: &BeadId,
    ) -> impl Future<Output = std::result::Result<Rules, String>> + Send;
}

/// Why the stages of the project or the promotion of the bead refuse `target`.
fn target_problem(config: &PromoteConfig, values: &StartValues, target: &str) -> Option<String> {
    if target.starts_with(BRANCH_PREFIX) {
        return Some(format!("{target} is the branch of a bead, not a target"));
    }
    let promotion = values.promotion.as_ref();
    let base = promotion.map(|p| p.base.as_str());
    let stages = config.stages.iter().map(|stage| stage.branch.as_str());
    let known: Vec<&str> = stages.chain(base).collect();
    if !config.stages.is_empty() && !known.contains(&target) {
        return Some(format!(
            "the target branch {target} is not a branch of the stages. The choices are {}",
            known.join(", ")
        ));
    }
    let route = promotion.filter(|p| !p.is_none())?;
    let is_permitted = base == Some(target) || route.route.iter().any(|s| s.branch == target);
    (!is_permitted).then(|| {
        format!(
            "the bead has the stage {}, and its work does not go to {target}",
            route.to
        )
    })
}

fn publishing(course: &Course) -> impl Iterator<Item = &'static Action> {
    let actions = course.navpoints.iter().filter_map(|step| step.def.action());
    actions.filter(|action| action.effect == Effect::Publishes)
}

/// Makes the permission for a checked start. It makes no remote call and writes
/// nothing. The caller shows the result to the operator and asks. `values` are
/// the settings of the bead, or the default before an import.
pub async fn permit<R: Runner>(
    runner: &R,
    root: &Path,
    config: &PromoteConfig,
    start: &CheckedStart,
    values: &StartValues,
    grant: Grant,
) -> Result<Permission> {
    let refused = |reason: String| Err(CourseError::Permission(reason));
    let inputs = start.inputs();
    let Some(target) = inputs.get(&Fact::Target) else {
        return refused("the course has no target branch".into());
    };
    if let Some(problem) = target_problem(config, values, target) {
        return refused(problem);
    }
    let commit = inputs
        .get(&Fact::Commit)
        .or(inputs.get(&Fact::PushedCommit));
    if grant.accept_commits && commit.is_none() {
        return refused("the start has no commit, so there are no commits to accept".into());
    }
    let files = if !grant.paths.is_empty() {
        expected::check_list(&grant.paths).map_err(CourseError::Permission)?;
        Files::Only(grant.paths)
    } else if grant.any_path {
        Files::Any
    } else if let Some(paths) = &values.paths {
        let always = config.always_permitted.iter();
        Files::Only(paths.expected.iter().chain(always).cloned().collect())
    } else {
        return refused("no expected paths are known. Name the files or accept each file".into());
    };
    let permission = Permission {
        version: VERSION,
        at: Utc::now(),
        by: String::new(),
        authority: authorize(runner, root, &grant.remote, target).await?,
        source: inputs.get(&Fact::Bead).map(|bead| default_branch(bead)),
        actions: publishing(start.course()).map(|a| a.id.into()).collect(),
        files,
        draft: grant.draft,
        update: grant.update,
        accepted: commit.filter(|_| grant.accept_commits).cloned(),
    };
    permission.check(start.course(), inputs)?;
    Ok(permission)
}

impl Permission {
    /// Compares the permission with the course and the values of a start. It
    /// must not permit more than the course does.
    pub(super) fn check(&self, course: &Course, inputs: &StartInputs) -> Result<()> {
        let refused = |reason: &str| Err(CourseError::Permission(reason.into()));
        if !course.publishes() {
            return refused("the course does not publish, so it takes no permission");
        }
        self.covers(course, inputs)?;
        let has_draft = publishing(course).any(|a| a.kind == ActionKind::OpenDraftPullRequest);
        if self.draft && !has_draft {
            return refused("the course opens no draft pull request");
        }
        Ok(())
    }

    /// Refuses a course that publishes more than the operator permitted. The
    /// steps of a voyage can change after its start.
    pub(super) fn covers(&self, course: &Course, inputs: &StartInputs) -> Result<()> {
        let refused = |reason: &str| Err(CourseError::Permission(reason.into()));
        if let Some(action) = publishing(course).find(|a| !self.actions.contains(a.id)) {
            return refused(&format!("it does not permit {}", action.id));
        }
        let has_draft = publishing(course).any(|a| a.kind == ActionKind::OpenDraftPullRequest);
        if has_draft && !self.draft {
            return refused(
                "the course opens a draft pull request before the CI result, and this needs a \
                 permission",
            );
        }
        let source = inputs.get(&Fact::Bead).map(|bead| default_branch(bead));
        if inputs.get(&Fact::Target) != Some(&self.authority.target) || source != self.source {
            return refused("it is for another branch");
        }
        Ok(())
    }
}

/// An external step that possibly has an effect.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub operation: Uuid,
    pub action: String,
    pub commit: String,
    pub at: DateTime<Utc>,
    /// The exact text that the step gives to the pull request.
    pub text: Option<Summary>,
}

/// The result of an operation. The runner possibly did not record it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Done {
    pub operation: Uuid,
    pub outcome: Outcome,
}

/// What a voyage published.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub version: u32,
    pub intents: Vec<Intent>,
    /// The commit of the remote branch.
    pub pushed: Option<String>,
    /// A random id of this voyage in the text of its pull request. `bdm` writes
    /// it here before GitHub gets it.
    pub key: Option<Uuid>,
    pub pull_request: Option<PullRequestRef>,
    pub last: Option<Done>,
}

impl Publication {
    fn is_pushed(&self, commit: &str) -> bool {
        let is_push = |intent: &Intent| intent.action == "push-branch" && intent.commit == commit;
        self.pushed.as_deref() == Some(commit) || self.intents.iter().any(is_push)
    }

    /// The commit that the text of `pull` is for. `None`: this voyage did not
    /// write exactly this text.
    fn described(&self, pull: &host::Pull) -> Option<&str> {
        let found = pull.text.as_ref()?;
        let mut intents = self.intents.iter().rev();
        let ours = |intent: &&Intent| intent.text.as_ref().is_some_and(|t| is_same(t, found));
        intents.find(ours).map(|intent| intent.commit.as_str())
    }

    fn has_key(&self, pull: &host::Pull) -> bool {
        let body = pull.text.as_ref().map(|text| text.body.as_str());
        let key = self.key.map(|key| key.to_string());
        key.is_some_and(|key| body.is_some_and(|body| body.contains(&key)))
    }
}

/// GitHub can change the line ends and the space at the end.
fn is_same(one: &Summary, other: &Summary) -> bool {
    let body = |text: &Summary| text.body.replace("\r\n", "\n").trim_end().to_owned();
    one.title.trim() == other.title.trim() && body(one) == body(other)
}

impl CourseStore {
    /// The permission of the voyage `id`. `None`: the voyage is local.
    pub fn permission(&self, id: &str) -> Result<Option<Permission>> {
        let path = self.voyage_dir(id)?.join(PERMISSION);
        Ok(read_versioned(&path, VERSION)?)
    }

    /// Only the start of a voyage writes its permission.
    pub(super) fn save_permission(&self, id: &str, permission: &Permission) -> Result<()> {
        let path = self.voyage_dir(id)?.join(PERMISSION);
        Ok(write_record(&path, permission)?)
    }

    /// What the voyage `id` published. `None`: no action to publish began.
    pub fn publication(&self, id: &str) -> Result<Option<Publication>> {
        let path = self.voyage_dir(id)?.join(RECORD);
        Ok(read_versioned(&path, VERSION)?)
    }

    fn save_publication(&self, id: &str, record: &Publication) -> Result<()> {
        let path = self.voyage_dir(id)?.join(RECORD);
        let record = Publication {
            version: VERSION,
            ..record.clone()
        };
        Ok(write_record(&path, &record)?)
    }
}

/// The work that a publication needs evidence for.
#[derive(Clone, Copy, Debug)]
pub struct Claim<'a> {
    pub voyage: &'a Voyage,
    /// Which of [`Fact::Completeness`], [`Fact::Tests`] and [`Fact::Ci`]. Their
    /// values on the voyage prove nothing.
    pub facts: &'a [Fact],
    pub bead: &'a str,
    pub branch: &'a str,
    /// The full id of the commit that `bdm` publishes.
    pub commit: &'a str,
}

/// What the evidence of a [`Claim`] is about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Proven {
    /// The commit where the examined change starts.
    pub base: String,
    /// A short summary of each fact, for the pull request.
    pub summaries: Vec<(Fact, String)>,
}

/// The answer to a [`Claim`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Proof {
    /// The evidence is for exactly this claim.
    Valid(Proven),
    /// The evidence is absent, stale or for other work.
    Missing(String),
    /// The evidence cannot be read now. A retry can help.
    Unreadable(String),
}

/// Reads the evidence of the review, the checks and the CI again. The publisher
/// asks immediately before each write to the remote.
pub trait Evidence: Send + Sync {
    fn check(&self, claim: Claim<'_>) -> impl Future<Output = Proof> + Send;
}

impl<B: Bench> Evidence for Verifier<'_, B> {
    async fn check(&self, claim: Claim<'_>) -> Proof {
        let verified = match self.current(claim.voyage).await {
            Ok(verified) => verified,
            Err(Unverified::Rejected(why)) => return Proof::Missing(why),
            Err(Unverified::Unknown(why)) => return Proof::Unreadable(why),
        };
        let entries = [&verified.completeness, &verified.tests];
        let is_same = verified.bead == claim.bead
            && verified.head == claim.commit
            && entries
                .iter()
                .all(|entry| entry.branch == claim.branch && entry.base == verified.base);
        if !is_same {
            return Proof::Missing("it is for another bead, branch, commit or base".into());
        }
        let mut summaries = vec![
            (Fact::Completeness, verified.completeness.summary()),
            (Fact::Tests, verified.tests.summary()),
        ];
        if claim.facts.contains(&Fact::Ci) {
            match ci::recorded(self.store(), &claim).await {
                Ok(summary) => summaries.push((Fact::Ci, summary)),
                Err(why) => return Proof::Missing(why),
            }
        }
        Proof::Valid(Proven {
            summaries,
            base: verified.base,
        })
    }
}

/// Why an action does not publish now.
#[derive(Debug)]
pub(super) enum Stop {
    Wait(String),
    /// Only the operator can continue.
    Hold(String),
    Trouble(String),
}

pub(super) type Step<T> = std::result::Result<T, Stop>;

impl From<Stop> for Outcome {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Wait(why) => Self::Waiting(clean(&why)),
            Stop::Hold(why) => Self::Held(clean(&why)),
            Stop::Trouble(why) => Self::Failed(FailureKind::Trouble, clean(&why)),
        }
    }
}

impl From<PullRequestError> for Stop {
    fn from(error: PullRequestError) -> Self {
        Self::Trouble(error.to_string())
    }
}

impl From<DelegateError> for Stop {
    fn from(error: DelegateError) -> Self {
        let why = error.to_string();
        match error {
            DelegateError::PublishTarget { .. }
            | DelegateError::RemoteChanged { .. }
            | DelegateError::PullRequestTarget { .. }
            | DelegateError::PullRequestGone { .. } => Self::Hold(why),
            _ => Self::Trouble(why),
        }
    }
}

fn clean(text: &str) -> String {
    let text = clean_block(&strip_ansi(text));
    text.chars().take(ERROR_LIMIT).collect()
}

fn hold<T>(why: impl Into<String>) -> Step<T> {
    Err(Stop::Hold(why.into()))
}

/// The local facts of a publication that passed all local checks.
#[derive(Debug)]
struct Ready {
    permission: Permission,
    repository: host::Repository,
    bead: Bead,
    branch: String,
    commit: String,
    /// The head of the branch before the first worker of the voyage.
    start: Option<String>,
    proven: Proven,
}

/// An open pull request that this voyage opened.
#[derive(Debug, PartialEq, Eq)]
struct Ours {
    pull: host::Pull,
    /// The commit that its text is for.
    described: String,
}

/// The adapter of the actions that publish.
pub struct Publisher<'a, R, B, E, H> {
    store: CourseStore,
    /// The project root.
    root: PathBuf,
    runner: &'a R,
    beads: &'a B,
    evidence: E,
    rules: H,
    wait: Duration,
}

impl<'a, R: Runner, B: Backend, E: Evidence, H: HostRules> Publisher<'a, R, B, E, H> {
    pub fn new(
        store: CourseStore,
        root: PathBuf,
        runner: &'a R,
        beads: &'a B,
        evidence: E,
        rules: H,
    ) -> Self {
        Self {
            store,
            root,
            runner,
            beads,
            evidence,
            rules,
            wait: PULL_WAIT,
        }
    }

    #[cfg(test)]
    pub(super) fn without_waits(mut self) -> Self {
        self.wait = Duration::ZERO;
        self
    }

    fn repo(&self) -> Repo<'_, R> {
        Repo {
            runner: self.runner,
            root: &self.root,
        }
    }

    async fn load<T: Send + 'static>(
        &self,
        voyage: &Voyage,
        read: impl FnOnce(&CourseStore, &str) -> Result<T> + Send + 'static,
    ) -> Step<T> {
        let id = voyage.start.id.clone();
        let read = self.store.run(move |store| read(store, &id)).await;
        read.map_err(|error| Stop::Hold(format!("cannot read the voyage: {error}")))
    }

    async fn save(&self, voyage: &Voyage, record: &Publication) -> Step<()> {
        let (id, record) = (voyage.start.id.clone(), record.clone());
        let saved = self
            .store
            .run(move |store| store.save_publication(&id, &record))
            .await;
        // Without the intent, no effect may follow.
        saved.map_err(|error| Stop::Hold(format!("cannot write the publication record: {error}")))
    }

    async fn bead(&self, id: &str) -> Step<Bead> {
        let id = BeadId::new(id);
        let found = self.beads.beads(std::slice::from_ref(&id)).await;
        let found = found.map_err(|e| Stop::Trouble(format!("cannot read the bead {id}: {e}")))?;
        let found = found.into_iter().find(|meta| meta.bead.id == id);
        match found {
            Some(meta) => Ok(meta.bead),
            None => hold(format!("bd does not have the bead {id}")),
        }
    }

    async fn local_head(&self, branch: &str) -> Step<Option<String>> {
        let mut heads = self.repo().heads(&[branch], false).await?;
        Ok(heads.remove(branch).and_then(|heads| heads.local))
    }

    /// The permission, the branch, the commit, the bead, the remote settings and
    /// the evidence. It makes no remote call.
    async fn ready(&self, voyage: &Voyage, action: &Action) -> Step<Ready> {
        let progress = &voyage.progress;
        let facts = &progress.facts;
        let permission = self.load(voyage, |store, id| store.permission(id)).await?;
        let Some(permission) = permission else {
            return hold(
                "the operator did not permit this voyage to publish, so its work stays local. \
                 Only a new start can give the permission",
            );
        };
        let is_draft = action.kind == ActionKind::OpenDraftPullRequest;
        if !permission.actions.contains(action.id) || (is_draft && !permission.draft) {
            return hold(format!("the operator did not permit {}", action.id));
        }
        // The operator can change the steps of a paused voyage. `voyage` can be
        // an old read, and a changed course never makes the permission larger.
        let stored = self.load(voyage, |store, id| store.status(id)).await?;
        if stored.course() != voyage.course() {
            return hold("the steps of the voyage changed");
        }
        if !publishing(stored.course()).any(|own| own.id == action.id) {
            return hold(format!("the voyage has no step {} now", action.id));
        }
        let covered = permission.covers(stored.course(), &stored.start.inputs);
        covered.map_err(|error| Stop::Hold(error.to_string()))?;
        let target = &permission.authority.target;
        if facts.get(&Fact::Target) != Some(target) {
            return hold(format!("the operator permitted only the target {target}"));
        }
        let worker = self.load(voyage, |store, id| store.worker(id)).await?;
        let bead = facts.get(&Fact::Bead).map_or("", String::as_str);
        let branch = default_branch(bead);
        let is_source = |other: &Option<String>| other.as_ref().is_none_or(|o| *o == branch);
        if !branch.starts_with(BRANCH_PREFIX)
            || !is_source(&permission.source)
            || !is_source(&progress.branch)
            || !worker
                .as_ref()
                .is_none_or(|worker| is_source(&worker.branch))
        {
            return hold(format!("the operator did not permit the branch {branch}"));
        }
        let commits = [Fact::Commit, Fact::PushedCommit].map(|fact| facts.get(&fact));
        let commit = match commits {
            [Some(commit), Some(pushed)] if commit != pushed => {
                return hold(format!("the pushed commit {pushed} is not {commit}"));
            }
            [Some(commit), _] | [None, Some(commit)] => commit.clone(),
            [None, None] => return hold("the voyage has no commit"),
        };
        self.check_rules(bead, target).await?;
        let start = worker.and_then(|worker| worker.start_commit);
        if start.is_none() && permission.accepted.as_ref() != Some(&commit) {
            return hold(format!(
                "no worker of this voyage made {commit}, so bdm does not know the beads of its \
                 commits. Only a new start can accept them (--accept-commits)"
            ));
        }
        let head = self.local_head(&branch).await?;
        if head.as_ref() != Some(&commit) {
            return hold(format!(
                "the branch {branch} is at {}, not at the commit {commit}",
                head.as_deref().unwrap_or("no commit")
            ));
        }
        let detail = self.bead(bead).await?;
        if detail.status != BeadStatus::Closed {
            return hold(format!("the bead {bead} is not closed"));
        }
        self.check_tree(&branch).await?;
        let repository = check_remote(&self.repo(), &permission.authority, &branch).await?;
        let is_proof = |fact: &Fact| matches!(fact, Fact::Completeness | Fact::Tests | Fact::Ci);
        let needs: Vec<Fact> = action.needs.iter().copied().filter(is_proof).collect();
        if let Some(fact) = needs.iter().find(|fact| !facts.contains_key(fact)) {
            return hold(format!("the voyage does not have {fact}"));
        }
        let claim = Claim {
            voyage,
            facts: &needs,
            bead,
            branch: &branch,
            commit: &commit,
        };
        let proven = match self.evidence.check(claim).await {
            Proof::Valid(proven) => proven,
            Proof::Missing(why) => return hold(format!("no valid evidence for {commit}: {why}")),
            Proof::Unreadable(why) => return Err(Stop::Trouble(why)),
        };
        Ok(Ready {
            permission,
            repository,
            bead: detail,
            branch,
            commit,
            start,
            proven,
        })
    }

    /// The holds of a promotion that come from the settings and the sessions of
    /// this computer. They can only stop the action.
    async fn check_rules(&self, bead: &str, target: &str) -> Step<()> {
        let rules = self.rules.rules(&BeadId::new(bead)).await.map_err(|why| {
            Stop::Hold(format!("bdm cannot read the rules of the promotion: {why}"))
        })?;
        if rules.promote.evaluator.enabled {
            return hold(
                "promote.evaluator is on, and a voyage cannot ask the evaluator. bdm publishes \
                 nothing. Take the voyage over and use bdm promote, or turn the evaluator off and \
                 retry",
            );
        }
        if let Some(problem) = target_problem(&rules.promote, &rules.values, target) {
            return hold(problem);
        }
        if !rules.working.is_empty() {
            let working: Vec<&str> = rules.working.iter().map(String::as_str).collect();
            return hold(format!(
                "an agent of the bead did not stop, or its status is unknown: {}",
                listed(&working)
            ));
        }
        Ok(())
    }

    async fn check_tree(&self, branch: &str) -> Step<()> {
        let Some(path) = self.repo().checked_out(branch).await? else {
            return Ok(());
        };
        // `bdm` reads the state of a linked worktree only.
        if path == self.root {
            return hold(format!(
                "the project root has the branch {branch} checked out. Check out another branch \
                 there, then retry"
            ));
        }
        let query = GitQuery {
            worktree: Some(path),
            branch: Some(branch.to_owned()),
            ..GitQuery::default()
        };
        let facts = read_git_facts(&self.root, &[query]).await;
        match facts.first().map(|facts| facts.worktree) {
            Some(TreeFact::Present { uncommitted: 0, .. } | TreeFact::Missing) => Ok(()),
            Some(TreeFact::Present { uncommitted, .. }) => hold(format!(
                "the worktree of {branch} has {uncommitted} files with changes that are not \
                 committed"
            )),
            _ => Err(Stop::Trouble(format!(
                "cannot read the worktree of {branch}"
            ))),
        }
    }

    /// The commits that the target does not have, after the holds of a promotion
    /// that apply to them.
    async fn content(&self, ready: &Ready) -> Step<Vec<String>> {
        let repo = self.repo();
        let (url, target) = (
            &ready.permission.authority.url,
            &ready.permission.authority.target,
        );
        let (branch, commit) = (&ready.branch, &ready.commit);
        let Some(base) = repo.remote_head(url, target).await? else {
            return hold(format!("the remote has no branch {target}"));
        };
        if !repo.has_commit(&base).await? {
            repo.fetch(url, &[&format!("refs/heads/{target}")]).await?;
        }
        let commits = repo.range(&base, commit).await?;
        if commits.is_empty() {
            return hold(format!("{target} has all commits of {branch} already"));
        }
        // The evidence is for one change. Against another base, the pull request
        // would show a change that nobody examined.
        let examined = &ready.proven.base;
        let start = repo.merge_base(&base, commit).await?;
        if start.as_ref() != Some(examined) {
            return hold(format!(
                "the review and the tests are for the change from {examined}, but the change for \
                 {target} starts at {}",
                start.as_deref().unwrap_or("no commit")
            ));
        }
        if let Some(start) = &ready.start {
            if !(repo.has_commit(start).await? && repo.is_ancestor(start, commit).await?) {
                return hold(format!("{branch} does not have its start commit {start}"));
            }
            // A merge brings the work of others, so only the first parents count.
            let own = repo.made(commit, &base, Some(start), true).await?;
            let own: BTreeSet<String> = own.into_iter().collect();
            let foreign = commits.iter().filter(|commit| !own.contains(*commit));
            let foreign: Vec<&str> = foreign.map(String::as_str).collect();
            if !foreign.is_empty() {
                return hold(format!(
                    "{branch} has commits that no worker of this voyage made for sure, and that {target} \
                     does not have: {}",
                    listed(&foreign)
                ));
            }
        }
        let others = repo.session_heads(&[]).await?;
        let carried = |(name, oid): &(&String, &String)| {
            *name != branch && *oid != commit && commits.contains(oid)
        };
        let carried: Vec<&str> = others
            .iter()
            .filter(carried)
            .map(|(name, _)| name.as_str())
            .collect();
        if !carried.is_empty() {
            return hold(format!(
                "{branch} carries the work of other branches: {}",
                listed(&carried)
            ));
        }
        let files = repo.changed_files(&commits).await?;
        let mut names_workflows = false;
        if let Files::Only(paths) = &ready.permission.files {
            let permitted = Permitted {
                expected: paths,
                always: &[],
            };
            let outside = files.iter().filter(|file| !permitted.covers(file));
            let outside: Vec<String> = outside.map(|file| shown(file)).collect();
            if !outside.is_empty() {
                let outside: Vec<&str> = outside.iter().map(String::as_str).collect();
                return hold(format!(
                    "{branch} changes files that the operator did not permit: {}",
                    listed(&outside)
                ));
            }
            names_workflows = paths.iter().any(|path| expected::covers(WORKFLOWS, path));
        }
        if !names_workflows && repo.changes_workflows(&base, commit).await? {
            return hold(format!(
                "{branch} changes files below {WORKFLOWS}, and the permission does not name them"
            ));
        }
        let programs = repo.programs().await?;
        if repo.merge(&base, commit, &programs).await?.is_none() {
            return hold(format!("{branch} has a conflict with {target}"));
        }
        Ok(commits)
    }

    /// The open pull request of this voyage. Each other pull request of the
    /// branch holds: `bdm` neither uses it nor changes it.
    async fn pull(&self, ready: &Ready, record: &Publication) -> Step<Option<Ours>> {
        let Ready {
            repository, branch, ..
        } = ready;
        let pulls = host::pulls(self.runner, &self.root, repository, branch).await?;
        let target = &ready.permission.authority.target;
        let known = record.pull_request.as_ref();
        if pulls.iter().filter(|pull| record.has_key(pull)).count() > 1 {
            return hold(format!(
                "more than one pull request of {branch} has the id of this voyage. bdm cannot \
                 tell which one is its own"
            ));
        }
        let mut open = pulls.iter().filter(|p| p.state == host::PullState::Open);
        let (first, second) = (open.next(), open.next());
        let Some(pull) = first else {
            return match (pulls.first(), known) {
                (Some(ended), _) => hold(format!(
                    "somebody closed or merged the pull request {}. bdm opens no second one",
                    ended.pull.url
                )),
                (None, Some(known)) => hold(format!("GitHub does not have {}", known.url)),
                (None, None) => Ok(None),
            };
        };
        let url = &pull.pull.url;
        if second.is_some() {
            return hold(format!("{branch} has more than one open pull request"));
        }
        if pull.base != *target {
            return hold(format!(
                "the open pull request {url} of {branch} goes to {}, not to {target}",
                pull.base
            ));
        }
        let is_other = known.is_some_and(|known| *known != pull.pull);
        if is_other || !record.has_key(pull) {
            return hold(format!(
                "this voyage did not open the pull request {url} of {branch}, or somebody \
                 replaced its text. bdm does not use or change it"
            ));
        }
        let Some(described) = record.described(pull) else {
            return hold(format!(
                "somebody changed the title or the text of {url}. bdm does not replace it"
            ));
        };
        Ok(Some(Ours {
            pull: pull.clone(),
            described: described.to_owned(),
        }))
    }

    /// Reads the CI of the commit again. A job can run a second time after the
    /// recorded pass.
    async fn check_ci(&self, ready: &Ready) -> Step<()> {
        let commit = &ready.commit;
        let target = Some(ready.permission.authority.target.as_str());
        let found = ci::read(self.runner, &self.root, &ready.repository, commit, target);
        let found = found.await?;
        match found.judge() {
            Judgment::Passed => Ok(()),
            Judgment::Pending(why) => Err(Stop::Wait(format!("the CI of {commit}: {why}"))),
            Judgment::Quiet(why) | Judgment::Unclear(why) => {
                hold(format!("the CI of {commit} passed before, but now: {why}"))
            }
            Judgment::Defect => hold(format!("the CI of {commit} passed before, but failed now")),
        }
    }

    /// Writes the intent, then checks the local facts and the pull request `seen`
    /// one more time. After this, only the write to the remote follows.
    async fn intend(
        &self,
        voyage: &Voyage,
        action: &Action,
        ready: &Ready,
        seen: Option<&Ours>,
        text: Option<&Summary>,
        record: &mut Publication,
    ) -> Step<()> {
        record.intents.push(Intent {
            operation: voyage.progress.outstanding.unwrap_or_default(),
            action: action.id.into(),
            commit: ready.commit.clone(),
            at: Utc::now(),
            text: text.cloned(),
        });
        self.save(voyage, record).await?;
        let checked = async {
            if action.needs.contains(&Fact::Ci) {
                self.check_ci(ready).await?;
            }
            let fresh = self.ready(voyage, action).await?;
            if fresh.permission != ready.permission
                || fresh.commit != ready.commit
                || fresh.proven.base != ready.proven.base
            {
                return hold("the permission, the commit or its base changed during the checks");
            }
            if self.pull(ready, record).await?.as_ref() != seen {
                return hold("the pull request changed during the checks");
            }
            Ok(())
        };
        let checked = checked.await;
        if checked.is_ok() {
            return checked;
        }
        // Nothing was written, so the intent does not count.
        record.intents.pop();
        self.save(voyage, record).await?;
        checked
    }

    async fn push(
        &self,
        voyage: &Voyage,
        action: &Action,
        record: &mut Publication,
    ) -> Step<StartInputs> {
        let ready = self.ready(voyage, action).await?;
        let (branch, commit) = (&ready.branch, &ready.commit);
        let url = &ready.permission.authority.url;
        self.content(&ready).await?;
        // A push also changes the open pull request of the branch.
        let pull = self.pull(&ready, record).await?;
        let repo = self.repo();
        let remote = repo.remote_head(url, branch).await?;
        if remote.as_ref() != Some(commit) {
            let known = remote.as_deref().is_some_and(|oid| record.is_pushed(oid));
            if record.pushed.is_some() && !known {
                return hold(format!(
                    "the remote branch {branch} is at {}, and this voyage did not push that",
                    remote.as_deref().unwrap_or("no commit")
                ));
            }
            if let Some(old) = &remote {
                if !(repo.has_commit(old).await? && repo.is_ancestor(old, commit).await?) {
                    return hold(format!(
                        "the remote branch {branch} is at {old}, which is not in the work. bdm \
                         does not overwrite it"
                    ));
                }
                if !ready.permission.update {
                    return hold(format!(
                        "the remote branch {branch} exists at {old}, and the operator did not \
                         permit an update"
                    ));
                }
            }
            let hooks = repo.hooks(&PUSH_HOOKS, &repo.programs().await?).await?;
            if !hooks.is_empty() {
                return hold(format!(
                    "git would run hooks on this computer: {}. bdm runs no code of the repository \
                     outside a sandbox. To accept them, push the commit yourself with `git push \
                     {} {commit}:refs/heads/{branch}`, then retry",
                    hooks.join(", "),
                    ready.permission.authority.remote
                ));
            }
            let seen = pull.as_ref();
            self.intend(voyage, action, &ready, seen, None, record)
                .await?;
            // The URL and not the name: a change of the remote has no effect now.
            repo.push(url, commit, branch).await?;
        }
        record.pushed = Some(commit.clone());
        self.save(voyage, record).await?;
        Ok([(Fact::PushedCommit, commit.clone())].into())
    }

    async fn open(
        &self,
        voyage: &Voyage,
        action: &Action,
        record: &mut Publication,
    ) -> Step<StartInputs> {
        let is_draft = action.kind == ActionKind::OpenDraftPullRequest;
        let ready = self.ready(voyage, action).await?;
        let (branch, commit) = (&ready.branch, &ready.commit);
        let authority = &ready.permission.authority;
        let commits = self.content(&ready).await?;
        let remote = self.repo().remote_head(&authority.url, branch).await?;
        if remote.as_ref() != Some(commit) {
            return hold(format!(
                "the remote branch {branch} is at {}, not at the commit {commit}",
                remote.as_deref().unwrap_or("no commit")
            ));
        }
        let key = *record.key.get_or_insert_with(Uuid::new_v4);
        let pull = match self.pull(&ready, record).await? {
            Some(ours) => {
                let pull = &ours.pull;
                let url = &pull.pull.url;
                if pull.head.as_ref() != Some(commit) {
                    return Err(Stop::Wait(format!(
                        "the pull request {url} to show the commit {commit}"
                    )));
                }
                if pull.is_draft != Some(is_draft) {
                    return hold(match is_draft {
                        true => format!("the pull request {url} is not a draft"),
                        false => format!("the pull request {url} is a draft"),
                    });
                }
                if ours.described != *commit {
                    if !ready.permission.update {
                        return hold(format!("the operator did not permit an update of {url}"));
                    }
                    let summary = self.describe(&ready, &commits, key).await?;
                    let (seen, text) = (Some(&ours), Some(&summary));
                    self.intend(voyage, action, &ready, seen, text, record)
                        .await?;
                    let number = pull.pull.number;
                    let (runner, root) = (self.runner, &self.root);
                    host::edit(runner, root, &ready.repository, number, &summary).await?;
                }
                ours.pull.pull
            }
            None => {
                let summary = self.describe(&ready, &commits, key).await?;
                let text = Some(&summary);
                self.intend(voyage, action, &ready, None, text, record)
                    .await?;
                host::open(
                    self.runner,
                    &self.root,
                    &ready.repository,
                    branch,
                    &authority.target,
                    &summary,
                    is_draft,
                )
                .await?
            }
        };
        record.pull_request = Some(pull.clone());
        self.save(voyage, record).await?;
        self.comment(&ready.bead.id, &pull.url).await;
        let gives = action.gives.iter().map(|&fact| (fact, pull.url.clone()));
        Ok(gives.collect())
    }

    /// Marks the draft of the voyage as ready. The text of the pull request does
    /// not change.
    async fn mark_ready(
        &self,
        voyage: &Voyage,
        action: &Action,
        record: &mut Publication,
    ) -> Step<StartInputs> {
        let ready = self.ready(voyage, action).await?;
        let commit = &ready.commit;
        self.content(&ready).await?;
        let known = voyage.progress.facts.get(&Fact::DraftPullRequest);
        let known = known.map_or("", String::as_str);
        if record.key.is_none() {
            self.take_record(voyage, known, record).await?;
        }
        let find = async |record: &Publication| {
            let Some(ours) = self.pull(&ready, record).await? else {
                return hold(format!("GitHub does not have {known}"));
            };
            let url = &ours.pull.pull.url;
            if url != known {
                return hold(format!("the pull request is {url}, not {known}"));
            }
            if ours.described != *commit {
                return hold(format!("the text of {url} is not for the commit {commit}"));
            }
            if ours.pull.head.as_ref() != Some(commit) {
                return Err(Stop::Wait(format!(
                    "the pull request {url} to show the commit {commit}"
                )));
            }
            Ok(ours)
        };
        let ours = find(record).await?;
        let pull = ours.pull.pull.clone();
        if ours.pull.is_draft != Some(false) {
            self.intend(voyage, action, &ready, Some(&ours), None, record)
                .await?;
            host::mark_ready(self.runner, &self.root, &ready.repository, pull.number).await?;
            // The head can move until the write.
            if find(record).await?.pull.is_draft != Some(false) {
                return Err(Stop::Wait(format!("GitHub to show {} as ready", pull.url)));
            }
        }
        record.pull_request = Some(pull.clone());
        self.save(voyage, record).await?;
        Ok([(Fact::PullRequest, pull.url)].into())
    }

    /// Mark PR ready alone: another voyage of the project opened the pull
    /// request `url`, and its record proves the text.
    async fn take_record(&self, voyage: &Voyage, url: &str, record: &mut Publication) -> Step<()> {
        let url = url.to_owned();
        let found = self.load(voyage, move |store, own| {
            for id in store.voyage_ids()? {
                let other = store.publication(&id)?.filter(|_| id != own);
                let pull = other.as_ref().and_then(|other| other.pull_request.as_ref());
                if pull.is_some_and(|pull| pull.url == url) {
                    return Ok(other);
                }
            }
            Ok(None)
        });
        if let Some(other) = found.await? {
            *record = Publication {
                last: None,
                ..other
            };
        }
        Ok(())
    }

    /// The text of the pull request. The bead and the commits are untrusted.
    async fn describe(&self, ready: &Ready, commits: &[String], key: Uuid) -> Step<Summary> {
        let private = [self.root.clone()].into_iter().chain(home_dir());
        let cleaner = Cleaner::new(private.map(|path| path.to_string_lossy().into_owned()));
        let subjects = self.repo().subjects_of(commits).await?;
        let id = ready.bead.id.as_str();
        let title = match cleaner.plain(&ready.bead.title, TITLE_LIMIT) {
            title if title.is_empty() => id.to_owned(),
            title => title,
        };
        let mut body = format!("Bead: {}\n\nCommits:\n\n", cleaner.code(id));
        for commit in commits.iter().take(COMMIT_LIMIT) {
            let subject = subjects.get(commit).map_or("", String::as_str);
            let subject = cleaner.inline(subject, LINE_LIMIT);
            body.push_str(&format!("- `{commit:.12}` {subject}\n"));
        }
        if let Some(more) = commits.len().checked_sub(COMMIT_LIMIT + 1) {
            body.push_str(&format!("- and {} more\n", more + 1));
        }
        body.push_str(&format!("\nChecks of the commit `{}`:\n\n", ready.commit));
        for (fact, summary) in &ready.proven.summaries {
            let name = match fact {
                Fact::Completeness => "Completeness",
                Fact::Tests => "Tests",
                _ => "CI",
            };
            let summary = cleaner.inline(summary, LINE_LIMIT);
            body.push_str(&format!("- {name}: {summary}\n"));
        }
        let summaries = &ready.proven.summaries;
        if summaries.iter().all(|(fact, _)| *fact != Fact::Ci) {
            body.push_str("- CI: no result yet when bdm wrote this text\n");
        }
        body.push_str(&format!("\nbdm voyage id: `{key}`\n"));
        Ok(Summary { title, body })
    }

    /// Links the pull request on the bead one time. The pull request is the
    /// result, so a failure is only a warning.
    async fn comment(&self, bead: &BeadId, url: &str) {
        let text = format!("PR: {url}");
        let written = match self.beads.comments(bead).await {
            Ok(comments) if comments.iter().any(|c| c.text.trim() == text) => Ok(()),
            Ok(_) => self.beads.comment(bead, &text).await,
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            tracing::warn!(%bead, %error, "the bead has no link to its pull request");
        }
    }

    async fn run(&self, voyage: &Voyage, action: &Action) -> Report {
        let record = self.load(voyage, |store, id| store.publication(id)).await;
        let (mut record, operation) = match (record, voyage.progress.outstanding) {
            (Ok(record), Some(operation)) => (record.unwrap_or_default(), operation),
            (Err(stop), _) => return report(stop.into()),
            (_, None) => return report(Outcome::Held("no operation".into())),
        };
        if let Some(outcome) = stored(&record, operation) {
            return report(outcome);
        }
        let done = match action.kind {
            ActionKind::PushBranch => self.push(voyage, action, &mut record).await,
            ActionKind::OpenPullRequest | ActionKind::OpenDraftPullRequest => {
                self.open(voyage, action, &mut record).await
            }
            ActionKind::MarkReady => self.mark_ready(voyage, action, &mut record).await,
            _ => hold(format!(
                "the publisher does not have the action {}",
                action.id
            )),
        };
        let outcome = done.map_or_else(Outcome::from, Outcome::Passed);
        if !outcome.is_wait() {
            record.last = Some(Done {
                operation,
                outcome: outcome.clone(),
            });
            if let Err(stop) = self.save(voyage, &record).await {
                return report(stop.into());
            }
        }
        report(outcome)
    }
}

fn stored(record: &Publication, operation: Uuid) -> Option<Outcome> {
    let last = record.last.as_ref();
    let last = last.filter(|last| last.operation == operation)?;
    Some(last.outcome.clone())
}

fn listed(names: &[&str]) -> String {
    let mut text = names[..names.len().min(NAME_LIMIT)].join(", ");
    if names.len() > NAME_LIMIT {
        text.push_str(&format!(" and {} more", names.len() - NAME_LIMIT));
    }
    text
}

fn report(outcome: Outcome) -> Report {
    let evidence = match &outcome {
        Outcome::Passed(values) => values.values().cloned().collect(),
        _ => Vec::new(),
    };
    Report {
        outcome,
        evidence,
        session: None,
    }
}

impl<R: Runner, B: Backend, E: Evidence, H: HostRules> Actions for Publisher<'_, R, B, E, H> {
    async fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        _slot: Option<StartSlot>,
    ) -> Report {
        self.run(voyage, action).await
    }

    async fn poll(&mut self, voyage: &Voyage, action: &Action) -> Report {
        tokio::time::sleep(self.wait).await;
        self.run(voyage, action).await
    }

    /// Without a stored result, the operation starts again: it looks at the
    /// remote before each write, so it finds a push or a pull request of the
    /// stopped driver, and it writes nothing a second time.
    async fn observe(&mut self, voyage: &Voyage, _action: &Action) -> Observed {
        let record = self.load(voyage, |store, id| store.publication(id)).await;
        let (effect, result) = match (record, voyage.progress.outstanding) {
            (Ok(Some(record)), Some(operation)) => (Found::No, stored(&record, operation)),
            (Ok(_), _) => (Found::No, None),
            (Err(_), _) => (
                Found::Unknown("bdm cannot read the publication record".into()),
                None,
            ),
        };
        Observed {
            session: Found::No,
            effect,
            result: result.map(report),
        }
    }

    /// The bead and the head of its branch. The bead is closed before its work
    /// goes to the remote.
    async fn revision(&mut self, voyage: &Voyage) -> std::result::Result<Revision, String> {
        let bead = voyage.progress.facts.get(&Fact::Bead);
        let bead = bead.ok_or("the voyage has no bead")?;
        let text = |stop: Stop| match stop {
            Stop::Wait(why) | Stop::Hold(why) | Stop::Trouble(why) => clean(&why),
        };
        let found = self.bead(bead).await.map_err(text)?;
        let commit = self.local_head(&default_branch(bead)).await.map_err(text)?;
        Ok(Revision {
            issue: Some(scope_of(&found)),
            commit,
        })
    }
}
