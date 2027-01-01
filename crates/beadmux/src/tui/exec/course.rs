//! The requests of the workflow editor (ARCHITECTURE 9.17). A start uses
//! [`Starter`].

use anyhow::Context as _;
use beadmux_core::course::{CheckedStart, CourseStore};
use beadmux_core::delegate::StepCaller;
use beadmux_core::start::{Mode, Request as StartRequest, WorkflowRequest};

use crate::cli::course::caller;
use crate::delegate::DelegateEnv;
use crate::start::Starter;
use crate::tui::course::{Event, Found, Request};

pub(super) async fn run(env: &DelegateEnv, request: Request) -> Event {
    let store = CourseStore::for_workspace(&env.paths, &env.workspace);
    match request {
        Request::Load => {
            let found = store.run(|store| Ok((store.load()?, store.history())));
            Event::Loaded(match found.await {
                Ok((library, voyages)) => Ok(Found {
                    library,
                    voyages: voyages.map_err(|e| e.to_string()),
                }),
                Err(error) => Err(error.to_string()),
            })
        }
        Request::Save {
            window,
            course,
            seen,
        } => {
            let result = save(env, &store, course.as_ref().clone(), seen.map(|s| *s)).await;
            Event::Saved {
                window,
                course,
                result: result.map_err(|e| format!("{e:#}")),
            }
        }
        Request::Start { window, start } => {
            let name = start.course().name.clone();
            let result = simulate(env, &start).await.map_err(|e| format!("{e:#}"));
            Event::Started {
                window,
                name,
                result,
            }
        }
    }
}

/// Starts a simulation of the plan of the window. Returns the id of its run.
async fn simulate(env: &DelegateEnv, start: &CheckedStart) -> anyhow::Result<String> {
    let runtime = env.runtime.as_ref().context("tmux is not available.")?;
    let caller = caller(runtime).await?;
    let starter = Starter::new(runtime, &env.config, env.beads.as_ref(), caller);
    let request = WorkflowRequest::of(start, Mode::Simulation)?;
    let preview = starter.preview(StartRequest::Workflow(request)).await?;
    Ok(starter.start(preview, None).await?.run())
}

async fn save(
    env: &DelegateEnv,
    store: &CourseStore,
    course: beadmux_core::course::Course,
    seen: Option<beadmux_core::course::Course>,
) -> anyhow::Result<()> {
    let caller = match &env.runtime {
        Some(runtime) => caller(runtime).await?,
        None => env
            .caller
            .clone()
            .map_or(StepCaller::Operator, StepCaller::Unknown),
    };
    let saved = store.run(move |store| store.save_course(&caller, &course, seen.as_ref()));
    Ok(saved.await?)
}
