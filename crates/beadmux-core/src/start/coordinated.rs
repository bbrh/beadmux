//! The request for a coordinated run, and its preview (ARCHITECTURE 8.49).
//!
//! One coordinator plans, implements or combines the beads of a selected scope
//! ([`Preset`](crate::delegate::Preset)). Each preset is a run of its own, so
//! it ends without the others. Agents on picked beads without a coordinator
//! are separate requests, and they stay the default.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use beadmux_beads::{Bead, BeadStatus};

use super::StartError;
use crate::config::{CheckConfig, Config};
use crate::decisions::printable;
use crate::delegate::deliver::NewProposal;
use crate::delegate::{
    DelegateError, MAX_SCOPE_BEADS, NewRun, RunAgent, RunLimits, RunMode, RunRecord, RunScope,
    StepCaller, check_goal, counted, default_goal, limits_text, one_line, policy_lines,
    scope_beads, scope_text,
};
use crate::finish::Finish;
use crate::routing::{Approval, RoutingConfig};

/// The action of a start, for the check of the caller.
pub const START_RUN: &str = "start a delegated run";

/// The pane size of a coordinator when the caller gives none.
const DEFAULT_SIZE: (u16, u16) = (80, 24);

/// The longest title of a bead in the start question, in characters.
const TITLE_CHARS: usize = 100;

/// The longest reason for a profile that a run cannot use, in characters.
const LEFT_OUT_CHARS: usize = 300;

/// What the operator asks for at the start of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatedRequest {
    /// The mode.
    pub mode: RunMode,
    /// The goal. `None`: the default goal of the mode.
    pub goal: Option<String>,
    /// The epic of the scope.
    pub epic: Option<String>,
    /// The beads of the scope that the operator names.
    pub beads: Vec<String>,
    /// Implement: the beads of the epic that stay out of the run.
    pub excluded: Vec<String>,
    /// The limit of workers at the same time. `None`: the setting
    /// `delegate.max_workers`.
    pub max_workers: Option<u8>,
    /// The limit of attempts for each bead. `None`: the setting
    /// `delegate.max_attempts`.
    pub max_attempts: Option<u8>,
    /// The agent choice of the coordinator.
    pub coordinator: RunAgent,
    /// The agent choice of the workers. In a deliver run: of the review
    /// sessions and of the validation sessions.
    pub worker: RunAgent,
    /// Implement: select a profile for each bead from the lists of the
    /// configuration, and not one choice for all workers. Only the operator
    /// sets this, for one run. No setting does it.
    pub route_workers: bool,
    /// Deliver: the id of the source run. `None`: the newest implement run.
    pub source: Option<String>,
    /// Deliver: the base branch. `None`: the setting `agent.base_branch`,
    /// else the branch of the project root.
    pub base: Option<String>,
    /// Deliver: where the run can publish. `None`: the run is local only.
    pub publish: Option<PublishChoice>,
    /// The pane size of the coordinator: columns and rows.
    pub size: (u16, u16),
}

/// The publishing that the operator authorizes at the start of a deliver
/// run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishChoice {
    /// The name of the remote.
    pub remote: String,
    /// The target branch of the pull request.
    pub target: String,
}

impl CoordinatedRequest {
    /// A request for a run of `mode` without a scope, with the goal, the
    /// limits and the agents of the settings.
    pub fn new(mode: RunMode) -> Self {
        Self {
            mode,
            goal: None,
            epic: None,
            beads: Vec::new(),
            excluded: Vec::new(),
            max_workers: None,
            max_attempts: None,
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            route_workers: false,
            source: None,
            base: None,
            publish: None,
            size: DEFAULT_SIZE,
        }
    }
}

/// A coordinated run that can start: the result of [`check`]. It is data, and
/// nothing started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatedPreview {
    /// The inputs of the run record.
    pub new: NewRun,
    /// The first proposal record of a deliver run, with the publishing
    /// authorization. `None` in the other modes.
    pub proposal: Option<NewProposal>,
    /// The text that the operator reads before the confirmation.
    pub summary: String,
    /// The steps of the run and where it stops.
    pub finish: Finish,
    /// The pane size of the coordinator: columns and rows.
    pub size: (u16, u16),
}

impl CoordinatedPreview {
    /// True when the start authorizes the run to publish.
    pub fn publishes(&self) -> bool {
        let proposal = self.proposal.as_ref();
        proposal.is_some_and(|proposal| proposal.authority.is_some())
    }

    /// The question below the summary.
    pub fn question(&self) -> &'static str {
        if self.publishes() {
            "Start this run and authorize this publishing?"
        } else {
            "Start this run?"
        }
    }
}

/// The facts that [`check`] needs.
pub struct Facts<'a> {
    /// The settings.
    pub config: &'a Config,
    /// The project root.
    pub project_root: &'a Path,
    /// All beads of the workspace.
    pub beads: &'a [Bead],
    /// The run of the project that is not ended.
    pub open_run: Option<&'a RunRecord>,
    /// Who asks for the start.
    pub caller: &'a StepCaller,
    /// The `bd` actor of the operator.
    pub claimant: &'a str,
    /// Tells if an agent definition has this id.
    pub known_agent: &'a (dyn Fn(&str) -> bool + Sync),
    /// The facts of a deliver run.
    pub deliver: Option<&'a DeliverFacts>,
    /// The profiles that cannot start a worker, with the reason. Only for
    /// [`CoordinatedRequest::route_workers`].
    pub refused_profiles: &'a BTreeMap<String, String>,
}

/// The facts for the start of a deliver run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverFacts {
    /// The id of the source run.
    pub source: String,
    /// The base, the beads and the publishing authorization.
    pub proposal: NewProposal,
    /// The beads whose check is not in the old record of the source run.
    pub unrecorded: Vec<String>,
    /// The checks of the operator for the project.
    pub checks: Vec<CheckConfig>,
    /// The hooks that will stop a publish. Empty without an authorization.
    pub hooks: Vec<String>,
}

/// Checks the start request `request` of a run and gives the run to start
/// with its summary. `Err` gives the reason of the refusal. The function
/// does no I/O.
///
/// The limits come from the settings. A request can make a limit lower. It
/// cannot make a limit higher, so a run never has more authority than the
/// settings give.
pub fn check(
    facts: &Facts<'_>,
    request: &CoordinatedRequest,
) -> Result<CoordinatedPreview, StartError> {
    checked(facts, request).map_err(StartError::Refused)
}

fn checked(facts: &Facts<'_>, request: &CoordinatedRequest) -> Result<CoordinatedPreview, String> {
    let delegate = &facts.config.delegate;
    check_permitted(facts.config, facts.caller, facts.open_run)?;
    let mode = request.mode;
    let scope = match (mode, facts.deliver) {
        (RunMode::Deliver, None) => {
            return Err(
                "a deliver run needs an implement run that ended as its source. This start has \
                 no source run"
                    .to_owned(),
            );
        }
        (RunMode::Deliver, Some(deliver)) => deliver_scope(deliver)?,
        (RunMode::Plan | RunMode::Implement, _) => checked_scope(facts.beads, mode, request)?,
    };
    let limit = |given: Option<u8>, setting: u8, key: &str| match given {
        None => Ok(setting),
        Some(0) => Err(format!("{key} must be 1 or more")),
        Some(value) if value > setting => Err(format!(
            "{key} = {value} is more than the limit {setting} of the settings (delegate.{key}). \
             A run can only make the limit lower"
        )),
        Some(value) => Ok(value),
    };
    let limits = RunLimits {
        max_workers: limit(request.max_workers, delegate.max_workers, "max_workers")?,
        max_attempts: limit(request.max_attempts, delegate.max_attempts, "max_attempts")?,
    };
    let coordinator = checked_agent(&request.coordinator, facts.known_agent)?;
    let worker = checked_agent(&request.worker, facts.known_agent)?;
    let approval = if request.route_workers {
        Some(approve(facts, mode, &worker)?)
    } else {
        None
    };
    if mode == RunMode::Implement && approval.is_none() {
        check_worker_actor(facts.config, &worker)?;
    }
    let goal = match request.goal.as_deref().map(str::trim) {
        Some(goal) if !goal.is_empty() => check_goal(goal).map_err(|error| error.to_string())?,
        _ => default_goal(mode, &scope),
    };
    let new = NewRun {
        mode,
        source_run: facts.deliver.map(|deliver| deliver.source.clone()),
        goal,
        scope,
        limits,
        coordinator,
        worker,
        claimant: facts.claimant.to_owned(),
        project_root: facts.project_root.to_path_buf(),
        routing: approval.as_ref().map(|approval| approval.policy.clone()),
    };
    let left_out = approval.map(|approval| approval.left_out);
    let left_out = left_out.unwrap_or_default();
    let finish = Finish::of_coordinated(&new, facts.deliver);
    let summary = summary(&new, facts, &finish, &left_out);
    Ok(CoordinatedPreview {
        new,
        proposal: facts.deliver.map(|deliver| deliver.proposal.clone()),
        summary,
        finish,
        size: request.size,
    })
}

/// The policy that the operator approves with the start of a routed run.
fn approve(facts: &Facts<'_>, mode: RunMode, worker: &RunAgent) -> Result<Approval, String> {
    if mode != RunMode::Implement {
        return Err("only an implement run can select a profile for each bead".to_owned());
    }
    if *worker != RunAgent::default() {
        return Err(
            "a run has one agent choice for all workers, or a profile for each bead. Remove the \
             agent, the model and the effort of the workers"
                .to_owned(),
        );
    }
    let approval = facts.config.routing.approve(facts.refused_profiles);
    approval.map_err(|error| format!("the run cannot select a profile for each bead: {error}"))
}

/// Checks that the settings, the caller and the runs of the project permit a
/// new run. `open` is the run that is not ended.
pub fn check_permitted(
    config: &Config,
    caller: &StepCaller,
    open: Option<&RunRecord>,
) -> Result<(), String> {
    check_enabled(config)?;
    let operator = caller.check_operator(START_RUN);
    operator.map_err(|error| error.to_string())?;
    match open {
        Some(run) => Err(DelegateError::RunOpen { id: run.id.clone() }.to_string()),
        None => Ok(()),
    }
}

/// The scope of a deliver run: the beads of its proposal.
fn deliver_scope(deliver: &DeliverFacts) -> Result<RunScope, String> {
    let beads: Vec<String> = deliver
        .proposal
        .beads
        .iter()
        .map(|bead| bead.bead.clone())
        .collect();
    if beads.len() > MAX_SCOPE_BEADS {
        return Err(format!(
            "the run {} has {} verified beads. The limit is {MAX_SCOPE_BEADS}. Select a part of \
             them with --bead",
            deliver.source,
            beads.len()
        ));
    }
    Ok(RunScope {
        beads,
        ..RunScope::default()
    })
}

/// Refuses a start when the delegated runs are off.
pub fn check_enabled(config: &Config) -> Result<(), String> {
    if config.delegate.enabled {
        return Ok(());
    }
    Err(
        "delegated runs are off for this project (delegate.enabled = false). \
         The manual workflow does not change"
            .to_owned(),
    )
}

/// Refuses an agent choice of the workers with a `bd` actor of its own.
pub fn check_worker_actor(config: &Config, worker: &RunAgent) -> Result<(), String> {
    let id = worker.agent.as_deref().unwrap_or(&config.agent.default);
    if config.agent_config(id).actor.is_none() {
        return Ok(());
    }
    Err(format!(
        "the setting agents.{id}.actor gives a worker another bd actor than the claimant \
         of the run, and bd then refuses the close of the bead. Remove the setting, or use \
         another agent for the workers"
    ))
}

/// The scope of `request` after the checks against the beads of `bd`.
fn checked_scope(
    beads: &[Bead],
    mode: RunMode,
    request: &CoordinatedRequest,
) -> Result<RunScope, String> {
    let find = |id: &str| beads.iter().find(|bead| bead.id.as_str() == id);
    let epic = match request.epic.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(id) => {
            let bead = find(id).ok_or_else(|| format!("bd has no bead {id}"))?;
            if bead.issue_type != "epic" {
                return Err(format!(
                    "the bead {id} is not an epic. Name it as a bead of the scope"
                ));
            }
            if bead.status == BeadStatus::Closed {
                return Err(format!("the epic {id} is closed"));
            }
            Some(id.to_owned())
        }
    };
    let mut named: Vec<String> = Vec::new();
    for id in request.beads.iter().map(|id| id.trim()) {
        if id.is_empty() || named.iter().any(|known| known == id) {
            continue;
        }
        let bead = find(id).ok_or_else(|| format!("bd has no bead {id}"))?;
        if bead.status == BeadStatus::Closed {
            return Err(format!("the bead {id} is closed"));
        }
        if mode == RunMode::Implement && bead.issue_type == "epic" {
            return Err(format!(
                "the bead {id} is an epic. Give it as the epic of the run"
            ));
        }
        named.push(id.to_owned());
    }
    if named.len() > MAX_SCOPE_BEADS {
        return Err(format!(
            "the run names {} beads. The limit is {MAX_SCOPE_BEADS}",
            named.len()
        ));
    }
    if epic.is_none() && named.is_empty() {
        return Err("the run has no scope. Give an epic or one or more beads".to_owned());
    }
    let excluded = checked_exclusions(beads, mode, epic.as_deref(), &named, &request.excluded)?;
    Ok(RunScope {
        epic,
        beads: named,
        excluded,
    })
}

/// The beads of the epic that stay out of an implement run.
fn checked_exclusions(
    beads: &[Bead],
    mode: RunMode,
    epic: Option<&str>,
    named: &[String],
    excluded: &[String],
) -> Result<Vec<String>, String> {
    let given: BTreeSet<&str> = excluded.iter().map(|id| id.trim()).collect();
    let given: Vec<String> = given
        .into_iter()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    if given.is_empty() {
        return Ok(given);
    }
    let (RunMode::Implement, Some(epic)) = (mode, epic) else {
        return Err("only an implement run of an epic can exclude beads".to_owned());
    };
    let of_epic = RunScope {
        epic: Some(epic.to_owned()),
        ..RunScope::default()
    };
    let in_epic = scope_beads(&of_epic, beads);
    for id in &given {
        if named.contains(id) {
            return Err(format!("the run names the bead {id} and excludes it"));
        }
        if !in_epic.iter().any(|bead| bead.id.as_str() == id) {
            return Err(format!("the epic {epic} has no bead {id} to exclude"));
        }
    }
    Ok(given)
}

/// The agent choice without blank values. An agent id without a definition
/// gives an error.
fn checked_agent(
    agent: &RunAgent,
    known: &(dyn Fn(&str) -> bool + Sync),
) -> Result<RunAgent, String> {
    let clean = |value: &Option<String>| {
        let value = value.as_deref().map(str::trim);
        value.filter(|v| !v.is_empty()).map(str::to_owned)
    };
    let checked = RunAgent {
        agent: clean(&agent.agent),
        model: clean(&agent.model),
        effort: clean(&agent.effort),
    };
    match &checked.agent {
        Some(id) if !known(id) => Err(format!("no agent definition has the id {id}")),
        _ => Ok(checked),
    }
}

/// The text that the operator reads before the start of the run `new`.
fn summary(
    new: &NewRun,
    facts: &Facts<'_>,
    finish: &Finish,
    left_out: &BTreeMap<String, String>,
) -> String {
    let (beads, deliver) = (facts.beads, facts.deliver);
    let default_agent = facts.config.agent.default.as_str();
    let agent = |agent: &RunAgent| {
        format!(
            "agent {}, model {}, effort {}",
            agent.agent.as_deref().unwrap_or(default_agent),
            agent.model.as_deref().unwrap_or("of the settings"),
            agent.effort.as_deref().unwrap_or("of the settings")
        )
    };
    let mut text = format!("Delegated run ({})\n", new.mode.as_str());
    let _ = writeln!(text, "  Project:     {}", new.project_root.display());
    let mut goal = new.goal.lines();
    let _ = writeln!(text, "  Goal:        {}", goal.next().unwrap_or_default());
    for line in goal {
        let _ = writeln!(text, "               {line}");
    }
    let _ = writeln!(text, "  Scope:       {}", scope_text(&new.scope));
    let _ = writeln!(
        text,
        "  Coordinator: {}. A project session in the project root.",
        agent(&new.coordinator)
    );
    match new.mode {
        RunMode::Plan => {
            text.push_str("A plan run starts no worker.\n");
        }
        RunMode::Deliver => {
            let _ = writeln!(
                text,
                "  Reviews:     {}. Also for the checks. Each session in a new git worktree.",
                agent(&new.worker)
            );
            let _ = writeln!(
                text,
                "  Limit:       {} for each bead",
                counted(new.limits.max_attempts, "fix", "fixes")
            );
            if let Some(deliver) = deliver {
                deliver_summary(&mut text, deliver, beads);
            }
            text.push_str(
                "bdm never merges the proposal and never pushes to the target branch. You merge \
                 it.\n\
                 You can pause the run, take a bead over, reject the proposal, or end the run at \
                 each moment.\n",
            );
        }
        RunMode::Implement => {
            let scope = scope_beads(&new.scope, beads);
            let open = scope
                .iter()
                .filter(|bead| bead.status != BeadStatus::Closed);
            let _ = writeln!(
                text,
                "  Beads:       {} in the scope, {} not closed",
                scope.len(),
                open.count()
            );
            match &new.routing {
                None => {
                    let _ = writeln!(
                        text,
                        "  Workers:     {}. Each worker in a new git worktree.",
                        agent(&new.worker)
                    );
                }
                Some(policy) => routing_summary(&mut text, policy, left_out),
            }
            let _ = writeln!(text, "  Limits:      {}", limits_text(new.limits));
            let _ = writeln!(
                text,
                "  Claimant:    {} (the bd actor that claims the beads)",
                new.claimant
            );
            if new.routing.is_some() {
                text.push_str(
                    "The coordinator classifies each bead, and bdm takes the first profile of its \
                     list with sufficient capacity.\n\
                     These profiles, lists and percentages stay for the full run. A later change \
                     of the configuration can only remove a choice.\n",
                );
            }
            text.push_str(
                "bdm makes no push, no pull request and no merge.\n\
                 You can pause the run, take a bead over, or end the run at each moment.\n",
            );
        }
    }
    for line in finish.lines() {
        let _ = writeln!(text, "{}", printable(&line));
    }
    text
}

/// The policy that the operator approves: the numbers, the profiles and the
/// lists, and what the run cannot use.
fn routing_summary(text: &mut String, policy: &RoutingConfig, left_out: &BTreeMap<String, String>) {
    text.push_str(
        "  Workers:     an approved profile for each bead. Each worker in a new git worktree.\n",
    );
    for line in policy_lines(policy) {
        let _ = writeln!(text, "               {line}");
    }
    for (name, reason) in left_out {
        let reason = one_line(reason, LEFT_OUT_CHARS);
        let _ = writeln!(text, "               not approved: {name}: {reason}");
    }
}

/// The part of the start question for a deliver run: the source, the beads
/// with their commits and the checks.
fn deliver_summary(text: &mut String, deliver: &DeliverFacts, beads: &[Bead]) {
    let proposal = &deliver.proposal;
    let _ = writeln!(text, "  Source run:  {}", deliver.source);
    let _ = writeln!(
        text,
        "  Base:        {} at {}",
        proposal.base.branch, proposal.base.commit
    );
    let _ = writeln!(
        text,
        "  Beads:       {}, in this order",
        proposal.beads.len()
    );
    for entry in &proposal.beads {
        let bead = beads.iter().find(|bead| bead.id.as_str() == entry.bead);
        let title = bead.map_or("", |bead| bead.title.as_str());
        let _ = writeln!(
            text,
            "    {}  {}  {}",
            entry.bead,
            entry.verified,
            one_line(&printable(title), TITLE_CHARS)
        );
    }
    if !deliver.unrecorded.is_empty() {
        let _ = writeln!(
            text,
            "    The old record of {} tells no check for: {}",
            deliver.source,
            deliver.unrecorded.join(", ")
        );
    }
    if deliver.checks.is_empty() {
        text.push_str(
            "  Checks:      NONE is configured for this project. Without a required check, the \
             proposal is never ready.\n               Add [[delegate.checks]] to the global \
             configuration file.\n",
        );
    } else {
        let _ = writeln!(
            text,
            "  Checks:      {}, in a sandboxed session",
            deliver.checks.len()
        );
        for check in &deliver.checks {
            let kind = if check.required {
                "required"
            } else {
                "optional"
            };
            let command = printable(&check.command.join(" "));
            let _ = writeln!(text, "    {} ({kind}): {command}", check.name);
        }
        if deliver.checks.iter().all(|check| !check.required) {
            text.push_str(
                "    No check is required, so the proposal is never ready. Set required = true for \
                 one of them.\n",
            );
        }
    }
    text.push_str(match proposal.authority {
        Some(_) => "  Publishing:  YOU AUTHORIZE IT WITH THIS START. The steps below show it.\n",
        None => "  Publishing:  off. bdm makes no push and no pull request.\n",
    });
}
