//! The runs from the records. Each source makes its runs, and then all runs
//! get their requests and their group by the same rules.

use std::cmp::Reverse;

use chrono::{DateTime, SubsecRound as _, Utc};

use super::claims::Claims;
use super::read::Work;
use super::{Action, Agent, Group, Need, Request, Role, Run, Runs, Source, State};
use crate::decisions::{self, Record};
use crate::session::model::AgentStatus;

impl Work {
    /// The runs of these records. Each execution is in the list one time. The
    /// same records give the same ids.
    pub fn runs(&self) -> Runs {
        let claims = Claims::of(self);
        let beads = self.beads.as_deref();
        let trips = self.trips.iter();
        let delegated = self.delegated.iter();
        let mut runs: Vec<Run> = trips
            .map(|trip| super::course::run(trip, &claims, beads))
            .chain(delegated.map(|found| super::delegated::run(found, &claims, self)))
            .chain(super::direct::agents(&claims, self))
            .chain(super::direct::queued(self))
            .collect();
        let records = beads.unwrap_or_default().iter();
        let questions: Vec<Record> = records
            .filter_map(Record::from_bead)
            .filter(|record| record.state() == decisions::State::Open)
            .collect();
        for run in &mut runs {
            ask(run, &questions);
            finish(run);
        }
        let is_owned = |record: &&Record| {
            let mut requests = runs.iter().flat_map(|run| &run.requests);
            requests.any(|request| is_about(request, record))
        };
        let unowned = questions.iter().filter(|record| !is_owned(record));
        let unowned = unowned.map(asked).collect();
        runs.sort_by(|a, b| {
            let position = |run: &Run| run.queue.as_ref().map(|queue| queue.position);
            let key = |run: &Run| (run.group, position(run), Reverse(run.started_at));
            key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
        });
        Runs {
            runs,
            unowned,
            problems: self.problems.clone(),
        }
    }
}

/// Adds the dialogs and the open questions of the agents of `run`.
fn ask(run: &mut Run, questions: &[Record]) {
    for agent in &run.agents {
        let is_known = |request: &Request| request.session.as_ref() == Some(&agent.session);
        if agent.status != Some(AgentStatus::Waiting) || run.requests.iter().any(is_known) {
            continue;
        }
        run.requests.push(Request {
            session: Some(agent.session.clone()),
            bead: agent.bead.clone(),
            attempt: attempt_of(run, agent),
            ..Request::new(
                Need::Dialog,
                format!("the session {} shows a dialog", agent.session),
            )
        });
    }
    for question in questions {
        let is_known = run.requests.iter().any(|r| is_about(r, question));
        if is_known || !is_asker(run, question) {
            continue;
        }
        run.requests.push(asked(question));
        run.actions.push(Action::decide(question.id.as_str()));
    }
}

/// True when `request` and the record are one question. A voyage can have its
/// question before it knows the id of the record.
fn is_about(request: &Request, record: &Record) -> bool {
    let has_id = request.decision.as_deref() == Some(record.id.as_str());
    let key = record.data.key.as_ref();
    has_id || (request.question.is_some() && request.question.as_ref() == key)
}

fn asked(record: &Record) -> Request {
    Request {
        decision: Some(record.id.to_string()),
        bead: record.data.target.as_ref().map(ToString::to_string),
        agent: record.data.session.clone(),
        ..Request::new(Need::Decision, record.title.clone())
    }
}

/// The number of the attempt of `agent`, when the records tell it.
fn attempt_of(run: &Run, agent: &Agent) -> Option<u32> {
    let work = run
        .work
        .iter()
        .find(|w| Some(&w.bead) == agent.bead.as_ref());
    match (work, run.source) {
        (Some(work), _) => Some(work.attempts.into()),
        (None, Source::Delegated) => None,
        (None, _) => run.current.as_ref().map(|current| current.attempt),
    }
}

/// True when `run` asked `question`. A session that started after the
/// question is not the asker, also when it has the name of the asker.
fn is_asker(run: &Run, question: &Record) -> bool {
    if let Some(asker) = &question.data.run {
        return *asker == run.id;
    }
    let Some(session) = &question.data.session else {
        return false;
    };
    // `bd` stores its times in full seconds.
    let is_earlier = |at: DateTime<Utc>| at.trunc_subsecs(0) <= question.created_at;
    let mut agents = run.agents.iter().filter(|agent| agent.is_present);
    agents.any(|agent| agent.session == *session && agent.started_at.is_some_and(is_earlier))
}

fn finish(run: &mut Run) {
    run.actions.push(Action::inspect(&run.id));
    run.requests.sort_by_key(|request| request.need);
    let is_active = matches!(run.state, State::Starting | State::Running | State::Idle);
    let has_dialog = run.requests.first().is_some_and(|r| r.need == Need::Dialog);
    // The other agents of a delegated run continue during the dialog.
    if is_active && has_dialog && run.source != Source::Delegated {
        run.state = State::Waiting;
    }
    if run.reason.is_none() {
        run.reason = run.requests.first().map(|request| request.text.clone());
    }
    // The coordinator of an ended run is a project session again.
    let mut workers = run.agents.iter().filter(|a| a.role != Role::Coordinator);
    run.group = match run.state {
        _ if !run.requests.is_empty() => Group::NeedsAttention,
        State::Queued => Group::Queued,
        State::Finished if !workers.any(super::Agent::works) => Group::Finished,
        _ => Group::Running,
    };
}
