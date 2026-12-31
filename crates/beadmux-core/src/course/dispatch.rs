//! The way from an action to its real adapter (ARCHITECTURE 8.39).
//!
//! [`Action::adapter`] tells which adapter an action has. A new adapter gets a
//! variant of [`Adapter`] and a field of [`Adapters`].

use super::Action;
use super::catalog::Adapter;
use super::question::Revision;
use super::runner::{Actions, Found, Observed, Outcome, Report, Voyage};
use crate::slots::StartSlot;

/// The adapters of a real voyage.
pub struct Adapters<I, W, V, P> {
    pub intake: I,
    pub worker: W,
    pub verifier: V,
    pub publisher: P,
}

fn unavailable(action: &Action) -> String {
    format!("the action {} is not available", action.id)
}

fn refused(action: &Action) -> Report {
    Report {
        outcome: Outcome::Held(unavailable(action)),
        evidence: Vec::new(),
        session: None,
    }
}

/// True from the first attempt of a navpoint of `adapter` on.
fn began(voyage: &Voyage, adapter: Adapter) -> bool {
    let progress = &voyage.progress;
    let began = progress.attempts.iter().map(|attempt| &attempt.navpoint);
    began.chain([&progress.current]).any(|id| {
        let step = voyage.step(id);
        let action = step.and_then(|step| step.def.action());
        action.and_then(Action::adapter) == Some(adapter)
    })
}

impl<I, W, V, P> Actions for Adapters<I, W, V, P>
where
    I: Actions + Send,
    W: Actions + Send,
    V: Actions + Send,
    P: Actions + Send,
{
    async fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        slot: Option<StartSlot>,
    ) -> Report {
        match action.adapter() {
            Some(Adapter::Intake) => self.intake.launch(voyage, action, slot).await,
            Some(Adapter::Worker) => self.worker.launch(voyage, action, slot).await,
            Some(Adapter::Verifier) => self.verifier.launch(voyage, action, slot).await,
            Some(Adapter::Publisher) => self.publisher.launch(voyage, action, slot).await,
            None => refused(action),
        }
    }

    async fn poll(&mut self, voyage: &Voyage, action: &Action) -> Report {
        match action.adapter() {
            Some(Adapter::Intake) => self.intake.poll(voyage, action).await,
            Some(Adapter::Worker) => self.worker.poll(voyage, action).await,
            Some(Adapter::Verifier) => self.verifier.poll(voyage, action).await,
            Some(Adapter::Publisher) => self.publisher.poll(voyage, action).await,
            None => refused(action),
        }
    }

    async fn observe(&mut self, voyage: &Voyage, action: &Action) -> Observed {
        match action.adapter() {
            Some(Adapter::Intake) => self.intake.observe(voyage, action).await,
            Some(Adapter::Worker) => self.worker.observe(voyage, action).await,
            Some(Adapter::Verifier) => self.verifier.observe(voyage, action).await,
            Some(Adapter::Publisher) => self.publisher.observe(voyage, action).await,
            None => Observed {
                session: Found::No,
                effect: Found::Unknown(unavailable(action)),
                result: None,
            },
        }
    }

    async fn revision(&mut self, voyage: &Voyage) -> Result<Revision, String> {
        // The worker moves the branch and closes the bead, and only its adapter
        // accepts that. Before the first check, no branch has to exist.
        if began(voyage, Adapter::Worker) {
            self.worker.revision(voyage).await
        } else if began(voyage, Adapter::Publisher) {
            self.publisher.revision(voyage).await
        } else if began(voyage, Adapter::Verifier) {
            self.verifier.revision(voyage).await
        } else {
            self.intake.revision(voyage).await
        }
    }
}
