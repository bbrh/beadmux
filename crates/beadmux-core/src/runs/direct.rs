//! The work without a run record: an agent session that no run owns, and an
//! entry of the queue. Each one is a run with one step.

use chrono::{DateTime, Utc};

use super::claims::{Claims, agent, own_role};
use super::read::Work;
use super::{
    Action, ActionKind, Current, Group, Need, Outcome, Progress, Queued, Request, Role, Run, Scope,
    Source, State, Step, StepState, Unit, scope_beads,
};
use crate::paths::fnv1a_64;
use crate::queue::{QueueEntry, WaitReason, all_reasons};
use crate::runtime::SessionView;
use crate::session::model::{AgentSession, AgentStatus};

/// The id from values that no change of the record replaces. The separator
/// cannot be in a name or in a bead id.
fn id(prefix: &str, name: &str, at: DateTime<Utc>) -> String {
    let nanos = at.timestamp_nanos_opt().unwrap_or(i64::MAX);
    format!(
        "{prefix}-{:016x}",
        fnv1a_64(format!("{name}\n{nanos}").as_bytes())
    )
}

/// The id of the run of a session that no other run owns. A resume keeps the
/// name and the first start, so it continues the run. A new session with an old
/// name has another start.
pub fn session_run(session: &AgentSession) -> String {
    id("agent", &session.name, session.created_at)
}

fn one_step(id: &str, name: &str, state: StepState, attempts: u32) -> (Vec<Step>, Current) {
    let current = Current {
        id: id.to_owned(),
        name: name.to_owned(),
        number: 1,
        attempt: attempts,
    };
    let step = Step {
        id: id.to_owned(),
        name: name.to_owned(),
        state,
        attempts,
    };
    (vec![step], current)
}

/// Nothing tells `bdm` that the work of a direct agent is complete, so its
/// step is never done.
const PROGRESS: Progress = Progress {
    done: 0,
    total: Some(1),
    unit: Unit::Steps,
};

pub(super) fn agents<'a>(claims: &'a Claims<'a>, work: &'a Work) -> impl Iterator<Item = Run> + 'a {
    claims.free.iter().map(|view| direct(view, claims, work))
}

fn direct(view: &SessionView, claims: &Claims<'_>, work: &Work) -> Run {
    let session = &view.session;
    let role = own_role(session);
    let (step, title) = match role {
        Role::Project | Role::Coordinator => ("project", "Project session"),
        Role::Worker => ("implement", "Implement"),
        Role::Reader => ("read-bead", "Read bead"),
        Role::Reviewer => ("review", "Review"),
        Role::Validator => ("run-tests", "Run tests"),
        Role::Helper => ("helper", "Helper"),
    };
    let (steps, current) = one_step(step, title, StepState::Current, 1);
    let (state, outcome, reason) = match view.status {
        AgentStatus::Starting => (State::Starting, None, None),
        AgentStatus::Running => (State::Running, None, None),
        AgentStatus::Waiting => (State::Waiting, None, None),
        AgentStatus::Idle => (State::Idle, None, Some("the agent waits for a prompt")),
        AgentStatus::Unknown => (
            State::Unknown,
            None,
            Some("bdm cannot read the status of the agent"),
        ),
        AgentStatus::Exited { code: Some(0) } => (
            State::Finished,
            Some(Outcome::Ended),
            Some("the agent exited"),
        ),
        AgentStatus::Exited { code: Some(_) } => (State::Finished, Some(Outcome::Failed), None),
        AgentStatus::Exited { code: None } => (
            State::Finished,
            Some(Outcome::Ended),
            Some("the agent ended, and its exit code is not known"),
        ),
    };
    let reason = match view.status {
        AgentStatus::Exited { code: Some(code) } if code != 0 => {
            Some(format!("the agent exited with the exit code {code}"))
        }
        _ => reason.map(str::to_owned),
    };
    let bead = (!session.bead_id.is_empty()).then_some(session.bead_id.as_str());
    Run {
        id: session_run(session),
        source: Source::Session,
        simulation: false,
        title: title.to_owned(),
        scope: Scope {
            project: session.is_project(),
            beads: scope_beads(bead, work.beads.as_deref()),
            pull_request: session.review.as_ref().map(|review| review.number),
            branch: session.branch_review.as_ref().map(|r| r.branch.clone()),
            ..Scope::default()
        },
        group: Group::Running,
        state,
        outcome,
        reason,
        next: None,
        requests: Vec::new(),
        queue: None,
        steps,
        current: Some(current),
        progress: PROGRESS,
        agents: vec![agent(role, view)],
        actions: actions(view),
        parent: parent(session, claims, work),
        pull_request: None,
        started_at: session.created_at,
        updated_at: view.last_activity,
        ended_at: outcome.and(session.ended_at),
    }
}

/// The run of the project session that started `session`.
fn parent(session: &AgentSession, claims: &Claims<'_>, work: &Work) -> Option<String> {
    let owner = session.owner.as_deref()?;
    let owner = work
        .sessions
        .iter()
        .find(|view| view.session.name == owner && view.session.created_at <= session.created_at)?;
    let run = claims.owner(owner).map(str::to_owned);
    Some(run.unwrap_or_else(|| session_run(&owner.session)))
}

fn actions(view: &SessionView) -> Vec<Action> {
    let name = view.session.name.as_str();
    let session = &view.session;
    if view.is_live() {
        return vec![
            Action::new(ActionKind::Attach, &["attach", name]),
            Action::new(ActionKind::Stop, &["stop", name]),
        ];
    }
    let is_evidence = session.is_validation() || session.is_reading();
    let can_resume = session.agent_session_id.is_some() && !is_evidence;
    let resume = can_resume.then(|| Action::new(ActionKind::Resume, &["resume", name]));
    let remove = Action::new(ActionKind::Remove, &["remove", name]);
    resume.into_iter().chain([remove]).collect()
}

/// The entries of the queue that have no session. A started entry stays in
/// the record until the queue looks at it again, and its session is the run.
pub(super) fn queued(work: &Work) -> impl Iterator<Item = Run> + '_ {
    let entries = (1..).zip(&work.queue.entries);
    entries
        .filter(|(_, entry)| !entry.is_started(work.sessions.iter().map(|view| &view.session)))
        .map(|(position, entry)| waiting(position, entry, work))
}

fn waiting(position: usize, entry: &QueueEntry, work: &Work) -> Run {
    let bead = entry.bead.as_str();
    // The same choice as `Runtime::bead_sessions`.
    let live = work.sessions.iter().filter(|view| {
        let session = &view.session;
        let works = !session.is_review() && !session.is_validation();
        session.bead_id == bead && works && view.is_live()
    });
    let live = live.max_by_key(|view| view.session.run_started_at());
    let live = live.map(|view| view.session.name.as_str());
    let beads = work.beads.as_deref();
    let mut waits_for = all_reasons(entry, beads.unwrap_or_default(), live, None);
    if beads.is_none() {
        waits_for.retain(|reason| *reason != WaitReason::Missing);
    }
    let requests = waits_for.iter().filter_map(|reason| {
        let need = match reason {
            WaitReason::Approval => Need::Approval,
            // No other process removes such an entry.
            WaitReason::Missing | WaitReason::Closed => Need::Inspect,
            WaitReason::Failed { stopped: true, .. } => Need::Inspect,
            _ => return None,
        };
        Some(Request {
            bead: Some(bead.to_owned()),
            ..Request::new(need, reason.to_string())
        })
    });
    let requests: Vec<Request> = requests.collect();
    let mut reasons: Vec<String> = waits_for.iter().map(ToString::to_string).collect();
    if work.queue.paused {
        reasons.push("the queue is paused".to_owned());
    }
    if beads.is_none() {
        reasons.push("bdm cannot read the bead".to_owned());
    }
    if reasons.is_empty() {
        reasons.push("the queue starts it when an agent slot is free".to_owned());
    }
    let start = entry.start.as_ref();
    let attempts = start.map_or(0, |start| u32::from(start.attempts));
    let (steps, current) = one_step("implement", "Implement", StepState::Ahead, attempts);
    let mut actions = Vec::new();
    if entry.approved_at.is_none() {
        let command = ["queue", "approve", bead];
        actions.push(Action::new(ActionKind::Approve, &command));
    }
    actions.push(Action::new(ActionKind::Remove, &["queue", "remove", bead]));
    Run {
        id: id("queue", bead, entry.added_at),
        source: Source::Queue,
        simulation: false,
        title: "Implement".to_owned(),
        scope: Scope {
            beads: scope_beads([bead], beads),
            ..Scope::default()
        },
        group: Group::Queued,
        state: match start {
            Some(start) if start.running => State::Starting,
            _ => State::Queued,
        },
        outcome: None,
        reason: Some(reasons.join("; ")),
        next: None,
        requests,
        queue: Some(Queued {
            position,
            is_paused: work.queue.paused,
            waits_for,
        }),
        steps,
        current: Some(current),
        progress: PROGRESS,
        agents: Vec::new(),
        actions,
        parent: None,
        pull_request: None,
        started_at: entry.added_at,
        updated_at: start
            .map(|start| start.at)
            .or(entry.approved_at)
            .unwrap_or(entry.added_at),
        ended_at: None,
    }
}
