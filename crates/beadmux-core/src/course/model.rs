//! The definition of a course. It has only intent that a second bead can use
//! too: no bead, no session, no evidence, no permission and no credential has
//! a field here. An unknown field is an error, so a file cannot add a command.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::catalog::{self, Action, ActionKind, Effect, Fact};
use super::check::{FailureKind, is_navpoint_id, responses, target};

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

/// The way of one return: the navpoints that run again after a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// The id of the navpoint that fails.
    pub from: String,
    /// The kind of the failure.
    pub on: FailureKind,
    /// The id of the navpoint where the course continues.
    pub to: String,
    /// The ids from `to` to `from`, in their order. Empty: `to` is not
    /// earlier, so the return is not valid.
    pub repeats: Vec<String>,
}

/// The order of the CI and the pull request ([`Course::ci_order`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiOrder {
    /// The draft pull request comes before the CI.
    pub has_draft: bool,
    pub steps: Vec<&'static str>,
}

impl CiOrder {
    /// What the workflows of the project must do for this order.
    pub fn needs(&self) -> &'static str {
        if self.has_draft {
            "The project needs a workflow that runs for a pull request."
        } else {
            "The project needs a workflow that runs for a push of the branch. If its CI runs only \
             for pull requests, use the workflow \"Draft PR before CI\"."
        }
    }
}

impl std::fmt::Display for CiOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.steps.join(" → "))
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

    /// True for the course of one action alone ([`Course::standalone`]).
    pub fn is_standalone(&self) -> bool {
        matches!(&self.navpoints[..], [only] if only.on_failure == FailureRules::stop())
    }

    /// The course that starts on a bead. An action such as the tests needs
    /// only a commit, but its voyage also needs the identity of the bead.
    #[must_use]
    pub fn for_bead(mut self) -> Self {
        self.starts_with.insert(Fact::Bead);
        self
    }

    /// The course that starts on a Linear issue. One action alone never gets
    /// an import.
    #[must_use]
    pub fn for_linear(self) -> Self {
        if self.is_standalone() {
            self
        } else {
            self.from_linear()
        }
    }

    /// A course from actions that ran alone, in the order of their runs, each
    /// with `true` when it passed. A run that did not pass and has the same
    /// action after it is a retry, and so is the same run a second time: the
    /// course gets only the last one. It gets no value of a run.
    pub fn from_runs(name: &str, runs: &[(NavpointDef, bool)]) -> Self {
        let mut course = Self::new(name, []);
        for (at, (def, passed)) in runs.iter().enumerate() {
            let retried = runs
                .get(at + 1)
                .is_some_and(|(next, _)| next == def || (!passed && next.action == def.action));
            if !retried {
                course.insert(usize::MAX, def.clone(), FailureRules::default());
            }
        }
        course.fit_inputs();
        course
    }

    /// Sets the facts of the start after a change of the navpoints: the issue,
    /// the facts that no navpoint gives, and the old facts that a navpoint
    /// still needs before another one gives them. A fact that only a later
    /// navpoint gives does not become a start value: the order is wrong, and
    /// [`Course::problems`] tells it.
    pub fn fit_inputs(&mut self) {
        let actions = || self.navpoints.iter().filter_map(|n| n.def.action());
        let all: BTreeSet<Fact> = actions().flat_map(|a| a.gives).copied().collect();
        let mut given: BTreeSet<Fact> = BTreeSet::new();
        let mut starts: BTreeSet<Fact> = BTreeSet::new();
        for action in actions() {
            starts.extend(action.needs.iter().filter(|&need| {
                !given.contains(need) && (!all.contains(need) || self.starts_with.contains(need))
            }));
            given.extend(action.gives);
        }
        // A voyage has one issue.
        if starts.contains(&Fact::LinearIssue) {
            starts.remove(&Fact::Bead);
        } else {
            starts.insert(Fact::Bead);
        }
        self.starts_with = starts;
    }

    /// The ways of all returns.
    pub fn routes(&self) -> Vec<Route> {
        let position = |id: &str| self.navpoints.iter().position(|n| n.id == id);
        let mut routes = Vec::new();
        for (at, navpoint) in self.navpoints.iter().enumerate() {
            for (on, response) in responses(navpoint) {
                let Some(to) = target((on, response)) else {
                    continue;
                };
                let way = position(to)
                    .filter(|&to| to < at)
                    .and_then(|to| self.navpoints.get(to..=at))
                    .unwrap_or_default();
                routes.push(Route {
                    from: navpoint.id.clone(),
                    on,
                    to: to.to_owned(),
                    repeats: way.iter().map(|n| n.id.clone()).collect(),
                });
            }
        }
        routes
    }

    /// The returns that a change of the order gives another meaning: each way
    /// in this course and in `after`. A return is the same when it repeats the
    /// same navpoints. A navpoint that only one of the courses has does not
    /// count.
    pub fn changed_routes(&self, after: &Self) -> Vec<(Route, Route)> {
        let shared = |route: &Route| -> BTreeSet<String> {
            let ids = route.repeats.iter();
            let both = ids.filter(|id| self.navpoint(id).is_some() && after.navpoint(id).is_some());
            both.cloned().collect()
        };
        let new = after.routes();
        let old = self.routes().into_iter();
        old.filter_map(|old| {
            let same = |new: &&Route| new.from == old.from && new.on == old.on && new.to == old.to;
            let new = new.iter().find(same)?.clone();
            let broken = old.repeats.is_empty() != new.repeats.is_empty();
            (broken || shared(&old) != shared(&new)).then_some((old, new))
        })
        .collect()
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

    /// The remote steps in their order, when the course waits for the CI.
    pub fn ci_order(&self) -> Option<CiOrder> {
        let kind = |step: &Navpoint| step.def.action().map(|action| action.kind);
        let kinds: Vec<ActionKind> = self.navpoints.iter().filter_map(kind).collect();
        let at = |kind| kinds.iter().position(|&own| own == kind);
        let ci = at(ActionKind::CheckCi)?;
        let has_draft = at(ActionKind::OpenDraftPullRequest).is_some_and(|draft| draft < ci);
        let word = |kind: ActionKind| match kind {
            ActionKind::PushBranch => Some("push the branch"),
            ActionKind::OpenDraftPullRequest => Some("open the draft PR"),
            ActionKind::CheckCi if has_draft => Some("wait for the CI of the PR"),
            ActionKind::CheckCi => Some("wait for the CI of the branch"),
            ActionKind::OpenPullRequest => Some("open the PR"),
            ActionKind::MarkReady => Some("mark the same PR ready"),
            _ => None,
        };
        let steps: Vec<&'static str> = kinds.into_iter().filter_map(word).collect();
        (steps.len() > 1).then_some(CiOrder { has_draft, steps })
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
