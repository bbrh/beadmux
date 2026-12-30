//! The named profiles (`[routing.profiles]`, ARCHITECTURE 8.36): one name
//! for an agent, a model and an effort.
//!
//! Only the global file defines a profile. A project file can only select
//! some of the names (`routing.allowed_profiles`). [`RoutingConfig::resolve`]
//! gives the profile of a name, [`RoutingConfig::allowed`] all profiles that
//! a start can use, and [`Profile::check`] tells if the agent has the
//! combination. `bdm start --profile` and the start window use the same
//! functions.
//!
//! [`recommend`] selects a profile from the lists of the operator for a type of
//! task and a complexity (ARCHITECTURE 8.37).
//!
//! A profile never holds a sandbox, permission, command, argument or
//! environment setting: a definition with another field is not valid.

mod recommend;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::agent::def::AgentDef;
use crate::agent::launch::{EffortChoice, ModelChoice};
use crate::agent::models::{ModelEntry, is_level, is_valid_model};
use crate::capacity::Provider;
use crate::delegate::one_line;
use crate::runtime::ModelListError;
#[cfg(test)]
pub(crate) use recommend::tests as samples;
pub use recommend::{
    Advice, Choice, Complexity, Gap, HoldReason, Needed, NextReset, Outcome, Recommendation,
    Rejected, Rejection, Request, Settings, Task, Tightest, WindowCause, recommend,
    recommend_from_list,
};

const NAME_MAX: usize = 64;
const FIELDS: [&str; 3] = ["agent", "model", "effort"];
/// The largest `reserve_percent` and `worker_margin_percent`.
pub(crate) const PERCENT_MAX: u8 = 99;
/// The value for a percentage that is not valid: no window has more than this,
/// so no profile qualifies.
pub(crate) const PERCENT_HOLD: u8 = 100;

/// If the start window recommends a profile. No mode starts an agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutingMode {
    /// Only `bdm recommend` gives an answer.
    #[default]
    Off,
    /// The start window also shows the recommendation for a task that the
    /// operator selects.
    Recommend,
}

/// The names of the profiles in the order of the operator.
type Names = Vec<String>;

/// The `[routing]` section. Only the global file sets the fields, except
/// `allowed_profiles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingConfig {
    pub mode: RoutingMode,
    /// The part of each window that a recommendation leaves, in percent.
    pub reserve_percent: u8,
    /// This is added to the reserve for each agent of the same provider that
    /// works, in percent. It is a safety margin, and not a measured use.
    pub worker_margin_percent: u8,
    /// The profiles for each type of task, the preferred one first. The names
    /// of the types are free.
    pub preferred: BTreeMap<String, Names>,
    /// The lists for a type and a complexity. They replace the list of the
    /// type.
    pub preferred_by_complexity: BTreeMap<String, BTreeMap<Complexity, Names>>,
    /// The profiles by name. Only the global file sets them. The loader
    /// keeps only the valid ones.
    pub profiles: BTreeMap<String, Profile>,
    /// The names that a start in this project can use. Only the project
    /// file sets it. `None`: all names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_profiles: Option<Vec<String>>,
    /// The profiles that are not valid, for the error of a start. It is not
    /// a key of a file.
    #[serde(skip)]
    pub invalid: BTreeMap<String, ProfileProblem>,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            mode: RoutingMode::Off,
            reserve_percent: 15,
            worker_margin_percent: 2,
            preferred: BTreeMap::new(),
            preferred_by_complexity: BTreeMap::new(),
            profiles: BTreeMap::new(),
            allowed_profiles: None,
            invalid: BTreeMap::new(),
        }
    }
}

/// Why a setting for the recommendation is not valid. No problem gives a wider
/// choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RoutingProblem {
    #[error("it is not \"off\" or \"recommend\", so the mode is off")]
    Mode,
    #[error("it is not a whole number from 0 to {PERCENT_MAX}, so no profile qualifies")]
    Percent,
    #[error("it is not a table, so its lists have no effect")]
    NotATable,
    #[error("it is not a table with the lists routine and complex, so they are empty")]
    NoComplexities,
    #[error(
        "the type is not 1 to {NAME_MAX} ASCII letters, digits, `-`, `_` and `.`, or it starts \
         with `-`, so it has no list"
    )]
    TaskType,
    #[error("the complexity is not routine or complex, so a missing list of the type is empty")]
    Complexity,
    #[error("it is not a list of profile names, so the list is empty")]
    NotAList,
    #[error("the file does not define this profile, so nothing recommends it")]
    UnknownProfile,
}

/// The list that has the candidates of a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ListSource {
    /// `routing.preferred_by_complexity.<type>.<complexity>`.
    Complexity,
    /// `routing.preferred.<type>`.
    Type,
}

/// One profile. The three fields are one choice: a start uses all of them,
/// also against the settings `agents.<id>.model` and `agents.<id>.effort`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// The id of the agent definition.
    pub agent: String,
    /// The model. Empty: no model argument, only for an agent that takes no
    /// model.
    pub model: String,
    /// The effort level. Empty: no effort argument, only for an agent or a
    /// model without effort levels.
    pub effort: String,
}

/// Why the definition of a profile is not valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ProfileProblem {
    #[error(
        "the name is not 1 to {NAME_MAX} ASCII letters, digits, `-`, `_` and `.`, or it starts with `-`"
    )]
    Name,
    #[error("it is not a table with the fields agent, model and effort")]
    NotATable,
    #[error(
        "a profile has only the fields agent, model and effort, and no sandbox, permission, \
         command, argument or environment setting"
    )]
    OtherField,
    #[error("the field `{0}` is missing")]
    Missing(&'static str),
    #[error("the field `{0}` is not a text")]
    NotText(&'static str),
    #[error("the agent is empty")]
    NoAgent,
    #[error("the model has only spaces or starts with `-`")]
    Model,
    #[error("the effort has a character that is not an ASCII letter, a digit, `-` or `_`")]
    Effort,
}

/// Why a start cannot use a profile.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("unknown profile {name:?}: {}", known_text(known))]
    Unknown {
        name: String,
        /// The names that a start in this project can use.
        known: Vec<String>,
    },
    #[error(
        "routing.allowed_profiles in the .bdm.toml of the project does not permit the profile \
         {name:?}: {}",
        known_text(allowed)
    )]
    NotAllowed { name: String, allowed: Vec<String> },
    #[error("the profile {name:?} in the global configuration file is not valid: {problem}")]
    Invalid {
        name: String,
        problem: ProfileProblem,
    },
    #[error("the profile {name:?} ({profile}) is not supported: {reason}")]
    Unsupported {
        name: String,
        profile: Profile,
        reason: Unsupported,
    },
}

/// The policy that the operator approves for a delegated run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The settings with only the profiles that a worker can use.
    pub policy: RoutingConfig,
    /// The other profiles of the lists, with the reason.
    pub left_out: BTreeMap<String, String>,
}

/// Why the settings give no policy for a delegated run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalError {
    #[error(
        "routing.reserve_percent or routing.worker_margin_percent in the global configuration \
         file is not valid"
    )]
    Percent,
    #[error(
        "the global configuration file has no list of profiles. Add routing.preferred.<type> or \
         routing.preferred_by_complexity.<type>"
    )]
    NoList,
    #[error(
        "no profile of the lists can start a worker:{}",
        left_out_text(left_out)
    )]
    NoProfile {
        /// The reason for each profile.
        left_out: BTreeMap<String, String>,
    },
}

fn left_out_text(left_out: &BTreeMap<String, String>) -> String {
    let lines = left_out.iter();
    lines
        // An agent definition can give a part of the reason.
        .map(|(name, reason)| format!("\n  {name}: {}", one_line(reason, usize::MAX)))
        .collect()
}

fn known_text(names: &[String]) -> String {
    if names.is_empty() {
        "no profile is available".to_owned()
    } else {
        // A project file can give the names.
        let names: Vec<String> = names
            .iter()
            .map(|name| one_line(name, usize::MAX))
            .collect();
        format!("the profiles are {}", names.join(", "))
    }
}

/// The result of [`Profile::check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileCheck {
    /// The agent and its model list have the combination.
    Supported,
    /// The combination cannot start.
    Unsupported(Unsupported),
    /// `bdm` cannot tell. The start is possible.
    NotChecked(NotChecked),
}

/// Why an agent does not have a combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Unsupported {
    #[error("no agent definition has this id")]
    UnknownAgent,
    #[error("the agent has no model choice, so the model must be \"\"")]
    NoModelChoice,
    #[error("the agent has a model choice, so the model cannot be \"\"")]
    ModelMissing,
    #[error("the agent has no effort levels, so the effort must be \"\"")]
    AgentWithoutEffort,
    #[error("the model has no effort levels, so the effort must be \"\"")]
    ModelWithoutEffort,
    #[error("the model has effort levels, so the effort cannot be \"\"")]
    EffortMissing,
    #[error("the agent definition does not have the effort level, and no model list gives it")]
    EffortNotOfAgent,
    #[error("the model does not have the effort level")]
    EffortNotOfModel,
    /// Only for the worker of a delegated run.
    #[error(
        "the setting agents.<id>.actor gives a worker another bd actor than the claimant of the run"
    )]
    WorkerActor,
    /// Only for the worker of a delegated run.
    #[error("the agent CLI or its sandbox cannot start now. `bdm doctor` examines them")]
    CannotStart,
}

/// Why `bdm` cannot check a combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum NotChecked {
    #[error("the agent has no model list")]
    NoModelList,
    #[error("the model list is not there yet")]
    ListLoading,
    #[error("the agent CLI gave no model list")]
    ListFailed,
    #[error("the model list does not have the model")]
    ModelNotListed,
    #[error("the model list does not tell the effort levels")]
    NoEffortData,
}

impl From<&ModelListError> for NotChecked {
    fn from(err: &ModelListError) -> Self {
        match err {
            ModelListError::NotSupported(_) => Self::NoModelList,
            _ => Self::ListFailed,
        }
    }
}

/// The models of the agent of a profile, or why there is no list.
pub type KnownModels<'a> = Result<&'a [ModelEntry], NotChecked>;

/// The choices that an agent definition has.
#[derive(Debug, Clone, Copy)]
pub struct AgentTraits<'a> {
    /// The agent can get a model.
    pub takes_model: bool,
    /// The effort levels of the definition. Empty: the agent has none.
    pub efforts: &'a [String],
}

impl<'a> From<&'a AgentDef> for AgentTraits<'a> {
    fn from(def: &'a AgentDef) -> Self {
        Self {
            takes_model: def.launch.takes_model(),
            efforts: &def.launch.efforts,
        }
    }
}

/// The choices of a start with a profile ([`Profile::start`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileStart {
    pub agent: String,
    pub model: ModelChoice,
    pub effort: EffortChoice,
    /// Why `bdm` could not check the combination.
    pub not_checked: Option<NotChecked>,
}

impl RoutingConfig {
    /// The profiles that a start in this project can use, in the order of
    /// their names.
    pub fn allowed(&self) -> impl Iterator<Item = (&str, &Profile)> {
        self.profiles
            .iter()
            .filter(|(name, _)| self.permits(name))
            .map(|(name, profile)| (name.as_str(), profile))
    }

    /// True when `routing.allowed_profiles` does not stop the profile.
    pub fn permits(&self, name: &str) -> bool {
        let allowed = self.allowed_profiles.as_ref();
        allowed.is_none_or(|names| names.iter().any(|allowed| allowed == name))
    }

    /// The types of task with a list, in the order of their names.
    pub fn task_types(&self) -> BTreeSet<&str> {
        let types = self.preferred.keys();
        types
            .chain(self.preferred_by_complexity.keys())
            .map(String::as_str)
            .collect()
    }

    /// The names of the candidates for `task`: the list for its type and
    /// complexity, else the list of its type.
    pub fn list(&self, task: &Task) -> Option<(ListSource, &[String])> {
        let by_complexity = self.preferred_by_complexity.get(&task.kind);
        if let Some(names) = by_complexity.and_then(|lists| lists.get(&task.complexity)) {
            return Some((ListSource::Complexity, names));
        }
        let names = self.preferred.get(&task.kind)?;
        Some((ListSource::Type, names))
    }

    /// The agents of the profiles that [`recommend`] can examine. It checks a
    /// profile with the model list of its agent.
    pub fn candidate_agents(&self, task: &Task, pin: Option<&str>) -> BTreeSet<&str> {
        let names = match pin {
            Some(name) => vec![name],
            None => {
                let list = self.list(task).map_or(&[][..], |(_, names)| names);
                list.iter().map(String::as_str).collect()
            }
        };
        names
            .into_iter()
            .filter_map(|name| Some(self.resolve(name).ok()?.agent.as_str()))
            .collect()
    }

    /// The policy of a delegated run from these settings: each list, without
    /// the profiles that cannot start a worker. `refused` has the reasons of
    /// the caller by profile name. A list stays when it gets empty, because
    /// another list would replace a missing one.
    pub fn approve(&self, refused: &BTreeMap<String, String>) -> Result<Approval, ApprovalError> {
        if self.reserve_percent > PERCENT_MAX || self.worker_margin_percent > PERCENT_MAX {
            return Err(ApprovalError::Percent);
        }
        if self.task_types().is_empty() {
            return Err(ApprovalError::NoList);
        }
        let mut policy = Self {
            profiles: BTreeMap::new(),
            invalid: BTreeMap::new(),
            ..self.clone()
        };
        let mut left_out = BTreeMap::new();
        for name in self.listed() {
            let has_limits = |agent: &str| Provider::ALL.iter().any(|p| p.id() == agent);
            let reason = match (self.resolve(name), refused.get(name)) {
                (Err(error), _) => error.to_string(),
                (Ok(_), Some(reason)) => reason.clone(),
                (Ok(profile), None) if !has_limits(&profile.agent) => format!(
                    "bdm reads no usage limits of the agent {}, so the profile never qualifies",
                    profile.agent
                ),
                (Ok(profile), None) => {
                    policy.profiles.insert(name.to_owned(), profile.clone());
                    continue;
                }
            };
            left_out.insert(name.to_owned(), reason);
        }
        if policy.profiles.is_empty() {
            return Err(ApprovalError::NoProfile { left_out });
        }
        let by_complexity = policy.preferred_by_complexity.values_mut();
        let lists = by_complexity.flat_map(BTreeMap::values_mut);
        for list in lists.chain(policy.preferred.values_mut()) {
            list.retain(|name| policy.profiles.contains_key(name));
        }
        policy.allowed_profiles = Some(policy.profiles.keys().cloned().collect());
        Ok(Approval { policy, left_out })
    }

    /// The names in all lists.
    pub fn listed(&self) -> BTreeSet<&str> {
        let by_complexity = self.preferred_by_complexity.values();
        let lists = by_complexity.flat_map(BTreeMap::values);
        let names = lists.chain(self.preferred.values()).flatten();
        names.map(String::as_str).collect()
    }

    /// These settings with only the profiles that `allowed` has too. `None`:
    /// no other limit.
    pub fn narrowed(&self, allowed: Option<&[String]>) -> Self {
        let mut settings = self.clone();
        if let Some(allowed) = allowed {
            let names = allowed.iter().filter(|name| self.permits(name));
            settings.allowed_profiles = Some(names.cloned().collect());
        }
        settings
    }

    /// The profile `name`, when a start in this project can use it.
    pub fn resolve(&self, name: &str) -> Result<&Profile, ProfileError> {
        let names = || self.allowed().map(|(name, _)| name.to_owned()).collect();
        let owned = || name.to_owned();
        let known = self.profiles.contains_key(name) || self.invalid.contains_key(name);
        if known && !self.permits(name) {
            return Err(ProfileError::NotAllowed {
                name: owned(),
                allowed: names(),
            });
        }
        if let Some(problem) = self.invalid.get(name) {
            return Err(ProfileError::Invalid {
                name: owned(),
                problem: *problem,
            });
        }
        self.profiles
            .get(name)
            .ok_or_else(|| ProfileError::Unknown {
                name: owned(),
                known: names(),
            })
    }
}

/// True for the name of a profile or of a type of task.
pub(crate) fn is_name(name: &str) -> bool {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    (1..=NAME_MAX).contains(&name.len()) && !name.starts_with('-') && name.bytes().all(safe)
}

/// The levels that a profile can have, and where they come from.
enum Levels<'a> {
    /// The model list gives them for the model.
    Model(&'a [String]),
    /// The agent takes no model, so its definition gives them.
    Agent(&'a [String]),
    /// The agent definition gives them, and the model can have others.
    Guess(&'a [String], NotChecked),
}

impl Profile {
    /// Reads the definition of the profile `name` in the global file. The
    /// error also has the name of the field that a profile cannot have.
    pub(crate) fn read(
        name: &str,
        value: &toml::Value,
    ) -> Result<Self, (ProfileProblem, Option<String>)> {
        let plain = |problem| (problem, None);
        if !is_name(name) {
            return Err(plain(ProfileProblem::Name));
        }
        let table = value
            .as_table()
            .ok_or_else(|| plain(ProfileProblem::NotATable))?;
        if let Some(other) = table.keys().find(|key| !FIELDS.contains(&key.as_str())) {
            return Err((ProfileProblem::OtherField, Some(other.clone())));
        }
        let field = |key: &'static str| {
            let value = table.get(key).ok_or(plain(ProfileProblem::Missing(key)))?;
            let text = value.as_str().ok_or(plain(ProfileProblem::NotText(key)))?;
            Ok(text.to_owned())
        };
        let [agent, model, effort] = FIELDS.map(field);
        let profile = Self {
            agent: agent?,
            model: model?,
            effort: effort?,
        };
        if profile.agent.trim().is_empty() {
            return Err(plain(ProfileProblem::NoAgent));
        }
        if !profile.model.is_empty() && !is_valid_model(&profile.model) {
            return Err(plain(ProfileProblem::Model));
        }
        if !profile.effort.is_empty() && !is_level(&profile.effort) {
            return Err(plain(ProfileProblem::Effort));
        }
        Ok(profile)
    }

    fn levels<'a>(&self, agent: AgentTraits<'a>, models: KnownModels<'a>) -> Levels<'a> {
        // Without effort arguments, the levels of a model have no use.
        let usable = !agent.efforts.is_empty();
        if self.model.is_empty() {
            return Levels::Agent(agent.efforts);
        }
        let entry = match models {
            Ok(entries) => entries.iter().find(|entry| entry.value == self.model),
            Err(reason) => return Levels::Guess(agent.efforts, reason),
        };
        match entry {
            None => Levels::Guess(agent.efforts, NotChecked::ModelNotListed),
            Some(_) if !usable => Levels::Agent(agent.efforts),
            Some(entry) => match &entry.efforts {
                Some(levels) => Levels::Model(levels),
                None => Levels::Guess(agent.efforts, NotChecked::NoEffortData),
            },
        }
    }

    /// Checks that the agent can start with the model and the effort.
    /// `agent` is `None` when no definition has the id. `models` is the
    /// model list of the agent. Without a list, `bdm` checks only what the
    /// agent definition tells.
    pub fn check(&self, agent: Option<AgentTraits<'_>>, models: KnownModels<'_>) -> ProfileCheck {
        let Some(agent) = agent else {
            return ProfileCheck::Unsupported(Unsupported::UnknownAgent);
        };
        let unsupported = match (agent.takes_model, self.model.is_empty()) {
            (false, false) => Some(Unsupported::NoModelChoice),
            (true, true) => Some(Unsupported::ModelMissing),
            _ if agent.efforts.is_empty() && !self.effort.is_empty() => {
                Some(Unsupported::AgentWithoutEffort)
            }
            _ => None,
        };
        if let Some(reason) = unsupported {
            return ProfileCheck::Unsupported(reason);
        }
        let levels = self.levels(agent, models);
        let (Levels::Model(known) | Levels::Agent(known) | Levels::Guess(known, _)) = levels;
        let fits = if self.effort.is_empty() {
            known.is_empty()
        } else {
            known.contains(&self.effort)
        };
        match levels {
            // A list that is only missing now can have more levels than the
            // definition.
            Levels::Guess(_, reason @ (NotChecked::ListLoading | NotChecked::ListFailed)) => {
                ProfileCheck::NotChecked(reason)
            }
            Levels::Guess(_, reason) if fits || self.effort.is_empty() => {
                ProfileCheck::NotChecked(reason)
            }
            _ if fits => ProfileCheck::Supported,
            _ if self.effort.is_empty() => ProfileCheck::Unsupported(Unsupported::EffortMissing),
            Levels::Model([]) => ProfileCheck::Unsupported(Unsupported::ModelWithoutEffort),
            Levels::Model(_) => ProfileCheck::Unsupported(Unsupported::EffortNotOfModel),
            Levels::Agent(_) | Levels::Guess(..) => {
                ProfileCheck::Unsupported(Unsupported::EffortNotOfAgent)
            }
        }
    }

    /// The choices of a start with this profile. They always replace the
    /// settings of the agent. A combination that [`Profile::check`] refuses
    /// gives an error with the name `name`.
    pub fn start(
        &self,
        name: &str,
        agent: Option<AgentTraits<'_>>,
        models: KnownModels<'_>,
    ) -> Result<ProfileStart, ProfileError> {
        let not_checked = match self.check(agent, models) {
            ProfileCheck::Supported => None,
            ProfileCheck::NotChecked(reason) => Some(reason),
            ProfileCheck::Unsupported(reason) => {
                return Err(ProfileError::Unsupported {
                    name: name.to_owned(),
                    profile: self.clone(),
                    reason,
                });
            }
        };
        let (model, effort) = self.choices(agent);
        Ok(ProfileStart {
            agent: self.agent.clone(),
            model,
            effort,
            not_checked,
        })
    }

    /// The choices of the model and of the effort for a start.
    pub fn choices(&self, agent: Option<AgentTraits<'_>>) -> (ModelChoice, EffortChoice) {
        // The level can come from the model list, or `bdm` cannot check it.
        let of_agent = agent.is_some_and(|agent| agent.efforts.contains(&self.effort));
        let model = if self.model.is_empty() {
            ModelChoice::NoFlag
        } else {
            ModelChoice::Model(self.model.clone())
        };
        let effort = if self.effort.is_empty() {
            EffortChoice::NoFlag
        } else if of_agent {
            EffortChoice::Level(self.effort.clone())
        } else {
            EffortChoice::ModelLevel(self.effort.clone())
        };
        (model, effort)
    }
}

/// The three values as a text for the operator.
impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "agent {}, ", self.agent)?;
        match self.model.as_str() {
            "" => write!(f, "no model, ")?,
            model => write!(f, "model {model}, ")?,
        }
        match self.effort.as_str() {
            "" => write!(f, "no effort"),
            effort => write!(f, "effort {effort}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(agent: &str, model: &str, effort: &str) -> Profile {
        Profile {
            agent: agent.to_owned(),
            model: model.to_owned(),
            effort: effort.to_owned(),
        }
    }

    fn entry(value: &str, efforts: Option<&[&str]>) -> ModelEntry {
        ModelEntry {
            value: value.to_owned(),
            name: value.to_owned(),
            description: None,
            efforts: efforts.map(|levels| levels.iter().map(|l| (*l).to_owned()).collect()),
        }
    }

    /// The check of a profile of an agent with the built-in definition.
    fn check(agent: &str, model: &str, effort: &str, models: KnownModels<'_>) -> ProfileCheck {
        let def = AgentDef::builtin(agent).unwrap().unwrap();
        profile(agent, model, effort).check(Some(AgentTraits::from(&def)), models)
    }

    #[test]
    fn the_model_list_decides_about_the_effort() {
        let list = [
            entry("a", Some(&["low", "extra"])),
            entry("plain", Some(&[])),
            entry("open", None),
        ];
        let no = ProfileCheck::Unsupported;
        let unknown = ProfileCheck::NotChecked;
        for (model, effort, expected) in [
            ("a", "low", ProfileCheck::Supported),
            // The definition of the agent does not have this level.
            ("a", "extra", ProfileCheck::Supported),
            ("a", "high", no(Unsupported::EffortNotOfModel)),
            ("a", "", no(Unsupported::EffortMissing)),
            ("plain", "", ProfileCheck::Supported),
            ("plain", "low", no(Unsupported::ModelWithoutEffort)),
            ("open", "low", unknown(NotChecked::NoEffortData)),
            ("other", "low", unknown(NotChecked::ModelNotListed)),
            ("other", "", unknown(NotChecked::ModelNotListed)),
            ("other", "extra", no(Unsupported::EffortNotOfAgent)),
            ("", "low", no(Unsupported::ModelMissing)),
        ] {
            let got = check("codex", model, effort, Ok(&list));
            assert_eq!(got, expected, "{model:?} {effort:?}");
        }
    }

    #[test]
    fn without_a_model_list_the_agent_definition_decides() {
        let no = ProfileCheck::Unsupported;
        for reason in [
            NotChecked::NoModelList,
            NotChecked::ListLoading,
            NotChecked::ListFailed,
        ] {
            let unknown = ProfileCheck::NotChecked(reason);
            // A list that failed can have the level.
            let huge = match reason {
                NotChecked::NoModelList => no(Unsupported::EffortNotOfAgent),
                _ => unknown,
            };
            for (agent, effort, expected) in [
                ("claude", "high", unknown),
                ("claude", "", unknown),
                ("claude", "huge", huge),
                ("opencode", "", unknown),
                ("opencode", "high", no(Unsupported::AgentWithoutEffort)),
            ] {
                let got = check(agent, "m", effort, Err(reason));
                assert_eq!(got, expected, "{agent} {effort:?}");
            }
        }
        let got = profile("nope", "m", "high").check(None, Err(NotChecked::NoModelList));
        assert_eq!(got, no(Unsupported::UnknownAgent));
    }

    #[test]
    fn an_agent_without_choices_gets_empty_fields() {
        let none = AgentTraits {
            takes_model: false,
            efforts: &[],
        };
        let models = Err(NotChecked::NoModelList);
        let check =
            |model: &str, effort: &str| profile("x", model, effort).check(Some(none), models);
        assert_eq!(check("", ""), ProfileCheck::Supported);
        assert_eq!(
            check("m", ""),
            ProfileCheck::Unsupported(Unsupported::NoModelChoice)
        );
        assert_eq!(
            check("", "low"),
            ProfileCheck::Unsupported(Unsupported::AgentWithoutEffort)
        );
        let start = profile("x", "", "").start("p", Some(none), models).unwrap();
        assert_eq!(start.model, ModelChoice::NoFlag);
        assert_eq!(start.effort, EffortChoice::NoFlag);
        assert_eq!(
            profile("x", "", "").to_string(),
            "agent x, no model, no effort"
        );

        // OpenCode has models without effort levels.
        let list = [entry("a/one", None)];
        assert_eq!(
            self::check("opencode", "a/one", "", Ok(&list)),
            ProfileCheck::Supported
        );
    }

    #[test]
    fn a_start_gives_the_level_of_the_list_or_of_the_definition() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let agent = Some(AgentTraits::from(&def));
        let list = [entry("a", Some(&["extra"]))];
        let start = |effort: &str, models| profile("codex", "a", effort).start("p", agent, models);
        let listed = start("extra", Ok(&list[..])).unwrap();
        assert_eq!(listed.agent, "codex");
        assert_eq!(listed.model, ModelChoice::Model("a".to_owned()));
        assert_eq!(listed.effort, EffortChoice::ModelLevel("extra".to_owned()));
        assert_eq!(listed.not_checked, None);
        let failed = start("high", Err(NotChecked::ListFailed)).unwrap();
        assert_eq!(failed.effort, EffortChoice::Level("high".to_owned()));
        assert_eq!(failed.not_checked, Some(NotChecked::ListFailed));
        let failed = start("extra", Err(NotChecked::ListFailed)).unwrap();
        assert_eq!(failed.effort, EffortChoice::ModelLevel("extra".to_owned()));
        assert_eq!(
            start("high", Ok(&list[..])).unwrap_err().to_string(),
            "the profile \"p\" (agent codex, model a, effort high) is not supported: \
             the model does not have the effort level"
        );
    }

    #[test]
    fn a_name_that_a_start_cannot_use_gives_the_reason() {
        let mut routing = RoutingConfig::default();
        for name in ["zeta", "alpha", "mid"] {
            let value = profile("claude", "m", "high");
            routing.profiles.insert(name.to_owned(), value);
        }
        let problem = ProfileProblem::Missing("effort");
        routing.invalid.insert("bad".to_owned(), problem);
        let names = |routing: &RoutingConfig| -> Vec<String> {
            routing.allowed().map(|(name, _)| name.to_owned()).collect()
        };
        let error =
            |routing: &RoutingConfig, name: &str| routing.resolve(name).unwrap_err().to_string();
        assert_eq!(names(&routing), ["alpha", "mid", "zeta"], "a stable order");
        assert_eq!(routing.resolve("mid"), Ok(&profile("claude", "m", "high")));
        assert_eq!(
            error(&routing, "nope"),
            "unknown profile \"nope\": the profiles are alpha, mid, zeta"
        );
        assert_eq!(
            error(&routing, "bad"),
            "the profile \"bad\" in the global configuration file is not valid: \
             the field `effort` is missing"
        );

        routing.allowed_profiles = Some(vec!["zeta".to_owned()]);
        assert_eq!(names(&routing), ["zeta"]);
        assert_eq!(
            error(&routing, "mid"),
            "routing.allowed_profiles in the .bdm.toml of the project does not permit the \
             profile \"mid\": the profiles are zeta"
        );
        routing.allowed_profiles = Some(Vec::new());
        assert!(names(&routing).is_empty());
        assert!(error(&routing, "zeta").ends_with("no profile is available"));
    }

    #[test]
    fn an_approval_has_only_the_profiles_of_the_lists_that_can_start() {
        let mut settings = samples::routing();
        let list = samples::names(&["open", "gone", "other"]);
        settings.preferred.insert("x".to_owned(), list);
        settings
            .preferred
            .insert("y".to_owned(), samples::names(&["open"]));
        let refused = BTreeMap::from([("deep".to_owned(), "no".to_owned())]);
        let Approval { policy, left_out } = settings.approve(&refused).unwrap();
        let names: Vec<&String> = policy.profiles.keys().collect();
        assert_eq!(names, ["other", "quick"]);
        assert_eq!(
            policy.allowed_profiles,
            Some(samples::names(&["other", "quick"]))
        );
        let left: Vec<&String> = left_out.keys().collect();
        assert_eq!(left, ["deep", "gone", "open"]);
        assert_eq!(left_out["deep"], "no");
        let lists = &policy.preferred_by_complexity["fix"];
        assert_eq!(lists[&Complexity::Complex], ["quick"]);
        assert_eq!(policy.preferred["x"], ["other"]);
        // An empty list stays, so that no other list replaces it.
        assert!(policy.preferred["y"].is_empty());

        // A later restriction only removes.
        let later = policy.narrowed(Some(&samples::names(&["quick", "deep"])));
        assert_eq!(later.allowed_profiles, Some(samples::names(&["quick"])));
        assert_eq!(policy.narrowed(None), policy);
    }

    #[test]
    fn an_approval_needs_a_list_a_profile_and_valid_percentages() {
        let none = BTreeMap::new();
        let settings = RoutingConfig::default();
        assert_eq!(settings.approve(&none), Err(ApprovalError::NoList));
        let settings = RoutingConfig {
            allowed_profiles: Some(Vec::new()),
            ..samples::routing()
        };
        let refused = settings.approve(&none).unwrap_err();
        assert!(matches!(&refused, ApprovalError::NoProfile { left_out } if left_out.len() == 3));
        let settings = RoutingConfig {
            reserve_percent: PERCENT_HOLD,
            ..samples::routing()
        };
        assert_eq!(settings.approve(&none), Err(ApprovalError::Percent));
    }
}
