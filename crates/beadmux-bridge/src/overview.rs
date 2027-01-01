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

use crate::capacity::{self, Account, Capacity, Shared};
use crate::clock::{Clock, Moment};
use crate::config::{Accounts, GuestDirectory, Machine, Provider, Target};
use crate::guest::UNKNOWN_COMMAND;
use crate::resources::{Disk, NewKills, OomWatch, Resources};
use crate::runs::Runs;
use crate::summary::{Agents, BeadCounts, InvalidReply};
use crate::transport::{
    LimitsFrom, RunsFrom, RunsReply, StatusError, StatusLimits, StatusReply, Transport,
};

/// The time from the end of a check to the next check of the same target or
/// machine.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// The time between two reads of the usage limits of a machine while the list
/// shows. The limits change slowly, and the list shows only a count of them.
pub const LIMITS_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The same while the Capacity view shows, and the least time between two
/// questions to Codex for one account. `bdm` in a guest has the same time.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(60);

/// The time limit of a question to Codex. `bdm` in the guest waits up to 25
/// seconds for a different question to end, or up to 22 for the answer.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(50);

/// The maximum number of questions to Codex at the same time. The other places
/// stay free for the reads of the stored limits.
const MAX_ASKS: usize = 4;

/// The time after which the count of the agents that work is old, also when
/// the machine answers.
const COUNT_AGE: Duration = Duration::from_secs(120);

/// The time without a good check after which a source is slow. A check starts
/// each 15 seconds and ends after 10 seconds, so one check is missed or late.
pub const SLOW: Duration = Duration::from_secs(30);

/// The time without a good check after which a source is unresponsive.
pub const UNRESPONSIVE: Duration = Duration::from_secs(60);

/// The maximum number of checks of one kind at the same time. When this number
/// of targets hang, the other targets wait until one of these checks has its
/// timeout. The checks of the machines have their own places, so they never
/// delay a target.
pub const MAX_CHECKS: usize = 8;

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
    #[error("update bdm in the guest")]
    NoBeadCounts,
    #[error("update bdm in the guest")]
    NoRuns,
    #[error("update bdm in the guest")]
    NoCapacity,
}

impl CheckError {
    /// The check got no answer, so the next one can be good. Each other error
    /// is a definite reason.
    fn is_silence(&self) -> bool {
        matches!(
            self,
            Self::Status(StatusError::TimedOut | StatusError::Unavailable { .. })
        )
    }
}

/// The value of a good check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Good<T> {
    pub value: T,
    /// The end of the check.
    pub at: Moment,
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
pub type TargetState = CheckState<Agents>;

/// What the checks of a source tell now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition<'a> {
    /// The last good check, or the start of the checks, is not long ago.
    Fresh,
    /// No good check since [`SLOW`].
    Slow,
    /// No good check since [`UNRESPONSIVE`].
    Unresponsive,
    /// The last check failed with a definite reason.
    Failed(&'a CheckError),
}

/// A source for the screen.
#[derive(Debug)]
pub struct Reading<'a, T> {
    pub condition: Condition<'a>,
    /// The last good check, also when it is old.
    pub last_good: Option<&'a Good<T>>,
    /// `last_good` tells the state now. A value from before a guest had the
    /// terminal is not current until the next good check.
    pub is_current: bool,
}

impl<T> Reading<'_, T> {
    /// The source answers, perhaps slowly.
    pub fn is_answering(&self) -> bool {
        matches!(self.condition, Condition::Fresh | Condition::Slow)
    }
}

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

/// The results of the checks of one value, for example the agents of a target.
#[derive(Debug)]
struct Record<T> {
    state: CheckState<T>,
    /// The start of the checks: the start of the overview or the last return
    /// from a guest.
    since: Instant,
}

/// A record with its own checks.
#[derive(Debug)]
struct Source<T> {
    record: Record<T>,
    check: Check,
}

/// The next check of a source. There is never more than one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    /// The check starts at this time or, without a free place, after it.
    Due(Instant),
    Running,
}

impl<T> Record<T> {
    fn new(now: Instant) -> Self {
        Self {
            state: CheckState::NotChecked,
            since: now,
        }
    }

    fn reading(&self) -> Reading<'_, T> {
        let last_good = self.state.last_good();
        let since = last_good.map_or(self.since, |good| good.at.at.max(self.since));
        let condition = match &self.state {
            CheckState::Failed { error, .. } if !error.is_silence() => Condition::Failed(error),
            _ if since.elapsed() >= UNRESPONSIVE => Condition::Unresponsive,
            _ if since.elapsed() >= SLOW => Condition::Slow,
            _ => Condition::Fresh,
        };
        let mut reading = Reading {
            condition,
            last_good,
            is_current: false,
        };
        reading.is_current = reading.is_answering()
            && match &self.state {
                CheckState::Current(_) => true,
                CheckState::Failed { .. } => last_good.is_some_and(|good| good.at.at >= self.since),
                CheckState::NotChecked | CheckState::Stale(_) => false,
            };
        reading
    }

    fn finish(&mut self, result: Result<T, CheckError>, now: Moment) {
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

    fn suspend(&mut self) {
        self.state = match std::mem::replace(&mut self.state, CheckState::NotChecked) {
            CheckState::Current(good) => CheckState::Stale(good),
            state => state,
        };
    }
}

impl<T> Source<T> {
    fn new(now: Instant) -> Self {
        Self {
            record: Record::new(now),
            check: Check::Due(now),
        }
    }

    /// Ends the check. The next one starts after `interval`.
    fn finish(&mut self, result: Result<T, CheckError>, now: Moment, interval: Duration) {
        self.check = Check::Due(now.at + interval);
        self.record.finish(result, now);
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
        self.record.suspend();
    }

    fn resume(&mut self, now: Instant) {
        self.record.since = now;
        self.refresh(now);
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
    agents: Source<Agents>,
    /// From the same checks as the agents.
    beads: Record<BeadCounts>,
    runs: Record<Runs>,
    /// What the guest knows, until the operator can have updated it.
    runs_from: RunsFrom,
}

impl Row {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn state(&self) -> &TargetState {
        &self.agents.record.state
    }

    pub fn reading(&self) -> Reading<'_, Agents> {
        self.agents.record.reading()
    }

    pub fn beads(&self) -> &CheckState<BeadCounts> {
        &self.beads.state
    }

    pub fn beads_reading(&self) -> Reading<'_, BeadCounts> {
        self.beads.reading()
    }

    /// The reason why the last check gave the agents, but no bead counts.
    pub fn beads_error(&self) -> Option<&CheckError> {
        self.own_error(&self.beads)
    }

    pub fn runs(&self) -> &CheckState<Runs> {
        &self.runs.state
    }

    pub fn runs_reading(&self) -> Reading<'_, Runs> {
        self.runs.reading()
    }

    /// The reason why the last check gave the agents, but no runs.
    pub fn runs_error(&self) -> Option<&CheckError> {
        self.own_error(&self.runs)
    }

    fn own_error<'a, T>(&self, record: &'a Record<T>) -> Option<&'a CheckError> {
        match (&self.agents.record.state, &record.state) {
            (CheckState::Failed { .. }, _) => None,
            (_, CheckState::Failed { error, .. }) => Some(error),
            _ => None,
        }
    }

    /// The number of things that need the operator: each run one time, and
    /// each waiting agent without a run. Zero when the target does not answer.
    pub fn attention(&self) -> u64 {
        let reading = self.reading();
        let Some(good) = reading.last_good.filter(|_| reading.is_answering()) else {
            return 0;
        };
        let waiting = good.value.all().waiting as u64;
        match self.current_runs() {
            Some(runs) if runs.at == good.at => runs.value.attention(),
            // The runs of an earlier check do not know a new waiting agent.
            Some(runs) => runs.value.attention().max(waiting),
            None => waiting,
        }
    }

    /// An agent or a run needs the operator now.
    pub fn needs_operator(&self) -> bool {
        let is_current = self.reading().is_current || self.current_runs().is_some();
        is_current && self.attention() > 0
    }

    fn current_runs(&self) -> Option<&Good<Runs>> {
        let reading = self.runs.reading();
        reading.last_good.filter(|_| reading.is_current)
    }

    fn finish(&mut self, result: Result<Counted, CheckError>, now: Moment) {
        let (agents, beads, runs) = match result {
            Ok(counted) => {
                self.runs_from = counted.runs_from.unwrap_or(self.runs_from);
                (Ok(counted.agents), counted.beads, counted.runs)
            }
            Err(error) => (Err(error.clone()), Err(error.clone()), Err(error)),
        };
        self.agents.finish(agents, now, CHECK_INTERVAL);
        self.beads.finish(beads, now);
        self.runs.finish(runs, now);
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
    capacity: Source<Capacity>,
    /// The start or the end of the last question to Codex.
    asked: Option<Instant>,
    is_asking: bool,
    accounts: Accounts,
}

impl MachineRow {
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    pub fn resources(&self) -> &CheckState<Resources> {
        &self.resources.record.state
    }

    pub fn reading(&self) -> Reading<'_, Resources> {
        self.resources.record.reading()
    }

    /// The OOM kills that occurred while this overview was open.
    pub fn new_kills(&self) -> Option<NewKills> {
        self.oom.new_kills()
    }

    pub fn capacity(&self) -> &CheckState<Capacity> {
        &self.capacity.record.state
    }

    /// The machine asks Codex for new limits now.
    pub fn is_asking(&self) -> bool {
        self.is_asking
    }

    /// The count of the agents that work tells the state now.
    pub fn is_count_current(&self) -> bool {
        let is_recent = |good: &Good<Capacity>| good.at.elapsed() < COUNT_AGE;
        matches!(self.capacity(), CheckState::Current(good) if is_recent(good))
            && self.reading().is_answering()
    }

    fn finish(&mut self, result: Result<Resources, CheckError>, now: Moment) {
        if let Ok(sample) = &result {
            self.oom.observe(sample.past.as_ref(), now);
        }
        self.resources.finish(result, now, CHECK_INTERVAL);
    }

    fn finish_limits(
        &mut self,
        result: Result<Capacity, CheckError>,
        now: Moment,
        interval: Duration,
    ) {
        if std::mem::take(&mut self.is_asking) {
            self.asked = Some(now.at);
        }
        self.capacity.finish(result, now, interval);
    }
}

/// The values of a good check of a target. The bead counts and the runs can be
/// absent.
struct Counted {
    agents: Agents,
    beads: Result<BeadCounts, CheckError>,
    runs: Result<Runs, CheckError>,
    /// Set when this check found a command that the guest does not know.
    runs_from: Option<RunsFrom>,
}

/// The end of a check, with the index of its row or machine.
enum Ended {
    Target(usize, Box<Result<Counted, CheckError>>),
    Resources(usize, Box<Result<Resources, CheckError>>),
    Limits(usize, Box<Result<Capacity, CheckError>>),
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
    /// The Capacity view shows.
    watches_limits: bool,
    clock: Clock,
}

impl Overview {
    /// Opens the overview. Each target and each machine is due for its first
    /// check.
    pub fn new(targets: Vec<Target>, transport: Arc<dyn Transport>, clock: Clock) -> Self {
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
                    capacity: Source::new(now),
                    asked: None,
                    is_asking: false,
                    accounts: target.accounts.clone(),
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
                beads: Record::new(now),
                runs: Record::new(now),
                runs_from: RunsFrom::Any,
            });
        }
        rows.sort_by_key(|row| row.machine);
        Self {
            transport,
            rows,
            machines,
            probes: FuturesUnordered::new(),
            suspended: false,
            watches_limits: false,
            clock,
        }
    }

    /// The rows. The targets of one machine are together. The machines, and the
    /// targets of each machine, are in the order of [`Overview::new`]. This
    /// order never changes.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The next row after `selected` that needs the operator, from the start
    /// again after the last one.
    pub fn next_waiting(&self, selected: usize) -> Option<usize> {
        let count = self.rows.len();
        let next = (1..=count).map(|step| (selected + step) % count);
        next.into_iter()
            .find(|index| self.rows[*index].needs_operator())
    }

    /// The machines, in the order of the rows.
    pub fn machines(&self) -> &[MachineRow] {
        &self.machines
    }

    /// The accounts of `provider`, with the indexes of their machines.
    pub fn accounts(&self, provider: Provider) -> Vec<Account<'_>> {
        let names = self.machines.iter().map(|row| row.accounts.get(provider));
        capacity::accounts(provider, names)
    }

    /// The limits of `account` now, from the last good reply of each of its
    /// machines. Also a machine that stopped can have the latest value.
    pub fn limits(&self, account: &Account<'_>) -> Shared<'_> {
        let sources: Vec<_> = account
            .machines
            .iter()
            .filter_map(|index| {
                let row = &self.machines[*index];
                let good = row.capacity().last_good()?;
                Some(capacity::Source {
                    machine: &row.machine,
                    capacity: &good.value,
                    since: good.at.elapsed(),
                })
            })
            .collect();
        capacity::merge(account.provider, &sources)
    }

    /// Tells whether the Capacity view shows. Then the limits are read at once
    /// and more often, and one machine of each account asks Codex.
    pub fn watch_limits(&mut self, watch: bool) {
        if watch && !self.watches_limits {
            let now = Instant::now();
            for machine in &mut self.machines {
                machine.capacity.refresh(now);
            }
        }
        self.watches_limits = watch;
    }

    /// The clock of the host.
    pub fn clock(&self) -> &Clock {
        &self.clock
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
                    let now = Moment::now(&self.clock);
                    match ended {
                        Ended::Target(index, result) => self.rows[index].finish(*result, now),
                        Ended::Resources(index, result) => self.machines[index].finish(*result, now),
                        Ended::Limits(index, result) => {
                            let interval = self.limits_interval();
                            self.machines[index].finish_limits(*result, now, interval);
                        }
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
    /// does not get a second one. An older guest gets the question for its runs
    /// again, because the operator can have updated it.
    pub fn refresh(&mut self) {
        let now = Instant::now();
        for row in &mut self.rows {
            row.runs_from = RunsFrom::Any;
            row.agents.refresh(now);
        }
        for machine in &mut self.machines {
            machine.resources.refresh(now);
            machine.capacity.refresh(now);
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
            row.beads.suspend();
            row.runs.suspend();
        }
        for machine in &mut self.machines {
            machine.resources.suspend(now);
            machine.capacity.suspend(now);
            machine.is_asking = false;
        }
    }

    /// Continues after [`Overview::suspend`]. Each target and each machine is
    /// due now. The time without a good check starts again, because there were
    /// no checks.
    pub fn resume(&mut self) {
        self.suspended = false;
        let now = Instant::now();
        for row in &mut self.rows {
            row.agents.resume(now);
            row.beads.since = now;
            row.runs.since = now;
            row.runs_from = RunsFrom::Any;
        }
        for machine in &mut self.machines {
            machine.resources.resume(now);
            machine.capacity.resume(now);
        }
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
                Some((at, index)) if at <= now => self.start_target(index),
                next => break next,
            }
        };
        let resources = loop {
            match next_due(self.machines.iter().map(|row| &row.resources)) {
                Some((at, index)) if at <= now => self.start_resources(index),
                next => break next,
            }
        };
        let limits = loop {
            match next_due(self.machines.iter().map(|row| &row.capacity)) {
                Some((at, index)) if at <= now => self.start_limits(index, LimitsFrom::Store),
                next => break next,
            }
        };
        // The stored limits are first: they come at once, and they tell which
        // machines answer.
        let ask = loop {
            match self.next_ask(now) {
                Some((at, index)) if at <= now => self.start_limits(index, LimitsFrom::Providers),
                next => break next,
            }
        };
        let next = [agents, resources, limits, ask].into_iter().flatten();
        next.map(|(at, _)| at).min()
    }

    fn start_target(&mut self, index: usize) {
        let row = &mut self.rows[index];
        row.agents.check = Check::Running;
        let target = row.target.clone();
        let from = row.runs_from;
        let transport = Arc::clone(&self.transport);
        self.probes.push(Box::pin(async move {
            let reply = transport.status(&target, from, StatusLimits::default());
            let result = match reply.await {
                Ok(reply) => counted(reply, from),
                Err(err) => Err(err.into()),
            };
            Ended::Target(index, Box::new(result))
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

    fn limits_interval(&self) -> Duration {
        if self.watches_limits {
            WATCH_INTERVAL
        } else {
            LIMITS_INTERVAL
        }
    }

    /// The next question to Codex and its machine: one machine for each
    /// account, and only while the Capacity view shows.
    fn next_ask(&self, now: Instant) -> Option<(Instant, usize)> {
        let cannot_ask = |index: usize| {
            let good = self.machines[index].capacity().last_good();
            !good.is_some_and(|good| good.value.can_ask(Provider::Codex))
        };
        let asks = self.machines.iter().filter(|row| row.is_asking).count();
        if !self.watches_limits || asks >= MAX_ASKS {
            return None;
        }
        let accounts = self.accounts(Provider::Codex).into_iter();
        let next = accounts.filter_map(|account| {
            let machines = account.machines.iter().map(|index| &self.machines[*index]);
            // The reads tell which machine has the login, so all of them end first.
            let mut checks = machines.clone().map(|row| row.capacity.check);
            if checks.any(|check| !matches!(check, Check::Due(at) if at > now)) {
                return None;
            }
            let last = machines.filter_map(|row| row.asked).max();
            let at = last.map_or(now, |last| last + WATCH_INTERVAL);
            // A login that works is first. Then the machines take turns.
            let index = account
                .machines
                .into_iter()
                .filter(|index| {
                    let state = self.machines[*index].capacity();
                    matches!(state, CheckState::Current(_))
                })
                .min_by_key(|index| (cannot_ask(*index), self.machines[*index].asked))?;
            // The accounts with a login do not wait for the others.
            Some((at.max(now), cannot_ask(index), index))
        });
        next.min().map(|(at, _, index)| (at, index))
    }

    /// Reads the limits of a machine. A question to Codex also gives the stored
    /// limits, so it takes the place of a read.
    fn start_limits(&mut self, index: usize, from: LimitsFrom) {
        let row = &mut self.machines[index];
        row.capacity.check = Check::Running;
        let mut limits = StatusLimits::default();
        if from == LimitsFrom::Providers {
            row.is_asking = true;
            row.asked = Some(Instant::now());
            limits.timeout = ASK_TIMEOUT;
        }
        let machine = row.machine.clone();
        let directories = row.directories.clone();
        let transport = Arc::clone(&self.transport);
        self.probes.push(Box::pin(async move {
            let reply = transport.capacity(&machine, &directories, from, limits);
            let result = match reply.await {
                Ok(reply) => Capacity::parse(&reply).map_err(CheckError::from),
                Err(StatusError::CommandFailed {
                    code: Some(UNKNOWN_COMMAND),
                    ..
                }) => Err(CheckError::NoCapacity),
                Err(err) => Err(err.into()),
            };
            Ended::Limits(index, Box::new(result))
        }));
    }
}

/// The values of `reply` to a request with `from`.
fn counted(reply: StatusReply, from: RunsFrom) -> Result<Counted, CheckError> {
    let agents = Agents::parse(&reply.agents)?;
    let beads = match reply.beads {
        Ok(beads) => BeadCounts::parse(&beads).map_err(CheckError::from),
        Err(StatusError::CommandFailed {
            code: Some(UNKNOWN_COMMAND),
            ..
        }) => Err(CheckError::NoBeadCounts),
        Err(err) => Err(err.into()),
    };
    let known = match &reply.runs {
        Ok(RunsReply::Voyages(_)) => RunsFrom::Voyages,
        Ok(RunsReply::Unsupported) => RunsFrom::Nothing,
        Ok(RunsReply::Runs(_)) | Err(_) => from,
    };
    let runs = match reply.runs {
        Ok(RunsReply::Runs(runs)) => Runs::parse(&runs, &reply.agents).map_err(CheckError::from),
        Ok(RunsReply::Voyages(old)) => {
            Runs::parse_voyages(&old, &reply.agents).map_err(CheckError::from)
        }
        Ok(RunsReply::Unsupported) => Err(CheckError::NoRuns),
        Err(err) => Err(err.into()),
    };
    Ok(Counted {
        agents,
        beads,
        runs,
        // Without news, a refresh during the check keeps its effect.
        runs_from: (known != from).then_some(known),
    })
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
