//! The start window (`t`, ARCHITECTURE 9.5): one window that starts an
//! agent or a terminal on the selected row. The window opens with the
//! default values, so `t` then `Enter` starts the default agent.
//!
//! While some beads are picked (`space`), the window starts one agent on
//! each picked bead that has no live agent, all with the same values.
//!
//! The field `Work` selects another kind of work: a workflow, one step, or one
//! coordinated run. Such a start has two parts. `Enter` only makes the plan, and
//! `y` below the whole plan starts it. An agent alone needs no question.

mod coordinated;
mod question;
#[cfg(test)]
mod tests;
mod workflow;

use beadmux_beads::BeadId;
use beadmux_core::course::Fact;
use beadmux_core::finish::{AgentWork, Finish};
use beadmux_core::promote::{PromoteConfig, SessionPromotion, StartValues};
use beadmux_core::promoter::Outlook;
use beadmux_core::queue::{ConfirmedStage, check_bead};
use beadmux_core::routing::{
    AgentTraits, Complexity, KnownModels, NotChecked, Profile, ProfileCheck, ProfileError,
    ProfileStart,
};
use beadmux_core::runtime::session_name_for_branch;
use beadmux_core::terminal::TerminalDir;
use beadmux_core::worktree::{BRANCH_MAX, branch_from_text, default_branch, is_valid_branch_name};
use beadmux_core::{EffortChoice, ModelChoice, ModelEntry, session_name_for_bead};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::{Input, InputRequest};

pub use coordinated::{CoordinatedField, CoordinatedForm, DeliverForm, MODES, RunsState};
pub use question::{Reader, StartQuestion, workflow_text};
pub use workflow::WorkflowForm;

use super::delegate::READ_FIRST;
use super::prs::not_listed_text;
use super::task::StartTask;
use super::terminals::terminal_label;
use super::{
    AgentChoice, App, BeadTarget, Cmd, Level, ModelList, Overlay, PROJECT_ID, PrItem,
    review_number, skipped_start_text,
};
use crate::tui::course::{self, Issue, Window};
use crate::tui::fields::{choice_key, cycle, field_key, next_field};
use crate::tui::queue::{Add, Change, live_session};
use crate::tui::runs;
use crate::tui::start::{Event, Order, Request, Timing};
use crate::tui::{textarea, view};

/// The choices of an agent start. The default value starts with the settings
/// `agent.default`, `agent.worktree`, `agents.<id>.model` and
/// `agents.<id>.effort`, and with the first prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartChoice {
    /// `Some(true)`: a new worktree. `Some(false)`: the project root.
    /// `None`: the setting `agent.worktree`.
    pub worktree: Option<bool>,
    /// The agent id. `None`: the setting `agent.default`.
    pub agent: Option<String>,
    /// The branch of the new worktree, for example `bug/abc-123`. `None`:
    /// the default branch `bead/<id>`.
    pub branch: Option<String>,
    /// Start the agent without its first prompt.
    pub no_prompt: bool,
    /// The model of the agent. `None`: the setting `agents.<id>.model`.
    pub model: Option<ModelChoice>,
    /// The effort of the agent. `None`: the setting `agents.<id>.effort`.
    pub effort: Option<EffortChoice>,
    /// The promotion and the expected paths of the bead, for a new worktree
    /// (ARCHITECTURE 8.25, 8.26).
    pub values: StartValues,
    /// The operator saw the stage of the promotion in the window and
    /// confirmed it.
    pub stage_confirmed: bool,
    /// Start a project session without the lock of the project root
    /// (ARCHITECTURE 8.29).
    pub unlock: bool,
    /// The agent, the model and the effort are of a named profile.
    pub profile: bool,
}

/// The kind of work that the window starts on a bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// One agent on each bead, without a workflow.
    Agent,
    Workflow,
    /// One step alone, for example one check.
    Step,
    /// One coordinator for the scope.
    Coordinated,
}

impl Work {
    pub const ALL: [Self; 4] = [Self::Agent, Self::Workflow, Self::Step, Self::Coordinated];

    pub fn name(self) -> &'static str {
        match self {
            Self::Agent => "One agent",
            Self::Workflow => "Workflow",
            Self::Step => "One step",
            Self::Coordinated => "Coordinate",
        }
    }

    fn has_steps(self) -> bool {
        matches!(self, Self::Workflow | Self::Step)
    }
}

/// What the window shows.
#[derive(Debug, Clone)]
pub enum StartView {
    Form,
    /// The executor makes the plan of `order`. `id` is the number of its answer.
    Reading {
        id: u64,
        order: Box<Order>,
    },
    /// The plan waits for `y` or `n`.
    Question(Box<StartQuestion>),
    /// The start of the accepted plan runs.
    Starting(u64),
}

/// A field of the start window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartField {
    /// The agent or the terminal.
    Start,
    Work,
    /// The definition of the workflow or of the step.
    Workflow,
    /// A start value of the definition.
    Value(Fact),
    /// Real work or a simulation.
    Run,
    /// The remote that a workflow can publish to.
    Remote,
    /// Permit each file, or only some of them.
    AnyPath,
    /// The permitted files.
    Paths,
    /// Later commits can update the remote branch.
    Updates,
    /// Accept each commit of the start commit.
    History,
    /// Now, or through the queue.
    When,
    /// Shows the fields whose defaults fit most starts.
    Advanced,
    /// A field of the coordinated run.
    Team(CoordinatedField),
    /// The type of the task, for the recommendation of a profile
    /// (ARCHITECTURE 8.37). Only when the operator turned the mode on.
    Task,
    /// The complexity of the task. Only when a type is selected.
    Complexity,
    /// The profile that gives the agent, the model and the effort together
    /// (ARCHITECTURE 8.36). Only when the project has one.
    Profile,
    /// The model of an agent that can get a model.
    Model,
    /// The effort of an agent or of a model that has effort levels.
    Effort,
    /// A new worktree or the project root for an agent, the directory of a
    /// terminal.
    Directory,
    /// The branch of an agent on a bead with a new worktree.
    Branch,
    /// The stage of the finished work of a bead with a new worktree, when a
    /// feature branch or a stage applies to the bead (ARCHITECTURE 8.25).
    Promote,
    /// The first prompt of an agent, or no prompt.
    Prompt,
    /// If a project session can change the files in the project root.
    Files,
}

impl StartField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Work => "Work",
            Self::Workflow => "Steps of",
            Self::Value(fact) => workflow::fact_label(fact),
            Self::Run => "Run as",
            Self::Remote => "Push to",
            Self::AnyPath => "Each file",
            Self::Paths => "Files",
            Self::Updates => "Updates",
            Self::History => "History",
            Self::When => "When",
            Self::Advanced => "Advanced",
            Self::Team(field) => field.label(),
            Self::Task => "Task",
            Self::Complexity => "Complexity",
            Self::Profile => "Profile",
            Self::Model => "Model",
            Self::Effort => "Effort",
            Self::Directory => "Directory",
            Self::Branch => "Branch",
            Self::Promote => "Finish at",
            Self::Prompt => "Prompt",
            Self::Files => "Files",
        }
    }
}

/// The row of the start window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartRow {
    Bead,
    /// The project section: an agent is a project session (ARCHITECTURE
    /// 8.12). It always runs in the project root, without a prompt.
    Project,
    /// A pull request: an agent is a review agent (ARCHITECTURE 8.17). It
    /// always runs in a new worktree.
    Review,
    /// The picked beads: one agent on each bead. The window has no
    /// terminal, and no branch field, because each worktree gets the
    /// default branch of its bead.
    Picked,
    /// A Linear issue from the workflow editor. Only a workflow starts on it.
    Linear,
}

/// A choice of the model field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelOption<'a> {
    /// The value for the agent. `None`: the default of the agent.
    pub value: Option<&'a str>,
    /// The name in the window.
    pub name: &'a str,
    /// A short text about the model.
    pub description: Option<&'a str>,
}

impl<'a> ModelOption<'a> {
    const DEFAULT: ModelOption<'static> = ModelOption {
        value: None,
        name: "Default",
        description: None,
    };

    fn of(entry: &'a ModelEntry) -> Self {
        Self {
            value: Some(&entry.value),
            name: &entry.name,
            description: entry.description.as_deref(),
        }
    }

    /// True when the name or the value contains each word of `filter`. The
    /// words have lowercase letters.
    fn matches(&self, filter: &[String]) -> bool {
        let name = self.name.to_lowercase();
        let value = self.value.unwrap_or_default().to_lowercase();
        let has = |word: &String| name.contains(word) || value.contains(word);
        filter.iter().all(has)
    }
}

/// The profile that the operator chose, and the values that it gave to the
/// window. With other values in the window, the profile does not apply.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChosenProfile {
    /// The index in [`StartForm::profiles`].
    index: usize,
    start: usize,
    model: Option<String>,
    level: Option<String>,
}

/// The state of the start window.
#[derive(Debug, Clone)]
pub struct StartForm {
    /// The row key: a bead id, [`PROJECT_ID`] or a review key. With
    /// `picked`: the first bead of the start when the window opened.
    pub bead: BeadId,
    /// The title of the bead or of the pull request.
    pub title: String,
    /// The picked beads of the start ([`App::sync_dialog_picks`]). `None`:
    /// the window starts on the row `bead`.
    pub picked: Option<BeadTarget>,
    pub field: StartField,
    /// The agents of [`App::agents`].
    pub agents: Vec<AgentChoice>,
    /// The index of the agent in `agents`. The index after the last agent is
    /// the terminal.
    pub start: usize,
    /// The value of `start` that the setting `agent.default` gives.
    start_default: usize,
    /// The profiles that the project can use, in the order of their names.
    pub profiles: Vec<(String, Profile)>,
    chosen: Option<ChosenProfile>,
    /// The task for the recommendation. `None`: the window shows none.
    pub task: Option<StartTask>,
    /// The selected model. `None`: the default of the agent.
    pub model: Option<String>,
    /// The text filter of the model field. It is empty while another field
    /// is active.
    pub filter: Input,
    /// The effort level that the setting or the operator gives. `None`: the
    /// default of the agent. The selected model can have other levels, so
    /// [`StartForm::effort`] gives the selected choice. The level stays
    /// here, so it comes back with a model that has it.
    level: Option<String>,
    /// An agent on a bead runs in a new worktree, else in the project root.
    pub worktree: bool,
    /// The value of `worktree` that the setting `agent.worktree` gives.
    worktree_default: bool,
    /// The directories of a terminal: the project root, then the worktrees
    /// of the agent sessions of the row.
    pub dirs: Vec<TerminalDir>,
    /// The index of the directory of a terminal in `dirs`.
    pub dir: usize,
    /// The branch of the new worktree. Empty: the default branch.
    pub branch: Input,
    /// The default branch `bead/<id>`, the hint of the branch field.
    pub default_branch: String,
    /// The promotion and the expected paths of the bead for a new worktree,
    /// as the window shows them, or why the start is not possible.
    pub values: Result<StartValues, String>,
    /// The operator chose the stage of the promotion: the start confirms it.
    /// Else the session gets the stage `none`. An agent can write the stage
    /// of the bead, so the window does not choose it.
    pub promote: bool,
    /// The holds of the stage that `bdm` can see now. `None`: it reads them, or
    /// the bead has no stage.
    pub outlook: Option<Outlook>,
    /// The rules for the plan ([`StartForm::finish`]).
    promote_config: PromoteConfig,
    /// The agent gets its first prompt.
    pub prompt: bool,
    /// A project session starts without the lock of the project root. Each
    /// window opens with the lock.
    pub unlock: bool,
    pub view: StartView,
    pub work: Work,
    pub when: Timing,
    /// The window shows the fields of `Advanced`.
    pub advanced: bool,
    /// `None`: the row is no bead and no Linear issue.
    pub workflow: Option<WorkflowForm>,
    /// `None`: as for `workflow`, and also for a Linear issue.
    pub coordinated: Option<Box<CoordinatedForm>>,
    /// The stage of each picked bead. Only the queue can use them.
    pub stages: Vec<(BeadId, Result<StartValues, String>)>,
    /// Why the work of `Workflow`, `One step` and `Coordinate` and an add to the
    /// queue cannot start.
    pub problems: Vec<String>,
    /// The first row after `PgUp` or `PgDn`. `None`: the active field decides.
    pub scroll: Option<usize>,
    /// The workflow editor that opened the window. `Esc` goes back to it.
    editor: Option<Box<Window>>,
    /// The runs that opened the window. `Esc` and an add to the queue go back to
    /// them.
    pub(super) back: Option<Box<runs::Window>>,
}

impl StartForm {
    pub fn row(&self) -> StartRow {
        if self.is_linear() {
            StartRow::Linear
        } else if self.picked.is_some() {
            StartRow::Picked
        } else if self.bead == PROJECT_ID {
            StartRow::Project
        } else if review_number(&self.bead).is_some() {
            StartRow::Review
        } else {
            StartRow::Bead
        }
    }

    fn is_linear(&self) -> bool {
        let issue = self.workflow.as_ref().map(|workflow| &workflow.issue);
        matches!(issue, Some(Issue::Linear(_)))
    }

    /// True when the window can start more than an agent or a terminal.
    fn has_work(&self) -> bool {
        self.coordinated.is_some() && !(self.work == Work::Agent && self.terminal())
    }

    /// True when `Advanced` hides some fields.
    pub fn collapses(&self) -> bool {
        self.has_work() || self.is_linear()
    }

    /// The workflow part, when the window starts a workflow or a step.
    pub fn steps(&self) -> Option<&WorkflowForm> {
        self.workflow.as_ref().filter(|_| self.work.has_steps())
    }

    /// The coordinated part, when the window starts such a run.
    pub fn team(&self) -> Option<&CoordinatedForm> {
        let team = self.coordinated.as_deref();
        team.filter(|_| self.work == Work::Coordinated)
    }

    /// True for a start through the queue. A simulation and a coordinated run
    /// cannot wait.
    pub fn queues(&self) -> bool {
        let can_wait = match self.work {
            Work::Agent => self.has_work(),
            Work::Workflow | Work::Step => self.steps().is_some_and(|steps| !steps.simulates),
            Work::Coordinated => false,
        };
        self.when == Timing::Queue && can_wait
    }

    /// The saved workflows, for the window and for the editor behind it.
    pub(super) fn on_library(&mut self, found: &Result<course::Found, String>) {
        if let Some(steps) = &mut self.workflow {
            let library = found.as_ref().map(|found| found.library.clone());
            steps.on_library(library.map_err(Clone::clone));
        }
        if let Some(editor) = &mut self.editor {
            editor.on_loaded(found.clone());
        }
    }

    /// Goes back to the form when a plan is on the way or on the screen. The
    /// accepted plan of a start that runs stays.
    fn drop_plan(&mut self) -> bool {
        let drops = matches!(
            self.view,
            StartView::Reading { .. } | StartView::Question(_)
        );
        if drops {
            self.view = StartView::Form;
        }
        drops
    }

    /// The agent that the window starts. `None`: a terminal.
    pub fn agent(&self) -> Option<&AgentChoice> {
        self.agents.get(self.start)
    }

    /// True when the field `Start` has the choice `Terminal`. The picked
    /// beads get only agents.
    pub fn has_terminal(&self) -> bool {
        self.row() != StartRow::Picked
    }

    /// True when the field `Directory` has the choices of an agent on a
    /// bead: a new worktree or the project root.
    fn chooses_worktree(&self) -> bool {
        matches!(self.row(), StartRow::Bead | StartRow::Picked)
    }

    /// True when the window starts a terminal.
    pub fn terminal(&self) -> bool {
        self.agent().is_none()
    }

    /// The fields that the window shows, in their order.
    pub fn fields(&self) -> Vec<StartField> {
        let mut fields = self.main_fields();
        let rest = self.advanced_fields();
        if !self.collapses() {
            fields.extend(rest);
        } else if !rest.is_empty() {
            fields.push(StartField::Advanced);
            if self.advanced {
                fields.extend(rest);
            }
        }
        fields
    }

    fn main_fields(&self) -> Vec<StartField> {
        if !self.collapses() {
            return vec![StartField::Start];
        }
        let mut fields = Vec::new();
        if self.work == Work::Agent {
            fields.push(StartField::Start);
        }
        if !self.is_linear() {
            fields.push(StartField::Work);
        }
        if let Some(steps) = self.steps() {
            fields.extend(steps.fields(self.work == Work::Step));
            if !steps.simulates && !self.is_linear() {
                fields.push(StartField::When);
            }
        }
        if let Some(team) = self.team() {
            fields.extend(team.fields().into_iter().map(StartField::Team));
        }
        if self.work == Work::Agent {
            fields.push(StartField::When);
            if self.has_stage_field() {
                fields.push(StartField::Promote);
            }
        }
        fields
    }

    /// True when the field `Finish at` has a choice.
    fn has_stage_field(&self) -> bool {
        match self.row() {
            StartRow::Picked => self.queues() && self.has_stages(),
            _ => self.has_branch() && self.values != Ok(StartValues::default()),
        }
    }

    fn has_stages(&self) -> bool {
        let values = self
            .stages
            .iter()
            .filter_map(|(_, values)| values.as_ref().ok());
        let mut stages = values.filter_map(|values| values.promotion.as_ref());
        stages.any(|stage| !stage.is_none())
    }

    fn advanced_fields(&self) -> Vec<StartField> {
        if let Some(steps) = self.steps() {
            return steps.advanced_fields(self.work == Work::Step);
        }
        if let Some(team) = self.team() {
            let fields = team.advanced_fields().into_iter();
            return fields.map(StartField::Team).collect();
        }
        // The queue starts with the settings.
        if self.queues() {
            return Vec::new();
        }
        let mut fields = Vec::new();
        if let Some(task) = self.task.as_ref().filter(|_| !self.terminal()) {
            fields.push(StartField::Task);
            if task.kind.is_some() {
                fields.push(StartField::Complexity);
            }
        }
        if !self.profiles.is_empty() && !self.terminal() {
            fields.push(StartField::Profile);
        }
        if self.agent().is_some_and(|agent| agent.takes_model) {
            fields.push(StartField::Model);
        }
        if !self.efforts().is_empty() {
            fields.push(StartField::Effort);
        }
        fields.push(StartField::Directory);
        if self.terminal() {
            return fields;
        }
        if self.has_branch() {
            fields.push(StartField::Branch);
        }
        fields.push(match self.row() {
            StartRow::Project => StartField::Files,
            _ => StartField::Prompt,
        });
        fields
    }

    /// Selects `field`, also when `Advanced` hides it.
    pub(super) fn select_field(&mut self, field: StartField) {
        self.advanced |= self.collapses() && self.advanced_fields().contains(&field);
        self.scroll = None;
        self.field = field;
    }

    /// Selects the agent or the terminal with this index. The model and the
    /// effort go back to the settings of the agent.
    fn select_start(&mut self, start: usize) {
        self.start = start;
        self.model = self.agent().and_then(|agent| agent.model.clone());
        self.level = self.agent().and_then(|agent| agent.effort.clone());
    }

    /// Selects the profile with this index, and gives its three values to the
    /// window. `None` selects no profile: the default agent with its
    /// settings. A profile of an unknown agent changes no other field, and
    /// the window does not start it.
    pub(super) fn select_profile(&mut self, index: Option<usize>) {
        let Some((index, (_, profile))) = index.and_then(|i| Some((i, self.profiles.get(i)?)))
        else {
            self.chosen = None;
            self.select_start(self.start_default);
            return;
        };
        if let Some(start) = self.agents.iter().position(|a| a.id == profile.agent) {
            let value = |text: &String| Some(text.clone()).filter(|text| !text.is_empty());
            self.start = start;
            self.model = value(&profile.model);
            self.level = value(&profile.effort);
        }
        self.chosen = Some(ChosenProfile {
            index,
            start: self.start,
            model: self.model.clone(),
            level: self.level.clone(),
        });
    }

    /// True when the window has the values that the chosen profile gave.
    fn keeps(&self, chosen: &ChosenProfile) -> bool {
        (self.start, &self.model, &self.level) == (chosen.start, &chosen.model, &chosen.level)
    }

    /// The index of the profile that the start uses. `None`: no profile, or
    /// the operator changed one of its values.
    pub fn profile_index(&self) -> Option<usize> {
        let chosen = self.chosen.as_ref()?;
        self.keeps(chosen).then_some(chosen.index)
    }

    /// The profile that the start uses.
    pub fn profile(&self) -> Option<&(String, Profile)> {
        self.profiles.get(self.profile_index()?)
    }

    /// The name of the chosen profile that does not apply, because the
    /// operator changed the agent, the model or the effort after it.
    pub fn left_profile(&self) -> Option<&str> {
        let chosen = self.chosen.as_ref().filter(|chosen| !self.keeps(chosen))?;
        self.profiles
            .get(chosen.index)
            .map(|(name, _)| name.as_str())
    }

    /// The definition and the model list of the agent of `profile`, for its
    /// check.
    pub(super) fn profile_agent(
        &self,
        profile: &Profile,
    ) -> (Option<AgentTraits<'_>>, KnownModels<'_>) {
        match self.agents.iter().find(|agent| agent.id == profile.agent) {
            Some(agent) => (Some(agent.traits()), agent.models.known()),
            None => (None, Err(NotChecked::NoModelList)),
        }
    }

    /// The check of the profile that the start uses.
    pub fn profile_check(&self) -> Option<ProfileCheck> {
        let (_, profile) = self.profile()?;
        let (agent, models) = self.profile_agent(profile);
        Some(profile.check(agent, models))
    }

    /// The start with the profile, or why the profile cannot start.
    fn profile_start(&self) -> Option<Result<ProfileStart, ProfileError>> {
        let (name, profile) = self.profile()?;
        let (agent, models) = self.profile_agent(profile);
        Some(profile.start(name, agent, models))
    }

    /// The choices of the model field: the default, the setting
    /// `agents.<id>.model` and the model of the chosen profile when the list
    /// does not have them, then the list of the agent CLI. With a filter, only the choices that match it.
    pub fn models(&self) -> Vec<ModelOption<'_>> {
        let Some(agent) = self.agent().filter(|agent| agent.takes_model) else {
            return Vec::new();
        };
        let entries = agent.models.entries();
        let missing = |model: &&str| entries.iter().all(|entry| entry.value != *model);
        let setting = agent.model.as_deref().filter(missing);
        let chosen = self.chosen.as_ref().filter(|p| p.start == self.start);
        let of_profile = chosen
            .and_then(|chosen| chosen.model.as_deref())
            .filter(missing)
            .filter(|model| setting != Some(*model));
        let filter: Vec<String> = self
            .filter
            .value()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        std::iter::once(ModelOption::DEFAULT)
            .chain(
                setting
                    .into_iter()
                    .chain(of_profile)
                    .map(|model| ModelOption {
                        value: Some(model),
                        name: model,
                        description: None,
                    }),
            )
            .chain(entries.iter().map(ModelOption::of))
            .filter(|option| option.matches(&filter))
            .collect()
    }

    /// Selects the first match when the filter hides the selected model.
    /// Without a match, the selected model stays.
    pub(super) fn follow_filter(&mut self) {
        let models = self.models();
        let hidden = models
            .iter()
            .all(|option| option.value != self.model.as_deref());
        if hidden && let Some(first) = models.first() {
            self.model = first.value.map(str::to_owned);
        }
    }

    /// The effort levels that the list of the agent CLI gives for the
    /// selected model. `None`: the list does not tell them.
    fn model_efforts(&self) -> Option<&[String]> {
        let model = self.model.as_deref()?;
        let entries = self.agent()?.models.entries();
        let entry = entries.iter().find(|entry| entry.value == model)?;
        entry.efforts.as_deref()
    }

    /// The levels of the effort field: the levels of the selected model,
    /// else the levels of the agent definition. Empty: no effort field.
    pub fn efforts(&self) -> &[String] {
        match self.agent() {
            Some(agent) if !agent.efforts.is_empty() => {
                self.model_efforts().unwrap_or(&agent.efforts)
            }
            _ => &[],
        }
    }

    /// The index of the selected effort: 0 is the default of the agent, then
    /// come the levels. A level that the selected model does not have gives
    /// the default. `None`: a terminal, or the setting `agents.<id>.effort`
    /// has a level that the agent does not have and the operator did not
    /// select an effort, or no list has the level of the profile.
    pub fn effort(&self) -> Option<usize> {
        let agent = self.agent()?;
        let Some(level) = &self.level else {
            return Some(0);
        };
        match self.efforts().iter().position(|l| l == level) {
            Some(index) => Some(index + 1),
            None if self.profile_index().is_some() => None,
            None if self.model_efforts().is_none() && agent.effort.as_ref() == Some(level) => None,
            None => Some(0),
        }
    }

    /// Selects the next or the previous field. The order wraps around. The
    /// filter of the model field goes away with the field.
    fn step(&mut self, forward: bool) {
        self.filter.reset();
        let fields = self.fields();
        self.field = next_field(&fields, self.field, forward);
    }

    /// Selects the next or the previous value of the active field. The
    /// order wraps around.
    fn change(&mut self, forward: bool) {
        let cycle = |index, count| cycle(index, count, forward);
        let single = self.work == Work::Step;
        match self.field {
            StartField::Work => {
                let at = Work::ALL.iter().position(|work| *work == self.work);
                self.work = Work::ALL[cycle(at.unwrap_or(0), Work::ALL.len())];
                self.promote = false;
            }
            StartField::When => {
                self.when = match self.when {
                    Timing::Now => Timing::Queue,
                    Timing::Queue => Timing::Now,
                };
                self.promote = false;
            }
            StartField::Advanced => self.advanced = !self.advanced,
            StartField::Team(field) => {
                if let Some(team) = &mut self.coordinated {
                    team.change(field, forward);
                }
            }
            field @ (StartField::Workflow
            | StartField::Value(_)
            | StartField::Run
            | StartField::Remote
            | StartField::AnyPath
            | StartField::Paths
            | StartField::Updates
            | StartField::History) => {
                if let Some(steps) = &mut self.workflow {
                    steps.change(field, single, forward);
                }
            }
            StartField::Start => {
                let count = self.agents.len() + usize::from(self.has_terminal());
                self.select_start(cycle(self.start, count));
            }
            StartField::Task => {
                if let Some(task) = &mut self.task {
                    let index = task.kind.map_or(0, |index| index + 1);
                    task.kind = cycle(index, task.types.len() + 1).checked_sub(1);
                }
            }
            StartField::Complexity => {
                if let Some(task) = &mut self.task {
                    task.complexity = match task.complexity {
                        Complexity::Routine => Complexity::Complex,
                        Complexity::Complex => Complexity::Routine,
                    };
                }
            }
            StartField::Profile => {
                let index = self.profile_index().map_or(0, |index| index + 1);
                let next = cycle(index, self.profiles.len() + 1);
                self.select_profile(next.checked_sub(1));
            }
            StartField::Model => {
                let models = self.models();
                let selected = |option: &ModelOption| option.value == self.model.as_deref();
                if let Some(index) = models.iter().position(selected)
                    && let Some(next) = models.get(cycle(index, models.len()))
                {
                    self.model = next.value.map(str::to_owned);
                }
            }
            StartField::Effort => {
                let levels = self.efforts();
                let index = match self.effort() {
                    Some(index) => cycle(index, levels.len() + 1),
                    None if forward => 0,
                    None => levels.len(),
                };
                let level = index.checked_sub(1).and_then(|index| levels.get(index));
                self.level = level.cloned();
            }
            StartField::Directory if self.terminal() => {
                self.dir = cycle(self.dir, self.dirs.len());
            }
            StartField::Directory if self.chooses_worktree() => {
                self.worktree = !self.worktree;
            }
            StartField::Promote => self.promote = !self.promote,
            StartField::Prompt => self.prompt = !self.prompt,
            StartField::Files => self.unlock = !self.unlock,
            StartField::Directory | StartField::Branch => {}
        }
    }

    /// True when the window has the branch field: an agent on a bead with
    /// a new worktree. The worktree of a review has no branch.
    pub fn has_branch(&self) -> bool {
        let worktree = match self.queues() {
            true => self.worktree_default,
            false => self.worktree,
        };
        self.work == Work::Agent && !self.terminal() && self.row() == StartRow::Bead && worktree
    }

    /// The input of a text field that has no rule for its characters.
    pub(super) fn plain_input(&mut self) -> Option<&mut Input> {
        match self.field {
            StartField::Team(field) => self.coordinated.as_mut()?.input(field),
            field => self.workflow.as_mut()?.input(field),
        }
    }

    /// True when the letters go into the text of the active field.
    pub fn types(&self) -> bool {
        match self.field {
            StartField::Team(field) => self.team().is_some_and(|team| team.text(field).is_some()),
            StartField::Value(_) | StartField::Remote | StartField::Paths => true,
            _ => false,
        }
    }

    /// The stage of the bead that the operator can confirm in this window.
    fn stage(&self) -> Option<&SessionPromotion> {
        self.stage_of_bead().filter(|_| self.has_branch())
    }

    fn stage_of_bead(&self) -> Option<&SessionPromotion> {
        let found = self.values.as_ref().ok()?.promotion.as_ref();
        found.filter(|found| !found.is_none())
    }

    /// Where the work stops with the choices of the window. `None`: the row is
    /// no bead, or the holds of the chosen stage are not known yet.
    pub fn finish(&self) -> Option<Finish> {
        if self.row() != StartRow::Bead || self.work != Work::Agent || self.terminal() {
            return None;
        }
        let stage = self.stage();
        let local = stage.map(|stage| stage.clone().without_stage());
        let (stage, outlook) = match stage.filter(|_| self.promote) {
            Some(stage) => (Some(stage), self.outlook.as_ref()?),
            None => (local.as_ref(), &Outlook::default()),
        };
        let branch = match self.typed_branch() {
            "" => &self.default_branch,
            branch => branch,
        };
        let paths = self.values.as_ref().ok()?.paths.as_ref();
        let work = AgentWork {
            bead: self.bead.as_str(),
            branch: self.has_branch().then_some(branch),
            promotion: stage,
            paths,
            outlook,
        };
        Some(Finish::of_agent(&self.promote_config, &work))
    }

    /// The branch that the operator typed, without spaces at the ends.
    /// Empty: the default branch. The queue takes no branch, so the text that
    /// its window hides has no effect there.
    fn typed_branch(&self) -> &str {
        match self.queues() {
            true => "",
            false => self.branch.value().trim(),
        }
    }

    /// The session name and the worktree directory that the start gives,
    /// without the suffix `-<n>` of a second session. A branch that is not
    /// valid gives `None`.
    pub fn session_name(&self) -> Option<String> {
        match self.typed_branch() {
            "" => Some(session_name_for_bead(self.bead.as_str())),
            branch if branch == self.default_branch => {
                Some(session_name_for_bead(self.bead.as_str()))
            }
            branch if is_valid_branch_name(branch) => Some(session_name_for_branch(branch)),
            _ => None,
        }
    }

    /// What the executor must plan. `None`: `Enter` needs no plan, or the
    /// values are not complete.
    fn order(&self, size: (u16, u16)) -> Option<Order> {
        use beadmux_core::start::Request as Start;
        let work = match self.work {
            Work::Agent => return None,
            Work::Workflow | Work::Step => Start::Workflow(self.steps()?.request()?),
            Work::Coordinated => Start::Coordinated(Box::new(self.team()?.request(size))),
        };
        let timing = match self.queues() {
            true => Timing::Queue,
            false => Timing::Now,
        };
        Some(Order { work, timing })
    }

    /// Types a key into the branch field.
    fn type_branch(&mut self, key: KeyEvent) {
        if let KeyCode::Char(c) = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.insert_branch(&c.to_string());
            return;
        }
        textarea::edit(&mut self.branch, key);
    }

    /// Inserts the characters of `text` that a branch name can have (ASCII
    /// letters, digits, `-`, `_`, `.` and `/`), up to [`BRANCH_MAX`]
    /// characters. A space becomes `-`. The other characters do not go in.
    pub(super) fn insert_branch(&mut self, text: &str) {
        let text = branch_from_text(text);
        for c in text.chars().filter(|c| is_branch_char(*c)) {
            if self.branch.value().chars().count() >= BRANCH_MAX {
                break;
            }
            self.branch.handle(InputRequest::InsertChar(c));
        }
    }

    /// Types a key into the filter of the model field.
    fn type_filter(&mut self, key: KeyEvent) {
        textarea::edit(&mut self.filter, key);
        self.follow_filter();
    }

    /// True when no model matches the filter of the model field.
    fn filter_fails(&self) -> bool {
        self.field == StartField::Model && self.models().is_empty()
    }

    /// The model that the operator selected. The setting gives `None`: the
    /// start uses the setting, and thus reports a setting that is not valid.
    fn model_choice(&self) -> Option<ModelChoice> {
        let agent = self.agent()?;
        if self.model == agent.model {
            return None;
        }
        Some(match &self.model {
            Some(model) => ModelChoice::Model(model.clone()),
            None => ModelChoice::NoFlag,
        })
    }

    /// The effort that the operator selected. The setting gives `None`: the
    /// start uses the setting, and thus reports a level that the agent does
    /// not have. A level of the model list does not need that check.
    fn effort_choice(&self) -> Option<EffortChoice> {
        let agent = self.agent()?;
        let level = match self.effort()? {
            0 => return agent.effort.as_ref().map(|_| EffortChoice::NoFlag),
            index => self.efforts().get(index - 1)?,
        };
        if self.model_efforts().is_some() {
            Some(EffortChoice::ModelLevel(level.clone()))
        } else if agent.effort.as_ref() == Some(level) {
            None
        } else {
            Some(EffortChoice::Level(level.clone()))
        }
    }

    /// The choices of an agent start. A model, an effort, a directory or a
    /// branch that is the default value gives `None`. A profile always gives
    /// its three values, so no setting can replace one.
    fn choice(&self) -> StartChoice {
        let worktree = (self.chooses_worktree() && self.worktree != self.worktree_default)
            .then_some(self.worktree);
        let branch = self.typed_branch();
        let branch = (self.has_branch() && !branch.is_empty() && branch != self.default_branch)
            .then(|| branch.to_owned());
        let values = self.values.clone().ok().filter(|_| self.has_branch());
        let values = values.unwrap_or_default();
        let start = self.profile_start();
        let profile = matches!(start, Some(Ok(_)));
        let (agent, model, effort) = match start {
            Some(Ok(start)) => (Some(start.agent), Some(start.model), Some(start.effort)),
            _ => {
                let agent = self.agent().map(|agent| agent.id.clone());
                (agent, self.model_choice(), self.effort_choice())
            }
        };
        StartChoice {
            worktree,
            agent,
            branch,
            no_prompt: !self.prompt && self.row() != StartRow::Project,
            model,
            effort,
            stage_confirmed: self.promote && values.promotion.is_some(),
            values,
            unlock: self.unlock,
            profile,
        }
    }
}

/// The message for a start with a profile before the model list is there.
const PROFILE_WAITS: &str =
    "bdm loads the model list to check the profile. Press Enter again in a moment.";

/// The message for a chosen stage before its plan is there.
const PLAN_WAITS: &str = "bdm reads the branches for the plan. Press Enter again in a moment.";

/// The message for a coordinated run before the runs of the project are read.
const RUNS_WAIT: &str = "bdm reads the runs of the project. Press Enter again in a moment.";

/// The message when the bead of the window changed before the yes.
const BEAD_CHANGED: &str = "The bead changed, so nothing started. Press Enter for a new plan.";

/// The message of an add while the last change of the queue runs.
const QUEUE_WAITS: &str = "The last change of the queue still runs. Press the key again.";

/// True for a character of a branch name that the operator can choose.
fn is_branch_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
}

impl App {
    /// `t`: opens the start window for the picked beads, else for the
    /// selected row.
    pub(super) fn open_start(&mut self, cmds: &mut Vec<Cmd>) {
        if self.picked_count() == 0 {
            self.open_start_form(cmds);
            return;
        }
        if !self.require_tmux() {
            return;
        }
        let Some(target) = self.picked_start_target() else {
            return;
        };
        if let Some(first) = target.ids().first().cloned() {
            self.show_start_form(first, String::new(), Some(target), Work::Agent, cmds);
        }
    }

    /// `+` in the runs: the start window with `When` on the queue, for
    /// the picked beads, else for [`App::queue_bead`].
    pub(super) fn open_queue_start(&mut self, cmds: &mut Vec<Cmd>) {
        if self.picked_count() > 0 {
            self.open_start(cmds);
        } else if let Some(bead) = self.queue_bead() {
            let (id, title) = (bead.id.clone(), bead.title.clone());
            if self.require_tmux() {
                self.show_start_form(id, title, None, Work::Agent, cmds);
            }
        } else {
            let text = "Select a bead in the tree, or pick beads with space.";
            self.flash(Level::Info, text);
        }
        if let Some(Overlay::StartForm(form)) = &mut self.overlay {
            form.when = Timing::Queue;
        }
        self.sync_start();
    }

    /// Opens the window on `Coordinate`, for the picked beads, else for the bead
    /// `id`. Returns false when no such bead is there.
    pub(super) fn open_coordinated(&mut self, id: Option<&str>, cmds: &mut Vec<Cmd>) -> bool {
        let picked = self.picked_beads().first().map(|bead| bead.id.clone());
        let has_picks = picked.is_some();
        let id = picked.or_else(|| id.map(BeadId::from));
        let tree = self.tree.as_ref();
        let Some(bead) = id.and_then(|id| tree.and_then(|tree| tree.bead(&id))) else {
            return false;
        };
        let (id, title) = (bead.id.clone(), bead.title.clone());
        let picked = has_picks.then(|| self.picks_for_start());
        self.show_start_form(id, title, picked, Work::Coordinated, cmds);
        if let Some(Overlay::StartForm(form)) = &mut self.overlay {
            form.field = StartField::Work;
        }
        self.sync_start();
        true
    }

    /// `t` in the workflow editor: the window with the workflow of the editor,
    /// on its issue.
    pub(super) fn open_start_of_editor(&mut self, window: Box<Window>, cmds: &mut Vec<Cmd>) {
        let (Some(editor), Some(id)) = (&window.editor, window.issue.id()) else {
            self.overlay = Some(Overlay::Course(window));
            return;
        };
        let (course, values) = (editor.course.clone(), editor.values.clone());
        let (id, issue) = (BeadId::from(id), window.issue.clone());
        let title = match &issue {
            Issue::Bead { title, .. } => title.clone(),
            Issue::None | Issue::Linear(_) => String::new(),
        };
        if !self.require_tmux() {
            self.overlay = Some(Overlay::Course(window));
            return;
        }
        let work = match course.is_standalone() {
            true => Work::Step,
            false => Work::Workflow,
        };
        self.show_start_form(id, title, None, work, cmds);
        let Some(Overlay::StartForm(form)) = &mut self.overlay else {
            return;
        };
        if matches!(issue, Issue::Linear(_)) {
            form.coordinated = None;
        }
        let mut steps = WorkflowForm::new(issue);
        steps.give(course, &values);
        form.workflow = Some(steps);
        form.field = StartField::Workflow;
        form.editor = Some(window);
        self.sync_start();
    }

    /// `e` on a workflow or a step: the workflow editor with it.
    fn edit_steps(&mut self, mut form: Box<StartForm>, cmds: &mut Vec<Cmd>) -> Option<Overlay> {
        let single = form.work == Work::Step;
        let row = form.workflow.as_ref().and_then(|steps| steps.row(single));
        let (Some(steps), Some(row), Some(machine)) = (&form.workflow, row, &self.machine) else {
            return Some(Overlay::StartForm(form));
        };
        // The editor can have steps that are not saved.
        if let Some(editor) = form.editor.take() {
            return Some(Overlay::Course(editor));
        }
        self.course_windows += 1;
        let mut window = Window::new(self.course_windows, steps.issue.clone());
        window.edit(&row, steps.typed_values(), machine);
        cmds.push(Cmd::Course(course::Request::Load));
        Some(Overlay::Course(Box::new(window)))
    }

    /// The picked beads for a start: the beads without a live agent and
    /// without an agent that is starting. The start skips the other picked
    /// beads.
    pub(super) fn picks_for_start(&self) -> BeadTarget {
        self.picks_where(|bead| !self.start_skips(&bead.id))
    }

    /// As [`App::picks_for_start`]. When the start skips all picked beads,
    /// this function shows a message and returns `None`. All picked beads
    /// can leave the list while the start window is open.
    fn picked_start_target(&mut self) -> Option<BeadTarget> {
        let target = self.picks_for_start();
        if !target.ids().is_empty() {
            return Some(target);
        }
        let text = match target.skipped() {
            None | Some(0) => "Started 0 agents. No bead is picked.".to_owned(),
            Some(skipped) => format!("Started 0 agents. {}", skipped_start_text(skipped)),
        };
        self.flash(Level::Info, text);
        None
    }

    /// Opens the start window for the selected row: a bead, the project
    /// section or a pull request.
    pub(super) fn open_start_form(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.require_tmux() {
            return;
        }
        let Some(id) = self.agent_row_key() else {
            return;
        };
        let title = match self.selected_pr() {
            Some(PrItem::Open(pr)) => pr.title.clone(),
            Some(PrItem::Gone(gone)) => {
                self.flash(Level::Info, not_listed_text(gone.number));
                return;
            }
            None => self
                .selected_bead()
                .map(|b| b.title.clone())
                .unwrap_or_default(),
        };
        self.show_start_form(id, title, None, Work::Agent, cmds);
    }

    /// Opens the start window with the default values, for the row `id` or
    /// for the picked beads `picked`. The default agent is selected first.
    /// A model list that failed gets a new try.
    fn show_start_form(
        &mut self,
        id: BeadId,
        title: String,
        picked: Option<BeadTarget>,
        work: Work,
        cmds: &mut Vec<Cmd>,
    ) {
        for agent in &mut self.agents {
            if matches!(agent.models, ModelList::Failed(_)) {
                agent.models = ModelList::NotLoaded;
            }
        }
        let agents = self.agents.clone();
        let start = agents
            .iter()
            .position(|a| a.id == self.default_agent)
            .unwrap_or(0);
        // The picked beads get no terminal, so the window needs no
        // directory of the selected row.
        let dirs = match picked {
            Some(_) => Vec::new(),
            None => self.start_dirs(&id),
        };
        let current = self
            .selected_session()
            .and_then(|s| s.session.worktree.as_ref())
            .map(|tree| tree.path.clone());
        let dir = current
            .and_then(|path| dirs.iter().position(|dir| dir.path == path))
            .unwrap_or(0);
        let worktree = self.project.agent.worktree;
        let default_branch = default_branch(id.as_str());
        // The picked beads have no field, because each bead has its own
        // stage. `start_picked` reads the values.
        let bead = self.tree.as_ref().and_then(|tree| tree.bead(&id));
        let values = match bead.filter(|_| picked.is_none()) {
            Some(bead) => self.start_values(bead, Some(true)),
            None => Ok(StartValues::default()),
        };
        let has_picks = picked.is_some();
        let issue = self.find_issue(id.as_str());
        let workflow = issue.map(WorkflowForm::new);
        let coordinated = self.coordinated_form(&id, has_picks).map(Box::new);
        let mut form = Box::new(StartForm {
            bead: id,
            title,
            picked,
            field: StartField::Start,
            agents,
            start,
            start_default: start,
            profiles: self
                .project
                .routing
                .allowed()
                .map(|(name, profile)| (name.to_owned(), profile.clone()))
                .collect(),
            chosen: None,
            task: StartTask::new(&self.project.routing),
            model: None,
            filter: Input::default(),
            level: None,
            worktree,
            worktree_default: worktree,
            dirs,
            dir,
            branch: Input::default(),
            default_branch,
            values,
            promote: false,
            outlook: None,
            promote_config: self.project.promote.clone(),
            prompt: true,
            unlock: false,
            view: StartView::Form,
            work,
            when: Timing::Now,
            advanced: false,
            workflow,
            coordinated,
            stages: Vec::new(),
            problems: Vec::new(),
            scroll: None,
            editor: None,
            back: None,
        });
        form.select_start(start);
        if let Some(stage) = form.stage_of_bead() {
            cmds.push(Cmd::LoadOutlook(form.bead.clone(), stage.clone()));
        }
        self.load_models(&mut form, cmds);
        self.overlay = Some(Overlay::StartForm(form));
        self.sync_start();
    }

    /// Reads what the kind of work needs, one time: the saved workflows, or the
    /// runs of the project.
    pub(super) fn load_start(&mut self, cmds: &mut Vec<Cmd>) {
        let is_form = |overlay: &mut Overlay| matches!(overlay, Overlay::StartForm(_));
        let Some(Overlay::StartForm(mut form)) = self.overlay.take_if(is_form) else {
            return;
        };
        if form.work.has_steps()
            && let Some(steps) = &mut form.workflow
            && steps.takes_library()
        {
            cmds.push(Cmd::Course(course::Request::Load));
        }
        self.read_runs(&mut form, cmds);
        self.overlay = Some(Overlay::StartForm(form));
    }

    /// Checks the open window again: its bead, its picked beads and its values
    /// can change. A plan of a bead that changed goes away.
    pub(super) fn sync_start(&mut self) {
        let is_form = |overlay: &mut Overlay| matches!(overlay, Overlay::StartForm(_));
        let Some(Overlay::StartForm(mut form)) = self.overlay.take_if(is_form) else {
            return;
        };
        if self.tree.is_some()
            && let Some(steps) = &mut form.workflow
            && let Issue::Bead { id, title, .. } = &steps.issue
        {
            let now = self.find_issue(id).unwrap_or_else(|| Issue::Bead {
                id: id.clone(),
                title: title.clone(),
                state: course::BeadState::Gone,
            });
            let changed = now != steps.issue;
            steps.issue = now;
            if changed && form.picked.is_none() && form.drop_plan() {
                self.notice(Level::Warn, BEAD_CHANGED.to_owned());
            }
        }
        if let Some(target) = &form.picked {
            let stages = target.ids().iter().filter_map(|id| {
                let bead = self.tree.as_ref()?.bead(id)?;
                Some((id.clone(), self.start_values(bead, None)))
            });
            let stages: Vec<_> = stages.collect();
            // The operator chose the stages of other beads.
            if stages != form.stages {
                form.stages = stages;
                form.promote = false;
            }
        }
        form.problems = self.start_problems(&mut form);
        if !form.fields().contains(&form.field) {
            form.field = form.fields()[0];
        }
        self.overlay = Some(Overlay::StartForm(form));
    }

    /// Why the work of the window cannot start now.
    fn start_problems(&self, form: &mut StartForm) -> Vec<String> {
        let timing = form.when;
        let mut problems = match form.work {
            Work::Agent => Vec::new(),
            Work::Workflow | Work::Step if form.picked.is_some() => {
                return vec![workflow::ONE_BEAD.to_owned()];
            }
            Work::Workflow | Work::Step => {
                let single = form.work == Work::Step;
                let steps = form.workflow.as_mut();
                let check =
                    |steps: &mut WorkflowForm| steps.recheck(single, self.machine.as_ref(), timing);
                steps.map(check).unwrap_or_default()
            }
            Work::Coordinated => {
                let team = form.coordinated.as_ref();
                return team.and_then(|team| team.problem()).into_iter().collect();
            }
        };
        if form.queues() && form.picked.is_none() && !form.is_linear() {
            problems.extend(self.queue_problem(&form.bead));
        }
        problems
    }

    /// Why the queue refuses the bead `id`.
    fn queue_problem(&self, id: &BeadId) -> Option<String> {
        let bead = self.tree.as_ref().and_then(|tree| tree.bead(id));
        let text = id.as_str();
        let check = self.queue.record.check_new(text);
        let check = check.and_then(|()| check_bead(text, bead, live_session(self, text)));
        check.err().map(|error| format!("{error}."))
    }

    /// Asks for the models of the agent that the window shows, and of the
    /// agents of a recommendation, when nobody asked before. Only one agent
    /// gets a model here.
    fn load_models(&mut self, form: &mut StartForm, cmds: &mut Vec<Cmd>) {
        if form.work != Work::Agent {
            return;
        }
        let candidates = form.task.as_ref().map(StartTask::agents);
        let candidates = candidates.unwrap_or_default();
        for (index, shown) in form.agents.iter_mut().enumerate() {
            let needed = index == form.start || candidates.contains(&shown.id);
            if !needed || shown.models != ModelList::NotLoaded {
                continue;
            }
            shown.models = ModelList::Loading;
            if let Some(agent) = self.agents.iter_mut().find(|a| a.id == shown.id) {
                agent.models = ModelList::Loading;
            }
            cmds.push(Cmd::LoadModels(shown.id.clone()));
        }
    }

    /// Keeps the model list of an agent, also for the open start window.
    pub(super) fn on_models(&mut self, id: &str, result: Result<Vec<ModelEntry>, String>) {
        let models = match result {
            Ok(entries) => ModelList::Loaded(entries),
            Err(error) => ModelList::Failed(error),
        };
        if let Some(Overlay::StartForm(form)) = &mut self.overlay
            && let Some(agent) = form.agents.iter_mut().find(|a| a.id == id)
        {
            agent.models = models.clone();
            form.follow_filter();
            // The model of the setting can be a model without effort levels.
            if form.field == StartField::Effort && !form.fields().contains(&form.field) {
                form.field = StartField::Model;
            }
        }
        if let Some(agent) = self.agents.iter_mut().find(|a| a.id == id) {
            agent.models = models;
        }
    }

    /// The holds of the stage `stage` of the bead, for the open start window.
    pub(super) fn on_outlook(&mut self, bead: &BeadId, stage: &SessionPromotion, found: Outlook) {
        if let Some(Overlay::StartForm(form)) = &mut self.overlay
            && form.bead == *bead
            && form.stage_of_bead() == Some(stage)
        {
            form.outlook = Some(found);
        }
    }

    /// The directories of a terminal on the row `id`: the project root,
    /// then the worktrees of the agent sessions of the row.
    fn start_dirs(&self, id: &BeadId) -> Vec<TerminalDir> {
        let mut dirs = vec![TerminalDir::root(&self.project.root)];
        for view in self.sessions_of(id) {
            let Some(tree) = &view.session.worktree else {
                continue;
            };
            if dirs.iter().any(|dir| dir.path == tree.path) {
                continue;
            }
            dirs.push(TerminalDir {
                path: tree.path.clone(),
                branch: Some(tree.branch.clone()).filter(|b| !b.is_empty()),
                root: false,
            });
        }
        dirs
    }

    /// The keys of the start window. `Tab`, `↑` and `↓` select a field.
    /// `←` `→` change the value. `⏎` starts an agent or a terminal, and for the
    /// other work it makes the plan. `esc` closes the window. In a text field,
    /// the other keys go into the text. In the other fields, `h` `l` `j` `k` and
    /// space change the value too, and `q` closes the window. In the fields of
    /// the task, `a` selects the recommended profile. `e` on a workflow opens
    /// the workflow editor.
    ///
    /// In the plan, `y` starts it when its end is visible, and `n`, `q` and `esc`
    /// go back to the form. `⏎` does nothing there.
    pub(super) fn on_start_key(
        &mut self,
        mut form: Box<StartForm>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match &mut form.view {
            StartView::Form => return self.on_form_field_key(form, key, cmds),
            StartView::Reading { .. } => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q' | 'n')) {
                    form.view = StartView::Form;
                }
            }
            StartView::Starting(_) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                    return None;
                }
            }
            StartView::Question(question) => match key.code {
                KeyCode::Char('y' | 'Y') if question.text.at_end(self.screen) => {
                    self.start_requests += 1;
                    let id = self.start_requests;
                    let request = Request::Start {
                        id,
                        order: question.order.clone(),
                        consent: Box::new(question.plan.accept()),
                        seen: question.plan.clone(),
                    };
                    form.view = StartView::Starting(id);
                    cmds.push(Cmd::Start(request));
                }
                KeyCode::Char('y' | 'Y') => self.flash(Level::Info, READ_FIRST),
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => form.view = StartView::Form,
                code => question.text.on_key(code, self.screen),
            },
        }
        Some(Overlay::StartForm(form))
    }

    fn on_form_field_key(
        &mut self,
        mut form: Box<StartForm>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            let down = key.code == KeyCode::PageDown;
            form.scroll = Some(view::start::scrolled(&form, self.screen, down));
            return Some(Overlay::StartForm(form));
        }
        form.scroll = None;
        let (field, choice) = (field_key(key.code), choice_key(key.code));
        match key.code {
            // The editor can have steps that are not saved.
            KeyCode::Esc => return form.editor.take().map(Overlay::Course),
            KeyCode::Enter => return self.submit_start(*form, cmds),
            _ if field.is_some() => form.step(field == Some(true)),
            _ if form.field == StartField::Branch => form.type_branch(key),
            KeyCode::Right if form.field == StartField::Model => form.change(true),
            KeyCode::Left if form.field == StartField::Model => form.change(false),
            _ if form.field == StartField::Model => form.type_filter(key),
            _ if form.types() => {
                if let Some(input) = form.plain_input() {
                    textarea::edit(input, key);
                }
            }
            KeyCode::Char('q') => return form.editor.take().map(Overlay::Course),
            KeyCode::Char('e') if form.field == StartField::Workflow => {
                return self.edit_steps(form, cmds);
            }
            KeyCode::Char('a')
                if matches!(form.field, StartField::Task | StartField::Complexity) =>
            {
                self.use_recommended(&mut form);
            }
            _ if choice.is_some() => form.change(choice == Some(true)),
            _ => {}
        }
        self.load_models(&mut form, cmds);
        Some(Overlay::StartForm(form))
    }

    /// `Enter` for work that needs a plan. It starts nothing.
    fn request_plan(&mut self, mut form: Box<StartForm>, cmds: &mut Vec<Cmd>) -> Overlay {
        let waits = form.team().is_some_and(CoordinatedForm::waits);
        let order = form.order(self.pane_size());
        match (form.problems.first(), order) {
            (Some(problem), _) => {
                let text = format!("Nothing started: {problem}");
                self.flash(Level::Error, text);
            }
            _ if waits => self.flash(Level::Info, RUNS_WAIT),
            (None, Some(order)) => {
                self.start_requests += 1;
                let (id, order) = (self.start_requests, Box::new(order));
                form.view = StartView::Reading {
                    id,
                    order: order.clone(),
                };
                cmds.push(Cmd::Start(Request::Preview { id, order }));
            }
            (None, None) => {}
        }
        Overlay::StartForm(form)
    }

    /// Adds the beads of the window to the queue, each with its stage. The
    /// settings give the other values at the start.
    fn queue_agents(&mut self, form: Box<StartForm>, cmds: &mut Vec<Cmd>) -> Option<Overlay> {
        if self.queue.changing {
            self.flash(Level::Info, QUEUE_WAITS);
            return Some(Overlay::StartForm(form));
        }
        let agent = form.agent().filter(|_| form.start != form.start_default);
        let agent = agent.map(|agent| agent.id.clone());
        let one = [(form.bead.clone(), form.values.clone())];
        let beads = match form.picked {
            Some(_) => &form.stages[..],
            None => &one[..],
        };
        let (mut adds, mut refused) = (Vec::new(), Vec::new());
        for (id, values) in beads {
            if let Some(problem) = self.queue_problem(id) {
                refused.push(problem);
                continue;
            }
            let values = values.as_ref().ok().filter(|_| form.promote);
            let confirmed = values.and_then(|values| {
                let promotion = values.promotion.clone()?;
                let paths = values.paths.clone();
                (!promotion.is_none()).then_some(ConfirmedStage { promotion, paths })
            });
            adds.push(Add {
                bead: id.to_string(),
                agent: agent.clone(),
                confirmed,
            });
        }
        if !refused.is_empty() || adds.is_empty() {
            let level = if adds.is_empty() {
                Level::Error
            } else {
                Level::Warn
            };
            let reason = match refused.is_empty() {
                true => "No bead of the window is picked.".to_owned(),
                false => refused.join(" "),
            };
            self.flash(level, format!("Not added: {reason}"));
        }
        if adds.is_empty() {
            return Some(Overlay::StartForm(form));
        }
        if form.picked.is_some() {
            self.tree_state.clear_picked();
        }
        self.change_queue(Change::Add(adds), cmds);
        None
    }

    /// An answer of the executor. The result of a start shows also when the
    /// window is closed.
    pub(super) fn on_start_event(&mut self, event: Event) {
        if let Event::Started { id, result, .. } = &event {
            self.used_plan(*id, result.is_ok());
        }
        let form = match &mut self.overlay {
            Some(Overlay::StartForm(form)) => Some(form),
            _ => None,
        };
        match event {
            Event::Previewed { id, result } => {
                let Some(form) = form else { return };
                let StartView::Reading { id: waits, order } = &form.view else {
                    return;
                };
                if *waits != id {
                    return;
                }
                match result {
                    Ok(plan) => {
                        let question = StartQuestion::new(order.clone(), plan);
                        form.view = StartView::Question(Box::new(question));
                    }
                    Err(error) => {
                        form.view = StartView::Form;
                        self.flash(Level::Error, format!("Nothing started: {error}"));
                    }
                }
            }
            Event::Started { id, result, run } => {
                let form =
                    form.filter(|form| matches!(form.view, StartView::Starting(w) if w == id));
                let text = match result {
                    Ok(text) => {
                        if form.is_some() {
                            self.overlay = None;
                            if let Some(run) = run {
                                self.open_runs(Some(&run));
                            }
                        }
                        self.flash(Level::Info, text);
                        return;
                    }
                    Err(error) => error,
                };
                if let Some(form) = form {
                    form.view = StartView::Form;
                }
                self.flash(Level::Error, format!("Nothing started: {text}"));
            }
        }
    }

    /// Starts the agent or the terminal of the start window. On a row with
    /// a live agent, the start confirmation follows and keeps the choices.
    /// A branch that is not valid keeps the window open on the branch field.
    /// A filter without a match keeps it open on the model field, because the
    /// window does not show the selected model. A profile that cannot start
    /// keeps it open on the profile field, and so does a profile before the
    /// model list arrives or fails.
    fn submit_start(&mut self, mut form: StartForm, cmds: &mut Vec<Cmd>) -> Option<Overlay> {
        if form.work != Work::Agent {
            return Some(self.request_plan(Box::new(form), cmds));
        }
        if form.has_branch() && form.session_name().is_none() {
            let branch = form.typed_branch().to_owned();
            self.flash(Level::Error, invalid_branch_text(&branch));
            form.select_field(StartField::Branch);
            return Some(Overlay::StartForm(Box::new(form)));
        }
        if form.has_branch()
            && let Err(error) = &form.values
        {
            let text = format!("Cannot start: {error}");
            self.flash(Level::Error, text);
            form.field = StartField::Promote;
            return Some(Overlay::StartForm(Box::new(form)));
        }
        // The operator accepts only a plan that the window shows.
        if form.promote && form.stage().is_some() && form.outlook.is_none() {
            self.flash(Level::Info, PLAN_WAITS);
            form.field = StartField::Promote;
            return Some(Overlay::StartForm(Box::new(form)));
        }
        if form.queues() {
            return self.queue_agents(Box::new(form), cmds);
        }
        if form.filter_fails() {
            let text = no_model_text(form.filter.value());
            self.flash(Level::Error, text);
            return Some(Overlay::StartForm(Box::new(form)));
        }
        let refused = match form.profile_start() {
            Some(Err(error)) => Some((Level::Error, format!("Cannot start: {error}"))),
            // The load has a time limit, so the wait is short.
            Some(Ok(start)) if start.not_checked == Some(NotChecked::ListLoading) => {
                Some((Level::Info, PROFILE_WAITS.to_owned()))
            }
            _ => None,
        };
        if let Some((level, text)) = refused {
            self.flash(level, text);
            form.select_field(StartField::Profile);
            return Some(Overlay::StartForm(Box::new(form)));
        }
        if form.picked.is_some() {
            self.start_picked(form.choice(), cmds);
            return None;
        }
        if form.terminal() {
            let dir = form.dirs.into_iter().nth(form.dir)?;
            let label = terminal_label(&dir);
            self.flash(Level::Info, format!("Starting a terminal in {label}…"));
            cmds.push(Cmd::StartTerminal {
                dir: dir.path,
                label,
                size: self.pane_size(),
            });
            return None;
        }
        let choice = form.choice();
        self.start_or_ask(form.bead, form.title, choice, cmds);
        self.overlay.take()
    }

    /// Starts one agent on each picked bead that has no live agent, all
    /// with the choices `choice`, then empties the picked beads. The beads
    /// are read again, because an agent can start while the window is open.
    /// The window shows no stage of the beads, so the sessions get the stage
    /// `none`.
    fn start_picked(&mut self, choice: StartChoice, cmds: &mut Vec<Cmd>) {
        let Some(target) = self.picked_start_target() else {
            return;
        };
        let tree = self.tree.as_ref();
        let title_of = |id: &BeadId| tree.and_then(|t| t.bead(id)).map(|b| b.title.clone());
        let values = target
            .ids()
            .iter()
            .filter_map(|id| {
                let bead = tree.and_then(|t| t.bead(id))?;
                Some((id.clone(), self.start_values(bead, choice.worktree)))
            })
            .collect();
        let beads: Vec<(BeadId, String)> = target
            .ids()
            .iter()
            .map(|id| (id.clone(), title_of(id).unwrap_or_default()))
            .collect();
        self.expect_profile(&choice);
        let options = self.start_options(choice, false);
        let who = options
            .agent
            .as_deref()
            .map_or("an agent", |agent| self.agent_name(agent));
        let place = if options.worktree == Some(false) {
            " in the project root"
        } else {
            ""
        };
        let mut text = format!("Starting {who} on {}{place}…", target.name());
        if let Some(skipped) = target.skipped().filter(|skipped| *skipped > 0) {
            text.push(' ');
            text.push_str(&skipped_start_text(skipped));
        }
        self.starting.extend(target.ids().iter().cloned());
        self.apply_marks();
        self.tree_state.clear_picked();
        self.flash(Level::Info, text);
        cmds.push(Cmd::StartAgents {
            beads,
            options,
            values,
        });
    }
}

/// The message for a filter of the model field that no model matches.
pub fn no_model_text(filter: &str) -> String {
    format!("No model matches {:?}.", filter.trim())
}

/// The message for a branch that is not valid.
fn invalid_branch_text(branch: &str) -> String {
    format!("Not a valid branch: {branch}. Use prefix/name, for example bug/abc-123.")
}
