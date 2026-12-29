//! Recent work in local calendar days. All times come from the caller.

use std::cmp::Reverse;
use std::collections::HashSet;

use beadmux_beads::{Bead, BeadStatus};
use chrono::{DateTime, Days, FixedOffset, NaiveDate, Utc};

use crate::pr_list::{self, MergedPullRequest, OpenPullRequest};
use crate::runtime::SessionView;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum View {
    #[default]
    Today,
    Yesterday,
    Week,
}

/// Both dates are in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub first: NaiveDate,
    pub last: NaiveDate,
}

impl Window {
    /// Move back by whole days or by whole weeks.
    pub fn new(today: NaiveDate, view: View, periods: u32) -> Self {
        let length = if view == View::Week { 7 } else { 1 };
        let back = u64::from(periods) * length + u64::from(view == View::Yesterday);
        let day = |n| {
            today
                .checked_sub_days(Days::new(n))
                .unwrap_or(NaiveDate::MIN)
        };
        Self {
            first: day(back + length - 1),
            last: day(back),
        }
    }
}

#[derive(Default)]
pub struct PullRequests<'a> {
    pub open: &'a [OpenPullRequest],
    pub merged: &'a [MergedPullRequest],
}

#[derive(Debug, Clone, Copy)]
pub enum Subject<'a> {
    Bead(&'a Bead),
    PullRequest {
        number: u64,
        title: &'a str,
        bead: Option<&'a str>,
    },
    Session(&'a SessionView),
}

#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    pub at: DateTime<FixedOffset>,
    pub subject: Subject<'a>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Day {
    pub date: NaiveDate,
    pub closed: usize,
    pub created: usize,
    pub merged: usize,
}

/// The newest item of each group comes first.
#[derive(Debug, Default)]
pub struct Digest<'a> {
    pub closed: Vec<Item<'a>>,
    pub created: Vec<Item<'a>>,
    pub changed: Vec<Item<'a>>,
    pub merged: Vec<Item<'a>>,
    pub opened: Vec<Item<'a>>,
    pub sessions: Vec<Item<'a>>,
    /// Only for a week. Include days without activity.
    pub days: Vec<Day>,
}

pub fn digest<'a>(
    beads: impl IntoIterator<Item = &'a Bead>,
    prs: PullRequests<'a>,
    sessions: &'a [SessionView],
    window: Window,
    local_offset: FixedOffset,
) -> Digest<'a> {
    let local = |time: DateTime<Utc>| {
        let at = time.with_timezone(&local_offset);
        (window.first..=window.last)
            .contains(&at.date_naive())
            .then_some(at)
    };
    let mut result = Digest::default();
    let mut ids = HashSet::new();
    for bead in beads {
        if !prs.open.is_empty() || !prs.merged.is_empty() {
            ids.insert(bead.id.as_str());
        }
        let subject = Subject::Bead(bead);
        let created = local(bead.created_at);
        let closed = (bead.status == BeadStatus::Closed)
            .then(|| bead.closed_at.unwrap_or(bead.updated_at))
            .and_then(local);
        if let Some(at) = closed {
            result.closed.push(Item { at, subject });
        }
        if let Some(at) = created {
            result.created.push(Item { at, subject });
        } else if closed.is_none()
            && let Some(at) = local(bead.updated_at)
        {
            result.changed.push(Item { at, subject });
        }
    }

    let link = |branch: &str| pr_list::linked_bead(branch, sessions, |id| ids.get(id).copied());
    for pr in prs.merged {
        if let Some(at) = local(pr.merged_at) {
            let bead = if pr.cross_repository {
                None
            } else {
                link(&pr.head)
            };
            result.merged.push(Item {
                at,
                subject: Subject::PullRequest {
                    number: pr.number,
                    title: &pr.title,
                    bead,
                },
            });
        }
    }
    for pr in prs.open {
        if let Some(at) = local(pr.created_at) {
            let bead = pr.session_branch().and_then(link);
            result.opened.push(Item {
                at,
                subject: Subject::PullRequest {
                    number: pr.number,
                    title: &pr.title,
                    bead,
                },
            });
        }
    }
    for view in sessions {
        // A session appears once, at its latest event in this window.
        let session = &view.session;
        let events = [
            Some(session.created_at),
            session.resumed_at,
            session.ended_at,
            Some(view.last_activity),
        ];
        if let Some(at) = events.into_iter().flatten().filter_map(local).max() {
            result.sessions.push(Item {
                at,
                subject: Subject::Session(view),
            });
        }
    }
    for group in [
        &mut result.closed,
        &mut result.created,
        &mut result.changed,
        &mut result.merged,
        &mut result.opened,
        &mut result.sessions,
    ] {
        group.sort_by_key(|item| Reverse(item.at));
    }
    if window.first != window.last {
        for date in std::iter::successors(Some(window.last), |date| date.pred_opt())
            .take_while(|day| *day >= window.first)
        {
            let count = |items: &[Item]| {
                items
                    .iter()
                    .filter(|item| item.at.date_naive() == date)
                    .count()
            };
            result.days.push(Day {
                date,
                closed: count(&result.closed),
                created: count(&result.created),
                merged: count(&result.merged),
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentStatus, Worktree};
    use beadmux_beads::BeadStatus;
    use serde_json::json;

    fn window(view: View, periods: u32) -> Window {
        Window::new("2026-03-05".parse().unwrap(), view, periods)
    }

    fn east() -> FixedOffset {
        FixedOffset::east_opt(2 * 3600).unwrap()
    }

    fn bead(id: &str, created: &str, updated: &str) -> Bead {
        serde_json::from_value(json!({
            "id": id, "title": id, "priority": 2, "status": "open", "issue_type": "task",
            "created_at": created, "updated_at": updated,
        }))
        .unwrap()
    }

    fn merged(number: u64, head: &str, at: &str) -> MergedPullRequest {
        MergedPullRequest {
            number,
            title: "Test".into(),
            url: String::new(),
            head: head.into(),
            cross_repository: false,
            merged_at: at.parse().unwrap(),
            author: "alice".into(),
        }
    }

    fn session(start: &str, activity: &str) -> SessionView {
        SessionView {
            session: serde_json::from_value(json!({
                "name": "bdm-x", "agent": "codex", "workdir": "/repo",
                "bead_id": "x", "created_at": start
            }))
            .unwrap(),
            status: AgentStatus::Idle,
            attached: false,
            last_activity: activity.parse().unwrap(),
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        }
    }

    const OLD: &str = "2026-02-01T10:00:00Z";
    const START: &str = "2026-03-04T22:00:00Z";
    const END: &str = "2026-03-05T22:00:00Z";

    #[test]
    fn local_midnight_starts_the_next_day() {
        let times = ["2026-03-04T21:59:59Z", START, "2026-03-05T21:59:59Z", END];
        let beads = times.map(|t| bead(t, t, t));
        let created = |view| {
            digest(
                &beads,
                PullRequests::default(),
                &[],
                window(view, 0),
                east(),
            )
            .created
            .into_iter()
            .map(|item| item.at.to_utc())
            .collect::<Vec<_>>()
        };
        let times = times.map(|t| t.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(created(View::Today), [times[2], times[1]]);
        assert_eq!(created(View::Yesterday), [times[0]]);
    }

    #[test]
    fn changed_excludes_a_creation_or_close_anywhere_in_the_window() {
        let yesterday = "2026-03-04T12:00:00Z";
        let mut beads = [
            bead("both", yesterday, START),
            bead("fallback", OLD, START),
            bead("changed", OLD, START),
            bead("new", START, START),
            bead("older", OLD, END),
        ];
        beads[0].status = BeadStatus::Closed;
        beads[0].closed_at = Some(START.parse().unwrap());
        beads[1].status = BeadStatus::Closed;
        let d = digest(
            &beads,
            PullRequests::default(),
            &[],
            window(View::Week, 0),
            east(),
        );
        assert_eq!(
            (d.created.len(), d.closed.len(), d.changed.len()),
            (2, 2, 1)
        );
        assert!(matches!(d.changed[0].subject, Subject::Bead(b) if b.id.as_str() == "changed"));
        assert_eq!(d.days.len(), 7);
        assert_eq!((d.days[0].closed, d.days[0].created), (2, 1));
        assert_eq!(d.days[1].created, 1);
    }

    #[test]
    fn whole_periods_and_seven_days_including_empty_days() {
        assert_eq!(window(View::Today, 2), window(View::Yesterday, 1));
        let week = window(View::Week, 1);
        assert_eq!(week.first.to_string(), "2026-02-20");
        assert_eq!(week.last.to_string(), "2026-02-26");
        let merges = [
            merged(1, "a", "2026-02-19T22:00:00Z"),
            merged(2, "b", "2026-02-26T21:59:59Z"),
            merged(3, "c", "2026-02-26T22:00:00Z"),
        ];
        let prs = PullRequests {
            merged: &merges,
            open: &[],
        };
        let d = digest([], prs, &[], week, east());
        assert_eq!(d.merged.len(), 2);
        assert_eq!(d.days[0].date, week.last);
        assert_eq!(d.days[6].date, week.first);
        assert_eq!(
            d.days.iter().map(|d| d.merged).collect::<Vec<_>>(),
            [1, 0, 0, 0, 0, 0, 1]
        );
    }

    #[test]
    fn opened_uses_the_creation_time_even_after_an_update() {
        let open = [OpenPullRequest {
            number: 7,
            head: "bead/x".into(),
            title: "Test".into(),
            created_at: OLD.parse().unwrap(),
            updated_at: START.parse().unwrap(),
            author: "alice".into(),
            cross_repository: false,
            draft: false,
            base: "main".into(),
            url: String::new(),
            head_oid: String::new(),
            review: None,
            checks: None,
        }];
        let prs = PullRequests {
            open: &open,
            merged: &[],
        };
        let d = digest([], prs, &[], window(View::Today, 0), east());
        assert!(d.opened.is_empty());
    }

    #[test]
    fn a_session_appears_once_at_its_last_event_in_the_window() {
        let mut sessions = [
            session(START, END),
            session(OLD, START),
            session(OLD, OLD),
            session(OLD, OLD),
            session(OLD, END),
            session(OLD, START),
        ];
        sessions[1].session.ended_at = Some("2026-03-05T12:00:00Z".parse().unwrap());
        sessions[2].session.ended_at = Some(START.parse().unwrap());
        sessions[3].session.resumed_at = Some(START.parse().unwrap());
        let d = digest(
            [],
            PullRequests::default(),
            &sessions,
            window(View::Today, 0),
            east(),
        );
        assert_eq!(d.sessions.len(), 5);
        assert_eq!(
            d.sessions[0].at.to_utc(),
            sessions[1].session.ended_at.unwrap()
        );
    }

    #[test]
    fn a_session_wins_then_the_full_id_then_a_numbered_branch_and_never_a_fork() {
        let beads = ["a", "a-2", "x"].map(|id| bead(id, OLD, OLD));
        let mut agent = session(OLD, OLD);
        agent.session.worktree = Some(Worktree {
            path: "/repo".into(),
            branch: "bead/a".into(),
            chosen: true,
        });
        let mut merges = [
            merged(1, "bead/a", START),
            merged(2, "bead/a-2", START),
            merged(3, "bead/a-3", START),
            merged(4, "bead/a", START),
        ];
        merges[3].cross_repository = true;
        let prs = PullRequests {
            merged: &merges,
            open: &[],
        };
        let agents = [agent];
        let d = digest(&beads, prs, &agents, window(View::Today, 0), east());
        let linked: Vec<_> = d
            .merged
            .iter()
            .map(|item| match item.subject {
                Subject::PullRequest { bead, .. } => bead,
                _ => panic!("expected a pull request"),
            })
            .collect();
        assert_eq!(linked, [Some("x"), Some("a-2"), Some("a"), None]);
    }
}
