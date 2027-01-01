//! The integration of a deliver run: the verified commits of its beads on
//! the proposal branch.
//!
//! [`prepare`] checks the source run and gives the beads in the order of
//! their integration: a bead comes after its blockers, then the priority and
//! the id decide. [`integrate`] makes the combined revision.
//!
//! The merges use only the object database of the repository
//! ([`Repo::merge_files`]), so there is no checkout: no session branch, no
//! worktree and no file of the project root changes. No hook, no merge
//! driver and no file filter runs. Only the proposal branch moves, from the
//! commit of the record to a commit that contains it.
//!
//! One step moves the branch for all beads or not at all. A problem gives a
//! [`Hold`], and the branch stays at its last good commit. A later step
//! examines everything again and replaces the holds.
//!
//! The sandboxed agents can write the session branches, so a branch only
//! shows that it moved. The merge uses the verified commit of the record.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use beadmux_beads::Bead;
use chrono::{DateTime, Utc};

use super::check_active;
use super::record::{
    BaseRevision, Hold, HoldKind, NewProposal, PendingMove, ProposalBead, ProposalRecord,
    ProposalStore,
};
use crate::delegate::run::{BeadEntry, BeadState, RunMode, RunRecord, RunState, RunStore};
use crate::delegate::select::blockers;
use crate::delegate::{DelegateError, Result};
use crate::engine::bead::Evidence;
use crate::error::CoreError;
use crate::expected::{PathState, Permitted, shown};
use crate::merged::host_branch;
use crate::promoter::origin::{Session, sure, without_record};
use crate::promoter::repo::{Merged, Repo};
use crate::pull_request::Runner;
use crate::session::model::AgentSession;
use crate::worktree::{base_head, is_commit_id};

/// The most commits or files that the text of a hold names.
const NAMED_MAX: usize = 5;

/// The facts that [`integrate`] needs from the caller.
#[derive(Debug, Clone, Copy)]
pub struct IntegrationInput<'a> {
    /// All session records of the workspace. They prove which bead made a
    /// commit, and they have the expected paths.
    pub sessions: &'a [AgentSession],
    /// The setting `promote.always_permitted` of the project root.
    pub always_permitted: &'a [String],
}

/// What [`integrate`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Integration {
    /// The proposal branch moved.
    Moved {
        /// The commit before. `None`: the step made the branch.
        from: Option<String>,
        /// The present head.
        to: String,
    },
    /// The proposal branch has all verified commits already.
    Unchanged,
    /// The record has the holds, and the branch did not move.
    Held,
}

/// The result of [`integrate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationReport {
    /// The proposal record after the step.
    pub proposal: ProposalRecord,
    /// What the step did.
    pub result: Integration,
}

/// Gives the base and the beads of a new proposal from the run `source`.
/// `wanted` has the beads of the scope. Empty: all verified beads of the
/// run. `beads` has all beads of the workspace. The proposal has no
/// publishing authorization: the caller adds it.
///
/// It writes nothing, and refuses:
///
/// - a source that is not an implement run, or that is not ended,
/// - a bead without a verified commit in the source run,
/// - a bead whose attempts have no passed check of this commit,
/// - a bead with a blocker that the source run worked on, when the blocker
///   is not in the scope and its verified commit is not in the base.
pub async fn prepare<R: Runner>(
    runner: &R,
    source: &RunRecord,
    wanted: &[String],
    beads: &[Bead],
    base_branch: &str,
) -> Result<NewProposal> {
    if source.mode != RunMode::Implement {
        return Err(DelegateError::SourceNotImplement {
            id: source.id.clone(),
        });
    }
    if source.state != RunState::HandedOff {
        return Err(DelegateError::SourceOpen {
            id: source.id.clone(),
        });
    }
    let scope: BTreeSet<&str> = if wanted.is_empty() {
        let verified = |id: &&str| verified(source, id).is_some();
        let all = source.beads.keys().map(String::as_str);
        all.filter(verified).collect()
    } else {
        wanted.iter().map(String::as_str).collect()
    };
    if scope.is_empty() {
        return Err(DelegateError::NothingVerified {
            id: source.id.clone(),
        });
    }
    let mut entries = HashMap::new();
    for id in &scope {
        let entry = verified(source, id).ok_or_else(|| DelegateError::NotVerified {
            run: source.id.clone(),
            bead: (*id).to_owned(),
        })?;
        let evidence = source.beads.get(*id).map(BeadEntry::evidence);
        if evidence == Some(Evidence::Missing) {
            return Err(DelegateError::NoEvidence {
                run: source.id.clone(),
                bead: (*id).to_owned(),
            });
        }
        entries.insert(*id, entry);
    }
    let by_id: HashMap<&str, &Bead> = beads.iter().map(|bead| (bead.id.as_str(), bead)).collect();

    let root = source.project_root.as_path();
    let branch = host_branch(base_branch);
    let base = base_head(root, branch).await?.commit;
    let repo = Repo { runner, root };
    for id in &scope {
        let bead = by_id.get(id).ok_or_else(|| DelegateError::UnknownBead {
            bead: (*id).to_owned(),
        })?;
        for blocker in blockers(bead) {
            if scope.contains(blocker) || !source.beads.contains_key(blocker) {
                continue;
            }
            let inside = match verified(source, blocker) {
                Some(entry) if repo.has_commit(&entry.verified).await? => {
                    repo.is_ancestor(&entry.verified, &base).await?
                }
                _ => false,
            };
            if !inside {
                return Err(DelegateError::BlockerLeftOut {
                    bead: (*id).to_owned(),
                    blocker: blocker.to_owned(),
                    base: branch.to_owned(),
                });
            }
        }
    }
    let beads = order(&scope, &by_id)
        .into_iter()
        .filter_map(|id| entries.remove(id))
        .collect();
    Ok(NewProposal {
        base: BaseRevision {
            branch: branch.to_owned(),
            commit: base,
            moved_to: None,
        },
        beads,
        authority: None,
    })
}

/// The beads of the implement run `run` that a deliver run can take: those
/// with a verified commit. Empty for a run that is not ended and for a run of
/// another mode.
pub fn verified_beads(run: &RunRecord) -> Vec<String> {
    if run.mode != RunMode::Implement || run.state != RunState::HandedOff {
        return Vec::new();
    }
    let ids = run.beads.keys();
    ids.filter(|id| verified(run, id).is_some())
        .cloned()
        .collect()
}

/// The bead `id` of `run` for a proposal. `None`: the run has no verified
/// commit with a branch for it.
fn verified(run: &RunRecord, id: &str) -> Option<ProposalBead> {
    let entry = run.beads.get(id)?;
    let commit = entry
        .commit
        .as_ref()
        .filter(|commit| is_commit_id(commit))?;
    (entry.state == BeadState::Verified).then_some(())?;
    Some(ProposalBead {
        bead: id.to_owned(),
        session: entry.session.clone(),
        branch: entry.branch.clone()?,
        verified: commit.to_ascii_lowercase(),
        integrated: None,
        commits: Vec::new(),
        fix: None,
    })
}

/// The beads of `scope`, each one after its direct and indirect blockers,
/// then by priority and id.
fn order<'a>(scope: &BTreeSet<&'a str>, by_id: &HashMap<&'a str, &'a Bead>) -> Vec<&'a str> {
    // For each bead, the beads of the scope that must come before it.
    let mut waits: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for id in scope {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut stack = vec![*id];
        while let Some(next) = stack.pop() {
            let Some(bead) = by_id.get(next) else {
                continue;
            };
            stack.extend(blockers(bead).filter(|blocker| seen.insert(blocker)));
        }
        seen.remove(id);
        seen.retain(|blocker| scope.contains(blocker));
        waits.insert(id, seen);
    }
    let rank = |id: &str| by_id.get(id).map_or(u8::MAX, |bead| bead.priority);
    let mut out = Vec::new();
    while !waits.is_empty() {
        // `bd` permits no cycle. In a cycle, the fewest blockers decide.
        let next = waits
            .iter()
            .min_by_key(|(id, before)| (before.len(), rank(id), **id))
            .map(|(id, _)| *id);
        let Some(next) = next else { break };
        waits.remove(next);
        for before in waits.values_mut() {
            before.remove(next);
        }
        out.push(next);
    }
    out
}

/// Brings the verified commit of each bead of the deliver run `id` to the
/// proposal branch. The caller writes a new verified commit to
/// [`ProposalBead::verified`] before, for example after a fix.
///
/// A second call without a change makes no commit and does not change the
/// record. A proposal branch that is not at the commit of the record gives
/// [`DelegateError::ProposalMoved`], and `bdm` does not overwrite it.
pub async fn integrate<R: Runner>(
    runner: &R,
    runs: &RunStore,
    id: &str,
    input: &IntegrationInput<'_>,
    now: DateTime<Utc>,
) -> Result<IntegrationReport> {
    let _steps = runs.lock_steps_async(id).await?;
    let run = runs.load_async(id).await?;
    check_active(&run)?;
    let store = ProposalStore::new(runs);
    let repo = Repo {
        runner,
        root: &run.project_root,
    };
    let mut record = store.load_async(id).await?;
    let sessions: Vec<Session> = input.sessions.iter().filter_map(Session::new).collect();
    let mut names = vec![record.branch.as_str()];
    names.extend(record.beads.iter().map(|bead| bead.branch.as_str()));
    names.extend(sessions.iter().map(|session| session.branch.as_str()));
    let heads = repo.session_heads(&names).await?;

    let found = heads.get(&record.branch).cloned();
    if record.pending.is_some() && record.pending.as_ref().map(|p| &p.head) == found.as_ref() {
        record = complete(&store, id, now).await?;
    }
    if found != record.head {
        return Err(DelegateError::ProposalMoved {
            branch: record.branch,
            expected: record.head,
            found,
        });
    }

    let moved_to = moved_base(&run.project_root, &record.base).await?;
    let step = Step {
        repo: &repo,
        record: &record,
        input,
        sessions: &sessions,
        heads: &heads,
        now,
    };
    let (head, beads) = match step.combine().await? {
        Ok(combined) => combined,
        Err(holds) => {
            let proposal = store
                .update_async(id, now, move |record| {
                    record.base.moved_to = moved_to;
                    record.pending = None;
                    set_holds(record, holds);
                    Ok(record.clone())
                })
                .await?;
            return Ok(IntegrationReport {
                proposal,
                result: Integration::Held,
            });
        }
    };
    let from = record.head.clone();
    let result = if from.as_ref() == Some(&head) {
        Integration::Unchanged
    } else {
        if let Some(path) = repo.checked_out(&record.branch).await? {
            return Err(DelegateError::ProposalCheckedOut {
                branch: record.branch,
                path,
            });
        }
        let programs = repo.programs().await?;
        let pending = PendingMove {
            head: head.clone(),
            beads: beads.clone(),
        };
        store
            .update_async(id, now, move |record| {
                record.pending = Some(pending);
                Ok(())
            })
            .await?;
        let branch = record.branch.as_str();
        if let Err(err) = repo
            .update_without_hooks(branch, from.as_deref(), &head, &programs)
            .await
        {
            let found = repo.session_heads(&[branch]).await?.remove(branch);
            return Err(if found == from {
                err.into()
            } else {
                DelegateError::ProposalMoved {
                    branch: record.branch,
                    expected: from,
                    found,
                }
            });
        }
        tracing::info!(run = id, branch, head, "proposal branch moved");
        Integration::Moved {
            from,
            to: head.clone(),
        }
    };
    let proposal = store
        .update_async(id, now, move |record| {
            record.base.moved_to = moved_to;
            record.pending = None;
            record.head = Some(head);
            set_integrated(record, &beads);
            set_holds(record, Vec::new());
            Ok(record.clone())
        })
        .await?;
    Ok(IntegrationReport { proposal, result })
}

/// Writes the record of a step that stopped after the move of the branch.
async fn complete(store: &ProposalStore, id: &str, now: DateTime<Utc>) -> Result<ProposalRecord> {
    store
        .update_async(id, now, |record| {
            if let Some(pending) = record.pending.take() {
                record.head = Some(pending.head);
                set_integrated(record, &pending.beads);
                set_holds(record, Vec::new());
            }
            Ok(record.clone())
        })
        .await
}

/// Copies the results of an integration. The other fields of a bead stay.
fn set_integrated(record: &mut ProposalRecord, beads: &[ProposalBead]) {
    for entry in &mut record.beads {
        if let Some(bead) = beads.iter().find(|bead| bead.bead == entry.bead) {
            entry.integrated.clone_from(&bead.integrated);
            entry.commits.clone_from(&bead.commits);
        }
    }
}

/// Replaces the holds of the integration. The other holds stay. A hold that
/// the record has already keeps its time.
fn set_holds(record: &mut ProposalRecord, mut holds: Vec<Hold>) {
    for hold in &mut holds {
        let same = |old: &&Hold| {
            let old = Hold {
                created_at: hold.created_at,
                ..(*old).clone()
            };
            old == *hold
        };
        if let Some(old) = record.holds.iter().find(same) {
            hold.created_at = old.created_at;
        }
    }
    record.holds.retain(|hold| match hold.kind {
        HoldKind::PullRequestClosed => true,
        HoldKind::Conflict
        | HoldKind::UnknownCommit
        | HoldKind::UnexpectedFile
        | HoldKind::BranchMoved
        | HoldKind::MissingCommit => false,
    });
    record.holds.extend(holds);
}

/// The commit of the base branch when it is not the commit of the record. A
/// base branch that does not exist now keeps the last value.
pub(super) async fn moved_base(root: &Path, base: &BaseRevision) -> Result<Option<String>> {
    match base_head(root, &base.branch).await {
        Ok(head) => Ok((head.commit != base.commit).then_some(head.commit)),
        Err(CoreError::MissingBaseBranch(_)) => Ok(base.moved_to.clone()),
        Err(err) => Err(err.into()),
    }
}

/// The new head and the beads that it has, or the holds.
type Combined = std::result::Result<(String, Vec<ProposalBead>), Vec<Hold>>;

/// The facts of one integration. It writes only objects, no branch and no
/// record.
struct Step<'a, R> {
    repo: &'a Repo<'a, R>,
    record: &'a ProposalRecord,
    input: &'a IntegrationInput<'a>,
    sessions: &'a [Session],
    heads: &'a BTreeMap<String, String>,
    now: DateTime<Utc>,
}

impl<R: Runner> Step<'_, R> {
    async fn combine(&self) -> Result<Combined> {
        // Without its commits, the other checks of a bead are not possible.
        let mut holds = self.missing().await?;
        if !holds.is_empty() {
            return Ok(Err(holds));
        }
        holds.extend(self.moved().await?);
        let mut beads = self.record.beads.clone();
        holds.extend(self.own_commits(&mut beads).await?);
        let mut touched = BTreeMap::new();
        for bead in &beads {
            let files = self.repo.changed_files(&bead.commits).await?;
            holds.extend(self.unexpected(bead, &files).await?);
            touched.insert(bead.bead.as_str(), files);
        }
        if !holds.is_empty() {
            return Ok(Err(holds));
        }
        match self.merge(&touched).await? {
            Ok(head) => {
                for bead in &mut beads {
                    bead.integrated = Some(bead.verified.clone());
                }
                Ok(Ok((head, beads)))
            }
            Err(hold) => Ok(Err(vec![hold])),
        }
    }

    fn hold(&self, kind: HoldKind, bead: &ProposalBead, detail: String) -> Hold {
        Hold {
            kind,
            beads: vec![bead.bead.clone()],
            files: Vec::new(),
            commit: Some(bead.verified.clone()),
            detail,
            created_at: self.now,
        }
    }

    /// The beads whose verified commit does not exist.
    async fn missing(&self) -> Result<Vec<Hold>> {
        let mut holds = Vec::new();
        for bead in &self.record.beads {
            let commit = &bead.verified;
            if !is_commit_id(commit) || !self.repo.has_commit(commit).await? {
                let detail = format!(
                    "the repository does not have the verified commit {commit} of the bead {}",
                    bead.bead
                );
                holds.push(self.hold(HoldKind::MissingCommit, bead, detail));
            }
        }
        Ok(holds)
    }

    /// The beads whose session branch is not at the verified commit, or does
    /// not have the integrated commit any more.
    async fn moved(&self) -> Result<Vec<Hold>> {
        let mut holds = Vec::new();
        for bead in &self.record.beads {
            let (id, branch, verified) = (&bead.bead, &bead.branch, &bead.verified);
            let detail = match self.heads.get(branch) {
                Some(head) if head == verified => None,
                Some(head) => Some(format!(
                    "the session branch {branch} of the bead {id} is at the commit {head}, not \
                     at the verified commit {verified}. Verify the bead again"
                )),
                None => Some(format!(
                    "the session branch {branch} of the bead {id} does not exist"
                )),
            };
            holds.extend(detail.map(|detail| self.hold(HoldKind::BranchMoved, bead, detail)));
            // The proposal would keep the work that the new history removed.
            if let Some(old) = &bead.integrated
                && !self.repo.is_ancestor(old, verified).await?
            {
                let detail = format!(
                    "the verified commit {verified} of the bead {id} does not contain the commit \
                     {old}, which the proposal has. A fix must be a new commit after it"
                );
                holds.push(self.hold(HoldKind::BranchMoved, bead, detail));
            }
        }
        Ok(holds)
    }

    /// Writes the commits of each bead to `beads`, the oldest first. A commit
    /// counts for the first bead whose session made it for sure
    /// ([`crate::promoter`]). The other commits give a hold.
    async fn own_commits(&self, beads: &mut [ProposalBead]) -> Result<Vec<Hold>> {
        let base = self.record.base.commit.as_str();
        // An earlier step examined these commits. Those without a bead are
        // the merges of `bdm`.
        let inside: HashSet<String> = match &self.record.head {
            Some(head) => self.repo.range(base, head).await?.into_iter().collect(),
            None => HashSet::new(),
        };
        let mut owners: HashMap<String, usize> = HashMap::new();
        for (index, bead) in beads.iter_mut().enumerate() {
            let commits = std::mem::take(&mut bead.commits);
            owners.extend(commits.into_iter().map(|commit| (commit, index)));
        }
        for (index, bead) in beads.iter().enumerate() {
            for session in self.sessions.iter().filter(|s| s.owner.bead == bead.bead) {
                let tip = if session.branch == bead.branch {
                    Some(&bead.verified)
                } else {
                    self.heads.get(&session.branch)
                };
                let Some(tip) = tip else { continue };
                for commit in sure(self.repo, session, base, tip).await? {
                    if !inside.contains(&commit) {
                        owners.entry(commit).or_insert(index);
                    }
                }
            }
        }
        let recorded = |branch: &str| self.sessions.iter().any(|s| s.branch == branch);
        let doubts = without_record(self.repo, self.heads, recorded, base).await?;

        let mut holds = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for index in 0..beads.len() {
            let mut unknown = Vec::new();
            for commit in self.repo.range(base, &beads[index].verified).await? {
                if !seen.insert(commit.clone()) {
                    continue;
                }
                let trusted = inside.contains(&commit);
                match owners.get(&commit) {
                    Some(owner) if trusted || !doubts.contains_key(&commit) => {
                        beads[*owner].commits.push(commit);
                    }
                    None if trusted => {}
                    _ => unknown.push(commit),
                }
            }
            let Some(first) = unknown.first() else {
                continue;
            };
            let bead = &beads[index];
            let mut detail = format!(
                "bdm cannot prove that a bead of the scope made these commits on the branch {} \
                 of the bead {}: {}",
                bead.branch,
                bead.bead,
                listed(&unknown, |commit| commit.clone())
            );
            if let Some(branch) = unknown.iter().find_map(|commit| doubts.get(commit)) {
                detail.push_str(&format!(
                    ". The branch {branch} has no session record and contains them too"
                ));
            }
            holds.push(Hold {
                commit: Some(first.clone()),
                ..self.hold(HoldKind::UnknownCommit, bead, detail)
            });
        }
        Ok(holds)
    }

    /// The hold for the files of `touched` that the expected paths of the
    /// bead do not permit. A change that a later commit of the bead takes
    /// back does not count, so a fix can remove the hold. A session without
    /// expected paths gives no hold (ARCHITECTURE 8.26).
    async fn unexpected(
        &self,
        bead: &ProposalBead,
        touched: &BTreeSet<String>,
    ) -> Result<Option<Hold>> {
        let session = self.input.sessions.iter().find(|session| {
            session.bead_id == bead.bead && Some(&session.name) == bead.session.as_ref()
        });
        let Some(paths) = session.and_then(|session| session.paths.as_ref()) else {
            return Ok(None);
        };
        let permitted = Permitted {
            expected: &paths.expected,
            always: self.input.always_permitted,
        };
        let mut outside: BTreeSet<&String> = touched
            .iter()
            .filter(|path| !permitted.covers(path))
            .collect();
        if outside.is_empty() {
            return Ok(None);
        }
        // The commits where the work of the bead starts.
        let mut changed = BTreeSet::new();
        for start in self.repo.parents_outside(&bead.commits).await? {
            changed.extend(self.repo.different_files(&start, &bead.verified).await?);
        }
        outside.retain(|path| changed.contains(*path));
        let outside: Vec<String> = outside.into_iter().cloned().collect();
        let PathState::Outside(files) = paths.state(&outside) else {
            return Ok(None);
        };
        let detail = format!(
            "the bead {} changes files outside its expected paths: {}",
            bead.bead,
            listed(&files, |file| shown(file))
        );
        Ok(Some(Hold {
            files,
            ..self.hold(HoldKind::UnexpectedFile, bead, detail)
        }))
    }

    /// Merges the verified commits in the order of the beads and gives the
    /// new head. The first conflict stops the merges.
    async fn merge(
        &self,
        touched: &BTreeMap<&str, BTreeSet<String>>,
    ) -> Result<std::result::Result<String, Hold>> {
        let record = self.record;
        let programs = self.repo.programs().await?;
        let mut head = record.head.as_ref().unwrap_or(&record.base.commit).clone();
        let mut inside: BTreeSet<&str> = record
            .beads
            .iter()
            .filter(|bead| bead.integrated.is_some())
            .map(|bead| bead.bead.as_str())
            .collect();
        for bead in &record.beads {
            let (id, commit) = (bead.bead.as_str(), &bead.verified);
            if self.repo.is_ancestor(commit, &head).await? {
                // The head has the work already.
            } else if self.repo.is_ancestor(&head, commit).await? {
                head.clone_from(commit);
            } else {
                let merged = self.repo.merge_files(&head, commit, &programs).await?;
                let files = match merged {
                    Merged::Tree(tree) => {
                        let message = format!("Merge the bead {id} into {}", record.branch);
                        head = self
                            .repo
                            .commit_merge(&tree, &head, commit, &message)
                            .await?;
                        inside.insert(id);
                        continue;
                    }
                    Merged::Conflict(files) => files,
                };
                let others = inside.iter().filter(|other| {
                    let has = |files: &BTreeSet<String>, file| files.contains(file);
                    **other != id
                        && touched
                            .get(**other)
                            .is_some_and(|theirs| files.iter().any(|file| has(theirs, file)))
                });
                let others: Vec<String> = others.map(|other| (*other).to_owned()).collect();
                let with = if !others.is_empty() {
                    format!("the work of {}", others.join(", "))
                } else if inside.is_empty() {
                    format!("the base branch {}", record.base.branch)
                } else {
                    // For example, a rename gives another file name.
                    format!(
                        "the base branch {} and the beads before it",
                        record.base.branch
                    )
                };
                let detail = format!(
                    "the bead {id} does not merge with {with}. The files: {}",
                    listed(&files, |file| shown(file))
                );
                let mut hold = self.hold(HoldKind::Conflict, bead, detail);
                hold.beads.extend(others);
                hold.files = files;
                return Ok(Err(hold));
            }
            inside.insert(id);
        }
        Ok(Ok(head))
    }
}

/// The first items of a list as text, with the number of the others.
fn listed(items: &[String], text: impl Fn(&String) -> String) -> String {
    let first: Vec<String> = items.iter().take(NAMED_MAX).map(text).collect();
    let more = items.len().saturating_sub(NAMED_MAX);
    match (first.is_empty(), more) {
        (true, _) => "not known".to_owned(),
        (_, 0) => first.join(", "),
        _ => format!("{} and {more} more", first.join(", ")),
    }
}

#[cfg(test)]
mod tests;
