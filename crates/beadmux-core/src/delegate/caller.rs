//! Who asks for a step of a run, and what this caller can do.
//!
//! The coordinator of a run can change ([`super::Steps::replace_coordinator`]).
//! Thus a step checks its caller while it holds the step lock, against the
//! record of that time, and not before it. The check compares the session
//! identity: a session name is free again after a removal.

use chrono::{DateTime, Utc};

use super::run::{RunRecord, RunStore, SessionIdentity, StepLock};
use super::{DelegateError, Result};

/// The caller of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepCaller {
    /// The operator: a shell or the TUI, not an agent session.
    Operator,
    /// An agent session. An identity that is unknown can do no step of a
    /// plan or implement run.
    Session(SessionIdentity),
    /// A process with a name in `BDM_SESSION` that is not an agent session
    /// of this workspace. It is not the operator, and it can do no step.
    Unknown(String),
}

impl StepCaller {
    /// Refuses each caller that is not the operator. `what` names the step, for example `take a
    /// bead over`.
    pub fn check_operator(&self, what: &'static str) -> Result<()> {
        match self {
            Self::Operator => Ok(()),
            Self::Session(session) => Err(DelegateError::OperatorOnly {
                what,
                session: session.name.clone(),
            }),
            Self::Unknown(name) => Err(DelegateError::UnknownCaller {
                who: "the operator".to_owned(),
                what,
                name: name.clone(),
            }),
        }
    }

    /// Refuses a caller that is not the operator and not the coordinator of `run`
    /// ([`RunRecord::is_coordinator`]).
    pub fn check_coordinator(&self, run: &RunRecord, what: &'static str) -> Result<()> {
        match self {
            Self::Operator => Ok(()),
            Self::Session(session) if run.is_coordinator(session) => Ok(()),
            Self::Session(session) if run.replaced.iter().any(|old| old.is_same(session)) => {
                Err(DelegateError::ReplacedCoordinator {
                    id: run.id.clone(),
                    what,
                    session: session.name.clone(),
                })
            }
            Self::Session(session) => Err(DelegateError::NotCoordinator {
                id: run.id.clone(),
                what,
                session: session.name.clone(),
            }),
            Self::Unknown(name) => Err(DelegateError::UnknownCaller {
                who: format!(
                    "the coordinator of the delegated run {} or the operator",
                    run.id
                ),
                what,
                name: name.clone(),
            }),
        }
    }
}

/// Reads the run `id` for a step of its coordinator or of the operator. The
/// caller holds the step lock.
///
/// A record of version 1 has only the name of the coordinator. The first step
/// of the coordinator stores its identity, so a later session with this name
/// is not the coordinator.
pub(super) async fn load_for_coordinator(
    store: &RunStore,
    id: &str,
    _lock: &StepLock,
    caller: &StepCaller,
    what: &'static str,
    now: DateTime<Utc>,
) -> Result<RunRecord> {
    let run = store.load_async(id).await?;
    caller.check_coordinator(&run, what)?;
    let is_known = run.coordinator_identity().is_none_or(|c| c.is_known());
    match caller {
        StepCaller::Session(session) if !is_known && session.is_known() && run.is_open() => {
            let session = session.clone();
            store
                .update_async(id, now, move |record| {
                    record.pin_coordinator(session);
                    Ok(())
                })
                .await?;
            store.load_async(id).await
        }
        _ => Ok(run),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::delegate::run::{NewRun, RunAgent, RunLimits, RunMode, RunScope};

    /// A deliver run has no recovery, so the name of its coordinator is
    /// sufficient. Another run also compares the identity.
    #[test]
    fn the_coordinator_of_a_deliver_run_is_the_session_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let session = |name: &str, minute| SessionIdentity {
            name: name.to_owned(),
            started_at: Some(now + TimeDelta::minutes(minute)),
            resume_id: None,
        };
        for mode in [RunMode::Implement, RunMode::Deliver] {
            let new = NewRun {
                mode,
                source_run: None,
                goal: "Do it.".to_owned(),
                scope: RunScope::default(),
                limits: RunLimits {
                    max_workers: 1,
                    max_attempts: 1,
                },
                coordinator: RunAgent::default(),
                worker: RunAgent::default(),
                claimant: "Operator".to_owned(),
                project_root: dir.path().to_owned(),
                routing: None,
            };
            let store = RunStore::new(dir.path().join(format!("{mode:?}")));
            let mut run = store.create(new, now).unwrap();
            run.set_coordinator(session("bdm-root", 1));
            let check = |caller| StepCaller::Session(caller).check_coordinator(&run, "end the run");
            check(session("bdm-root", 1)).unwrap();
            for caller in [session("bdm-root", 2), SessionIdentity::unknown("bdm-root")] {
                assert_eq!(check(caller).is_ok(), mode == RunMode::Deliver);
            }
            assert!(check(session("bdm-other", 1)).is_err());
            let unknown = StepCaller::Unknown("bdm-root-2".to_owned());
            let error = unknown.check_coordinator(&run, "end the run").unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("or the operator can end the run. BDM_SESSION")
            );
        }
    }
}
