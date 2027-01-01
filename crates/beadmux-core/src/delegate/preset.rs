//! The workflow presets of a coordinated run: to plan, to implement, or to
//! combine verified work. A preset is only the name and the steps. The start
//! needs the yes of the operator ([`crate::start`]), and the run record has
//! the scope and the limits, so a preset gives no authority.

use super::RunMode;

/// A step of a preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresetStep {
    /// The id in the output. Scripts use it.
    pub id: &'static str,
    pub name: &'static str,
    /// What happens in the step.
    pub text: &'static str,
}

/// The steps of a coordinated run of one mode.
#[derive(Debug, PartialEq, Eq)]
pub struct Preset {
    pub title: &'static str,
    pub steps: &'static [PresetStep],
}

/// The step that only the operator does.
pub const APPLY: &str = "apply";

/// The step that makes the proposal branch.
pub const INTEGRATE: &str = "integrate";

/// The last step of [`Preset`] for [`RunMode::Deliver`]. Only a run with the
/// authority to publish has it.
pub const PUBLISH: &str = "publish";

const fn step(id: &'static str, name: &'static str, text: &'static str) -> PresetStep {
    PresetStep { id, name, text }
}

const PLAN: Preset = Preset {
    title: "Plan beads",
    steps: &[
        step(
            "plan",
            "Plan",
            "the coordinator proposes beads, and bdm writes none of them",
        ),
        step(
            APPLY,
            "Accept the plan",
            "you accept the proposal, and bdm writes its beads",
        ),
    ],
};

const IMPLEMENT: Preset = Preset {
    title: "Implement beads",
    steps: &[step(
        "implement",
        "Implement",
        "one worker for each bead works on its own branch, and the coordinator checks each result",
    )],
};

const DELIVER: Preset = Preset {
    title: "Deliver beads",
    steps: &[
        step(
            INTEGRATE,
            "Integrate",
            "bdm combines the verified commits on the proposal branch",
        ),
        step("review", "Review", "agents review the combined result"),
        step(
            "run-tests",
            "Run tests",
            "a sandboxed session runs your checks",
        ),
        step(
            PUBLISH,
            "Publish",
            "bdm pushes the proposal branch and opens one pull request",
        ),
    ],
};

impl Preset {
    pub fn of(mode: RunMode) -> &'static Self {
        match mode {
            RunMode::Plan => &PLAN,
            RunMode::Implement => &IMPLEMENT,
            RunMode::Deliver => &DELIVER,
        }
    }

    /// The steps of a run that has the authority to publish, or has not.
    pub fn steps_for(&self, publishes: bool) -> impl Iterator<Item = &'static PresetStep> {
        let steps = self.steps.iter();
        steps.filter(move |step| publishes || step.id != PUBLISH)
    }
}
