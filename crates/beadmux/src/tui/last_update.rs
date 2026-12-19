//! The last change of a bead, as the tree shows it: `bd 5m` or `ag 2h`.

use std::collections::HashMap;

use beadmux_beads::{BeadTree, TreeRow};
use beadmux_core::runtime::SessionView;
use chrono::{DateTime, Utc};

use super::mark::AgentMark;
use super::text;

/// What changed last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The bead record: its `updated_at` time.
    Bead,
    /// An agent session on the bead: its last activity.
    Agent,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bead => "bd",
            Self::Agent => "ag",
        }
    }
}

/// The source and the age of the last change of one bead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastUpdate {
    pub source: Source,
    /// The age in whole minutes, hours or days, for example `5m`.
    pub age: String,
}

impl LastUpdate {
    /// The display width of `<source> <age>`.
    pub fn width(&self) -> usize {
        text::width(self.source.as_str()) + 1 + text::width(&self.age)
    }
}

/// The last change of the bead of each row. A row without a bead in the
/// tree gets `None`. When the bead record and an agent session changed at
/// the same time, the bead record wins.
pub fn last_updates(
    tree: &BeadTree<AgentMark>,
    rows: &[TreeRow<AgentMark>],
    sessions: &[SessionView],
    now: DateTime<Utc>,
) -> Vec<Option<LastUpdate>> {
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
            let (source, at) = match agents.get(row.id.as_str()) {
                Some(&agent) if agent > bead.updated_at => (Source::Agent, agent),
                _ => (Source::Bead, bead.updated_at),
            };
            Some(LastUpdate {
                source,
                age: text::coarse_age(now - at),
            })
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
            .map(|u| u.map_or_else(String::new, |u| format!("{} {}", u.source.as_str(), u.age)))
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
            // The same time as the bead record of c: the bead record wins.
            activity("c", 10),
            // A project session has no bead row.
            activity("", 0),
        ];
        assert_eq!(labels(&sessions), ["ag 3m", "bd 10m", "bd 10m", "bd 10m"]);
    }

    #[test]
    fn a_bead_without_an_agent_shows_the_bead_record() {
        assert_eq!(labels(&[]), ["bd 10m"; 4]);
    }
}
