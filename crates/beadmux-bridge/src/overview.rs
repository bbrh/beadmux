//! The state of each target, and the checks that keep it current.
//!
//! [`Overview`] has no task of its own. Its checks run only while the caller
//! waits for [`Overview::changed`], so the caller always controls them.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use tokio::time::{Instant, sleep_until};

use crate::config::Target;
use crate::summary::{AgentCounts, InvalidReply};
use crate::transport::{StatusError, StatusLimits, Transport};

/// The time from the end of a check to the next check of the same target.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// The maximum number of checks at the same time. When this number of targets
/// hang, the other targets wait until one of these checks has its timeout.
pub const MAX_CHECKS: usize = 8;

/// The reason why a check gave no counts. The text is safe for the terminal:
/// it never contains output of the guest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    #[error(transparent)]
    Status(#[from] StatusError),
    #[error(transparent)]
    InvalidReply(#[from] InvalidReply),
}

/// The counts of a good check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub counts: AgentCounts,
    /// The end of the check.
    pub at: Instant,
}

/// The result of the checks of one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    /// No check ended.
    NotChecked,
    /// The last check was good. All counts are zero when the project has no
    /// live agents.
    Current(Counted),
    /// The last check was good, but the overview was suspended after it.
    Stale(Counted),
    /// The last check failed. `last_good` is from an earlier check, so it is
    /// stale.
    Failed {
        error: CheckError,
        last_good: Option<Counted>,
    },
}

/// One target of the overview.
#[derive(Debug)]
pub struct Row {
    target: Target,
    state: TargetState,
    check: Check,
}

/// The next check of a target. There is never more than one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    /// The check starts at this time or, without a free place, after it.
    Due(Instant),
    Running,
}

impl Row {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn state(&self) -> &TargetState {
        &self.state
    }

    /// A check runs, or it waits for a free place.
    pub fn is_checking(&self) -> bool {
        match self.check {
            Check::Due(at) => at <= Instant::now(),
            Check::Running => true,
        }
    }

    fn finish(&mut self, result: Result<AgentCounts, CheckError>) {
        let now = Instant::now();
        self.check = Check::Due(now + CHECK_INTERVAL);
        self.state = match result {
            Ok(counts) => TargetState::Current(Counted { counts, at: now }),
            Err(error) => TargetState::Failed {
                error,
                last_good: match self.state {
                    TargetState::NotChecked => None,
                    TargetState::Current(counted) | TargetState::Stale(counted) => Some(counted),
                    TargetState::Failed { last_good, .. } => last_good,
                },
            },
        };
    }
}

type Probe = BoxFuture<'static, (usize, Result<AgentCounts, CheckError>)>;

/// The targets with their states.
///
/// To close the overview, drop it. That cancels its checks in the same way as
/// [`Overview::suspend`].
pub struct Overview {
    transport: Arc<dyn Transport>,
    rows: Vec<Row>,
    probes: FuturesUnordered<Probe>,
    suspended: bool,
}

impl Overview {
    /// Opens the overview. Each target is due for its first check.
    pub fn new(targets: Vec<Target>, transport: Arc<dyn Transport>) -> Self {
        let now = Instant::now();
        let rows = targets
            .into_iter()
            .map(|target| Row {
                target,
                state: TargetState::NotChecked,
                check: Check::Due(now),
            })
            .collect();
        Self {
            transport,
            rows,
            probes: FuturesUnordered::new(),
            suspended: false,
        }
    }

    /// The rows, always in the order of the targets in [`Overview::new`].
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Runs the checks until the state of a row changes.
    ///
    /// Use it as a branch of `tokio::select!` in the event loop: a cancelled
    /// call loses nothing, and the next call continues the checks. The future
    /// is never ready while the overview is suspended.
    pub async fn changed(&mut self) {
        loop {
            self.start_due();
            let next = self.next_due();
            tokio::select! {
                Some((row, result)) = self.probes.next() => {
                    self.rows[row].finish(result);
                    return;
                }
                () = async {
                    match next {
                        Some((at, _)) => sleep_until(at).await,
                        None => pending().await,
                    }
                } => {}
            }
        }
    }

    /// Makes each target due now. A target with a check that runs or waits
    /// does not get a second one.
    pub fn refresh(&mut self) {
        let now = Instant::now();
        for row in &mut self.rows {
            if let Check::Due(at) = &mut row.check {
                *at = now.min(*at);
            }
        }
    }

    /// Cancels all checks and starts no more. Call it before a different
    /// program gets the terminal.
    ///
    /// At the return, the requests to the transport are dropped. Thus no
    /// connection tool continues, and no late reply can change a row.
    pub fn suspend(&mut self) {
        self.suspended = true;
        self.probes.clear();
        let now = Instant::now();
        for row in &mut self.rows {
            if row.check == Check::Running {
                row.check = Check::Due(now);
            }
            if let TargetState::Current(counted) = row.state {
                row.state = TargetState::Stale(counted);
            }
        }
    }

    /// Continues after [`Overview::suspend`]. Each target is due now.
    pub fn resume(&mut self) {
        self.suspended = false;
        self.refresh();
    }

    /// The oldest due time and its row, when a check can start.
    fn next_due(&self) -> Option<(Instant, usize)> {
        if self.suspended || self.probes.len() >= MAX_CHECKS {
            return None;
        }
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| match row.check {
                Check::Due(at) => Some((at, index)),
                Check::Running => None,
            })
            .min()
    }

    fn start_due(&mut self) {
        while let Some((at, index)) = self.next_due() {
            if at > Instant::now() {
                return;
            }
            let row = &mut self.rows[index];
            row.check = Check::Running;
            let target = row.target.clone();
            let transport = Arc::clone(&self.transport);
            self.probes.push(Box::pin(async move {
                let result = match transport.status(&target, StatusLimits::default()).await {
                    Ok(reply) => AgentCounts::parse(&reply).map_err(CheckError::from),
                    Err(err) => Err(err.into()),
                };
                (index, result)
            }));
        }
    }
}
