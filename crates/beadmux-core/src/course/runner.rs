//! One guest driver per voyage. The driver does the I/O, and the engine
//! ([`crate::engine`]) owns the transitions. The action reports observations
//! and references, never a command or a destination.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use beadmux_beads::BdCli;
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use uuid::Uuid;

use super::control::{Hold, HoldKind, control_of};
use super::publish::Permission;
use super::question::{self, Place, Question, Revision, Taken};
use super::{
    Action, CheckedStart, Course, CourseError, CourseStore, Executor, Fact, Result, StartSnapshot,
};
use crate::Flock;
use crate::decisions::{Backend, DecisionError, Decisions};
use crate::delegate::run::{lock, read_versioned, write_record};
use crate::delegate::{BeadState, StepCaller};
pub use crate::engine::{Attempt, Found, Next, Observed, Outcome, Progress, Report, State};
use crate::engine::{Entry, PROGRESS_VERSION, Recovery, owner};
use crate::runtime::Runtime;
use crate::slots::StartSlot;

const RECORD: &str = "progress.json";
const DRIVER: &str = "driver.lock";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Voyage {
    pub start: StartSnapshot,
    pub progress: Progress,
    /// The request of the operator. An action that runs can continue.
    pub hold: Option<Hold>,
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
        let value: Option<Progress> = read_versioned(&path, PROGRESS_VERSION)?;
        if value.as_ref().is_some_and(|p| p.id != id) {
            return Err(CourseError::InvalidRecord(id.into()));
        }
        Ok(value)
    }

    pub(super) fn save(&self, progress: &Progress) -> Result<()> {
        let path = self.voyage_dir(&progress.id)?.join(RECORD);
        let progress = Progress {
            version: PROGRESS_VERSION,
            ..progress.clone()
        };
        Ok(write_record(&path, &progress)?)
    }

    /// The lock of the driver. `None`: a driver runs.
    pub(super) fn own(&self, id: &str) -> Result<Option<Flock>> {
        Ok(owner::try_own(&self.voyage_dir(id)?.join(DRIVER))?)
    }

    /// Never create a lock on a read. If we can take the driver lock,
    /// read again in case the driver has just written its final result.
    fn observe(&self, id: &str) -> Result<Option<(Progress, Option<Hold>)>> {
        let Some(mut progress) = self.progress(id)? else {
            return Ok(None);
        };
        if progress.needs_driver()
            && let Some(_idle) = owner::try_look(&self.voyage_dir(id)?.join(DRIVER))?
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
            && !progress.state.is_final()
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

    /// True when the voyage `id` started. A record that `bdm` cannot read counts
    /// too: nothing proves that its voyage did not start.
    pub fn has_voyage(&self, id: &str) -> bool {
        !matches!(self.status(id), Err(CourseError::UnknownVoyage(_)))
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

/// Guest entry point for courses and standalone actions.
pub struct Runner<'a, B = BdCli> {
    pub(super) store: CourseStore,
    runtime: Option<&'a Runtime>,
    /// Without an inbox, or before there is a bead, a question stays on the
    /// voyage.
    pub(super) inbox: Option<Decisions<B>>,
    /// The id of the next voyage, when it was in the queue.
    run: Option<String>,
}

impl<'a> Runner<'a> {
    #[cfg(test)]
    pub(super) fn for_tests(store: CourseStore) -> Self {
        Self {
            store,
            runtime: None,
            inbox: None,
            run: None,
        }
    }

    pub fn new(runtime: &'a Runtime) -> Self {
        Self {
            store: CourseStore::for_workspace(runtime.paths(), &runtime.options().workspace),
            runtime: Some(runtime),
            inbox: None,
            run: None,
        }
    }
}

impl<'a, B: Backend> Runner<'a, B> {
    pub fn with_inbox<C: Backend>(self, inbox: Decisions<C>) -> Runner<'a, C> {
        Runner {
            store: self.store,
            runtime: self.runtime,
            inbox: Some(inbox),
            run: self.run,
        }
    }

    /// The next voyage gets the id `run` of its queue entry. A voyage that has
    /// this id refuses the start, so a queued run starts one time.
    pub fn for_run(mut self, run: String) -> Self {
        self.run = Some(run);
        self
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

    /// Records the start of a voyage with real actions. An unknown action
    /// refuses the course before `bdm` writes something.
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
        let selection = self
            .reserve(start.inputs.get(&Fact::Bead).map(String::as_str), &[])
            .await?;
        let (caller, run) = (caller.clone(), self.run.clone());
        self.store
            .run(move |store| {
                let _selection = selection;
                if let Some(run) = &run
                    && store.has_voyage(run)
                {
                    return Err(CourseError::Started(run.clone()));
                }
                store.check_owner(fact, &issue, None)?;
                let start = store.record_start_as(&caller, start, run, Utc::now())?;
                if let Some(permission) = permission {
                    let by = operator.clone();
                    store.save_permission(&start.id, &Permission { by, ..permission })?;
                }
                let progress = Progress::start(&start, operator, simulation)?;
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
                    .own(&key)?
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
            || (voyage.progress.state == State::Starting && !voyage.progress.is_new(&voyage.start))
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
        let recovery = match stored.filter(|outcome| !outcome.is_wait()) {
            // The result is in the record. Only its use is missing.
            Some(outcome) => Recovery::Reuse(Report {
                outcome,
                evidence: Vec::new(),
                session: None,
            }),
            None => actions.observe(voyage, action).await.recovery(),
        };
        match recovery {
            Recovery::Reuse(report) => {
                let is_wait = report.outcome.is_wait();
                self.record(voyage, action, report, actions).await?;
                Ok(match voyage.progress.state {
                    State::Running => Some(Entry::New),
                    State::Waiting if is_wait => Some(Entry::Poll),
                    _ => None,
                })
            }
            Recovery::Follow(session) => {
                if let Some(attempt) = voyage.progress.attempts.last_mut() {
                    attempt.session = Some(session);
                }
                Ok(Some(Entry::Poll))
            }
            Recovery::Repeat => Ok(Some(Entry::Again)),
            Recovery::Inspect(why) => self.inspect(voyage, &why).await,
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
        let is_admitted = voyage.progress.admit(now);
        if !is_admitted {
            self.persist(voyage).await?;
        }
        Ok(is_admitted)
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
                voyage.progress.wait(reason);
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
        voyage.progress.pause();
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
        let next = voyage.progress.begin(entry, limit);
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
                voyage.progress.extend(limit);
            }
        }
        voyage.progress.interrupt("operation timed out");
        self.persist(voyage).await
    }

    /// Writes the intent of a launch, unless the operator holds the voyage.
    /// The control lock orders the two: after a pause returns, the intent is
    /// in the record, or no launch follows.
    async fn record_intent(&self, voyage: &mut Voyage, next: Progress) -> Result<bool> {
        let lock = self.lock.clone();
        let (hold, next) = self
            .runner
            .store
            .run(move |store| {
                let _lock = lock;
                let _control = store.lock_control(&next.id)?;
                let hold = store.hold(&next.id)?;
                let launch = control_of(hold.as_ref()).check_launch();
                if launch.is_ok() {
                    store.save(&next)?;
                }
                Ok((hold, launch.is_ok().then_some(next)))
            })
            .await?;
        voyage.hold = hold;
        let is_written = next.is_some();
        if let Some(next) = next {
            voyage.progress = next;
        }
        Ok(is_written)
    }

    /// The last writes of a driver: the handoff and the question.
    async fn finish(&self, voyage: &mut Voyage) -> Result<()> {
        if !voyage.progress.state.is_final() && self.hold(voyage).await? == Some(HoldKind::HandOff)
        {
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
        let outcome = voyage.progress.take(action, report)?;
        if outcome.is_wait() {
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
        let outcome = voyage.progress.judge(action, outcome, &now);
        let mut selection = None;
        if let Outcome::Passed(values) = &outcome
            && let Some(bead) = values.get(&Fact::Bead)
        {
            let id = voyage.start.id.clone();
            match self.reserve_binding(bead.clone(), id).await {
                Ok(guard) => selection = Some(guard),
                Err(error) => {
                    voyage.progress.interrupt(&error.to_string());
                    return self.persist(voyage).await;
                }
            }
        }
        let steps = voyage.course().navpoints.clone();
        voyage.progress.conclude(&steps, action, outcome, now)?;
        self.persist(voyage).await?;
        drop(selection);
        Ok(())
    }
}

/// Refuses a course with an action that this `bdm` does not know.
pub fn check_available(course: &Course) -> Result<()> {
    let mut steps = course.navpoints.iter();
    match steps.find(|step| step.def.action().is_none()) {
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
