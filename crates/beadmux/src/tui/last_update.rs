//! The age of the last change of a bead, as the tree shows it: `5m` or `2h`.

use std::collections::HashMap;

use beadmux_beads::{BeadTree, TreeRow};
use beadmux_core::runtime::SessionView;
use chrono::{DateTime, Utc};

use super::mark::AgentMark;
use super::text;

/// The age of the last change of the bead of each row, in whole minutes,
/// hours or days. The newer of the bead record and the activity of its agent
/// sessions counts. A row without a bead in the tree gets `None`.
pub fn last_updates(
    tree: &BeadTree<AgentMark>,
    rows: &[TreeRow<AgentMark>],
    sessions: &[SessionView],
    now: DateTime<Utc>,
) -> Vec<Option<String>> {
    let mut agents: HashMap<&str, DateTime<Utc>> = HashMap::new();
    // A review agent does not change the bead.
    for view in sessions.iter().filter(|view| !view.session.is_review()) {
        let at = agents
            .entry(view.session.bead_id.as_str())
            .or_insert(view.last_activity);
        *at = (*at).max(view.last_activity);
    }
    rows.iter()
        .map(|row| {
            let bead = tree.bead(&row.id)?;
            let at = agents
                .get(row.id.as_str())
                .map_or(bead.updated_at, |&agent| agent.max(bead.updated_at));
            Some(text::coarse_age(now - at))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_beads::{Marks, TreeFilter, TreeSort, TreeState};
    use beadmux_core::AgentStatus;
    use chrono::TimeDelta;

    use super::*;
    use crate::tui::testutil::{clock, session};

    fn at(minutes_ago: i64) -> DateTime<Utc> {
        clock() - TimeDelta::minutes(minutes_ago)
    }

    fn activity(bead_id: &str, minutes_ago: i64) -> SessionView {
        let mut view = session(bead_id, AgentStatus::Idle);
        view.last_activity = at(minutes_ago);
        view
    }

    fn labels(sessions: &[SessionView]) -> Vec<String> {
        let beads = ["a", "b", "c", "d"].map(|id| {
            let mut b = bead(id, id);
            b.updated_at = at(10);
            b
        });
        let tree = BeadTree::build(
            beads.to_vec(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let rows = tree.rows(&TreeState::new());
        last_updates(&tree, &rows, sessions, clock())
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect()
    }

    #[test]
    fn the_newer_of_the_bead_record_and_the_agents_wins() {
        let sessions = [
            // Two sessions on a: the newest activity counts.
            activity("a", 3),
            activity("a", 90),
            // An agent older than the bead record of b.
            activity("b", 25 * 60),
            // A project session has no bead row.
            activity("", 0),
        ];
        assert_eq!(labels(&sessions), ["3m", "10m", "10m", "10m"]);
    }

    #[test]
    fn a_bead_without_an_agent_shows_the_bead_record() {
        assert_eq!(labels(&[]), ["10m"; 4]);
    }
}
