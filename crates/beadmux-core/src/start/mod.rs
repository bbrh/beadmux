//! The one request for new work, and its preview (ARCHITECTURE 8.49).
//!
//! A [`Request`] is one run: an agent on a bead, a workflow on an issue, or a
//! coordinator for a scope of beads ([`coordinated`]). One step alone is a
//! workflow with one step. A [`Preview`] is the checked request
//! with all values that the start uses. It starts nothing. Only the
//! [`Consent`] for exactly this preview permits what needs the operator.

use beadmux_beads::{BeadDetail, BeadId};

use crate::course::catalog;
use crate::course::publish::{Grant, Permission};
use crate::course::runner::check_available;
use crate::course::{
    CheckedStart, Course, CourseError, CourseStore, Environment, Fact, NavpointDef, StartInputs,
    examples,
};
use crate::finish::{self, Finish};
use crate::promote::{SessionPromotion, StartValues};
use crate::runtime::StartOptions;

pub mod coordinated;

pub use coordinated::{CoordinatedPreview, CoordinatedRequest, PublishChoice};

/// An error of a request or of its preview. Nothing started.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("unknown workflow {0:?}")]
    UnknownWorkflow(String),
    #[error("unknown step {0:?}")]
    UnknownStep(String),
    #[error(transparent)]
    Workflow(#[from] CourseError),
    #[error("a simulation cannot publish")]
    SimulatedPublication,
    /// The settings of the machine do not permit the start.
    #[error("{0}")]
    Refused(String),
    #[error(
        "the workflow writes to a remote service. Permit it for this run with --publish-remote"
    )]
    NoPermission,
    #[error("nothing started: you did not accept the publishing of this preview")]
    NotAccepted,
    #[error("nothing started: the plan is not the one that you accepted")]
    Changed,
    /// A queued run needs the claim of its bead. The text has the reason.
    #[error("{0}")]
    NoClaim(String),
    #[error("nothing started: a coordinated run needs the yes of the operator to its preview")]
    NoYes,
    #[error("a coordinated run cannot wait in the queue. Start it with `bdm delegate`")]
    NotQueued,
}

/// The request for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// One agent on one bead, without a workflow.
    Agent(Box<AgentRequest>),
    /// The steps of a workflow, or one step alone.
    Workflow(WorkflowRequest),
    /// One coordinator for a scope of beads.
    Coordinated(Box<CoordinatedRequest>),
}

/// An agent on a bead. The default options use the settings of the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRequest {
    pub bead: BeadId,
    /// The title that the caller knows. `None`: the preview reads the bead and
    /// fails when `bd` does not give it.
    pub title: Option<String>,
    /// The agent, the directory and the prompt. The preview sets
    /// `promotion` and `paths`, and only a [`Consent`] sets `stage_confirmed`.
    pub options: StartOptions,
    /// The promotion and the expected paths. `None`: the preview reads them.
    pub values: Option<StartValues>,
}

/// A workflow on one issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRequest {
    pub issue: Issue,
    pub steps: Steps,
    /// The values in addition to the issue, for example the target branch.
    pub inputs: StartInputs,
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    Bead(String),
    /// The key of a Linear issue. The case does not matter.
    Linear(String),
}

/// Where the steps come from. None of them gives a value or a permission of an
/// older run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Steps {
    /// The name of a built-in or a saved workflow.
    Named(String),
    /// The definition of an earlier run.
    OfRun(String),
    /// One step alone: the id of an action, or the name of a variant.
    Alone(String),
    /// A definition in hand, for example a recent one or the one of the editor.
    Given(Box<Course>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Fake actions: no bead, no agent and no service.
    Simulation,
    /// Real actions. Without a grant, the run stays on the machine.
    Real(Option<Grant>),
}

impl Steps {
    /// The steps themselves. It only reads.
    pub fn definition(&self, store: &CourseStore) -> Result<Course, StartError> {
        Ok(match self {
            Self::Given(course) => course.as_ref().clone(),
            Self::OfRun(id) => store.snapshot(id)?.reuse(),
            Self::Named(name) => examples::all()
                .into_iter()
                .chain(store.load()?.courses)
                .find(|course| course.name == *name)
                .ok_or_else(|| StartError::UnknownWorkflow(name.clone()))?,
            Self::Alone(name) => Course::standalone(match catalog::find(name) {
                Some(action) => NavpointDef::plain(action.id),
                None => NavpointDef::built_in()
                    .into_iter()
                    .chain(store.load()?.navpoints)
                    .find(|def| def.name == *name)
                    .ok_or_else(|| StartError::UnknownStep(name.clone()))?,
            }),
        })
    }
}

impl WorkflowRequest {
    /// The request for a start that a window checked already.
    pub fn of(start: &CheckedStart, mode: Mode) -> Result<Self, StartError> {
        let mut inputs = start.inputs().clone();
        let issue = match (
            inputs.remove(&Fact::Bead),
            inputs.remove(&Fact::LinearIssue),
        ) {
            (Some(bead), None) => Issue::Bead(bead),
            (None, Some(key)) => Issue::Linear(key),
            _ => return Err(CourseError::Issue.into()),
        };
        Ok(Self {
            issue,
            steps: Steps::Given(Box::new(start.course().clone())),
            inputs,
            mode,
        })
    }

    /// Finds the definition and does all checks of a start. It only reads.
    pub fn check(
        &self,
        store: &CourseStore,
        env: &Environment<'_>,
    ) -> Result<CheckedStart, StartError> {
        let course = self.steps.definition(store)?;
        let mut inputs = self.inputs.clone();
        let course = match &self.issue {
            Issue::Bead(id) => {
                inputs.insert(Fact::Bead, id.clone());
                course.for_bead()
            }
            Issue::Linear(key) => {
                inputs.insert(Fact::LinearIssue, key.to_ascii_uppercase());
                course.for_linear()
            }
        };
        let start = course.start(inputs, env)?;
        if self.mode == Mode::Simulation && start.course().publishes() {
            return Err(StartError::SimulatedPublication);
        }
        Ok(start)
    }
}

/// What a start does. It is data: no claim, no record and no session exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Agent(Box<AgentPreview>),
    Workflow(Box<WorkflowPreview>),
    Coordinated(Box<CoordinatedPreview>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPreview {
    /// The complete id.
    pub bead: BeadId,
    pub title: String,
    /// The bead, when the preview read it.
    pub detail: Option<BeadDetail>,
    /// The options with the promotion and the expected paths.
    pub options: StartOptions,
    /// The plan with the stage of the bead. Without a consent, the work stays
    /// on its branch.
    pub finish: Finish,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowPreview {
    pub start: CheckedStart,
    pub is_simulation: bool,
    /// What the run can publish after the consent.
    pub publishing: Option<Publishing>,
    /// Why the settings of the machine refuse the start.
    pub refusal: Option<String>,
}

/// A permission that the operator can give, with what will hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publishing {
    pub permission: Permission,
    /// The git hooks that hold each push.
    pub hooks: Vec<String>,
    /// `promote.evaluator` is on, and a run cannot ask it.
    pub evaluator: bool,
}

impl WorkflowPreview {
    fn finish(&self) -> Finish {
        let publishing = self.publishing.as_ref();
        let stops = publishing.map(|own| finish::publishing_stops(&own.hooks, own.evaluator));
        let refusal = self.refusal.as_deref().map(finish::refused);
        Finish::of_workflow(
            self.start.course(),
            self.start.inputs(),
            self.is_simulation,
            publishing.map(|own| &own.permission),
            refusal
                .into_iter()
                .chain(stops.unwrap_or_default())
                .collect(),
        )
    }
}

/// What needs the operator before a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask<'a> {
    /// Without a yes, the agent starts and its work stays on its branch.
    Stage(&'a SessionPromotion),
    /// Without a yes, nothing starts.
    Publish(&'a Publishing),
    /// Without a yes, nothing starts. The preview has the authority of the
    /// whole run.
    Coordinate(&'a CoordinatedPreview),
}

/// The yes of the operator to one preview. It has no use for another preview,
/// also not for a later version of the same one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consent(Preview);

/// An authorized start ([`Preview::authorize`]).
#[derive(Debug)]
pub enum Work {
    Agent(Box<AgentPreview>),
    Workflow(CheckedStart, How),
    Coordinated(Box<CoordinatedPreview>),
}

/// How a workflow starts.
#[derive(Debug)]
pub enum How {
    Simulation,
    /// The run stays on the machine.
    Local,
    Permitted(Box<Permission>),
}

impl Preview {
    /// The steps of the run and where it stops. It is a part of what the
    /// operator accepts, and it permits nothing by itself.
    pub fn finish(&self) -> Finish {
        match self {
            Self::Agent(plan) => plan.finish.clone(),
            Self::Workflow(plan) => plan.finish(),
            Self::Coordinated(plan) => plan.finish.clone(),
        }
    }

    /// Why this start is not possible, also with a consent.
    pub fn check(&self) -> Result<(), StartError> {
        let Self::Workflow(plan) = self else {
            return Ok(());
        };
        let course = plan.start.course();
        if let Some(reason) = &plan.refusal {
            return Err(StartError::Refused(reason.clone()));
        }
        check_available(course)?;
        match (course.publishes(), plan.is_simulation, &plan.publishing) {
            (true, true, _) | (_, true, Some(_)) => Err(StartError::SimulatedPublication),
            (true, false, None) => Err(StartError::NoPermission),
            _ => Ok(()),
        }
    }

    /// The question for the operator. `None`: the start needs no consent.
    pub fn asks(&self) -> Option<Ask<'_>> {
        match self {
            Self::Agent(plan) => {
                let found = plan.options.promotion.as_ref();
                found.filter(|found| !found.is_none()).map(Ask::Stage)
            }
            Self::Workflow(plan) => plan.publishing.as_ref().map(Ask::Publish),
            Self::Coordinated(plan) => Some(Ask::Coordinate(plan)),
        }
    }

    /// True when `now`, a later preview of the same request, has the same plan.
    /// Only the time of a permission can be different.
    pub fn is_current(&self, now: &Self) -> bool {
        let mut now = now.clone();
        if let (Self::Workflow(seen), Self::Workflow(now)) = (self, &mut now)
            && let (Some(seen), Some(now)) = (&seen.publishing, &mut now.publishing)
        {
            now.permission.at = seen.permission.at;
        }
        *self == now
    }

    /// Records that the operator saw this preview and said yes.
    pub fn accept(&self) -> Consent {
        Consent(self.clone())
    }

    /// The start with what the operator permitted. A consent for another
    /// preview refuses it.
    pub fn authorize(self, consent: Option<&Consent>) -> Result<Work, StartError> {
        self.check()?;
        if consent.is_some_and(|consent| consent.0 != self) {
            return Err(StartError::Changed);
        }
        // No agent can confirm a stage, also with a consent.
        let is_operator = match &self {
            Self::Agent(plan) => plan.options.caller.is_none(),
            // The driver checks the caller again.
            Self::Workflow(_) | Self::Coordinated(_) => true,
        };
        let is_accepted = consent.is_some() && is_operator;
        Ok(match self {
            Self::Agent(mut plan) => {
                plan.options.stage_confirmed = is_accepted;
                Work::Agent(plan)
            }
            Self::Workflow(plan) => {
                let how = match plan.publishing {
                    Some(_) if !is_accepted => return Err(StartError::NotAccepted),
                    Some(publishing) => How::Permitted(Box::new(publishing.permission)),
                    None if plan.is_simulation => How::Simulation,
                    None => How::Local,
                };
                Work::Workflow(plan.start, how)
            }
            Self::Coordinated(_) if !is_accepted => return Err(StartError::NoYes),
            Self::Coordinated(plan) => Work::Coordinated(plan),
        })
    }
}

#[cfg(test)]
mod tests;
