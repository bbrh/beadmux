//! One guest driver per voyage. The driver owns the transitions. The action
//! reports observations and references, never a command or a destination.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::sync::Arc;
use std::time::Duration;

use beadmux_beads::BdCli;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::check::is_value;
use super::control::{Hold, HoldKind};
use super::plan::PlanChange;
use super::publish::Permission;
use super::question::{self, Cause, Choice, Place, Question, Reply, Revision, Taken};
use super::{
    Action, CheckedStart, Course, CourseError, CourseStore, Executor, Exhausted, Fact, FailureKind,
    Navpoint, Response, Result, StartInputs, StartSnapshot,
};
use crate::decisions::{Backend, DecisionError, Decisions};
use crate::delegate::run::{lock, read_versioned, write_record};
use crate::delegate::{BeadState, StepCaller};
use crate::error::io_err;
use crate::runtime::Runtime;
use crate::slots::StartSlot;
use crate::{Flock, worktree};

/// Version 2 has the question, the decisions and the sessions. Version 3 has
/// [`Outcome::Held`]. Version 4 has the changes of the steps.
const VERSION: u32 = 4;
const RECORD: &str = "progress.json";
const DRIVER: &str = "driver.lock";
const START_GRACE: TimeDelta = TimeDelta::seconds(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Starting,
    /// A new driver continues the voyage.
    Resuming,
    Running,
    Waiting,
    /// The operator paused the voyage before the next launch.
    Paused,
    Failed,
    Decision,
    Interrupted,
    /// The operator has the remaining work. This state is final.
    HandedOff,
    Completed,
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Starting => "starting",
            Self::Resuming => "resuming",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Decision => "decision",
            Self::Interrupted => "interrupted",
            Self::HandedOff => "handed-off",
            Self::Completed => "completed",
        })
    }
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
    /// The agent session with this name shows a dialog of its provider. Only
    /// the operator answers it, in the session.
    Dialog(String),
    /// Only the operator can continue, whatever the failure rules tell. For
    /// example, the worker is gone or its branch changed.
    Held(String),
    /// The action had a result for an old issue or an old commit. Only the
    /// runner gives this outcome.
    Rejected(String),
}

impl Outcome {
    pub(super) fn is_wait(&self) -> bool {
        matches!(self, Self::Waiting(_) | Self::Dialog(_))
    }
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
    /// The agent session of the operation.
    #[serde(default)]
    pub session: Option<String>,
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
    /// The fingerprint of the bead that the completed work is for.
    #[serde(default)]
    pub issue: Option<String>,
    /// The open question.
    #[serde(default)]
    pub question: Option<Question>,
    /// The questions with an applied answer, the oldest first. The text of
    /// the last one is a note for the next attempt.
    #[serde(default)]
    pub decisions: Vec<Question>,
    /// The changes of the remaining steps, the oldest first. The last one has
    /// the present course ([`Voyage::course`]).
    #[serde(default)]
    pub plans: Vec<PlanChange>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Voyage {
    pub start: StartSnapshot,
    pub progress: Progress,
    /// The request of the operator. An action that runs can continue.
    pub hold: Option<Hold>,
}

/// Only trusted adapters construct reports. Agent text is evidence.
pub struct Report {
    pub outcome: Outcome,
    pub evidence: Vec<String>,
    /// The agent session of the operation.
    pub session: Option<String>,
}

/// One thing that an adapter looked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Found {
    /// The adapter looked, and the thing does not exist.
    No,
    Yes(String),
    /// The adapter cannot tell. The text gives the reason.
    Unknown(String),
}

/// What an operation left after its driver stopped.
pub struct Observed {
    /// The live agent session or check process of this operation. An idle
    /// session is a live one, and never a result. A session that ended
    /// without a result is `Unknown`.
    pub session: Found,
    /// The effect outside the session: the bead, the commit, the pushed
    /// branch or the pull request.
    pub effect: Found,
    /// The stored result of exactly this operation.
    pub result: Option<Report>,
}

/// The adapter of the actions. Each method selects the action with
/// [`Action::kind`].
pub trait Actions {
    fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        slot: Option<StartSlot>,
    ) -> impl Future<Output = Report> + Send;
    /// Observe the outstanding operation without launching it again.
    fn poll(&mut self, voyage: &Voyage, action: &Action) -> impl Future<Output = Report> + Send;
    /// The reconciliation hook: compare the outstanding operation with the
    /// real bead, session, commit and remote records. It changes nothing. The
    /// runner decides what follows ([`Observed`]).
    fn observe(
        &mut self,
        voyage: &Voyage,
        action: &Action,
    ) -> impl Future<Output = Observed> + Send;
    /// The bead and the branch now. A bead that is gone and a failed read are
    /// errors. A closed bead is not: the worker closes it before the review.
    fn revision(
        &mut self,
        voyage: &Voyage,
    ) -> impl Future<Output = Result<Revision, String>> + Send;
}

impl CourseStore {
    pub(super) fn progress(&self, id: &str) -> Result<Option<Progress>> {
        let path = self.voyage_dir(id)?.join(RECORD);
        let value: Option<Progress> = read_versioned(&path, VERSION)?;
        if value.as_ref().is_some_and(|p| p.id != id) {
            return Err(CourseError::InvalidRecord(id.into()));
        }
        Ok(value)
    }

    pub(super) fn save(&self, progress: &Progress) -> Result<()> {
        let path = self.voyage_dir(&progress.id)?.join(RECORD);
        let progress = Progress {
            version: VERSION,
            ..progress.clone()
        };
        Ok(write_record(&path, &progress)?)
    }

    pub(super) fn driver(&self, id: &str, write: bool) -> Result<Option<Flock>> {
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
    fn observe(&self, id: &str) -> Result<Option<(Progress, Option<Hold>)>> {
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
        let hold = self.hold(id)?;
        if hold.as_ref().is_some_and(Hold::is_hand_off)
            && !progress.is_active()
            && !matches!(progress.state, State::Completed | State::Failed)
        {
            progress.hand_off();
        }
        Ok(Some((progress, hold)))
    }

    pub fn status(&self, id: &str) -> Result<Voyage> {
        let start = self.snapshot(id)?;
        let (progress, hold) = self
            .observe(id)?
            .ok_or_else(|| CourseError::UnknownVoyage(id.into()))?;
        Ok(Voyage {
            start,
            progress,
            hold,
        })
    }

    pub fn history(&self) -> Result<Vec<Voyage>> {
        let mut voyages = Vec::new();
        for start in self.snapshots()? {
            if let Some((progress, hold)) = self.observe(&start.id)? {
                voyages.push(Voyage {
                    start,
                    progress,
                    hold,
                });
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
            if let Some((p, _)) = self.observe(&id)?
                && p.owns_issue()
                && let Some(issue) = p.facts.get(&fact)
            {
                owners.insert(issue.clone(), id);
            }
        }
        Ok(owners)
    }

    pub(super) fn check_owner(&self, fact: Fact, issue: &str, own: Option<&str>) -> Result<()> {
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
    pub(super) fn needs_driver(&self) -> bool {
        self.is_active() && !self.is_starting()
    }

    /// A driver can still come up.
    pub(super) fn is_starting(&self) -> bool {
        matches!(self.state, State::Starting | State::Resuming)
            && Utc::now() - self.updated_at < START_GRACE
    }

    /// The record tells that a driver runs or starts.
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            State::Starting | State::Resuming | State::Running | State::Waiting
        )
    }

    /// The bead or the Linear issue of the voyage.
    pub(super) fn subject(&self) -> Result<(Fact, String)> {
        [Fact::Bead, Fact::LinearIssue]
            .into_iter()
            .find_map(|fact| Some((fact, self.facts.get(&fact)?.clone())))
            .ok_or_else(|| CourseError::InvalidRecord(self.id.clone()))
    }

    pub(super) fn owns_issue(&self) -> bool {
        match self.state {
            State::Completed | State::Failed | State::HandedOff => false,
            State::Interrupted => !self.simulation,
            _ => true,
        }
    }

    /// The outstanding operation stays in the record without a result.
    pub(super) fn hand_off(&mut self) {
        self.state = State::HandedOff;
        self.next = Next::Stop;
        self.reason = Some("the operator has the remaining work".into());
    }

    pub(super) fn interrupt(&mut self, reason: &str) {
        self.state = State::Interrupted;
        self.next = Next::Inspect;
        self.reason = Some(reason.into());
    }

    pub(super) fn select(&mut self, id: &str) {
        self.current = id.into();
        self.attempt = 1 + self.attempts.iter().filter(|a| a.navpoint == id).count() as u32;
        self.next = Next::Launch;
        self.state = State::Running;
    }

    /// What the next result must be for.
    fn revision(&self) -> Revision {
        Revision {
            issue: self.issue.clone(),
            commit: self.facts.get(&Fact::Commit).cloned(),
        }
    }

    /// Stops with a question for the operator.
    pub(super) fn ask(&mut self, cause: Cause, text: &str, revision: Revision) {
        let last = self
            .attempts
            .last()
            .filter(|a| a.navpoint == self.current && a.number == self.attempt);
        self.question = Some(Question {
            id: Uuid::new_v4(),
            cause,
            navpoint: self.current.clone(),
            attempt: last.map(|a| a.number),
            operation: last.map(|a| a.operation),
            text: text.into(),
            evidence: last.map(|a| a.evidence.clone()).unwrap_or_default(),
            revision,
            asked_at: Utc::now(),
            place: Place::Pending,
            answer: None,
        });
        self.state = State::Decision;
        self.next = Next::Ask;
        self.reason = Some(text.into());
    }

    /// Applies the answer. `now` is the revision that the operator decided
    /// on. The completed work stays, but a judgment on an old issue or an old
    /// commit does not.
    fn answer(&mut self, steps: &[Navpoint], reply: Reply, now: &Revision) -> Result<()> {
        let Some(mut question) = self.question.take() else {
            return Err(CourseError::InvalidRecord(self.id.clone()));
        };
        let choice = reply.choice;
        question.answer = Some(reply);
        self.decisions.push(question);
        match choice {
            Choice::TakeOver => self.hand_off(),
            Choice::Stop => {
                self.state = State::Failed;
                self.next = Next::Stop;
                self.reason = Some("the operator ended the voyage".into());
            }
            Choice::Retry => {
                let old = self.revision();
                let gives = |fact: Fact| {
                    move |step: &Navpoint| {
                        step.def.action().is_some_and(|a| a.gives.contains(&fact))
                    }
                };
                let mut target = steps
                    .iter()
                    .position(|step| step.id == self.current)
                    .ok_or_else(|| CourseError::InvalidRecord(self.id.clone()))?;
                let differs =
                    |a: &Option<String>, b: &Option<String>| a.is_some() && b.is_some() && a != b;
                if differs(&old.commit, &now.commit) {
                    self.facts
                        .retain(|&f, _| f != Fact::Commit && !f.depends_on(Fact::Commit));
                    if let Some(at) = steps.iter().position(gives(Fact::Commit)) {
                        target = target.min(at);
                    }
                }
                if differs(&old.issue, &now.issue) {
                    self.facts
                        .retain(|f, _| !matches!(f, Fact::Requirements | Fact::Completeness));
                    let first = steps.iter().position(|step| !gives(Fact::Bead)(step));
                    target = target.min(first.unwrap_or_default());
                }
                self.issue = now.issue.clone().or(old.issue);
                self.reason = None;
                self.select(&steps[target].id);
            }
        }
        Ok(())
    }

    fn failure(&mut self, step: &Navpoint, kind: FailureKind, reason: &str, revision: Revision) {
        let rules = &step.on_failure;
        let response = match kind {
            FailureKind::Trouble => &rules.trouble,
            FailureKind::Defect => &rules.defect,
        };
        self.reason = Some(reason.into());
        let unclear = step
            .def
            .action()
            .is_some_and(|action| action.gives.contains(&Fact::Requirements));
        let mut cause = match kind {
            FailureKind::Trouble => Cause::Exhausted,
            FailureKind::Defect if unclear => Cause::Unclear,
            FailureKind::Defect => Cause::Dispute,
        };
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
                cause = Cause::Exhausted;
                rules.exhausted == Exhausted::Ask
            }
        };
        if ask {
            let text = self.reason.clone().unwrap_or_default();
            self.ask(cause, &text, revision);
        } else {
            (self.state, self.next) = (State::Failed, Next::Stop);
        }
    }
}

/// Guest entry point for courses and standalone actions.
pub struct Runner<'a, B = BdCli> {
    pub(super) store: CourseStore,
    runtime: Option<&'a Runtime>,
    /// Without an inbox, or before there is a bead, a question stays on the
    /// voyage.
    pub(super) inbox: Option<Decisions<B>>,
}

impl<'a> Runner<'a> {
    #[cfg(test)]
    pub(super) fn for_tests(store: CourseStore) -> Self {
        Self {
            store,
            runtime: None,
            inbox: None,
        }
    }

    pub fn new(runtime: &'a Runtime) -> Self {
        Self {
            store: CourseStore::for_workspace(runtime.paths(), &runtime.options().workspace),
            runtime: Some(runtime),
            inbox: None,
        }
    }
}

impl<'a, B: Backend> Runner<'a, B> {
    pub fn with_inbox<C: Backend>(self, inbox: Decisions<C>) -> Runner<'a, C> {
        Runner {
            store: self.store,
            runtime: self.runtime,
            inbox: Some(inbox),
        }
    }

    /// The selection lock orders a new owner with manual and delegated
    /// starts. Never hold it across an action or a wait.
    pub(super) async fn reserve(
        &self,
        bead: Option<&str>,
        known: &[String],
    ) -> Result<crate::runtime::locks::FileLock> {
        match self.runtime {
            Some(runtime) => Ok(runtime.reserve_voyage(bead, known).await?),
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

    /// Records the start of a simulation.
    pub async fn begin(
        &self,
        caller: &StepCaller,
        operator: String,
        start: CheckedStart,
    ) -> Result<Voyage> {
        self.create(caller, operator, start, None, true).await
    }

    /// Records the start of a voyage with real actions. An action without a
    /// real adapter refuses the course before `bdm` writes something.
    pub async fn begin_real(
        &self,
        caller: &StepCaller,
        operator: String,
        start: CheckedStart,
    ) -> Result<Voyage> {
        check_available(&start.course)?;
        self.create(caller, operator, start, None, false).await
    }

    /// [`Runner::begin_real`] for a course that publishes. The operator saw
    /// `permission` and accepted it for this voyage.
    pub async fn begin_permitted(
        &self,
        caller: &StepCaller,
        operator: String,
        start: CheckedStart,
        permission: Permission,
    ) -> Result<Voyage> {
        check_available(&start.course)?;
        permission.check(&start.course, &start.inputs)?;
        self.create(caller, operator, start, Some(permission), false)
            .await
    }

    async fn create(
        &self,
        caller: &StepCaller,
        operator: String,
        mut start: CheckedStart,
        permission: Option<Permission>,
        simulation: bool,
    ) -> Result<Voyage> {
        caller.check_operator("start a course")?;
        if start.course.publishes() && permission.is_none() {
            return Err(match simulation {
                true => CourseError::Publication,
                false => CourseError::NotPermitted,
            });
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
            .reserve(start.inputs.get(&Fact::Bead).map(String::as_str), &[])
            .await?;
        let caller = caller.clone();
        self.store
            .run(move |store| {
                let _selection = selection;
                store.check_owner(fact, &issue, None)?;
                let start = store.record_start(&caller, start, Utc::now())?;
                if let Some(permission) = permission {
                    let by = operator.clone();
                    store.save_permission(&start.id, &Permission { by, ..permission })?;
                }
                let progress = Progress {
                    version: VERSION,
                    id: start.id.clone(),
                    operator,
                    branch,
                    simulation,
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
                    issue: None,
                    question: None,
                    decisions: Vec::new(),
                    plans: Vec::new(),
                };
                drop(lock(&store.voyage_dir(&start.id)?.join(DRIVER))?);
                store.save(&progress)?;
                Ok(Voyage {
                    start,
                    progress,
                    hold: None,
                })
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
struct Driver<'a, B> {
    runner: &'a Runner<'a, B>,
    lock: Arc<Flock>,
}

/// How an attempt starts.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Entry {
    /// A new operation.
    New,
    /// The recorded operation, which had no effect.
    Again,
    /// The recorded operation runs.
    Poll,
}

impl<B: Backend> Driver<'_, B> {
    async fn run(&self, mut voyage: Voyage, actions: &mut impl Actions) -> Result<Voyage> {
        let id = voyage.start.id.clone();
        if !voyage.progress.simulation {
            check_available(voyage.course())?;
        }
        if voyage.course().publishes() {
            if voyage.progress.simulation {
                return Err(CourseError::Publication);
            }
            let key = id.clone();
            let permission = self.runner.store.run(move |store| store.permission(&key));
            let permission = permission.await?.ok_or(CourseError::NotPermitted)?;
            permission.covers(voyage.course(), &voyage.start.inputs)?;
        }
        if !voyage.course().problems().is_empty()
            || (voyage.progress.state == State::Starting
                && (voyage.progress.attempt != 1
                    || voyage.progress.current != voyage.course().navpoints[0].id
                    || !voyage.progress.attempts.is_empty()
                    || voyage.progress.outstanding.is_some()
                    || voyage.progress.facts != voyage.start.inputs))
        {
            return Err(CourseError::InvalidRecord(id));
        }
        if voyage.progress.needs_driver() {
            voyage
                .progress
                .interrupt("previous driver stopped; inspect its last operation");
            self.persist(&mut voyage).await?;
        }
        let entry = match voyage.progress.state {
            State::Starting => Some(Entry::New),
            State::Resuming => self.recover(&mut voyage, actions).await?,
            _ => return Ok(voyage),
        };
        if let Some(entry) = entry {
            self.sail(&mut voyage, actions, entry).await?;
        }
        self.finish(&mut voyage).await?;
        Ok(voyage)
    }

    /// Settles what the last driver left. `None`: the voyage stops here.
    async fn recover(
        &self,
        voyage: &mut Voyage,
        actions: &mut impl Actions,
    ) -> Result<Option<Entry>> {
        if voyage.progress.question.is_some() {
            self.settle(voyage, actions).await?;
            self.persist(voyage).await?;
            return Ok((voyage.progress.state == State::Running).then_some(Entry::New));
        }
        if voyage.progress.outstanding.is_none() {
            return Ok(Some(Entry::New));
        }
        let action = action_of(voyage)?;
        let last = voyage.progress.attempts.last();
        let stored = last.and_then(|a| a.outcome.clone());
        let observed = match stored.filter(|outcome| !outcome.is_wait()) {
            // The result is in the record. Only its use is missing.
            Some(outcome) => Observed {
                session: Found::No,
                effect: Found::No,
                result: Some(Report {
                    outcome,
                    evidence: Vec::new(),
                    session: None,
                }),
            },
            None => actions.observe(voyage, action).await,
        };
        match observed {
            Observed {
                result: Some(report),
                ..
            } => {
                let is_wait = report.outcome.is_wait();
                self.record(voyage, action, report, actions).await?;
                Ok(match voyage.progress.state {
                    State::Running => Some(Entry::New),
                    State::Waiting if is_wait => Some(Entry::Poll),
                    _ => None,
                })
            }
            Observed {
                session: Found::Unknown(why),
                ..
            }
            | Observed {
                effect: Found::Unknown(why),
                ..
            } => self.inspect(voyage, &why).await,
            Observed {
                session: Found::Yes(session),
                ..
            } => {
                if let Some(attempt) = voyage.progress.attempts.last_mut() {
                    attempt.session = Some(session);
                }
                Ok(Some(Entry::Poll))
            }
            Observed {
                effect: Found::Yes(effect),
                ..
            } => {
                self.inspect(voyage, &format!("{effect} exists without a result"))
                    .await
            }
            Observed { .. } => Ok(Some(Entry::Again)),
        }
    }

    async fn inspect(&self, voyage: &mut Voyage, why: &str) -> Result<Option<Entry>> {
        voyage
            .progress
            .interrupt(&format!("inspect the last operation: {why}"));
        self.persist(voyage).await?;
        Ok(None)
    }

    /// Applies the answer to the open question, or asks it.
    async fn settle(&self, voyage: &mut Voyage, actions: &mut impl Actions) -> Result<()> {
        let id = voyage.start.id.clone();
        let Some(question) = voyage.progress.question.clone() else {
            return Err(CourseError::InvalidRecord(id));
        };
        voyage.progress.state = State::Decision;
        voyage.progress.next = Next::Ask;
        voyage.progress.reason = Some(question.text.clone());
        let now = match actions.revision(voyage).await {
            Ok(now) => now,
            Err(why) => {
                voyage.progress.reason = Some(format!("cannot check the answer: {why}"));
                return Ok(());
            }
        };
        let taken = match (&question.answer, &question.place, &self.runner.inbox) {
            (Some(reply), ..) => match reply.revision.moved(&now) {
                Some(why) => Taken::Refused(format!("{why} after the answer")),
                None => Taken::Reply(reply.clone()),
            },
            (None, Place::Inbox(record), Some(inbox)) => {
                match question::take(inbox, &id, &question, record, &now).await {
                    Ok(taken) => taken,
                    Err(error) => {
                        voyage.progress.reason = Some(format!("cannot read the answer: {error}"));
                        return Ok(());
                    }
                }
            }
            (None, ..) => Taken::Open,
        };
        match taken {
            Taken::Open => {}
            Taken::Reply(reply) => {
                let steps = voyage.course().navpoints.clone();
                voyage.progress.answer(&steps, reply, &now)?;
            }
            Taken::Refused(why) => {
                voyage.progress.reason = Some(format!("{}. Answer again: {why}", question.text));
                voyage.progress.question = Some(Question {
                    id: Uuid::new_v4(),
                    place: Place::Voyage,
                    answer: None,
                    ..question
                });
            }
        }
        Ok(())
    }

    async fn sail(
        &self,
        voyage: &mut Voyage,
        actions: &mut impl Actions,
        mut entry: Entry,
    ) -> Result<()> {
        loop {
            let action = action_of(voyage)?;
            let facts = &voyage.progress.facts;
            if !action.needs.iter().all(|fact| facts.contains_key(fact)) {
                voyage.progress.interrupt("a required fact is missing");
                return self.persist(voyage).await;
            }
            let limit = voyage
                .progress
                .limits_minutes
                .get(&voyage.progress.current)
                .map(|&minutes| TimeDelta::minutes(i64::from(minutes)))
                .ok_or_else(|| CourseError::InvalidRecord(voyage.start.id.clone()))?;
            let mut slot = None;
            if entry != Entry::Poll {
                slot = self
                    .wait_for_slot(voyage, action, Utc::now() + limit)
                    .await?;
                if matches!(voyage.progress.state, State::Interrupted | State::Paused) {
                    return Ok(());
                }
                if !self.check_revision(voyage, actions).await? {
                    return Ok(());
                }
            }
            self.attempt(voyage, action, actions, slot, limit, entry)
                .await?;
            if voyage.progress.state != State::Running {
                return Ok(());
            }
            entry = Entry::New;
        }
    }

    /// Compares the bead and the branch with the completed work before a
    /// launch.
    async fn check_revision(
        &self,
        voyage: &mut Voyage,
        actions: &mut impl Actions,
    ) -> Result<bool> {
        let now = match actions.revision(voyage).await {
            Ok(now) => now,
            Err(why) => {
                let p = &mut voyage.progress;
                p.interrupt(&format!("cannot check the issue: {why}"));
                self.persist(voyage).await?;
                return Ok(false);
            }
        };
        let p = &mut voyage.progress;
        if let Some(why) = p.revision().moved(&now) {
            let text = format!("{why} before the action");
            // A recorded intent had no effect, so it ends here.
            if p.outstanding.take().is_some()
                && let Some(attempt) = p.attempts.last_mut()
            {
                attempt.outcome = Some(Outcome::Rejected(text.clone()));
                attempt.finished_at = Some(Utc::now());
            }
            p.ask(Cause::Changed, &text, now);
            self.persist(voyage).await?;
            return Ok(false);
        }
        p.issue = now.issue.or(p.issue.take());
        Ok(true)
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
            .filter(|_| matches!(action.executor, Executor::Agent(_) | Executor::Checks))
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
            if self.hold(voyage).await?.is_some() {
                self.pause(voyage).await?;
                return Ok(None);
            }
            if Utc::now() >= deadline {
                voyage
                    .progress
                    .interrupt("slot wait reached the time limit");
                self.persist(voyage).await?;
                return Ok(None);
            }
        }
    }

    async fn hold(&self, voyage: &mut Voyage) -> Result<Option<HoldKind>> {
        let id = voyage.start.id.clone();
        voyage.hold = self.runner.store.run(move |store| store.hold(&id)).await?;
        Ok(voyage.hold.as_ref().map(|hold| hold.kind))
    }

    /// Stops before a launch. A handoff becomes final in [`Driver::finish`].
    async fn pause(&self, voyage: &mut Voyage) -> Result<()> {
        voyage.progress.state = State::Paused;
        voyage.progress.reason = Some("paused by the operator".into());
        self.persist(voyage).await
    }

    async fn attempt(
        &self,
        voyage: &mut Voyage,
        action: &Action,
        actions: &mut impl Actions,
        mut slot: Option<StartSlot>,
        limit: TimeDelta,
        entry: Entry,
    ) -> Result<()> {
        let mut deadline = Utc::now() + limit;
        let mut next = voyage.progress.clone();
        if entry == Entry::New {
            let operation = Uuid::new_v4();
            next.attempts.push(Attempt {
                navpoint: next.current.clone(),
                number: next.attempt,
                operation,
                started_at: Utc::now(),
                deadline,
                outcome: None,
                evidence: Vec::new(),
                finished_at: None,
                session: None,
            });
            next.outstanding = Some(operation);
        } else if let Some(attempt) = next.attempts.last_mut() {
            attempt.deadline = deadline;
        }
        next.next = Next::Poll;
        next.state = State::Running;
        next.reason = None;
        if entry == Entry::Poll {
            voyage.progress = next;
            self.persist(voyage).await?;
        } else if !self.record_intent(voyage, next).await? {
            return self.pause(voyage).await;
        }
        let mut first = entry != Entry::Poll;
        loop {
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
            let is_dialog = matches!(report.outcome, Outcome::Dialog(_));
            self.record(voyage, action, report, actions).await?;
            if voyage.progress.state != State::Waiting {
                return Ok(());
            }
            // A pause lets the operation end. A handoff leaves it as it is.
            if self.hold(voyage).await? == Some(HoldKind::HandOff) {
                return Ok(());
            }
            first = false;
            tokio::time::sleep(Duration::from_secs(1)).await;
            // The time of the operator is not the time of the action.
            if is_dialog {
                deadline = Utc::now() + limit;
                if let Some(attempt) = voyage.progress.attempts.last_mut() {
                    attempt.deadline = deadline;
                }
            }
        }
        voyage.progress.interrupt("operation timed out");
        self.persist(voyage).await
    }

    /// Writes the intent of a launch, unless the operator holds the voyage.
    /// The control lock orders the two: after a pause returns, the intent is
    /// in the record, or no launch follows.
    async fn record_intent(&self, voyage: &mut Voyage, mut next: Progress) -> Result<bool> {
        next.updated_at = Utc::now();
        let lock = self.lock.clone();
        let (hold, next) = self
            .runner
            .store
            .run(move |store| {
                let _lock = lock;
                let _control = store.lock_control(&next.id)?;
                let hold = store.hold(&next.id)?;
                if hold.is_none() {
                    store.save(&next)?;
                }
                Ok((hold, next))
            })
            .await?;
        voyage.hold = hold;
        if voyage.hold.is_some() {
            return Ok(false);
        }
        voyage.progress = next;
        Ok(true)
    }

    /// The last writes of a driver: the handoff and the question.
    async fn finish(&self, voyage: &mut Voyage) -> Result<()> {
        let is_final = matches!(
            voyage.progress.state,
            State::Completed | State::Failed | State::HandedOff
        );
        if !is_final && self.hold(voyage).await? == Some(HoldKind::HandOff) {
            voyage.progress.hand_off();
            return self.persist(voyage).await;
        }
        if voyage.progress.state != State::Decision {
            return Ok(());
        }
        let Some(mut question) = voyage.progress.question.clone() else {
            return Ok(());
        };
        if question.place != Place::Pending {
            return Ok(());
        }
        question.place = match (&self.runner.inbox, voyage.progress.facts.get(&Fact::Bead)) {
            (Some(inbox), Some(bead)) => {
                match question::ask(inbox, voyage, &question, bead).await {
                    Ok(record) => Place::Inbox(record),
                    // For example, the inbox refuses a closed bead.
                    Err(DecisionError::Invalid(_)) => Place::Voyage,
                    Err(error) => {
                        let reason =
                            format!("{}. The inbox has no question: {error}", question.text);
                        voyage.progress.reason = Some(reason);
                        return self.persist(voyage).await;
                    }
                }
            }
            _ => Place::Voyage,
        };
        voyage.progress.question = Some(question);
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
        let guard = self.runner.reserve(Some(&bead), &[]).await?;
        self.runner
            .store
            .run(move |store| {
                store.check_owner(Fact::Bead, &bead, Some(&voyage))?;
                Ok(guard)
            })
            .await
    }

    async fn record(
        &self,
        voyage: &mut Voyage,
        action: &Action,
        report: Report,
        actions: &mut impl Actions,
    ) -> Result<()> {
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
        attempt.session = report.session.or(attempt.session.take());
        let mut outcome = match report.outcome {
            Outcome::Passed(values)
                if values.len() != action.gives.len()
                    || values.iter().any(|(&fact, value)| {
                        !action.gives.contains(&fact) || !is_value(fact, value)
                    }) =>
            {
                Outcome::Failed(FailureKind::Trouble, "invalid action outputs".into())
            }
            Outcome::Rejected(_) => {
                Outcome::Failed(FailureKind::Trouble, "invalid action outcome".into())
            }
            outcome => outcome,
        };
        let wait = match &outcome {
            Outcome::Waiting(reason) => Some(reason.clone()),
            Outcome::Dialog(session) => {
                attempt.session = Some(session.clone());
                Some(format!(
                    "the session {session} shows a dialog. Answer it with: bdm attach {session}"
                ))
            }
            _ => None,
        };
        if let Some(reason) = wait {
            attempt.outcome = Some(outcome);
            p.state = State::Waiting;
            p.reason = Some(reason);
            return self.persist(voyage).await;
        }
        let now = match actions.revision(voyage).await {
            Ok(now) => now,
            Err(why) => {
                // The operation keeps its result. A resume reads it again.
                let p = &mut voyage.progress;
                p.interrupt(&format!("cannot check the issue of the result: {why}"));
                return self.persist(voyage).await;
            }
        };
        let p = &mut voyage.progress;
        let mut expected = p.revision();
        if action.gives.contains(&Fact::Commit) {
            expected.commit = match &outcome {
                Outcome::Passed(values) => values.get(&Fact::Commit).cloned(),
                _ => None,
            };
        }
        let moved = expected.moved(&now);
        if let Some(why) = moved {
            outcome = Outcome::Rejected(format!("{why} during the action"));
        }
        if let Some(attempt) = p.attempts.last_mut() {
            attempt.outcome = Some(outcome.clone());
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
        if let Some(attempt) = p.attempts.last_mut() {
            attempt.finished_at = Some(Utc::now());
        }
        p.outstanding = None;
        let steps = voyage.course().navpoints.clone();
        let p = &mut voyage.progress;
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
                p.failure(&steps[index], kind, &reason, now);
                action.after_failure(&before)
            }
            Outcome::Rejected(why) => {
                p.ask(Cause::Changed, &why, now);
                action.after_failure(&before)
            }
            Outcome::Held(why) => {
                p.ask(Cause::Held, &why, now);
                action.after_failure(&before)
            }
            Outcome::Waiting(_) | Outcome::Dialog(_) => {
                return Err(CourseError::InvalidRecord(p.id.clone()));
            }
        };
        p.facts.retain(|fact, _| after.contains(fact));
        self.persist(voyage).await?;
        drop(selection);
        Ok(())
    }
}

/// Refuses a course with an action that `bdm` can only simulate, or does not
/// know.
pub fn check_available(course: &Course) -> Result<()> {
    let is_real = |step: &&Navpoint| step.def.action().is_some_and(Action::is_available);
    match course.navpoints.iter().find(|step| !is_real(step)) {
        Some(step) => Err(CourseError::Unavailable(step.def.action.clone())),
        None => Ok(()),
    }
}

fn action_of(voyage: &Voyage) -> Result<&'static Action> {
    voyage
        .course()
        .navpoint(&voyage.progress.current)
        .and_then(|step| step.def.action())
        .ok_or_else(|| CourseError::InvalidRecord(voyage.start.id.clone()))
}
