//! The runs from the records. Each source makes its runs, and then all runs
//! get their requests and their group by the same rules.

use std::cmp::Reverse;

use chrono::{DateTime, SubsecRound as _, Utc};

use super::claims::Claims;
use super::read::Work;
use super::{Action, ActionKind, Group, Need, Request, Role, Run, Runs, Source, State};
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
        runs.sort_by(|a, b| {
            let position = |run: &Run| run.queue.as_ref().map(|queue| queue.position);
            let key = |run: &Run| (run.group, position(run), Reverse(run.started_at));
            key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
        });
        Runs {
            runs,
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
            ..Request::new(
                Need::Dialog,
                format!("the session {} shows a dialog", agent.session),
            )
        });
    }
    for question in questions {
        let id = question.id.as_str();
        let is_known = run
            .requests
            .iter()
            .any(|r| r.decision.as_deref() == Some(id));
        if is_known || !is_asker(run, question) {
            continue;
        }
        run.requests.push(Request {
            decision: Some(id.to_owned()),
            bead: question.data.target.as_ref().map(ToString::to_string),
            ..Request::new(Need::Decision, question.title.clone())
        });
        let command = ["decisions", "show", id];
        run.actions.push(Action::new(ActionKind::Answer, &command));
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
