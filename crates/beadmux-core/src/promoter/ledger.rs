//! The ledger of the promotions: which bead brought a commit to a stage, and
//! how far the operator permits the work of that bead.
//!
//! The file is `<data>/projects/<hash>/promotions.json`. The sandbox of an
//! agent cannot write it. It keeps the confirmed stage also after the session
//! record is gone. The caller holds the lock of the promotions, so a read and
//! the write after it are one step.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::origin::Origin;
use crate::error::{CoreError, Result};
use crate::fsutil::{atomic_write, read_optional};
use crate::promote::{NONE, RouteStep, SessionPromotion};

/// The version of the file that this program writes.
const VERSION: u32 = 1;

/// A bead and the stage that the operator confirmed for its work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Owner {
    pub bead: String,
    /// The confirmed stage, for the messages.
    pub to: String,
    /// The branches that the work can go to.
    pub route: Vec<RouteStep>,
}

impl Owner {
    /// Without a promotion, the bead permits no stage.
    pub fn new(bead: &str, promotion: Option<&SessionPromotion>) -> Self {
        let (to, route) = match promotion {
            Some(promotion) => (promotion.to.clone(), promotion.route.clone()),
            None => (NONE.to_owned(), Vec::new()),
        };
        Self {
            bead: bead.to_owned(),
            to,
            route,
        }
    }

    pub fn permits(&self, branch: &str) -> bool {
        self.route.iter().any(|step| step.branch == branch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    owner: Owner,
    commits: Vec<String>,
}

/// A pull request that `bdm` opened. GitHub makes new commits at the merge.
/// They belong to the beads of the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pull {
    pub source: String,
    pub target: String,
    /// The head commit.
    pub head: String,
    pub owners: Vec<Owner>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Ledger {
    version: u32,
    #[serde(default)]
    entries: Vec<Entry>,
    #[serde(default)]
    pub pulls: Vec<Pull>,
}

/// The beads in a range of commits ([`Ledger::carried`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Carried {
    /// The beads with a commit in the range.
    pub owners: Vec<Owner>,
    /// The beads whose confirmed stage does not permit the target.
    pub refused: Vec<String>,
    /// The commits of the session branch for the ledger, with their beads.
    pub made: Vec<(String, Vec<Owner>)>,
    /// The commits whose bead `bdm` does not know for sure.
    pub unknown: Vec<String>,
}

/// The bead of a session branch, and the beads of the commits on the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Own {
    pub owner: Owner,
    pub origins: HashMap<String, Origin>,
}

impl Ledger {
    /// Reads the file. A missing file gives an empty ledger. A file that is
    /// not valid is an error: without the ledger, nothing moves.
    pub fn load(path: &Path) -> Result<Self> {
        let Some(bytes) = read_optional(path)? else {
            return Ok(Self::default());
        };
        let ledger: Self = serde_json::from_slice(&bytes).map_err(|source| CoreError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        if ledger.version > VERSION {
            return Err(CoreError::UnsupportedStoreVersion {
                path: path.to_path_buf(),
                found: ledger.version,
                supported: VERSION,
            });
        }
        Ok(ledger)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let file = Self {
            version: VERSION,
            ..self.clone()
        };
        let mut bytes = serde_json::to_vec_pretty(&file).map_err(|source| CoreError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        bytes.push(b'\n');
        atomic_write(path, &bytes)
    }

    /// Finds the beads of `commits` and compares their stages with the branch
    /// `target`. A commit can have more than one bead: then each one must
    /// permit the target.
    ///
    /// `own` is given for a session branch. An entry of the ledger wins over
    /// the origin of the commit, and the present confirmation of the bead
    /// replaces its older one. Between two stages, `own` is `None`.
    pub fn carried(&self, commits: &[String], own: Option<&Own>, target: &str) -> Carried {
        let mut found = Carried::default();
        for commit in commits {
            let mut owners: Vec<Owner> = self
                .entries
                .iter()
                .filter(|entry| entry.commits.contains(commit))
                .map(|entry| entry.owner.clone())
                .collect();
            let mut known = !owners.is_empty();
            if let Some(own) = own {
                if known {
                    for owner in &mut owners {
                        if owner.bead == own.owner.bead {
                            owner.clone_from(&own.owner);
                        }
                    }
                } else if let Some(origin) = own.origins.get(commit) {
                    known = origin.known;
                    owners.clone_from(&origin.owners);
                }
                if known {
                    found.made.push((commit.clone(), owners.clone()));
                }
            }
            if !known {
                found.unknown.push(commit.clone());
            }
            for owner in owners {
                if !owner.permits(target) && !found.refused.contains(&owner.bead) {
                    found.refused.push(owner.bead.clone());
                }
                if !found.owners.contains(&owner) {
                    found.owners.push(owner);
                }
            }
        }
        found
    }

    /// Gives the commits to each bead of `owners`. A commit leaves an older
    /// entry of the same bead.
    pub fn add(&mut self, owners: &[Owner], commits: &[String]) {
        for owner in owners {
            for entry in &mut self.entries {
                if entry.owner.bead == owner.bead && entry.owner != *owner {
                    entry.commits.retain(|commit| !commits.contains(commit));
                }
            }
            let at = self.entries.iter().position(|entry| entry.owner == *owner);
            let known = at.map(|at| &mut self.entries[at].commits);
            match known {
                Some(known) => {
                    for commit in commits {
                        if !known.contains(commit) {
                            known.push(commit.clone());
                        }
                    }
                }
                None => self.entries.push(Entry {
                    owner: owner.clone(),
                    commits: commits.to_vec(),
                }),
            }
        }
        self.entries.retain(|entry| !entry.commits.is_empty());
    }

    /// Keeps the beads of a pull request.
    pub fn add_pull(&mut self, pull: Pull) {
        self.pulls.retain(|old| {
            (&old.source, &old.target, &old.head) != (&pull.source, &pull.target, &pull.head)
        });
        self.pulls.push(pull);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::promote::Via;

    fn owner(bead: &str, branches: &[&str]) -> Owner {
        Owner {
            bead: bead.to_owned(),
            to: "x".to_owned(),
            route: branches
                .iter()
                .map(|branch| RouteStep {
                    branch: (*branch).to_owned(),
                    via: Via::Merge,
                })
                .collect(),
        }
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn each_bead_of_a_commit_must_permit_the_target() {
        let mut ledger = Ledger::default();
        ledger.add(&[owner("a", &["develop", "main"])], &list(&["1", "2"]));
        ledger.add(&[owner("b", &["develop"])], &list(&["2", "3"]));
        let found = ledger.carried(&list(&["1", "9"]), None, "main");
        assert_eq!((found.refused.len(), found.unknown), (0, list(&["9"])));
        let found = ledger.carried(&list(&["2"]), None, "main");
        assert_eq!(found.refused, ["b"]);
        assert_eq!(found.owners.len(), 2);
        assert!(
            ledger
                .carried(&list(&["2"]), None, "develop")
                .refused
                .is_empty()
        );
    }

    #[test]
    fn a_session_branch_owns_its_new_commits_but_not_the_commits_of_another_bead() {
        let mut ledger = Ledger::default();
        ledger.add(&[owner("a", &["develop"])], &list(&["1"]));
        ledger.add(&[owner("b", &["develop"])], &list(&["2"]));
        let own = owner("a", &["develop", "main"]);
        let origin = |known, owners: &[&Owner]| Origin {
            owners: owners.iter().map(|owner| (*owner).clone()).collect(),
            known,
        };
        let branch = Own {
            owner: own.clone(),
            origins: [
                ("3".to_owned(), origin(true, &[&own])),
                ("4".to_owned(), origin(false, &[&owner("c", &[])])),
            ]
            .into(),
        };
        let found = ledger.carried(&list(&["1", "3"]), Some(&branch), "main");
        assert_eq!(found.owners, std::slice::from_ref(&own));
        assert!(found.refused.is_empty() && found.unknown.is_empty());
        let found = ledger.carried(&list(&["2", "3"]), Some(&branch), "main");
        assert_eq!(found.refused, ["b"]);
        // A commit that is not known gets no entry.
        let found = ledger.carried(&list(&["3", "4", "5"]), Some(&branch), "main");
        assert_eq!(found.unknown, ["4", "5"]);
        assert_eq!(found.refused, ["c"]);
        assert_eq!(found.made, [("3".to_owned(), vec![own.clone()])]);
        // The new confirmation replaces the old entry of the same bead only.
        ledger.add(&[own], &list(&["1"]));
        assert!(
            ledger
                .carried(&list(&["1"]), None, "main")
                .refused
                .is_empty()
        );
        assert_eq!(ledger.carried(&list(&["2"]), None, "main").refused, ["b"]);
    }

    #[test]
    fn the_file_keeps_the_entries_and_a_bad_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p/promotions.json");
        assert_eq!(Ledger::load(&path).unwrap(), Ledger::default());
        let mut ledger = Ledger::default();
        ledger.add(&[owner("a", &["main"])], &list(&["1"]));
        ledger.save(&path).unwrap();
        let back = Ledger::load(&path).unwrap();
        assert_eq!(back.entries, ledger.entries);
        for bad in ["{", "", r#"{"version": 2}"#] {
            std::fs::write(&path, bad).unwrap();
            assert!(Ledger::load(&path).is_err(), "{bad}");
        }
    }
}
