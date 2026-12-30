//! The number of beads of each status, with the rules of the bead tree.

use serde::Serialize;

use crate::model::{Bead, BeadStatus};
use crate::tree::{BeadTree, Marks, TreeFilter, TreeSort};

/// The number of beads of each status in one workspace.
///
/// `ready`, `in_progress`, `blocked`, `deferred` and `closed` are the bead
/// markers of the tree, so each bead is in at most one of them. `open` is the only
/// overlap. A bead with a status that this version does not know is in none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct BeadCounts {
    /// The status is `open`, and the bead is not blocked.
    pub ready: usize,
    /// The status is `in_progress`, and the bead is not blocked.
    pub in_progress: usize,
    /// The beads that are not closed and for which [`BeadTree::is_blocked`]
    /// is true, with each status.
    pub blocked: usize,
    /// All beads with the status `open`: the ready ones and the blocked ones.
    pub open: usize,
    /// The status is `deferred`, and the bead is not blocked.
    pub deferred: usize,
    /// The status is `closed`.
    pub closed: usize,
}

impl BeadCounts {
    /// Counts the beads of one `bd list --all` call.
    pub fn of(beads: Vec<Bead>) -> Self {
        let filter = TreeFilter::default();
        let tree: BeadTree = BeadTree::build(beads, &filter, TreeSort::Default, &Marks::new());
        let mut counts = Self::default();
        for bead in tree.beads() {
            if bead.status == BeadStatus::Open {
                counts.open += 1;
            }
            match bead.status {
                BeadStatus::Closed => counts.closed += 1,
                _ if tree.is_blocked(&bead.id) => counts.blocked += 1,
                BeadStatus::Open => counts.ready += 1,
                BeadStatus::InProgress => counts.in_progress += 1,
                BeadStatus::Deferred => counts.deferred += 1,
                // `is_blocked` is true for the status `blocked`.
                BeadStatus::Blocked | BeadStatus::Other => {}
            }
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beads(rows: &[(&str, &str, &[&str])]) -> Vec<Bead> {
        let rows = rows.iter().map(|(id, status, blockers)| {
            let dependencies = blockers.iter().map(|blocker| {
                serde_json::json!({"issue_id": id, "depends_on_id": blocker, "type": "blocks"})
            });
            serde_json::json!({
                "id": id, "title": "x", "status": status, "priority": 2, "issue_type": "task",
                "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z",
                "dependencies": dependencies.collect::<Vec<_>>(),
            })
        });
        serde_json::from_value(rows.collect()).expect("beads")
    }

    #[test]
    fn a_bead_counts_with_its_marker_in_the_tree() {
        let counts = BeadCounts::of(beads(&[
            ("x-1", "open", &[]),
            ("x-2", "open", &["x-9"]),
            ("x-3", "open", &["x-1"]),
            ("x-4", "in_progress", &[]),
            ("x-5", "in_progress", &["x-4"]),
            ("x-6", "blocked", &[]),
            ("x-7", "deferred", &[]),
            ("x-8", "hooked", &[]),
            ("x-9", "closed", &["x-1"]),
        ]));
        assert_eq!(
            counts,
            BeadCounts {
                ready: 2,
                in_progress: 1,
                blocked: 3,
                open: 3,
                deferred: 1,
                closed: 1,
            }
        );
    }

    #[test]
    fn no_beads_give_zeros() {
        assert_eq!(BeadCounts::of(Vec::new()), BeadCounts::default());
    }
}
