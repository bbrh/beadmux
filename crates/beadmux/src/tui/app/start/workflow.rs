//! The workflow and the one step of the start window (ARCHITECTURE 9.5). The
//! window starts a built-in or a saved definition, or the one that the workflow
//! editor gave it. Each step has its own agent settings.

use std::collections::BTreeMap;

use beadmux_core::course::publish::Grant;
use beadmux_core::course::{
    ActionKind, CheckedStart, Course, Fact, Library, NavpointDef, examples,
};
use beadmux_core::decisions::clean_line;
use beadmux_core::start::{Mode, WorkflowRequest};
use tui_input::Input;

use super::{StartField, Timing};
use crate::course_worker;
use crate::tui::course::{self, Issue, Machine, Row};
use crate::tui::fields::cycle;

/// Why no workflow starts on more than one bead.
pub(super) const ONE_BEAD: &str = "A workflow and one step run on one bead. Empty the picked beads, or use One agent or \
     Coordinate.";
/// Why no workflow starts without the definitions of the agents.
const NO_MACHINE: &str = "Cannot read the agent definitions. Run bdm doctor.";
const NO_SIMULATION: &str = "A simulation cannot write to a remote service. Select Real work.";
const NO_REMOTE: &str = "It writes to a remote service. Type the name of the remote in Push to.";

/// The workflow part of the start window.
#[derive(Debug, Clone)]
pub struct WorkflowForm {
    /// The issue of the run. It is not the selection of the tree.
    pub issue: Issue,
    /// The definitions of the project. `None`: nobody read them.
    library: Option<Result<Library, String>>,
    loads: bool,
    /// The definition from the workflow editor. It is not saved.
    given: Option<Course>,
    /// The names of the selected workflow and of the selected step. `None`: the
    /// first choice. A reload of the library keeps the name.
    workflow: Option<String>,
    step: Option<String>,
    /// The start values of the definition, for example the target branch.
    pub values: BTreeMap<Fact, Input>,
    pub simulates: bool,
    /// The remote of the permission. Empty: the run can publish nothing.
    pub remote: Input,
    /// The permitted files. Empty: the expected paths of the bead.
    pub paths: Input,
    pub any_path: bool,
    pub updates: bool,
    pub accepts_commits: bool,
    /// The start with these values, or why it is not possible.
    pub check: Result<Box<CheckedStart>, Vec<String>>,
}

impl WorkflowForm {
    pub(super) fn new(issue: Issue) -> Self {
        Self {
            issue,
            library: None,
            loads: false,
            given: None,
            workflow: None,
            step: None,
            values: BTreeMap::new(),
            simulates: false,
            remote: Input::default(),
            paths: Input::default(),
            any_path: false,
            updates: false,
            accepts_commits: false,
            check: Err(Vec::new()),
        }
    }

    /// Selects the definition of the editor with its start values.
    pub(super) fn give(&mut self, course: Course, values: &BTreeMap<Fact, String>) {
        self.values = values
            .iter()
            .map(|(fact, value)| (*fact, Input::new(value.clone())))
            .collect();
        self.given = Some(course);
    }

    /// True when the caller must read the library now.
    pub(super) fn takes_library(&mut self) -> bool {
        let needed = self.library.is_none() && !self.loads;
        self.loads |= needed;
        needed
    }

    pub(super) fn on_library(&mut self, library: Result<Library, String>) {
        self.loads = false;
        self.library = Some(library);
    }

    /// The state of the library, when it does not give its definitions.
    pub fn library_note(&self) -> Option<String> {
        match &self.library {
            None if self.loads => Some("reading the saved definitions…".to_owned()),
            Some(Err(error)) => Some(format!(
                "cannot read the saved definitions: {}",
                clean_line(error)
            )),
            Some(Ok(_)) | None => None,
        }
    }

    /// The choices: the definition of the editor, those of `bdm`, then the saved
    /// ones.
    fn rows(&self, single: bool) -> Vec<Row> {
        let library = self.library.as_ref().and_then(|found| found.as_ref().ok());
        let given = self.given.iter().filter(|c| c.is_standalone() == single);
        let given = given.cloned().map(|course| match single {
            true => course
                .navpoints
                .first()
                .map(|n| Row::Navpoint(n.def.clone())),
            false => Some(Row::Example(course)),
        });
        let mut rows: Vec<Row> = given.flatten().collect();
        if single {
            let saved = library.map(|library| library.navpoints.clone());
            let all = NavpointDef::built_in().into_iter();
            rows.extend(all.chain(saved.unwrap_or_default()).map(Row::Navpoint));
        } else {
            rows.extend(examples::all().into_iter().map(Row::Example));
            let saved = library.map(|library| library.courses.clone());
            rows.extend(saved.unwrap_or_default().into_iter().map(Row::Saved));
        }
        rows
    }

    /// The names of the choices.
    pub fn names(&self, single: bool) -> Vec<String> {
        let first_is_given = self
            .given
            .as_ref()
            .is_some_and(|given| given.is_standalone() == single);
        let rows = self.rows(single).into_iter().enumerate();
        rows.map(|(at, row)| match at == 0 && first_is_given {
            true => format!("{} (editor)", row.name()),
            false => row.name(),
        })
        .collect()
    }

    /// The place of the selected definition in [`WorkflowForm::names`].
    pub fn selected(&self, single: bool) -> usize {
        let name = if single { &self.step } else { &self.workflow };
        let name = name.as_ref();
        let found = name.and_then(|name| self.names(single).iter().position(|n| n == name));
        found.unwrap_or(0)
    }

    /// The selected definition.
    pub(super) fn row(&self, single: bool) -> Option<Row> {
        self.rows(single).into_iter().nth(self.selected(single))
    }

    pub fn course(&self, single: bool) -> Option<Course> {
        self.row(single)?.course()
    }

    /// The fields that decide what the run does.
    pub(super) fn fields(&self, single: bool) -> Vec<StartField> {
        let mut fields = vec![StartField::Workflow];
        let Some(course) = self.course(single) else {
            return fields;
        };
        let typed = course::typed_facts(&course).into_iter();
        fields.extend(typed.map(StartField::Value));
        fields.push(StartField::Run);
        if course.publishes() && !self.simulates {
            fields.push(StartField::Remote);
        }
        fields
    }

    /// The rest of the permission. Only a run that publishes has it.
    pub(super) fn advanced_fields(&self, single: bool) -> Vec<StartField> {
        let Some(course) = self.course(single).filter(Course::publishes) else {
            return Vec::new();
        };
        if self.simulates {
            return Vec::new();
        }
        let mut fields = vec![StartField::AnyPath];
        if !self.any_path {
            fields.push(StartField::Paths);
        }
        fields.push(StartField::Updates);
        let has = |fact| course.starts_with.contains(&fact);
        if has(Fact::Commit) || has(Fact::PushedCommit) {
            fields.push(StartField::History);
        }
        fields
    }

    pub(super) fn change(&mut self, field: StartField, single: bool, forward: bool) {
        match field {
            StartField::Workflow => {
                let names = self.names(single);
                let next = cycle(self.selected(single), names.len(), forward);
                let name = names.into_iter().nth(next);
                if single {
                    self.step = name;
                } else {
                    self.workflow = name;
                }
                // A permission is for one definition.
                self.remote.reset();
                self.paths.reset();
                (self.any_path, self.updates, self.accepts_commits) = (false, false, false);
            }
            StartField::Run => self.simulates = !self.simulates,
            StartField::AnyPath => self.any_path = !self.any_path,
            StartField::Updates => self.updates = !self.updates,
            StartField::History => self.accepts_commits = !self.accepts_commits,
            _ => {}
        }
    }

    pub(super) fn input(&mut self, field: StartField) -> Option<&mut Input> {
        match field {
            StartField::Value(fact) => Some(self.values.entry(fact).or_default()),
            StartField::Remote => Some(&mut self.remote),
            StartField::Paths => Some(&mut self.paths),
            _ => None,
        }
    }

    pub(super) fn typed_values(&self) -> BTreeMap<Fact, String> {
        let values = self.values.iter();
        let values = values.map(|(fact, input)| (*fact, input.value().trim().to_owned()));
        values.filter(|(_, value)| !value.is_empty()).collect()
    }

    /// Checks the start again and gives the reasons against it.
    pub(super) fn recheck(
        &mut self,
        single: bool,
        machine: Option<&Machine>,
        timing: Timing,
    ) -> Vec<String> {
        let (Some(machine), Some(course)) = (machine, self.course(single)) else {
            self.check = Err(Vec::new());
            return vec![NO_MACHINE.to_owned()];
        };
        let values = self.typed_values();
        self.check = course::check_start(&self.issue, &course, &values, machine);
        let start = match &self.check {
            Ok(start) => start,
            Err(problems) => return problems.clone(),
        };
        let publishes = start.course().publishes();
        if self.simulates {
            let refused = publishes.then(|| NO_SIMULATION.to_owned());
            return refused.into_iter().collect();
        }
        let refusal = course_worker::check_start(&machine.config, start).err();
        let no_remote = publishes && self.remote.value().trim().is_empty();
        let no_remote = no_remote.then(|| NO_REMOTE.to_owned());
        let linear = timing == Timing::Queue && matches!(self.issue, Issue::Linear(_));
        let linear = linear.then(|| "Only a bead can wait in the queue.".to_owned());
        refusal.into_iter().chain(no_remote).chain(linear).collect()
    }

    /// The request for the start that the window checked.
    pub(super) fn request(&self) -> Option<WorkflowRequest> {
        let start = self.check.as_ref().ok()?;
        let mode = match self.simulates {
            true => Mode::Simulation,
            false => Mode::Real(self.grant(start.course())),
        };
        WorkflowRequest::of(start, mode).ok()
    }

    /// What the operator wants to permit. The plan shows it, and only the yes to
    /// the plan permits it.
    fn grant(&self, course: &Course) -> Option<Grant> {
        let remote = self.remote.value().trim();
        if !course.publishes() || remote.is_empty() {
            return None;
        }
        let mut actions = course.navpoints.iter().filter_map(|step| step.def.action());
        let paths = self.paths.value().split(',').map(str::trim);
        let paths = paths.filter(|path| !path.is_empty() && !self.any_path);
        Some(Grant {
            remote: remote.to_owned(),
            paths: paths.map(str::to_owned).collect(),
            any_path: self.any_path,
            draft: actions.any(|action| action.kind == ActionKind::OpenDraftPullRequest),
            update: self.updates,
            accept_commits: self.accepts_commits,
        })
    }
}

/// The label of a start value.
pub(super) fn fact_label(fact: Fact) -> &'static str {
    match fact {
        Fact::LinearIssue => "Linear",
        Fact::Bead => "Bead",
        Fact::Target => "Target",
        Fact::Requirements => "Needs",
        Fact::Commit => "Commit",
        Fact::Completeness => "Complete",
        Fact::Tests => "Tests",
        Fact::PushedCommit => "Pushed",
        Fact::Ci => "CI",
        Fact::DraftPullRequest => "Draft PR",
        Fact::PullRequest => "PR",
    }
}
