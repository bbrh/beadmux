//! The state of each target and of each machine, and the checks that keep it
//! current.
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

use crate::config::{GuestDirectory, Machine, Target};
use crate::resources::{Disk, NewKills, OomWatch, Resources};
use crate::summary::{AgentCounts, InvalidReply};
use crate::transport::{StatusError, StatusLimits, Transport};

/// The time from the end of a check to the next check of the same target or
/// machine.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// The maximum number of checks of one kind at the same time. When this number
/// of targets hang, the other targets wait until one of these checks has its
/// timeout. The checks of the machines have their own places, so they never
/// delay a target.
pub const MAX_CHECKS: usize = 8;

/// The exit code of `bdm` for a command that it does not know.
const UNKNOWN_COMMAND: i32 = 2;

/// The reason why a check gave no value. The text is safe for the terminal:
/// it never contains output of the guest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    #[error(transparent)]
    Status(#[from] StatusError),
    #[error(transparent)]
    InvalidReply(#[from] InvalidReply),
    #[error("the bdm of the machine has no command `bdm resources`; update it")]
    NoResources,
}

/// The value of a good check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Good<T> {
    pub value: T,
    /// The end of the check.
    pub at: Instant,
}

/// The result of the checks of one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckState<T> {
    /// No check ended.
    NotChecked,
    /// The last check was good.
    Current(Good<T>),
    /// The last check was good, but the overview was suspended after it.
    Stale(Good<T>),
    /// The last check failed. `last_good` is from an earlier check, so it is
    /// stale.
    Failed {
        error: CheckError,
        last_good: Option<Good<T>>,
    },
}

/// The agents of one target. All counts are zero when the project has no live
/// agents.
pub type TargetState = CheckState<AgentCounts>;

impl<T> CheckState<T> {
    /// The last good check, also when it is old.
    pub fn last_good(&self) -> Option<&Good<T>> {
        match self {
            Self::NotChecked => None,
            Self::Current(good) | Self::Stale(good) => Some(good),
            Self::Failed { last_good, .. } => last_good.as_ref(),
        }
    }
}

/// A source of one value, for example the agents of a target, with its checks.
#[derive(Debug)]
struct Source<T> {
    state: CheckState<T>,
    check: Check,
}

/// The next check of a source. There is never more than one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    /// The check starts at this time or, without a free place, after it.
    Due(Instant),
    Running,
}

impl<T> Source<T> {
    fn new(now: Instant) -> Self {
        Self {
            state: CheckState::NotChecked,
            check: Check::Due(now),
        }
    }

    fn is_checking(&self) -> bool {
        match self.check {
            Check::Due(at) => at <= Instant::now(),
            Check::Running => true,
        }
    }

    fn finish(&mut self, result: Result<T, CheckError>) {
        let now = Instant::now();
        self.check = Check::Due(now + CHECK_INTERVAL);
        let old = std::mem::replace(&mut self.state, CheckState::NotChecked);
        self.state = match result {
            Ok(value) => CheckState::Current(Good { value, at: now }),
            Err(error) => CheckState::Failed {
                error,
                last_good: match old {
                    CheckState::NotChecked => None,
                    CheckState::Current(good) | CheckState::Stale(good) => Some(good),
                    CheckState::Failed { last_good, .. } => last_good,
                },
            },
        };
    }

    fn refresh(&mut self, now: Instant) {
        if let Check::Due(at) = &mut self.check {
            *at = now.min(*at);
        }
    }

    fn suspend(&mut self, now: Instant) {
        if self.check == Check::Running {
            self.check = Check::Due(now);
        }
        self.state = match std::mem::replace(&mut self.state, CheckState::NotChecked) {
            CheckState::Current(good) => CheckState::Stale(good),
            state => state,
        };
    }
}

/// The oldest due time in `sources` and its index, when a check can start.
fn next_due<'a, T: 'a>(sources: impl Iterator<Item = &'a Source<T>>) -> Option<(Instant, usize)> {
    let mut running = 0;
    let mut next = None;
    for (index, source) in sources.enumerate() {
        match source.check {
            Check::Due(at) => next = next.into_iter().chain([(at, index)]).min(),
            Check::Running => running += 1,
        }
    }
    next.filter(|_| running < MAX_CHECKS)
}

/// One target of the overview.
#[derive(Debug)]
pub struct Row {
    target: Target,
    /// The index of its machine, and of its directory there.
    machine: usize,
    directory: usize,
    agents: Source<AgentCounts>,
}

impl Row {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn state(&self) -> &TargetState {
        &self.agents.state
    }

    /// A check runs, or it waits for a free place.
    pub fn is_checking(&self) -> bool {
        self.agents.is_checking()
    }

    /// The index of the machine in [`Overview::machines`].
    pub fn machine(&self) -> usize {
        self.machine
    }

    /// The file system of the directory of this target, from a sample of its
    /// machine.
    pub fn disk(&self, sample: &Resources) -> Option<Disk> {
        sample.disks.get(self.directory).copied().flatten()
    }
}

/// One machine with one target or more. Its values are checked once, and not
/// for each target.
#[derive(Debug)]
pub struct MachineRow {
    machine: Machine,
    /// The directories of the targets, each one time.
    directories: Vec<GuestDirectory>,
    resources: Source<Resources>,
    oom: OomWatch,
}

impl MachineRow {
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    pub fn resources(&self) -> &CheckState<Resources> {
        &self.resources.state
    }

    /// As [`Row::is_checking`], for the resources.
    pub fn is_checking(&self) -> bool {
        self.resources.is_checking()
    }

    /// The OOM kills that occurred while this overview was open.
    pub fn new_kills(&self) -> Option<NewKills> {
        self.oom.new_kills()
    }

    fn finish(&mut self, result: Result<Resources, CheckError>) {
        if let Ok(sample) = &result {
            self.oom.observe(sample.past.as_ref(), Instant::now());
        }
        self.resources.finish(result);
    }
}

/// The end of a check, with the index of its row or machine.
enum Ended {
    Agents(usize, Result<AgentCounts, CheckError>),
    Resources(usize, Box<Result<Resources, CheckError>>),
}

/// The targets and the machines with their states.
///
/// To close the overview, drop it. That cancels its checks in the same way as
/// [`Overview::suspend`].
pub struct Overview {
    transport: Arc<dyn Transport>,
    rows: Vec<Row>,
    machines: Vec<MachineRow>,
    probes: FuturesUnordered<BoxFuture<'static, Ended>>,
    suspended: bool,
}

impl Overview {
    /// Opens the overview. Each target and each machine is due for its first
    /// check.
    pub fn new(targets: Vec<Target>, transport: Arc<dyn Transport>) -> Self {
        let now = Instant::now();
        let mut machines: Vec<MachineRow> = Vec::new();
        let mut rows: Vec<Row> = Vec::new();
        for target in targets {
            let name = target.on_machine();
            let machine = index_or_push(
                &mut machines,
                |row| row.machine == name,
                || MachineRow {
                    machine: name.clone(),
                    directories: Vec::new(),
                    resources: Source::new(now),
                    oom: OomWatch::default(),
                },
            );
            let directory = index_or_push(
                &mut machines[machine].directories,
                |directory| *directory == target.directory,
                || target.directory.clone(),
            );
            rows.push(Row {
                target,
                machine,
                directory,
                agents: Source::new(now),
            });
        }
        rows.sort_by_key(|row| row.machine);
        Self {
            transport,
            rows,
            machines,
            probes: FuturesUnordered::new(),
            suspended: false,
        }
    }

    /// The rows. The targets of one machine are together. The machines, and the
    /// targets of each machine, are in the order of [`Overview::new`]. This
    /// order never changes.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The machines, in the order of the rows.
    pub fn machines(&self) -> &[MachineRow] {
        &self.machines
    }

    /// Runs the checks until the state of a row or of a machine changes.
    ///
    /// Use it as a branch of `tokio::select!` in the event loop: a cancelled
    /// call loses nothing, and the next call continues the checks. The future
    /// is never ready while the overview is suspended.
    pub async fn changed(&mut self) {
        loop {
            let next = self.start_due();
            tokio::select! {
                Some(ended) = self.probes.next() => {
                    match ended {
                        Ended::Agents(index, result) => self.rows[index].agents.finish(result),
                        Ended::Resources(index, result) => self.machines[index].finish(*result),
                    }
                    return;
                }
                () = async {
                    match next {
                        Some(at) => sleep_until(at).await,
                        None => pending().await,
                    }
                } => {}
            }
        }
    }

    /// Makes each target and each machine due now. A check that runs or waits
    /// does not get a second one.
    pub fn refresh(&mut self) {
        let now = Instant::now();
        for row in &mut self.rows {
            row.agents.refresh(now);
        }
        for machine in &mut self.machines {
            machine.resources.refresh(now);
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
            row.agents.suspend(now);
        }
        for machine in &mut self.machines {
            machine.resources.suspend(now);
        }
    }

    /// Continues after [`Overview::suspend`]. Each target and each machine is
    /// due now.
    pub fn resume(&mut self) {
        self.suspended = false;
        self.refresh();
    }

    /// Starts the checks that are due and have a free place. Returns the time
    /// of the next check.
    fn start_due(&mut self) -> Option<Instant> {
        if self.suspended {
            return None;
        }
        let now = Instant::now();
        let agents = loop {
            match next_due(self.rows.iter().map(|row| &row.agents)) {
                Some((at, index)) if at <= now => self.start_agents(index),
                next => break next,
            }
        };
        let resources = loop {
            match next_due(self.machines.iter().map(|row| &row.resources)) {
                Some((at, index)) if at <= now => self.start_resources(index),
                next => break next,
            }
        };
        agents.into_iter().chain(resources).map(|(at, _)| at).min()
    }

    fn start_agents(&mut self, index: usize) {
        let row = &mut self.rows[index];
        row.agents.check = Check::Running;
        let target = row.target.clone();
        let transport = Arc::clone(&self.transport);
        self.probes.push(Box::pin(async move {
            let result = match transport.status(&target, StatusLimits::default()).await {
                Ok(reply) => AgentCounts::parse(&reply).map_err(CheckError::from),
                Err(err) => Err(err.into()),
            };
            Ended::Agents(index, result)
        }));
    }

    fn start_resources(&mut self, index: usize) {
        let row = &mut self.machines[index];
        row.resources.check = Check::Running;
        let machine = row.machine.clone();
        let directories = row.directories.clone();
        let transport = Arc::clone(&self.transport);
        self.probes.push(Box::pin(async move {
            let limits = StatusLimits::default();
            let result = match transport.resources(&machine, &directories, limits).await {
                Ok(reply) => Resources::parse(&reply, directories.len()).map_err(CheckError::from),
                Err(StatusError::CommandFailed {
                    code: Some(UNKNOWN_COMMAND),
                    ..
                }) => Err(CheckError::NoResources),
                Err(err) => Err(err.into()),
            };
            Ended::Resources(index, Box::new(result))
        }));
    }
}

/// The index of the first item that `is_it` accepts, else of a new item.
fn index_or_push<T>(
    items: &mut Vec<T>,
    is_it: impl Fn(&T) -> bool,
    new: impl FnOnce() -> T,
) -> usize {
    items.iter().position(is_it).unwrap_or_else(|| {
        items.push(new());
        items.len() - 1
    })
}
