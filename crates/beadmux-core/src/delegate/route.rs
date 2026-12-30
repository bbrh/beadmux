//! The choice of a profile for each bead of a routed run (ARCHITECTURE 8.38).
//!
//! The operator approves a policy at the start of the run
//! ([`super::RunRecord::routing`]). The coordinator gives only the
//! classification of a bead ([`Classification`]), and [`Router`] selects a
//! profile of the policy with [`recommend_from_list`]. A project can remove
//! choices later ([`RouteFacts::allowed`]), and nothing can add one.
//!
//! The choice comes last, after each other rule of a dispatch. A bead without
//! a choice gets a [`HoldReason`]: it uses no slot, no claim and no attempt.
//! The functions of this module do no I/O.

use std::collections::BTreeMap;
use std::fmt;

use beadmux_beads::Bead;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::handoff::one_line;
use super::select::{HoldReason, SelectInput, Selection, select_with};
use crate::capacity::Report;
use crate::resources::time_text;
use crate::routing::{
    Complexity, Outcome, Profile, ProfileCheck, Recommendation, Rejected, Request, RoutingConfig,
    Task, recommend_from_list,
};

/// The longest reason of a choice in the run record, in characters.
const REASON_CHARS: usize = 900;

/// The classification of a bead in the words of the coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub kind: String,
    pub complexity: String,
}

/// The classifications of one dispatch, by bead id.
pub type Tasks = BTreeMap<String, Classification>;

/// Why the run gave a worker its profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteCode {
    /// The first profile of the list qualified.
    Preferred,
    /// The profiles before it did not qualify.
    Fallback,
}

impl RouteCode {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preferred => "preferred",
            Self::Fallback => "fallback",
        }
    }
}

/// The recorded choice for a worker. A retry and a restart keep it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// The name of the profile at the approval.
    pub profile: String,
    /// The agent, the model and the effort.
    #[serde(flatten)]
    pub choice: Profile,
    pub task: Task,
    pub code: RouteCode,
    pub reason: String,
    /// The time of the choice.
    pub at: DateTime<Utc>,
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "profile {} ({}) for {}, {}: {}",
            self.profile,
            self.choice,
            self.task,
            self.code.as_str(),
            self.reason
        )
    }
}

/// What the choice needs from the machine, read one time for each dispatch.
pub struct RouteFacts {
    /// The usage limits, and the agents that work before the dispatch.
    pub report: Report,
    /// The present `routing.allowed_profiles` of the project.
    pub allowed: Option<Vec<String>>,
    /// Tells if a worker can start with a profile now.
    pub check: Box<dyn Fn(&Profile) -> ProfileCheck + Send + Sync>,
}

/// The task of `bead`, or why the dispatch refuses it.
fn task_of(policy: &RoutingConfig, tasks: &Tasks, bead: &str) -> Result<Task, HoldReason> {
    let types = || policy.task_types().into_iter().map(str::to_owned).collect();
    let Some(given) = tasks.get(bead) else {
        return Err(HoldReason::NotClassified { types: types() });
    };
    let mut known = Complexity::ALL.into_iter();
    known
        .find(|complexity| complexity.id() == given.complexity)
        .map(|complexity| Task {
            kind: given.kind.clone(),
            complexity,
        })
        .filter(|task| policy.list(task).is_some())
        .ok_or_else(|| HoldReason::UnknownTask {
            given: given.clone(),
            types: types(),
        })
}

/// The selection with only the classifications, and the tasks that need a
/// profile. Without such a task, nobody has to read the usage limits.
pub(super) fn classified(
    policy: &RoutingConfig,
    tasks: &Tasks,
    input: &SelectInput<'_>,
) -> (Selection, Vec<Task>) {
    let selection = select_with(input, &mut |bead| {
        task_of(policy, tasks, bead.id.as_str()).err()
    });
    let mut needed: Vec<Task> = Vec::new();
    if !selection.starts.is_empty() {
        // A capacity hold gives its slot to a bead that is not in the starts
        // now, so all tasks count.
        for task in tasks.keys().flat_map(|bead| task_of(policy, tasks, bead)) {
            if !needed.contains(&task) {
                needed.push(task);
            }
        }
    }
    (selection, needed)
}

/// Selects the profiles of one dispatch.
pub(super) struct Router<'a> {
    policy: RoutingConfig,
    tasks: &'a Tasks,
    facts: &'a RouteFacts,
    at: DateTime<Utc>,
    /// The workers that this dispatch starts, by agent. The report is older,
    /// so it does not count them.
    started: BTreeMap<String, usize>,
    pub routes: BTreeMap<String, Route>,
}

impl<'a> Router<'a> {
    pub fn new(
        policy: &RoutingConfig,
        tasks: &'a Tasks,
        facts: &'a RouteFacts,
        at: DateTime<Utc>,
    ) -> Self {
        Self {
            policy: policy.narrowed(facts.allowed.as_deref()),
            tasks,
            facts,
            at,
            started: BTreeMap::new(),
            routes: BTreeMap::new(),
        }
    }

    /// Selects the profile of `bead`. A reason: the bead gets no worker.
    pub fn choose(&mut self, bead: &Bead) -> Option<HoldReason> {
        let bead = bead.id.as_str();
        let task = match task_of(&self.policy, self.tasks, bead) {
            Ok(task) => task,
            Err(refused) => return Some(refused),
        };
        let answer = recommend_from_list(&Request {
            routing: &self.policy,
            report: &self.facts.report,
            task: &task,
            pin: None,
            check: self.facts.check.as_ref(),
            started: &self.started,
        });
        let Some(choice) = answer.choice() else {
            return Some(HoldReason::Capacity(Box::new(answer)));
        };
        let route = Route {
            profile: choice.name.clone(),
            choice: choice.profile.clone(),
            task,
            code: if answer.rejected.is_empty() {
                RouteCode::Preferred
            } else {
                RouteCode::Fallback
            },
            reason: one_line(&reason(&answer), REASON_CHARS),
            at: self.at,
        };
        let agent = route.choice.agent.clone();
        *self.started.entry(agent).or_default() += 1;
        self.routes.insert(bead.to_owned(), route);
        None
    }
}

/// Why the answer has its profile: also what speaks against the profiles
/// before it, and what is not known.
fn reason(answer: &Recommendation) -> String {
    let mut parts = vec![answer.reason()];
    parts.extend(answer.rejected.iter().map(rejected_text));
    parts.extend(answer.gaps.iter().map(|gap| format!("not known: {gap}")));
    parts.join("; ")
}

/// The approved policy, one line for each fact: the percentages, the profiles
/// and the lists.
pub fn policy_lines(policy: &RoutingConfig) -> Vec<String> {
    let mut lines = vec![format!(
        "keep {}% of each usage limit, and {}% more for each worker that works",
        policy.reserve_percent, policy.worker_margin_percent
    )];
    let profiles = policy.profiles.iter();
    lines.extend(profiles.map(|(name, profile)| format!("profile {name}: {profile}")));
    for kind in policy.task_types() {
        let by_complexity = policy.preferred_by_complexity.get(kind);
        for complexity in Complexity::ALL {
            let list = by_complexity.and_then(|lists| lists.get(&complexity));
            lines.extend(list.map(|list| format!("{kind}, {complexity}: {}", in_order(list))));
        }
        let list = policy.preferred.get(kind);
        let of_each = |list| format!("{kind}, each other complexity: {}", in_order(list));
        lines.extend(list.map(|list| match by_complexity {
            Some(_) => of_each(list),
            None => format!("{kind}: {}", in_order(list)),
        }));
    }
    lines
}

fn in_order(list: &[String]) -> String {
    if list.is_empty() {
        "no approved profile".to_owned()
    } else {
        list.join(", then ")
    }
}

/// A profile that does not qualify, with all its reasons.
pub fn rejected_text(rejected: &Rejected) -> String {
    let reasons: Vec<String> = rejected.reasons.iter().map(ToString::to_string).collect();
    format!("not {}: {}", rejected.name, reasons.join(", "))
}

/// The next known reset of a capacity hold as text.
pub fn reset_text(answer: &Recommendation) -> String {
    match &answer.outcome {
        Outcome::Hold {
            next_reset: Some(reset),
            ..
        } => format!(
            "the next known reset is at {}, for {}",
            time_text(&reset.at),
            reset.profile
        ),
        _ => "no reset is known".to_owned(),
    }
}

/// The text of [`HoldReason::Capacity`].
pub(super) fn hold_text(answer: &Recommendation) -> String {
    let mut parts = vec![
        format!("no approved profile qualifies now for {}", answer.task),
        reset_text(answer),
    ];
    parts.extend(answer.rejected.iter().map(rejected_text));
    parts.join("; ")
}

#[cfg(test)]
mod tests;
