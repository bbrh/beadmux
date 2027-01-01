//! The dispatch selection of an implement run: the beads that the run can
//! start a worker on now, and the reason for each other bead.
//!
//! The rules, in this order. The first rule that holds a bead gives its
//! reason ([`HoldReason`]):
//!
//! 1. The run touched the bead before: a bead that is verified, runs, is
//!    escalated, is manual, or failed with a worker session does not start
//!    again. A bead whose launch failed can start again.
//! 2. The bead is an epic or is closed.
//! 3. The bead has an assignee or a status that is not `open`: somebody
//!    owns it.
//! 4. An agent session runs on the bead.
//! 5. A blocker of the bead is not closed.
//! 6. The run worked on a blocker, and the blocker is not verified. A worker
//!    closes its bead itself, so a closed blocker is not sufficient.
//! 7. The operator took a blocker over, and its branch has commits that the
//!    worker would not get ([`UnmergedBranch`]). Or no start commit has the work
//!    of all blockers ([`SeparateWork`]). The operator can release a blocker.
//! 8. `bd ready` does not list the bead. `bd` decides the readiness.
//! 9. The bead had all attempts of the run.
//! 10. The session branch of the bead exists and has work, or the start cannot
//!     use it. The operator decides what to do with it.
//! 11. The run is a plan run, is paused or is ended.
//! 12. A bead that runs, or a bead that starts before it, has the same
//!     `area:` label. Beads with a shared area change the same files, so
//!     they do not run at the same time.
//! 13. All worker slots are in use.
//! 14. In a routed run, the bead has no classification that the run knows, or
//!     no approved profile qualifies ([`super::route`]). Such a bead uses no
//!     slot and no area, so another bead can start in its place.
//!
//! The beads start in the order of their priority, then of their id. The
//! functions of this module do no I/O.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use beadmux_beads::{Bead, BeadStatus, DepKind};

use super::route::{Classification, hold_text};
use super::run::{BeadEntry, BeadState, RunMode, RunRecord, RunScope, RunState};
use super::text::printable;
use crate::engine::Stop;
use crate::routing::{Advice, Outcome, Recommendation};
use crate::worktree::default_branch;

/// The start of a label that names an area of the project, for example
/// `area:cli`. Two beads with the same area do not run at the same time.
pub const AREA_PREFIX: &str = "area:";

/// The type of an epic in `bd`.
const EPIC_TYPE: &str = "epic";

/// The inputs of [`select`].
#[derive(Debug, Clone, Copy)]
pub struct SelectInput<'a> {
    /// The run.
    pub run: &'a RunRecord,
    /// All beads of the workspace, closed beads included (`bd list`).
    pub beads: &'a [Bead],
    /// The ids of the beads that `bd ready` gives.
    pub ready: &'a BTreeSet<String>,
    /// The beads with a live agent session: the bead id and the name of one
    /// such session.
    pub live: &'a BTreeMap<String, String>,
    /// The beads that the caller asks for. Empty: all beads of the scope.
    pub wanted: &'a [String],
    /// The results of the check of the blockers, by bead id.
    /// [`dependent_beads`] gives the beads to examine.
    pub checks: &'a BTreeMap<String, BlockerCheck>,
    /// The reasons of the old session branches that hold their bead, by bead id
    /// ([`super::start_point::check_old_branch`]). [`free_beads`] gives the
    /// beads to examine.
    pub old_branches: &'a BTreeMap<String, String>,
}

/// A bead whose blockers need a check of the repository before the claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependentBead {
    /// Its manual blockers, and all its verified blockers with a commit. The
    /// list of the manual blockers can be empty.
    pub manual: ManualBlockers,
    /// The verified blockers with the facts for the check.
    pub verified: Vec<VerifiedBlocker>,
    /// The start commits of the branches of the manual blockers, by bead id: a
    /// branch at this commit has no work. A branch that the run did not make
    /// is not in the map.
    pub starts: BTreeMap<String, String>,
}

/// A verified blocker for the check before the claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBlocker {
    /// The id of the blocker.
    pub bead: String,
    /// The commit of the blocker at its verify.
    pub commit: String,
    /// Its session branch.
    pub branch: String,
    /// The operator released this commit ([`super::run::BranchRelease`]).
    pub released: bool,
}

/// The result of the check of the blockers of one bead
/// ([`super::blockers::check_blockers`]).
#[derive(Debug, Clone, PartialEq)]
pub enum BlockerCheck {
    /// The blockers do not hold the bead.
    Start {
        /// The verified blockers for the start point. The list does not have a
        /// blocker whose work came into the base with a squash merge, or a
        /// released blocker whose work the worker does not get.
        after: Vec<Prerequisite>,
        /// What `bdm` cannot know about the work in the start commit.
        warning: Option<String>,
    },
    /// The bead must wait.
    Hold(HoldReason),
}

/// Why no start commit has the work of all blockers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeparateWork {
    /// The operator must merge a branch into the base.
    Blockers {
        /// The base as a text, for example `the base branch main`.
        base: String,
        /// The blockers whose work the base has, and the verified commit of
        /// `open` does not have. Empty: the blockers of `open` are on separate
        /// branches.
        missing: Vec<String>,
        /// The blockers that the operator must merge into the base.
        open: Vec<OpenBlocker>,
    },
    /// `bdm` cannot examine the blockers.
    Unknown {
        /// The ids of the blockers.
        blockers: Vec<String>,
        /// The reason.
        reason: String,
    },
}

/// A verified blocker whose commit is not in the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBlocker {
    /// The id of the blocker.
    pub bead: String,
    /// Its session branch.
    pub branch: String,
    /// Its verified commit.
    pub commit: String,
    /// What the git host knows about the commit.
    pub host: HostMerge,
}

impl fmt::Display for SeparateWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (base, missing, open) = match self {
            Self::Blockers {
                base,
                missing,
                open,
            } => (base, missing, open),
            Self::Unknown { blockers, reason } => {
                return write!(
                    f,
                    "bdm cannot compare the work of the blockers {}: {reason}. The operator \
                     corrects this",
                    blockers.join(", ")
                );
            }
        };
        let release = |beads: &[String], word: &str| {
            let commands = beads.iter().map(|b| format!("`bdm delegate release {b}`"));
            commands.collect::<Vec<_>>().join(word)
        };
        let beads: Vec<String> = open.iter().map(|open| open.bead.clone()).collect();
        let branches = open.iter().map(|open| {
            let commit = open.commit.get(..12).unwrap_or(&open.commit);
            format!("{} (commit {commit})", open.branch)
        });
        let branches = branches.collect::<Vec<_>>().join(", ");
        if missing.is_empty() {
            write!(
                f,
                "the blockers {} are on separate branches. The operator merges these branches \
                 into {base}: {branches}. Or the operator starts the bead without the work of a \
                 blocker with {}",
                beads.join(", "),
                release(&beads, " or ")
            )?;
        } else {
            let without = missing.join(", ");
            write!(
                f,
                "{base} has the work of {without}, but the verified commit of the blocker {} does \
                 not. The operator merges the branch {branches} into {base}, or starts the bead \
                 without the work of {without} with {}",
                beads.join(", "),
                release(missing, " and ")
            )?;
        }
        for open in open.iter().filter(|o| o.host == HostMerge::NotInBase) {
            write!(
                f,
                ". The pull request of {} is merged on the git host, but the local repository \
                 does not have the merge there. The operator updates {base}, for example with \
                 `git pull`",
                open.branch
            )?;
        }
        let error = open.iter().find_map(|open| match &open.host {
            HostMerge::Unknown(reason) => Some(reason),
            HostMerge::NotMerged | HostMerge::NotInBase => None,
        });
        match error {
            Some(reason) => write!(f, ". bdm cannot ask gh for a merge: {reason}"),
            None => Ok(()),
        }
    }
}

/// A bead with closed blockers that the operator took over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualBlockers {
    /// The id of the bead that depends on the blockers.
    pub bead: String,
    /// The manual blockers.
    pub blockers: Vec<ManualBlocker>,
    /// The verified blockers of the bead with a commit.
    pub after: Vec<Prerequisite>,
}

/// A blocker that the operator took over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualBlocker {
    /// The id of the blocker.
    pub bead: String,
    /// Its session branch. The repository possibly does not have it.
    pub branch: String,
    /// The head of the branch that the operator released
    /// ([`super::run::BranchRelease`]).
    pub released: Option<String>,
}

/// The branch of a manual blocker with work that the worker of a dependent
/// bead would not get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmergedBranch {
    /// The manual blocker.
    pub blocker: ManualBlocker,
    /// What is not in the base.
    pub work: UnmergedWork,
}

/// What the git host knows about the head of a branch whose commits are not in
/// the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostMerge {
    /// No merged pull request has this head.
    NotMerged,
    /// A pull request with this head is merged, but the base does not have the
    /// merge. The worker would start without the commits.
    NotInBase,
    /// `bdm` cannot ask the git host. The text gives the reason.
    Unknown(String),
}

/// The work on the branch of a manual blocker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnmergedWork {
    /// Commits that are not in the base.
    Commits {
        /// The number of commits.
        count: u32,
        /// The base as a text, for example `the base branch main`.
        base: String,
        /// What the git host knows about the branch head.
        host: HostMerge,
    },
    /// `bdm` cannot compare the branch with the base. The text gives the
    /// reason.
    Unknown(String),
}

impl fmt::Display for UnmergedBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ManualBlocker { bead, branch, .. } = &self.blocker;
        let release = format!("`bdm delegate release {bead}`");
        let (count, base, host) = match &self.work {
            UnmergedWork::Commits { count, base, host } => (count, base, host),
            UnmergedWork::Unknown(reason) => {
                return write!(
                    f,
                    "bdm cannot compare the branch {branch} of the manual blocker {bead} with the \
                     base: {reason}. The operator corrects this, or releases the branch with \
                     {release}"
                );
            }
        };
        let commits = match count {
            1 => "1 commit that is".to_owned(),
            count => format!("{count} commits that are"),
        };
        write!(
            f,
            "the branch {branch} of the manual blocker {bead} has {commits} not in {base}. "
        )?;
        if *host == HostMerge::NotInBase {
            return write!(
                f,
                "Its pull request is merged on the git host, but the local repository does not \
                 have the merge there. The operator updates {base}, for example with `git pull`, \
                 or releases the branch with {release}"
            );
        }
        write!(
            f,
            "The operator integrates the branch, or releases it with {release}"
        )?;
        if let HostMerge::Unknown(reason) = host {
            write!(f, ". bdm cannot ask gh for a merge: {reason}")?;
        }
        Ok(())
    }
}

/// A blocker of a bead that the run verified. The worker of the bead needs
/// its commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prerequisite {
    /// The id of the blocker.
    pub bead: String,
    /// The commit of the blocker at its verify.
    pub commit: String,
}

/// A bead that the run can start a worker on now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// The bead id.
    pub bead: String,
    /// The title of the bead.
    pub title: String,
    /// The number of this attempt, from 1.
    pub attempt: u8,
    /// The verified blockers for the start point ([`BlockerCheck::Start`]).
    pub after: Vec<Prerequisite>,
    /// What `bdm` cannot know about the work in the start commit.
    pub warning: Option<String>,
}

/// A bead that the run does not start now.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    /// The bead id.
    pub bead: String,
    /// The title of the bead. Empty for an id that `bd` does not know.
    pub title: String,
    /// Why the bead does not start.
    pub reason: HoldReason,
}

/// Why a bead does not start.
#[derive(Debug, Clone, PartialEq)]
pub enum HoldReason {
    /// `bd` has no bead with this id.
    UnknownBead,
    /// The operator did not approve the bead for this run.
    OutOfScope,
    /// The run verified the bead.
    Verified,
    /// A worker of the run works on the bead, or its result waits for the
    /// verify.
    Running {
        /// The worker session.
        session: Option<String>,
    },
    /// The last attempt failed. The worker session exists, so the next step
    /// is a retry or the operator.
    Failed,
    /// The bead needs the operator.
    Escalated,
    /// The operator took the bead over.
    Manual,
    /// The bead is an epic.
    Epic,
    /// The bead is closed, and the run did not work on it.
    Closed,
    /// The bead has an assignee.
    Owned {
        /// The assignee.
        assignee: String,
    },
    /// The bead has a status other than `open`.
    NotOpen {
        /// The status.
        status: BeadStatus,
    },
    /// An agent session runs on the bead.
    LiveSession {
        /// The session name.
        session: String,
    },
    /// Some blockers are not closed.
    Blocked {
        /// The ids of these blockers.
        by: Vec<String>,
    },
    /// The run worked on some blockers and did not verify them.
    Unverified {
        /// The ids of these blockers.
        by: Vec<String>,
    },
    /// The operator took some blockers over, and the worker would not get the
    /// commits of their branches.
    Unmerged {
        /// The branches of these blockers.
        by: Vec<UnmergedBranch>,
    },
    /// No start commit has the work of all blockers.
    Separate(SeparateWork),
    /// An old session branch of the bead has work, or the start cannot use it.
    /// The text gives the reason and the way out.
    OldBranch(String),
    /// `bd ready` does not list the bead.
    NotReady,
    /// The bead had all attempts of the run.
    AttemptsSpent {
        /// The number of attempts.
        attempts: u8,
    },
    /// The run is a plan run.
    PlanMode,
    /// The run is a deliver run, and a deliver run starts no bead.
    DeliverMode,
    /// The operator paused the run.
    RunPaused,
    /// The run is ended.
    RunEnded,
    /// Another bead works in the same area.
    Overlap {
        /// The id of the other bead.
        with: String,
        /// The area, without [`AREA_PREFIX`].
        area: String,
    },
    /// All worker slots are in use.
    NoSlot {
        /// The limit of the run.
        max_workers: u8,
    },
    /// Routed run: the dispatch gave no classification of the bead.
    NotClassified {
        /// The types of the approved policy.
        types: Vec<String>,
    },
    /// Routed run: the approved policy has no list for the classification.
    UnknownTask {
        /// The classification of the coordinator.
        given: Classification,
        /// The types of the approved policy.
        types: Vec<String>,
    },
    /// Routed run: no approved profile qualifies now.
    Capacity(Box<Recommendation>),
}

impl HoldReason {
    /// The short name in the JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::UnknownBead => "unknown_bead",
            Self::OutOfScope => "out_of_scope",
            Self::Verified => "verified",
            Self::Running { .. } => "running",
            Self::Failed => "failed",
            Self::Escalated => "escalated",
            Self::Manual => "manual",
            Self::Epic => "epic",
            Self::Closed => "closed",
            Self::Owned { .. } => "owned",
            Self::NotOpen { .. } => "not_open",
            Self::LiveSession { .. } => "live_session",
            Self::Blocked { .. } => "blocked",
            Self::Unverified { .. } => "unverified",
            Self::Unmerged { .. } => "unmerged",
            Self::Separate(_) => "separate_blockers",
            Self::OldBranch(_) => "old_branch",
            Self::NotReady => "not_ready",
            Self::AttemptsSpent { .. } => "attempts_spent",
            Self::PlanMode => "plan_mode",
            Self::DeliverMode => "deliver_mode",
            Self::RunPaused => "run_paused",
            Self::RunEnded => "run_ended",
            Self::Overlap { .. } => "overlap",
            Self::NoSlot { .. } => "no_slot",
            Self::NotClassified { .. } => "not_classified",
            Self::UnknownTask { .. } => "unknown_task",
            Self::Capacity(_) => "capacity",
        }
    }

    /// Returns true when only the operator can move the bead on.
    pub fn needs_operator(&self) -> bool {
        match self {
            Self::Failed
            | Self::Escalated
            | Self::Unmerged { .. }
            | Self::Separate(_)
            | Self::OldBranch(_)
            | Self::AttemptsSpent { .. } => true,
            // Without a wait that helps.
            Self::Capacity(answer) => matches!(
                &answer.outcome,
                Outcome::Hold { reason, .. } if reason.advice() != Advice::WaitOrChoose
            ),
            _ => false,
        }
    }
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBead => write!(f, "bd has no bead with this id"),
            Self::OutOfScope => write!(f, "the bead is not in the scope of the run"),
            Self::Verified => write!(f, "the run verified the bead"),
            Self::Running {
                session: Some(session),
            } => write!(f, "the worker session {session} has the bead"),
            Self::Running { session: None } => write!(f, "a worker of the run has the bead"),
            Self::Failed => write!(f, "the last attempt failed"),
            Self::Escalated => write!(f, "the bead needs the operator"),
            Self::Manual => write!(f, "the operator took the bead over"),
            Self::Epic => write!(f, "the bead is an epic"),
            Self::Closed => write!(f, "the bead is closed"),
            Self::Owned { assignee } => write!(f, "the bead has the assignee {assignee}"),
            Self::NotOpen { status } => write!(f, "the bead has the status {}", status.as_str()),
            Self::LiveSession { session } => {
                write!(f, "the agent session {session} runs on the bead")
            }
            Self::Blocked { by } => write!(f, "these blockers are not closed: {}", by.join(", ")),
            Self::Unverified { by } => {
                write!(
                    f,
                    "the run did not verify these blockers: {}",
                    by.join(", ")
                )
            }
            Self::Unmerged { by } => {
                let texts: Vec<String> = by.iter().map(ToString::to_string).collect();
                f.write_str(&texts.join("; "))
            }
            Self::Separate(work) => work.fmt(f),
            Self::OldBranch(reason) => f.write_str(reason),
            Self::NotReady => write!(f, "bd does not list the bead as ready"),
            Self::AttemptsSpent { attempts: 1 } => {
                write!(f, "the bead had the only attempt of the run")
            }
            Self::AttemptsSpent { attempts } => {
                write!(f, "the bead had all {attempts} attempts of the run")
            }
            Self::PlanMode => write!(f, "a plan run starts no worker"),
            Self::DeliverMode => write!(f, "a deliver run starts no work on a bead"),
            Self::RunPaused => write!(f, "the run is paused"),
            Self::RunEnded => write!(f, "the run is ended"),
            Self::Overlap { with, area } => {
                write!(f, "the bead {with} works in the same area ({area})")
            }
            Self::NoSlot { max_workers: 1 } => write!(f, "the only worker slot is in use"),
            Self::NoSlot { max_workers } => {
                write!(f, "all {max_workers} worker slots are in use")
            }
            Self::NotClassified { types } => write!(
                f,
                "the bead has no classification. Give it with `--task \
                 <bead>=<type>:<complexity>`. The types are {}, and the complexity is routine or \
                 complex",
                types.join(", ")
            ),
            Self::UnknownTask { given, types } => write!(
                f,
                "the approved policy of the run has no list for the type \"{}\" with the complexity \
                 \"{}\". The types are {}, and the complexity is routine or complex",
                printable(&given.kind),
                printable(&given.complexity),
                types.join(", ")
            ),
            Self::Capacity(answer) => f.write_str(&hold_text(answer)),
        }
    }
}

/// The result of [`select`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    /// The beads to start, in the order of the starts.
    pub starts: Vec<Start>,
    /// The other beads, each with its reason.
    pub held: Vec<Held>,
}

/// The areas of a bead: its labels that start with [`AREA_PREFIX`], without
/// the prefix. A label with nothing after the prefix is not an area.
pub fn areas(bead: &Bead) -> impl Iterator<Item = &str> {
    bead.labels
        .iter()
        .filter_map(|label| label.strip_prefix(AREA_PREFIX))
        .map(str::trim)
        .filter(|area| !area.is_empty())
}

/// The beads of `scope` that `beads` has: the descendants of the epic that
/// are not epics and not excluded, and the beads that the operator named. The order is the
/// priority, then the id.
pub fn scope_beads<'a>(scope: &RunScope, beads: &'a [Bead]) -> Vec<&'a Bead> {
    let mut children: HashMap<&str, Vec<&'a Bead>> = HashMap::new();
    for bead in beads {
        if let Some(parent) = bead.parent_id() {
            children.entry(parent.as_str()).or_default().push(bead);
        }
    }
    let mut found: BTreeMap<&str, &'a Bead> = BTreeMap::new();
    for bead in beads {
        if scope.beads.iter().any(|id| id == bead.id.as_str()) {
            found.insert(bead.id.as_str(), bead);
        }
    }
    // The seen set stops a walk in a parent cycle.
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&str> = scope.epic.as_deref().into_iter().collect();
    while let Some(parent) = stack.pop() {
        if !seen.insert(parent) {
            continue;
        }
        for child in children.get(parent).map(Vec::as_slice).unwrap_or_default() {
            let is_excluded = scope.excluded.iter().any(|id| id == child.id.as_str());
            if child.issue_type != EPIC_TYPE && !is_excluded {
                found.insert(child.id.as_str(), child);
            }
            stack.push(child.id.as_str());
        }
    }
    let mut scope: Vec<&'a Bead> = found.into_values().collect();
    scope.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
    scope
}

/// Selects the beads that the run can start a worker on now. See the rules
/// of the module.
pub fn select(input: &SelectInput<'_>) -> Selection {
    select_with(input, &mut |_| None)
}

/// [`select`] with the last rule. `gate` gets each bead that can start, in the
/// order of the starts, and can give a reason to hold it.
pub(super) fn select_with(
    input: &SelectInput<'_>,
    gate: &mut dyn FnMut(&Bead) -> Option<HoldReason>,
) -> Selection {
    let run = input.run;
    let by_id: HashMap<&str, &Bead> = input
        .beads
        .iter()
        .map(|bead| (bead.id.as_str(), bead))
        .collect();
    let scope = scope_beads(&run.scope, input.beads);
    let mut selection = Selection::default();
    for id in input.wanted {
        let in_scope = scope.iter().any(|bead| bead.id.as_str() == id);
        let known = by_id.get(id.as_str());
        if !in_scope {
            selection.held.push(Held {
                bead: id.clone(),
                title: known.map(|bead| bead.title.clone()).unwrap_or_default(),
                reason: match known {
                    Some(_) => HoldReason::OutOfScope,
                    None => HoldReason::UnknownBead,
                },
            });
        }
    }
    let stop = match (run.state.check_launch(), run.mode) {
        (Err(Stop::Ended), _) => Some(HoldReason::RunEnded),
        (_, RunMode::Plan) => Some(HoldReason::PlanMode),
        (_, RunMode::Deliver) => Some(HoldReason::DeliverMode),
        (Err(Stop::Paused), RunMode::Implement) => Some(HoldReason::RunPaused),
        (Ok(()), RunMode::Implement) => None,
    };
    let mut in_use = areas_in_use(run, input.beads);
    for bead in scope {
        let id = bead.id.as_str();
        if !input.wanted.is_empty() && !input.wanted.iter().any(|wanted| wanted == id) {
            continue;
        }
        let reason = own_reason(bead, input, &by_id)
            .or_else(|| stop.clone())
            .or_else(|| overlap_in(&in_use, bead))
            .or_else(|| {
                let has_slot = run.has_slot(selection.starts.len());
                (!has_slot).then_some(HoldReason::NoSlot {
                    max_workers: run.limits.max_workers,
                })
            })
            .or_else(|| gate(bead));
        match reason {
            Some(reason) => selection.held.push(Held {
                bead: id.to_owned(),
                title: bead.title.clone(),
                reason,
            }),
            None => {
                for area in areas(bead) {
                    in_use.entry(area).or_insert(id);
                }
                let (after, warning) = start_after(bead, input);
                selection.starts.push(Start {
                    bead: id.to_owned(),
                    title: bead.title.clone(),
                    attempt: attempts(run, id).saturating_add(1),
                    after,
                    warning,
                });
            }
        }
    }
    selection
}

/// The verified blockers for the start point of `bead`, and what `bdm` cannot
/// know about their work.
fn start_after(bead: &Bead, input: &SelectInput<'_>) -> (Vec<Prerequisite>, Option<String>) {
    match input.checks.get(bead.id.as_str()) {
        Some(BlockerCheck::Start { after, warning }) => (after.clone(), warning.clone()),
        Some(BlockerCheck::Hold(_)) | None => (prerequisites(bead, input.run), None),
    }
}

/// The beads that the rules 1 to 9 do not hold, each with the verified blockers
/// for its start point. The caller examines their session branches for
/// [`SelectInput::old_branches`]. An ended run gives no bead.
pub fn free_beads(input: &SelectInput<'_>) -> Vec<(String, Vec<Prerequisite>)> {
    if input.run.state == RunState::HandedOff {
        return Vec::new();
    }
    let by_id: HashMap<&str, &Bead> = input
        .beads
        .iter()
        .map(|bead| (bead.id.as_str(), bead))
        .collect();
    scope_beads(&input.run.scope, input.beads)
        .into_iter()
        .filter(|bead| {
            input.wanted.is_empty() || input.wanted.iter().any(|id| id == bead.id.as_str())
        })
        .filter(|bead| own_reason(bead, input, &by_id).is_none())
        .map(|bead| (bead.id.as_str().to_owned(), start_after(bead, input).0))
        .collect()
}

/// The beads that only the work of their blockers can hold now: the beads with a
/// manual blocker, or with two verified blockers. The caller examines the
/// branches for [`SelectInput::checks`]. An ended run gives no bead, because it
/// starts nothing.
pub fn dependent_beads(input: &SelectInput<'_>) -> Vec<DependentBead> {
    let run = input.run;
    if run.state == RunState::HandedOff {
        return Vec::new();
    }
    let by_id: HashMap<&str, &Bead> = input
        .beads
        .iter()
        .map(|bead| (bead.id.as_str(), bead))
        .collect();
    scope_beads(&run.scope, input.beads)
        .into_iter()
        .filter(|bead| {
            input.wanted.is_empty() || input.wanted.iter().any(|id| id == bead.id.as_str())
        })
        .filter(|bead| own_reason(bead, input, &by_id).is_none())
        .filter_map(|bead| {
            let manual: Vec<ManualBlocker> = blockers(bead)
                .filter_map(|blocker| {
                    let entry = run.beads.get(blocker)?;
                    (entry.state == BeadState::Manual).then(|| ManualBlocker {
                        bead: blocker.to_owned(),
                        branch: entry_branch(blocker, entry),
                        released: entry.released.as_ref().map(|r| r.commit.clone()),
                    })
                })
                .collect();
            let after = prerequisites(bead, run);
            if manual.is_empty() && after.len() < 2 {
                return None;
            }
            let starts = manual.iter().filter_map(|blocker| {
                let start = start_commit(run.beads.get(&blocker.bead)?)?;
                Some((blocker.bead.clone(), start.to_owned()))
            });
            let verified = after.iter().filter_map(|blocker| {
                let entry = run.beads.get(&blocker.bead)?;
                let released = entry.released.as_ref();
                Some(VerifiedBlocker {
                    bead: blocker.bead.clone(),
                    commit: blocker.commit.clone(),
                    branch: entry_branch(&blocker.bead, entry),
                    released: released.is_some_and(|r| r.commit == blocker.commit),
                })
            });
            Some(DependentBead {
                starts: starts.collect(),
                verified: verified.collect(),
                manual: ManualBlockers {
                    bead: bead.id.as_str().to_owned(),
                    blockers: manual,
                    after,
                },
            })
        })
        .collect()
}

/// The commit where the run made the branch of `entry`: the start of its first
/// worker.
fn start_commit(entry: &BeadEntry) -> Option<&str> {
    let mut history = entry.history.iter();
    let first = history.find(|attempt| attempt.branch.is_some())?;
    let is_same = first.branch == entry.branch;
    first.base_commit.as_deref().filter(|_| is_same)
}

/// The session branch of the bead `bead` with the entry `entry`. The operator
/// can work on a bead that the run did not start.
pub(super) fn entry_branch(bead: &str, entry: &BeadEntry) -> String {
    let branch = entry.branch.clone();
    branch.unwrap_or_else(|| default_branch(bead))
}

/// The areas of the beads in the state `running`: the area and the bead that
/// has it.
fn areas_in_use<'a>(run: &RunRecord, beads: &'a [Bead]) -> BTreeMap<&'a str, &'a str> {
    let mut in_use = BTreeMap::new();
    let is_running = |id: &str| run.beads.get(id).map(|e| e.state) == Some(BeadState::Running);
    for bead in beads.iter().filter(|bead| is_running(bead.id.as_str())) {
        for area in areas(bead) {
            in_use.entry(area).or_insert(bead.id.as_str());
        }
    }
    in_use
}

fn overlap_in(in_use: &BTreeMap<&str, &str>, bead: &Bead) -> Option<HoldReason> {
    areas(bead).find_map(|area| {
        in_use.get(area).map(|with| HoldReason::Overlap {
            with: (*with).to_owned(),
            area: area.to_owned(),
        })
    })
}

/// The reason to hold the bead `id` because a bead in the state `running`
/// works in the same area. The caller asks for a bead in another state.
pub(super) fn overlap(run: &RunRecord, beads: &[Bead], id: &str) -> Option<HoldReason> {
    let bead = beads.iter().find(|bead| bead.id.as_str() == id)?;
    overlap_in(&areas_in_use(run, beads), bead)
}

fn attempts(run: &RunRecord, id: &str) -> u8 {
    run.beads.get(id).map_or(0, |entry| entry.attempts)
}

/// The ids of the blockers of `bead`: the targets of its `blocks`
/// dependencies.
pub(crate) fn blockers(bead: &Bead) -> impl Iterator<Item = &str> {
    bead.deps()
        .iter()
        .filter(|dep| dep.kind == DepKind::Blocks && dep.issue_id == bead.id)
        .map(|dep| dep.depends_on_id.as_str())
}

/// The verified blockers of `bead` with a commit.
fn prerequisites(bead: &Bead, run: &RunRecord) -> Vec<Prerequisite> {
    blockers(bead)
        .filter_map(|blocker| {
            let entry = run.beads.get(blocker)?;
            let commit = entry.commit.clone()?;
            (entry.state == BeadState::Verified).then(|| Prerequisite {
                bead: blocker.to_owned(),
                commit,
            })
        })
        .collect()
}

/// The reason that comes from the bead itself and from its blockers: the
/// rules 1 to 10 of the module.
fn own_reason(
    bead: &Bead,
    input: &SelectInput<'_>,
    by_id: &HashMap<&str, &Bead>,
) -> Option<HoldReason> {
    let (run, id) = (input.run, bead.id.as_str());
    if let Some(entry) = run.beads.get(id) {
        match entry.state {
            BeadState::Verified => return Some(HoldReason::Verified),
            BeadState::Running => {
                return Some(HoldReason::Running {
                    session: entry.session.clone(),
                });
            }
            BeadState::Escalated => return Some(HoldReason::Escalated),
            BeadState::Manual => return Some(HoldReason::Manual),
            BeadState::Failed if entry.session.is_some() => return Some(HoldReason::Failed),
            // The launch failed, so no worker has the bead.
            BeadState::Failed => {}
        }
    }
    if bead.issue_type == EPIC_TYPE {
        return Some(HoldReason::Epic);
    }
    if bead.status == BeadStatus::Closed {
        return Some(HoldReason::Closed);
    }
    if let Some(assignee) = bead.assignee.as_deref().filter(|name| !name.is_empty()) {
        return Some(HoldReason::Owned {
            assignee: assignee.to_owned(),
        });
    }
    if bead.status != BeadStatus::Open {
        return Some(HoldReason::NotOpen {
            status: bead.status,
        });
    }
    if let Some(session) = input.live.get(id) {
        return Some(HoldReason::LiveSession {
            session: session.clone(),
        });
    }
    // A blocker that `bd list` does not give can be in another project. It
    // holds the bead, because its state is not known.
    let is_closed =
        |blocker: &str| by_id.get(blocker).map(|bead| bead.status) == Some(BeadStatus::Closed);
    let open: Vec<String> = blockers(bead)
        .filter(|blocker| !is_closed(blocker))
        .map(str::to_owned)
        .collect();
    if !open.is_empty() {
        return Some(HoldReason::Blocked { by: open });
    }
    let unverified: Vec<String> = blockers(bead)
        .filter(|blocker| {
            run.beads.get(*blocker).is_some_and(|entry| {
                matches!(
                    entry.state,
                    BeadState::Running | BeadState::Failed | BeadState::Escalated
                )
            })
        })
        .map(str::to_owned)
        .collect();
    if !unverified.is_empty() {
        return Some(HoldReason::Unverified { by: unverified });
    }
    if let Some(BlockerCheck::Hold(reason)) = input.checks.get(id) {
        return Some(reason.clone());
    }
    if !input.ready.contains(id) {
        return Some(HoldReason::NotReady);
    }
    let attempts = attempts(run, id);
    if run.next_attempt(attempts).is_none() {
        return Some(HoldReason::AttemptsSpent { attempts });
    }
    let old = input.old_branches.get(id);
    old.map(|reason| HoldReason::OldBranch(reason.clone()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use beadmux_beads::fake::{bead, dependency};
    use chrono::{DateTime, TimeZone, Utc};

    use super::*;
    use crate::delegate::run::{BranchRelease, RUN_VERSION, RunAgent, RunLimits};

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap()
    }

    fn run(max_workers: u8, max_attempts: u8) -> RunRecord {
        RunRecord {
            version: RUN_VERSION,
            id: "run-0123abcd".to_owned(),
            mode: RunMode::Implement,
            source_run: None,
            state: RunState::Active,
            goal: "Do the epic.".to_owned(),
            scope: RunScope {
                epic: Some("x".to_owned()),
                beads: Vec::new(),
                excluded: Vec::new(),
            },
            limits: RunLimits {
                max_workers,
                max_attempts,
            },
            coordinator: RunAgent::default(),
            coordinator_session: Some("bdm-root-repo".to_owned()),
            coordinator_start: None,
            coordinator_intent: None,
            replaced: Vec::new(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            created_at: now(),
            updated_at: now(),
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
            decisions: Vec::new(),
            last_visit: None,
            routing: None,
        }
    }

    fn entry(state: BeadState, attempts: u8, session: Option<&str>) -> BeadEntry {
        let mut entry = BeadEntry::new(state, now());
        entry.attempts = attempts;
        entry.session = session.map(str::to_owned);
        entry.sessions = session.map(str::to_owned).into_iter().collect();
        entry
    }

    fn child(id: &str, parent: &str) -> Bead {
        let mut bead = bead(id, &format!("Title {id}"));
        bead.parent = Some(parent.into());
        bead
    }

    fn with_blocker(mut bead: Bead, blocker: &str) -> Bead {
        let edge = dependency(bead.id.as_str(), blocker, DepKind::Blocks);
        bead.dependencies.get_or_insert_default().push(edge);
        bead
    }

    fn with_area(mut bead: Bead, area: &str) -> Bead {
        bead.labels.push(format!("{AREA_PREFIX}{area}"));
        bead
    }

    /// The fixture of the epic `x`: two independent beads, two beads with
    /// the same area, a bead that depends on `x.1`, and a bead that the
    /// operator claimed.
    fn fixture() -> Vec<Bead> {
        let mut epic = bead("x", "Epic");
        epic.issue_type = "epic".to_owned();
        let mut claimed = child("x.6", "x");
        claimed.status = BeadStatus::InProgress;
        claimed.assignee = Some("alice".to_owned());
        vec![
            epic,
            child("x.1", "x"),
            child("x.2", "x"),
            with_area(child("x.3", "x"), "cli"),
            with_area(child("x.4", "x"), "cli"),
            with_blocker(child("x.5", "x"), "x.1"),
            claimed,
            bead("y.1", "Another project part"),
        ]
    }

    /// The ids that `bd ready` gives for `beads`: open, and no blocker that
    /// is not closed.
    fn ready_of(beads: &[Bead]) -> BTreeSet<String> {
        let closed = |id: &str| {
            beads
                .iter()
                .any(|bead| bead.id.as_str() == id && bead.status == BeadStatus::Closed)
        };
        beads
            .iter()
            .filter(|bead| bead.status == BeadStatus::Open)
            .filter(|bead| blockers(bead).all(closed))
            .map(|bead| bead.id.as_str().to_owned())
            .collect()
    }

    fn select_in(run: &RunRecord, beads: &[Bead]) -> Selection {
        select_wanted(run, beads, &[])
    }

    fn select_wanted(run: &RunRecord, beads: &[Bead], wanted: &[&str]) -> Selection {
        let wanted: Vec<String> = wanted.iter().map(|id| (*id).to_owned()).collect();
        select(&SelectInput {
            run,
            beads,
            ready: &ready_of(beads),
            live: &BTreeMap::new(),
            wanted: &wanted,
            checks: &BTreeMap::new(),
            old_branches: &BTreeMap::new(),
        })
    }

    fn starts(selection: &Selection) -> Vec<&str> {
        selection
            .starts
            .iter()
            .map(|start| start.bead.as_str())
            .collect()
    }

    fn reason<'a>(selection: &'a Selection, id: &str) -> &'a HoldReason {
        let held = selection.held.iter().find(|held| held.bead == id);
        &held
            .unwrap_or_else(|| panic!("{id} is not held: {selection:?}"))
            .reason
    }

    fn set(beads: &mut [Bead], id: &str, change: impl FnOnce(&mut Bead)) {
        let bead = beads.iter_mut().find(|bead| bead.id.as_str() == id);
        change(bead.unwrap_or_else(|| panic!("no bead {id}")));
    }

    #[test]
    fn independent_beads_start_up_to_the_limit_in_a_stable_order() {
        let beads = fixture();
        let selection = select_in(&run(2, 2), &beads);
        assert_eq!(starts(&selection), ["x.1", "x.2"]);
        assert_eq!(selection.starts[0].attempt, 1);
        assert_eq!(selection.starts[0].title, "Title x.1");
        assert!(selection.starts[0].after.is_empty());
        assert_eq!(
            reason(&selection, "x.3"),
            &HoldReason::NoSlot { max_workers: 2 }
        );
        // The epic and the bead of another epic are not in the scope.
        assert!(selection.held.iter().all(|held| held.bead != "x"));
        assert!(selection.held.iter().all(|held| held.bead != "y.1"));

        // A higher priority starts first.
        let mut beads = fixture();
        set(&mut beads, "x.4", |bead| bead.priority = 0);
        let selection = select_in(&run(2, 2), &beads);
        assert_eq!(starts(&selection), ["x.4", "x.1"]);
        // The order of the input does not change the result.
        beads.reverse();
        assert_eq!(starts(&select_in(&run(2, 2), &beads)), ["x.4", "x.1"]);
    }

    #[test]
    fn beads_with_the_same_area_do_not_run_at_the_same_time() {
        let beads = fixture();
        let selection = select_in(&run(8, 2), &beads);
        assert_eq!(starts(&selection), ["x.1", "x.2", "x.3"]);
        let overlap = HoldReason::Overlap {
            with: "x.3".to_owned(),
            area: "cli".to_owned(),
        };
        assert_eq!(reason(&selection, "x.4"), &overlap);

        // While x.3 runs, x.4 waits. After the verify of x.3, x.4 starts.
        let mut run = run(8, 2);
        let running = entry(BeadState::Running, 1, Some("bdm-x_3"));
        run.beads.insert("x.3".to_owned(), running);
        let mut beads = fixture();
        set(&mut beads, "x.3", |bead| {
            bead.status = BeadStatus::InProgress;
            bead.assignee = Some("Operator".to_owned());
        });
        let selection = select_in(&run, &beads);
        assert_eq!(reason(&selection, "x.4"), &overlap);
        assert_eq!(
            reason(&selection, "x.3"),
            &HoldReason::Running {
                session: Some("bdm-x_3".to_owned())
            }
        );
        let verified = entry(BeadState::Verified, 1, Some("bdm-x_3"));
        run.beads.insert("x.3".to_owned(), verified);
        set(&mut beads, "x.3", |bead| bead.status = BeadStatus::Closed);
        let selection = select_in(&run, &beads);
        assert!(starts(&selection).contains(&"x.4"), "{selection:?}");
        assert_eq!(reason(&selection, "x.3"), &HoldReason::Verified);
    }

    #[test]
    fn a_dependent_bead_waits_for_the_verify_of_its_blocker() {
        let mut beads = fixture();
        let mut run = run(8, 2);
        let blocked = HoldReason::Blocked {
            by: vec!["x.1".to_owned()],
        };
        assert_eq!(reason(&select_in(&run, &beads), "x.5"), &blocked);

        // The worker closed x.1, but the run did not verify it.
        let running = entry(BeadState::Running, 1, Some("bdm-x_1"));
        run.beads.insert("x.1".to_owned(), running);
        set(&mut beads, "x.1", |bead| bead.status = BeadStatus::Closed);
        let unverified = HoldReason::Unverified {
            by: vec!["x.1".to_owned()],
        };
        assert_eq!(reason(&select_in(&run, &beads), "x.5"), &unverified);
        for state in [BeadState::Failed, BeadState::Escalated] {
            run.beads
                .insert("x.1".to_owned(), entry(state, 1, Some("bdm-x_1")));
            assert_eq!(reason(&select_in(&run, &beads), "x.5"), &unverified);
        }

        // After the verify, x.5 starts with the commit of x.1.
        let mut verified = entry(BeadState::Verified, 1, Some("bdm-x_1"));
        verified.commit = Some("0123abc".to_owned());
        run.beads.insert("x.1".to_owned(), verified);
        let selection = select_in(&run, &beads);
        let start = selection.starts.iter().find(|start| start.bead == "x.5");
        let expected = vec![Prerequisite {
            bead: "x.1".to_owned(),
            commit: "0123abc".to_owned(),
        }];
        assert_eq!(start.map(|start| &start.after), Some(&expected));

        // A blocker that the operator closed by hand holds nothing. A manual
        // blocker holds only with an unmerged branch.
        run.beads
            .insert("x.1".to_owned(), entry(BeadState::Manual, 1, None));
        assert!(starts(&select_in(&run, &beads)).contains(&"x.5"));
        run.beads.remove("x.1");
        let selection = select_in(&run, &beads);
        assert!(starts(&selection).contains(&"x.5"));
        assert_eq!(reason(&selection, "x.1"), &HoldReason::Closed);
    }

    fn unmerged(bead: &str, count: u32) -> UnmergedBranch {
        UnmergedBranch {
            blocker: ManualBlocker {
                bead: bead.to_owned(),
                branch: format!("bead/{bead}"),
                released: None,
            },
            work: UnmergedWork::Commits {
                count,
                base: "the base branch main".to_owned(),
                host: HostMerge::NotMerged,
            },
        }
    }

    #[test]
    fn a_manual_blocker_holds_with_an_unmerged_branch_until_its_release() {
        let mut beads = fixture();
        let mut run = run(8, 2);
        run.beads
            .insert("x.1".to_owned(), entry(BeadState::Manual, 1, None));
        let examine = |run: &RunRecord, beads: &[Bead]| {
            dependent_beads(&SelectInput {
                run,
                beads,
                ready: &ready_of(beads),
                live: &BTreeMap::new(),
                wanted: &[],
                checks: &BTreeMap::new(),
                old_branches: &BTreeMap::new(),
            })
        };
        // The open blocker holds the bead itself.
        assert_eq!(examine(&run, &beads), []);

        set(&mut beads, "x.1", |bead| bead.status = BeadStatus::Closed);
        let expected = DependentBead {
            manual: ManualBlockers {
                bead: "x.5".to_owned(),
                blockers: vec![unmerged("x.1", 1).blocker],
                after: Vec::new(),
            },
            verified: Vec::new(),
            starts: BTreeMap::new(),
        };
        assert_eq!(examine(&run, &beads), [expected]);
        let by = vec![unmerged("x.1", 2)];
        let selection = select(&SelectInput {
            run: &run,
            beads: &beads,
            ready: &ready_of(&beads),
            live: &BTreeMap::new(),
            wanted: &[],
            checks: &BTreeMap::from([(
                "x.5".to_owned(),
                BlockerCheck::Hold(HoldReason::Unmerged { by: by.clone() }),
            )]),
            old_branches: &BTreeMap::new(),
        });
        let held = reason(&selection, "x.5");
        assert_eq!(held, &HoldReason::Unmerged { by });
        assert!(held.needs_operator());
        assert_eq!(
            held.to_string(),
            "the branch bead/x.1 of the manual blocker x.1 has 2 commits that are not in the base \
             branch main. The operator integrates the branch, or releases it with `bdm delegate \
             release x.1`"
        );
        let text = |host: HostMerge| {
            let mut branch = unmerged("x.1", 1);
            if let UnmergedWork::Commits { host: found, .. } = &mut branch.work {
                *found = host;
            }
            branch.to_string()
        };
        assert_eq!(
            text(HostMerge::NotInBase),
            "the branch bead/x.1 of the manual blocker x.1 has 1 commit that is not in the base \
             branch main. Its pull request is merged on the git host, but the local repository \
             does not have the merge there. The operator updates the base branch main, for \
             example with `git pull`, or releases the branch with `bdm delegate release x.1`"
        );
        assert!(
            text(HostMerge::Unknown("gh is not installed".to_owned()))
                .ends_with("release x.1`. bdm cannot ask gh for a merge: gh is not installed")
        );

        // The record gives the branch of the worker.
        let entry = run.beads.get_mut("x.1").unwrap();
        entry.branch = Some("bead/other".to_owned());
        assert_eq!(
            examine(&run, &beads)[0].manual.blockers[0].branch,
            "bead/other"
        );
        run.state = RunState::HandedOff;
        assert_eq!(examine(&run, &beads), []);
        run.state = RunState::Active;
        run.beads.get_mut("x.1").unwrap().released = Some(BranchRelease {
            commit: "0123abc".to_owned(),
            at: now(),
        });
        let found = examine(&run, &beads);
        assert_eq!(
            found[0].manual.blockers[0].released.as_deref(),
            Some("0123abc")
        );
    }

    #[test]
    fn two_verified_blockers_need_a_check_and_its_result_decides() {
        let mut beads = fixture();
        beads.push(bead("x.7", "Seven"));
        set(&mut beads, "x.7", |bead| {
            let on = |id| dependency("x.7", id, DepKind::Blocks);
            bead.dependencies = Some(vec![on("x.1"), on("x.2")]);
        });
        let mut run = run(8, 2);
        run.scope.beads.push("x.7".to_owned());
        for (id, commit) in [("x.1", "0123abc"), ("x.2", "4567def")] {
            set(&mut beads, id, |bead| bead.status = BeadStatus::Closed);
            let mut verified = entry(BeadState::Verified, 1, None);
            verified.commit = Some(commit.to_owned());
            run.beads.insert(id.to_owned(), verified);
        }
        run.beads.get_mut("x.2").unwrap().released = Some(BranchRelease {
            commit: "4567def".to_owned(),
            at: now(),
        });
        let ready = ready_of(&beads);
        let (live, checks) = (BTreeMap::new(), BTreeMap::new());
        let old_branches = BTreeMap::new();
        let input = SelectInput {
            run: &run,
            beads: &beads,
            ready: &ready,
            live: &live,
            wanted: &[],
            checks: &checks,
            old_branches: &old_branches,
        };
        // One verified blocker needs no check: x.5 is not in the list.
        let found = dependent_beads(&input);
        let ids: Vec<&str> = found.iter().map(|b| b.manual.bead.as_str()).collect();
        assert_eq!(ids, ["x.7"]);
        let released: Vec<bool> = found[0].verified.iter().map(|b| b.released).collect();
        assert_eq!(released, [false, true]);

        let after = vec![found[0].manual.after[0].clone()];
        let start = BlockerCheck::Start {
            after: after.clone(),
            warning: Some("unknown".to_owned()),
        };
        let checks = BTreeMap::from([("x.7".to_owned(), start)]);
        let selection = select(&SelectInput {
            checks: &checks,
            ..input
        });
        let start = selection.starts.iter().find(|start| start.bead == "x.7");
        let start = start.unwrap();
        assert_eq!(
            (&start.after, start.warning.as_deref()),
            (&after, Some("unknown"))
        );
    }

    #[test]
    fn the_hold_of_separate_blockers_names_the_way_out() {
        let open = |bead: &str, host: HostMerge| OpenBlocker {
            bead: bead.to_owned(),
            branch: format!("bead/{bead}"),
            commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            host,
        };
        let text = |missing: &[&str], open: Vec<OpenBlocker>| {
            let hold = HoldReason::Separate(SeparateWork::Blockers {
                base: "the base branch main".to_owned(),
                missing: missing.iter().map(|bead| (*bead).to_owned()).collect(),
                open,
            });
            assert!(hold.needs_operator());
            assert_eq!(hold.name(), "separate_blockers");
            hold.to_string()
        };
        assert_eq!(
            text(&["x.1"], vec![open("x.2", HostMerge::NotMerged)]),
            "the base branch main has the work of x.1, but the verified commit of the blocker x.2 \
             does not. The operator merges the branch bead/x.2 (commit 0123456789ab) into the base \
             branch main, or starts the bead without the work of x.1 with `bdm delegate release \
             x.1`"
        );
        let both = vec![
            open("x.1", HostMerge::NotInBase),
            open("x.2", HostMerge::Unknown("no gh".to_owned())),
        ];
        assert_eq!(
            text(&[], both),
            "the blockers x.1, x.2 are on separate branches. The operator merges these branches \
             into the base branch main: bead/x.1 (commit 0123456789ab), bead/x.2 (commit \
             0123456789ab). Or the operator starts the bead without the work of a blocker with \
             `bdm delegate release x.1` or `bdm delegate release x.2`. The pull request of \
             bead/x.1 is merged on the git host, but the local repository does not have the merge \
             there. The operator updates the base branch main, for example with `git pull`. bdm \
             cannot ask gh for a merge: no gh"
        );
    }

    #[test]
    fn a_bead_that_somebody_owns_never_starts() {
        let beads = fixture();
        let selection = select_in(&run(8, 2), &beads);
        assert_eq!(
            reason(&selection, "x.6"),
            &HoldReason::Owned {
                assignee: "alice".to_owned()
            }
        );
        // Also when the caller asks for it.
        let selection = select_wanted(&run(8, 2), &beads, &["x.6"]);
        assert!(selection.starts.is_empty());

        let mut beads = fixture();
        set(&mut beads, "x.1", |bead| {
            bead.assignee = Some("bob".to_owned());
        });
        set(&mut beads, "x.2", |bead| bead.status = BeadStatus::Deferred);
        let selection = select_in(&run(8, 2), &beads);
        assert_eq!(
            reason(&selection, "x.1"),
            &HoldReason::Owned {
                assignee: "bob".to_owned()
            }
        );
        assert_eq!(
            reason(&selection, "x.2"),
            &HoldReason::NotOpen {
                status: BeadStatus::Deferred
            }
        );

        // A live agent session of the operator holds the bead too.
        let beads = fixture();
        let live = BTreeMap::from([("x.2".to_owned(), "bdm-x_2".to_owned())]);
        let selection = select(&SelectInput {
            run: &run(8, 2),
            beads: &beads,
            ready: &ready_of(&beads),
            live: &live,
            wanted: &[],
            checks: &BTreeMap::new(),
            old_branches: &BTreeMap::new(),
        });
        assert_eq!(
            reason(&selection, "x.2"),
            &HoldReason::LiveSession {
                session: "bdm-x_2".to_owned()
            }
        );
    }

    #[test]
    fn a_run_that_is_paused_ended_or_a_plan_starts_nothing() {
        let beads = fixture();
        for (mode, state, expected) in [
            (RunMode::Implement, RunState::Paused, HoldReason::RunPaused),
            (
                RunMode::Implement,
                RunState::HandedOff,
                HoldReason::RunEnded,
            ),
            (RunMode::Plan, RunState::Active, HoldReason::PlanMode),
            (RunMode::Plan, RunState::Paused, HoldReason::PlanMode),
            (RunMode::Plan, RunState::HandedOff, HoldReason::RunEnded),
            (RunMode::Deliver, RunState::Active, HoldReason::DeliverMode),
        ] {
            let mut run = run(8, 2);
            (run.mode, run.state) = (mode, state);
            let selection = select_in(&run, &beads);
            assert!(selection.starts.is_empty(), "{mode:?} {state:?}");
            assert_eq!(reason(&selection, "x.1"), &expected);
            // The reason of the bead itself stays.
            assert!(matches!(
                reason(&selection, "x.5"),
                HoldReason::Blocked { .. }
            ));
        }
    }

    #[test]
    fn beads_out_of_scope_epics_and_closed_beads_never_start() {
        let mut beads = fixture();
        let mut nested = child("x.7", "x");
        nested.issue_type = "epic".to_owned();
        beads.push(nested);
        beads.push(child("x.7.1", "x.7"));
        set(&mut beads, "x.2", |bead| bead.status = BeadStatus::Closed);
        let selection = select_wanted(&run(8, 2), &beads, &["y.1", "nope", "x.7", "x.2", "x.7.1"]);
        assert_eq!(reason(&selection, "y.1"), &HoldReason::OutOfScope);
        assert_eq!(reason(&selection, "nope"), &HoldReason::UnknownBead);
        // A nested epic is not in the scope, but its child is.
        assert_eq!(reason(&selection, "x.7"), &HoldReason::OutOfScope);
        assert_eq!(reason(&selection, "x.2"), &HoldReason::Closed);
        assert_eq!(starts(&selection), ["x.7.1"]);

        // An epic that the operator names is in the scope and is held.
        let mut run = run(8, 2);
        run.scope = RunScope {
            epic: None,
            beads: vec!["x.7".to_owned(), "x.1".to_owned(), "gone".to_owned()],
            excluded: Vec::new(),
        };
        let selection = select_in(&run, &beads);
        assert_eq!(starts(&selection), ["x.1"]);
        assert_eq!(reason(&selection, "x.7"), &HoldReason::Epic);
        assert_eq!(selection.held.len(), 1);
    }

    #[test]
    fn only_the_wanted_beads_start() {
        let beads = fixture();
        let selection = select_wanted(&run(8, 2), &beads, &["x.2", "x.5"]);
        assert_eq!(starts(&selection), ["x.2"]);
        assert_eq!(selection.held.len(), 1);
        assert!(matches!(
            reason(&selection, "x.5"),
            HoldReason::Blocked { .. }
        ));
    }

    #[test]
    fn the_entries_of_the_run_hold_their_beads_and_their_slots() {
        let mut beads = fixture();
        let mut run = run(2, 2);
        run.beads
            .insert("x.1".to_owned(), entry(BeadState::Running, 1, Some("s1")));
        set(&mut beads, "x.1", |bead| {
            bead.status = BeadStatus::InProgress;
            bead.assignee = Some("Operator".to_owned());
        });
        // One slot is free: one more bead starts.
        let selection = select_in(&run, &beads);
        assert_eq!(starts(&selection), ["x.2"]);
        assert_eq!(
            reason(&selection, "x.3"),
            &HoldReason::NoSlot { max_workers: 2 }
        );

        // A bead that waits for its verify keeps its slot.
        run.beads
            .insert("x.2".to_owned(), entry(BeadState::Running, 1, Some("s2")));
        set(&mut beads, "x.2", |bead| bead.status = BeadStatus::Closed);
        assert!(select_in(&run, &beads).starts.is_empty());

        // Failed, escalated and manual beads hold no slot and do not start.
        for (state, expected) in [
            (BeadState::Failed, HoldReason::Failed),
            (BeadState::Escalated, HoldReason::Escalated),
            (BeadState::Manual, HoldReason::Manual),
        ] {
            run.beads
                .insert("x.2".to_owned(), entry(state, 1, Some("s2")));
            let selection = select_in(&run, &beads);
            assert_eq!(reason(&selection, "x.2"), &expected);
            assert_eq!(starts(&selection), ["x.3"], "{state:?}");
        }
        assert!(HoldReason::Failed.needs_operator());
        assert!(HoldReason::Escalated.needs_operator());
        assert!(!HoldReason::Manual.needs_operator());
    }

    #[test]
    fn a_failed_launch_starts_again_until_the_attempts_are_spent() {
        let beads = fixture();
        let mut run = run(8, 2);
        // The launch failed: the entry has no session, and the bead is free.
        run.beads
            .insert("x.1".to_owned(), entry(BeadState::Failed, 1, None));
        let selection = select_in(&run, &beads);
        let start = selection.starts.iter().find(|start| start.bead == "x.1");
        assert_eq!(start.map(|start| start.attempt), Some(2));

        run.beads
            .insert("x.1".to_owned(), entry(BeadState::Failed, 2, None));
        let selection = select_in(&run, &beads);
        let spent = HoldReason::AttemptsSpent { attempts: 2 };
        assert_eq!(reason(&selection, "x.1"), &spent);
        assert!(spent.needs_operator());
    }

    #[test]
    fn bd_decides_the_readiness() {
        let beads = fixture();
        let mut ready = ready_of(&beads);
        ready.remove("x.2");
        let selection = select(&SelectInput {
            run: &run(8, 2),
            beads: &beads,
            ready: &ready,
            live: &BTreeMap::new(),
            wanted: &[],
            checks: &BTreeMap::new(),
            old_branches: &BTreeMap::new(),
        });
        assert_eq!(reason(&selection, "x.2"), &HoldReason::NotReady);

        // A blocker that bd list does not give holds the bead.
        let mut beads = fixture();
        beads.push(with_blocker(child("x.8", "x"), "external:other:api"));
        let selection = select_in(&run(8, 2), &beads);
        assert_eq!(
            reason(&selection, "x.8"),
            &HoldReason::Blocked {
                by: vec!["external:other:api".to_owned()]
            }
        );
    }

    #[test]
    fn areas_come_from_labels_and_each_reason_has_a_name_and_a_text() {
        let mut bead = bead("x.1", "One");
        bead.labels = vec![
            "area:cli".to_owned(),
            "bug".to_owned(),
            "area:".to_owned(),
            "area: core ".to_owned(),
        ];
        assert_eq!(areas(&bead).collect::<Vec<_>>(), ["cli", "core"]);

        let reasons = [
            HoldReason::UnknownBead,
            HoldReason::OutOfScope,
            HoldReason::Verified,
            HoldReason::Running { session: None },
            HoldReason::Failed,
            HoldReason::Escalated,
            HoldReason::Manual,
            HoldReason::Epic,
            HoldReason::Closed,
            HoldReason::Owned {
                assignee: "alice".to_owned(),
            },
            HoldReason::NotOpen {
                status: BeadStatus::Blocked,
            },
            HoldReason::LiveSession {
                session: "s".to_owned(),
            },
            HoldReason::Blocked {
                by: vec!["a".to_owned(), "b".to_owned()],
            },
            HoldReason::Unverified {
                by: vec!["a".to_owned()],
            },
            HoldReason::Unmerged {
                by: vec![unmerged("a", 1)],
            },
            HoldReason::NotReady,
            HoldReason::AttemptsSpent { attempts: 2 },
            HoldReason::PlanMode,
            HoldReason::DeliverMode,
            HoldReason::RunPaused,
            HoldReason::RunEnded,
            HoldReason::Overlap {
                with: "a".to_owned(),
                area: "cli".to_owned(),
            },
            HoldReason::NoSlot { max_workers: 2 },
        ];
        let mut names: Vec<&str> = reasons.iter().map(HoldReason::name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), reasons.len());
        for reason in &reasons {
            let text = reason.to_string();
            assert!(!text.is_empty() && !text.ends_with('.'), "{text}");
        }
        let blocked = reasons[12].to_string();
        assert_eq!(blocked, "these blockers are not closed: a, b");
    }
}
