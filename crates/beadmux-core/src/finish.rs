//! Where the work of a run stops: "Finish at" (ARCHITECTURE 8.50).
//!
//! A [`Finish`] has the steps of a run in their order, the last point that
//! `bdm` can reach, and what stays with the operator. The promotion of an agent
//! ([`crate::promoter`]) and a workflow ([`crate::course`]) give the same form.
//!
//! It is only a text of the plan. It permits nothing: a promotion needs the
//! stage in the session record, and a workflow needs its `Permission`. Both
//! come from the consent of the operator ([`crate::start`]).

use std::fmt;

use serde::Serialize;

use crate::course::catalog::ActionKind;
use crate::course::publish::{Files, Permission};
use crate::course::{Course, Fact, StartInputs};
use crate::delegate::deliver::proposal_branch;
use crate::delegate::preset::{APPLY, INTEGRATE, PUBLISH};
use crate::delegate::{NewRun, Preset, RunMode, scope_text};
use crate::expected::SessionPaths;
use crate::promote::{PromoteConfig, SessionPromotion, Via};
use crate::promoter::{Hold, Outcome, Outlook, Report, Wait};
use crate::start::coordinated::DeliverFacts;
use crate::worktree::{REMOTE, default_branch};

/// What a publishing authorization covers after the start. The start form has
/// this sentence too.
pub const LATER_COMMITS: &str =
    "This also covers later commits of this proposal that you did not see.";

/// The plan of one run up to its stopping point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finish {
    pub at: At,
    /// The bead or the Linear issue.
    pub scope: String,
    /// The branch with the work. `None`: no branch is known yet.
    pub source: Option<String>,
    /// The branch where the work starts. `None`: the plan does not tell.
    pub base: Option<String>,
    pub steps: Vec<Step>,
    /// The remote that gets the work, with its URL when the operator permits
    /// exactly this URL.
    pub remote: Option<Remote>,
    /// The files that can go to another branch. `None`: nobody set them.
    pub files: Option<Files>,
    /// A later commit can update the remote branch and its pull request.
    pub updates: bool,
    /// The commit whose whole history the operator accepts.
    pub accepted: Option<String>,
    pub permission: Needs,
    /// What holds the work before an effect, as far as `bdm` knows it now.
    pub stops: Vec<Stop>,
    /// Who starts the steps after the work of the agent.
    pub starts_steps: Option<String>,
    /// What the yes of the operator also covers after the start.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<String>,
}

/// The last point that `bdm` can reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum At {
    /// The fake steps of a simulation.
    Simulation,
    /// No step changes a branch.
    Result,
    /// The branch of the work on this computer.
    Local,
    /// A proposal of beads that `bd` does not have.
    Beads,
    /// A local branch for each bead.
    Branches,
    /// This other local branch.
    Merged(String),
    /// The branch of the work on the remote.
    Pushed,
    /// A draft pull request to this branch.
    Draft(String),
    /// A pull request to this branch. Only the operator merges it.
    PullRequest(String),
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Simulation => f.write_str("the end of the simulation"),
            Self::Result => f.write_str("the result of the last step"),
            Self::Local => f.write_str("local work"),
            Self::Beads => f.write_str("a proposal of beads"),
            Self::Branches => f.write_str("a local branch for each bead"),
            Self::Merged(target) => write!(f, "the local branch {target}"),
            Self::Pushed => f.write_str("the pushed branch"),
            Self::Draft(target) => write!(f, "a draft pull request to {target}"),
            Self::PullRequest(target) => write!(f, "a pull request to {target}"),
        }
    }
}

impl At {
    /// Where the steps of `course` stop. `target` is the branch of the pull
    /// request.
    pub fn of_course(course: &Course, target: Option<&str>) -> Self {
        let target = || target.unwrap_or("the target branch").to_owned();
        let kinds = course.navpoints.iter().filter_map(|step| step.def.action());
        let mut at = Self::Result;
        for action in kinds {
            at = match action.kind {
                ActionKind::Implement if at == Self::Result => Self::Local,
                ActionKind::PushBranch if matches!(at, Self::Result | Self::Local) => Self::Pushed,
                ActionKind::OpenDraftPullRequest => Self::Draft(target()),
                ActionKind::OpenPullRequest | ActionKind::MarkReady => Self::PullRequest(target()),
                _ => at,
            };
        }
        at
    }

    /// What the operator does after this point. `source` is the branch with
    /// the work, and `pull_request` its URL. `None`: nothing stays.
    pub fn remains(&self, source: Option<&str>, pull_request: Option<&str>) -> Option<String> {
        let source = source.unwrap_or("the branch of the work");
        let pull = pull_request.unwrap_or("the pull request");
        Some(match self {
            Self::Simulation | Self::Result => return None,
            Self::Local => format!("review {source}, then merge it or open a pull request"),
            Self::Beads => "accept the proposal, or refuse it".to_owned(),
            Self::Branches => "review and merge each branch, or combine the verified ones with \
                               bdm delegate deliver"
                .to_owned(),
            Self::Merged(target) => format!("push {target} when you want it on {REMOTE}"),
            Self::Pushed => format!("open a pull request for {source}, or merge it"),
            Self::Draft(_) => format!("mark {pull} as ready, then merge it"),
            Self::PullRequest(_) => format!("merge {pull}"),
        })
    }
}

impl Effect {
    fn note(self) -> &'static str {
        match self {
            Self::Local => "",
            Self::Reads => " (remote read)",
            Self::External => " (remote write)",
            Self::Operator => " (only you)",
        }
    }
}

/// What a step changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    /// Nothing outside this computer.
    Local,
    /// It reads a remote service.
    Reads,
    /// It sends something to a remote service.
    External,
    /// The operator does it. `bdm` never does.
    Operator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    /// The action with its branches.
    pub text: String,
    pub effect: Effect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Remote {
    pub name: String,
    pub url: Option<String>,
}

/// The permission that the plan needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Needs {
    /// The work stays on this computer.
    Nothing,
    /// The yes of the operator to exactly this plan.
    Consent,
    /// The request does not ask for the permission that the steps need.
    Missing,
}

/// A hold that `bdm` can see before the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stop {
    pub text: String,
    /// The operator can release the hold at the step. Else the cause must go.
    pub can_release: bool,
}

impl From<&Hold> for Stop {
    fn from(hold: &Hold) -> Self {
        Self {
            text: hold.to_string(),
            can_release: hold.is_releasable(),
        }
    }
}

fn hard(text: impl Into<String>) -> Stop {
    Stop {
        text: text.into(),
        can_release: false,
    }
}

/// The start of an agent on a bead.
#[derive(Debug, Clone, Copy)]
pub struct AgentWork<'a> {
    pub bead: &'a str,
    /// The branch of the new worktree. `None`: the agent works in the project
    /// root.
    pub branch: Option<&'a str>,
    /// The stage of the bead. It is a proposal until the operator confirms it.
    pub promotion: Option<&'a SessionPromotion>,
    pub paths: Option<&'a SessionPaths>,
    /// What [`crate::promoter::outlook`] found. It matters only with a stage.
    pub outlook: &'a Outlook,
}

impl Finish {
    /// The plan of an agent and of the promotion of its work.
    pub fn of_agent(config: &PromoteConfig, work: &AgentWork<'_>) -> Self {
        let source = work.branch.unwrap_or("the branch of the project root");
        let base = work.promotion.map(|promotion| promotion.base.clone());
        let local = Step {
            text: match &base {
                Some(base) => format!("an agent works on {source}, from {base}"),
                None => format!("an agent works on {source}"),
            },
            effect: Effect::Local,
        };
        let files = work.paths.map(|paths| {
            let always = config.always_permitted.iter();
            Files::Only(paths.expected.iter().chain(always).cloned().collect())
        });
        let mut plan = Self {
            at: At::Local,
            scope: work.bead.to_owned(),
            source: work.branch.map(str::to_owned),
            base,
            steps: vec![local],
            remote: None,
            files,
            updates: false,
            accepted: None,
            permission: Needs::Nothing,
            stops: Vec::new(),
            starts_steps: None,
            covers: Vec::new(),
        };
        let stage = work.promotion.filter(|promotion| !promotion.is_none());
        if let Some(stage) = stage {
            plan.add_route(config, work, stage);
        }
        plan
    }

    /// The steps of [`crate::promoter::run`] for each branch of the route.
    fn add_route(
        &mut self,
        config: &PromoteConfig,
        work: &AgentWork<'_>,
        stage: &SessionPromotion,
    ) {
        // Without a proof that no remote is there, the plan has each push.
        let has_remote = work.outlook.has_remote;
        let can_push = has_remote != Some(false);
        let only_if = match has_remote {
            Some(_) => String::new(),
            None => format!(", if the project has {REMOTE}"),
        };
        let mut source = self.source.clone().unwrap_or_default();
        let mut add = |text: String, effect| self.steps.push(Step { text, effect });
        let last = stage.route.len().saturating_sub(1);
        for (at, next) in stage.route.iter().enumerate() {
            let target = &next.branch;
            if can_push {
                let text = format!("push {source} to {REMOTE}, for its checks{only_if}");
                add(text, Effect::External);
                let text = format!("read the checks of {source} on GitHub{only_if}");
                add(text, Effect::Reads);
            }
            if config.evaluator.enabled {
                let text = "ask the LLM evaluator, which gets the change and the text of the beads";
                add(text.to_owned(), Effect::External);
            }
            match next.via {
                Via::Merge => {
                    let text = format!("merge {source} into the local branch {target}");
                    add(text, Effect::Local);
                    self.at = At::Merged(target.clone());
                }
                Via::Pr => {
                    let text = format!("open a pull request from {source} to {target}");
                    add(text, Effect::External);
                    if at < last {
                        add(format!("you merge it to {target}"), Effect::Operator);
                    }
                    self.at = At::PullRequest(target.clone());
                }
            }
            source.clone_from(target);
        }
        let named = |name: &str| Remote {
            name: name.to_owned(),
            url: None,
        };
        self.remote = can_push.then(|| named(REMOTE));
        self.updates = can_push;
        self.permission = Needs::Consent;
        self.stops = work.outlook.holds.iter().map(Stop::from).collect();
        if let Some(error) = &work.outlook.unread {
            let text = format!("bdm cannot read the branches now: {error}");
            self.stops.push(hard(text));
        }
        if has_remote.is_none() {
            self.stops.push(hard(format!(
                "bdm does not know if the project has the remote {REMOTE}, so this plan can push \
                 to it"
            )));
        }
        if work.paths.is_none() {
            self.stops.push(Stop::from(&Hold::PathsNotSet));
        }
        self.starts_steps = Some(if config.on_finish {
            "the TUI does the next stage when the agent stops and the bead is closed".to_owned()
        } else {
            format!("bdm promote {} does one stage at a time", work.bead)
        });
    }

    /// The plan of a workflow. `permission` is what the operator can permit.
    pub fn of_workflow(
        course: &Course,
        inputs: &StartInputs,
        is_simulation: bool,
        permission: Option<&Permission>,
        stops: Vec<Stop>,
    ) -> Self {
        let bead = inputs.get(&Fact::Bead);
        let scope = bead.or_else(|| inputs.get(&Fact::LinearIssue));
        let source = bead.map(|bead| default_branch(bead));
        let authority = permission.map(|permission| &permission.authority);
        let target = authority.map(|authority| authority.target.as_str());
        let target = target.or_else(|| inputs.get(&Fact::Target).map(String::as_str));
        let (from, to) = (
            source.as_deref().unwrap_or("the branch of the new bead"),
            target.unwrap_or("the target branch"),
        );
        let remote = authority.map_or("the remote", |authority| authority.remote.as_str());
        let steps = course.navpoints.iter().filter_map(|step| {
            let action = step.def.action()?;
            let name = &step.def.name;
            let (text, effect) = match action.kind {
                ActionKind::Implement => (format!("an agent works on {from}"), Effect::Local),
                ActionKind::PushBranch => (format!("push {from} to {remote}"), Effect::External),
                ActionKind::CheckCi => (format!("read the CI of {from} on GitHub"), Effect::Reads),
                ActionKind::OpenPullRequest => (
                    format!("open a pull request from {from} to {to}"),
                    Effect::External,
                ),
                ActionKind::OpenDraftPullRequest => (
                    format!("open a draft pull request from {from} to {to}"),
                    Effect::External,
                ),
                ActionKind::MarkReady => (
                    format!("mark the draft pull request to {to} as ready"),
                    Effect::External,
                ),
                ActionKind::ImportLinear => (action.title.to_owned(), Effect::Reads),
                ActionKind::ReadBead | ActionKind::VerifyCompleteness | ActionKind::RunTests => {
                    (action.title.to_owned(), Effect::Local)
                }
            };
            Some(Step {
                // The operator can give a step its own name.
                text: match name == action.title {
                    true => text,
                    false => format!("{name}: {text}"),
                },
                effect: if is_simulation { Effect::Local } else { effect },
            })
        });
        Self {
            at: match is_simulation {
                true => At::Simulation,
                false => At::of_course(course, target),
            },
            scope: scope.cloned().unwrap_or_default(),
            steps: steps.collect(),
            source,
            base: None,
            remote: authority.map(|authority| Remote {
                name: authority.remote.clone(),
                url: Some(authority.url.clone()),
            }),
            files: permission.map(|permission| permission.files.clone()),
            updates: permission.is_some_and(|permission| permission.update),
            accepted: permission.and_then(|permission| permission.accepted.clone()),
            permission: match permission {
                Some(_) => Needs::Consent,
                None if course.publishes() && !is_simulation => Needs::Missing,
                None => Needs::Nothing,
            },
            stops,
            starts_steps: None,
            covers: Vec::new(),
        }
    }

    /// The plan of a coordinated run. Only a deliver run can publish, and only
    /// with the authority of its proposal.
    pub fn of_coordinated(new: &NewRun, deliver: Option<&DeliverFacts>) -> Self {
        let proposal = deliver.map(|deliver| &deliver.proposal);
        let authority = proposal.and_then(|proposal| proposal.authority.as_ref());
        let source = deliver.map(|_| proposal_branch("<run id>"));
        let step = |text: String, effect| Step { text, effect };
        let steps = Preset::of(new.mode).steps_for(authority.is_some());
        let steps: Vec<Step> = steps
            .map(|preset| {
                let effect = match preset.id {
                    APPLY => Effect::Operator,
                    PUBLISH => Effect::External,
                    _ => Effect::Local,
                };
                let text = match (preset.id, &source, authority) {
                    (INTEGRATE, Some(source), _) => format!("{}: {source}", preset.text),
                    (PUBLISH, Some(source), Some(authority)) => format!(
                        "bdm pushes {source} to {} and opens one pull request to {}",
                        authority.remote, authority.target
                    ),
                    _ => preset.text.to_owned(),
                };
                step(text, effect)
            })
            .collect();
        let at = match (new.mode, authority) {
            (RunMode::Plan, _) => At::Beads,
            (RunMode::Implement, _) => At::Branches,
            (RunMode::Deliver, None) => At::Local,
            (RunMode::Deliver, Some(authority)) => At::PullRequest(authority.target.clone()),
        };
        let mut stops = Vec::new();
        if let Some(deliver) = deliver {
            if !deliver.checks.iter().any(|check| check.required) {
                stops.push(hard("no check is required, so the proposal is never ready"));
            }
            stops.extend(publishing_stops(&deliver.hooks, false));
        }
        let covers = authority.map(|_| {
            vec![
                LATER_COMMITS.to_owned(),
                "Each publish overwrites the title and the text of the pull request, without a \
                 new question."
                    .to_owned(),
                "bdm publishes only a proposal that is ready, never with force, and never to the \
                 target branch."
                    .to_owned(),
            ]
        });
        Self {
            at,
            scope: scope_text(&new.scope),
            source,
            base: proposal.map(|proposal| proposal.base.branch.clone()),
            steps,
            remote: authority.map(|authority| Remote {
                name: authority.remote.clone(),
                url: Some(authority.url.clone()),
            }),
            files: None,
            updates: authority.is_some(),
            accepted: None,
            permission: match authority {
                Some(_) => Needs::Consent,
                None => Needs::Nothing,
            },
            stops,
            starts_steps: None,
            covers: covers.unwrap_or_default(),
        }
    }

    /// The action that stays with the operator at the end of the plan.
    pub fn remains(&self) -> Option<String> {
        self.at.remains(self.source.as_deref(), None)
    }

    /// The plan as text, for the terminal and for the windows. A name in it can
    /// come from a bead or a file, so the caller removes the control characters.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("Finish at: {}", self.at)];
        lines.extend(self.remains().map(|text| format!("  then you: {text}")));
        for stop in &self.stops {
            let note = if stop.can_release {
                " (asks you at this step)"
            } else {
                ""
            };
            lines.push(format!("  held: {}{note}", stop.text));
        }
        let steps = self.steps.iter().zip(1..);
        lines.extend(steps.map(|(step, n)| format!("  {n}. {}{}", step.text, step.effect.note())));
        if let Some(remote) = &self.remote {
            let url = remote.url.as_deref().unwrap_or("its URL in git");
            lines.push(format!("  remote: {} ({url})", remote.name));
        }
        if self.permission != Needs::Nothing {
            let files = match &self.files {
                Some(Files::Only(paths)) => Some(paths.join(", ")),
                Some(Files::Any) => Some("each file outside .github".to_owned()),
                // A combined proposal has the files of its verified commits.
                None if !self.covers.is_empty() => None,
                None => Some("not set".to_owned()),
            };
            lines.extend(files.map(|files| format!("  permitted files: {files}")));
            let updates = if self.updates { "yes" } else { "no" };
            lines.push(format!(
                "  later commits update the remote branch: {updates}"
            ));
        }
        if let Some(commit) = &self.accepted {
            lines.push(format!("  accepted history: all of {commit}"));
        }
        lines.extend(match self.permission {
            Needs::Nothing => None,
            Needs::Consent => Some("  permission: only your yes to this plan".to_owned()),
            Needs::Missing => {
                Some("  permission: MISSING, the request does not ask to publish".to_owned())
            }
        });
        lines.extend(self.covers.iter().map(|text| format!("  {text}")));
        lines.extend(
            self.starts_steps
                .as_ref()
                .map(|text| format!("  next steps: {text}")),
        );
        lines
    }
}

/// What the operator does after one run of `bdm promote` on the session
/// `name`. `None`: nothing stays.
pub fn next(name: &str, promotion: Option<&SessionPromotion>, report: &Report) -> Option<String> {
    let last = promotion.and_then(|promotion| promotion.route.last());
    let again = format!("bdm promote {name}");
    let then = |text: String| match (&report.step, last) {
        (Some(step), Some(last)) if step.target != last.branch => {
            format!("{text}, then run {again}")
        }
        _ => text,
    };
    Some(match &report.outcome {
        Outcome::Merged(_) => match (&report.step, last) {
            (Some(step), Some(last)) if step.target != last.branch => {
                format!("run {again} for the next step")
            }
            (Some(step), _) => return At::Merged(step.target.clone()).remains(None, None),
            (None, _) => return None,
        },
        Outcome::PullRequest(url) | Outcome::Waits(Wait::PullRequest(url)) => {
            then(format!("merge {url}"))
        }
        Outcome::Waits(Wait::Checks) => format!("run {again} after the checks end"),
        Outcome::Held(holds) if holds.iter().all(Hold::is_releasable) => {
            format!("run {again} on a terminal and release the holds, or remove their causes")
        }
        Outcome::Held(_) => format!("remove the causes of the holds, then run {again}"),
        Outcome::Finished(branch) => {
            let by_merge = last.is_some_and(|last| last.via == Via::Merge);
            return by_merge.then(|| At::Merged(branch.clone()).remains(None, None))?;
        }
    })
}

/// The stops of a workflow that publishes.
pub(crate) fn publishing_stops(hooks: &[String], has_evaluator: bool) -> Vec<Stop> {
    let hooks = (!hooks.is_empty()).then(|| {
        hard(format!(
            "these git hooks hold each push, and bdm does not run them: {}",
            hooks.join(", ")
        ))
    });
    let evaluator = has_evaluator.then(|| {
        hard(
            "promote.evaluator is on, and a workflow cannot ask it, so each step that publishes \
             is held",
        )
    });
    hooks.into_iter().chain(evaluator).collect()
}

/// A problem of the settings that stops the whole start.
pub(crate) fn refused(reason: &str) -> Stop {
    hard(format!("the start is not possible: {reason}"))
}

#[cfg(test)]
mod tests;
