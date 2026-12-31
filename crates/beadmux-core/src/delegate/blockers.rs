//! The check of the blockers of a bead before the claim: does the worker get
//! the work of each blocker?
//!
//! A worker starts at its base, or at the verified commit of a blocker
//! ([`super::start_point`]). When the base has the work of one blocker, and the
//! verified commit of another is not in the base, the worker would start at
//! that commit. [`check_blockers`] holds the bead when this commit does not
//! have the work of the first blocker, or when the verified commits are on
//! separate branches. `bdm` does not merge: the operator merges into the base,
//! or releases a blocker.
//!
//! A base that only got other commits holds nothing: the check looks for the
//! work of the blockers. It holds only with a proof. Without one, the bead
//! starts with a warning.

use std::ffi::OsString;
use std::path::Path;

use super::select::{
    BlockerCheck, DependentBead, HoldReason, HostMerge, ManualBlocker, OpenBlocker, Prerequisite,
    SeparateWork, VerifiedBlocker,
};
use super::start_point::{
    Base, HostMerges, StartPointError, all_unknown, base_of, branch_head, has_commit, host_reason,
    is_ancestor, unmerged_branches,
};
use crate::error::CoreError;
use crate::worktree::{STATE_TIMEOUT, is_commit_id, present_heads, run_git};

/// Examines the blockers of `bead` before its claim. `base_branch` is the base
/// branch of its worker. For a verified blocker, `host` gets a question only
/// when git alone gives a hold. An error of git holds, because the worker could
/// not start.
pub async fn check_blockers(
    project_root: &Path,
    bead: &DependentBead,
    base_branch: Option<&str>,
    host: &impl HostMerges,
) -> BlockerCheck {
    let by = unmerged_branches(project_root, &bead.manual, base_branch, host).await;
    if !by.is_empty() {
        return BlockerCheck::Hold(HoldReason::Unmerged { by });
    }
    let all = BlockerCheck::Start {
        after: bead.manual.after.clone(),
        warning: None,
    };
    if bead.verified.is_empty() {
        return all;
    }
    for blocker in &bead.verified {
        // The start point has its own answer for these.
        if !is_commit_id(&blocker.commit) || !has_commit(project_root, &blocker.commit).await {
            return all;
        }
    }
    let base = match base_of(project_root, base_branch).await {
        Ok(base) => base,
        Err(error) => return unknown_blockers(bead, &error.to_string()),
    };
    let check = Check {
        project_root,
        bead,
        base,
        host,
    };
    match check.run().await {
        Ok(check) => check,
        Err(error) => unknown_blockers(bead, &error.to_string()),
    }
}

/// The check when `bdm` cannot examine the blockers of `bead` for `reason`.
pub fn unknown_blockers(bead: &DependentBead, reason: &str) -> BlockerCheck {
    let by = all_unknown(&bead.manual, reason);
    BlockerCheck::Hold(if by.is_empty() {
        HoldReason::Separate(SeparateWork::Unknown {
            blockers: bead.verified.iter().map(|b| b.bead.clone()).collect(),
            reason: reason.to_owned(),
        })
    } else {
        HoldReason::Unmerged { by }
    })
}

/// A verified blocker whose work the base has.
struct Merged<'a> {
    blocker: &'a VerifiedBlocker,
    /// The merge commits of its pull request in the base. Empty: the base has
    /// the verified commit.
    merges: Vec<String>,
}

/// Is the work of a blocker in a commit?
enum Work {
    Present,
    Missing,
    /// `bdm` cannot know it. The text gives the reason.
    Unknown(String),
}

/// The start of the worker, or the reason to hold the bead.
type Decision = Result<BlockerCheck, SeparateWork>;

struct Check<'a, H> {
    project_root: &'a Path,
    bead: &'a DependentBead,
    base: Base,
    host: &'a H,
}

impl<'a, H: HostMerges> Check<'a, H> {
    async fn run(&self) -> Result<BlockerCheck, StartPointError> {
        let mut merged: Vec<Merged<'a>> = Vec::new();
        let mut open: Vec<OpenBlocker> = Vec::new();
        for blocker in &self.bead.verified {
            if self.has(&self.base.revision, &blocker.commit).await? {
                merged.push(Merged {
                    blocker,
                    merges: Vec::new(),
                });
            } else {
                open.push(OpenBlocker {
                    bead: blocker.bead.clone(),
                    branch: blocker.branch.clone(),
                    commit: blocker.commit.clone(),
                    host: HostMerge::NotMerged,
                });
            }
        }
        if let Ok(start) = self.decide(&merged, &open).await? {
            return Ok(start);
        }
        // git does not see a squash merge.
        let mut open = self.ask_host(&mut merged, open).await?;
        let mut decision = self.decide(&merged, &open).await?;
        if decision.is_err() && open.iter().any(|open| self.is_released(&open.bead)) {
            open.retain(|open| !self.is_released(&open.bead));
            decision = self.decide(&merged, &open).await?;
        }
        Ok(decision.unwrap_or_else(|hold| BlockerCheck::Hold(HoldReason::Separate(hold))))
    }

    /// The decision when the base has the work of `merged`, and does not have
    /// the commits of `open`.
    async fn decide(
        &self,
        merged: &[Merged<'a>],
        open: &[OpenBlocker],
    ) -> Result<Decision, StartPointError> {
        let tips = self.tips(open).await?;
        let mut missing: Vec<String> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        // Without an open blocker, the worker starts at the base.
        if let [top] = tips.as_slice() {
            for merged in merged.iter().filter(|merged| !merged.blocker.released) {
                if !self.has_merged(&top.commit, merged).await? {
                    missing.push(merged.blocker.bead.clone());
                }
            }
            for blocker in &self.bead.manual.blockers {
                match self.manual_work(&top.commit, blocker).await? {
                    Work::Present => {}
                    Work::Missing => missing.push(blocker.bead.clone()),
                    Work::Unknown(reason) => warnings.push(format!(
                        "bdm cannot know if the worker has the work of the manual blocker {}: \
                         {reason}. The worker starts at the verified commit of the blocker {}, \
                         not at {}",
                        blocker.bead, top.bead, self.base.text
                    )),
                }
            }
        }
        if tips.len() > 1 || !missing.is_empty() {
            return Ok(Err(SeparateWork::Blockers {
                base: self.base.text.clone(),
                missing,
                open: tips.into_iter().cloned().collect(),
            }));
        }
        // The start point sees only commits. Thus it does not get a blocker
        // that came into the base with a squash merge, or that is released.
        let is_start = |blocker: &&Prerequisite| {
            let is_in_base = |m: &Merged<'_>| m.merges.is_empty() && m.blocker.bead == blocker.bead;
            open.iter().any(|open| open.bead == blocker.bead) || merged.iter().any(is_in_base)
        };
        let after = self.bead.manual.after.iter();
        Ok(Ok(BlockerCheck::Start {
            after: after.filter(is_start).cloned().collect(),
            warning: (!warnings.is_empty()).then(|| warnings.join(". ")),
        }))
    }

    /// The blockers of `open` whose commit is not in the commit of another one.
    async fn tips<'b>(
        &self,
        open: &'b [OpenBlocker],
    ) -> Result<Vec<&'b OpenBlocker>, StartPointError> {
        let mut tips = Vec::new();
        for (index, blocker) in open.iter().enumerate() {
            let mut is_tip = true;
            for (other_index, other) in open.iter().enumerate() {
                // The first of two equal commits is the tip.
                let is_below = if other.commit == blocker.commit {
                    other_index < index
                } else {
                    self.has(&other.commit, &blocker.commit).await?
                };
                if is_below {
                    is_tip = false;
                    break;
                }
            }
            if is_tip {
                tips.push(blocker);
            }
        }
        Ok(tips)
    }

    /// Asks the git host for the merge of each blocker of `open`. Moves the
    /// blockers whose merge is in the base to `merged`, and returns the others.
    async fn ask_host(
        &self,
        merged: &mut Vec<Merged<'a>>,
        mut open: Vec<OpenBlocker>,
    ) -> Result<Vec<OpenBlocker>, StartPointError> {
        let mut squashed: Vec<(String, Vec<String>)> = Vec::new();
        for blocker in &mut open {
            let answer = self.host.merge_commits(&blocker.branch, &blocker.commit);
            blocker.host = match answer.await {
                Ok(merges) if merges.is_empty() => HostMerge::NotMerged,
                Ok(merges) => {
                    let in_base = self.in_base(&merges).await?;
                    if !in_base.is_empty() {
                        squashed.push((blocker.commit.clone(), in_base));
                    }
                    HostMerge::NotInBase
                }
                Err(reason) => HostMerge::Unknown(host_reason(&reason)),
            };
        }
        let mut not_merged = Vec::new();
        for blocker in open {
            // A squash merge also has the work of the commits below the head.
            let mut merges = None;
            for (commit, found) in &squashed {
                if self.has(commit, &blocker.commit).await? {
                    merges = Some(found.clone());
                    break;
                }
            }
            let known = self.bead.verified.iter().find(|b| b.bead == blocker.bead);
            match (merges, known) {
                (Some(merges), Some(blocker)) => merged.push(Merged { blocker, merges }),
                _ => not_merged.push(blocker),
            }
        }
        Ok(not_merged)
    }

    async fn has_merged(&self, top: &str, merged: &Merged<'_>) -> Result<bool, StartPointError> {
        Ok(self.has(top, &merged.blocker.commit).await?
            || self.has_any(top, &merged.merges).await?)
    }

    /// Is the work of the manual `blocker` in the commit `top`? The caller knows
    /// that its branch does not hold the bead ([`unmerged_branches`]).
    async fn manual_work(
        &self,
        top: &str,
        blocker: &ManualBlocker,
    ) -> Result<Work, StartPointError> {
        let branch = &blocker.branch;
        let Some(head) = branch_head(self.project_root, branch).await? else {
            let reason = format!("the repository has no branch {branch}");
            return Ok(Work::Unknown(reason));
        };
        if blocker.released.as_deref() == Some(head.as_str()) || self.has(top, &head).await? {
            return Ok(Work::Present);
        }
        for verified in &self.bead.verified {
            // The check of the verified blocker decides.
            if self.has(&verified.commit, &head).await? {
                return Ok(Work::Present);
            }
        }
        if self.has(&self.base.revision, &head).await? {
            return Ok(match self.bead.starts.get(&blocker.bead) {
                Some(start) if *start == head => Work::Present,
                Some(_) => Work::Missing,
                // A fast-forward and a branch without own commits look the
                // same.
                None if self.is_on_main_line(&head).await? => Work::Unknown(format!(
                    "the run did not make the branch {branch}, and its head can be a commit of \
                     the base"
                )),
                None => Work::Missing,
            });
        }
        Ok(match self.host.merge_commits(branch, &head).await {
            Ok(merges) if self.has_any(top, &merges).await? => Work::Present,
            Ok(merges) if self.in_base(&merges).await?.is_empty() => {
                Work::Unknown(format!("the branch {branch} changed during the check"))
            }
            Ok(_) => Work::Missing,
            Err(reason) => Work::Unknown(format!("bdm cannot ask gh: {}", host_reason(&reason))),
        })
    }

    /// True when the operator released the verified blocker `bead`.
    fn is_released(&self, bead: &str) -> bool {
        let mut verified = self.bead.verified.iter();
        verified.any(|blocker| blocker.bead == bead && blocker.released)
    }

    /// True when `commit` is `revision` or one of its ancestors.
    async fn has(&self, revision: &str, commit: &str) -> Result<bool, StartPointError> {
        Ok(is_ancestor(self.project_root, commit, revision).await?)
    }

    /// The commits of `merges` that the base has. The local repository
    /// possibly does not have a merge commit.
    async fn in_base(&self, merges: &[String]) -> Result<Vec<String>, StartPointError> {
        let mut found = Vec::new();
        for merge in present_heads(self.project_root, merges).await? {
            if self.has(&self.base.revision, &merge).await? {
                found.push(merge);
            }
        }
        Ok(found)
    }

    /// True when `revision` has a commit of `merges`.
    async fn has_any(&self, revision: &str, merges: &[String]) -> Result<bool, StartPointError> {
        for merge in present_heads(self.project_root, merges).await? {
            if self.has(revision, &merge).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// True when the first-parent line of the base has `commit`: no merge
    /// commit brought it into the base.
    async fn is_on_main_line(&self, commit: &str) -> Result<bool, CoreError> {
        let args: Vec<OsString> = vec![
            "rev-list".into(),
            "--first-parent".into(),
            self.base.revision.clone().into(),
            format!("^{commit}^@").into(),
            "--".into(),
        ];
        let stdout = run_git(self.project_root, &args, STATE_TIMEOUT).await?;
        Ok(stdout.lines().any(|line| line == commit))
    }
}
