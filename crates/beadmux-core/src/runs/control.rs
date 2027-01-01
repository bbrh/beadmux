//! What the operator can do with a run, and what the runs ask from the
//! operator (ARCHITECTURE 8.47). `bdm run`, the TUI and each other reader use
//! these values, so there is one list of valid actions.
//!
//! [`Run::action`] gives the action of a kind, or why the run does not have
//! it. An [`Action`] is a value and never a permission: it names its run and
//! its attempt in the command, and the command checks the caller, the run and
//! the attempt again. [`Runs::attention`] is the list Needs attention.

use std::collections::BTreeMap;

use chrono::SecondsFormat;
use serde::Serialize;

use super::{Agent, Current, Need, Outcome, Problem, RUNS_VERSION, Request, Run, Runs, Source};
use crate::session::model::AgentSession;

/// What the operator can do with a run.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionKind {
    Attach,
    Answer,
    Approve,
    /// Start nothing new. The work that runs continues.
    Pause,
    /// For a run of `bdm`, the run continues. For an agent without such a
    /// run, its session starts again with its conversation.
    Resume,
    Retry,
    /// Examine what is left after a stop.
    Recover,
    /// Continue manually: the run starts nothing more, and all its work stays.
    TakeOver,
    /// Stop one agent. This does not end the run that owns the agent.
    Stop,
    Remove,
    /// Read the run. This is always possible.
    Inspect,
}

impl ActionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Attach => "attach",
            Self::Answer => "answer",
            Self::Approve => "approve",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Retry => "retry",
            Self::Recover => "recover",
            Self::TakeOver => "continue manually",
            Self::Stop => "stop",
            Self::Remove => "remove",
            Self::Inspect => "inspect",
        }
    }
}

/// What the operator confirms before the action.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confirm {
    /// Nothing: the action has no effect that the operator cannot undo.
    None,
    /// A yes or no question.
    Question,
    /// The operator selects one option of a question.
    Choice,
    /// The operator reads the exact plan first, and permits only this plan.
    Preview,
}

/// An action that is possible now. The command checks its conditions and its
/// caller again, so an action in this list is never a permission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Action {
    pub kind: ActionKind,
    /// The argv of the command that `bdm` has for it today. For
    /// [`ActionKind::Answer`], the command shows the question and its
    /// options.
    pub command: Vec<String>,
    pub confirm: Confirm,
    /// What the action does and what it does not do.
    pub effect: &'static str,
    /// The attempt that the action is for: the identity of the attempt of a
    /// voyage, or the start of an agent session. The command refuses another
    /// one. `None`: the action is for the run, whatever its attempt is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<String>,
    /// The step that runs next.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// The agent session that the action is for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The question of a voyage that has its answer on the voyage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// The record in the decision inbox.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
}

impl Action {
    pub(super) fn new(
        kind: ActionKind,
        confirm: Confirm,
        effect: &'static str,
        arguments: &[&str],
    ) -> Self {
        let argv = std::iter::once(&"bdm").chain(arguments);
        Self {
            kind,
            command: argv.map(|argument| (*argument).to_owned()).collect(),
            confirm,
            effect,
            attempt: None,
            step: None,
            session: None,
            question: None,
            decision: None,
        }
    }

    /// The command refuses each other attempt.
    pub(super) fn at(mut self, attempt: String) -> Self {
        self.command
            .extend(["--attempt".to_owned(), attempt.clone()]);
        self.attempt = Some(attempt);
        self
    }

    pub(super) fn with_step(mut self, step: &str) -> Self {
        self.step = Some(step.to_owned());
        self
    }

    pub(super) fn attach(session: &str) -> Self {
        let effect = "opens the session of the agent. Only you type there";
        let command = ["attach", session];
        Self {
            session: Some(session.to_owned()),
            ..Self::new(ActionKind::Attach, Confirm::None, effect, &command)
        }
    }

    /// Stops the present start of `agent`.
    pub(super) fn stop(agent: &Agent, effect: &'static str) -> Option<Self> {
        let name = agent.session.as_str();
        let mark = agent.mark.clone().filter(|_| agent.is_live())?;
        let action = Self::new(ActionKind::Stop, Confirm::Question, effect, &["stop", name]);
        Some(Self {
            session: Some(name.to_owned()),
            ..action.at(mark)
        })
    }

    /// Answers the record `id` of the decision inbox.
    pub(super) fn decide(id: &str) -> Self {
        let effect = "records the answer. It types nothing in a session and permits no publishing";
        let command = ["decisions", "show", id];
        Self {
            decision: Some(id.to_owned()),
            ..Self::new(ActionKind::Answer, Confirm::Choice, effect, &command)
        }
    }

    pub(super) fn inspect(run: &str) -> Self {
        let effect = "shows the run and changes nothing";
        let command = ["run", "status", run];
        Self::new(ActionKind::Inspect, Confirm::None, effect, &command)
    }
}

/// The identity of the present start of an agent session. A resume and a new
/// session with the same name have another one.
pub fn session_mark(session: &AgentSession) -> String {
    let started = session.run_started_at();
    started.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// Why a run does not have an action now.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Unavailable {
    pub kind: ActionKind,
    /// The text can come from an agent: it is untrusted.
    pub reason: String,
    /// A safe action that is possible instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

impl Unavailable {
    pub(super) fn new(kind: ActionKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
            next: None,
        }
    }
}

/// The actions of a run and the reasons for the others.
#[derive(Debug, Default)]
pub(super) struct Controls {
    pub actions: Vec<Action>,
    pub unavailable: Vec<Unavailable>,
}

impl Controls {
    /// Offers `action`, or keeps the reason against it.
    pub fn check(&mut self, kind: ActionKind, check: Result<Action, String>) {
        match check {
            Ok(action) => self.actions.push(action),
            Err(reason) => self.unavailable.push(Unavailable::new(kind, reason)),
        }
    }
}

impl Run {
    /// The action `kind` of the run, or why the run does not have it. A run
    /// with more than one agent can have more than one [`ActionKind::Stop`]:
    /// this gives the first one.
    pub fn action(&self, kind: ActionKind) -> Result<&Action, Unavailable> {
        if let Some(action) = self.actions.iter().find(|action| action.kind == kind) {
            return Ok(action);
        }
        let mut reasons = self.unavailable.iter();
        if let Some(reason) = reasons.find(|reason| reason.kind == kind) {
            return Err(reason.clone());
        }
        let reason = match (self.outcome, kind) {
            (Some(Outcome::HandedOff), _) => "you have the remaining work of this run".to_owned(),
            (Some(outcome), _) => format!("this run ended: {}", outcome.label()),
            (None, ActionKind::Answer) => "this run has no open question".to_owned(),
            (None, ActionKind::Approve) => "nothing of this run waits for an approval".to_owned(),
            (None, ActionKind::Attach | ActionKind::Stop) => {
                "this run has no agent that runs".to_owned()
            }
            (None, _) => format!("this run is {}", self.state.label()),
        };
        Err(Unavailable::new(kind, reason))
    }

    /// True when the run still has exactly this action. An action that the
    /// operator saw for another attempt is not in the list any more.
    pub fn offers(&self, action: &Action) -> bool {
        self.actions.contains(action)
    }
}

/// One thing that waits for the operator, with its place and its actions.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Attention {
    /// It stays while the operator does nothing. Two items never have the
    /// same id.
    pub id: String,
    pub need: Need,
    /// Why. The text can come from an agent: it is untrusted.
    pub text: String,
    /// `None`: no run of the list asked the question.
    pub run: Option<String>,
    /// The present step of the run.
    pub step: Option<Current>,
    /// The agent session of the item: the one with the dialog, the one that
    /// asked or the one of the attempt.
    pub session: Option<String>,
    /// The number of the attempt on the step or on the bead, from 1.
    pub attempt: Option<u32>,
    pub decision: Option<String>,
    pub bead: Option<String>,
    /// The most direct action is first.
    pub actions: Vec<Action>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unavailable: Vec<Unavailable>,
}

/// The JSON of `bdm run attention`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AttentionList<'a> {
    pub version: u32,
    /// The most urgent first.
    pub attention: Vec<Attention>,
    pub problems: &'a [Problem],
}

/// The actions that answer `request`, in their order.
fn answers(request: &Request, source: Source) -> &'static [ActionKind] {
    use ActionKind::*;
    match request.need {
        // No command answers a dialog.
        Need::Dialog => &[Attach, Inspect],
        // The run itself asked: its answer continues the run.
        Need::Decision if source == Source::Voyage && request.question.is_some() => {
            &[Answer, Resume, Retry, TakeOver, Inspect]
        }
        Need::Decision => &[Answer, Inspect],
        Need::Approval => &[Approve, Remove, TakeOver, Inspect],
        Need::Escalation => &[Recover, Attach, TakeOver, Inspect],
        Need::Inspect => &[Recover, Resume, Retry, TakeOver, Remove, Inspect],
    }
}

impl Attention {
    fn of(run: &Run, request: &Request) -> Self {
        let kinds = answers(request, run.source);
        // A run can have the sessions and the questions of other items too.
        let is_own = |action: &&Action| match action.kind {
            ActionKind::Attach if request.need == Need::Dialog => action.session == request.session,
            ActionKind::Answer => match &action.question {
                Some(question) => request.question.as_ref() == Some(question),
                None => action.decision == request.decision,
            },
            _ => true,
        };
        let of_kind = |kind: &ActionKind| {
            let kind = *kind;
            let mut all = run.actions.iter().filter(move |action| action.kind == kind);
            all.find(is_own).cloned()
        };
        let mut actions: Vec<Action> = kinds.iter().filter_map(of_kind).collect();
        if request.need == Need::Dialog
            && let Some(session) = &request.session
            && !actions.iter().any(|a| a.kind == ActionKind::Attach)
        {
            actions.insert(0, Action::attach(session));
        }
        let unavailable = run.unavailable.iter();
        let unavailable = unavailable.filter(|other| kinds.contains(&other.kind));
        Self {
            run: Some(run.id.clone()),
            step: run.current.clone(),
            unavailable: unavailable.cloned().collect(),
            ..Self::new(run.id.as_str(), request, actions)
        }
    }

    fn new(place: &str, request: &Request, actions: Vec<Action>) -> Self {
        let need = request.need.word();
        let id = match (&request.decision, &request.session, &request.bead) {
            (Some(record), ..) => format!("decision:{record}"),
            (None, Some(session), _) => format!("{need}:{place}:{session}"),
            (None, None, Some(bead)) => format!("{need}:{place}:{bead}"),
            (None, None, None) => format!("{need}:{place}"),
        };
        Self {
            id,
            need: request.need,
            text: request.text.clone(),
            run: None,
            step: None,
            session: request.session.clone().or_else(|| request.agent.clone()),
            attempt: request.attempt,
            decision: request.decision.clone(),
            bead: request.bead.clone(),
            actions,
            unavailable: Vec::new(),
        }
    }
}

impl Runs {
    /// What waits for the operator, the most urgent first. Each request is in
    /// the list one time, also when more than one record tells it.
    pub fn attention(&self) -> Vec<Attention> {
        let of_runs = self.runs.iter().flat_map(|run| {
            let requests = run.requests.iter();
            requests.map(move |request| Attention::of(run, request))
        });
        let unowned = self.unowned.iter().map(|request| {
            let answer = request.decision.as_deref().map(Action::decide);
            Attention::new("", request, answer.into_iter().collect())
        });
        let mut places: BTreeMap<String, usize> = BTreeMap::new();
        let mut items: Vec<Attention> = Vec::new();
        for item in of_runs.chain(unowned) {
            match places.get(&item.id) {
                // For example, an entry of the queue that needs the approval
                // and the permission to publish.
                Some(&at) if items[at].text != item.text => {
                    items[at].text = format!("{}; {}", items[at].text, item.text);
                }
                Some(_) => {}
                None => {
                    places.insert(item.id.clone(), items.len());
                    items.push(item);
                }
            }
        }
        items.sort_by_key(|item| item.need);
        items
    }

    pub fn attention_list(&self) -> AttentionList<'_> {
        AttentionList {
            version: RUNS_VERSION,
            attention: self.attention(),
            problems: &self.problems,
        }
    }
}
