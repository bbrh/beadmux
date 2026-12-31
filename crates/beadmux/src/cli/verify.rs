//! The machine behind Verify completeness and Run tests for the driver of a
//! course (ARCHITECTURE 8.43): git, the present configuration, and the
//! sandboxed sessions of the runtime.

use beadmux_beads::BdCli;
use beadmux_core::course::verify::{Bench, Examiner, Place, Review, Seat, Sitting, Verifier};
use beadmux_core::course::{AgentChoice, CourseStore};
use beadmux_core::delegate::SessionIdentity;
use beadmux_core::delegate::deliver::TreeState;
use beadmux_core::paths::{CHECK_REPORT_FILE_NAME, COMPLETENESS_FILE_NAME};
use beadmux_core::runtime::SessionView;
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::slots::StartSlot;
use beadmux_core::{
    CheckConfig, ChecksBrief, Config, ConfigOverrides, CoreError, EffortChoice, ModelChoice,
    ReadingBrief, ReadingTask, worktree,
};

use super::intake;
use super::result::{ResultError, read_untrusted_file};
use crate::delegate::exited_at_once;

/// The size of the terminal of a session that nobody shows yet.
const SIZE: (u16, u16) = (120, 40);
/// The name of the sandbox in the evidence of a reviewer.
const READER_SANDBOX: &str = "reader";

pub(super) fn adapter<'a>(
    runtime: &'a Runtime,
    store: &CourseStore,
    beads: &'a BdCli,
) -> Verifier<'a, Sessions<'a>> {
    let bench = Sessions { runtime };
    Verifier::new(store.clone(), beads, bench, intake::secrets())
}

/// The examining sessions of the project.
pub(super) struct Sessions<'a> {
    runtime: &'a Runtime,
}

fn text(error: impl ToString) -> String {
    error.to_string()
}

fn options(agent: &AgentChoice, slot: Option<StartSlot>) -> StartOptions {
    StartOptions {
        size: SIZE,
        agent: agent.agent.clone(),
        model: agent.model.clone().map(ModelChoice::Model),
        effort: agent.effort.clone().map(EffortChoice::Level),
        slot,
        ..StartOptions::default()
    }
}

impl Sessions<'_> {
    fn root(&self) -> &std::path::Path {
        &self.runtime.options().project_root
    }

    async fn views(&self) -> Result<Vec<SessionView>, String> {
        self.runtime.refresh().await.map_err(text)?;
        Ok(self.runtime.sessions().borrow().to_vec())
    }

    async fn check_started(&self, name: &str) -> Result<(), String> {
        match exited_at_once(self.runtime, name).await {
            Some(status) => Err(format!("the agent in {name} exited at once: {status}")),
            None => Ok(()),
        }
    }
}

impl Bench for Sessions<'_> {
    async fn place(&self, branch: &str) -> Result<Option<Place>, String> {
        let review = match self.runtime.branch_review(branch, None).await {
            Ok(review) => review,
            Err(CoreError::UnknownBranch(_)) => return Ok(None),
            Err(error) => return Err(text(error)),
        };
        let base = worktree::review_base(self.root(), &review.base, &review.head_oid).await;
        Ok(Some(Place {
            base: base.map_err(text)?,
            head: review.head_oid,
        }))
    }

    async fn diff(&self, base: &str, commit: &str) -> Result<String, String> {
        let workspace = &self.runtime.options().workspace;
        let diff = worktree::change(self.root(), workspace, base, commit).await;
        diff.map_err(text)
    }

    async fn checks(&self) -> Result<Vec<CheckConfig>, String> {
        let paths = self.runtime.paths().clone();
        let root = self.root().to_path_buf();
        // The driver can run for hours, and the operator can change the file.
        let read = move || {
            let config = Config::load(&paths, Some(&root), &ConfigOverrides::default());
            config.map(|(config, _)| config.delegate.checks_for(&root))
        };
        let read = tokio::task::spawn_blocking(read).await.map_err(text)?;
        read.map_err(text)
    }

    async fn authors(&self, bead: &str) -> Result<Vec<String>, String> {
        let views = self.views().await?;
        let sessions = views.into_iter().map(|view| view.session);
        let authors = sessions.filter(|session| session.bead_id == bead && !session.is_review());
        Ok(authors.map(|session| session.name).collect())
    }

    async fn start_review(
        &self,
        review: Review<'_>,
        slot: Option<StartSlot>,
    ) -> Result<(), String> {
        let brief = ReadingBrief {
            operation: review.operation,
            head_oid: review.commit.to_owned(),
            task: ReadingTask::Completeness,
            prompt: review.prompt,
            diff: Some(review.diff),
        };
        let options = options(review.agent, slot);
        let started = self
            .runtime
            .start_reading(review.bead, &brief, options)
            .await;
        let started = started.map_err(text)?;
        self.check_started(&started.view.session.name).await
    }

    async fn start_checks(
        &self,
        run: &str,
        commit: &str,
        checks: &[CheckConfig],
        slot: Option<StartSlot>,
    ) -> Result<(), String> {
        let brief = ChecksBrief {
            run: run.to_owned(),
            head_oid: commit.to_owned(),
            checks: checks.to_vec(),
            voyage: true,
        };
        let options = options(&AgentChoice::default(), slot);
        let started = self.runtime.start_validation(&brief, options).await;
        let started = started.map_err(text)?;
        self.check_started(&started.view.session.name).await
    }

    async fn find(&self, seat: &Seat) -> Result<Option<Sitting>, String> {
        let views = self.views().await?;
        let found = views.into_iter().find_map(|view| {
            let (reading, checks) = (&view.session.reading, &view.session.validation);
            let (commit, sandbox, file) = match (seat, reading, checks) {
                (Seat::Reviewer(operation), Some(reading), _)
                    if reading.operation == *operation
                        && reading.task == ReadingTask::Completeness =>
                {
                    let sandbox = READER_SANDBOX.to_owned();
                    (reading.head_oid.clone(), sandbox, COMPLETENESS_FILE_NAME)
                }
                (Seat::Checks(run), _, Some(checks)) if checks.run == *run && checks.voyage => {
                    let sandbox = checks.sandbox.clone();
                    (checks.head_oid.clone(), sandbox, CHECK_REPORT_FILE_NAME)
                }
                _ => return None,
            };
            Some((view, commit, sandbox, file))
        });
        let Some((view, commit, sandbox, file)) = found else {
            return Ok(None);
        };
        let session = &view.session;
        let dir = self.runtime.paths().session_result_dir(&session.name);
        let read = move || match read_untrusted_file(&dir, file) {
            Ok((text, _)) => Some(Ok(text)),
            Err(ResultError::Missing(_)) => None,
            Err(error) => Some(Err(error.to_string())),
        };
        let result = tokio::task::spawn_blocking(read).await.map_err(text)?;
        let is_sandboxed = session.sandbox == Some(true);
        Ok(Some(Sitting {
            examiner: Examiner {
                session: SessionIdentity::of(session),
                agent: session.agent.clone(),
                model: session.model.clone(),
                sandbox: if is_sandboxed { sandbox } else { String::new() },
            },
            commit,
            status: view.status,
            result,
        }))
    }

    async fn tree(&self, session: &str) -> Result<TreeState, String> {
        let state = self.runtime.worktree_head(session).await;
        let (head, changed) = state.map_err(text)?;
        Ok(TreeState { head, changed })
    }

    async fn stop(&self, session: &str) {
        if let Err(error) = self.runtime.stop_agent(session).await {
            tracing::warn!(%error, session, "cannot stop the examining session");
        }
    }
}
