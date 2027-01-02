//! `bdm promote`: moves the finished work of an agent session one stage with
//! fixed checks (ARCHITECTURE 8.27).
//!
//! [`run`] finds the present stage, checks the work, and then does one step of
//! the route that the operator confirmed at the start ([`SessionPromotion`]):
//! a merge into the local branch, or a pull request. It never merges a pull
//! request, never pushes a target branch and never pushes with force.
//!
//! The permission comes from the session record and from the ledger on the
//! host ([`ledger`]), never from the metadata of a bead or a commit message.
//! With the setting `promote.evaluator`, a small LLM can hold the work after
//! all fixed checks ([`Evaluator`]). It never permits something.
//!
//! The result is a [`Report`]: the work moved, it waits, or it is held with
//! all reasons.

mod evaluator;
mod host;
mod ledger;
pub(crate) mod origin;
pub(crate) mod repo;

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::CoreError;
use crate::expected::{PathState, shown};
use crate::fsutil::blocking;
use crate::promote::{SessionPromotion, Via};
use crate::pull_request::{self, PullRequest, PullRequestError, Runner};
use crate::runtime::{SessionView, locks};
use crate::session::model::AgentStatus;
use crate::worktree::{REMOTE, WorktreeState};
use evaluator::Subject;
pub use evaluator::{Doubt, Evaluator, EvaluatorConfig};
use host::{CommitChecks, PullState};
use ledger::{Carried, Ledger, Own, Owner, Pull};
use origin::Session;
use repo::{Newest, PUSH_HOOKS, Pushed, REF_HOOKS, Repo};

/// The time limit of [`run`] for a caller that must end, for example the TUI.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(900);

type Result<T> = std::result::Result<T, PullRequestError>;

/// Where a promotion runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub project_root: PathBuf,
    /// The ledger file ([`crate::paths::Paths::promotions_file`]).
    pub ledger: PathBuf,
}

/// The facts of the bead that the caller reads from `bd`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeadFacts {
    pub closed: bool,
    /// The title and the description, for the pull request.
    pub title: String,
    pub description: String,
}

/// The finished work of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    bead_id: String,
    bead: BeadFacts,
    branch: String,
    promotion: Option<SessionPromotion>,
    status: AgentStatus,
    /// The head commit of the last worktree check. `None`: `bdm` does not
    /// know it.
    head: Option<String>,
    /// The files with a change that is not committed.
    uncommitted: u32,
    paths: PathState,
    /// The head of the branch at the start of the session.
    start: Option<String>,
    /// The other sessions with a session branch.
    others: Vec<Session>,
}

impl Work {
    /// The work of `view` after [`crate::runtime::Runtime::refresh_worktrees`].
    /// `sessions` has all sessions of the workspace.
    pub fn new(
        view: &SessionView,
        bead: BeadFacts,
        sessions: &[SessionView],
    ) -> std::result::Result<Self, CoreError> {
        let session = &view.session;
        let own =
            Session::new(session).ok_or_else(|| CoreError::NoPromotion(session.name.clone()))?;
        let others = sessions
            .iter()
            .filter(|other| other.session.name != session.name)
            .filter_map(|other| Session::new(&other.session))
            .collect();
        let counts = match &view.worktree_state {
            Some(WorktreeState::Known(counts)) => Some(counts),
            Some(WorktreeState::Unknown) | None => None,
        };
        Ok(Self {
            bead_id: session.bead_id.clone(),
            bead,
            branch: own.branch,
            promotion: session.promotion.clone().filter(|p| !p.is_none()),
            status: view.status,
            head: counts.and_then(|counts| counts.head.clone()),
            uncommitted: counts.map(|counts| counts.uncommitted()).unwrap_or(0),
            paths: view.path_state(),
            start: own.start,
            others,
        })
    }

    /// The holds that need no git call.
    fn holds(&self) -> Vec<Hold> {
        let mut holds = Vec::new();
        if self.promotion.is_none() {
            holds.push(Hold::NoStage);
        }
        if !matches!(self.status, AgentStatus::Idle | AgentStatus::Exited { .. }) {
            holds.push(Hold::AgentWorks);
        }
        if !self.bead.closed {
            holds.push(Hold::BeadOpen);
        }
        if self.head.is_none() {
            holds.push(Hold::HeadUnknown);
        }
        if self.uncommitted > 0 {
            holds.push(Hold::NotCommitted(self.uncommitted));
        }
        match &self.paths {
            PathState::Inside => {}
            PathState::NotSet => holds.push(Hold::PathsNotSet),
            PathState::Outside(paths) => holds.push(Hold::PathsOutside(paths.clone())),
            PathState::Unknown => holds.push(Hold::PathsUnknown),
        }
        holds
    }
}

/// One step of the route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The session branch or the branch of the present stage.
    pub source: String,
    pub target: String,
    pub via: Via,
    /// The commit of the source that the checks are for.
    pub commit: String,
}

/// The result of [`run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// `None`: `bdm` did not get to a step.
    pub step: Option<Step>,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The work is in the local target branch, at this commit.
    Merged(String),
    /// `bdm` opened this pull request.
    PullRequest(String),
    /// Nothing is wrong, but a next run is necessary.
    Waits(Wait),
    /// The work did not move. The list has all reasons that `bdm` found.
    Held(Vec<Hold>),
    /// The work is in the last branch that the operator permitted.
    Finished(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// The checks of the commit did not finish, or `bdm` pushed it now.
    Checks,
    /// This pull request is open. Only the operator merges it.
    PullRequest(String),
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checks => f.write_str("the checks on GitHub did not finish"),
            Self::PullRequest(url) => write!(f, "the pull request {url} is open"),
        }
    }
}

/// Why the work does not move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    NoStage,
    AgentWorks,
    BeadOpen,
    HeadUnknown,
    NotCommitted(u32),
    PathsNotSet,
    PathsOutside(Vec<String>),
    PathsUnknown,
    NoRemote,
    NoBranch {
        branch: String,
        /// The branch must be on `origin`, else it must be a local branch.
        remote: bool,
    },
    Diverged(String),
    CheckedOut {
        branch: String,
        path: PathBuf,
        /// The step would update the local branch.
        update: bool,
    },
    /// The source has no work of the bead that the target does not have.
    NothingToMove,
    UnknownCommits(Vec<String>),
    /// The confirmed stage of these beads does not permit the target.
    BeadsRefuse(Vec<String>),
    Workflows,
    Conflict,
    /// These hooks would run on the host.
    Hooks(Vec<String>),
    PullRequestClosed(String),
    PullRequestsUnreadable(String),
    ChecksFailed,
    ChecksUnreadable(String),
    NoChecks,
    /// The LLM evaluator does not confirm the work.
    Evaluator {
        /// The commit of the target that the answer is for.
        base: String,
        doubt: Doubt,
    },
}

impl Hold {
    /// True when the operator can release the hold for one run.
    pub fn is_releasable(&self) -> bool {
        match self {
            Self::PathsNotSet
            | Self::UnknownCommits(_)
            | Self::BeadsRefuse(_)
            | Self::Workflows
            | Self::Hooks(_)
            | Self::PullRequestClosed(_)
            | Self::NoChecks
            | Self::Evaluator { .. } => true,
            // A pull request does not change the local branch.
            Self::CheckedOut { update, .. } => !update,
            Self::NoStage
            | Self::AgentWorks
            | Self::BeadOpen
            | Self::HeadUnknown
            | Self::NotCommitted(_)
            | Self::PathsOutside(_)
            | Self::PathsUnknown
            | Self::NoRemote
            | Self::NoBranch { .. }
            | Self::Diverged(_)
            | Self::NothingToMove
            | Self::Conflict
            | Self::PullRequestsUnreadable(_)
            | Self::ChecksFailed
            | Self::ChecksUnreadable(_) => false,
        }
    }

    /// The name of the reason in the JSON output.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NoStage => "no_stage",
            Self::AgentWorks => "agent_works",
            Self::BeadOpen => "bead_open",
            Self::HeadUnknown => "head_unknown",
            Self::NotCommitted(_) => "not_committed",
            Self::PathsNotSet => "paths_not_set",
            Self::PathsOutside(_) => "paths_outside",
            Self::PathsUnknown => "paths_unknown",
            Self::NoRemote => "no_remote",
            Self::NoBranch { .. } => "no_branch",
            Self::Diverged(_) => "diverged",
            Self::CheckedOut { .. } => "checked_out",
            Self::NothingToMove => "nothing_to_move",
            Self::UnknownCommits(_) => "unknown_commits",
            Self::BeadsRefuse(_) => "beads_refuse",
            Self::Workflows => "workflows",
            Self::Conflict => "conflict",
            Self::Hooks(_) => "hooks",
            Self::PullRequestClosed(_) => "pull_request_closed",
            Self::PullRequestsUnreadable(_) => "pull_requests_unreadable",
            Self::ChecksFailed => "checks_failed",
            Self::ChecksUnreadable(_) => "checks_unreadable",
            Self::NoChecks => "no_checks",
            Self::Evaluator { .. } => "evaluator",
        }
    }
}

impl fmt::Display for Hold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoStage => f.write_str("the operator confirmed no stage at the start"),
            Self::AgentWorks => f.write_str("the agent did not stop, or its status is unknown"),
            Self::BeadOpen => f.write_str("the bead is not closed"),
            Self::HeadUnknown => {
                f.write_str("bdm does not know the head commit of the session branch")
            }
            Self::NotCommitted(files) => {
                write!(f, "{files} files have changes that are not committed")
            }
            Self::PathsNotSet => f.write_str("the bead has no expected paths"),
            Self::PathsOutside(paths) => {
                let paths: Vec<String> = paths.iter().map(|path| shown(path)).collect();
                write!(
                    f,
                    "changes outside the expected paths, accept them with bdm paths --accept: {}",
                    paths.join(", ")
                )
            }
            Self::PathsUnknown => {
                f.write_str("bdm cannot compare the changes with the expected paths")
            }
            Self::NoRemote => f.write_str("the repository has no remote origin"),
            Self::NoBranch {
                branch,
                remote: true,
            } => write!(f, "origin has no branch {branch}"),
            Self::NoBranch { branch, .. } => write!(f, "there is no local branch {branch}"),
            Self::Diverged(branch) => write!(
                f,
                "the local branch {branch} and the branch on origin are different, and no \
                 fast-forward is possible"
            ),
            Self::CheckedOut { branch, path, .. } => {
                let path = shown(&path.to_string_lossy());
                write!(f, "the branch {branch} is checked out in {path}")
            }
            Self::NothingToMove => f.write_str("the branch has no work of the bead to move"),
            Self::UnknownCommits(commits) => {
                let first: Vec<&str> = commits.iter().take(3).filter_map(|c| c.get(..10)).collect();
                write!(
                    f,
                    "bdm does not know the bead of {} commits, for example {}",
                    commits.len(),
                    first.join(", ")
                )
            }
            Self::BeadsRefuse(beads) => write!(
                f,
                "the confirmed stage of these beads does not permit the target: {}",
                beads.join(", ")
            ),
            Self::Workflows => f.write_str(
                "a commit changes a file below .github, so it can change its own checks",
            ),
            Self::Conflict => f.write_str("the merge has a conflict"),
            Self::Hooks(hooks) => {
                write!(
                    f,
                    "git would run hooks on this computer: {}",
                    hooks.join(", ")
                )
            }
            Self::PullRequestClosed(url) => {
                write!(f, "the pull request {url} was closed without a merge")
            }
            Self::PullRequestsUnreadable(error) => {
                write!(f, "bdm cannot read the pull requests: {error}")
            }
            Self::ChecksFailed => f.write_str("a check of the commit failed on GitHub"),
            Self::ChecksUnreadable(error) => write!(f, "bdm cannot read the checks: {error}"),
            Self::NoChecks => f.write_str("no check of the commit ran on GitHub"),
            Self::Evaluator { doubt, .. } => doubt.fmt(f),
        }
    }
}

/// What [`outlook`] knows before the work exists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outlook {
    /// The project has the remote `origin`. `None`: not known, so a promotion
    /// can push.
    pub has_remote: Option<bool>,
    /// The holds that [`run`] would find now.
    pub holds: Vec<Hold>,
    /// Why the facts are not known.
    pub unread: Option<String>,
}

/// The holds of the route that the repository has already at the start of an
/// agent. It makes no remote call and changes nothing. [`run`] makes all its
/// checks again, so this only informs the operator.
pub async fn outlook<R: Runner>(
    runner: &R,
    root: &std::path::Path,
    promotion: &SessionPromotion,
) -> Outlook {
    let repo = Repo { runner, root };
    // The remote decides if the work leaves the computer, so an error of a
    // later read keeps it.
    let (has_remote, found) = match repo.has_remote().await {
        Ok(remote) => (Some(remote), route_holds(&repo, promotion, remote).await),
        Err(err) => (None, Err(err)),
    };
    let (holds, unread) = match found {
        Ok(holds) => (holds, None),
        Err(err) => (Vec::new(), Some(crate::pr_list::clean(&err.to_string()))),
    };
    Outlook {
        has_remote,
        holds,
        unread,
    }
}

async fn route_holds<R: Runner>(
    repo: &Repo<'_, R>,
    promotion: &SessionPromotion,
    remote: bool,
) -> Result<Vec<Hold>> {
    let targets = promotion.route.iter().map(|step| step.branch.as_str());
    let heads = repo.heads(&targets.collect::<Vec<_>>(), false).await?;
    let mut holds = Vec::new();
    for step in &promotion.route {
        let update = step.via == Via::Merge;
        let local = heads
            .get(&step.branch)
            .and_then(|heads| heads.local.as_ref());
        if update && local.is_none() {
            holds.push(Hold::NoBranch {
                branch: step.branch.clone(),
                remote: false,
            });
        }
        if let Some(path) = repo.checked_out(&step.branch).await? {
            holds.push(Hold::CheckedOut {
                branch: step.branch.clone(),
                path,
                update,
            });
        }
    }
    let has = |via| promotion.route.iter().any(|step| step.via == via);
    if !remote {
        holds.push(Hold::NoChecks);
        if has(Via::Pr) {
            holds.push(Hold::NoRemote);
        }
    }
    let mut names: Vec<&str> = Vec::new();
    if remote {
        names.extend(PUSH_HOOKS);
    } else if has(Via::Merge) {
        names.extend(REF_HOOKS);
    }
    let hooks = repo.hooks(&names, &repo.programs().await?).await?;
    if !hooks.is_empty() {
        holds.push(Hold::Hooks(hooks));
    }
    Ok(holds)
}

/// The holds that the operator saw and releases, for one step and one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    step: Step,
    holds: Vec<Hold>,
}

impl Report {
    fn held(step: Option<Step>, holds: Vec<Hold>) -> Self {
        Self {
            step,
            outcome: Outcome::Held(holds),
        }
    }

    /// The release of all holds of the report. `None`: nothing is held, or
    /// the operator cannot release one of the holds.
    pub fn release(&self) -> Option<Release> {
        let (Some(step), Outcome::Held(holds)) = (&self.step, &self.outcome) else {
            return None;
        };
        holds.iter().all(Hold::is_releasable).then(|| Release {
            step: step.clone(),
            holds: holds.clone(),
        })
    }

    /// The release of the evaluator hold of this report, together with the
    /// holds that the operator released `before` for the same step. The
    /// evaluator runs only after that release, so its hold needs a second
    /// question. `None`: the report has no evaluator hold to release.
    pub fn release_after(&self, before: &Release) -> Option<Release> {
        let mut release = self.release()?;
        let evaluator = |hold: &Hold| matches!(hold, Hold::Evaluator { .. });
        if release.step != before.step || !release.holds.iter().all(evaluator) {
            return None;
        }
        release.holds.extend(before.holds.iter().cloned());
        Some(release)
    }
}

/// Refuses a release of the agent session `caller`: only the operator
/// releases a hold.
pub(crate) fn check_release(
    release: Option<&Release>,
    caller: Option<&str>,
) -> std::result::Result<(), CoreError> {
    match (release, caller) {
        (Some(_), Some(caller)) => Err(CoreError::ReleaseCaller(caller.to_owned())),
        _ => Ok(()),
    }
}

/// A step that passed all fixed checks.
struct Ready {
    step: Step,
    /// The local head of the target branch. `None` for a pull request.
    local: Option<String>,
    /// The target commit that the checks used.
    base: String,
    /// The tree of the merge.
    tree: String,
    /// The step starts at a session branch.
    at_start: bool,
    carried: Carried,
    ledger: Ledger,
}

enum Checked {
    Stop(Report),
    Ready(Box<Ready>),
}

/// Checks the work and moves it one stage. Only one run works in a workspace
/// at a time: a second one waits.
///
/// `release` has the holds that the operator releases. A hold that is not in
/// it, and a hold of another commit, stays. The caller makes sure that the
/// operator gave it ([`crate::runtime::Runtime::promote`]).
///
/// `evaluator` is `None` when the settings do not turn it on.
pub async fn run<R: Runner>(
    runner: &R,
    place: &Place,
    work: &Work,
    release: Option<&Release>,
    evaluator: Option<&Evaluator<'_>>,
) -> Result<Report> {
    let lock = place.ledger.with_extension("lock");
    let _lock = blocking(move || locks::lock(&lock)).await?;
    let mut ready = match check(runner, place, work, release).await? {
        Checked::Stop(report) => return Ok(report),
        Checked::Ready(ready) => ready,
    };
    if let Some(evaluator) = evaluator
        && !release.is_some_and(|release| ready.is_evaluated(release))
    {
        ready = match evaluate(runner, place, work, release, evaluator, ready).await? {
            Checked::Stop(report) => return Ok(report),
            Checked::Ready(ready) => ready,
        };
    }
    let step = ready.step.clone();
    let outcome = move_work(runner, place, work, *ready).await?;
    tracing::info!(bead = %work.bead_id, target = %step.target, ?outcome, "work promoted");
    Ok(Report {
        step: Some(step),
        outcome,
    })
}

/// Asks the evaluator about a step that passed all fixed checks. The program
/// can take minutes, so the fixed checks run again after it.
async fn evaluate<R: Runner>(
    runner: &R,
    place: &Place,
    work: &Work,
    release: Option<&Release>,
    evaluator: &Evaluator<'_>,
    ready: Box<Ready>,
) -> Result<Checked> {
    let root = place.project_root.as_path();
    let mut beads = vec![work.bead_id.clone()];
    for owner in &ready.carried.owners {
        if !beads.contains(&owner.bead) {
            beads.push(owner.bead.clone());
        }
    }
    let subject = Subject {
        step: &ready.step,
        base: &ready.base,
        tree: &ready.tree,
        beads,
    };
    let judged = evaluator
        .judge(&Repo { runner, root }, place, &subject)
        .await?;
    let held = |doubt| {
        let hold = Hold::Evaluator {
            base: ready.base.clone(),
            doubt,
        };
        Ok(Checked::Stop(Report::held(
            Some(ready.step.clone()),
            vec![hold],
        )))
    };
    if let Some(doubt) = judged.doubt {
        return held(doubt);
    }
    if !judged.ran {
        return Ok(Checked::Ready(ready));
    }
    match check(runner, place, work, release).await? {
        Checked::Ready(next) if next.step != ready.step || next.base != ready.base => held(
            Doubt::Failed("a branch changed at the same time, run the command again".to_owned()),
        ),
        checked => Ok(checked),
    }
}

/// The fixed checks. They can add commits of `origin` to the repository, and
/// they push the source branch when only its checks are missing. No other
/// branch changes.
async fn check<R: Runner>(
    runner: &R,
    place: &Place,
    work: &Work,
    release: Option<&Release>,
) -> Result<Checked> {
    let root = place.project_root.as_path();
    let repo = Repo { runner, root };
    let mut holds = work.holds();
    let (Some(promotion), Some(head)) = (&work.promotion, &work.head) else {
        return Ok(Checked::Stop(Report::held(None, holds)));
    };
    let remote = repo.has_remote().await?;
    let mut branches = vec![work.branch.as_str()];
    branches.extend(promotion.route.iter().map(|step| step.branch.as_str()));
    let mut heads = repo.heads(&branches, remote).await?;
    let mut heads_of = |branch: &str| heads.remove(branch).unwrap_or_default();

    // The present stage: the last branch of the route with the work.
    let mut source = work.branch.as_str();
    let mut source_heads = heads_of(source);
    if source_heads.local.as_ref() != Some(head) {
        holds.push(Hold::HeadUnknown);
        return Ok(Checked::Stop(Report::held(None, holds)));
    }
    let mut landed = head.clone();
    let mut found = None;
    for step in &promotion.route {
        let target = heads_of(&step.branch);
        let newest = repo.newest(&target).await?;
        let tip = match (step.via, &newest) {
            (Via::Pr, _) => target.remote.clone(),
            (Via::Merge, Newest::Commit(tip)) => Some(tip.clone()),
            (Via::Merge, _) => None,
        };
        let mut inside = match &tip {
            Some(tip) => repo.is_ancestor(&landed, tip).await?,
            None => false,
        };
        let mut pulls = Vec::new();
        if !inside
            && step.via == Via::Pr
            && let Some(tip) = &tip
        {
            pulls = match host::pulls(runner, root, Some(source), &step.branch).await {
                Ok(pulls) => pulls,
                Err(err) => {
                    holds.push(Hold::PullRequestsUnreadable(crate::pr_list::clean(
                        &err.to_string(),
                    )));
                    return Ok(Checked::Stop(Report::held(None, holds)));
                }
            };
            // A squash merge and a rebase merge make new commits.
            for pull in &pulls {
                if pull.state == PullState::Merged
                    && let Some(merge) = &pull.merge
                    && repo.has_commit(&pull.head).await?
                    && repo.has_commit(merge).await?
                    && repo.is_ancestor(&landed, &pull.head).await?
                    && repo.is_ancestor(merge, tip).await?
                {
                    landed = merge.clone();
                    inside = true;
                    break;
                }
            }
        }
        if !inside {
            found = Some((step, target, newest, tip, pulls));
            break;
        }
        source = &step.branch;
        source_heads = target;
    }
    let Some((step, target, newest, tip, pulls)) = found else {
        holds.retain(|hold| !hold.is_releasable());
        return Ok(Checked::Stop(if holds.is_empty() {
            Report {
                step: None,
                outcome: Outcome::Finished(source.to_owned()),
            }
        } else {
            Report::held(None, holds)
        }));
    };

    let at_start = source == work.branch;
    let commit = if at_start {
        Newest::Commit(head.clone())
    } else {
        repo.newest(&source_heads).await?
    };
    let local = match step.via {
        Via::Pr => None,
        Via::Merge => target.local,
    };
    if newest == Newest::Diverged {
        holds.push(Hold::Diverged(step.branch.clone()));
    } else if step.via == Via::Pr && !remote {
        holds.push(Hold::NoRemote);
    } else if tip.is_none() || (step.via == Via::Merge && local.is_none()) {
        holds.push(Hold::NoBranch {
            branch: step.branch.clone(),
            remote: step.via == Via::Pr,
        });
    }
    if let Some(path) = repo.checked_out(&step.branch).await? {
        holds.push(Hold::CheckedOut {
            branch: step.branch.clone(),
            path,
            update: step.via == Via::Merge,
        });
    }
    let (Newest::Commit(commit), Some(base)) = (&commit, tip) else {
        if commit == Newest::Diverged {
            holds.push(Hold::Diverged(source.to_owned()));
        }
        return Ok(Checked::Stop(Report::held(None, holds)));
    };
    let push = repo.pushed(source_heads.remote.as_deref(), commit).await?;
    if matches!(push, Pushed::Foreign(_)) {
        holds.push(Hold::Diverged(source.to_owned()));
    }

    let mut ledger = blocking({
        let path = place.ledger.clone();
        move || Ledger::load(&path)
    })
    .await?;
    let commits = repo.range(&base, commit).await?;
    let own = if at_start {
        let session = Session {
            owner: Owner::new(&work.bead_id, Some(promotion)),
            branch: work.branch.clone(),
            start: work.start.clone(),
        };
        let origins =
            origin::origins(&repo, &session, &work.others, &base, commit, &commits).await?;
        Some(Own {
            owner: session.owner,
            origins,
        })
    } else {
        None
    };
    let mut carried = ledger.carried(&commits, own.as_ref(), &step.branch);
    if !carried.unknown.is_empty()
        && add_merged(&repo, &mut ledger, source, &carried.unknown).await?
    {
        save(&ledger, place).await?;
        carried = ledger.carried(&commits, own.as_ref(), &step.branch);
    }
    // The source must have work of this bead, so that a session without work
    // does not move the work of others.
    if !carried
        .owners
        .iter()
        .any(|owner| owner.bead == work.bead_id)
        && !carried.unknown.contains(&landed)
    {
        holds.push(Hold::NothingToMove);
    }
    if !carried.unknown.is_empty() {
        holds.push(Hold::UnknownCommits(carried.unknown.clone()));
    }
    if !carried.refused.is_empty() {
        holds.push(Hold::BeadsRefuse(carried.refused.clone()));
    }
    if repo.changes_workflows(&base, commit).await? {
        holds.push(Hold::Workflows);
    }
    let programs = repo.programs().await?;
    let tree = repo.merge(&base, commit, &programs).await?;
    if tree.is_none() {
        holds.push(Hold::Conflict);
    }
    let pushed = push == Pushed::Current;
    let mut names: Vec<&str> = Vec::new();
    if remote && !pushed {
        names.extend(PUSH_HOOKS);
    }
    if step.via == Via::Merge {
        names.extend(REF_HOOKS.iter().filter(|_| pushed || !remote));
    }
    if !names.is_empty() {
        let hooks = repo.hooks(&names, &programs).await?;
        if !hooks.is_empty() {
            holds.push(Hold::Hooks(hooks));
        }
    }

    let open = pulls.iter().find(|pull| pull.state == PullState::Open);
    if open.is_none()
        && let Some(closed) = pulls
            .iter()
            .find(|pull| pull.state == PullState::Closed && pull.head == *commit)
    {
        holds.push(Hold::PullRequestClosed(closed.url.clone()));
    }
    let checks = if pushed {
        Some(host::checks(runner, root, commit).await)
    } else {
        // Without a remote, no check can run.
        (!remote).then_some(CommitChecks::Missing)
    };
    match &checks {
        Some(CommitChecks::Failing) => holds.push(Hold::ChecksFailed),
        Some(CommitChecks::Unreadable(error)) => holds.push(Hold::ChecksUnreadable(error.clone())),
        Some(CommitChecks::Missing) => holds.push(Hold::NoChecks),
        Some(CommitChecks::Passing | CommitChecks::Pending) | None => {}
    }

    let step = Step {
        source: source.to_owned(),
        target: step.branch.clone(),
        via: step.via,
        commit: commit.clone(),
    };
    let current = open.filter(|pull| pull.head == *commit);
    // Nothing moves when the pull request has the commit already.
    holds.retain(|hold| {
        let released = release.is_some_and(|r| r.step == step && r.holds.contains(hold));
        !(hold.is_releasable() && (released || current.is_some()))
    });
    let (Some(tree), true) = (tree, holds.is_empty()) else {
        return Ok(Checked::Stop(Report::held(Some(step), holds)));
    };
    let waits = |wait| {
        Ok(Checked::Stop(Report {
            step: Some(step.clone()),
            outcome: Outcome::Waits(wait),
        }))
    };
    let ready = Ready {
        step: step.clone(),
        local,
        base,
        tree,
        at_start,
        carried,
        ledger,
    };
    if checks.is_none() {
        // The push also updates an open pull request of the branch.
        if open.is_some() {
            ready.keep_pull(place).await?;
        }
        repo.push(REMOTE, commit, source).await?;
        return waits(Wait::Checks);
    }
    if checks == Some(CommitChecks::Pending) {
        return waits(Wait::Checks);
    }
    // GitHub can show an older head for a moment after a push. The pull request
    // is the one of this step, so bdm opens no second one.
    if let Some(pull) = open {
        return waits(Wait::PullRequest(pull.url.clone()));
    }
    Ok(Checked::Ready(Box::new(ready)))
}

/// Gives the commits that GitHub made at the merge of a pull request of `bdm`
/// to the beads of the pull request. True when the ledger changed.
async fn add_merged<R: Runner>(
    repo: &Repo<'_, R>,
    ledger: &mut Ledger,
    branch: &str,
    unknown: &[String],
) -> Result<bool> {
    let known: Vec<Pull> = ledger
        .pulls
        .iter()
        .filter(|pull| pull.target == branch)
        .cloned()
        .collect();
    if known.is_empty() {
        return Ok(false);
    }
    // Without the pull requests, the commits stay unknown and hold the work.
    let merged = match host::pulls(repo.runner, repo.root, None, branch).await {
        Ok(merged) => merged,
        Err(err) => {
            tracing::warn!(%err, "cannot read the merged pull requests of a promotion");
            return Ok(false);
        }
    };
    let mut changed = false;
    for pull in &merged {
        let Some(merge) = pull.merge.as_ref().filter(|merge| unknown.contains(merge)) else {
            continue;
        };
        let same = |k: &&Pull| k.source == pull.source && k.head == pull.head;
        let Some(known) = known.iter().find(same) else {
            continue;
        };
        let mut commits = vec![merge.clone()];
        if repo.has_commit(&pull.head).await? {
            commits.extend(repo.same_changes(merge, &pull.head).await?);
        }
        commits.retain(|commit| unknown.contains(commit));
        ledger.add(&known.owners, &commits);
        changed = true;
    }
    Ok(changed)
}

async fn save(ledger: &Ledger, place: &Place) -> Result<()> {
    let (ledger, path) = (ledger.clone(), place.ledger.clone());
    Ok(blocking(move || ledger.save(&path)).await?)
}

impl Ready {
    /// True when `release` has the hold of the evaluator for this step and
    /// this commit of the target.
    fn is_evaluated(&self, release: &Release) -> bool {
        let same = |hold: &Hold| matches!(hold, Hold::Evaluator { base, .. } if *base == self.base);
        release.step == self.step && release.holds.iter().any(same)
    }

    /// Writes the commits of the session branch, and the commit `merge` that
    /// brings the work to the target, to the ledger. A range with an unknown
    /// commit gives no owner to `merge`, so a later stage holds again.
    async fn keep(&mut self, place: &Place, merge: Option<&String>) -> Result<()> {
        for (commit, owners) in &self.carried.made {
            self.ledger.add(owners, std::slice::from_ref(commit));
        }
        if let Some(merge) = merge
            && self.carried.unknown.is_empty()
        {
            self.ledger
                .add(&self.carried.owners, std::slice::from_ref(merge));
        }
        save(&self.ledger, place).await
    }

    async fn keep_pull(mut self, place: &Place) -> Result<()> {
        if self.carried.unknown.is_empty() {
            self.ledger.add_pull(Pull {
                source: self.step.source.clone(),
                target: self.step.target.clone(),
                head: self.step.commit.clone(),
                owners: self.carried.owners.clone(),
            });
        }
        self.keep(place, None).await
    }
}

/// Does the step. The ledger comes first: an entry of a commit that does not
/// get to the target permits nothing new.
async fn move_work<R: Runner>(
    runner: &R,
    place: &Place,
    work: &Work,
    mut ready: Ready,
) -> Result<Outcome> {
    let root = place.project_root.as_path();
    let repo = Repo { runner, root };
    let step = ready.step.clone();
    if let Some(old) = ready.local.clone() {
        let new = if repo.is_ancestor(&ready.base, &step.commit).await? {
            step.commit.clone()
        } else {
            let message = format!("Merge {} into {}", step.source, step.target);
            repo.commit_merge(&ready.tree, &ready.base, &step.commit, &message)
                .await?
        };
        let made = (new != step.commit).then_some(&new);
        ready.keep(place, made).await?;
        repo.update(&step.target, &old, &new).await?;
        return Ok(Outcome::Merged(new));
    }
    let subjects = repo.subjects(&ready.base, &step.commit).await?;
    let mut pr = PullRequest {
        project_root: place.project_root.clone(),
        branch: step.source.clone(),
        base: step.target.clone(),
        bead_id: work.bead_id.clone(),
        title: work.bead.title.clone(),
        description: work.bead.description.clone(),
    };
    if !ready.at_start {
        let beads: Vec<&str> = ready
            .carried
            .owners
            .iter()
            .map(|owner| owner.bead.as_str())
            .collect();
        pr.title = format!("Promote {} to {}", step.source, step.target);
        pr.description = format!("Beads: {}", beads.join(", "));
    }
    let text = pull_request::body(&pr.bead_id, &pr.description, subjects.lines());
    ready.keep_pull(place).await?;
    Ok(Outcome::PullRequest(
        pull_request::create(runner, &pr, None, text, false).await?,
    ))
}

#[cfg(test)]
mod tests;
