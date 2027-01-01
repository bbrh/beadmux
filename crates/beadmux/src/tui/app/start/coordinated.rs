//! The coordinated work of the start window (ARCHITECTURE 9.5): one run with a
//! coordinator for the selected epic, the selected bead or the picked beads. It
//! opens with the plan mode, the default goal, the default agent and the limits
//! of the settings. A limit can only go down. A deliver run never publishes
//! without a choice of the operator.

use beadmux_beads::{Bead, BeadId, BeadStatus};
use beadmux_core::delegate::deliver::PublishRemote;
use beadmux_core::delegate::{RunAgent, RunMode, RunScope, default_goal, scope_beads};
use beadmux_core::merged::host_branch;
use beadmux_core::start::{CoordinatedRequest, PublishChoice};
use tui_input::Input;

use super::{StartForm, Work};
use crate::delegate::{DeliverOptions, DeliverSource};
use crate::tui::app::delegate::{DELEGATE_OFF, DelegateCmd, NO_PICKS, SCOPE_CHANGED};
use crate::tui::app::{App, Cmd, Level};
use crate::tui::fields::cycle;

/// The issue type of an epic.
const EPIC_TYPE: &str = "epic";
/// Why no deliver run can start.
const NO_SOURCE: &str = "Deliver beads combines verified beads. It needs an implement run that \
    ended and has a verified bead.";

/// What `bdm` knows about the runs of the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunsState {
    NotRead,
    /// The window waits for the answer with this number.
    Reading(u64),
    /// No run is open.
    Ready,
    /// This run is not ended, so no other one can start.
    Open(String),
    Failed(String),
}

/// A field of the coordinated work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordinatedField {
    /// The preset: Plan, Implement or Deliver beads.
    Mode,
    /// Implement: the beads of the epic that stay out of the run.
    Exclude,
    /// Deliver: the implement run whose verified beads the run delivers.
    Source,
    /// The goal of the operator.
    Goal,
    /// Deliver: the base branch of the proposal.
    Base,
    /// The agent of the coordinator.
    Coordinator,
    /// Implement: one agent for all workers, or a profile for each bead.
    Profiles,
    /// The agent of the workers.
    Workers,
    /// Deliver: the agent of the reviews and of the checks.
    Reviews,
    /// The limit of workers at the same time.
    MaxWorkers,
    /// The limit of attempts for each bead.
    MaxAttempts,
    /// Deliver: off, or the remote that the run can publish to.
    Publishing,
    /// Deliver with publishing: the target branch of the pull request.
    Target,
}

impl CoordinatedField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mode => "Workflow",
            Self::Exclude => "Exclude",
            Self::Source => "Source run",
            Self::Goal => "Goal",
            Self::Base => "Base branch",
            Self::Coordinator => "Coordinator",
            Self::Profiles => "Profiles",
            Self::Workers => "Workers",
            Self::Reviews => "Reviews",
            Self::MaxWorkers => "Max workers",
            Self::MaxAttempts => "Max attempts",
            Self::Publishing => "Publishing",
            Self::Target => "Target branch",
        }
    }
}

/// The modes, in the order of the field.
pub const MODES: [RunMode; 3] = [RunMode::Plan, RunMode::Implement, RunMode::Deliver];

/// An agent that the form can select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormAgent {
    /// The id of the agent definition.
    pub id: String,
    /// The display name.
    pub name: String,
}

/// The values that only a deliver run has.
#[derive(Debug, Clone)]
pub struct DeliverForm {
    pub options: DeliverOptions,
    /// The index of the source run in the options.
    source: usize,
    /// The picked beads: the scope. `None`: each verified bead of the source.
    picked: Option<Vec<String>>,
    /// The base branch. Empty: the base of the options.
    base: Input,
    /// The index of the remote in the options. `None`: publishing is off.
    remote: Option<usize>,
    /// The target branch. Empty: the base branch.
    target: Input,
}

impl DeliverForm {
    fn new(options: DeliverOptions, picked: Option<Vec<String>>) -> Self {
        Self {
            options,
            source: 0,
            picked,
            base: Input::default(),
            remote: None,
            target: Input::default(),
        }
    }

    /// The source run with its number, from 1.
    pub fn source(&self) -> Option<(usize, &DeliverSource)> {
        let source = self.options.sources.get(self.source)?;
        Some((self.source + 1, source))
    }

    /// The remote that the run can publish to. `None`: publishing is off.
    pub fn remote(&self) -> Option<&PublishRemote> {
        self.options.remotes.get(self.remote?)
    }

    /// The scope of the run.
    fn scope(&self) -> RunScope {
        let verified = || self.source().map(|(_, source)| source.beads.clone());
        let beads = self.picked.clone().or_else(verified);
        RunScope {
            beads: beads.unwrap_or_default(),
            ..RunScope::default()
        }
    }

    /// The target branch of an empty target field: the base branch without
    /// the name of the remote. Empty when the base is not known.
    fn default_target(&self) -> String {
        let base = match self.base.value().trim() {
            "" => self.options.base.as_deref().unwrap_or_default(),
            base => base,
        };
        host_branch(base).to_owned()
    }

    fn publish(&self) -> Option<PublishChoice> {
        let target = self.target.value().trim();
        Some(PublishChoice {
            remote: self.remote()?.name.clone(),
            target: if target.is_empty() {
                self.default_target()
            } else {
                target.to_owned()
            },
        })
    }
}

/// The coordinated work of the start window.
#[derive(Debug, Clone)]
pub struct CoordinatedForm {
    pub mode: RunMode,
    /// The scope: the selected epic or bead, or the picked beads.
    pub scope: RunScope,
    /// The beads that an implement run can work on: all of them, and those
    /// that are not closed.
    pub counts: (usize, usize),
    /// The beads that the operator types to keep them out of the run.
    pub excluded: Input,
    /// The goal. Empty: the default goal of the mode.
    pub goal: Input,
    pub agents: Vec<FormAgent>,
    /// The index of the agent of the coordinator in `agents`.
    pub coordinator: usize,
    /// The index of the agent of the workers in `agents`.
    pub worker: usize,
    /// The configuration has a list of profiles. Without one, the form does
    /// not offer the choice of a profile for each bead.
    has_lists: bool,
    /// An implement run selects a profile for each bead. Each new form has
    /// `false`, and a change of the mode sets it again.
    route: bool,
    /// The index of the agent of the setting `agent.default`.
    default_agent: usize,
    pub max_workers: u8,
    pub max_attempts: u8,
    /// The settings `delegate.max_workers` and `delegate.max_attempts`: the
    /// largest values of the two limits.
    pub limits: (u8, u8),
    /// The picked beads of the scope. `None`: the scope is the selected bead.
    /// It can become empty, and then no run can start.
    picked: Option<Vec<String>>,
    /// The values of a deliver run. `None`: no deliver run can start.
    deliver: Option<DeliverForm>,
    /// The setting `delegate.enabled`.
    enabled: bool,
    pub runs: RunsState,
    /// The `bd` actor of the operator, which claims the beads of the run.
    pub claimant: String,
}

impl CoordinatedForm {
    /// Why no run can start with the present choices.
    pub fn problem(&self) -> Option<String> {
        if !self.enabled {
            return Some(DELEGATE_OFF.to_owned());
        }
        match &self.runs {
            RunsState::Open(id) => Some(format!(
                "The run {id} of this project is not ended, and a project has one at a time. Esc, \
                 then O shows it."
            )),
            RunsState::Failed(error) => Some(error.clone()),
            _ if self.picked.as_ref().is_some_and(Vec::is_empty) => Some(NO_PICKS.to_owned()),
            RunsState::Ready if self.mode == RunMode::Deliver && self.deliver.is_none() => {
                Some(NO_SOURCE.to_owned())
            }
            RunsState::Ready | RunsState::Reading(_) | RunsState::NotRead => None,
        }
    }

    /// True before the answer about the runs of the project.
    pub(super) fn waits(&self) -> bool {
        matches!(self.runs, RunsState::NotRead | RunsState::Reading(_))
    }

    /// The answer about the runs of the project. The publishing is off again, and
    /// the form does not keep the mode `Deliver`.
    pub(in crate::tui::app) fn on_runs(
        &mut self,
        open: Option<String>,
        claimant: String,
        options: Option<DeliverOptions>,
    ) {
        self.claimant = claimant;
        if self.mode == RunMode::Deliver {
            self.mode = RunMode::Plan;
        }
        self.deliver = options.map(|options| DeliverForm::new(options, self.picked.clone()));
        self.runs = open.map_or(RunsState::Ready, RunsState::Open);
    }

    /// The values of a deliver run, in the mode `Deliver`.
    pub fn delivers(&self) -> Option<&DeliverForm> {
        let deliver = self.deliver.as_ref();
        deliver.filter(|_| self.mode == RunMode::Deliver)
    }

    /// True for an implement run that selects a profile for each bead.
    pub fn routes(&self) -> bool {
        self.route && self.mode == RunMode::Implement
    }

    /// The scope of the run in the present mode.
    pub fn run_scope(&self) -> RunScope {
        match self.delivers() {
            Some(deliver) => deliver.scope(),
            None => self.scope.clone(),
        }
    }

    /// The input of the text field `field`, and the value that an empty
    /// input gives. `None`: the form has no such text field.
    pub fn text(&self, field: CoordinatedField) -> Option<(&Input, String)> {
        let deliver = self.delivers();
        match field {
            CoordinatedField::Goal => Some((&self.goal, self.default_goal())),
            CoordinatedField::Exclude => Some((&self.excluded, "no bead".to_owned())),
            CoordinatedField::Base => deliver.map(|deliver| {
                let base = deliver.options.base.clone();
                (&deliver.base, base.unwrap_or_default())
            }),
            CoordinatedField::Target => deliver.map(|d| (&d.target, d.default_target())),
            _ => None,
        }
    }

    /// The input of `field`, when it is a text field.
    pub(super) fn input(&mut self, field: CoordinatedField) -> Option<&mut Input> {
        let deliver = self.deliver.as_mut();
        match field {
            CoordinatedField::Goal => Some(&mut self.goal),
            CoordinatedField::Exclude => Some(&mut self.excluded),
            CoordinatedField::Base => deliver.map(|deliver| &mut deliver.base),
            CoordinatedField::Target => deliver.map(|deliver| &mut deliver.target),
            _ => None,
        }
    }

    /// The fields that decide what the run does.
    pub fn fields(&self) -> Vec<CoordinatedField> {
        let mut fields = vec![CoordinatedField::Mode];
        if let Some(deliver) = self.delivers() {
            fields.extend([CoordinatedField::Source, CoordinatedField::Publishing]);
            if deliver.remote.is_some() {
                fields.push(CoordinatedField::Target);
            }
        } else if self.mode == RunMode::Implement && self.scope.epic.is_some() {
            fields.push(CoordinatedField::Exclude);
        }
        fields
    }

    /// The fields with a default that fits most runs. A plan run has no worker.
    pub fn advanced_fields(&self) -> Vec<CoordinatedField> {
        let mut fields = vec![CoordinatedField::Goal];
        if self.mode == RunMode::Deliver {
            if self.deliver.is_some() {
                fields.push(CoordinatedField::Base);
            }
            fields.extend([
                CoordinatedField::Coordinator,
                CoordinatedField::Reviews,
                CoordinatedField::MaxAttempts,
            ]);
            return fields;
        }
        fields.push(CoordinatedField::Coordinator);
        if self.mode == RunMode::Implement {
            if self.has_lists {
                fields.push(CoordinatedField::Profiles);
            }
            if !self.route {
                fields.push(CoordinatedField::Workers);
            }
            fields.extend([CoordinatedField::MaxWorkers, CoordinatedField::MaxAttempts]);
        }
        fields
    }

    /// The goal that the run gets when the goal field is empty.
    pub fn default_goal(&self) -> String {
        default_goal(self.mode, &self.run_scope())
    }

    /// Selects the next or the previous value of `field`. The order wraps
    /// around.
    pub(super) fn change(&mut self, field: CoordinatedField, forward: bool) {
        let cycle = |index, count| cycle(index, count, forward);
        // A limit has the values 1 to the limit of the settings.
        let limit = |value: u8, max: u8| {
            let index = cycle(usize::from(value.saturating_sub(1)), usize::from(max));
            u8::try_from(index + 1).unwrap_or(max)
        };
        match field {
            CoordinatedField::Mode => {
                let modes = MODES;
                let index = modes.iter().position(|mode| *mode == self.mode);
                self.mode = modes[cycle(index.unwrap_or(0), modes.len())];
                // A change of the mode never keeps an authorization or the
                // choice of the profiles.
                self.route = false;
                if let Some(deliver) = &mut self.deliver {
                    deliver.remote = None;
                }
            }
            CoordinatedField::Source => {
                if let Some(deliver) = &mut self.deliver {
                    deliver.source = cycle(deliver.source, deliver.options.sources.len());
                }
            }
            // The first value is off, then the remotes.
            CoordinatedField::Publishing => {
                if let Some(deliver) = &mut self.deliver {
                    let index = deliver.remote.map_or(0, |remote| remote + 1);
                    let count = deliver.options.remotes.len() + 1;
                    deliver.remote = cycle(index, count).checked_sub(1);
                }
            }
            CoordinatedField::Coordinator => {
                self.coordinator = cycle(self.coordinator, self.agents.len());
            }
            CoordinatedField::Profiles => self.route = !self.route,
            CoordinatedField::Workers | CoordinatedField::Reviews => {
                self.worker = cycle(self.worker, self.agents.len());
            }
            CoordinatedField::MaxWorkers => {
                self.max_workers = limit(self.max_workers, self.limits.0)
            }
            CoordinatedField::MaxAttempts => {
                self.max_attempts = limit(self.max_attempts, self.limits.1);
            }
            CoordinatedField::Goal
            | CoordinatedField::Exclude
            | CoordinatedField::Base
            | CoordinatedField::Target => {}
        }
    }

    /// The agent choice for the index `index`. The default agent gives no
    /// id: the run uses the setting `agent.default`.
    fn agent(&self, index: usize) -> RunAgent {
        let agent = self
            .agents
            .get(index)
            .filter(|_| index != self.default_agent);
        RunAgent {
            agent: agent.map(|agent| agent.id.clone()),
            ..RunAgent::default()
        }
    }

    /// The start request of the form. A value that is the default gives
    /// `None`. A plan run gets no worker value.
    pub fn request(&self, size: (u16, u16)) -> CoordinatedRequest {
        let goal = self.goal.value().trim();
        let scope = self.run_scope();
        let deliver = self.delivers();
        let implement = self.mode == RunMode::Implement;
        // A plan run has no attempts and no other agent.
        let works = self.mode != RunMode::Plan;
        let lower = |used: bool, value: u8, max: u8| (used && value != max).then_some(value);
        let base = deliver.map(|deliver| deliver.base.value().trim());
        CoordinatedRequest {
            goal: (!goal.is_empty()).then(|| goal.to_owned()),
            excluded: match (implement, &scope.epic) {
                (true, Some(_)) => {
                    let ids = self.excluded.value().split([',', ' ']);
                    ids.filter(|id| !id.is_empty()).map(str::to_owned).collect()
                }
                _ => Vec::new(),
            },
            epic: scope.epic,
            beads: scope.beads,
            max_workers: lower(implement, self.max_workers, self.limits.0),
            max_attempts: lower(works, self.max_attempts, self.limits.1),
            source: deliver.and_then(|d| Some(d.source()?.1.run.clone())),
            base: base.filter(|base| !base.is_empty()).map(str::to_owned),
            publish: deliver.and_then(DeliverForm::publish),
            coordinator: self.agent(self.coordinator),
            worker: if works && !self.routes() {
                self.agent(self.worker)
            } else {
                RunAgent::default()
            },
            route_workers: self.routes(),
            size,
            ..CoordinatedRequest::new(self.mode)
        }
    }
}

fn bead_ids(beads: &[&Bead]) -> Vec<String> {
    let ids = beads.iter().map(|bead| bead.id.as_str().to_owned());
    ids.collect()
}

/// The scope of a run on `beads`. The first epic is the epic of the run.
fn run_scope(beads: &[&Bead]) -> RunScope {
    let epic = beads.iter().position(|bead| bead.issue_type == EPIC_TYPE);
    let mut beads = bead_ids(beads);
    RunScope {
        epic: epic.map(|index| beads.remove(index)),
        beads,
        excluded: Vec::new(),
    }
}

impl App {
    /// The coordinated work with the default values, for the picked beads, else
    /// for the bead `id`.
    pub(super) fn coordinated_form(&self, id: &BeadId, picked: bool) -> Option<CoordinatedForm> {
        let beads = match picked {
            true => self.picked_beads(),
            false => vec![self.tree.as_ref()?.bead(id)?],
        };
        let scope = run_scope(&beads);
        let counts = self.scope_counts(&scope);
        let agents = self.agents.iter();
        let agents: Vec<FormAgent> = agents
            .map(|agent| FormAgent {
                id: agent.id.clone(),
                name: agent.name.clone(),
            })
            .collect();
        let default_agent = agents
            .iter()
            .position(|agent| agent.id == self.default_agent)
            .unwrap_or(0);
        let settings = &self.project.delegate;
        Some(CoordinatedForm {
            mode: RunMode::Plan,
            scope,
            counts,
            excluded: Input::default(),
            goal: Input::default(),
            agents,
            coordinator: default_agent,
            worker: default_agent,
            has_lists: !self.project.routing.task_types().is_empty(),
            route: false,
            default_agent,
            max_workers: settings.max_workers,
            max_attempts: settings.max_attempts,
            limits: (settings.max_workers, settings.max_attempts),
            picked: picked.then(|| bead_ids(&beads)),
            deliver: None,
            enabled: settings.enabled,
            runs: RunsState::NotRead,
            claimant: String::new(),
        })
    }

    /// Reads the runs of the project when the operator first selects the
    /// coordinated work. It starts nothing.
    pub(super) fn read_runs(&mut self, form: &mut StartForm, cmds: &mut Vec<Cmd>) {
        let Some(team) = &mut form.coordinated else {
            return;
        };
        if form.work == Work::Coordinated && team.enabled && team.runs == RunsState::NotRead {
            self.delegate_requests += 1;
            team.runs = RunsState::Reading(self.delegate_requests);
            cmds.push(Cmd::Delegate(
                self.delegate_requests,
                DelegateCmd::Open(None),
            ));
        }
    }

    /// Removes the beads that are not picked now from the scope of the run. The
    /// other values stay. A plan that has such a bead goes away.
    pub(in crate::tui::app) fn sync_scope(&mut self, form: &mut StartForm) {
        let Some(team) = &mut form.coordinated else {
            return;
        };
        let is_picked = |id: &String| self.tree_state.is_picked(&BeadId::from(id.as_str()));
        let old = team.picked.as_ref();
        let Some(old) = old.filter(|old| !old.iter().all(is_picked)) else {
            return;
        };
        let mut chosen = self.picked_beads();
        chosen.retain(|bead| old.iter().any(|id| id == bead.id.as_str()));
        team.scope = run_scope(&chosen);
        team.counts = self.scope_counts(&team.scope);
        team.picked = Some(bead_ids(&chosen));
        if let Some(deliver) = &mut team.deliver {
            deliver.picked.clone_from(&team.picked);
        }
        if form.work == Work::Coordinated && form.drop_plan() {
            self.notice(Level::Warn, SCOPE_CHANGED.to_owned());
        }
    }

    /// The number of beads in the scope, and of those that are not closed.
    fn scope_counts(&self, scope: &RunScope) -> (usize, usize) {
        let tree = self.tree.as_ref();
        let all: Vec<Bead> = tree
            .map(|tree| tree.beads().cloned().collect())
            .unwrap_or_default();
        let in_scope = scope_beads(scope, &all);
        let open = in_scope
            .iter()
            .filter(|bead| bead.status != BeadStatus::Closed);
        (in_scope.len(), open.count())
    }
}
