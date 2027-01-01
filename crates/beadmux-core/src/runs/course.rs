//! A voyage as a run. [`Voyage::status`] and [`Voyage::steps`] give the
//! values, so `bdm course` and `bdm run` agree.

use beadmux_beads::Bead;

use super::claims::Claims;
use super::read::Trip;
use super::{
    Action, ActionKind, Current, Need, Outcome, Progress, Request, Role, Run, Scope, Source, State,
    StepState, Unit, scope_beads,
};
use crate::course::runner::{self, Attempt, Voyage};
use crate::course::status::{Need as VoyageNeed, Status};
use crate::course::{ActionKind as Kind, Fact};

pub(super) fn run(trip: &Trip, claims: &Claims<'_>, beads: Option<&[Bead]>) -> Run {
    let voyage = &trip.voyage;
    let (progress, status, steps) = (&voyage.progress, voyage.status(), voyage.steps());
    let id = &voyage.start.id;
    let (state, outcome) = match progress.state {
        runner::State::Starting | runner::State::Resuming => (State::Starting, None),
        // A wait for the CI, a slot or an agent is the work of `bdm`.
        runner::State::Running | runner::State::Waiting => (State::Running, None),
        runner::State::Paused => (State::Paused, None),
        runner::State::Decision => (State::Waiting, None),
        runner::State::Interrupted => (State::Interrupted, None),
        runner::State::Completed => (State::Finished, Some(Outcome::Completed)),
        runner::State::Failed => (State::Finished, Some(Outcome::Failed)),
        runner::State::HandedOff => (State::Finished, Some(Outcome::HandedOff)),
    };
    let bead = progress.facts.get(&Fact::Bead);
    let sessions = progress.attempts.iter().filter_map(|attempt| {
        let session = attempt.session.clone()?;
        Some((role_of(voyage, attempt), session, bead.cloned()))
    });
    let agents = claims.agents(id, sessions);
    let done = steps.iter().filter(|s| s.state == StepState::Done).count();
    Run {
        id: id.clone(),
        source: Source::Voyage,
        simulation: progress.simulation,
        title: status.course.clone(),
        scope: Scope {
            beads: scope_beads(bead.map(String::as_str), beads),
            issue: match bead {
                Some(_) => None,
                None => progress.facts.get(&Fact::LinearIssue).cloned(),
            },
            ..Scope::default()
        },
        group: super::Group::Running,
        state,
        outcome,
        reason: waits_for(voyage).or_else(|| status.reason.clone()),
        next: Some(status.next.clone()),
        requests: request(&status, bead).into_iter().collect(),
        queue: None,
        current: steps
            .get(status.step.saturating_sub(1))
            .map(|step| Current {
                id: step.id.clone(),
                name: step.name.clone(),
                number: status.step,
                attempt: progress.attempt,
            }),
        progress: Progress {
            done,
            total: Some(steps.len()),
            unit: Unit::Steps,
        },
        steps,
        actions: actions(voyage, &status, &agents),
        agents,
        parent: None,
        work: Vec::new(),
        combined: None,
        pull_request: status.pull_request,
        started_at: voyage.start.started_at,
        updated_at: progress.updated_at,
        ended_at: outcome.map(|_| progress.updated_at),
    }
}

fn role_of(voyage: &Voyage, attempt: &Attempt) -> Role {
    let step = voyage.step(&attempt.navpoint);
    match step.and_then(|step| step.def.action()).map(|a| a.kind) {
        Some(Kind::ReadBead) => Role::Reader,
        Some(Kind::VerifyCompleteness) => Role::Reviewer,
        Some(Kind::RunTests) => Role::Validator,
        _ => Role::Worker,
    }
}

/// What a running step waits for, for example the CI.
fn waits_for(voyage: &Voyage) -> Option<String> {
    let progress = &voyage.progress;
    let last = progress.attempts.last()?;
    match &last.outcome {
        Some(runner::Outcome::Waiting(why)) if progress.state == runner::State::Waiting => {
            Some(why.clone())
        }
        _ => None,
    }
}

fn request(status: &Status, bead: Option<&String>) -> Option<Request> {
    let need = match status.need? {
        VoyageNeed::Dialog => Need::Dialog,
        VoyageNeed::Decision => Need::Decision,
        VoyageNeed::Inspect => Need::Inspect,
        // The operator chose it.
        VoyageNeed::Paused => return None,
    };
    let text = status.reason.clone().unwrap_or_else(|| status.next.clone());
    Some(Request {
        session: status.session.clone().filter(|_| need == Need::Dialog),
        decision: status.decision.clone(),
        bead: bead.cloned(),
        ..Request::new(need, text)
    })
}

/// The commands that [`crate::course::control`] accepts in this state.
fn actions(voyage: &Voyage, status: &Status, agents: &[super::Agent]) -> Vec<Action> {
    let progress = &voyage.progress;
    let id = voyage.start.id.as_str();
    let mut actions = Vec::new();
    let mut live = agents.iter().filter(|agent| agent.is_live());
    let named = status.session.as_deref();
    if let Some(agent) = live.find(|agent| Some(agent.session.as_str()) == named) {
        let command = ["attach", &agent.session];
        actions.push(Action::new(ActionKind::Attach, &command));
    }
    let is_open = match progress.state {
        runner::State::Completed | runner::State::Failed | runner::State::HandedOff => false,
        runner::State::Decision => {
            actions.push(match &status.decision {
                Some(record) => Action::new(ActionKind::Answer, &["decisions", "show", record]),
                None => Action::new(ActionKind::Answer, &["course", "status", id]),
            });
            true
        }
        _ => true,
    };
    let can_resume = match progress.state {
        runner::State::Paused | runner::State::Interrupted => true,
        // The answer of the inbox goes to the voyage at the resume.
        runner::State::Decision => status.decision.is_some(),
        _ => false,
    };
    if can_resume {
        actions.push(Action::new(ActionKind::Resume, &["course", "resume", id]));
    }
    let can_pause = progress.is_active() || progress.state == runner::State::Decision;
    if can_pause && voyage.hold.is_none() {
        actions.push(Action::new(ActionKind::Pause, &["course", "pause", id]));
    }
    let failed = progress.attempts.last().filter(|last| {
        use runner::Outcome::{Failed, Held, Rejected};
        matches!(last.outcome, Some(Failed(..) | Rejected(_) | Held(_)))
    });
    let is_stopped = matches!(
        progress.state,
        runner::State::Failed | runner::State::Decision | runner::State::Interrupted
    );
    if let (Some(last), true, None) = (failed, is_stopped, progress.outstanding) {
        let command = ["course", "retry", id, &last.navpoint];
        actions.push(Action::new(ActionKind::Retry, &command));
    }
    if is_open {
        let command = ["course", "take-over", id];
        actions.push(Action::new(ActionKind::TakeOver, &command));
    }
    actions
}
