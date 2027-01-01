//! The workflow editor (`V`, ARCHITECTURE 9.17): the list of the workflows and
//! the steps, the editor of one workflow and the preview of its plan. The
//! types and the files call a workflow a course and a step a navpoint.
//!
//! This module holds the state and the keys. [`super::view::course`] draws the
//! window. The catalog, the checks and the library are those of `bdm course`.
//! The editor can only change the library. It gives a plan to its opener as a
//! [`Proposal`], and the opener decides what follows. An opener that asks
//! first uses [`Window::ask`].

mod step;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use beadmux_beads::{Bead, BeadStatus};
use beadmux_core::course::plan::CheckedPlan;
use beadmux_core::course::runner::{State, Voyage};
use beadmux_core::course::{
    CheckedStart, Course, CourseError, Environment, Exhausted, Fact, FailureRules, Library,
    NavpointDef, Problem, Route, StartInputs, examples,
};
use beadmux_core::decisions::clean_line;
use beadmux_core::{AgentRegistry, Config};
use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use tui_input::{Input, InputRequest};

pub use step::{Rule, StepField, StepForm};

use super::app::Level;
use super::{keymap, textarea, view};
use crate::cli::course::response;

/// The name of a workflow from an empty list.
const NEW_NAME: &str = "New workflow";
/// The name of a workflow from the runs of single steps.
const PROPOSED_NAME: &str = "Workflow from my steps";
/// Why a simulated run does not get a step with a push or a pull request.
const NO_PUBLICATION: &str = "This run is a simulation, so no step can write to a remote service.";

/// The agents and the configuration that a start needs.
#[derive(Debug, Clone)]
pub struct Machine {
    pub agents: AgentRegistry,
    pub config: Config,
    pub project_root: PathBuf,
}

/// A request to the executor. `window` is the number of the window that asks.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Reads the library and the runs.
    Load,
    /// Saves `course`. `seen` is the saved workflow that the operator edited.
    Save {
        window: u64,
        course: Box<Course>,
        seen: Option<Box<Course>>,
    },
    /// Starts the simulation that the operator confirmed.
    Start {
        window: u64,
        start: Box<CheckedStart>,
    },
}

/// A message from the executor.
#[derive(Debug, Clone)]
pub enum Event {
    Loaded(Result<Found, String>),
    Saved {
        window: u64,
        course: Box<Course>,
        result: Result<(), String>,
    },
    /// The id of the run, or why it did not start.
    Started {
        window: u64,
        name: String,
        result: Result<String, String>,
    },
}

/// What the project has.
#[derive(Debug, Clone)]
pub struct Found {
    pub library: Library,
    /// The runs, or why `bdm` cannot read them.
    pub voyages: Result<Vec<Voyage>, String>,
}

/// The state of the bead of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeadState {
    Open,
    Closed,
    /// The tree does not have the bead now.
    Gone,
    /// This agent session works on the bead.
    Live(String),
}

/// The issue of the run. It is not the selection of the tree, so a change
/// of the tree cannot give the window another issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    None,
    Bead {
        id: String,
        title: String,
        state: BeadState,
    },
    /// The key of a Linear issue.
    Linear(String),
}

impl Issue {
    pub fn bead(bead: &Bead, live: Option<&str>) -> Self {
        let state = match live {
            _ if bead.status == BeadStatus::Closed => BeadState::Closed,
            Some(session) => BeadState::Live(session.to_owned()),
            None => BeadState::Open,
        };
        Self::Bead {
            id: bead.id.to_string(),
            title: clean_line(&bead.title),
            state,
        }
    }

    /// The Linear key in `text`: `ENG-123`, or the address of the issue.
    pub fn linear(text: &str) -> Option<Self> {
        let text = text.trim();
        let key = match text.split_once("linear.app/") {
            Some((_, path)) => {
                let (_, rest) = path.split_once("issue/")?;
                rest.split(['/', '?', '#']).next()?
            }
            None => text,
        };
        Fact::LinearIssue
            .accepts(key)
            .then(|| Self::Linear(key.to_ascii_uppercase()))
    }

    /// The id of the bead or the key of the Linear issue.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Bead { id, .. } | Self::Linear(id) => Some(id),
        }
    }

    /// Why no run can start on the issue.
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::None => Some("No issue. Press i to give a bead or a Linear issue.".into()),
            Self::Bead { id, state, .. } => match state {
                BeadState::Open => None,
                BeadState::Closed => Some(format!("{id} is closed.")),
                BeadState::Gone => Some(format!("{id} is not in the list of beads now.")),
                BeadState::Live(session) => {
                    Some(format!("The agent session {session} works on {id}."))
                }
            },
            Self::Linear(_) => None,
        }
    }

    /// True for a run on this issue.
    fn owns(&self, voyage: &Voyage) -> bool {
        let has = |fact, id: &str| {
            let values = [&voyage.start.inputs, &voyage.progress.facts];
            values.iter().any(|v| v.get(&fact).is_some_and(|v| v == id))
        };
        match self {
            Self::None => false,
            Self::Bead { id, .. } => has(Fact::Bead, id),
            Self::Linear(key) => has(Fact::LinearIssue, key),
        }
    }
}

/// The part of the start list that a row is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Start,
    Saved,
    Recent,
    Navpoints,
    Runs,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Self::Start => "Start with",
            Self::Saved => "Saved workflows",
            Self::Recent => "Recent workflows",
            Self::Navpoints => "One step (step library)",
            Self::Runs => "Steps that ran alone on this issue",
        }
    }
}

/// A row of the start list.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// An empty workflow.
    New,
    /// A workflow of `bdm`.
    Example(Course),
    Saved(Course),
    Recent(Course, DateTime<Utc>),
    Navpoint(NavpointDef),
    /// A run of one step alone.
    Run {
        voyage: String,
        def: NavpointDef,
        at: DateTime<Utc>,
        passed: bool,
    },
}

impl Row {
    pub fn section(&self) -> Section {
        match self {
            Self::New | Self::Example(_) => Section::Start,
            Self::Saved(_) => Section::Saved,
            Self::Recent(..) => Section::Recent,
            Self::Navpoint(_) => Section::Navpoints,
            Self::Run { .. } => Section::Runs,
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::New => "Empty workflow".to_owned(),
            Self::Example(course) | Self::Saved(course) | Self::Recent(course, _) => {
                clean_line(&course.name)
            }
            Self::Navpoint(def) | Self::Run { def, .. } => clean_line(&def.name),
        }
    }

    /// The workflow that `Enter` opens. `None`: an empty workflow.
    pub fn course(&self) -> Option<Course> {
        match self {
            Self::New => None,
            Self::Example(course) | Self::Saved(course) | Self::Recent(course, _) => {
                Some(course.clone())
            }
            Self::Navpoint(def) | Self::Run { def, .. } => Some(Course::standalone(def.clone())),
        }
    }
}

/// The workflow in the editor. It is a copy: the library changes only with a
/// save.
#[derive(Debug, Clone)]
pub struct Editor {
    pub course: Course,
    /// The workflow at the open or at the last save.
    base: Course,
    /// The entry of the library that `s` replaces.
    seen: Option<Course>,
    /// A save of this workflow runs.
    saving: bool,
    /// Where the workflow comes from.
    pub origin: &'static str,
    /// One action alone: it has no other step and no failure rule.
    pub single: bool,
    /// The selected step, or after the last one the selected start value.
    pub cursor: usize,
    /// The start values of this run. A save does not keep them.
    pub values: BTreeMap<Fact, String>,
    /// The start on the issue, or why it is not possible.
    pub check: Result<Box<CheckedStart>, Vec<String>>,
}

impl Editor {
    fn new(course: Course, seen: Option<Course>, origin: &'static str) -> Self {
        Self {
            single: course.is_standalone(),
            base: course.clone(),
            course,
            seen,
            saving: false,
            origin,
            cursor: 0,
            values: BTreeMap::new(),
            check: Err(Vec::new()),
        }
    }

    pub fn changed(&self) -> bool {
        self.course != self.base
    }

    /// The facts of the start that the operator types.
    pub fn asks(&self) -> Vec<Fact> {
        typed_facts(&self.course)
    }

    fn len(&self) -> usize {
        self.course.navpoints.len() + self.asks().len()
    }

    /// The selected step.
    fn step(&self) -> Option<usize> {
        (self.cursor < self.course.navpoints.len()).then_some(self.cursor)
    }

    /// The selected start value.
    fn ask(&self) -> Option<Fact> {
        let index = self.cursor.checked_sub(self.course.navpoints.len())?;
        self.asks().get(index).copied()
    }
}

/// The start values of `course` in addition to its issue.
pub fn typed_facts(course: &Course) -> Vec<Fact> {
    let facts = course.starts_with.iter().copied();
    facts.filter(|fact| !is_issue(*fact)).collect()
}

fn is_issue(fact: Fact) -> bool {
    matches!(fact, Fact::Bead | Fact::LinearIssue)
}

impl Proposal {
    /// True for the key that confirms the plan. More external scope needs its
    /// own key, so a fast `y` does not permit it.
    fn accepts(&self, code: KeyCode) -> bool {
        match self {
            Self::Steps { plan, .. } if !plan.scope().is_empty() => code == KeyCode::Char('A'),
            _ => matches!(code, KeyCode::Char('y' | 'Y')),
        }
    }
}

/// What an input is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Issue,
    /// The name of the workflow.
    Rename,
    /// The name of a new library entry.
    SaveAs,
    Value(Fact),
}

/// A question about a change of the steps.
#[derive(Debug, Clone)]
pub struct Change {
    pub course: Course,
    cursor: usize,
    /// The returns that get another meaning: before and after.
    pub routes: Vec<(Route, Route)>,
}

/// A dialog over the window.
#[derive(Debug, Clone)]
pub enum Dialog {
    Input(Ask, Input),
    /// Selects the step to add after the selected one.
    Add(usize),
    Step(Box<StepForm>),
    /// Asks before a change of the order, or a remove, that gives a return
    /// another meaning.
    Change(Box<Change>),
    /// Asks before `Esc` drops the changes.
    Discard,
    /// The plan of a start, only to read. No key of it starts work.
    Preview(Box<CheckedStart>),
    /// The question of the opener about a plan ([`Window::ask`]). `Enter` does
    /// not answer it.
    Confirm(Proposal),
}

/// A plan that the operator selected in the editor, with all checks passed. It
/// starts nothing and permits nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum Proposal {
    /// A new run. The inputs have its issue.
    Start(Box<CheckedStart>),
    /// New remaining steps for the paused run with this id.
    Steps { run: String, plan: Box<CheckedPlan> },
}

/// The change of the remaining steps of a paused run.
#[derive(Debug, Clone)]
pub struct Revision {
    pub voyage: Voyage,
    /// The new steps, when they are valid.
    plan: Option<Box<CheckedPlan>>,
}

/// The request that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Save,
    Start,
    Revise,
}

/// What a key asks from the application.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The requests for the library.
    pub requests: Vec<Request>,
    /// The plan that the operator selected. Its opener decides what follows.
    pub proposal: Option<Proposal>,
    /// The plan of [`Window::ask`] that the operator confirmed.
    pub confirmed: Option<Proposal>,
    /// The operator wants to start the workflow of the editor. The opener shows
    /// its start window.
    pub starts: bool,
    pub message: Option<(Level, String)>,
    pub close: bool,
}

impl Outcome {
    fn say(&mut self, level: Level, text: impl Into<String>) {
        self.message = Some((level, text.into()));
    }
}

/// The values of the application that a key needs.
pub struct Ctx<'a> {
    pub screen: Rect,
    pub machine: &'a Machine,
    /// Finds the issue of a bead id in the tree.
    pub find: &'a dyn Fn(&str) -> Option<Issue>,
}

/// The window.
#[derive(Debug, Clone)]
pub struct Window {
    pub id: u64,
    pub issue: Issue,
    /// `None`: the executor reads the library.
    pub found: Option<Result<Found, String>>,
    pub cursor: usize,
    /// The runs that `space` marked.
    pub marked: BTreeSet<String>,
    pub editor: Option<Editor>,
    pub dialog: Option<Dialog>,
    pub busy: Option<Busy>,
    /// The first line on the screen after `PgUp` or `PgDn`. `None`: the
    /// selected row decides.
    pub scroll: Option<usize>,
    /// With it, the window has only the editor of this run.
    pub revision: Option<Box<Revision>>,
}

impl Window {
    /// The editor of the remaining steps of `voyage`.
    pub fn revise(id: u64, voyage: Voyage, issue: Issue, machine: &Machine) -> Self {
        let course = voyage.course().clone();
        let mut editor = Editor::new(course, None, "the steps of a paused run");
        editor.values = voyage.start.inputs.clone();
        editor.cursor = voyage.fixed_steps();
        let mut window = Self::new(id, issue);
        window.editor = Some(editor);
        window.revision = Some(Box::new(Revision { voyage, plan: None }));
        window.recheck(machine);
        window
    }

    /// The steps that the editor cannot change.
    pub fn fixed(&self) -> usize {
        let revision = self.revision.as_ref();
        revision.map_or(0, |revision| revision.voyage.fixed_steps())
    }

    /// The voyage of a [`Revision`] has a new state. After a change of its
    /// steps by another process, the old ones stay, so the change fails.
    pub fn follow(&mut self, voyage: &Voyage, machine: &Machine) {
        let Some(revision) = &mut self.revision else {
            return;
        };
        if revision.voyage.course() == voyage.course() && revision.voyage != *voyage {
            revision.voyage = voyage.clone();
            self.recheck(machine);
        }
    }

    pub fn new(id: u64, issue: Issue) -> Self {
        Self {
            id,
            issue,
            found: None,
            cursor: 0,
            marked: BTreeSet::new(),
            editor: None,
            dialog: None,
            busy: None,
            scroll: None,
            revision: None,
        }
    }

    fn library(&self) -> Option<&Library> {
        Some(&self.found.as_ref()?.as_ref().ok()?.library)
    }

    /// The step library: the actions of `bdm`, then the saved variants.
    pub fn navpoints(&self) -> Vec<NavpointDef> {
        let saved = self.library().map(|l| l.navpoints.clone());
        let mut all = NavpointDef::built_in();
        all.extend(saved.unwrap_or_default());
        all
    }

    /// The rows of the start list.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::New];
        rows.extend(examples::all().into_iter().map(Row::Example));
        if let Some(library) = self.library() {
            rows.extend(library.courses.iter().cloned().map(Row::Saved));
            // One action alone is not a workflow: it is in the library.
            let recent = library.recent.iter().filter(|r| !r.course.is_standalone());
            rows.extend(recent.map(|r| Row::Recent(r.course.clone(), r.started_at)));
        }
        rows.extend(self.navpoints().into_iter().map(Row::Navpoint));
        if let Some(Ok(Found {
            voyages: Ok(voyages),
            ..
        })) = &self.found
        {
            let alone = voyages
                .iter()
                .filter(|v| v.course().is_standalone() && self.issue.owns(v));
            rows.extend(alone.filter_map(|voyage| {
                Some(Row::Run {
                    voyage: voyage.start.id.clone(),
                    def: voyage.course().navpoints.first()?.def.clone(),
                    at: voyage.start.started_at,
                    passed: voyage.progress.state == State::Completed,
                })
            }));
        }
        rows
    }

    /// [`check_start`] with the key that changes the issue.
    fn check(
        &self,
        course: &Course,
        values: &BTreeMap<Fact, String>,
        machine: &Machine,
    ) -> Result<Box<CheckedStart>, Vec<String>> {
        check_start(&self.issue, course, values, machine).map_err(|mut problems| {
            if let Some(first) = problems.first_mut()
                && self.needs_other_issue(course)
            {
                first.push_str(" Press i for another issue.");
            }
            problems
        })
    }

    fn needs_other_issue(&self, course: &Course) -> bool {
        match &self.issue {
            Issue::Bead { state, .. } => match state {
                BeadState::Closed | BeadState::Gone => true,
                BeadState::Open => course.starts_with.contains(&Fact::LinearIssue),
                BeadState::Live(_) => false,
            },
            Issue::None | Issue::Linear(_) => false,
        }
    }

    /// Why the workflow of a row cannot start on the issue now.
    pub fn reason(&self, row: &Row, machine: &Machine) -> Option<String> {
        let course = row.course()?;
        let problems = self.check(&course, &BTreeMap::new(), machine).err()?;
        problems.into_iter().next()
    }

    /// Checks the workflow of the editor again.
    fn recheck(&mut self, machine: &Machine) {
        if let (Some(revision), Some(editor)) = (&mut self.revision, &mut self.editor) {
            let env = Environment {
                agents: &machine.agents,
                config: &machine.config,
                project_root: &machine.project_root,
            };
            let old = &revision.voyage.course().starts_with;
            editor.course.starts_with.clone_from(old);
            let checked = revision.voyage.check_plan(&editor.course, &env);
            let checked = checked.map(Box::new).map_err(problem_texts);
            editor.check = match &checked {
                Ok(plan) => Ok(Box::new(plan.start().clone())),
                Err(problems) => Err(problems.clone()),
            };
            revision.plan = checked.ok();
            editor.cursor = editor.cursor.min(editor.len().saturating_sub(1));
            return;
        }
        let Some(editor) = &self.editor else {
            return;
        };
        let check = self.check(&editor.course, &editor.values, machine);
        if let Some(editor) = &mut self.editor {
            editor.check = check;
            editor.cursor = editor.cursor.min(editor.len().saturating_sub(1));
        }
    }

    /// Reads the issue from the tree again. A preview or a question for an
    /// issue that changed closes. Returns the message for the operator.
    pub fn sync(
        &mut self,
        find: &dyn Fn(&str) -> Option<Issue>,
        machine: &Machine,
    ) -> Option<String> {
        let Issue::Bead { id, title, .. } = &self.issue else {
            return None;
        };
        let now = find(id).unwrap_or_else(|| Issue::Bead {
            id: id.clone(),
            title: title.clone(),
            state: BeadState::Gone,
        });
        if now == self.issue {
            return None;
        }
        self.issue = now;
        self.recheck(machine);
        let asked = self
            .dialog
            .take_if(|dialog| matches!(dialog, Dialog::Preview(_) | Dialog::Confirm(_)));
        asked.map(|_| {
            let id = self.issue.id().unwrap_or_default();
            let text = format!("{id} changed, so nothing started.");
            match self.issue.problem() {
                Some(problem) => format!("{text} {problem} Press i for another issue."),
                None => format!("{text} Press p to see the plan again."),
            }
        })
    }

    /// The active one-line input, for a paste.
    pub fn paste(&mut self, pasted: &str) -> bool {
        let input = match &mut self.dialog {
            Some(Dialog::Input(_, input)) => input,
            Some(Dialog::Step(form)) => return form.paste(pasted),
            _ => return false,
        };
        insert(input, pasted);
        true
    }

    /// The hints of the status bar. The last one stays on a narrow screen.
    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match (&self.dialog, &self.editor) {
            (Some(Dialog::Input(..)), _) => keymap::COURSE_INPUT_HINTS,
            (Some(Dialog::Add(_)), _) => keymap::COURSE_ADD_HINTS,
            (Some(Dialog::Step(form)), _) => form.hints(),
            (Some(Dialog::Change(_)), _) => keymap::COURSE_CHANGE_HINTS,
            (Some(Dialog::Discard), _) => keymap::COURSE_DISCARD_HINTS,
            (Some(Dialog::Preview(_)), _) => keymap::COURSE_PREVIEW_HINTS,
            (Some(Dialog::Confirm(Proposal::Start(_))), _) => keymap::COURSE_CONFIRM_HINTS,
            (Some(Dialog::Confirm(Proposal::Steps { plan, .. })), _) => {
                if plan.scope().is_empty() {
                    keymap::COURSE_REVISE_HINTS
                } else {
                    keymap::COURSE_AUTHORIZE_HINTS
                }
            }
            (None, Some(_)) if self.revision.is_some() => keymap::COURSE_REVISION_HINTS,
            (None, Some(editor)) if editor.single => keymap::COURSE_ACTION_HINTS,
            (None, Some(_)) => keymap::COURSE_EDIT_HINTS,
            (None, None) => keymap::COURSE_LIST_HINTS,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>) -> Outcome {
        let mut out = Outcome::default();
        // The request has its plan already, so no key can change it.
        let runs = match self.busy {
            Some(Busy::Start) => Some("The simulation starts. Esc closes the window."),
            Some(Busy::Revise) => Some("The run gets its steps. Esc closes the window."),
            Some(Busy::Save) | None => None,
        };
        if let Some(text) = runs {
            match key.code {
                KeyCode::Esc => out.close = true,
                _ => out.say(Level::Info, text),
            }
            return out;
        }
        let scrolls = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
        if scrolls && !matches!(self.dialog, Some(Dialog::Input(..) | Dialog::Step(_))) {
            let down = key.code == KeyCode::PageDown;
            self.scroll = Some(view::course::scrolled(self, ctx.machine, ctx.screen, down));
            return out;
        }
        let dialog = self.dialog.take();
        let has_modifier = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let types = matches!(dialog, Some(Dialog::Input(..) | Dialog::Step(_)));
        if has_modifier && !types {
            self.dialog = dialog;
            return out;
        }
        self.scroll = None;
        match dialog {
            Some(dialog) => self.dialog = self.on_dialog_key(dialog, key, ctx, &mut out),
            None => match self.editor.take() {
                Some(editor) => self.editor = self.on_edit_key(editor, key, ctx, &mut out),
                None => self.on_list_key(key, ctx, &mut out),
            },
        }
        self.recheck(ctx.machine);
        out.close |= self.revision.is_some() && self.editor.is_none();
        out
    }

    /// The keys of the editor that a paused run does not permit. Returns
    /// false for a key that does the same as in each other workflow.
    fn on_revision_key(&mut self, editor: &Editor, key: KeyEvent, out: &mut Outcome) -> bool {
        let Some(revision) = &self.revision else {
            return false;
        };
        let fixed = revision.voyage.fixed_steps();
        let at = editor.cursor;
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let blocked = match key.code {
            KeyCode::Char('s') => {
                match (&revision.plan, &editor.check) {
                    _ if !editor.changed() => out.say(Level::Info, "The steps did not change."),
                    (Some(plan), _) => {
                        out.proposal = Some(Proposal::Steps {
                            run: revision.voyage.start.id.clone(),
                            plan: plan.clone(),
                        });
                    }
                    (None, Err(problems)) => {
                        let first = problems.first().cloned().unwrap_or_default();
                        out.say(Level::Warn, format!("Not saved: {first}"));
                    }
                    (None, Ok(_)) => {}
                }
                return true;
            }
            KeyCode::Char('i' | 'p' | 'r' | 't' | 'n' | 'S') => {
                let text = "Only the remaining steps can change. s saves them.";
                out.say(Level::Info, text);
                return true;
            }
            KeyCode::Enter | KeyCode::Char('e') if editor.ask().is_some() => {
                out.say(Level::Info, "The start values of a run cannot change.");
                return true;
            }
            KeyCode::Enter | KeyCode::Char('e' | 'x' | 'J') => at < fixed,
            KeyCode::Down if shift => at < fixed,
            KeyCode::Char('K') => at <= fixed,
            KeyCode::Up if shift => at <= fixed,
            // The new step follows the selected one.
            KeyCode::Char('a' | 'c') => at + 1 < fixed,
            _ => false,
        };
        if blocked {
            let text = "The run did this step already, so it cannot change.";
            out.say(Level::Info, text);
        }
        blocked
    }

    fn on_list_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>, out: &mut Outcome) {
        let rows = self.rows();
        let row = rows.get(self.cursor);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => out.close = true,
            KeyCode::Char('i') => self.input(Ask::Issue),
            KeyCode::Tab | KeyCode::BackTab => {
                self.cursor = next_section(&rows, self.cursor, key.code == KeyCode::Tab);
            }
            KeyCode::Enter => {
                self.editor = row.map(open);
            }
            KeyCode::Char('p' | 'r') => {
                let Some(row) = row.filter(|row| **row != Row::New) else {
                    out.say(Level::Info, "Press Enter to add the steps first.");
                    return;
                };
                self.editor = Some(open(row));
                self.recheck(ctx.machine);
                self.show_plan(key.code == KeyCode::Char('r'), out);
            }
            KeyCode::Char('t') => {
                let Some(row) = row.filter(|row| **row != Row::New) else {
                    out.say(Level::Info, "Press Enter to add the steps first.");
                    return;
                };
                self.editor = Some(open(row));
                self.open_start(out);
            }
            KeyCode::Char(' ') => match row {
                Some(Row::Run { voyage, .. }) => {
                    if !self.marked.remove(voyage) {
                        self.marked.insert(voyage.clone());
                    }
                }
                _ => out.say(
                    Level::Info,
                    "Space marks the steps that ran alone on this issue.",
                ),
            },
            KeyCode::Char('s') => self.combine_marked(&rows, out),
            code => self.cursor = moved(self.cursor, rows.len(), code),
        }
    }

    /// `s` in the list: a workflow from the marked runs, for an edit. It saves
    /// nothing.
    fn combine_marked(&mut self, rows: &[Row], out: &mut Outcome) {
        let mut runs: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Run {
                    voyage,
                    def,
                    at,
                    passed,
                } if self.marked.contains(voyage) => Some((*at, def.clone(), *passed)),
                _ => None,
            })
            .collect();
        if runs.len() < 2 {
            let text = "Mark two or more steps of this issue with space, then press s.";
            out.say(Level::Info, text);
            return;
        }
        runs.sort_by_key(|(at, ..)| *at);
        let runs: Vec<_> = runs.into_iter().map(|(_, def, ok)| (def, ok)).collect();
        let course = Course::from_runs(PROPOSED_NAME, &runs);
        let mut editor = Editor::new(course, None, "from the steps of this issue, not saved");
        editor.single = false;
        // `Esc` asks before it drops the proposal.
        editor.base = Course::new("", []);
        self.editor = Some(editor);
    }

    fn input(&mut self, ask: Ask) {
        self.dialog = Some(Dialog::Input(ask, Input::default()));
    }

    fn on_edit_key(
        &mut self,
        mut editor: Editor,
        key: KeyEvent,
        ctx: &Ctx<'_>,
        out: &mut Outcome,
    ) -> Option<Editor> {
        if self.on_revision_key(&editor, key, out) {
            return Some(editor);
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let single = editor.single;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if !editor.changed() {
                    return None;
                }
                self.dialog = Some(Dialog::Discard);
            }
            KeyCode::Char('i') => self.input(Ask::Issue),
            KeyCode::Char('p' | 'r') => {
                self.editor = Some(editor);
                self.recheck(ctx.machine);
                self.show_plan(key.code == KeyCode::Char('r'), out);
                return self.editor.take();
            }
            KeyCode::Char('t') => {
                self.editor = Some(editor);
                self.open_start(out);
                return self.editor.take();
            }
            KeyCode::Enter | KeyCode::Char('e') => {
                if let Some(fact) = editor.ask() {
                    let value = editor.values.get(&fact).cloned().unwrap_or_default();
                    self.dialog = Some(Dialog::Input(Ask::Value(fact), Input::new(value)));
                } else if let Some(at) = editor.step() {
                    let form = StepForm::new(&editor.course, at, single, ctx.machine);
                    self.dialog = form.map(|form| Dialog::Step(Box::new(form)));
                }
            }
            KeyCode::Char('a' | 'c' | 'x' | 'J' | 'K' | 'n' | 's' | 'S') if single => {
                let text = "One step runs alone. For more steps, press Esc and open a workflow.";
                out.say(Level::Info, text);
            }
            KeyCode::Char('a') => self.dialog = Some(Dialog::Add(0)),
            KeyCode::Char('c') => {
                if let Some(at) = editor.step() {
                    let copied = editor.course.navpoints[at].clone();
                    let rules = copied.on_failure;
                    let id = editor.course.insert(at + 1, copied.def, rules);
                    let new = editor.course.navpoints.iter_mut().find(|n| n.id == id);
                    if let Some(new) = new {
                        new.timeout_minutes = copied.timeout_minutes;
                    }
                    editor.course.fit_inputs();
                    editor.cursor = at + 1;
                }
            }
            KeyCode::Char('x') => {
                if let Some(at) = editor.step() {
                    let mut course = editor.course.clone();
                    course.navpoints.remove(at);
                    self.change(&mut editor, course, at);
                }
            }
            KeyCode::Char('J') => self.reorder(&mut editor, true),
            KeyCode::Char('K') => self.reorder(&mut editor, false),
            KeyCode::Down if shift && !single => self.reorder(&mut editor, true),
            KeyCode::Up if shift && !single => self.reorder(&mut editor, false),
            KeyCode::Char('n') => {
                let input = Input::new(editor.course.name.clone());
                self.dialog = Some(Dialog::Input(Ask::Rename, input));
            }
            KeyCode::Char('s') if editor.seen.is_some() => {
                editor.saving |= self.save(&editor.course, editor.seen.as_ref(), out);
            }
            KeyCode::Char('s' | 'S') => {
                let input = Input::new(editor.course.name.clone());
                self.dialog = Some(Dialog::Input(Ask::SaveAs, input));
            }
            code => editor.cursor = moved(editor.cursor, editor.len(), code),
        }
        Some(editor)
    }

    fn reorder(&mut self, editor: &mut Editor, down: bool) {
        let Some(at) = editor.step() else {
            return;
        };
        let to = if down {
            Some(at + 1)
        } else {
            at.checked_sub(1)
        };
        let Some(to) = to.filter(|to| *to < editor.course.navpoints.len()) else {
            return;
        };
        let mut course = editor.course.clone();
        course.navpoints.swap(at, to);
        self.change(editor, course, to);
    }

    /// Makes the change, or asks first when a return gets another meaning.
    fn change(&mut self, editor: &mut Editor, mut course: Course, cursor: usize) {
        course.fit_inputs();
        let routes = editor.course.changed_routes(&course);
        if routes.is_empty() {
            editor.course = course;
            editor.cursor = cursor;
            return;
        }
        self.dialog = Some(Dialog::Change(Box::new(Change {
            course,
            cursor,
            routes,
        })));
    }

    /// Sends a save. Returns false when it does not run.
    fn save(&mut self, course: &Course, seen: Option<&Course>, out: &mut Outcome) -> bool {
        if self.busy.is_some() {
            out.say(
                Level::Info,
                "The last save still runs. Press the key again.",
            );
            return false;
        }
        if let Some(problem) = course.problems().first() {
            out.say(Level::Error, format!("Not saved: {problem}."));
            return false;
        }
        self.busy = Some(Busy::Save);
        out.requests.push(Request::Save {
            window: self.id,
            course: Box::new(course.clone()),
            seen: seen.cloned().map(Box::new),
        });
        true
    }

    /// `p` shows the plan of the editor, and `r` (`proposes`) gives it to the
    /// opener. Without a plan, the message tells what is missing.
    fn show_plan(&mut self, proposes: bool, out: &mut Outcome) {
        let Some(editor) = &self.editor else {
            return;
        };
        match &editor.check {
            Ok(start) if proposes => self.propose(start.clone(), out),
            Ok(start) => self.dialog = Some(Dialog::Preview(start.clone())),
            Err(problems) => {
                let first = problems.first().cloned().unwrap_or_default();
                out.say(Level::Warn, format!("Not ready: {first}"));
            }
        }
    }

    /// `t`: the start window takes the workflow of the editor. It asks for the
    /// values that are missing.
    fn open_start(&self, out: &mut Outcome) {
        let Some(editor) = &self.editor else {
            return;
        };
        let problem = self.issue.problem();
        let problems = editor.course.problems();
        let problem = problem.or_else(|| problems.first().map(problem_text));
        if self.busy.is_some() {
            out.say(
                Level::Info,
                "The last save still runs. Press the key again.",
            );
        } else if let Some(problem) = problem {
            out.say(Level::Warn, format!("Not ready: {problem}"));
        } else {
            out.starts = true;
        }
    }

    /// Opens the workflow of `row` in the editor.
    pub fn edit(&mut self, row: &Row, values: BTreeMap<Fact, String>, machine: &Machine) {
        let mut editor = open(row);
        editor.values = values;
        self.editor = Some(editor);
        self.recheck(machine);
    }

    fn propose(&self, start: Box<CheckedStart>, out: &mut Outcome) {
        if self.busy.is_some() {
            out.say(
                Level::Info,
                "The last save still runs. Press the key again.",
            );
        } else {
            out.proposal = Some(Proposal::Start(start));
        }
    }

    /// Asks the operator about a plan. The answer comes as
    /// [`Outcome::confirmed`].
    pub fn ask(&mut self, proposal: Proposal) {
        self.dialog = Some(Dialog::Confirm(proposal));
    }

    fn on_dialog_key(
        &mut self,
        dialog: Dialog,
        key: KeyEvent,
        ctx: &Ctx<'_>,
        out: &mut Outcome,
    ) -> Option<Dialog> {
        let yes = matches!(key.code, KeyCode::Char('y' | 'Y'));
        let no = matches!(key.code, KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc);
        match dialog {
            Dialog::Input(ask, mut input) => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => match self.answer(&ask, input.value().trim(), ctx, out) {
                    Ok(()) => None,
                    Err(problem) => {
                        out.say(Level::Error, problem);
                        Some(Dialog::Input(ask, input))
                    }
                },
                _ => {
                    textarea::edit(&mut input, key);
                    Some(Dialog::Input(ask, input))
                }
            },
            Dialog::Add(at) => {
                let library = self.navpoints();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => None,
                    KeyCode::Enter => {
                        if let (Some(def), Some(editor)) = (library.get(at), &mut self.editor) {
                            // The new step follows the selected one.
                            let steps = editor.course.navpoints.len();
                            let place = (editor.cursor + 1).min(steps);
                            let rules = FailureRules::default();
                            editor.course.insert(place, def.clone(), rules);
                            editor.course.fit_inputs();
                            editor.cursor = place;
                        }
                        None
                    }
                    code => Some(Dialog::Add(moved(at, library.len(), code))),
                }
            }
            Dialog::Step(mut form) => match form.on_key(key) {
                step::Done::Open => Some(Dialog::Step(form)),
                step::Done::Cancel => None,
                step::Done::Apply => match form.navpoint() {
                    Ok(navpoint) => {
                        let steps = self.editor.iter_mut().flat_map(|e| &mut e.course.navpoints);
                        for step in steps.filter(|step| step.id == navpoint.id) {
                            *step = navpoint.clone();
                        }
                        None
                    }
                    Err(problem) => {
                        out.say(Level::Error, problem);
                        Some(Dialog::Step(form))
                    }
                },
            },
            Dialog::Change(change) if yes => {
                if let Some(editor) = &mut self.editor {
                    editor.course = change.course;
                    editor.cursor = change.cursor;
                }
                None
            }
            Dialog::Discard if yes => {
                self.editor = None;
                None
            }
            // The opener gets the plan that the operator reads.
            Dialog::Preview(start) if key.code == KeyCode::Char('r') => {
                self.propose(start, out);
                None
            }
            Dialog::Confirm(Proposal::Start(start)) if key.code == KeyCode::Char('p') => {
                Some(Dialog::Preview(start))
            }
            Dialog::Confirm(proposal) if proposal.accepts(key.code) => {
                self.busy = Some(match proposal {
                    Proposal::Start(_) => Busy::Start,
                    Proposal::Steps { .. } => Busy::Revise,
                });
                out.confirmed = Some(proposal);
                None
            }
            _ if no => None,
            dialog => Some(dialog),
        }
    }

    /// The answer `text` to an input. `Err`: the input stays open.
    fn answer(
        &mut self,
        ask: &Ask,
        text: &str,
        ctx: &Ctx<'_>,
        out: &mut Outcome,
    ) -> Result<(), String> {
        match ask {
            Ask::Issue => {
                let issue = (ctx.find)(text)
                    .or_else(|| Issue::linear(text))
                    .ok_or("No bead has this id, and it is not a Linear issue such as ENG-123.")?;
                if issue.id() != self.issue.id() {
                    // The marks and the start values are of the old issue.
                    self.marked.clear();
                    if let Some(editor) = &mut self.editor {
                        editor.values.clear();
                    }
                }
                let row = self.rows().get(self.cursor).cloned();
                self.issue = issue;
                self.select(row);
            }
            Ask::Value(fact) => {
                let Some(editor) = &mut self.editor else {
                    return Ok(());
                };
                if text.is_empty() {
                    editor.values.remove(fact);
                } else if fact.accepts(text) {
                    editor.values.insert(*fact, text.to_owned());
                } else {
                    return Err(format!("{}.", capital(&Problem::Value { fact: *fact })));
                }
            }
            Ask::Rename | Ask::SaveAs => {
                let Some(editor) = &mut self.editor else {
                    return Ok(());
                };
                let mut course = editor.course.clone();
                text.clone_into(&mut course.name);
                let problems = course.problems();
                let bad = |p: &&Problem| matches!(p, Problem::Name(name) if name == text);
                if let Some(problem) = problems.iter().find(bad) {
                    return Err(format!("{}.", capital(problem)));
                }
                if *ask == Ask::Rename {
                    editor.course = course;
                } else {
                    let saving = self.save(&course, None, out);
                    if let Some(editor) = &mut self.editor {
                        editor.saving |= saving;
                    }
                }
            }
        }
        Ok(())
    }

    /// Selects `row` after a change of the rows, so that a key does not go to
    /// another row.
    fn select(&mut self, row: Option<Row>) {
        let rows = self.rows();
        let found = row.and_then(|row| rows.iter().position(|other| *other == row));
        self.cursor = found.unwrap_or(self.cursor.min(rows.len().saturating_sub(1)));
    }

    /// The library is there.
    pub fn on_loaded(&mut self, found: Result<Found, String>) {
        let row = self.rows().get(self.cursor).cloned();
        self.found = Some(found);
        self.select(row);
    }

    /// The end of the save of `course`. An error keeps the edit. The operator
    /// can have another workflow in the editor now: it does not get the entry.
    pub fn on_saved(&mut self, course: Course, saved: bool) {
        self.busy = None;
        let Some(editor) = self.editor.as_mut().filter(|editor| editor.saving) else {
            return;
        };
        editor.saving = false;
        if saved {
            editor.course.name.clone_from(&course.name);
            editor.base = course.clone();
            editor.seen = Some(course);
            editor.origin = "saved";
        }
    }

    /// The run did not start, or it did not get the steps. The workflow stays
    /// for another try.
    pub fn on_start_failed(&mut self) {
        self.busy = None;
    }
}

/// The start of `course` on `issue`, or why it is not possible. `values` are
/// the other start values.
pub fn check_start(
    issue: &Issue,
    course: &Course,
    values: &BTreeMap<Fact, String>,
    machine: &Machine,
) -> Result<Box<CheckedStart>, Vec<String>> {
    if let Some(problem) = issue.problem() {
        let mut problems = vec![problem];
        // The definition does not need the issue.
        problems.extend(course.problems().iter().map(ToString::to_string));
        return Err(problems);
    }
    let alone = course.is_standalone();
    let imports = course.starts_with.contains(&Fact::LinearIssue);
    let mut inputs: StartInputs = values.clone();
    let course = match issue {
        Issue::Linear(key) if alone && !imports => {
            return Err(vec![format!(
                "It needs a bead, and {key} is a Linear issue. Run Import from Linear first."
            )]);
        }
        Issue::Bead { .. } if imports => {
            return Err(vec!["It starts from a Linear issue.".to_owned()]);
        }
        Issue::Linear(key) => {
            inputs.insert(Fact::LinearIssue, key.clone());
            course.clone().for_linear()
        }
        Issue::Bead { id, .. } => {
            inputs.insert(Fact::Bead, id.clone());
            course.clone().for_bead()
        }
        Issue::None => return Err(Vec::new()),
    };
    inputs.retain(|fact, _| course.starts_with.contains(fact));
    let env = Environment {
        agents: &machine.agents,
        config: &machine.config,
        project_root: &machine.project_root,
    };
    let start = course.start(inputs, &env).map_err(problem_texts)?;
    Ok(Box::new(start))
}

/// The editor for a row.
fn open(row: &Row) -> Editor {
    let origin = match row {
        Row::New => "new, not saved",
        Row::Example(_) => "a copy of a workflow of bdm",
        Row::Saved(_) => "saved",
        Row::Recent(..) => "a copy of a recent workflow",
        Row::Navpoint(_) | Row::Run { .. } => "one step alone",
    };
    let seen = match row {
        Row::Saved(course) => Some(course.clone()),
        _ => None,
    };
    let course = row
        .course()
        .unwrap_or_else(|| Course::new(NEW_NAME, [Fact::Bead]));
    Editor::new(course, seen, origin)
}

/// The place after a key that moves in a list of `count` rows.
fn moved(at: usize, count: usize, code: KeyCode) -> usize {
    let last = count.saturating_sub(1);
    match code {
        KeyCode::Char('j') | KeyCode::Down => (at + 1).min(last),
        KeyCode::Char('k') | KeyCode::Up => at.saturating_sub(1),
        KeyCode::Char('g') | KeyCode::Home => 0,
        KeyCode::Char('G') | KeyCode::End => last,
        _ => at,
    }
}

/// The first row of the next or the previous section.
fn next_section(rows: &[Row], at: usize, forward: bool) -> usize {
    let starts: Vec<usize> = (0..rows.len())
        .filter(|&i| i == 0 || rows[i].section() != rows[i - 1].section())
        .collect();
    let now = starts.iter().rposition(|&start| start <= at).unwrap_or(0);
    let count = starts.len().max(1);
    let next = if forward { now + 1 } else { now + count - 1 };
    starts.get(next % count).copied().unwrap_or(0)
}

fn insert(input: &mut Input, pasted: &str) {
    for c in pasted.trim_end().chars() {
        let c = if c.is_control() { ' ' } else { c };
        input.handle(InputRequest::InsertChar(c));
    }
}

fn problem_texts(error: CourseError) -> Vec<String> {
    match error {
        CourseError::Invalid { problems, .. } => problems.iter().map(problem_text).collect(),
        CourseError::Publication => vec![NO_PUBLICATION.to_owned()],
        other => vec![other.to_string()],
    }
}

fn problem_text(problem: &Problem) -> String {
    match problem {
        Problem::MissingValue(fact) => {
            format!("It needs {fact}. Type its value.")
        }
        problem => format!("{}.", capital(problem)),
    }
}

fn capital(text: &impl ToString) -> String {
    let text = text.to_string();
    let mut chars = text.chars();
    // An id of a step keeps its form.
    match chars.next() {
        Some(first) if text.starts_with("the ") => {
            first.to_uppercase().collect::<String>() + chars.as_str()
        }
        _ => text,
    }
}

/// The recovery text of a step: each kind of failure and its response.
pub fn recovery(rules: &FailureRules) -> String {
    let mut text = format!(
        "defect → {} · trouble → {}",
        response(&rules.defect),
        response(&rules.trouble)
    );
    let limited = |r: &beadmux_core::course::Response| {
        use beadmux_core::course::Response as R;
        matches!(r, R::Retry { .. } | R::ReturnTo { .. })
    };
    if limited(&rules.defect) || limited(&rules.trouble) {
        text.push_str(match rules.exhausted {
            Exhausted::Ask => " · then ask",
            Exhausted::Stop => " · then stop",
        });
    }
    text
}

#[cfg(test)]
mod tests;
