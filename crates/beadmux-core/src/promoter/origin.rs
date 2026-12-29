//! The beads of the commits on a session branch (ARCHITECTURE 8.27).
//!
//! A session branch can contain the work of another bead: a dependent bead
//! starts at the commit of its blocker, and an agent can merge another
//! branch. The facts come from the host: the session records with their start
//! commits, and the branches. Commit messages and authors do not count.
//!
//! Each session that can have made a commit is an owner, so each of them must
//! permit the target. A commit is known only when a session made it for sure.
//! The agents can write the branches below `bead/`, so a branch can add a
//! doubt here, but a missing branch gives no permission.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::Result;
use super::ledger::Owner;
use super::repo::Repo;
use crate::pull_request::Runner;
use crate::session::model::AgentSession;
use crate::worktree::BRANCH_PREFIX;

/// The facts of one session record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    pub owner: Owner,
    pub branch: String,
    /// The head of the branch when the session started. `None`: `bdm` does
    /// not know it.
    pub start: Option<String>,
}

impl Session {
    /// `None`: the session has no bead or no session branch.
    pub fn new(session: &AgentSession) -> Option<Self> {
        let branch = &session.worktree.as_ref()?.branch;
        if branch.is_empty() || session.bead_id.is_empty() || session.is_review() {
            return None;
        }
        Some(Self {
            owner: Owner::new(&session.bead_id, session.promotion.as_ref()),
            branch: branch.clone(),
            start: session.start_commit.clone(),
        })
    }
}

/// The beads of one commit without an entry in the ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Origin {
    /// Each bead whose session can have made the commit, one time.
    pub owners: Vec<Owner>,
    /// A session made the commit for sure, and no branch without a record has
    /// it.
    pub known: bool,
}

/// The commits that one session can have made, and those that it made for
/// sure: its first-parent line after its start. A merge brings the other
/// commits, and they can come from any branch.
struct Made {
    possible: HashSet<String>,
    sure: HashSet<String>,
}

/// Finds the beads of `commits`: the commits of `own` that `base` does not
/// have. `head` is the head commit of `own`. `others` has the other sessions,
/// also of the same bead.
pub(super) async fn origins<R: Runner>(
    repo: &Repo<'_, R>,
    own: &Session,
    others: &[Session],
    base: &str,
    head: &str,
    commits: &[String],
) -> Result<HashMap<String, Origin>> {
    let names: Vec<&str> = others.iter().map(|other| other.branch.as_str()).collect();
    let heads = repo.session_heads(&names).await?;
    let mut found: HashMap<String, Origin> = commits
        .iter()
        .map(|commit| (commit.clone(), Origin::default()))
        .collect();
    let mine = made(repo, own, base, head, Some(head)).await?;
    for (commit, origin) in &mut found {
        if mine.sure.contains(commit) {
            origin.known = true;
            origin.owners.push(own.owner.clone());
        }
    }
    for other in others {
        let made = made(
            repo,
            other,
            base,
            head,
            heads.get(&other.branch).map(String::as_str),
        )
        .await?;
        let same = other.owner.bead == own.owner.bead;
        for (commit, origin) in &mut found {
            let sure = made.sure.contains(commit);
            origin.known |= sure;
            // For its own bead, a session needs a proof. The confirmation of
            // the promoted session applies.
            if same && sure {
                add(&mut origin.owners, &own.owner);
            } else if !same && made.possible.contains(commit) {
                add(&mut origin.owners, &other.owner);
            }
        }
    }
    let recorded = |branch: &str| branch == own.branch || names.contains(&branch);
    for commit in without_record(repo, &heads, recorded, base).await?.keys() {
        if let Some(origin) = found.get_mut(commit) {
            origin.known = false;
        }
    }
    Ok(found)
}

/// The commits that `base` does not have and that a branch below `bead/`
/// without a session record has, each with one such branch. `heads` has the
/// branches, and `recorded` is true for a branch with a record.
pub(crate) async fn without_record<R: Runner>(
    repo: &Repo<'_, R>,
    heads: &BTreeMap<String, String>,
    recorded: impl Fn(&str) -> bool,
    base: &str,
) -> Result<HashMap<String, String>> {
    let mut found = HashMap::new();
    for (branch, tip) in heads {
        if recorded(branch) || !branch.starts_with(BRANCH_PREFIX) {
            continue;
        }
        for commit in repo.made(tip, base, None, false).await? {
            found.entry(commit).or_insert_with(|| branch.clone());
        }
    }
    Ok(found)
}

/// The commits that `session` made for sure and that `base` does not have.
/// `tip` is the head of its branch.
pub(crate) async fn sure<R: Runner>(
    repo: &Repo<'_, R>,
    session: &Session,
    base: &str,
    tip: &str,
) -> Result<HashSet<String>> {
    Ok(made(repo, session, base, tip, Some(tip)).await?.sure)
}

/// Adds an owner. Two sessions of one bead permit only what both permit.
fn add(owners: &mut Vec<Owner>, owner: &Owner) {
    match owners.iter_mut().find(|known| known.bead == owner.bead) {
        Some(known) => {
            let less = |other: &Owner| known.route.len() > other.route.len();
            if less(owner) {
                known.to.clone_from(&owner.to);
            }
            known.route.retain(|step| owner.permits(&step.branch));
        }
        None => owners.push(owner.clone()),
    }
}

/// `tip` is the head of the branch of `session`. Without it, the session can
/// have made each commit below `head`.
async fn made<R: Runner>(
    repo: &Repo<'_, R>,
    session: &Session,
    base: &str,
    head: &str,
    tip: Option<&str>,
) -> Result<Made> {
    let start = match &session.start {
        Some(start) if repo.has_commit(start).await? => Some(start.as_str()),
        _ => None,
    };
    let possible = repo.made(tip.unwrap_or(head), base, start, false).await?;
    // Without the start in its history, the branch is not the work after it.
    let sure = match (start, tip) {
        (Some(start), Some(tip)) if repo.is_ancestor(start, tip).await? => {
            repo.made(tip, base, Some(start), true).await?
        }
        _ => Vec::new(),
    };
    Ok(Made {
        possible: possible.into_iter().collect(),
        sure: sure.into_iter().collect(),
    })
}
