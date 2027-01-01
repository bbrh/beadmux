//! The requests of the start window (ARCHITECTURE 9.5). A start uses
//! [`crate::start::Starter`], and the queue the operations of `bdm queue`.

use anyhow::{Context as _, ensure};
use beadmux_core::decisions::clean_line;
use beadmux_core::start::{
    Consent, Issue, Mode, Preview, Request as Work, StartError, WorkflowRequest,
};

use crate::delegate::DelegateEnv;
use crate::queue_ops::QueueOps;
use crate::start::Started;
use crate::tui::start::{Event, Order, Request, Timing};

pub(super) async fn run(env: &DelegateEnv, request: Request) -> Event {
    let text = |error: anyhow::Error| clean_line(&format!("{error:#}"));
    match request {
        Request::Preview { id, order } => Event::Previewed {
            id,
            result: preview(env, *order).await.map(Box::new).map_err(text),
        },
        Request::Start {
            id,
            order,
            seen,
            consent,
        } => {
            let (result, run) = match start(env, *order, *seen, &consent).await {
                Ok((text, run)) => (Ok(text), run),
                Err(error) => (Err(text(error)), None),
            };
            Event::Started { id, result, run }
        }
    }
}

/// The queue of the project, and the request for it. Only a workflow on a bead
/// comes here: an agent alone uses `Change::Add`.
fn queued<'a>(
    env: &'a DelegateEnv,
    order: &'a Order,
) -> anyhow::Result<(QueueOps<'a>, &'a WorkflowRequest, &'a str)> {
    let Work::Workflow(request) = &order.work else {
        return Err(StartError::NotQueued.into());
    };
    let Issue::Bead(bead) = &request.issue else {
        return Err(StartError::NotQueued.into());
    };
    let runtime = env.runtime.as_ref().context("tmux is not available.")?;
    Ok((QueueOps::new(env.delegation(), runtime), request, bead))
}

async fn preview(env: &DelegateEnv, order: Order) -> anyhow::Result<Preview> {
    let preview = match order.timing {
        Timing::Now => {
            let starter = env.delegation().starter().await?;
            starter.preview(order.work).await?
        }
        Timing::Queue => {
            let (ops, request, bead) = queued(env, &order)?;
            ops.check_add(bead, None).await?;
            Preview::Workflow(Box::new(ops.preview(request.clone()).await?))
        }
    };
    preview.check()?;
    Ok(preview)
}

/// Starts exactly the plan `seen`. Gives the message, and the coordinated run.
async fn start(
    env: &DelegateEnv,
    order: Order,
    seen: Preview,
    consent: &Consent,
) -> anyhow::Result<(String, Option<String>)> {
    let now = preview(env, order.clone()).await?;
    ensure!(seen.is_current(&now), StartError::Changed);
    if order.timing == Timing::Queue {
        return Ok((add(env, &order, &seen).await?, None));
    }
    let what = match &seen {
        Preview::Workflow(plan) if plan.is_simulation => "the simulation of ",
        Preview::Workflow(_) | Preview::Agent(_) | Preview::Coordinated(_) => "",
    };
    let starter = env.delegation().starter().await?;
    let started = starter.start(seen, Some(consent)).await?;
    let text = match &started {
        Started::Agent { view, .. } => format!("Started the agent session {}.", view.session.name),
        Started::Workflow(voyage) => {
            let name = clean_line(&voyage.course().name);
            format!("Started {what}{name}: {}. W shows it.", voyage.start.id)
        }
        Started::Coordinated(run) => format!(
            "Started the delegated run {} with the coordinator session {}.",
            run.id,
            run.coordinator_session.as_deref().unwrap_or_default()
        ),
    };
    let run = match started {
        Started::Coordinated(run) => Some(run.id.clone()),
        Started::Agent { .. } | Started::Workflow(_) => None,
    };
    Ok((text, run))
}

/// Adds the workflow. The permission to publish comes later: the operator gives
/// it at the start of the entry.
async fn add(env: &DelegateEnv, order: &Order, seen: &Preview) -> anyhow::Result<String> {
    let (ops, request, bead) = queued(env, order)?;
    let Preview::Workflow(plan) = seen else {
        return Err(StartError::NotQueued.into());
    };
    let wish = match &request.mode {
        Mode::Real(wish) => wish.clone(),
        Mode::Simulation => return Err(StartError::NotQueued.into()),
    };
    let publishes = wish.is_some();
    let new = ops.check_add(bead, None).await?;
    let waits = new.waits();
    let position = ops.add_workflow(new, plan, wish).await?;
    let mut text = format!("Added {bead} to the queue at position {position}.");
    if waits {
        text.push_str(" The operator must approve it.");
    }
    if publishes {
        text.push_str(" You permit its publishing at the start: Q, then a.");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use beadmux_core::config::CheckConfig;
    use beadmux_core::course::{CourseStore, examples};
    use beadmux_core::start::{Mode, Steps};

    use super::*;
    use crate::queue_starter::tests::Fixture;

    fn fixture() -> Fixture {
        let mut fx = Fixture::new();
        fx.config.agent.sandbox = true;
        fx.config.delegate.checks = vec![CheckConfig {
            name: "unit".to_owned(),
            command: vec!["true".to_owned()],
            required: true,
            timeout_secs: 60,
            project: None,
        }];
        fx
    }

    fn order(bead: &str, mode: Mode, timing: Timing) -> Box<Order> {
        let request = WorkflowRequest {
            issue: Issue::Bead(bead.to_owned()),
            steps: Steps::Named(examples::local().name),
            inputs: [].into(),
            mode,
        };
        Box::new(Order {
            work: Work::Workflow(request),
            timing,
        })
    }

    async fn plan(env: &DelegateEnv, order: &Order) -> Result<Box<Preview>, String> {
        let request = Request::Preview {
            id: 1,
            order: Box::new(order.clone()),
        };
        match run(env, request).await {
            Event::Previewed { id: 1, result } => result,
            other => panic!("{other:?}"),
        }
    }

    async fn accept(
        env: &DelegateEnv,
        order: &Order,
        seen: Box<Preview>,
    ) -> Result<String, String> {
        let request = Request::Start {
            id: 2,
            order: Box::new(order.clone()),
            consent: Box::new(seen.accept()),
            seen,
        };
        match run(env, request).await {
            Event::Started { id: 2, result, .. } => result,
            other => panic!("{other:?}"),
        }
    }

    /// The number of workflow runs in the project.
    fn runs(env: &DelegateEnv) -> usize {
        let store = CourseStore::for_workspace(&env.paths, &env.workspace);
        store.history().unwrap().len()
    }

    #[tokio::test]
    async fn an_accepted_plan_starts_exactly_its_kind_of_work() {
        let fx = fixture();
        let env = &fx.env().await;
        let (real, simulation) = (
            order("x-1", Mode::Real(None), Timing::Now),
            order("x-1", Mode::Simulation, Timing::Now),
        );
        let seen = plan(env, &simulation).await.unwrap();
        assert!(runs(env) == 0, "a plan starts nothing");
        // The yes to a simulation starts no real work, and the other way.
        let text = accept(env, &real, seen.clone()).await.unwrap_err();
        assert!(text.contains("the plan is not the one"), "{text}");
        let of_real = plan(env, &real).await.unwrap();
        accept(env, &simulation, of_real).await.unwrap_err();
        // A plan of another bead is an old plan.
        let other = order("x-2", Mode::Simulation, Timing::Now);
        accept(env, &other, seen.clone()).await.unwrap_err();
        assert!(runs(env) == 0 && fx.queue().is_empty());

        let text = accept(env, &simulation, seen).await.unwrap();
        assert!(text.starts_with("Started the simulation of "), "{text}");
        assert_eq!(runs(env), 1);
    }

    #[tokio::test]
    async fn the_queue_gets_the_accepted_workflow_and_nothing_starts() {
        let fx = fixture();
        let env = &fx.env().await;
        let queued = order("x-2", Mode::Real(None), Timing::Queue);
        let seen = plan(env, &queued).await.unwrap();
        assert!(fx.queue().is_empty());
        let text = accept(env, &queued, seen.clone()).await.unwrap();
        assert!(text.contains("at position 1"), "{text}");
        assert_eq!(fx.queue(), ["x-2"]);
        assert!(fx.entry("x-2").workflow.is_some());
        assert!(runs(env) == 0);
        // A second yes to the same plan adds no second entry.
        accept(env, &queued, seen).await.unwrap_err();
        assert_eq!(fx.queue(), ["x-2"]);

        // A simulation and a coordinated run cannot wait.
        let simulation = order("x-3", Mode::Simulation, Timing::Queue);
        if let Ok(seen) = plan(env, &simulation).await {
            accept(env, &simulation, seen).await.unwrap_err();
        }
        assert_eq!(fx.queue(), ["x-2"]);
    }
}
