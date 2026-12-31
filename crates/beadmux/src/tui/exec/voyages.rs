//! The reads and the commands of the voyages (ARCHITECTURE 9.18), with the
//! functions of `bdm course`.

use std::time::Duration;

use beadmux_beads::BdCli;
use beadmux_core::course::CourseStore;

use super::MsgSender;
use crate::cli::course::control_voyage;
use crate::delegate::DelegateEnv;
use crate::tui::app::{Msg, done_text};
use crate::tui::voyages::{Event, Request};

const INTERVAL: Duration = Duration::from_secs(3);

async fn read(store: &CourseStore) -> Event {
    let fleet = store.run(|store| store.fleet()).await;
    Event::Fleet(fleet.map_err(|e| e.to_string()))
}

/// Sends the voyages at the start and after each change, also of another
/// process. It only reads.
pub(super) async fn records(store: CourseStore, tx: MsgSender) {
    let mut last = None;
    let mut timer = tokio::time::interval(INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        let event = read(&store).await;
        let Event::Fleet(found) = &event else {
            continue;
        };
        if last.as_ref() != Some(found) {
            last = Some(found.clone());
            if tx.send(Msg::Voyage(Box::new(event))).is_err() {
                return;
            }
        }
    }
}

/// Does a command, and reads the voyages again before its result shows.
pub(super) async fn run(env: DelegateEnv, bd: BdCli, request: Request, tx: MsgSender) {
    let store = CourseStore::for_workspace(&env.paths, &env.workspace);
    let Request { id, control } = request;
    let result = match &env.runtime {
        Some(runtime) => control_voyage(runtime, &env.config, &bd, &store, &id, control.clone())
            .await
            .map(|(voyage, warning)| {
                let text = done_text(&control, &voyage);
                match warning {
                    Some(warning) => format!("{text} Warning: {warning}"),
                    None => text,
                }
            })
            .map_err(|e| format!("{e:#}")),
        None => Err("tmux is not available.".to_owned()),
    };
    let _ = tx.send(Msg::Voyage(Box::new(read(&store).await)));
    let _ = tx.send(Msg::Voyage(Box::new(Event::Done { id, result })));
}
