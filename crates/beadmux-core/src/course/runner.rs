//! One guest driver per voyage. The driver owns the transitions. The action
//! reports observations and references, never a command or a destination.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::check::is_value;
use super::{
    Action, CheckedStart, CourseError, CourseStore, Executor, Exhausted, Fact, FailureKind,
    Navpoint, Response, Result, StartInputs, StartSnapshot,
};
use crate::delegate::run::{lock, read_versioned, write_record};
use crate::delegate::{BeadState, StepCaller};
use crate::error::io_err;
use crate::runtime::Runtime;
use crate::slots::StartSlot;
use crate::{Flock, worktree};

const VERSION: u32 = 1;
const RECORD: &str = "progress.json";
const DRIVER: &str = "driver.lock";
const START_GRACE: TimeDelta = TimeDelta::seconds(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Starting,
    Running,
    Waiting,
    Failed,
    Decision,
    Interrupted,
    Completed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Next {
    Launch,
    Poll,
    Inspect,
    Ask,
    Stop,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Outcome {
    Passed(StartInputs),
    Failed(FailureKind, String),
    Waiting(String),
}

/// The first write is the intent. Polls keep the operation id and deadline.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub navpoint: String,
    pub number: u32,
    pub started_at: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
    pub operation: Uuid,
    pub outcome: Option<Outcome>,
    pub evidence: Vec<String>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub version: u32,
    pub id: String,
    pub operator: String,
    pub branch: Option<String>,
    pub simulation: bool,
    pub limits_minutes: BTreeMap<String, u32>,
    pub state: State,
    pub current: String,
    pub attempt: u32,
    pub next: Next,
    pub reason: Option<String>,
    pub outstanding: Option<Uuid>,
    pub updated_at: DateTime<Utc>,
    pub facts: StartInputs,
    pub attempts: Vec<Attempt>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Voyage {
    pub start: StartSnapshot,
    pub progress: Progress,
}

/// Only trusted adapters construct reports. Agent text is evidence.
pub struct Report {
    pub outcome: Outcome,
    pub evidence: Vec<String>,
}

pub trait Actions {
    fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        slot: Option<StartSlot>,
    ) -> impl Future<Output = Report> + Send;
    /// Observe the outstanding operation without launching it again.
    fn poll(&mut self, voyage: &Voyage, action: &Action) -> impl Future<Output = Report> + Send;
}

impl CourseStore {
    fn progress(&self, id: &str) -> Result<Option<Progress>> {
        let path = self.voyage_dir(id)?.join(RECORD);
        let value: Option<Progress> = read_versioned(&path, VERSION)?;
        if value.as_ref().is_some_and(|p| p.id != id) {
            return Err(CourseError::InvalidRecord(id.into()));
        }
        Ok(value)
    }

    fn save(&self, progress: &Progress) -> Result<()> {
        let path = self.voyage_dir(&progress.id)?.join(RECORD);
        Ok(write_record(&path, progress)?)
    }

    fn driver(&self, id: &str, write: bool) -> Result<Option<Flock>> {
        let path = self.voyage_dir(id)?.join(DRIVER);
        let file = File::options()
            .read(true)
            .write(write)
            .open(&path)
            .map_err(io_err("open", &path))?;
        let result = if write {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match result {
            Ok(()) => Ok(Some(Flock::new(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(io_err("lock", &path)(err).into()),
        }
    }

    /// Never create a lock on a read. If we can take the driver lock,
    /// read again in case the driver has just written its final result.
    fn observe(&self, id: &str) -> Result<Option<Progress>> {
        let Some(mut progress) = self.progress(id)? else {
            return Ok(None);
        };
        if progress.needs_driver()
            && let Some(_idle) = self.driver(id, false)?
        {
            progress = self
                .progress(id)?
                .ok_or_else(|| CourseError::UnknownVoyage(id.into()))?;
            if progress.needs_driver() {
                progress.interrupt("guest driver stopped");
            }
        }
        Ok(Some(progress))
    }

    pub fn status(&self, id: &str) -> Result<Voyage> {
        let start = self.snapshot(id)?;
        let progress = self
            .observe(id)?
            .ok_or_else(|| CourseError::UnknownVoyage(id.into()))?;
        Ok(Voyage { start, progress })
    }

    pub fn history(&self) -> Result<Vec<Voyage>> {
        let mut voyages = Vec::new();
        for start in self.snapshots()? {
            if let Some(progress) = self.observe(&start.id)? {
                voyages.push(Voyage { start, progress });
            }
        }
        Ok(voyages)
    }

    /// Beads reserved by voyages, including the binding of a Linear issue.
    pub fn owners(&self) -> Result<BTreeMap<String, String>> {
        self.reservations(Fact::Bead)
    }

    // Do not load the course library or keep past attempts in memory
    // while a manual start holds the workspace selection lock.
    fn reservations(&self, fact: Fact) -> Result<BTreeMap<String, String>> {
        let mut owners = BTreeMap::new();
        for id in self.voyage_ids()? {
            if let Some(p) = self.observe(&id)?
                && p.owns_issue()
                && let Some(issue) = p.facts.get(&fact)
            {
                owners.insert(issue.clone(), id);
            }
        }
        Ok(owners)
    }

    fn check_owner(&self, fact: Fact, issue: &str, own: Option<&str>) -> Result<()> {
        let busy = |owner| CourseError::Owned {
            issue: issue.into(),
            owner,
        };
        if let Some(owner) = self.reservations(fact)?.remove(issue)
            && Some(owner.as_str()) != own
        {
            return Err(busy(owner));
        }
        if fact == Fact::Bead
            && let Some(run) = self.runs.open_run()?
            && run.beads.get(issue).map_or_else(
                || run.scope.beads.iter().any(|id| id == issue),
                |entry| entry.state != BeadState::Manual,
            )
        {
            return Err(busy(run.id));
        }
        Ok(())
    }
}

impl Progress {
    fn needs_driver(&self) -> bool {
        matches!(self.state, State::Running | State::Waiting)
            || (self.state == State::Starting && Utc::now() - self.updated_at >= START_GRACE)
    }

    fn owns_issue(&self) -> bool {
        match self.state {
            State::Completed | State::Failed => false,
            State::Interrupted => !self.simulation,
            _ => true,
        }
    }

    fn interrupt(&mut self, reason: &str) {
        self.state = State::Interrupted;
        self.next = Next::Inspect;
        self.reason = Some(reason.into());
    }

    fn select(&mut self, id: &str) {
        self.current = id.into();
        self.attempt = 1 + self.attempts.iter().filter(|a| a.navpoint == id).count() as u32;
        self.next = Next::Launch;
        self.state = State::Running;
    }

    fn failure(&mut self, step: &Navpoint, kind: FailureKind, reason: &str) {
        let rules = &step.on_failure;
        let response = match kind {
            FailureKind::Trouble => &rules.trouble,
            FailureKind::Defect => &rules.defect,
        };
        self.reason = Some(reason.into());
        let ask = match response {
            Response::Ask => true,
            Response::Stop => false,
            Response::Retry { times } | Response::ReturnTo { times, .. } => {
                let failures = self
                    .attempts
                    .iter()
                    .filter(|a| {
                        a.navpoint == step.id
                            && matches!(a.outcome, Some(Outcome::Failed(k, _)) if k == kind)
                    })
                    .count();
                if failures <= times.unwrap_or_default() as usize {
                    self.select(match response {
                        Response::ReturnTo { navpoint, .. } => navpoint,
                        _ => &step.id,
                    });
                    return;
                }
                self.reason = Some(format!("{kind} budget exhausted: {reason}"));
                rules.exhausted == Exhausted::Ask
            }
        };
        (self.state, self.next) = if ask {
            (State::Decision, Next::Ask)
        } else {
            (State::Failed, Next::Stop)
        };
    }
}

/// Guest entry point for courses and standalone actions.
pub struct Runner<'a> {
    store: CourseStore,
    runtime: Option<&'a Runtime>,
}

impl<'a> Runner<'a> {
    #[cfg(test)]
    pub(super) fn for_tests(store: CourseStore) -> Self {
        Self {
            store,
            runtime: None,
        }
    }

    pub fn new(runtime: &'a Runtime) -> Self {
        Self {
            store: CourseStore::for_workspace(runtime.paths(), &runtime.options().workspace),
            runtime: Some(runtime),
        }
    }

    /// The selection lock orders a new owner with manual and delegated
    /// starts. Never hold it across an action or a wait.
    async fn reserve(&self, bead: Option<&str>) -> Result<crate::runtime::locks::FileLock> {
        match self.runtime {
            Some(runtime) => Ok(runtime.reserve_voyage(bead).await?),
            None => {
                self.store
                    .run(|store| {
                        Ok(crate::runtime::locks::lock(
                            &store.library_file().with_extension("select"),
                        )?)
                    })
                    .await
            }
        }
    }

    pub async fn begin(
        &self,
        caller: &StepCaller,
        operator: String,
        mut start: CheckedStart,
    ) -> Result<Voyage> {
        caller.check_operator("start a course")?;
        if start.course.publishes() {
            return Err(CourseError::Publication);
        }
        let (fact, issue) = match (
            start.inputs.get(&Fact::Bead),
            start.inputs.get(&Fact::LinearIssue),
        ) {
            (Some(id), None) => (Fact::Bead, id.clone()),
            (None, Some(key)) => (Fact::LinearIssue, key.to_ascii_uppercase()),
            _ => return Err(CourseError::Issue),
        };
        start.inputs.insert(fact, issue.clone());
        let branch = start
            .inputs
            .get(&Fact::Bead)
            .map(|id| worktree::default_branch(id));
        let current = start
            .course
            .navpoints
            .first()
            .ok_or(CourseError::Issue)?
            .id
            .clone();
        let selection = self
            .reserve(start.inputs.get(&Fact::Bead).map(String::as_str))
            .await?;
        let caller = caller.clone();
        self.store
            .run(move |store| {
                let _selection = selection;
                store.check_owner(fact, &issue, None)?;
                let start = store.record_start(&caller, start, Utc::now())?;
                let progress = Progress {
                    version: VERSION,
                    id: start.id.clone(),
                    operator,
                    branch,
                    simulation: true,
                    limits_minutes: start
                        .course
                        .navpoints
                        .iter()
                        .filter_map(|step| Some((step.id.clone(), step.time_limit()?)))
                        .collect(),
                    state: State::Starting,
                    current,
                    attempt: 1,
                    next: Next::Launch,
                    reason: None,
                    outstanding: None,
                    updated_at: start.started_at,
                    facts: start.inputs.clone(),
                    attempts: Vec::new(),
                };
                drop(lock(&store.voyage_dir(&start.id)?.join(DRIVER))?);
                store.save(&progress)?;
                Ok(Voyage { start, progress })
            })
            .await
    }

    /// A second driver can never consume the same intent. A dead driver may
    /// have had an effect, even when the last write was just before launch.
    pub async fn drive(
        &self,
        caller: &StepCaller,
        id: &str,
        actions: &mut impl Actions,
    ) -> Result<Voyage> {
        caller.check_operator("run a course")?;
        let key = id.to_owned();
        let (voyage, lock) = self
            .store
            .run(move |store| {
                let driver = store
                    .driver(&key, true)?
                    .ok_or_else(|| CourseError::Busy(key.clone()))?;
                let voyage = store.status(&key)?;
                Ok((voyage, driver))
            })
            .await?;
        let driver = Driver {
            runner: self,
            lock: Arc::new(lock),
        };
        driver.run(voyage, actions).await
    }
}

// A blocking write can outlive a cancelled async task. Keep the driver
// lock until that write has also finished.
struct Driver<'a> {
    runner: &'a Runner<'a>,
    lock: Arc<Flock>,
}

impl Driver<'_> {
    async fn run(&self, mut voyage: Voyage, actions: &mut impl Actions) -> Result<Voyage> {
        let id = voyage.start.id.clone();
        if !voyage.progress.simulation
            || voyage.start.course.publishes()
            || !voyage.start.course.problems().is_empty()
            || (voyage.progress.state == State::Starting
                && (voyage.progress.attempt != 1
                    || voyage.progress.current != voyage.start.course.navpoints[0].id
                    || !voyage.progress.attempts.is_empty()
                    || voyage.progress.outstanding.is_some()
                    || voyage.progress.facts != voyage.start.inputs))
        {
            return Err(CourseError::InvalidRecord(id.clone()));
        }
        if voyage.progress.needs_driver() {
            voyage
                .progress
                .interrupt("previous driver stopped; inspect its last operation");
            self.persist(&mut voyage).await?;
        }
        if voyage.progress.state != State::Starting {
            return Ok(voyage);
        }
        loop {
            let step = voyage
                .start
                .course
                .navpoint(&voyage.progress.current)
                .ok_or_else(|| CourseError::InvalidRecord(id.clone()))?;
            let action = step
                .def
                .action()
                .ok_or_else(|| CourseError::InvalidRecord(id.clone()))?;
            if !action
                .needs
                .iter()
                .all(|fact| voyage.progress.facts.contains_key(fact))
            {
                voyage.progress.interrupt("a required fact is missing");
                self.persist(&mut voyage).await?;
                break;
            }
            let &minutes = voyage
                .progress
                .limits_minutes
                .get(&step.id)
                .ok_or_else(|| CourseError::InvalidRecord(id.clone()))?;
            let deadline = Utc::now() + TimeDelta::minutes(i64::from(minutes));
            let slot = self.wait_for_slot(&mut voyage, action, deadline).await?;
            if voyage.progress.state == State::Interrupted {
                break;
            }
            self.attempt(&mut voyage, action, actions, slot, deadline)
                .await?;
            if voyage.progress.state != State::Running {
                break;
            }
        }
        Ok(voyage)
    }

    async fn wait_for_slot(
        &self,
        voyage: &mut Voyage,
        action: &Action,
        deadline: DateTime<Utc>,
    ) -> Result<Option<StartSlot>> {
        let Some(runtime) = self
            .runner
            .runtime
            .filter(|_| matches!(action.executor, Executor::Agent(_)))
        else {
            return Ok(None);
        };
        loop {
            let full = match runtime.try_slot(0).await {
                Ok(slot) => return Ok(Some(slot)),
                Err(full) => full,
            };
            let reason = full.to_string();
            if voyage.progress.reason.as_ref() != Some(&reason)
                || voyage.progress.state != State::Waiting
            {
                voyage.progress.state = State::Waiting;
                voyage.progress.reason = Some(reason);
                self.persist(voyage).await?;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            if Utc::now() >= deadline {
                voyage
                    .progress
                    .interrupt("slot wait reached the time limit");
                self.persist(voyage).await?;
                return Ok(None);
            }
        }
    }

    async fn attempt(
        &self,
        voyage: &mut Voyage,
        action: &Action,
        actions: &mut impl Actions,
        slot: Option<StartSlot>,
        deadline: DateTime<Utc>,
    ) -> Result<()> {
        let p = &mut voyage.progress;
        let operation = Uuid::new_v4();
        p.attempts.push(Attempt {
            navpoint: p.current.clone(),
            number: p.attempt,
            operation,
            started_at: Utc::now(),
            deadline,
            outcome: None,
            evidence: Vec::new(),
            finished_at: None,
        });
        p.outstanding = Some(operation);
        p.next = Next::Poll;
        let mut first = true;
        let mut slot = slot;
        loop {
            voyage.progress.state = State::Running;
            voyage.progress.reason = None;
            self.persist(voyage).await?;
            let remaining = (deadline - Utc::now()).to_std().unwrap_or_default();
            if remaining.is_zero() {
                break;
            }
            let run = async {
                if first {
                    actions.launch(voyage, action, slot.take()).await
                } else {
                    actions.poll(voyage, action).await
                }
            };
            let Ok(report) = tokio::time::timeout(remaining, run).await else {
                break;
            };
            self.record(voyage, action, report).await?;
            if voyage.progress.state != State::Waiting {
                return Ok(());
            }
            first = false;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        voyage.progress.interrupt("operation timed out");
        self.persist(voyage).await
    }

    async fn persist(&self, voyage: &mut Voyage) -> Result<()> {
        voyage.progress.updated_at = Utc::now();
        let progress = voyage.progress.clone();
        let lock = self.lock.clone();
        self.runner
            .store
            .run(move |store| {
                let _lock = lock;
                store.save(&progress)
            })
            .await
    }

    async fn reserve_binding(
        &self,
        bead: String,
        voyage: String,
    ) -> Result<crate::runtime::locks::FileLock> {
        let guard = self.runner.reserve(Some(&bead)).await?;
        self.runner
            .store
            .run(move |store| {
                store.check_owner(Fact::Bead, &bead, Some(&voyage))?;
                Ok(guard)
            })
            .await
    }

    async fn record(&self, voyage: &mut Voyage, action: &Action, report: Report) -> Result<()> {
        let p = &mut voyage.progress;
        let attempt = p
            .attempts
            .last_mut()
            .ok_or_else(|| CourseError::InvalidRecord(p.id.clone()))?;
        for reference in report.evidence {
            if !attempt.evidence.contains(&reference) {
                attempt.evidence.push(reference);
            }
        }
        let outcome = match report.outcome {
            Outcome::Passed(values)
                if values.len() != action.gives.len()
                    || values.iter().any(|(&fact, value)| {
                        !action.gives.contains(&fact) || !is_value(fact, value)
                    }) =>
            {
                Outcome::Failed(FailureKind::Trouble, "invalid action outputs".into())
            }
            outcome => outcome,
        };
        attempt.outcome = Some(outcome.clone());
        if let Outcome::Waiting(reason) = outcome {
            p.state = State::Waiting;
            p.reason = Some(reason);
            return self.persist(voyage).await;
        }
        let mut selection = None;
        if let Outcome::Passed(values) = &outcome
            && let Some(bead) = values.get(&Fact::Bead)
        {
            let reserve = self.reserve_binding(bead.clone(), p.id.clone()).await;
            match reserve {
                Ok(guard) => selection = Some(guard),
                Err(error) => {
                    p.interrupt(&error.to_string());
                    return self.persist(voyage).await;
                }
            }
            p.branch = Some(worktree::default_branch(bead));
        }
        attempt.finished_at = Some(Utc::now());
        p.outstanding = None;
        let steps = &voyage.start.course.navpoints;
        let index = steps
            .iter()
            .position(|s| s.id == p.current)
            .ok_or_else(|| CourseError::InvalidRecord(p.id.clone()))?;
        let before = p.facts.keys().copied().collect();
        let after = match outcome {
            Outcome::Passed(values) => {
                p.facts.extend(values);
                if let Some(step) = steps.get(index + 1) {
                    p.select(&step.id);
                } else {
                    p.state = State::Completed;
                    p.next = Next::Stop;
                }
                action.after_success(&before)
            }
            Outcome::Failed(kind, reason) => {
                p.failure(&steps[index], kind, &reason);
                action.after_failure(&before)
            }
            Outcome::Waiting(_) => return Err(CourseError::InvalidRecord(p.id.clone())),
        };
        p.facts.retain(|fact, _| after.contains(fact));
        self.persist(voyage).await?;
        drop(selection);
        Ok(())
    }
}
