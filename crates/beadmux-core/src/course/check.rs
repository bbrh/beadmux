//! The checks of a course and of a start. They run before the execution and
//! give all problems at once.
//!
//! [`Course::problems`] needs only the definition. [`Course::start`] also
//! compares it with the agents and the checks of the machine and with the
//! values of the start. Only its result, a [`CheckedStart`], can become a
//! snapshot.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use super::catalog::{Executor, Fact};
use super::model::{AgentChoice, Course, Navpoint, NavpointDef, Response};
use super::{CourseError, Result};
use crate::agent::launch::{start_effort, start_model};
use crate::hidden::{filter_hidden, is_line_separator};
use crate::worktree::is_valid_review_branch_name;
use crate::{AgentRegistry, Config, EffortChoice, ModelChoice};

/// The largest number of navpoints in a course.
pub const NAVPOINTS_MAX: usize = 32;
/// The largest `times` budget.
pub const TIMES_MAX: u32 = 10;
/// The largest time limit of one attempt: one day.
pub const TIMEOUT_MINUTES_MAX: u32 = 24 * 60;
/// The longest name, in characters.
pub const NAME_MAX: usize = 80;
/// The longest instructions of a navpoint, in bytes.
pub const INSTRUCTIONS_MAX: usize = 16 * 1024;
const NAVPOINT_ID_MAX: usize = 64;
const VALUE_MAX: usize = 200;

/// The two kinds of failure ([`super::FailureRules`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// The action has a result, and the work is not good.
    Defect,
    /// The action has no result.
    Trouble,
}

impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Defect => "defect",
            Self::Trouble => "trouble",
        })
    }
}

/// One thing that is wrong. `navpoint` is the id of the navpoint, or the name
/// of a library entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error(
        "the name {0:?} is not one line of 1 to {NAME_MAX} visible characters without spaces at \
         the ends"
    )]
    Name(String),
    #[error("the course has no navpoint")]
    NoNavpoints,
    #[error("the course has {0} navpoints, and the limit is {NAVPOINTS_MAX}")]
    TooManyNavpoints(usize),
    #[error(
        "the navpoint id {0:?} is not 1 to {NAVPOINT_ID_MAX} lowercase letters, digits and `-`, \
         or it does not start with a letter"
    )]
    NavpointId(String),
    #[error("two navpoints have the id {0:?}")]
    DuplicateId(String),
    #[error("{navpoint}: unknown action {action:?}")]
    UnknownAction { navpoint: String, action: String },
    #[error("{navpoint}: the action {action} does not use the setting `{setting}`")]
    UnusedSetting {
        navpoint: String,
        action: &'static str,
        setting: &'static str,
    },
    #[error(
        "{navpoint}: the instructions are empty, are longer than {INSTRUCTIONS_MAX} bytes or have \
         a hidden character"
    )]
    Instructions { navpoint: String },
    #[error("{navpoint}: a model or an effort needs the agent that it is for")]
    ChoiceWithoutAgent { navpoint: String },
    #[error(
        "{navpoint}: the time limit of {minutes} minutes is not from 1 to {TIMEOUT_MINUTES_MAX}"
    )]
    TimeLimit { navpoint: String, minutes: u32 },
    #[error("{navpoint}: the response to a {on} has no `times` limit, so the loop can be endless")]
    UnlimitedLoop { navpoint: String, on: FailureKind },
    #[error("{navpoint}: the response to a {on} has times = {times}, not 1 to {TIMES_MAX}")]
    Times {
        navpoint: String,
        on: FailureKind,
        times: u32,
    },
    #[error("{navpoint}: the response to a {on} returns to {target:?}, which is not in the course")]
    ReturnToUnknown {
        navpoint: String,
        on: FailureKind,
        target: String,
    },
    #[error("{navpoint}: the response to a {on} returns to {target:?}, which is not earlier")]
    ReturnNotEarlier {
        navpoint: String,
        on: FailureKind,
        target: String,
    },
    #[error("{navpoint} needs {input}: {}", missing_text(later.as_deref()))]
    MissingInput {
        navpoint: String,
        input: Fact,
        /// The first navpoint after this one that gives the input.
        later: Option<String>,
    },
    #[error(
        "{navpoint} needs {input}, which is stale or gone after the return from {from} to {target}"
    )]
    LostInput {
        navpoint: String,
        input: Fact,
        from: String,
        target: String,
    },
    #[error("{navpoint}: {reason}")]
    Agent { navpoint: String, reason: String },
    #[error("{navpoint}: this project has no configured check ([[delegate.checks]])")]
    NoChecks { navpoint: String },
    #[error("{navpoint}: this project has no configured check with the name {check:?}")]
    UnknownCheck { navpoint: String, check: String },
    #[error("the start does not give {0}")]
    MissingValue(Fact),
    #[error("the start gives {0}, but the course does not ask for it")]
    ExtraValue(Fact),
    #[error("the value for {fact} is not valid: {}", value_rule(*fact))]
    Value { fact: Fact },
}

fn missing_text(later: Option<&str>) -> String {
    match later {
        Some(later) => format!("only the later navpoint {later} gives it"),
        None => "no earlier navpoint and no start value gives it".to_owned(),
    }
}

fn value_rule(fact: Fact) -> &'static str {
    match fact {
        Fact::LinearIssue => "use the key of the issue, for example ENG-123",
        Fact::Bead => "use the id of a bead",
        Fact::Target => "use the name of a branch",
        Fact::Commit | Fact::PushedCommit => "use the full commit id",
        Fact::Requirements
        | Fact::Completeness
        | Fact::Tests
        | Fact::Ci
        | Fact::DraftPullRequest
        | Fact::PullRequest => {
            "use a reference of letters, digits and `-_.:/#`, without a user name or a query"
        }
    }
}

impl Fact {
    /// True when `value` has the form of a value for this fact.
    pub fn accepts(self, value: &str) -> bool {
        is_value(self, value)
    }
}

pub(crate) fn is_value(fact: Fact, value: &str) -> bool {
    let is_reference = || {
        let safe = |b: u8| b.is_ascii_alphanumeric() || b"-_.:/#".contains(&b);
        (1..=VALUE_MAX).contains(&value.len()) && !value.starts_with('-') && value.bytes().all(safe)
    };
    match fact {
        Fact::LinearIssue => value.split_once('-').is_some_and(|(team, number)| {
            value.len() <= VALUE_MAX
                && team.starts_with(|c: char| c.is_ascii_alphabetic())
                && team.bytes().all(|b| b.is_ascii_alphanumeric())
                && !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
        }),
        Fact::Bead => is_reference() && !value.contains([':', '/', '#']),
        Fact::Target => is_valid_review_branch_name(value),
        Fact::Commit | Fact::PushedCommit => {
            matches!(value.len(), 40 | 64)
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        Fact::Requirements
        | Fact::Completeness
        | Fact::Tests
        | Fact::Ci
        | Fact::DraftPullRequest
        | Fact::PullRequest => is_reference(),
    }
}

/// True for the id of a navpoint.
pub(super) fn is_navpoint_id(id: &str) -> bool {
    let safe = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    id.len() <= NAVPOINT_ID_MAX
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.bytes().all(safe)
}

/// The values of a start, one for each fact of [`Course::starts_with`]. A
/// value for evidence is a reference. The runner must read the evidence
/// again, because a value here proves nothing.
pub type StartInputs = BTreeMap<Fact, String>;

/// The configuration of the machine for one project.
#[derive(Debug, Clone, Copy)]
pub struct Environment<'a> {
    /// The agent definitions.
    pub agents: &'a AgentRegistry,
    /// The configuration of the project.
    pub config: &'a Config,
    /// The project root.
    pub project_root: &'a Path,
}

/// A start that passed all checks. It is not a permission to publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedStart {
    pub(super) course: Course,
    pub(super) inputs: StartInputs,
}

impl CheckedStart {
    /// The course.
    pub fn course(&self) -> &Course {
        &self.course
    }

    /// The values of the start.
    pub fn inputs(&self) -> &StartInputs {
        &self.inputs
    }
}

impl NavpointDef {
    /// The problems of a library entry.
    pub fn problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        self.check(&self.name, &mut problems);
        problems
    }

    fn check(&self, navpoint: &str, problems: &mut Vec<Problem>) {
        let named = || navpoint.to_owned();
        if !is_display_name(&self.name) {
            problems.push(Problem::Name(self.name.clone()));
        }
        let Some(action) = self.action() else {
            problems.push(Problem::UnknownAction {
                navpoint: named(),
                action: self.action.clone(),
            });
            return;
        };
        let settings = &self.settings;
        let for_agent = matches!(action.executor, Executor::Agent(_));
        let for_checks = action.executor == Executor::Checks;
        for (setting, is_set, fits) in [
            ("instructions", settings.instructions.is_some(), for_agent),
            ("agent", settings.agent.is_some(), for_agent),
            ("checks", !settings.checks.is_empty(), for_checks),
        ] {
            if is_set && !fits {
                problems.push(Problem::UnusedSetting {
                    navpoint: named(),
                    action: action.id,
                    setting,
                });
            }
        }
        if let Some(text) = &settings.instructions
            && !is_instructions(text)
        {
            problems.push(Problem::Instructions { navpoint: named() });
        }
        if let Some(choice) = &settings.agent
            && choice.agent.is_none()
            && (choice.model.is_some() || choice.effort.is_some())
        {
            problems.push(Problem::ChoiceWithoutAgent { navpoint: named() });
        }
    }
}

impl Course {
    /// The problems of the definition, on each machine. Empty: the course is
    /// valid.
    pub fn problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if !is_display_name(&self.name) {
            problems.push(Problem::Name(self.name.clone()));
        }
        match self.navpoints.len() {
            0 => problems.push(Problem::NoNavpoints),
            count if count > NAVPOINTS_MAX => problems.push(Problem::TooManyNavpoints(count)),
            _ => {}
        }
        let mut positions = BTreeMap::new();
        for (at, navpoint) in self.navpoints.iter().enumerate() {
            if !is_navpoint_id(&navpoint.id) {
                problems.push(Problem::NavpointId(navpoint.id.clone()));
            }
            if positions.insert(navpoint.id.as_str(), at).is_some() {
                problems.push(Problem::DuplicateId(navpoint.id.clone()));
            }
        }
        for (at, navpoint) in self.navpoints.iter().enumerate() {
            navpoint.def.check(&navpoint.id, &mut problems);
            if let Some(minutes) = navpoint.timeout_minutes
                && !(1..=TIMEOUT_MINUTES_MAX).contains(&minutes)
            {
                problems.push(Problem::TimeLimit {
                    navpoint: navpoint.id.clone(),
                    minutes,
                });
            }
            for (on, response) in responses(navpoint) {
                check_response(navpoint, at, on, response, &positions, &mut problems);
            }
        }
        // Without a valid order, a missing input is only a result of the
        // other problems.
        if problems.is_empty() {
            self.check_inputs(&positions, &mut problems);
        }
        problems
    }

    /// Checks the definition, the machine and the values of the start.
    pub fn start(&self, inputs: StartInputs, env: &Environment<'_>) -> Result<CheckedStart> {
        let mut problems = self.problems();
        self.check_environment(env, &mut problems);
        for fact in Fact::ALL {
            match (self.starts_with.contains(&fact), inputs.get(&fact)) {
                (true, None) => problems.push(Problem::MissingValue(fact)),
                (false, Some(_)) => problems.push(Problem::ExtraValue(fact)),
                (true, Some(value)) if !is_value(fact, value) => {
                    problems.push(Problem::Value { fact });
                }
                (true, Some(_)) | (false, None) => {}
            }
        }
        accept(
            || format!("the start of the course {:?}", self.name),
            problems,
        )?;
        Ok(CheckedStart {
            course: self.clone(),
            inputs,
        })
    }

    fn check_environment(&self, env: &Environment<'_>, problems: &mut Vec<Problem>) {
        let checks = env.config.delegate.checks_for(env.project_root);
        for navpoint in &self.navpoints {
            let named = || navpoint.id.clone();
            let settings = &navpoint.def.settings;
            match navpoint.def.action().map(|action| action.executor) {
                Some(Executor::Agent(_)) => {
                    let choice = settings.agent.clone().unwrap_or_default();
                    if let Err(error) = check_agent(&choice, env) {
                        problems.push(Problem::Agent {
                            navpoint: named(),
                            reason: error.to_string(),
                        });
                    }
                }
                Some(Executor::Checks) if checks.is_empty() => {
                    problems.push(Problem::NoChecks { navpoint: named() });
                }
                Some(Executor::Checks) => {
                    for name in &settings.checks {
                        if !checks.iter().any(|check| check.name == *name) {
                            problems.push(Problem::UnknownCheck {
                                navpoint: named(),
                                check: name.clone(),
                            });
                        }
                    }
                }
                Some(Executor::Bdm) | None => {}
            }
        }
    }

    /// Follows the facts through the course: first without a failure, then
    /// with all returns. The caller made sure that the actions, the ids and
    /// the targets are valid.
    fn check_inputs(&self, positions: &BTreeMap<&str, usize>, problems: &mut Vec<Problem>) {
        let actions: Vec<_> = self
            .navpoints
            .iter()
            .filter_map(|navpoint| navpoint.def.action().map(|action| (navpoint, action)))
            .collect();
        let mut before = Vec::with_capacity(actions.len());
        let mut facts = self.starts_with.clone();
        for (at, (navpoint, action)) in actions.iter().enumerate() {
            for &input in action.needs.iter().filter(|need| !facts.contains(need)) {
                let mut later = actions.iter().skip(at + 1);
                problems.push(Problem::MissingInput {
                    navpoint: navpoint.id.clone(),
                    input,
                    later: later
                        .find(|(_, action)| action.gives.contains(&input))
                        .map(|(later, _)| later.id.clone()),
                });
            }
            before.push(facts.clone());
            facts = action.after_success(&facts);
        }
        if !problems.is_empty() {
            return;
        }

        let returns: Vec<(usize, usize)> = actions
            .iter()
            .enumerate()
            .flat_map(|(from, (navpoint, _))| {
                let targets = responses(navpoint).into_iter().filter_map(target);
                targets.filter_map(move |target| Some((from, *positions.get(target)?)))
            })
            .collect();
        // Each round only removes facts, so the loop ends. At the end, each
        // set has the facts that are sure on every way to the navpoint.
        loop {
            let old = before.clone();
            for &(from, to) in &returns {
                let failed = actions[from].1.after_failure(&before[from]);
                before[to].retain(|fact| failed.contains(fact));
            }
            for at in 1..actions.len() {
                let passed = actions[at - 1].1.after_success(&before[at - 1]);
                before[at].retain(|fact| passed.contains(fact));
            }
            if before == old {
                break;
            }
        }
        for (at, (navpoint, action)) in actions.iter().enumerate() {
            for &input in action
                .needs
                .iter()
                .filter(|need| !before[at].contains(need))
            {
                // The return whose way to this navpoint does not give the
                // input again.
                let lost = returns.iter().find(|&&(from, to)| {
                    let failed = actions[from].1.after_failure(&before[from]);
                    let way = actions.iter().take(at).skip(to);
                    let facts = way.fold(failed, |facts, (_, action)| action.after_success(&facts));
                    to <= at && !facts.contains(&input)
                });
                if let Some(&(from, to)) = lost {
                    problems.push(Problem::LostInput {
                        navpoint: navpoint.id.clone(),
                        input,
                        from: actions[from].0.id.clone(),
                        target: actions[to].0.id.clone(),
                    });
                }
            }
        }
    }
}

/// `Ok` without problems.
pub(super) fn accept(what: impl FnOnce() -> String, problems: Vec<Problem>) -> Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(CourseError::Invalid {
        what: what(),
        problems,
    })
}

pub(super) fn responses(navpoint: &Navpoint) -> [(FailureKind, &Response); 2] {
    let rules = &navpoint.on_failure;
    [
        (FailureKind::Defect, &rules.defect),
        (FailureKind::Trouble, &rules.trouble),
    ]
}

pub(super) fn target((_, response): (FailureKind, &Response)) -> Option<&str> {
    match response {
        Response::ReturnTo { navpoint, .. } => Some(navpoint),
        Response::Retry { .. } | Response::Ask | Response::Stop => None,
    }
}

fn check_response(
    navpoint: &Navpoint,
    at: usize,
    on: FailureKind,
    response: &Response,
    positions: &BTreeMap<&str, usize>,
    problems: &mut Vec<Problem>,
) {
    let named = || navpoint.id.clone();
    let (Response::Retry { times } | Response::ReturnTo { times, .. }) = response else {
        return;
    };
    match *times {
        None => problems.push(Problem::UnlimitedLoop {
            navpoint: named(),
            on,
        }),
        Some(times) if !(1..=TIMES_MAX).contains(&times) => problems.push(Problem::Times {
            navpoint: named(),
            on,
            times,
        }),
        Some(_) => {}
    }
    if let Some(target) = target((on, response)) {
        let owned = || target.to_owned();
        match positions.get(target) {
            None => problems.push(Problem::ReturnToUnknown {
                navpoint: named(),
                on,
                target: owned(),
            }),
            Some(&to) if to >= at => problems.push(Problem::ReturnNotEarlier {
                navpoint: named(),
                on,
                target: owned(),
            }),
            Some(_) => {}
        }
    }
}

fn check_agent(choice: &AgentChoice, env: &Environment<'_>) -> crate::Result<()> {
    let id = choice.agent.as_ref().unwrap_or(&env.config.agent.default);
    let def = env.agents.require(id)?;
    let config = env.config.agent_config(id);
    let model = choice.model.clone().map(ModelChoice::Model);
    let effort = choice.effort.clone().map(EffortChoice::Level);
    start_model(def, &config, model.as_ref())?;
    start_effort(def, &config, effort.as_ref())?;
    Ok(())
}

/// True for a name that the operator can see in full on one line.
fn is_display_name(name: &str) -> bool {
    let bad = |c: char| c.is_control() || is_line_separator(c);
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= NAME_MAX
        && !name.contains(bad)
        && filter_hidden(name, |_, _| {}) == name
}

fn is_instructions(text: &str) -> bool {
    let bad = |c: char| is_line_separator(c) || (c.is_control() && !matches!(c, '\n' | '\t'));
    !text.trim().is_empty()
        && text.len() <= INSTRUCTIONS_MAX
        && !text.contains(bad)
        && filter_hidden(text, |_, _| {}) == text
}
