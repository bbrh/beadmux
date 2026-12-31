//! The real adapter of Import from Linear and Read bead for the driver of a
//! course (ARCHITECTURE 8.40): `bd`, and the reader sessions of the runtime.

use beadmux_beads::{BdCli, BeadId};
use beadmux_core::course::intake::{Intake, Reader, ReaderStatus, Readers, Secrets};
use beadmux_core::paths::READING_FILE_NAME;
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::slots::StartSlot;
use beadmux_core::{AgentStatus, ReadingBrief, ReadingTask};
use uuid::Uuid;

use super::result::{ResultError, read_untrusted_file};
use crate::delegate::exited_at_once;

/// The size of the terminal of a reader session.
const SIZE: (u16, u16) = (120, 40);

pub(super) fn adapter(runtime: &Runtime, bd: BdCli) -> Intake<BdCli, Sessions<'_>> {
    Intake::new(bd, Sessions { runtime }, secrets())
}

/// The credentials of Linear in the environment of the driver.
pub(super) fn secrets() -> Secrets {
    // A name or a value that is not UTF-8 is not a Linear key.
    let env = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    Secrets::new(env)
}

/// The untrusted result file `file` of a session. `None`: there is no file.
pub(super) async fn result_of(
    runtime: &Runtime,
    session: &str,
    file: &'static str,
) -> Result<Option<Result<String, String>>, String> {
    let dir = runtime.paths().session_result_dir(session);
    let read = move || match read_untrusted_file(&dir, file) {
        Ok((text, _)) => Some(Ok(text)),
        Err(ResultError::Missing(_)) => None,
        Err(error) => Some(Err(error.to_string())),
    };
    let result = tokio::task::spawn_blocking(read).await;
    result.map_err(|error| error.to_string())
}

/// Refuses a session that exited at once and left no `file`. An agent can also
/// end its work that fast, so the next look at the session judges a file.
pub(super) async fn check_started(
    runtime: &Runtime,
    session: &str,
    file: &'static str,
) -> Result<(), String> {
    let Some(status) = exited_at_once(runtime, session).await else {
        return Ok(());
    };
    match result_of(runtime, session, file).await? {
        Some(_) => Ok(()),
        None => Err(format!("the agent in {session} exited at once: {status}")),
    }
}

/// The reader sessions of the project.
pub(super) struct Sessions<'a> {
    runtime: &'a Runtime,
}

impl Readers for Sessions<'_> {
    async fn start(
        &mut self,
        bead: &BeadId,
        operation: Uuid,
        prompt: String,
        slot: Option<StartSlot>,
    ) -> Result<String, String> {
        let head_oid = self.runtime.reading_commit().await;
        let brief = ReadingBrief {
            operation,
            head_oid: head_oid.map_err(|error| error.to_string())?,
            task: ReadingTask::Bead,
            prompt,
            diff: None,
        };
        let options = StartOptions {
            size: SIZE,
            slot,
            ..StartOptions::default()
        };
        let started = self
            .runtime
            .start_reading(bead.as_str(), &brief, options)
            .await
            .map_err(|error| error.to_string())?;
        let name = started.view.session.name;
        check_started(self.runtime, &name, READING_FILE_NAME).await?;
        Ok(name)
    }

    async fn find(&mut self, operation: Uuid) -> Result<Option<Reader>, String> {
        let refreshed = self.runtime.refresh().await;
        refreshed.map_err(|error| error.to_string())?;
        let views = self.runtime.sessions().borrow().clone();
        let is_it = |reading: &beadmux_core::Reading| reading.operation == operation;
        let found = views
            .iter()
            .find(|view| view.session.reading.as_ref().is_some_and(is_it));
        let Some(view) = found else {
            return Ok(None);
        };
        let session = view.session.name.clone();
        let status = match view.status {
            AgentStatus::Starting | AgentStatus::Running => ReaderStatus::Working,
            AgentStatus::Waiting => ReaderStatus::Dialog,
            AgentStatus::Idle | AgentStatus::Unknown => ReaderStatus::Idle,
            AgentStatus::Exited { .. } => ReaderStatus::Ended,
        };
        let result = result_of(self.runtime, &session, READING_FILE_NAME).await?;
        Ok(Some(Reader {
            session,
            status,
            result,
        }))
    }

    async fn stop(&mut self, session: &str) {
        if let Err(error) = self.runtime.stop_agent(session).await {
            tracing::warn!(%error, session, "cannot stop the reader session");
        }
    }
}
