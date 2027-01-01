//! The reads of the runs and the commands on them (ARCHITECTURE 9.18), with the
//! operations of `bdm run`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use beadmux_beads::{BdCli, Bead};
use beadmux_core::Paths;
use beadmux_core::course::CourseStore;
use beadmux_core::decisions::clean_line;
use beadmux_core::delegate::counted;
use beadmux_core::queue::{ConfirmedStage, QueueEntry};
use beadmux_core::runs::{Action, ActionKind, Work};
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::start::{Consent, Preview, StartError};
use beadmux_core::usage::Feature;
use tokio::sync::{mpsc, watch};

use super::{MsgSender, resume_session};
use crate::cli::agent::check_attempt;
use crate::cli::course::control_voyage;
use crate::cli::find_caller;
use crate::cli::queue::adder_text;
use crate::delegate::{DelegateEnv, Delegation, takeover_text};
use crate::queue_ops::{QueueOps, no_stage_text};
use crate::tui::app::{Msg, done_text, removed_text, workflow_text};
use crate::tui::queue::{Change, run_change};
use crate::tui::runs::{self, Event, Found, Plan, PlanWork, Request, TeamChange};
use crate::tui::start::Timing;

const INTERVAL: Duration = Duration::from_secs(3);

/// The beads of the last load, or why it failed. `None` before the first one.
pub(super) type Beads = Option<Result<Arc<Vec<Bead>>, String>>;

/// The data that a read of the runs needs.
#[derive(Clone)]
pub(super) struct Source {
    pub paths: Paths,
    pub workspace: PathBuf,
    /// `None`: tmux is not available.
    pub runtime: Option<Runtime>,
    pub beads: watch::Receiver<Beads>,
}

impl Source {
    /// Reads the runs with the sessions and the beads that the TUI has. It
    /// writes nothing. `None` before the first load of the beads.
    pub async fn read(&self) -> Option<Found> {
        let beads = self.beads.borrow().clone()?;
        let sessions = match &self.runtime {
            Some(runtime) => Ok(runtime.sessions().borrow().to_vec()),
            None => Err("tmux is not available".to_owned()),
        };
        let (paths, workspace) = (self.paths.clone(), self.workspace.clone());
        let read = move || {
            let beads = beads.map(|beads| beads.to_vec());
            let fleet = CourseStore::for_workspace(&paths, &workspace).fleet();
            let runs = Work::read(&paths, &workspace, sessions, beads).runs();
            // `runs` has the same error in its problems.
            Found::new(runs, fleet.unwrap_or_default())
        };
        match tokio::task::spawn_blocking(read).await {
            Ok(found) => Some(found),
            Err(error) => {
                tracing::warn!(%error, "cannot read the runs");
                None
            }
        }
    }
}

/// Sends the messages of BeadsSync to `tx`, and keeps its beads in `beads`.
pub(super) async fn share_beads(
    mut rx: mpsc::UnboundedReceiver<Msg>,
    beads: watch::Sender<Beads>,
    tx: MsgSender,
) {
    let mut last: Option<Arc<Vec<Bead>>> = None;
    while let Some(msg) = rx.recv().await {
        let found = match &msg {
            Msg::BeadsLoaded(Ok(all)) => Some(Ok(all.clone())),
            Msg::BeadsLoaded(Err(error)) => Some(Err(error.to_string())),
            Msg::BeadsChanged(changes) => {
                let old = last.as_ref().map(|all| all.to_vec());
                old.map(|all| Ok(changes.clone().apply(all)))
            }
            _ => None,
        };
        if let Some(found) = found {
            let found = found.map(Arc::new);
            if let Ok(all) = &found {
                last = Some(Arc::clone(all));
            }
            beads.send_replace(Some(found));
        }
        if tx.send(msg).is_err() {
            return;
        }
    }
}

/// Sends the runs at the start and after each change, also of another
/// process. It only reads.
pub(super) async fn records(mut source: Source, tx: MsgSender) {
    let mut last = None;
    let mut timer = tokio::time::interval(INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = timer.tick() => {}
            changed = source.beads.changed() => if changed.is_err() {
                return;
            },
        }
        source.beads.mark_unchanged();
        let Some(found) = source.read().await else {
            continue;
        };
        if last.as_ref() != Some(&found) {
            last = Some(found.clone());
            if tx.send(Msg::Runs(Box::new(Event::Found(found)))).is_err() {
                return;
            }
        }
    }
}

/// Sends the present runs, after a change of `bdm`.
pub(super) async fn refresh(source: &Source, tx: &MsgSender) {
    if let Some(found) = source.read().await {
        let _ = tx.send(Msg::Runs(Box::new(Event::Found(found))));
    }
}

/// Does a command on a run, and reads the runs again before its result shows.
pub(super) async fn run(
    env: DelegateEnv,
    bd: BdCli,
    source: Source,
    request: Request,
    tx: MsgSender,
) {
    let text = |error: anyhow::Error| clean_line(&format!("{error:#}"));
    let event = match request {
        Request::Plan { id, seq, work } => Event::Planned {
            seq,
            result: plan(&env, &id, work).await.map(Box::new).map_err(text),
        },
        Request::Do { id, work } => {
            let (result, used) = match act(&env, &bd, &id, *work).await {
                Ok((text, used)) => (Ok(text), used),
                Err(error) => (Err(text(error)), None),
            };
            refresh(&source, &tx).await;
            Event::Done { id, result, used }
        }
    };
    let _ = tx.send(Msg::Runs(Box::new(event)));
}

/// The message after a command, and the feature that it used.
type Outcome = (String, Option<Feature>);

async fn act(env: &DelegateEnv, bd: &BdCli, id: &str, work: runs::Work) -> anyhow::Result<Outcome> {
    match work {
        runs::Work::Voyage(control) => {
            let store = CourseStore::for_workspace(&env.paths, &env.workspace);
            let runtime = runtime(env)?;
            let done = control_voyage(runtime, &env.config, bd, &store, id, control.clone());
            let (voyage, warning) = done.await?;
            let text = done_text(&control, &voyage);
            let text = match warning {
                Some(warning) => format!("{text} Warning: {warning}"),
                None => text,
            };
            Ok((text, None))
        }
        runs::Work::Team(change) => change_team(&env.delegation(), id, change).await,
        runs::Work::Agent { action, size } => change_agent(runtime(env)?, &action, size).await,
        runs::Work::Permit { plan, consent } => permit(env, id, *plan, consent.as_deref()).await,
    }
}

fn runtime(env: &DelegateEnv) -> anyhow::Result<&Runtime> {
    env.runtime.as_ref().context("tmux is not available.")
}

/// A command on a delegated run. Each operation checks the caller.
pub(super) async fn change_team(
    delegation: &Delegation<'_>,
    id: &str,
    change: TeamChange,
) -> anyhow::Result<Outcome> {
    let (text, used) = match change {
        TeamChange::Pause => {
            let run = delegation.pause_run(Some(id)).await?;
            let text = format!("{} is paused. Its agents continue.", run.id);
            (text, Feature::DelegatePause)
        }
        TeamChange::Resume => {
            let run = delegation.resume_run(Some(id)).await?;
            let text = format!("{} is active again.", run.id);
            (text, Feature::DelegateResume)
        }
        TeamChange::HandOff => {
            let run = delegation.handoff_run(Some(id)).await?;
            let text = format!("{} is ended. bdm stopped no session.", run.id);
            (text, Feature::DelegateHandoff)
        }
        TeamChange::TakeBead(bead) => {
            let run = delegation.takeover_of(Some(id), &bead).await?;
            (takeover_text(run.mode, &bead), Feature::DelegateTakeover)
        }
        TeamChange::Reject => {
            delegation.run_to_reject().await?;
            // This gives an error when the run that the operator saw is ended.
            let run = delegation.reject(id, None).await?;
            let text = format!(
                "The proposal is rejected, and {} is ended. bdm removed nothing.",
                run.id
            );
            (text, Feature::DelegateReject)
        }
    };
    Ok((text, Some(used)))
}

/// A command on an agent session. It acts only on the start of the session that
/// the operator saw.
async fn change_agent(
    runtime: &Runtime,
    action: &Action,
    size: (u16, u16),
) -> anyhow::Result<Outcome> {
    runtime.check_caller(find_caller(runtime).await?.as_deref())?;
    let name = action.session.as_deref().context("no agent session")?;
    let view = runtime.find_session(name);
    let view = view.with_context(|| format!("the agent session {name} is gone"))?;
    let has_start = action.attempt.is_some();
    ensure!(has_start, "the action names no start of {name}");
    check_attempt(&view, action.attempt.as_deref())?;
    match action.kind {
        ActionKind::Stop => {
            runtime.stop_agent(name).await?;
            Ok((format!("Stopped {name}."), Some(Feature::SessionStop)))
        }
        ActionKind::Resume => {
            let (_, warnings) = resume_session(runtime, name, size).await?;
            let text = match warnings.is_empty() {
                true => format!("Resumed {name}."),
                false => format!("Resumed {name}. Warning: {}", warnings.join("; ")),
            };
            Ok((text, Some(Feature::SessionResume)))
        }
        ActionKind::Remove if view.session.worktree.is_some() => {
            let removed = runtime.remove_worktree(name, false).await?;
            let (_, text) = removed_text(name, &removed);
            Ok((text, Some(Feature::SessionRemove)))
        }
        ActionKind::Remove => {
            runtime.forget_session(name).await?;
            let text = format!("Removed the record of {name}.");
            Ok((text, Some(Feature::SessionRemove)))
        }
        kind => bail!("{} is no command on an agent session", kind.label()),
    }
}

/// Makes a plan for the operator. Each check of an approval is for the
/// operator, and the yes checks it again.
pub(super) async fn plan(env: &DelegateEnv, id: &str, work: PlanWork) -> anyhow::Result<Plan> {
    match work {
        PlanWork::Entry {
            seen,
            agent,
            confirmed,
        } => plan_entry(env, seen, agent, confirmed).await,
        PlanWork::Publish => {
            let ops = QueueOps::new(env.delegation(), runtime(env)?);
            let (entry, preview) = ops.check_start(id).await?;
            let Preview::Workflow(workflow) = &preview else {
                bail!("{id} is no workflow");
            };
            let text = workflow_text(workflow, &preview, Timing::Now);
            Ok(Plan::Publish {
                entry: Box::new(entry),
                preview: Box::new(preview),
                text,
            })
        }
        PlanWork::Proposal => {
            let (_, proposal, plan) = env.delegation().proposal_of(Some(id)).await?;
            let text = format!("{}\n\nThe proposal:\n{proposal}", plan.summary());
            Ok(Plan::Proposal { proposal, text })
        }
    }
}

/// The plan of the entry `seen` with the choices of the operator.
async fn plan_entry(
    env: &DelegateEnv,
    seen: Box<QueueEntry>,
    agent: Option<String>,
    mut confirmed: Option<ConfirmedStage>,
) -> anyhow::Result<Plan> {
    let ops = QueueOps::new(env.delegation(), runtime(env)?);
    ops.check_approve().await?;
    let adder = adder_text(&seen.added_by);
    let mut lines = vec![format!("Bead: {} · added by {adder}", seen.bead)];
    if let Some(workflow) = &seen.workflow {
        let workflow = ops.preview(workflow.request(&seen.bead)).await?;
        let preview = Preview::Workflow(Box::new(workflow.clone()));
        lines.push(workflow_text(&workflow, &preview, Timing::Queue));
    } else {
        if let Some(agent) = agent.as_ref().filter(|_| agent != seen.agent) {
            ops.check_agent(agent)?;
        }
        if let Some(stage) = &confirmed
            && let Err(error) = ops.check_stage(&seen.bead, stage).await
        {
            lines.push(format!("Warning: {}", no_stage_text(&seen.bead, &error)));
            confirmed = None;
        }
        let name = agent.as_deref().unwrap_or(&env.config.agent.default);
        lines.push(format!("Agent: {name}"));
        let options = StartOptions {
            agent: agent.clone(),
            promotion: confirmed.as_ref().map(|stage| stage.promotion.clone()),
            paths: confirmed.as_ref().and_then(|stage| stage.paths.clone()),
            ..StartOptions::default()
        };
        let starter = env.delegation().starter().await?;
        lines.extend(starter.finish(&seen.bead, &options).await?.lines());
        lines.push("Start: when an agent slot is free.".to_owned());
    }
    Ok(Plan::Entry {
        seen,
        agent,
        confirmed,
        text: lines.join("\n"),
    })
}

/// Does what the operator permitted: exactly the plan `seen`. A plan that
/// changed does nothing.
pub(super) async fn permit(
    env: &DelegateEnv,
    id: &str,
    seen: Plan,
    consent: Option<&Consent>,
) -> anyhow::Result<Outcome> {
    match seen {
        Plan::Entry {
            seen,
            agent,
            confirmed,
            text,
        } => {
            let now = plan_entry(env, seen.clone(), agent.clone(), confirmed.clone()).await?;
            ensure!(now.text() == text, StartError::Changed);
            let change = Change::Approve {
                seen,
                agent,
                confirmed,
            };
            let ops = QueueOps::new(env.delegation(), runtime(env)?);
            let outcome = run_change(&ops, change).await;
            ensure!(outcome.used.is_some(), "{}", outcome.text);
            Ok((outcome.text, outcome.used))
        }
        Plan::Publish { entry, preview, .. } => {
            let consent = consent.context("the plan has no yes")?;
            let ops = QueueOps::new(env.delegation(), runtime(env)?);
            let (now, plan) = ops.check_start(id).await?;
            let is_same = now == *entry && preview.is_current(&plan);
            ensure!(is_same, StartError::Changed);
            let started = ops.start(*entry, *preview, consent).await?;
            Ok((format!("Started {}.", started.run()), None))
        }
        Plan::Proposal { proposal, .. } => {
            let report = env.delegation().accept_for(Some(id), &proposal).await?;
            let text = format!(
                "The accept made {} and {}. It started no session.",
                counted(report.created.len(), "bead", "beads"),
                counted(report.dependencies.len(), "dependency", "dependencies")
            );
            Ok((text, Some(Feature::DelegateApply)))
        }
    }
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_beads::{BeadChanges, BeadId, BeadsError};
    use beadmux_core::delegate::{SessionIdentity, StepCaller};
    use beadmux_core::queue::{Adder, QueueStore};
    use beadmux_core::{AgentStatus, SessionStore};
    use chrono::Utc;

    use super::*;
    use crate::queue_starter::tests::Fixture;

    async fn next(rx: &mut mpsc::UnboundedReceiver<Msg>) -> Found {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(30), rx.recv());
            if let Msg::Runs(event) = msg.await.unwrap().unwrap()
                && let Event::Found(found) = *event
            {
                return found;
            }
        }
    }

    /// The title of the only run.
    fn title(found: &Found) -> Option<&str> {
        let [run] = &found.runs.runs[..] else {
            panic!("{found:?}");
        };
        run.scope.beads[0].title.as_deref()
    }

    #[tokio::test]
    async fn the_runs_follow_the_beads_of_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let workspace = dir.path().join("demo/.beads");
        let file = QueueStore::for_workspace(&paths, &workspace).record_file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let time = "2026-12-20T10:00:00Z";
        let entry = serde_json::json!({
            "bead": "x-1", "added_by": "operator", "added_at": time, "approved_at": time,
        });
        let queue = serde_json::json!({ "version": 2, "entries": [entry] });
        std::fs::write(&file, queue.to_string()).unwrap();

        let (synced, synced_rx) = mpsc::unbounded_channel();
        let (beads, beads_rx) = watch::channel(None);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let source = Source {
            paths,
            workspace,
            runtime: None,
            beads: beads_rx,
        };
        let tasks = [
            tokio::spawn(share_beads(synced_rx, beads, tx.clone())),
            tokio::spawn(records(source, tx)),
        ];
        synced
            .send(Msg::BeadsLoaded(Ok(vec![bead("x-1", "One")])))
            .unwrap();
        // The message goes to the application too.
        assert!(matches!(rx.recv().await, Some(Msg::BeadsLoaded(Ok(_)))));
        let found = next(&mut rx).await;
        assert_eq!(title(&found), Some("One"));
        assert_eq!(found.runs.problems[0].source, "sessions");
        let changes = BeadChanges {
            ids: vec![BeadId::from("x-1")],
            beads: vec![bead("x-1", "Two")],
        };
        synced.send(Msg::BeadsChanged(changes)).unwrap();
        assert_eq!(title(&next(&mut rx).await), Some("Two"));
        synced
            .send(Msg::BeadsLoaded(Err(BeadsError::Closed)))
            .unwrap();
        let found = next(&mut rx).await;
        assert_eq!(title(&found), None);
        assert!(found.runs.problems.iter().any(|p| p.source == "beads"));
        for task in tasks {
            task.abort();
        }
    }

    fn by_agent(fx: &Fixture, bead: &str) -> QueueEntry {
        let session = SessionIdentity::unknown("bdm-root-project");
        let store = fx.store();
        let added = store.add(Adder::Session(session), bead, None, None, Utc::now());
        added.unwrap();
        fx.entry(bead)
    }

    fn approval(entry: &QueueEntry) -> PlanWork {
        PlanWork::Entry {
            seen: Box::new(entry.clone()),
            agent: None,
            confirmed: None,
        }
    }

    #[tokio::test]
    async fn an_approval_is_for_the_entry_and_the_plan_that_the_operator_read() {
        let fx = Fixture::new();
        let mut env = fx.env().await;
        let seen = by_agent(&fx, "x-1");
        let id = seen.run();
        let first = plan(&env, &id, approval(&seen)).await.unwrap();
        for part in ["Bead: x-1", "Agent: claude", "when an agent slot is free"] {
            assert!(first.text().contains(part), "{}", first.text());
        }
        assert!(
            fx.entry("x-1").approved_at.is_none(),
            "a plan permits nothing"
        );

        // An agent cannot make the plan, and cannot permit it.
        env.caller = Some("bdm-x-1".to_owned());
        plan(&env, &id, approval(&seen)).await.unwrap_err();
        let refused = permit(&env, &id, first.clone(), None).await;
        refused.unwrap_err();
        env.caller = None;

        // A plan with another text is not the one that the operator read.
        let mut old = first.clone();
        let Plan::Entry { text, .. } = &mut old else {
            panic!("{old:?}");
        };
        text.push_str(" changed");
        let error = permit(&env, &id, old, None).await.unwrap_err();
        assert!(error.to_string().contains("the plan is not the one"));

        // The agent replaces its entry during the question.
        fx.store().remove(&StepCaller::Operator, "x-1").unwrap();
        let newer = by_agent(&fx, "x-1");
        permit(&env, &id, first, None).await.unwrap_err();
        assert!(fx.entry("x-1").approved_at.is_none());

        let now = plan(&env, &newer.run(), approval(&newer)).await.unwrap();
        let (_, used) = permit(&env, &newer.run(), now, None).await.unwrap();
        assert_eq!(used, Some(Feature::QueueApprove));
        assert!(fx.entry("x-1").approved_at.is_some());
    }

    #[tokio::test]
    async fn a_command_on_an_agent_acts_only_on_the_start_that_the_operator_saw() {
        let fx = Fixture::new();
        let env = fx.env().await;
        let store = SessionStore::for_workspace(&env.paths, &env.workspace);
        let ended = AgentStatus::Exited { code: Some(0) };
        let mut session = crate::tui::testutil::session("x-1", ended).session;
        session.worktree = None;
        let name = session.name.clone();
        store.update(|all| all.push(session)).unwrap();
        // A new process reads the record.
        let env = DelegateEnv {
            runtime: fx.env().await.runtime,
            ..env
        };
        let (_keep, beads) = watch::channel(Some(Ok(Arc::new(vec![bead("x-1", "One")]))));
        let source = Source {
            paths: env.paths.clone(),
            workspace: env.workspace.clone(),
            runtime: env.runtime.clone(),
            beads,
        };
        let found = source.read().await.unwrap();
        let run = found.runs.find(&name).unwrap();
        let seen = run.action(ActionKind::Remove).unwrap().clone();
        let runtime = env.runtime.as_ref().unwrap();
        for attempt in [Some("2020-01-01T00:00:00Z".to_owned()), None] {
            let old = Action {
                attempt,
                ..seen.clone()
            };
            change_agent(runtime, &old, (80, 24)).await.unwrap_err();
            assert_eq!(store.load().unwrap().len(), 1);
        }
        let (text, used) = change_agent(runtime, &seen, (80, 24)).await.unwrap();
        assert!(text.contains(&name), "{text}");
        assert_eq!(used, Some(Feature::SessionRemove));
        assert!(store.load().unwrap().is_empty());
    }
}
