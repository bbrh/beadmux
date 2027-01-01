//! A delegated run as a run. The record gives the state, and
//! [`classify_coordinator`] compares it with the sessions, as `bdm delegate
//! recover` does. The run reads no git state and no result file, so it never
//! tells more than the record proves.

use std::collections::BTreeMap;

use super::claims::Claims;
use super::control::{Controls, Unavailable};
use super::read::{Delegated, Work};
use super::{
    Action, ActionKind, Agent, BeadWork, Combined, Confirm, Current, Group, Need, Outcome,
    Progress, Request, Role, Run, Scope, ScopeBead, Source, State, Step, StepState, Unit,
    scope_beads,
};
use crate::delegate::deliver::{CheckResult, FindingState, ProposalRecord, ReviewState};
use crate::delegate::reconcile::{CoordinatorFinding, SeenSession, classify_coordinator};
use crate::delegate::run::{BeadState, RunMode, RunRecord, RunState};
use crate::delegate::{Preset, SessionIdentity, select};
use crate::runtime::SessionView;
use crate::session::model::AgentStatus;

pub(super) fn run(found: &Delegated, claims: &Claims<'_>, work: &Work) -> Run {
    let run = &found.run;
    let proposal = found.proposal.as_ref();
    let agents = claims.agents(&run.id, recorded(run, proposal));
    let sessions: Vec<SeenSession> = work.sessions.iter().map(seen).collect();
    let known = work.is_observed.then_some(sessions.as_slice());
    let coordinator = classify_coordinator(run, known, found.is_in_step);
    let Controls {
        actions,
        unavailable,
    } = controls(found, &coordinator, &agents);
    let steps = steps(found);
    let current = steps.iter().position(|s| s.state == StepState::Current);
    let current = current.or_else(|| steps.len().checked_sub(1));
    let beads = work.beads.as_deref();
    let scoped = beads.map(|beads| select::scope_beads(&run.scope, beads));
    let in_epic = scoped.iter().flatten().map(|bead| bead.id.as_str());
    let named = run.scope.beads.iter().chain(run.beads.keys());
    let scope = scope_beads(in_epic.chain(named.map(String::as_str)), beads);
    let progress = match run.mode {
        RunMode::Implement => Progress {
            done: count(run, BeadState::Verified),
            total: (run.scope.epic.is_none() || beads.is_some()).then_some(scope.len()),
            unit: Unit::Beads,
        },
        RunMode::Plan | RunMode::Deliver => Progress {
            done: steps.iter().filter(|s| s.state == StepState::Done).count(),
            total: Some(steps.len()),
            unit: Unit::Steps,
        },
    };
    let changed = proposal.map(|proposal| proposal.updated_at);
    Run {
        id: run.id.clone(),
        source: Source::Delegated,
        simulation: false,
        title: Preset::of(run.mode).title.to_owned(),
        work: bead_work(run, &scope),
        combined: match run.mode {
            RunMode::Implement => newest_proposal(&run.id, work).map(combined),
            _ => proposal.map(combined),
        },
        scope: Scope {
            beads: scope,
            epic: run.scope.epic.clone(),
            ..Scope::default()
        },
        group: Group::Running,
        state: state(run, &coordinator, &agents),
        outcome: (run.state == RunState::HandedOff).then_some(Outcome::HandedOff),
        reason: reason(run, proposal, &coordinator),
        next: None,
        requests: requests(found, &coordinator),
        queue: None,
        current: current.and_then(|at| {
            let step = steps.get(at)?;
            Some(Current {
                id: step.id.clone(),
                name: step.name.clone(),
                number: at + 1,
                attempt: step.attempts,
            })
        }),
        steps,
        progress,
        actions,
        unavailable,
        agents,
        parent: run.source_run.clone(),
        pull_request: proposal
            .and_then(|proposal| proposal.publication.pull_request.as_ref())
            .map(|pull_request| pull_request.url.clone()),
        started_at: run.created_at,
        updated_at: changed.map_or(run.updated_at, |at| at.max(run.updated_at)),
        ended_at: run.ended_at,
    }
}

/// The work on each bead of the scope. A plan run works on none.
fn bead_work(run: &RunRecord, scope: &[ScopeBead]) -> Vec<BeadWork> {
    if run.mode == RunMode::Plan {
        return Vec::new();
    }
    let works = scope.iter().map(|bead| {
        let entry = run.beads.get(&bead.id);
        BeadWork {
            bead: bead.id.clone(),
            state: entry.map(|entry| entry.state),
            attempts: entry.map_or(0, |entry| entry.attempts),
            branch: entry.and_then(|entry| entry.branch.clone()),
            commit: entry.and_then(|entry| entry.commit.clone()),
            reason: entry.and_then(|entry| entry.note.clone()),
        }
    });
    works.collect()
}

/// The proposal of the newest deliver run of the implement run `source`.
fn newest_proposal<'a>(source: &str, work: &'a Work) -> Option<&'a ProposalRecord> {
    let runs = work.delegated.iter();
    let delivers = runs.filter(|found| found.run.source_run.as_deref() == Some(source));
    let proposals = delivers.filter_map(|found| found.proposal.as_ref());
    proposals.max_by_key(|proposal| proposal.created_at)
}

fn combined(proposal: &ProposalRecord) -> Combined {
    let beads = proposal.beads.iter();
    let on_branch = beads.filter(|bead| bead.integrated.as_ref() == Some(&bead.verified));
    Combined {
        run: proposal.run.clone(),
        branch: proposal.branch.clone(),
        base: proposal.base.branch.clone(),
        head: proposal.head.clone(),
        beads: on_branch.map(|bead| bead.bead.clone()).collect(),
        total: proposal.beads.len(),
    }
}

fn count(run: &RunRecord, state: BeadState) -> usize {
    run.beads.values().filter(|e| e.state == state).count()
}

fn seen(view: &SessionView) -> SeenSession {
    let session = &view.session;
    SeenSession {
        identity: SessionIdentity::of(session),
        bead: session.bead_id.clone(),
        owner: session.owner.clone(),
        status: view.status,
        in_tmux: view.is_live(),
        ended_at: session.ended_at,
        worktree: session.worktree.clone(),
        is_review: session.is_review(),
    }
}

/// The sessions that the records of the run name.
fn recorded(
    run: &RunRecord,
    proposal: Option<&ProposalRecord>,
) -> Vec<(Role, String, Option<String>)> {
    let coordinators = run
        .coordinators()
        .map(|c| (Role::Coordinator, c.name, None));
    let workers = run.beads.iter().flat_map(|(bead, entry)| {
        let names = entry.sessions.iter();
        names.map(|name| (Role::Worker, name.clone(), Some(bead.clone())))
    });
    let reviews = proposal.into_iter().flat_map(|p| &p.reviews);
    let checks = proposal.into_iter().flat_map(|p| &p.validations);
    coordinators
        .chain(workers)
        .chain(reviews.map(|review| (Role::Reviewer, review.session.clone(), None)))
        .chain(checks.map(|check| (Role::Validator, check.session.clone(), None)))
        .collect()
}

fn state(run: &RunRecord, coordinator: &CoordinatorFinding, agents: &[Agent]) -> State {
    match run.state {
        RunState::HandedOff => return State::Finished,
        RunState::Paused => return State::Paused,
        RunState::Active => {}
    }
    match coordinator {
        CoordinatorFinding::InStep => State::Starting,
        CoordinatorFinding::Unknown => State::Unknown,
        CoordinatorFinding::Dialog => State::Waiting,
        CoordinatorFinding::Live(_) if agents.iter().any(Agent::works) => State::Running,
        CoordinatorFinding::Live(AgentStatus::Unknown) => State::Unknown,
        CoordinatorFinding::Live(_) => State::Idle,
        _ => State::Interrupted,
    }
}

fn reason(
    run: &RunRecord,
    proposal: Option<&ProposalRecord>,
    coordinator: &CoordinatorFinding,
) -> Option<String> {
    match run.state {
        RunState::HandedOff => {
            let note = run.note.clone();
            return note.or_else(|| Some(coordinator.to_string()));
        }
        RunState::Paused => return Some("the operator paused the run".to_owned()),
        RunState::Active => {}
    }
    let hold = proposal.and_then(|p| p.holds.first());
    let error = proposal.and_then(|p| p.publication.error.clone());
    match coordinator {
        CoordinatorFinding::Live(status) => {
            let idle = (*status == AgentStatus::Idle).then(|| "the coordinator waits".to_owned());
            hold.map(|hold| hold.detail.clone()).or(error).or(idle)
        }
        finding => Some(finding.to_string()),
    }
}

fn requests(found: &Delegated, coordinator: &CoordinatorFinding) -> Vec<Request> {
    let run = &found.run;
    if !run.is_open() {
        return Vec::new();
    }
    let mut requests = Vec::new();
    // The agents give the request for a dialog.
    let is_coordinated = matches!(
        coordinator,
        CoordinatorFinding::Live(_)
            | CoordinatorFinding::InStep
            | CoordinatorFinding::Dialog
            | CoordinatorFinding::Unknown
    );
    if !is_coordinated {
        requests.push(Request::new(Need::Inspect, coordinator.to_string()));
    }
    let of_bead = |bead: &str, need, text: String| {
        let entry = run.beads.get(bead);
        Request {
            bead: Some(bead.to_owned()),
            agent: entry.and_then(|entry| entry.session.clone()),
            attempt: entry.map(|entry| entry.attempts.into()),
            ..Request::new(need, text)
        }
    };
    requests.extend(run.escalations().map(|escalation| {
        let note = escalation.note.unwrap_or("the run gave no reason");
        of_bead(escalation.bead, Need::Escalation, note.to_owned())
    }));
    if !found.is_in_step {
        let open = run.beads.iter().filter_map(|(bead, entry)| {
            let attempt = entry.open_attempt()?;
            let phase = attempt.phase.as_str();
            let text = format!("a step on {bead} stopped before its end ({phase})");
            Some(Request {
                attempt: Some(attempt.number.into()),
                ..of_bead(bead, Need::Inspect, text)
            })
        });
        requests.extend(open);
    }
    if found.has_plan && run.applied.is_empty() {
        requests.push(Request::new(
            Need::Approval,
            "the plan waits for the operator",
        ));
    }
    requests
}

/// The commands of `bdm delegate` in this state. Each one names its run, so
/// it never reaches a newer one.
fn controls(found: &Delegated, coordinator: &CoordinatorFinding, agents: &[Agent]) -> Controls {
    let run = &found.run;
    let id = run.id.as_str();
    let mut controls = Controls::default();
    if !run.is_open() {
        return controls;
    }
    let mut coordinators = agents.iter().filter(|a| a.role == Role::Coordinator);
    if let Some(agent) = coordinators.find(|agent| agent.is_live()) {
        controls.actions.push(Action::attach(&agent.session));
    }
    if found.has_plan && run.applied.is_empty() {
        controls.actions.push(Action::new(
            ActionKind::Approve,
            Confirm::Preview,
            "writes the beads of the plan that you read. It starts no agent",
            &["delegate", "apply", id],
        ));
    }
    controls.actions.push(match run.state {
        RunState::Paused => Action::new(
            ActionKind::Resume,
            Confirm::None,
            "lets the coordinator start work again. It starts no agent that stopped",
            &["delegate", "resume", id],
        ),
        _ => Action::new(
            ActionKind::Pause,
            Confirm::None,
            "starts no new worker and sends no retry. The agents that run continue",
            &["delegate", "pause", id],
        ),
    });
    let is_healthy = matches!(
        coordinator,
        CoordinatorFinding::Live(_) | CoordinatorFinding::InStep
    );
    // The same fact as in `requests`: a step stopped before its end.
    let is_open = || run.beads.values().any(|e| e.open_attempt().is_some());
    let is_cut = !found.is_in_step && is_open();
    let needs_recovery = !is_healthy || is_cut || run.escalations().next().is_some();
    let recover = match run.mode {
        // bdd-qqlz. Nothing tells what an interrupted step of it did.
        RunMode::Deliver => {
            controls.unavailable.push(Unavailable {
                next: Some(format!(
                    "look at the run with bdm delegate status {id}, then continue manually with \
                     bdm delegate handoff {id}"
                )),
                ..Unavailable::new(
                    ActionKind::Recover,
                    "bdm cannot recover a deliver run, and it does not know what an interrupted \
                     step did",
                )
            });
            None
        }
        _ if needs_recovery => Some(Action::new(
            ActionKind::Recover,
            Confirm::Preview,
            "shows what is left of the run and the possible repairs. It starts nothing",
            &["delegate", "recover", id],
        )),
        _ => None,
    };
    controls.actions.extend(recover);
    controls.unavailable.push(Unavailable {
        next: Some("bdm delegate retry <bead>".to_owned()),
        ..Unavailable::new(
            ActionKind::Retry,
            "a retry is for one bead of this run, and its coordinator does it",
        )
    });
    controls.actions.push(Action::new(
        ActionKind::TakeOver,
        Confirm::Question,
        "ends the run. Its agents, worktrees, branches, evidence and pull request stay",
        &["delegate", "handoff", id],
    ));
    let effect = "stops only this agent. The run does not end. Continue manually to end it";
    let live = agents.iter().filter(|agent| agent.is_live());
    let stops = live.filter_map(|agent| Action::stop(agent, effect));
    controls.actions.extend(stops);
    controls
}

/// The steps of the mode. A step is done only when the record has its result
/// for the present proposal.
fn steps(found: &Delegated) -> Vec<Step> {
    let run = &found.run;
    let publishes = found
        .proposal
        .as_ref()
        .is_some_and(|p| p.authority.is_some());
    let mut names: Vec<(&str, &str)> = Preset::of(run.mode)
        .steps_for(publishes)
        .map(|step| (step.id, step.name))
        .collect();
    // For each step of the preset: is it done, and how many attempts it had.
    let results = match (run.mode, &found.proposal) {
        (RunMode::Plan, _) => vec![(found.has_plan, 1), (!run.applied.is_empty(), 0)],
        (RunMode::Implement, _) => vec![(false, 1)],
        (RunMode::Deliver, Some(proposal)) => deliver_results(proposal),
        // The start made no proposal, so the record tells no step.
        (RunMode::Deliver, None) => {
            names = vec![("deliver", "Deliver")];
            vec![(false, 0)]
        }
    };
    let current = results.iter().position(|(done, _)| !done);
    names
        .into_iter()
        .zip(results)
        .enumerate()
        .map(|(at, ((id, name), (done, attempts)))| Step {
            id: id.to_owned(),
            name: name.to_owned(),
            state: match done {
                true => StepState::Done,
                false if current == Some(at) => StepState::Current,
                false if attempts > 0 => StepState::Again,
                false => StepState::Ahead,
            },
            attempts,
        })
        .collect()
}

/// The results of the steps of the deliver preset.
fn deliver_results(proposal: &ProposalRecord) -> Vec<(bool, u32)> {
    let attempts = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
    let mut beads = proposal.beads.iter();
    let is_integrated = proposal.head.is_some()
        && proposal.pending.is_none()
        && proposal.holds.is_empty()
        && !proposal.beads.is_empty()
        && beads.all(|bead| bead.integrated.as_ref() == Some(&bead.verified) && !bead.fix_open());
    let is_open =
        |state: &FindingState| matches!(state, FindingState::Open | FindingState::Disputed { .. });
    let is_reviewed = is_integrated
        && !proposal.findings.iter().any(|f| is_open(&f.state))
        && proposal.reviews.iter().any(|review| {
            review.state == ReviewState::Completed && proposal.is_head(&review.commit)
        });
    let mut steps = vec![
        (is_integrated, 1),
        (is_reviewed, attempts(proposal.reviews.len())),
        (
            is_integrated && is_checked(proposal),
            attempts(proposal.validations.len()),
        ),
    ];
    if proposal.authority.is_some() {
        let done = &proposal.publication;
        let is_published = is_integrated
            && done.pull_request.is_some()
            && done.error.is_none()
            && done.pushed.as_deref().is_some_and(|c| proposal.is_head(c));
        let tries = u32::from(done.pushed.is_some() || done.error.is_some());
        steps.push((is_published, tries));
    }
    steps
}

/// Each required check of the last validation passed at the present head.
fn is_checked(proposal: &ProposalRecord) -> bool {
    let Some(last) = proposal.validations.last() else {
        return false;
    };
    let results = proposal
        .checks
        .iter()
        .filter(|c| proposal.is_head(&c.commit));
    // The newest result of a check wins.
    let results: BTreeMap<&str, &CheckResult> =
        results.map(|c| (c.name.as_str(), &c.result)).collect();
    let mut required = last.checks.iter().filter(|c| c.required).peekable();
    required.peek().is_some()
        && last.ended_at.is_some()
        && proposal.is_head(&last.commit)
        && required.all(|check| results.get(check.name.as_str()) == Some(&&CheckResult::Passed))
}
