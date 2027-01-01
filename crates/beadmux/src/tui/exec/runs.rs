//! The reads of the runs and the commands on a voyage (ARCHITECTURE 9.18),
//! with the functions of `bdm run` and `bdm course`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use beadmux_beads::{BdCli, Bead};
use beadmux_core::Paths;
use beadmux_core::course::CourseStore;
use beadmux_core::runs::Work;
use beadmux_core::runtime::Runtime;
use tokio::sync::{mpsc, watch};

use super::MsgSender;
use crate::cli::course::control_voyage;
use crate::delegate::DelegateEnv;
use crate::tui::app::{Msg, done_text};
use crate::tui::runs::{Event, Found, Request};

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
    async fn read(&self) -> Option<Found> {
        let beads = self.beads.borrow().clone()?;
        let sessions = match &self.runtime {
            Some(runtime) => Ok(runtime.sessions().borrow().to_vec()),
            None => Err("tmux is not available".to_owned()),
        };
        let (paths, workspace) = (self.paths.clone(), self.workspace.clone());
        let read = move || {
            let beads = beads.map(|beads| beads.to_vec());
            let fleet = CourseStore::for_workspace(&paths, &workspace).fleet();
            Found {
                runs: Work::read(&paths, &workspace, sessions, beads).runs(),
                // `runs` has the same error in its problems.
                fleet: fleet.unwrap_or_default(),
            }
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

/// Does a command on a voyage, and reads the runs again before its result
/// shows.
pub(super) async fn run(
    env: DelegateEnv,
    bd: BdCli,
    source: Source,
    request: Request,
    tx: MsgSender,
) {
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
    if let Some(found) = source.read().await {
        let _ = tx.send(Msg::Runs(Box::new(Event::Found(found))));
    }
    let _ = tx.send(Msg::Runs(Box::new(Event::Done { id, result })));
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_beads::{BeadChanges, BeadId, BeadsError};
    use beadmux_core::queue::QueueStore;

    use super::*;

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
}
