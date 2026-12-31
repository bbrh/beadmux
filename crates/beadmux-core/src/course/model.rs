//! The definition of a course. It has only intent that a second bead can use
//! too: no bead, no session, no evidence, no permission and no credential has
//! a field here. An unknown field is an error, so a file cannot add a command.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::catalog::{self, Action, Effect, Fact};
use super::check::is_navpoint_id;

/// The agent of an action. `None` uses the setting of the operator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentChoice {
    /// The id of the agent definition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The model. It needs `agent`, because each agent has its own models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort level. It needs `agent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// The settings of a variant of an action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Instructions for the agent, in addition to the instructions of the
    /// action. Only for an agent action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// The agent. Only for an agent action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentChoice>,
    /// The names of configured checks. Empty: all checks of the project. Only
    /// for an action of the checks. The commands are in the global
    /// configuration file.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
}

/// A named variant of an action: an entry of the navpoint library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavpointDef {
    /// The name for the operator.
    pub name: String,
    /// The id of the action in the catalog.
    pub action: String,
    /// The settings.
    #[serde(default)]
    pub settings: Settings,
}

impl NavpointDef {
    /// The variant of the action `id` without settings. An id that is not in
    /// the catalog gives a definition that no check accepts.
    pub fn plain(id: &str) -> Self {
        Self {
            name: catalog::find(id)
                .map_or(id, |action| action.title)
                .to_owned(),
            action: id.to_owned(),
            settings: Settings::default(),
        }
    }

    /// The plain variant of each action.
    pub fn built_in() -> Vec<Self> {
        let actions = catalog::ACTIONS.iter();
        actions.map(|action| Self::plain(action.id)).collect()
    }

    /// The action in the catalog. `None`: this `bdm` does not know it.
    pub fn action(&self) -> Option<&'static Action> {
        catalog::find(&self.action)
    }
}

/// What the runner does after a failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Response {
    /// Runs the same navpoint again.
    Retry {
        /// How many times in one voyage. `None` has no end, so it is not
        /// valid.
        times: Option<u32>,
    },
    /// Continues at an earlier navpoint, with all navpoints after it.
    ReturnTo {
        /// The id of the navpoint.
        navpoint: String,
        /// How many times in one voyage. `None` has no end, so it is not
        /// valid.
        times: Option<u32>,
    },
    /// Asks the operator.
    Ask,
    /// Ends the voyage.
    Stop,
}

/// What the runner does when a `times` budget is empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Exhausted {
    /// Asks the operator.
    #[default]
    Ask,
    /// Ends the voyage.
    Stop,
}

/// The responses to the failures of a navpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FailureRules {
    /// The action has a result, and the work is not good: a criterion is
    /// missing, a check failed or a requirement is not clear.
    pub defect: Response,
    /// The action has no result: a tool is missing, a service does not
    /// answer or the time is over.
    pub trouble: Response,
    /// The end of a budget.
    pub exhausted: Exhausted,
}

impl Default for FailureRules {
    fn default() -> Self {
        Self {
            defect: Response::Ask,
            trouble: Response::Retry { times: Some(2) },
            exhausted: Exhausted::Ask,
        }
    }
}

impl FailureRules {
    /// Each failure ends the voyage.
    pub fn stop() -> Self {
        Self {
            defect: Response::Stop,
            trouble: Response::Stop,
            exhausted: Exhausted::Stop,
        }
    }
}

/// One occurrence of a variant in a course. After a success, the next
/// navpoint in the list follows. After the last one, the course is complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Navpoint {
    /// The identity in the course. It stays when the order changes, and a
    /// return names it.
    pub id: String,
    /// A copy of the variant. A later edit of the library does not change it.
    pub def: NavpointDef,
    /// The responses to failures.
    #[serde(default)]
    pub on_failure: FailureRules,
    /// The time limit of one attempt. `None`: the limit of the action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<u32>,
}

impl Navpoint {
    /// The time limit of one attempt. `None` only for an unknown action.
    pub fn time_limit(&self) -> Option<u32> {
        self.timeout_minutes
            .or_else(|| self.def.action().map(|action| action.timeout_minutes))
    }
}

/// An ordered list of navpoints for one bead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Course {
    /// The name for the operator.
    pub name: String,
    /// The facts that each start must give.
    pub starts_with: BTreeSet<Fact>,
    /// The navpoints, in their order.
    pub navpoints: Vec<Navpoint>,
}

impl Course {
    /// A course without navpoints.
    pub fn new(name: &str, starts_with: impl IntoIterator<Item = Fact>) -> Self {
        Self {
            name: name.to_owned(),
            starts_with: starts_with.into_iter().collect(),
            navpoints: Vec::new(),
        }
    }

    /// The course for one action alone. The start gives all facts that the
    /// action needs. The voyage ends after one attempt.
    pub fn standalone(def: NavpointDef) -> Self {
        let needs = def.action().map_or(&[][..], |action| action.needs);
        let mut course = Self::new(&def.name, needs.iter().copied());
        course.insert(0, def, FailureRules::stop());
        course
    }

    /// Puts a new occurrence of `def` at the position `at` (at most the end)
    /// and returns its id. The id is new. It is also not the target of a
    /// return, so an old return cannot get a new meaning.
    pub fn insert(&mut self, at: usize, def: NavpointDef, on_failure: FailureRules) -> String {
        let id = self.free_id(&def.action);
        let navpoint = Navpoint {
            id: id.clone(),
            def,
            on_failure,
            timeout_minutes: None,
        };
        let at = at.min(self.navpoints.len());
        self.navpoints.insert(at, navpoint);
        id
    }

    /// The course that starts from a Linear issue: with an import before the
    /// first navpoint. A course that needs no bead, or that has an import,
    /// does not change.
    #[must_use]
    pub fn from_linear(mut self) -> Self {
        if self.starts_with.remove(&Fact::Bead) {
            self.starts_with.insert(Fact::LinearIssue);
            let import = NavpointDef::plain("import-linear");
            self.insert(0, import, FailureRules::default());
        }
        self
    }

    /// The navpoint with this id.
    pub fn navpoint(&self, id: &str) -> Option<&Navpoint> {
        self.navpoints.iter().find(|navpoint| navpoint.id == id)
    }

    /// True when a navpoint writes to a remote service. Such a voyage needs a
    /// permission of the operator.
    pub fn publishes(&self) -> bool {
        let mut actions = self.navpoints.iter().filter_map(|n| n.def.action());
        actions.any(|action| action.effect == Effect::Publishes)
    }

    fn free_id(&self, action: &str) -> String {
        let base = if is_navpoint_id(action) {
            action
        } else {
            "navpoint"
        };
        let used: BTreeSet<&str> = self
            .navpoints
            .iter()
            .flat_map(|navpoint| {
                let rules = &navpoint.on_failure;
                let targets = [&rules.defect, &rules.trouble].map(|response| match response {
                    Response::ReturnTo { navpoint, .. } => Some(navpoint.as_str()),
                    Response::Retry { .. } | Response::Ask | Response::Stop => None,
                });
                targets.into_iter().flatten().chain([navpoint.id.as_str()])
            })
            .collect();
        if !used.contains(base) {
            return base.to_owned();
        }
        (2..)
            .map(|n| format!("{base}-{n}"))
            .find(|id| !used.contains(id.as_str()))
            .unwrap_or_default()
    }
}
