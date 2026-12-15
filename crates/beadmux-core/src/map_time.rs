//! The time mode of the map of the beads (ARCHITECTURE 9.13): the steps
//! of the history of a workspace, and the state of a bead at a step.
//!
//! A step is one calendar day of a time zone with one event or more. The
//! events are the creation and the close of a bead.

use std::collections::BTreeMap;

use beadmux_beads::{Bead, BeadStatus};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};

/// The times of the events of one bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeadTimes {
    pub created_at: DateTime<Utc>,
    /// `None` for a bead that is not closed now.
    pub closed_at: Option<DateTime<Utc>>,
}

/// One day with one event or more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeStep {
    pub date: NaiveDate,
    /// The number of beads with their creation in this day.
    pub created: usize,
    /// The number of beads with their close in this day.
    pub closed: usize,
}

/// A bead that exists at the end of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtStep {
    /// The bead is closed at the end of the step.
    pub closed: bool,
    /// The step has the creation or the close of the bead.
    pub event: bool,
}

impl From<&Bead> for BeadTimes {
    fn from(bead: &Bead) -> Self {
        Self {
            created_at: bead.created_at,
            closed_at: (bead.status == BeadStatus::Closed)
                .then(|| bead.closed_at.unwrap_or(bead.updated_at)),
        }
    }
}

impl BeadTimes {
    /// The days of the creation and of the close. A close before the
    /// creation counts in the day of the creation.
    fn days<Tz: TimeZone>(&self, zone: &Tz) -> (NaiveDate, Option<NaiveDate>) {
        let day = |time: DateTime<Utc>| time.with_timezone(zone).date_naive();
        let created = day(self.created_at);
        (created, self.closed_at.map(|time| day(time).max(created)))
    }

    /// The state of the bead at the end of the day `date`. `None` for a
    /// bead with its creation after the day.
    pub fn at<Tz: TimeZone>(&self, date: NaiveDate, zone: &Tz) -> Option<AtStep> {
        let (created, closed) = self.days(zone);
        (created <= date).then(|| AtStep {
            closed: closed.is_some_and(|closed| closed <= date),
            event: created == date || closed == Some(date),
        })
    }
}

/// The steps of the beads, the oldest step first. A day without an event
/// is not a step.
pub fn steps<Tz: TimeZone>(beads: impl IntoIterator<Item = BeadTimes>, zone: &Tz) -> Vec<TimeStep> {
    let mut days: BTreeMap<NaiveDate, (usize, usize)> = BTreeMap::new();
    for bead in beads {
        let (created, closed) = bead.days(zone);
        days.entry(created).or_default().0 += 1;
        if let Some(closed) = closed {
            days.entry(closed).or_default().1 += 1;
        }
    }
    days.into_iter()
        .map(|(date, (created, closed))| TimeStep {
            date,
            created,
            closed,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn time(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn date(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn bead(created: &str, closed: Option<&str>) -> BeadTimes {
        BeadTimes {
            created_at: time(created),
            closed_at: closed.map(time),
        }
    }

    fn step(day: &str, created: usize, closed: usize) -> TimeStep {
        TimeStep {
            date: date(day),
            created,
            closed,
        }
    }

    #[test]
    fn a_day_without_an_event_is_not_a_step() {
        let beads = [
            bead("2026-03-01T10:00:00Z", Some("2026-03-09T10:00:00Z")),
            bead("2026-03-01T15:00:00Z", None),
            bead("2026-03-05T08:00:00Z", Some("2026-03-09T23:00:00Z")),
        ];
        assert_eq!(
            steps(beads, &Utc),
            [
                step("2026-03-01", 2, 0),
                step("2026-03-05", 1, 0),
                step("2026-03-09", 0, 2),
            ]
        );
        assert_eq!(steps([], &Utc), []);
    }

    #[test]
    fn the_time_zone_sets_the_borders_of_a_day() {
        // 23:30 UTC is 01:30 of the next day at +02:00, and 18:30 of the
        // same day at -05:00.
        let beads = [
            bead("2026-03-01T23:30:00Z", None),
            bead("2026-03-02T00:30:00Z", None),
            bead("2026-03-02T04:30:00Z", None),
        ];
        assert_eq!(
            steps(beads, &Utc),
            [step("2026-03-01", 1, 0), step("2026-03-02", 2, 0)]
        );
        let east = FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(steps(beads, &east), [step("2026-03-02", 3, 0)]);
        let west = FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(steps(beads, &west), [step("2026-03-01", 3, 0)]);

        assert_eq!(beads[0].at(date("2026-03-01"), &east), None);
        assert!(beads[0].at(date("2026-03-01"), &Utc).is_some());
    }

    #[test]
    fn a_bead_with_its_creation_and_its_close_in_one_day() {
        let bead = bead("2026-03-05T08:00:00Z", Some("2026-03-05T17:00:00Z"));
        assert_eq!(steps([bead], &Utc), [step("2026-03-05", 1, 1)]);
        let at = |day: &str| bead.at(date(day), &Utc);
        assert_eq!(at("2026-03-04"), None);
        let (closed, event) = (true, true);
        assert_eq!(at("2026-03-05"), Some(AtStep { closed, event }));
        let event = false;
        assert_eq!(at("2026-03-06"), Some(AtStep { closed, event }));
    }

    #[test]
    fn a_bead_is_open_before_the_day_of_its_close() {
        let bead = bead("2026-03-01T10:00:00Z", Some("2026-03-09T10:00:00Z"));
        let at = |day: &str| bead.at(date(day), &Utc).map(|at| (at.closed, at.event));
        assert_eq!(at("2026-02-28"), None);
        assert_eq!(at("2026-03-01"), Some((false, true)));
        assert_eq!(at("2026-03-05"), Some((false, false)));
        assert_eq!(at("2026-03-09"), Some((true, true)));
        assert_eq!(at("2026-03-10"), Some((true, false)));
    }

    #[test]
    fn a_reopened_bead_has_no_close() {
        // The close of 2026-03-03 is not in the bead: closed_at is empty.
        let bead = bead("2026-03-01T10:00:00Z", None);
        assert_eq!(steps([bead], &Utc), [step("2026-03-01", 1, 0)]);
        let at = bead.at(date("2026-03-20"), &Utc).unwrap();
        assert!(!at.closed && !at.event);
    }

    #[test]
    fn a_close_before_the_creation_counts_in_the_day_of_the_creation() {
        let bead = bead("2026-03-05T08:00:00Z", Some("2026-03-01T08:00:00Z"));
        assert_eq!(steps([bead], &Utc), [step("2026-03-05", 1, 1)]);
        assert_eq!(bead.at(date("2026-03-01"), &Utc), None);
    }
}
