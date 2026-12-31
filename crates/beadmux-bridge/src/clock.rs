//! The times of the overview.

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, NaiveTime, Utc};
use tokio::time::Instant;

/// Gives the time of day on the host, and converts a time to its time zone.
pub struct Clock {
    pub time_of_day: Box<dyn Fn() -> NaiveTime + Send + Sync>,
    pub local: fn(DateTime<Utc>) -> NaiveDateTime,
}

/// The clock of the host in its time zone.
pub fn host() -> Clock {
    Clock {
        time_of_day: Box::new(|| Local::now().time()),
        local: |time| time.with_timezone(&Local).naive_local(),
    }
}

/// The time of an event. Its text is the time of day on the host, because an
/// age would change the screen each second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    pub at: Instant,
    pub time_of_day: NaiveTime,
}

impl Moment {
    pub fn now(clock: &Clock) -> Self {
        Self {
            at: Instant::now(),
            time_of_day: (clock.time_of_day)(),
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.at.elapsed()
    }
}

impl fmt::Display for Moment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.time_of_day.format("%H:%M:%S"))
    }
}
