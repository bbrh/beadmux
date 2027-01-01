//! The work without a run record: an agent session that no run owns, and an
//! entry of the queue. Each one is a run with one step.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use beadmux_beads::BeadStatus;
use chrono::{DateTime, Utc};

use super::claims::{Claims, agent, own_role};
use super::control::{Controls, Unavailable, session_mark};
use super::read::Work;
use super::{
    Action, ActionKind, Agent, Confirm, Current, Group, Need, Outcome, Progress, Queued, Request,
    Role, Run, Scope, Source, State, Step, StepState, Unit, scope_beads,
};
use crate::course::Fact;
use crate::finish::At;
use crate::paths::fnv1a_64;
use crate::queue::{QueueEntry, WaitReason, all_reasons};
use crate::runtime::SessionView;
use crate::session::model::{AgentSession, AgentStatus};
use crate::worktree::WorktreeState;

/// The id from values that no change of the record replaces. The separator
/// cannot be in a name or in a bead id.
pub(crate) fn id(prefix: &str, name: &str, at: DateTime<Utc>) -> String {
    let nanos = at.timestamp_nanos_opt().unwrap_or(i64::MAX);
    format!(
        "{prefix}-{:016x}",
        fnv1a_64(format!("{name}\n{nanos}").as_bytes())
    )
}

/// The id of the run of a session that no other run owns: the id from the queue,
/// else one from the start. A resume keeps the name and the first start, so it
/// continues the run. A new session with an old name has another start.
pub fn session_run(session: &AgentSession) -> String {
    let own = || id("agent", &session.name, session.created_at);
    session.run.clone().unwrap_or_else(own)
}

/// [`session_run`], also during a start of the queue whose session lost its run.
fn run_of(session: &AgentSession, work: &Work) -> String {
    let mut entries = work.queue.entries.iter();
    match entries.find(|entry| entry.adopts(session)) {
        Some(entry) => entry.run(),
        None => session_run(session),
    }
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

/// The runs of the sessions that no run owns. A queued run can have the session
/// of a failed start too: it is one run, and its newest session is the present
/// one.
pub(super) fn agents(claims: &Claims<'_>, work: &Work) -> Vec<Run> {
    let waiting: BTreeSet<String> = waits(work).map(|(_, entry)| entry.run()).collect();
    let mut runs: BTreeMap<String, Vec<&SessionView>> = BTreeMap::new();
    for view in &claims.free {
        let run = run_of(&view.session, work);
        if !waiting.contains(&run) {
            runs.entry(run).or_default().push(view);
        }
    }
    let runs = runs.into_iter().filter_map(|(id, mut views)| {
        views.sort_by_key(|view| Reverse((view.is_live(), view.session.created_at)));
        direct(id, &views, claims, work)
    });
    runs.collect()
}

fn direct(id: String, views: &[&SessionView], claims: &Claims<'_>, work: &Work) -> Option<Run> {
    let view = views.first()?;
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
    let attempts = u32::try_from(views.len()).unwrap_or(u32::MAX);
    let (steps, current) = one_step(step, title, StepState::Current, attempts);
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
    let agents: Vec<_> = views.iter().map(|view| agent(role, view)).collect();
    let Controls {
        actions,
        unavailable,
    } = controls(view, &agents[0]);
    let bead = (!session.bead_id.is_empty()).then_some(session.bead_id.as_str());
    Some(Run {
        id,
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
        next: next(view, role, work),
        requests: Vec::new(),
        queue: None,
        steps,
        current: Some(current),
        progress: PROGRESS,
        agents,
        actions,
        unavailable,
        parent: parent(session, claims, work),
        work: Vec::new(),
        combined: None,
        pull_request: None,
        started_at: session.created_at,
        updated_at: view.last_activity,
        ended_at: outcome.and(session.ended_at),
    })
}

/// What stays with the operator when the agent stopped and its bead is closed
/// (ARCHITECTURE 8.50). It uses only what the caller read already.
fn next(view: &SessionView, role: Role, work: &Work) -> Option<String> {
    let session = &view.session;
    let tree = session.worktree.as_ref()?;
    let is_stopped = matches!(view.status, AgentStatus::Idle | AgentStatus::Exited { .. });
    let beads = work.beads.as_deref()?;
    let bead = beads
        .iter()
        .find(|bead| bead.id.as_str() == session.bead_id)?;
    if role != Role::Worker || !is_stopped || bead.status != BeadStatus::Closed {
        return None;
    }
    let is_in_base =
        matches!(&view.worktree_state, Some(WorktreeState::Known(counts)) if !counts.has_work());
    let route = session
        .promotion
        .as_ref()
        .map_or(0, |stage| stage.route.len());
    match route {
        0 | 1 if is_in_base => None,
        0 => At::Local.remains(Some(&tree.branch), None),
        _ => Some(format!("run bdm promote {}", session.name)),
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

/// The actions of an agent that no run owns. Its stop and its resume are for
/// the session, and nothing of `bdm` continues the work.
fn controls(view: &SessionView, own: &Agent) -> Controls {
    let session = &view.session;
    let name = session.name.as_str();
    let mut controls = Controls::default();
    let mut refuse = |kind, reason: &str, next: Option<String>| {
        controls.unavailable.push(Unavailable {
            next,
            ..Unavailable::new(kind, reason)
        });
    };
    let again = format!("bdm start {}", session.bead_id);
    let again = (!session.bead_id.is_empty()).then_some(again);
    refuse(
        ActionKind::Retry,
        "no run repeats the work of this agent. Start an agent again",
        again,
    );
    if view.is_live() {
        refuse(
            ActionKind::Pause,
            "an agent without a run has no pause: a stop ends the agent, and a resume continues \
             its conversation",
            None,
        );
        refuse(ActionKind::Resume, "the agent runs", None);
        refuse(
            ActionKind::TakeOver,
            "no automation has this agent, so you continue in its session",
            Some(format!("bdm attach {name}")),
        );
        let effect = "stops this agent. Its worktree, its branch and its record stay, so a resume \
                      is possible";
        controls.actions.push(Action::attach(name));
        controls.actions.extend(Action::stop(own, effect));
        return controls;
    }
    let bound = |kind, confirm, effect, command: &str| Action {
        session: Some(name.to_owned()),
        ..Action::new(kind, confirm, effect, &[command, name]).at(session_mark(session))
    };
    let is_evidence = session.is_validation() || session.is_reading();
    let resume = match &session.agent_session_id {
        _ if is_evidence => Err("the result of this agent is evidence, so it runs only one time"),
        None => Err("the record has no conversation that can continue"),
        Some(_) => Ok(bound(
            ActionKind::Resume,
            Confirm::None,
            "starts the agent again with its conversation",
            "resume",
        )),
    };
    controls.check(ActionKind::Resume, resume.map_err(str::to_owned));
    controls.actions.push(bound(
        ActionKind::Remove,
        Confirm::Question,
        "removes the worktree and the record of the agent. The branch stays",
        "remove",
    ));
    controls
}

/// The entries of the queue that did not start, with their positions. A started
/// entry stays in the record until the queue looks at it again, and its session
/// or its voyage is the run.
fn waits(work: &Work) -> impl Iterator<Item = (usize, &QueueEntry)> {
    let is_voyage = |run: &str| {
        let mut trips = work.trips.iter();
        let mut problems = work.problems.iter();
        trips.any(|trip| trip.voyage.start.id == run)
            || problems.any(|problem| problem.run.as_deref() == Some(run))
    };
    let entries = (1..).zip(&work.queue.entries);
    entries.filter(move |(_, entry)| {
        let workflow = entry.workflow.as_ref();
        !entry.has_agent(&work.sessions) && !workflow.is_some_and(|w| is_voyage(&w.run))
    })
}

pub(super) fn queued(work: &Work) -> impl Iterator<Item = Run> + '_ {
    waits(work).map(|(position, entry)| waiting(position, entry, work))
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
    let mut trips = work.trips.iter().map(|trip| &trip.voyage);
    if let Some(voyage) = trips.find(|voyage| {
        let progress = &voyage.progress;
        progress.owns_issue() && progress.facts.get(&Fact::Bead).is_some_and(|id| id == bead)
    }) {
        waits_for.push(WaitReason::InUse {
            run: voyage.start.id.clone(),
        });
    }
    let requests = waits_for.iter().filter_map(|reason| {
        let need = match reason {
            WaitReason::Approval | WaitReason::Publishing { .. } => Need::Approval,
            // No other process removes such an entry.
            WaitReason::Missing | WaitReason::Closed => Need::Inspect,
            WaitReason::Failed { stopped: true, .. } => Need::Inspect,
            _ => return None,
        };
        Some(Request {
            bead: Some(bead.to_owned()),
            attempt: entry.start.as_ref().map(|start| start.attempts.into()),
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
    let (title, steps, current) = match &entry.workflow {
        None => {
            let (steps, current) = one_step("implement", "Implement", StepState::Ahead, attempts);
            ("Implement".to_owned(), steps, Some(current))
        }
        Some(workflow) => {
            let steps = workflow.course.navpoints.iter().map(|step| Step {
                id: step.id.clone(),
                name: step.def.name.clone(),
                state: StepState::Ahead,
                attempts: 0,
            });
            (workflow.course.name.clone(), steps.collect(), None)
        }
    };
    let run = entry.run();
    let mut actions = Vec::new();
    let mut push = |kind, confirm, effect, command: &str| {
        let command = ["queue", command, &run];
        actions.push(Action::new(kind, confirm, effect, &command));
    };
    let publishes = entry.workflow.as_ref().is_some_and(|w| w.publishes());
    match entry.approved_at {
        None => push(
            ActionKind::Approve,
            Confirm::Preview,
            "lets the queue start this entry. It permits no publishing",
            "approve",
        ),
        // The operator sees the plan and permits it.
        Some(_) if publishes && !entry.paused => push(
            ActionKind::Approve,
            Confirm::Preview,
            "permits exactly this workflow with its publishing, and starts it",
            "start",
        ),
        Some(_) => {}
    }
    match entry.paused {
        true => push(
            ActionKind::Resume,
            Confirm::None,
            "lets the queue start this entry again",
            "resume",
        ),
        false if entry.approved_at.is_some() => push(
            ActionKind::Pause,
            Confirm::None,
            "the queue does not start this entry until a resume",
            "pause",
        ),
        false => {}
    }
    push(
        ActionKind::Remove,
        Confirm::Question,
        "removes the entry from the queue. The bead stays",
        "remove",
    );
    let take_over = Unavailable {
        next: Some(format!("bdm queue remove {run}")),
        ..Unavailable::new(
            ActionKind::TakeOver,
            "the run did not start. Remove it from the queue and do the work yourself",
        )
    };
    // The sessions of the starts that failed.
    let sessions = work.sessions.iter();
    let agents = sessions.filter(|view| view.session.run.as_ref() == Some(&run));
    let agents = agents
        .map(|view| agent(own_role(&view.session), view))
        .collect();
    Run {
        id: run,
        source: Source::Queue,
        simulation: false,
        title,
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
        progress: Progress {
            total: Some(steps.len()),
            ..PROGRESS
        },
        steps,
        current,
        agents,
        actions,
        unavailable: vec![take_over],
        parent: None,
        work: Vec::new(),
        combined: None,
        pull_request: None,
        started_at: entry.added_at,
        updated_at: start
            .map(|start| start.at)
            .or(entry.approved_at)
            .unwrap_or(entry.added_at),
        ended_at: None,
    }
}
