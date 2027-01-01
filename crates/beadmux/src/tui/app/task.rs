//! The task of the start window (ARCHITECTURE 8.37): the type and the complexity
//! that the operator selects, and the profile that `bdm` recommends for them.
//! Only the key `a` puts the profile into the window.

use std::collections::BTreeMap;

use beadmux_core::capacity::Report;
use beadmux_core::routing::{
    Complexity, Recommendation, Request, RoutingConfig, RoutingMode, Task, recommend,
};
use beadmux_core::usage::Feature;

use super::capacity::CapacityLoads;
use super::start::{StartField, StartForm};
use super::{App, Level};

/// The state of the fields `Task` and `Complexity`.
#[derive(Debug, Clone)]
pub struct StartTask {
    routing: RoutingConfig,
    /// The types with a list, in the order of their names.
    pub types: Vec<String>,
    /// The index in `types`. `None`: no recommendation.
    pub kind: Option<usize>,
    pub complexity: Complexity,
    /// `None` before the first read.
    pub report: Option<Report>,
    pub(super) loads: CapacityLoads,
    /// The first answer has its use (ARCHITECTURE 8.34).
    pub(super) counted: bool,
}

impl StartTask {
    /// `None`: the operator did not turn the mode on, or no type has a list.
    pub(super) fn new(routing: &RoutingConfig) -> Option<Self> {
        let types = routing.task_types().into_iter().map(str::to_owned);
        let types: Vec<String> = types.collect();
        (routing.mode == RoutingMode::Recommend && !types.is_empty()).then(|| Self {
            routing: routing.clone(),
            types,
            kind: None,
            complexity: Complexity::default(),
            report: None,
            loads: CapacityLoads::default(),
            counted: false,
        })
    }

    /// The task that the operator selected.
    pub fn task(&self) -> Option<Task> {
        Some(Task {
            kind: self.types.get(self.kind?)?.clone(),
            complexity: self.complexity,
        })
    }

    /// True while Codex has a question for its limits.
    pub fn refreshing(&self) -> bool {
        self.loads.refreshing()
    }

    /// The agents whose model lists the check of the candidates needs.
    pub(super) fn agents(&self) -> Vec<String> {
        let task = self.task();
        let agents = task.map(|task| self.routing.candidate_agents(&task, None));
        agents.into_iter().flatten().map(str::to_owned).collect()
    }
}

impl StartForm {
    /// The answer for the selected task. `None`: no task, or no limits yet.
    pub fn recommendation(&self) -> Option<Recommendation> {
        let selected = self.task.as_ref()?;
        let task = selected.task()?;
        // The picked beads start together, all with the same agent.
        let more = self.picked.as_ref().map_or(0, |beads| beads.ids().len());
        let more = more.saturating_sub(1);
        let agents = self.agents.iter();
        let started: BTreeMap<String, usize> = agents.map(|a| (a.id.clone(), more)).collect();
        recommend(&Request {
            routing: &selected.routing,
            report: selected.report.as_ref()?,
            task: &task,
            pin: None,
            check: &|profile| {
                let (agent, models) = self.profile_agent(profile);
                profile.check(agent, models)
            },
            started: &started,
        })
        .ok()
    }
}

impl App {
    /// `a` in the fields of the task: selects the recommended profile, as the
    /// field `Profile` does. A hold changes nothing.
    pub(super) fn use_recommended(&mut self, form: &mut StartForm) {
        let answer = form.recommendation();
        let choice = answer.as_ref().and_then(Recommendation::choice);
        let index = choice.and_then(|choice| {
            let mut names = form.profiles.iter().map(|(name, _)| name);
            names.position(|name| *name == choice.name)
        });
        match index {
            Some(index) => {
                form.select_profile(Some(index));
                form.select_field(StartField::Profile);
                self.used(Feature::RoutingAccept);
            }
            None => self.flash(Level::Info, NO_PROFILE.to_owned()),
        }
    }
}

const NO_PROFILE: &str = "bdm recommends no profile now. You can choose one by hand.";
