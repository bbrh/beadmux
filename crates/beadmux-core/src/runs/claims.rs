//! Which run owns an agent session. A session has at most one owner, so each
//! agent shows one time.
//!
//! A session name is free again after a removal, so a name is never enough:
//! the recorded identity must agree. An old record has only the name. Then
//! the session must have started at the time when the record tells it.

use std::collections::BTreeMap;

use chrono::{DateTime, SubsecRound as _, Utc};

use super::read::{Delegated, Trip, Work};
use super::{Agent, Role, session_mark};
use crate::course::{ActionKind, Fact};
use crate::delegate::SessionIdentity;
use crate::runtime::SessionView;
use crate::session::model::{AgentSession, ReadingTask};

/// The sessions of each voyage and of each delegated run, by run id.
pub(super) struct Claims<'a> {
    owned: BTreeMap<&'a str, Vec<(Role, &'a SessionView)>>,
    /// The sessions that no run owns.
    pub free: Vec<&'a SessionView>,
}

impl<'a> Claims<'a> {
    pub fn of(work: &'a Work) -> Self {
        let mut claims = Self {
            owned: BTreeMap::new(),
            free: Vec::new(),
        };
        for view in &work.sessions {
            let session = &view.session;
            let trips = work.trips.iter();
            let mut owners = trips
                .filter_map(|trip| Some((trip.voyage.start.id.as_str(), role_in(trip, view)?)))
                .chain(work.delegated.iter().filter_map(|found| {
                    Some((found.run.id.as_str(), role_in_delegated(found, session)?))
                }));
            match owners.next() {
                Some((run, role)) => claims.owned.entry(run).or_default().push((role, view)),
                None => claims.free.push(view),
            }
        }
        claims
    }

    /// The run that owns the session `view`.
    pub fn owner(&self, view: &SessionView) -> Option<&'a str> {
        let has = |list: &Vec<(Role, &SessionView)>| {
            let mut sessions = list.iter().map(|(_, own)| &own.session);
            sessions.any(|own| is_one(own, &view.session))
        };
        let mut owned = self.owned.iter();
        owned.find(|(_, list)| has(list)).map(|(run, _)| *run)
    }

    /// The agents of the run `id`: its sessions, and the sessions in
    /// `recorded` that are gone. The coordinator is first.
    pub fn agents(
        &self,
        id: &str,
        recorded: impl IntoIterator<Item = (Role, String, Option<String>)>,
    ) -> Vec<Agent> {
        let owned = self.owned.get(id).into_iter().flatten();
        let mut agents: Vec<Agent> = owned.map(|(role, view)| agent(*role, view)).collect();
        for (role, session, bead) in recorded {
            if agents.iter().any(|agent| agent.session == session) {
                continue;
            }
            agents.push(Agent {
                role,
                session,
                is_present: false,
                agent: None,
                bead,
                status: None,
                started_at: None,
                mark: None,
            });
        }
        agents.sort_by(|a, b| {
            let key = |agent: &Agent| (agent.role, !agent.is_present, agent.started_at);
            key(a).cmp(&key(b)).then_with(|| a.session.cmp(&b.session))
        });
        agents
    }
}

/// True when the two are the same session of a list.
fn is_one(a: &AgentSession, b: &AgentSession) -> bool {
    a.name == b.name && a.created_at == b.created_at
}

pub(super) fn agent(role: Role, view: &SessionView) -> Agent {
    let session = &view.session;
    Agent {
        role,
        session: session.name.clone(),
        is_present: true,
        agent: Some(session.agent.clone()),
        bead: (!session.bead_id.is_empty()).then(|| session.bead_id.clone()),
        status: Some(view.status),
        started_at: Some(session.created_at),
        mark: Some(session_mark(session)),
    }
}

/// The role of a session from its own record.
pub(super) fn own_role(session: &AgentSession) -> Role {
    match &session.reading {
        Some(reading) if reading.task == ReadingTask::Bead => Role::Reader,
        Some(_) => Role::Reviewer,
        None if session.is_validation() => Role::Validator,
        None if session.is_review() => Role::Reviewer,
        None if !session.is_project() => Role::Worker,
        None if session.is_helper() => Role::Helper,
        None => Role::Project,
    }
}

/// True when `session` started from `from` to `until`. tmux gives full
/// seconds for a session whose record is gone.
fn started_in(session: &AgentSession, from: DateTime<Utc>, until: Option<DateTime<Utc>>) -> bool {
    session.created_at >= from.trunc_subsecs(0) && until.is_none_or(|end| session.created_at <= end)
}

fn role_in(trip: &Trip, view: &SessionView) -> Option<Role> {
    let (voyage, session) = (&trip.voyage, &view.session);
    let progress = &voyage.progress;
    if let Some(reading) = &session.reading {
        let mut attempts = progress.attempts.iter();
        return attempts
            .any(|attempt| attempt.operation == reading.operation)
            .then(|| own_role(session));
    }
    if let Some(validation) = &session.validation {
        // The name of a validation is `<voyage>-<operation>`.
        let of_voyage = validation.run.strip_prefix(voyage.start.id.as_str());
        let is_own = validation.voyage && of_voyage.is_some_and(|rest| rest.starts_with('-'));
        return is_own.then_some(Role::Validator);
    }
    if session.is_review() || session.bead_id.is_empty() {
        return None;
    }
    let worker = trip.worker.as_ref().and_then(|w| w.session.as_ref());
    if let Some(worker) = worker.filter(|worker| worker.name == session.name) {
        return worker
            .is_same(&SessionIdentity::of(session))
            .then_some(Role::Worker);
    }
    // An earlier worker, or a record of its identity that is gone. Its first
    // attempt started it.
    let mut attempts = progress.attempts.iter();
    if let Some(first) = attempts.find(|a| a.session.as_deref() == Some(&session.name)) {
        let end = match progress.is_active() {
            true => None,
            false => Some(progress.updated_at),
        };
        let is_own = started_in(session, first.started_at, first.finished_at.or(end));
        return is_own.then_some(Role::Worker);
    }
    // The launch is not complete. The voyage has its bead alone, so no other
    // start made this session.
    let last = progress.attempts.last()?;
    let is_launch = progress.outstanding == Some(last.operation)
        && last.session.is_none()
        && progress.owns_issue()
        && !progress.simulation
        && progress.facts.get(&Fact::Bead) == Some(&session.bead_id)
        && voyage.step(&last.navpoint).is_some_and(|step| {
            let action = step.def.action();
            action.is_some_and(|action| action.kind == ActionKind::Implement)
        });
    let is_own = is_launch && view.is_live() && started_in(session, last.started_at, None);
    is_own.then_some(Role::Worker)
}

fn role_in_delegated(found: &Delegated, session: &AgentSession) -> Option<Role> {
    let run = &found.run;
    let identity = SessionIdentity::of(session);
    let in_run = started_in(session, run.created_at, run.ended_at);
    let is_recorded = |recorded: &SessionIdentity| match recorded.is_known() {
        true => recorded.is_same(&identity),
        false => recorded.name == session.name && in_run,
    };
    if run.coordinators().any(|known| is_recorded(&known)) {
        return Some(Role::Coordinator);
    }
    if let Some(validation) = &session.validation {
        return (!validation.voyage && validation.run == run.id).then_some(Role::Validator);
    }
    let is_worker = run.beads.values().any(|entry| {
        let attempts = entry.history.iter().filter_map(|a| a.session.as_ref());
        let mut known = attempts
            .filter(|known| known.name == session.name)
            .peekable();
        match known.peek() {
            Some(_) => known.any(is_recorded),
            None => entry.sessions.contains(&session.name) && in_run,
        }
    });
    if is_worker {
        return Some(Role::Worker);
    }
    let reviews = found.proposal.iter().flat_map(|proposal| &proposal.reviews);
    let is_reviewer = reviews
        .filter(|review| review.session == session.name)
        .any(|review| started_in(session, run.created_at, Some(review.started_at)));
    if is_reviewer && session.is_review() {
        return Some(Role::Reviewer);
    }
    // A step records a session only after its start.
    let owner = session.owner.as_deref()?;
    let is_helper = in_run && run.coordinators().any(|known| known.name == owner);
    is_helper.then(|| own_role(session))
}
