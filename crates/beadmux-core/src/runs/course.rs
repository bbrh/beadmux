//! A voyage as a run. [`Voyage::status`] and [`Voyage::steps`] give the
//! values, so `bdm course` and `bdm run` agree.

use beadmux_beads::Bead;

use super::claims::Claims;
use super::control::Controls;
use super::read::Trip;
use super::{
    Action, ActionKind, Agent, Confirm, Current, Need, Outcome, Progress, Request, Role, Run,
    Scope, Source, State, StepState, Unit, scope_beads,
};
use crate::course::control::control_of;
use crate::course::runner::{self, Attempt, Voyage};
use crate::course::status::{Need as VoyageNeed, Status};
use crate::course::{ActionKind as Kind, Fact};
use crate::decisions::Record;
use crate::engine::Control;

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
    let record = record(&status, beads);
    let Controls {
        actions,
        unavailable,
    } = controls(voyage, &status, record, &agents);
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
        next: Some(match record {
            Answer::Given => "resume the run: its question has an answer".to_owned(),
            _ => status.next.clone(),
        }),
        requests: request(voyage, &status, record, &agents)
            .into_iter()
            .collect(),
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
        actions,
        unavailable,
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

/// What the decision inbox tells about the question of a voyage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Answer {
    /// The voyage has no question in the inbox.
    None,
    Waits,
    /// The next resume takes the answer.
    Given,
    /// `bdm` cannot read the record.
    Unknown,
}

fn record(status: &Status, beads: Option<&[Bead]>) -> Answer {
    let Some(id) = &status.decision else {
        return Answer::None;
    };
    let mut all = beads.unwrap_or_default().iter();
    let record = all.find(|bead| bead.id.as_str() == id);
    match record.and_then(Record::from_bead) {
        Some(record) if record.state().waits_for_answer() => Answer::Waits,
        Some(_) => Answer::Given,
        None => Answer::Unknown,
    }
}

fn request(voyage: &Voyage, status: &Status, record: Answer, agents: &[Agent]) -> Option<Request> {
    let need = match status.need? {
        VoyageNeed::Dialog => Need::Dialog,
        VoyageNeed::Decision => Need::Decision,
        VoyageNeed::Inspect => Need::Inspect,
        // The operator chose it.
        VoyageNeed::Paused => return None,
    };
    let progress = &voyage.progress;
    let reason = status.reason.clone().unwrap_or_else(|| status.next.clone());
    let text = match record {
        Answer::Given => format!("the question has an answer, so resume the run: {reason}"),
        _ => reason,
    };
    let (is_dialog, session) = (need == Need::Dialog, status.session.clone());
    let is_present = |name: &String| agents.iter().any(|a| a.is_present && a.session == *name);
    let question = progress
        .question
        .as_ref()
        .filter(|_| need == Need::Decision);
    Some(Request {
        session: session.clone().filter(|_| is_dialog),
        agent: session.filter(|name| !is_dialog && is_present(name)),
        decision: status.decision.clone(),
        bead: progress.facts.get(&Fact::Bead).cloned(),
        attempt: Some(progress.attempt),
        question: question.map(|question| question.id.to_string()),
        ..Request::new(need, text)
    })
}

/// The commands that [`crate::course::control`] accepts in this state. Both
/// use the same functions ([`crate::engine::rules`]).
fn controls(voyage: &Voyage, status: &Status, record: Answer, agents: &[Agent]) -> Controls {
    let progress = &voyage.progress;
    let control = control_of(voyage.hold.as_ref());
    let id = voyage.start.id.as_str();
    let mut controls = Controls::default();
    let mut live = agents.iter().filter(|agent| agent.is_live());
    let named = status.session.as_deref();
    let agent = live.find(|agent| Some(agent.session.as_str()) == named);
    controls
        .actions
        .extend(agent.map(|agent| Action::attach(&agent.session)));
    if progress.state == runner::State::Decision {
        let answer = match (&status.decision, progress.own_question()) {
            (Some(id), _) if record != Answer::Given => Some(Action::decide(id)),
            (None, Some(question)) => Some(Action {
                question: Some(question.id.to_string()),
                ..Action::new(
                    ActionKind::Answer,
                    Confirm::Choice,
                    "records the answer, and the run continues with it",
                    &["course", "status", id],
                )
            }),
            _ => None,
        };
        controls.actions.extend(answer);
    }
    let resume = || {
        let action = Action::new(
            ActionKind::Resume,
            Confirm::Question,
            "continues the run: it takes an answer, or looks at the last operation again before it \
             starts something",
            &["course", "resume", id],
        );
        action.at(progress.mark()).with_step(&progress.current)
    };
    let can_resume = match (&status.decision, &status.session, status.need) {
        (Some(record_id), ..) if record == Answer::Waits => {
            Err(format!("answer the question {record_id} first"))
        }
        (_, Some(session), Some(VoyageNeed::Dialog)) if control == Control::Active => {
            Err(format!("answer the dialog in the session {session}"))
        }
        _ => progress.check_resume(control),
    };
    let pause = || {
        Action::new(
            ActionKind::Pause,
            Confirm::None,
            "starts no new action. The action that runs continues, and no agent stops",
            &["course", "pause", id],
        )
    };
    let can_pause = match control {
        Control::Paused => Err("it has a pause already".to_owned()),
        _ => progress.check_pause(control),
    };
    let failed = progress.failed().filter(|_| control != Control::HandedOff);
    let retry = failed
        .ok_or_else(|| "only the action that failed last can run again".to_owned())
        .and_then(|last| {
            progress.check_retry(&last.navpoint)?;
            let action = Action::new(
                ActionKind::Retry,
                Confirm::Question,
                "runs the failed action one more time. This uses one attempt",
                &["course", "retry", id, &last.navpoint],
            );
            Ok(action.at(progress.mark()).with_step(&last.navpoint))
        });
    let take_over = || {
        Action::new(
            ActionKind::TakeOver,
            Confirm::Question,
            "ends the automation. The agent session, the worktree, the branch, the evidence and \
             the pull request stay",
            &["course", "take-over", id],
        )
    };
    let can_take_over = match control {
        Control::HandedOff => Err("you took it over already".to_owned()),
        _ => progress.check_take_over(),
    };
    controls.check(ActionKind::Resume, can_resume.map(|()| resume()));
    controls.check(ActionKind::Pause, can_pause.map(|()| pause()));
    controls.check(ActionKind::Retry, retry);
    controls.check(ActionKind::TakeOver, can_take_over.map(|()| take_over()));
    let effect = "stops only this agent. The run does not end: its step fails or asks you. \
                  Continue manually to end the automation";
    let stop = agent.and_then(|agent| Action::stop(agent, effect));
    controls.actions.extend(stop);
    if progress.state.is_final() {
        // The end of the run is the reason.
        controls.unavailable.clear();
    }
    controls
}
