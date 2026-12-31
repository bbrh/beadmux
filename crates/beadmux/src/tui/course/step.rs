//! The form of one navpoint: its agent, its instructions, its limits and its
//! responses to failures. The course changes only when the form closes with
//! `Enter`.

use beadmux_core::course::check::{TIMEOUT_MINUTES_MAX, TIMES_MAX};
use beadmux_core::course::{
    Action, AgentChoice, Course, Executor, Exhausted, FailureRules, Navpoint, Response, Role,
};
use beadmux_core::decisions::clean_line;
use crossterm::event::{KeyCode, KeyEvent};
use tui_input::Input;

use super::{Machine, capital, insert};
use crate::tui::app::is_newline;
use crate::tui::keymap;
use crate::tui::textarea::{self, TextArea};

/// The number of times of a new retry or a new return.
const TIMES: u32 = 2;

/// A field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepField {
    Name,
    Agent,
    Model,
    Effort,
    Instructions,
    Checks,
    Time,
    Defect,
    DefectTo,
    DefectTimes,
    Trouble,
    TroubleTo,
    TroubleTimes,
    Exhausted,
}

impl StepField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Agent => "Agent",
            Self::Model => "Model",
            Self::Effort => "Effort",
            Self::Instructions => "Instructions",
            Self::Checks => "Checks",
            Self::Time => "Minutes",
            Self::Defect => "On a defect",
            Self::Trouble => "On trouble",
            Self::DefectTo | Self::TroubleTo => "  Return to",
            Self::DefectTimes | Self::TroubleTimes => "  Times",
            Self::Exhausted => "At the limit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Ask,
    Stop,
    Retry,
    Return,
}

impl RuleKind {
    pub const ALL: [Self; 4] = [Self::Ask, Self::Stop, Self::Retry, Self::Return];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Stop => "Stop",
            Self::Retry => "Retry",
            Self::Return => "Return",
        }
    }
}

/// A response to one kind of failure.
#[derive(Debug, Clone)]
pub struct Rule {
    pub kind: RuleKind,
    /// The id of the destination of a return.
    pub to: Option<String>,
    pub times: u32,
}

impl Rule {
    fn new(response: &Response) -> Self {
        let (kind, to, times) = match response {
            Response::Ask => (RuleKind::Ask, None, None),
            Response::Stop => (RuleKind::Stop, None, None),
            Response::Retry { times } => (RuleKind::Retry, None, *times),
            Response::ReturnTo { navpoint, times } => {
                (RuleKind::Return, Some(navpoint.clone()), *times)
            }
        };
        Self {
            kind,
            to,
            times: times.unwrap_or(TIMES),
        }
    }

    fn response(&self) -> Result<Response, String> {
        let times = Some(self.times);
        Ok(match self.kind {
            RuleKind::Ask => Response::Ask,
            RuleKind::Stop => Response::Stop,
            RuleKind::Retry => Response::Retry { times },
            RuleKind::Return => Response::ReturnTo {
                navpoint: self.to.clone().ok_or("Select where the return goes.")?,
                times,
            },
        })
    }
}

/// An agent in the form.
#[derive(Debug, Clone)]
pub struct StepAgent {
    pub id: String,
    pub name: String,
    pub takes_model: bool,
    pub efforts: Vec<String>,
}

/// What a key does with the form.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Done {
    Open,
    Cancel,
    Apply,
}

#[derive(Debug, Clone)]
pub struct StepForm {
    /// The navpoint at the open.
    before: Navpoint,
    pub action: &'static Action,
    /// One action alone has no response to a failure.
    single: bool,
    pub field: StepField,
    pub name: Input,
    pub agents: Vec<StepAgent>,
    /// 0: the default agent. Else the place in `agents`, from 1.
    pub agent: usize,
    pub model: Input,
    /// `None`: the default of the agent.
    pub effort: Option<String>,
    pub instructions: TextArea,
    /// The configured checks, each with `true` when the navpoint names it.
    pub checks: Vec<(String, bool)>,
    /// The selected check.
    pub check: usize,
    /// Empty: the limit of the action.
    pub minutes: Input,
    pub defect: Rule,
    pub trouble: Rule,
    pub exhausted: Exhausted,
    /// The ids and the names of the earlier navpoints.
    pub earlier: Vec<(String, String)>,
}

impl StepForm {
    /// The form of the navpoint at `at`. `None`: this `bdm` does not know the
    /// action.
    pub(super) fn new(course: &Course, at: usize, single: bool, machine: &Machine) -> Option<Self> {
        let before = course.navpoints.get(at)?.clone();
        let action = before.def.action()?;
        let settings = &before.def.settings;
        let mut agents: Vec<StepAgent> = machine
            .agents
            .defs()
            .map(|def| StepAgent {
                id: def.id.clone(),
                name: def.name.clone(),
                takes_model: def.launch.takes_model(),
                efforts: def.launch.efforts.clone(),
            })
            .collect();
        let choice = settings.agent.clone().unwrap_or_default();
        let agent = choice.agent.as_ref().map_or(0, |id| {
            let found = agents.iter().position(|agent| agent.id == *id);
            1 + found.unwrap_or_else(|| {
                // The form keeps an agent that this machine does not have.
                agents.push(StepAgent {
                    id: id.clone(),
                    name: format!("{} (not known)", clean_line(id)),
                    takes_model: true,
                    efforts: Vec::new(),
                });
                agents.len() - 1
            })
        });
        let configured = machine.config.delegate.checks_for(&machine.project_root);
        let mut checks: Vec<(String, bool)> = configured
            .into_iter()
            .map(|check| (check.name.clone(), settings.checks.contains(&check.name)))
            .collect();
        for name in &settings.checks {
            if !checks.iter().any(|(known, _)| known == name) {
                checks.push((name.clone(), true));
            }
        }
        let earlier = &course.navpoints[..at];
        Some(Self {
            action,
            single,
            field: StepField::Name,
            name: Input::new(before.def.name.clone()),
            agents,
            agent,
            model: Input::new(choice.model.unwrap_or_default()),
            effort: choice.effort,
            instructions: TextArea::new(settings.instructions.as_deref().unwrap_or_default()),
            checks,
            check: 0,
            minutes: Input::new(
                before
                    .timeout_minutes
                    .map(|minutes| minutes.to_string())
                    .unwrap_or_default(),
            ),
            defect: Rule::new(&before.on_failure.defect),
            trouble: Rule::new(&before.on_failure.trouble),
            exhausted: before.on_failure.exhausted,
            earlier: earlier
                .iter()
                .map(|n| (n.id.clone(), clean_line(&n.def.name)))
                .collect(),
            before,
        })
    }

    pub fn id(&self) -> &str {
        &self.before.id
    }

    /// The selected agent. `None`: the default agent.
    pub fn chosen_agent(&self) -> Option<&StepAgent> {
        self.agents.get(self.agent.checked_sub(1)?)
    }

    /// The effort levels of the selected agent, with the level of the
    /// navpoint.
    pub fn efforts(&self) -> Vec<String> {
        let mut levels = self
            .chosen_agent()
            .map(|agent| agent.efforts.clone())
            .unwrap_or_default();
        if let Some(effort) = self.effort.as_ref().filter(|e| !levels.contains(e)) {
            levels.push(effort.clone());
        }
        levels
    }

    /// True for the agent that checks the work of another one.
    pub fn reviews(&self) -> bool {
        self.action.executor == Executor::Agent(Role::Reviewer)
    }

    /// The fields that apply now.
    pub fn fields(&self) -> Vec<StepField> {
        let mut fields = vec![StepField::Name];
        match self.action.executor {
            Executor::Agent(_) => {
                fields.push(StepField::Agent);
                if self.chosen_agent().is_some_and(|agent| agent.takes_model) {
                    fields.push(StepField::Model);
                }
                if !self.efforts().is_empty() {
                    fields.push(StepField::Effort);
                }
                fields.push(StepField::Instructions);
            }
            Executor::Checks => fields.push(StepField::Checks),
            Executor::Bdm => {}
        }
        fields.push(StepField::Time);
        if self.single {
            return fields;
        }
        for (rule, kind, to, times) in [
            (
                &self.defect,
                StepField::Defect,
                StepField::DefectTo,
                StepField::DefectTimes,
            ),
            (
                &self.trouble,
                StepField::Trouble,
                StepField::TroubleTo,
                StepField::TroubleTimes,
            ),
        ] {
            fields.push(kind);
            if rule.kind == RuleKind::Return {
                fields.push(to);
            }
            if matches!(rule.kind, RuleKind::Retry | RuleKind::Return) {
                fields.push(times);
            }
        }
        let limited = |rule: &Rule| matches!(rule.kind, RuleKind::Retry | RuleKind::Return);
        if limited(&self.defect) || limited(&self.trouble) {
            fields.push(StepField::Exhausted);
        }
        fields
    }

    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match self.field {
            StepField::Instructions => keymap::COURSE_TEXT_HINTS,
            StepField::Name | StepField::Model | StepField::Time => keymap::COURSE_LINE_HINTS,
            StepField::Checks => keymap::COURSE_CHECKS_HINTS,
            _ => keymap::COURSE_CHOICE_HINTS,
        }
    }

    /// The one-line input of the active field.
    pub fn input(&self) -> Option<&Input> {
        match self.field {
            StepField::Name => Some(&self.name),
            StepField::Model => Some(&self.model),
            StepField::Time => Some(&self.minutes),
            _ => None,
        }
    }

    fn input_mut(&mut self) -> Option<&mut Input> {
        match self.field {
            StepField::Name => Some(&mut self.name),
            StepField::Model => Some(&mut self.model),
            StepField::Time => Some(&mut self.minutes),
            _ => None,
        }
    }

    pub(super) fn paste(&mut self, pasted: &str) -> bool {
        if self.field == StepField::Instructions {
            self.instructions.insert_str(pasted);
        } else if let Some(input) = self.input_mut() {
            insert(input, pasted);
        } else {
            return false;
        }
        true
    }

    /// Selects the next or the previous field. The order wraps around.
    fn step(&mut self, forward: bool) {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        let next = if forward {
            at + 1
        } else {
            at + fields.len() - 1
        };
        self.field = fields[next % fields.len()];
    }

    pub(super) fn on_key(&mut self, key: KeyEvent) -> Done {
        let in_text = self.field == StepField::Instructions;
        match key.code {
            KeyCode::Esc => return Done::Cancel,
            _ if is_newline(key) => {
                if in_text {
                    self.instructions.newline();
                }
            }
            KeyCode::Enter => return Done::Apply,
            KeyCode::Tab => self.step(true),
            KeyCode::BackTab => self.step(false),
            KeyCode::Up if in_text && self.instructions.up() => {}
            KeyCode::Down if in_text && self.instructions.down() => {}
            KeyCode::Up => self.step(false),
            KeyCode::Down => self.step(true),
            _ if in_text => self.instructions.handle(key),
            code => {
                if let Some(input) = self.input_mut() {
                    textarea::edit(input, key);
                } else if code == KeyCode::Char(' ') && self.field == StepField::Checks {
                    if let Some((_, named)) = self.checks.get_mut(self.check) {
                        *named = !*named;
                    }
                } else {
                    match code {
                        KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => self.change(true),
                        KeyCode::Left | KeyCode::Char('h' | 'k') => self.change(false),
                        _ => {}
                    }
                }
            }
        }
        Done::Open
    }

    /// Selects the next or the previous choice of the active field.
    fn change(&mut self, forward: bool) {
        let cycle = |at: usize, count: usize| {
            let count = count.max(1);
            (at + if forward { 1 } else { count - 1 }) % count
        };
        match self.field {
            StepField::Agent => {
                self.agent = cycle(self.agent, self.agents.len() + 1);
                // Each agent has its own models and levels.
                self.model = Input::default();
                self.effort = None;
            }
            StepField::Effort => {
                let levels = self.efforts();
                let at = self.effort.as_ref();
                let at = at.and_then(|e| levels.iter().position(|l| l == e));
                let next = cycle(at.map_or(0, |at| at + 1), levels.len() + 1);
                self.effort = next.checked_sub(1).and_then(|at| levels.get(at).cloned());
            }
            StepField::Checks => self.check = cycle(self.check, self.checks.len()),
            StepField::Exhausted => {
                self.exhausted = match self.exhausted {
                    Exhausted::Ask => Exhausted::Stop,
                    Exhausted::Stop => Exhausted::Ask,
                };
            }
            StepField::Defect
            | StepField::DefectTo
            | StepField::DefectTimes
            | StepField::Trouble
            | StepField::TroubleTo
            | StepField::TroubleTimes => self.change_rule(forward, cycle),
            StepField::Name | StepField::Model | StepField::Instructions | StepField::Time => {}
        }
    }

    fn change_rule(&mut self, forward: bool, cycle: impl Fn(usize, usize) -> usize) {
        let kinds = self.kinds();
        let on_defect = matches!(
            self.field,
            StepField::Defect | StepField::DefectTo | StepField::DefectTimes
        );
        let earlier = &self.earlier;
        let rule = if on_defect {
            &mut self.defect
        } else {
            &mut self.trouble
        };
        match self.field {
            StepField::Defect | StepField::Trouble => {
                let at = kinds.iter().position(|kind| *kind == rule.kind);
                rule.kind = kinds[cycle(at.unwrap_or(0), kinds.len())];
                if rule.kind == RuleKind::Return && rule.to.is_none() {
                    // The nearest earlier navpoint. The operator sees it.
                    rule.to = earlier.last().map(|(id, _)| id.clone());
                }
            }
            StepField::DefectTo | StepField::TroubleTo => {
                let at = earlier
                    .iter()
                    .position(|(id, _)| Some(id) == rule.to.as_ref());
                let next = at.map_or(0, |at| cycle(at, earlier.len()));
                if let Some((id, _)) = earlier.get(next) {
                    rule.to = Some(id.clone());
                }
            }
            _ if forward => rule.times = (rule.times + 1).min(TIMES_MAX),
            _ => rule.times = rule.times.saturating_sub(1).max(1),
        }
    }

    /// The responses that the navpoint can have. The first navpoint has no
    /// earlier one for a return.
    pub fn kinds(&self) -> Vec<RuleKind> {
        let returns = !self.earlier.is_empty()
            || [&self.defect, &self.trouble]
                .iter()
                .any(|rule| rule.kind == RuleKind::Return);
        let kinds = RuleKind::ALL.into_iter();
        kinds
            .filter(|kind| returns || *kind != RuleKind::Return)
            .collect()
    }

    /// The navpoint with the values of the form.
    pub(super) fn navpoint(&self) -> Result<Navpoint, String> {
        let mut navpoint = self.before.clone();
        self.name.value().trim().clone_into(&mut navpoint.def.name);
        let minutes = self.minutes.value().trim();
        navpoint.timeout_minutes = if minutes.is_empty() {
            None
        } else {
            let limit = 1..=TIMEOUT_MINUTES_MAX;
            let valid = minutes.parse().ok().filter(|m| limit.contains(m));
            Some(valid.ok_or(format!(
                "Minutes: use a number from 1 to {TIMEOUT_MINUTES_MAX}."
            ))?)
        };
        let settings = &mut navpoint.def.settings;
        if matches!(self.action.executor, Executor::Agent(_)) {
            let text = self.instructions.value();
            settings.instructions = (!text.trim().is_empty()).then_some(text);
            let model = self.model.value().trim();
            settings.agent = self.chosen_agent().map(|agent| AgentChoice {
                agent: Some(agent.id.clone()),
                model: (!model.is_empty()).then(|| model.to_owned()),
                effort: self.effort.clone(),
            });
        }
        if self.action.executor == Executor::Checks {
            let named = self.checks.iter().filter(|(_, named)| *named);
            settings.checks = named.map(|(name, _)| name.clone()).collect();
        }
        if !self.single {
            navpoint.on_failure = FailureRules {
                defect: self.defect.response()?,
                trouble: self.trouble.response()?,
                exhausted: self.exhausted,
            };
        }
        match navpoint.def.problems().first() {
            Some(problem) => Err(format!("{}.", capital(problem))),
            None => Ok(navpoint),
        }
    }
}
