//! The times of the overview.

use std::fmt;
use std::time::Duration;

use chrono::{Local, NaiveTime};
use tokio::time::Instant;

/// Gives the time of day on the host.
pub type Clock = Box<dyn Fn() -> NaiveTime + Send + Sync>;

/// The clock of the host in its time zone.
pub fn host() -> Clock {
    Box::new(|| Local::now().time())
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
            time_of_day: clock(),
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
