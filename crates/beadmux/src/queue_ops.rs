//! The changes of the queue (ARCHITECTURE 8.30), for `bdm queue` and for the
//! Queue panel of the TUI. Both have the same callers, checks and effects.
//! They differ only in the question for the promotion stage.

use anyhow::Context as _;
use beadmux_beads::BeadId;
use beadmux_core::agent::root_lock::check_operator;
use beadmux_core::course::CourseStore;
use beadmux_core::course::publish::Grant;
use beadmux_core::delegate::StepCaller;
use beadmux_core::queue::{
    self, Adder, ConfirmedStage, QueueEntry, QueueStore, QueuedWorkflow, WaitReason, wait_reasons,
};
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::start::{Consent, Preview, Request, WorkflowPreview, WorkflowRequest};
use chrono::Utc;

use crate::delegate::Delegation;
use crate::start::{Started, Starter};

/// The changes of one queue by the caller of this process.
pub struct QueueOps<'a> {
    env: Delegation<'a>,
    runtime: &'a Runtime,
    store: QueueStore,
}

/// A bead that passed the checks of an add.
pub struct NewEntry {
    /// Who runs this process.
    pub caller: StepCaller,
    added_by: Adder,
    bead: String,
    agent: Option<String>,
}

impl NewEntry {
    /// True when the entry waits for the approval of the operator.
    pub fn waits(&self) -> bool {
        self.added_by != Adder::Operator
    }
}

impl<'a> QueueOps<'a> {
    /// Without `runtime`, `bdm` cannot look for the agent pane. Then nobody is
    /// proven to be the operator, so a change needs it.
    pub fn new(env: Delegation<'a>, runtime: &'a Runtime) -> Self {
        let store = QueueStore::for_workspace(env.paths, env.workspace);
        Self {
            env,
            runtime,
            store,
        }
    }

    /// The agent runtime.
    pub fn runtime(&self) -> &'a Runtime {
        self.runtime
    }

    /// The caller of a change, with the rule of `bdm delegate`
    /// ([`Delegation::caller_of`]). `what` names the change.
    async fn caller_of(&self, what: &'static str) -> anyhow::Result<StepCaller> {
        let caller = self.env.caller_of(None).await?;
        if caller == StepCaller::Operator {
            check_operator(self.env.project_root, None, what).await?;
        }
        Ok(caller)
    }

    /// The checks of an add, before the question for the stage.
    pub async fn check_add(&self, id: &str, agent: Option<String>) -> anyhow::Result<NewEntry> {
        let caller = self.caller_of("add a bead to the queue").await?;
        let record = match &caller {
            StepCaller::Session(session) => self.runtime.find_session(&session.name),
            _ => None,
        };
        let added_by = Adder::of(&caller, record.as_ref().map(|view| &view.session))?;
        if let Some(agent) = &agent {
            self.check_agent(agent)?;
        }
        let bead_id = BeadId::from(id);
        let beads = self.env.beads;
        let found = beads.list_some(std::slice::from_ref(&bead_id)).await;
        let found = found.with_context(|| format!("cannot read the bead {id}"))?;
        let bead = found.iter().find(|bead| bead.id == bead_id);
        queue::check_bead(id, bead, live_session(self.runtime, id).as_deref())?;
        // The store checks it again with its lock.
        self.store.run(QueueStore::load).await?.check_new(id)?;
        Ok(NewEntry {
            caller,
            added_by,
            bead: id.to_owned(),
            agent,
        })
    }

    /// Refuses an agent that `bdm` does not know or that cannot start.
    pub fn check_agent(&self, agent: &str) -> anyhow::Result<()> {
        Ok(self.runtime.check_bead_start(Some(agent), None, None)?)
    }

    /// Adds the bead at the end and gives its position, from 1.
    pub async fn add(
        &self,
        new: NewEntry,
        confirmed: Option<ConfirmedStage>,
    ) -> anyhow::Result<usize> {
        let position = self
            .store
            .run(move |s| s.add(new.added_by, &new.bead, new.agent, confirmed, Utc::now()));
        Ok(position.await?)
    }

    /// Checks a workflow for the queue. It starts nothing and permits nothing.
    pub async fn preview(&self, request: WorkflowRequest) -> anyhow::Result<WorkflowPreview> {
        let starter = self.starter(StepCaller::Operator);
        let preview = starter.preview(Request::Workflow(request)).await?;
        preview.check()?;
        match preview {
            Preview::Workflow(plan) => Ok(*plan),
            Preview::Agent(_) => anyhow::bail!("the request is no workflow"),
        }
    }

    fn starter(&self, caller: StepCaller) -> Starter<'a> {
        Starter::new(self.runtime, self.env.config, self.env.beads, caller)
    }

    /// Adds the workflow of `plan` at the end and gives its position, from 1.
    /// `wish` is what the requester asks to publish.
    pub async fn add_workflow(
        &self,
        new: NewEntry,
        plan: &WorkflowPreview,
        wish: Option<Grant>,
    ) -> anyhow::Result<usize> {
        let workflow = QueuedWorkflow::new(&plan.start, wish);
        let position = self
            .store
            .run(move |s| s.add_workflow(new.added_by, &new.bead, workflow, Utc::now()));
        Ok(position.await?)
    }

    /// The entry `id` and its plan, for the question of [`QueueOps::start`]. Only
    /// a workflow that publishes needs the operator at its start.
    pub async fn check_start(&self, id: &str) -> anyhow::Result<(QueueEntry, Preview)> {
        let caller = self.caller_of(queue::START).await?;
        caller.check_operator(queue::START)?;
        let entry = self.entry(id).await?;
        let workflow = entry.workflow.as_ref().filter(|w| w.publishes());
        let Some(workflow) = workflow else {
            anyhow::bail!("bdm starts {id} itself when an agent slot is free");
        };
        let beads = self.env.beads.list_all().await;
        let beads = beads.context("cannot read the beads")?;
        let live = live_session(self.runtime, &entry.bead);
        let mut reasons = wait_reasons(&entry, &beads, live.as_deref());
        reasons.retain(|reason| !matches!(reason, WaitReason::Publishing { .. }));
        if !reasons.is_empty() {
            let reasons: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            anyhow::bail!("{id} cannot start: {}", reasons.join("; "));
        }
        if !entry.can_try(Utc::now()) {
            anyhow::bail!("the last start of {id} failed or still runs. Try again in some minutes");
        }
        let plan = self.preview(workflow.request(&entry.bead)).await?;
        Ok((entry, Preview::Workflow(Box::new(plan))))
    }

    /// Starts the entry `seen` with `consent`, the yes of the operator to
    /// `preview`. An entry that changed since [`QueueOps::check_start`] does not
    /// start.
    pub async fn start(
        &self,
        seen: QueueEntry,
        preview: Preview,
        consent: &Consent,
    ) -> anyhow::Result<Started> {
        let caller = self.caller_of(queue::START).await?;
        let run = seen.run();
        let entry = seen.clone();
        let begun = self.store.run(move |s| s.begin_start(&seen, Utc::now()));
        begun.await?;
        let starter = self.starter(caller);
        let started = starter.start_queued(preview, Some(consent), run.clone());
        let started = started.await;
        // Without its driver, the voyage has the recovery.
        if started.is_ok() || has_voyage(&self.env, &entry).await? {
            self.store.run(move |s| s.finish_start(&run)).await?;
        } else if let Err(error) = &started {
            let error = format!("{error:#}");
            self.store
                .run(move |s| s.fail_start(&run, error, false, Utc::now()))
                .await?;
        }
        started
    }

    /// The caller of an approval: the operator.
    pub async fn check_approve(&self) -> anyhow::Result<StepCaller> {
        let caller = self.caller_of(queue::APPROVE).await?;
        caller.check_operator(queue::APPROVE)?;
        Ok(caller)
    }

    /// The entry of `id`, which must wait for the approval.
    pub async fn entry_to_approve(&self, id: &str) -> anyhow::Result<QueueEntry> {
        let entry = self.entry(id).await?;
        if entry.approved_at.is_some() {
            return Err(queue::QueueError::Approved(id.to_owned()).into());
        }
        Ok(entry)
    }

    async fn entry(&self, id: &str) -> anyhow::Result<QueueEntry> {
        Ok(self.store.run(QueueStore::load).await?.entry(id)?.clone())
    }

    /// Approves the entry `seen`, as the operator saw it. `agent` is the agent
    /// of the approved entry, also when it does not change. `None` is the
    /// default agent.
    pub async fn approve(
        &self,
        caller: StepCaller,
        seen: QueueEntry,
        agent: Option<String>,
        confirmed: Option<ConfirmedStage>,
    ) -> anyhow::Result<()> {
        let approved = self
            .store
            .run(move |s| s.approve(&caller, &seen, agent, confirmed, Utc::now()));
        Ok(approved.await?)
    }

    /// Moves the entry of `id` and gives its new position, from 1.
    pub async fn move_to(&self, id: &str, position: usize) -> anyhow::Result<usize> {
        let caller = self.caller_of(queue::MOVE).await?;
        let id = id.to_owned();
        let moved = self.store.run(move |s| s.move_to(&caller, &id, position));
        Ok(moved.await?)
    }

    /// Removes the entry of `id`.
    pub async fn remove(&self, id: &str) -> anyhow::Result<()> {
        let caller = self.caller_of("remove a bead from the queue").await?;
        let id = id.to_owned();
        Ok(self.store.run(move |s| s.remove(&caller, &id)).await?)
    }

    /// Pauses or resumes the queue. Gives false when it has this state.
    pub async fn set_paused(&self, paused: bool) -> anyhow::Result<bool> {
        let what = if paused { queue::PAUSE } else { queue::RESUME };
        let caller = self.caller_of(what).await?;
        let changed = self.store.run(move |s| s.set_paused(&caller, paused));
        Ok(changed.await?)
    }

    /// Pauses or resumes the entry of `id` alone. Gives false when it has this
    /// state.
    pub async fn set_run_paused(&self, id: &str, paused: bool) -> anyhow::Result<bool> {
        let what = if paused {
            queue::PAUSE_RUN
        } else {
            queue::RESUME_RUN
        };
        let caller = self.caller_of(what).await?;
        let id = id.to_owned();
        let changed = self
            .store
            .run(move |s| s.set_run_paused(&caller, &id, paused));
        Ok(changed.await?)
    }

    /// Checks a stage that the operator confirmed in a window, as `bdm start`
    /// does before its question ([`Runtime::check_promotion`]).
    pub async fn check_stage(&self, id: &str, stage: &ConfirmedStage) -> anyhow::Result<()> {
        let options = StartOptions {
            promotion: Some(stage.promotion.clone()),
            paths: stage.paths.clone(),
            ..StartOptions::default()
        };
        Ok(self.runtime.check_promotion(id, &options).await?)
    }
}

/// The workflow of `entry` started, also when its driver did not.
pub async fn has_voyage(env: &Delegation<'_>, entry: &QueueEntry) -> anyhow::Result<bool> {
    let Some(workflow) = &entry.workflow else {
        return Ok(false);
    };
    let store = CourseStore::for_workspace(env.paths, env.workspace);
    let run = workflow.run.clone();
    Ok(store.run(move |store| Ok(store.has_voyage(&run))).await?)
}

/// The live agent session of the bead `id`.
pub fn live_session(runtime: &Runtime, id: &str) -> Option<String> {
    let sessions = runtime.bead_sessions(id);
    let live = sessions.into_iter().find(|view| view.is_live());
    live.map(|view| view.session.name)
}

/// The warning for an entry whose stage `bdm` cannot use.
pub fn no_stage_text(id: &str, error: &anyhow::Error) -> String {
    format!("the entry of {id} gets the stage none: {error:#}")
}

#[cfg(test)]
mod tests;
