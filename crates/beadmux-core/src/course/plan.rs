//! The change of the remaining steps of a paused voyage (ARCHITECTURE 8.42).
//!
//! `start.json` never changes. The progress record keeps each new course, so
//! the attempts and the old steps stay readable. [`Voyage::check_plan`] makes
//! a [`CheckedPlan`], and only [`Runner::revise`] stores it.

use std::collections::BTreeSet;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::catalog::{Effect, Executor};
use super::control::{HoldKind, refused};
use super::runner::{Runner, State, Voyage, check_available};
use super::{CheckedStart, Course, CourseError, Environment, Navpoint, Result};
use crate::decisions::Backend;
use crate::delegate::StepCaller;

const STEP: &str = "change the steps of";

/// Something that the new steps do outside the machine, and the old ones do
/// not.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScopeChange {
    /// The action with this id writes to a remote service.
    Publishes(String),
    /// The action with this id reads a remote service.
    ReadsRemote(String),
    /// The bead and the code go to the provider of this agent.
    Agent(String),
}

impl fmt::Display for ScopeChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Publishes(action) => write!(f, "{action} writes to a remote service"),
            Self::ReadsRemote(action) => write!(f, "{action} reads a remote service"),
            Self::Agent(agent) => {
                write!(
                    f,
                    "the agent {agent} sends the bead and the code to its provider"
                )
            }
        }
    }
}

pub(super) fn scope_text(changes: &[ScopeChange]) -> String {
    let texts: Vec<String> = changes.iter().map(ToString::to_string).collect();
    texts.join("; ")
}

/// One accepted change.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanChange {
    pub by: String,
    pub at: DateTime<Utc>,
    /// The complete course after the change.
    pub course: Course,
    /// What the operator permitted with this change.
    pub authorized: Vec<ScopeChange>,
}

/// New steps that passed all checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedPlan {
    /// The course that the operator changed.
    seen: Course,
    start: CheckedStart,
    scope: Vec<ScopeChange>,
}

impl CheckedPlan {
    pub fn course(&self) -> &Course {
        self.start.course()
    }

    /// The new steps in the form of a start, for the checks of a start.
    pub fn start(&self) -> &CheckedStart {
        &self.start
    }

    /// What [`Runner::revise`] needs a permission for.
    pub fn scope(&self) -> &[ScopeChange] {
        &self.scope
    }
}

impl Voyage {
    /// The course with the last change of its steps.
    pub fn course(&self) -> &Course {
        let last = self.progress.plans.last();
        last.map_or(&self.start.course, |plan| &plan.course)
    }

    /// The navpoint with this id, also one that a change removed after its
    /// attempts.
    pub fn step(&self, id: &str) -> Option<&Navpoint> {
        let plans = self.progress.plans.iter().rev().map(|plan| &plan.course);
        let mut courses = plans.chain([&self.start.course]);
        courses.find_map(|course| course.navpoint(id))
    }

    /// The number of steps at the start of the course that no change can
    /// touch: the completed ones, and the present one with an operation that
    /// has no result.
    pub fn fixed_steps(&self) -> usize {
        let steps = &self.course().navpoints;
        let at = steps.iter().position(|s| s.id == self.progress.current);
        at.unwrap_or(steps.len()) + usize::from(self.progress.outstanding.is_some())
    }

    /// Why the steps cannot change now.
    pub fn plan_problem(&self) -> Option<String> {
        let is_paused = self
            .hold
            .as_ref()
            .is_some_and(|h| h.kind == HoldKind::Pause);
        (self.progress.state != State::Paused || !is_paused).then(|| {
            format!(
                "pause the voyage first, because its state is {}",
                self.progress.state
            )
        })
    }

    /// Checks `course` as the new course of this voyage. The name and the
    /// start values do not change.
    pub fn check_plan(&self, course: &Course, env: &Environment<'_>) -> Result<CheckedPlan> {
        let mut course = course.clone();
        course.name.clone_from(&self.course().name);
        course.starts_with.clone_from(&self.course().starts_with);
        self.check_steps(&course)?;
        let start = course.start(self.start.inputs.clone(), env)?;
        if !self.progress.simulation {
            check_available(&course)?;
        }
        let default = &env.config.agent.default;
        let old = scope(self.course(), default);
        let new = scope(&course, default);
        let scope: Vec<ScopeChange> = new.difference(&old).cloned().collect();
        // Only the start of a voyage has the permission to publish.
        if scope.iter().any(|c| matches!(c, ScopeChange::Publishes(_))) {
            return Err(match self.progress.simulation {
                true => CourseError::Publication,
                false => CourseError::NotPermitted,
            });
        }
        Ok(CheckedPlan {
            seen: self.course().clone(),
            start,
            scope,
        })
    }

    /// The checks that depend on the progress.
    fn check_steps(&self, course: &Course) -> Result<()> {
        let id = &self.start.id;
        if let Some(problem) = self.plan_problem() {
            return Err(refused(id, STEP, problem));
        }
        let fixed = self.fixed_steps();
        let old = &self.course().navpoints;
        if course.navpoints.get(..fixed) != old.get(..fixed) {
            let reason = "a completed step or a step with an open operation cannot change";
            return Err(refused(id, STEP, reason));
        }
        // The present step can go away, but the voyage then needs another one.
        if course.navpoints.len() < fixed.max(1)
            || (self.progress.outstanding.is_none() && course.navpoints.len() == fixed)
        {
            let reason = "no step remains. Take the voyage over to end it";
            return Err(refused(id, STEP, reason));
        }
        // The attempts and the budgets belong to the id.
        for step in &course.navpoints {
            let ran = self.progress.attempts.iter().any(|a| a.navpoint == step.id);
            let action = self.step(&step.id).map(|old| &old.def.action);
            if ran && action != Some(&step.def.action) {
                let reason = format!("{} has attempts of another action", step.id);
                return Err(refused(id, STEP, reason));
            }
        }
        Ok(())
    }
}

/// What a course does outside the machine.
fn scope(course: &Course, default: &str) -> BTreeSet<ScopeChange> {
    let mut scope = BTreeSet::new();
    for step in &course.navpoints {
        let Some(action) = step.def.action() else {
            continue;
        };
        match action.effect {
            Effect::Local => {}
            Effect::ReadsRemote => {
                scope.insert(ScopeChange::ReadsRemote(action.id.into()));
            }
            Effect::Publishes => {
                scope.insert(ScopeChange::Publishes(action.id.into()));
            }
        }
        if matches!(action.executor, Executor::Agent(_)) {
            let choice = step.def.settings.agent.clone().unwrap_or_default();
            let agent = choice.agent.unwrap_or_else(|| default.to_owned());
            // An agent such as OpenCode names the provider in the model.
            let provider = choice.model.as_deref().and_then(|m| m.split_once('/'));
            scope.insert(ScopeChange::Agent(match provider {
                Some((provider, _)) => format!("{agent} ({provider})"),
                None => agent,
            }));
        }
    }
    scope
}

impl<B: Backend> Runner<'_, B> {
    /// Stores new remaining steps. The voyage stays paused. `authorized` has
    /// the changes of the external scope that the operator permitted.
    pub async fn revise(
        &self,
        caller: &StepCaller,
        id: &str,
        plan: CheckedPlan,
        authorized: Vec<ScopeChange>,
        operator: String,
    ) -> Result<Voyage> {
        caller.check_operator("change the steps of a voyage")?;
        let missing: Vec<ScopeChange> = plan
            .scope
            .iter()
            .filter(|change| !authorized.contains(change))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(CourseError::Scope(missing));
        }
        let id = id.to_owned();
        self.store
            .run(move |store| {
                let _control = store.lock_control(&id)?;
                let hold = store.hold(&id)?;
                let Some((_driver, progress)) = store.stopped(&id)? else {
                    return Err(CourseError::Busy(id));
                };
                let mut voyage = Voyage {
                    start: store.snapshot(&id)?,
                    progress,
                    hold,
                };
                if *voyage.course() != plan.seen {
                    return Err(CourseError::Changed(plan.seen.name));
                }
                let course = plan.start.course;
                voyage.check_steps(&course)?;
                if course.publishes() {
                    let permission = store.permission(&id)?;
                    let permission = permission.ok_or(CourseError::NotPermitted)?;
                    permission.covers(&course, &voyage.start.inputs)?;
                }
                let at = voyage.fixed_steps();
                let p = &mut voyage.progress;
                p.limits_minutes = course
                    .navpoints
                    .iter()
                    .filter_map(|step| Some((step.id.clone(), step.time_limit()?)))
                    .collect();
                if p.outstanding.is_none()
                    && let Some(next) = course.navpoints.get(at)
                {
                    p.select(&next.id);
                    p.state = State::Paused;
                }
                p.updated_at = Utc::now();
                p.plans.push(PlanChange {
                    by: operator,
                    at: p.updated_at,
                    course,
                    authorized: plan.scope,
                });
                store.save(p)?;
                Ok(voyage)
            })
            .await
    }
}
