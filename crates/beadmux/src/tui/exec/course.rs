//! The requests of the window Chart a course (ARCHITECTURE 9.17), with the
//! functions of `bdm course`.

use beadmux_core::course::CourseStore;
use beadmux_core::delegate::StepCaller;

use crate::cli::course::{caller, start_simulation};
use crate::delegate::DelegateEnv;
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
            let result = match &env.runtime {
                Some(runtime) => start_simulation(runtime, *start)
                    .await
                    .map(|voyage| voyage.start.id)
                    .map_err(|e| format!("{e:#}")),
                None => Err("tmux is not available.".to_owned()),
            };
            Event::Started {
                window,
                name,
                result,
            }
        }
    }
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
