//! The bead form: a new bead (`+`) and the result of `bd create`, or a
//! change of the selected bead (`e`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use beadmux_beads::{Bead, BeadEdit, BeadId, BeadStatus, NewBead, clean_labels};
use beadmux_core::expected::PATHS_KEY;
use beadmux_core::promote::{FEATURE_BRANCH_KEY, INHERIT, PROMOTE_KEY, PromoteConfig};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::{Input, InputRequest};

use super::{
    App, BeadAction, Cmd, EditorTarget, FolderPicker, Level, Overlay, STATUS_CHOICES, is_editor_key,
};
use crate::tui::textarea::{self, TextArea};

/// The types that the form offers, with their keys.
const BEAD_TYPES: [(&str, char); 5] = [
    ("task", 't'),
    ("bug", 'b'),
    ("feature", 'f'),
    ("epic", 'e'),
    ("chore", 'c'),
];

/// The priority of a new form.
const DEFAULT_PRIORITY: u8 = 2;

/// The bead part of the name of an editor file for a new bead.
const NEW_BEAD_LABEL: &str = "new";

/// The text between the labels in the labels field.
const LABEL_SEPARATOR: &str = ", ";

/// The most labels that the form shows below the labels field.
const TOP_LABELS: usize = 20;

/// A field of the form. `Tab` selects the fields in the order of
/// [`FormField::ALL`]: the title, the text fields of the left column, then
/// the fields of the right column. The form for a new bead has no Status
/// field (see [`BeadForm::has_field`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormField {
    Title,
    Description,
    Design,
    Acceptance,
    Notes,
    Type,
    Status,
    Priority,
    Parent,
    Assignee,
    Promote,
    Feature,
    Paths,
    Labels,
}

impl FormField {
    pub const ALL: [Self; 14] = [
        Self::Title,
        Self::Description,
        Self::Design,
        Self::Acceptance,
        Self::Notes,
        Self::Type,
        Self::Status,
        Self::Priority,
        Self::Parent,
        Self::Assignee,
        Self::Promote,
        Self::Feature,
        Self::Paths,
        Self::Labels,
    ];

    /// The text fields with more than one line, in the order of the left
    /// column.
    pub const TEXTS: [Self; 4] = [
        Self::Description,
        Self::Design,
        Self::Acceptance,
        Self::Notes,
    ];

    /// The fields of the right column.
    pub const PROPERTIES: [Self; 9] = [
        Self::Type,
        Self::Status,
        Self::Priority,
        Self::Parent,
        Self::Assignee,
        Self::Promote,
        Self::Feature,
        Self::Paths,
        Self::Labels,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Description => "Description",
            Self::Design => "Design",
            Self::Acceptance => "Acceptance criteria",
            Self::Notes => "Notes",
            Self::Type => "Type",
            Self::Status => "Status",
            Self::Priority => "Priority",
            Self::Parent => "Parent",
            Self::Assignee => "Assignee",
            Self::Promote => "Promote to",
            Self::Feature => "Feature",
            Self::Paths => "Paths",
            Self::Labels => "Labels",
        }
    }

    /// True for a text field with more than one line.
    pub fn is_text(self) -> bool {
        Self::TEXTS.contains(&self)
    }
}

/// A bead that can be the parent of the bead of the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentChoice {
    pub id: BeadId,
    pub title: String,
}

impl ParentChoice {
    fn of(bead: &Bead) -> Self {
        Self {
            id: bead.id.clone(),
            title: bead.title.clone(),
        }
    }
}

/// The bead that an edit form changes.
#[derive(Debug, Clone)]
pub struct EditTarget {
    pub id: BeadId,
    /// The values of the bead when the form opened.
    before: NewBead,
    /// The status of the bead when the form opened.
    status: BeadStatus,
}

/// The state of the bead form.
#[derive(Debug, Clone)]
pub struct BeadForm {
    /// The bead that the form changes. `None`: the form makes a new bead.
    pub target: Option<EditTarget>,
    pub field: FormField,
    pub title: Input,
    /// The types that the form offers: [`BEAD_TYPES`], and the type of the
    /// bead when [`BEAD_TYPES`] does not have it.
    pub types: Vec<String>,
    /// The index of the type in `types`.
    pub kind: usize,
    /// The statuses that the edit form offers: [`STATUS_CHOICES`], and the
    /// status of the bead when [`STATUS_CHOICES`] does not have it, for
    /// example `closed`.
    pub statuses: Vec<BeadStatus>,
    /// The index of the status in `statuses`.
    pub status: usize,
    pub priority: u8,
    /// The beads that can be the parent.
    pub parents: Vec<ParentChoice>,
    /// The index of the parent in `parents`. `None`: no parent.
    pub parent: Option<usize>,
    pub assignee: Input,
    /// The choices of the last stage: [`INHERIT`], the choices of the
    /// settings, and the value of the bead when the settings do not have it.
    pub promotes: Vec<String>,
    /// The index of the last stage in `promotes`.
    pub promote: usize,
    /// The feature branch. Blank: the bead has no value of its own.
    pub feature_branch: Input,
    /// The value of [`PATHS_KEY`], also when it is not valid. `None`: the
    /// bead has no value of its own. The folder picker changes it.
    pub paths: Option<String>,
    /// The labels, with a comma between two labels.
    pub labels: Input,
    /// The labels that the most beads of the workspace use, as
    /// [`top_labels`] gives them. The form shows them below the labels
    /// field.
    pub top_labels: Vec<String>,
    pub description: TextArea,
    pub design: TextArea,
    pub acceptance: TextArea,
    pub notes: TextArea,
}

impl BeadForm {
    /// An empty form with these parent choices and top labels.
    fn new(
        parents: Vec<ParentChoice>,
        parent: Option<usize>,
        top_labels: Vec<String>,
        promote: &PromoteConfig,
    ) -> Self {
        Self {
            target: None,
            field: FormField::Title,
            title: Input::default(),
            types: BEAD_TYPES
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            kind: 0,
            statuses: STATUS_CHOICES.iter().map(|(status, _)| *status).collect(),
            status: 0,
            priority: DEFAULT_PRIORITY,
            parents,
            parent,
            assignee: Input::default(),
            promotes: std::iter::once(INHERIT)
                .chain(promote.choices())
                .map(str::to_owned)
                .collect(),
            promote: 0,
            feature_branch: Input::default(),
            paths: None,
            labels: Input::default(),
            top_labels,
            description: TextArea::default(),
            design: TextArea::default(),
            acceptance: TextArea::default(),
            notes: TextArea::default(),
        }
    }

    /// The selected type.
    pub fn issue_type(&self) -> &str {
        self.types.get(self.kind).map_or("task", String::as_str)
    }

    /// The selected status.
    pub fn status_choice(&self) -> BeadStatus {
        self.statuses
            .get(self.status)
            .copied()
            .unwrap_or(BeadStatus::Open)
    }

    /// Selects `status`. A status that the form does not offer becomes one
    /// more choice.
    fn select_status(&mut self, status: BeadStatus) {
        self.status = match self.statuses.iter().position(|s| *s == status) {
            Some(index) => index,
            None => {
                self.statuses.push(status);
                self.statuses.len() - 1
            }
        };
    }

    /// The selected parent.
    pub fn parent_choice(&self) -> Option<&ParentChoice> {
        self.parents.get(self.parent?)
    }

    /// True when the labels field contains `label`.
    pub fn has_label(&self, label: &str) -> bool {
        self.labels.value().split(',').any(|l| l.trim() == label)
    }

    /// True when the form has `field`. The form for a new bead has no
    /// Status field: a new bead is open.
    pub fn has_field(&self, field: FormField) -> bool {
        field != FormField::Status || self.target.is_some()
    }

    /// Selects the next field, or the previous field. The order wraps
    /// around.
    fn step(&mut self, forward: bool) {
        let fields: Vec<FormField> = FormField::ALL
            .into_iter()
            .filter(|f| self.has_field(*f))
            .collect();
        let count = fields.len();
        let index = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        let next = if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        };
        self.field = fields.get(next).copied().unwrap_or(FormField::Title);
    }

    /// The values of the form, without the spaces at the start and at the
    /// end of the text fields. The labels are as [`clean_labels`] gives
    /// them.
    fn values(&self) -> NewBead {
        let labels: Vec<String> = self.labels.value().split(',').map(str::to_owned).collect();
        NewBead {
            title: self.title.value().trim().to_owned(),
            issue_type: self.issue_type().to_owned(),
            priority: self.priority,
            parent: self.parent_choice().map(|c| c.id.clone()),
            description: self.description.value().trim().to_owned(),
            design: self.design.value().trim().to_owned(),
            acceptance_criteria: self.acceptance.value().trim().to_owned(),
            notes: self.notes.value().trim().to_owned(),
            assignee: self.assignee.value().trim().to_owned(),
            labels: clean_labels(&labels),
            metadata: self.metadata(),
        }
    }

    /// The metadata of the promotion and of the expected paths. A key without
    /// a value of the bead is not in it.
    fn metadata(&self) -> BTreeMap<String, String> {
        let promote = self.promotes.get(self.promote).filter(|_| self.promote > 0);
        let feature = self.feature_branch.value().trim();
        let feature = (!feature.is_empty()).then(|| feature.to_owned());
        [
            (PROMOTE_KEY, promote.cloned()),
            (FEATURE_BRANCH_KEY, feature),
            (PATHS_KEY, self.paths.clone()),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?)))
        .collect()
    }

    /// The fields with hidden characters, and the number of these characters
    /// in each field. The fields keep the raw text, and the screen does not
    /// show such a character.
    pub fn hidden(&self) -> Vec<(FormField, usize)> {
        let count = |field: FormField| {
            let text = match field {
                FormField::Title => self.title.value().to_owned(),
                FormField::Type => self.issue_type().to_owned(),
                FormField::Assignee => self.assignee.value().to_owned(),
                FormField::Promote => self.promotes.get(self.promote).cloned()?,
                FormField::Feature => self.feature_branch.value().to_owned(),
                FormField::Paths => self.paths.clone()?,
                FormField::Labels => self.labels.value().to_owned(),
                field => self.text(field)?.value(),
            };
            let (_, count) = beadmux_core::reveal_hidden(&text);
            (count > 0).then_some((field, count))
        };
        FormField::ALL.into_iter().filter_map(count).collect()
    }

    /// The multi-line text field of `field`, if it has one.
    pub fn text(&self, field: FormField) -> Option<&TextArea> {
        match field {
            FormField::Description => Some(&self.description),
            FormField::Design => Some(&self.design),
            FormField::Acceptance => Some(&self.acceptance),
            FormField::Notes => Some(&self.notes),
            _ => None,
        }
    }

    /// The multi-line text field of `field`, if it has one. `Ctrl-g` opens
    /// these fields in the editor.
    fn text_mut(&mut self, field: FormField) -> Option<&mut TextArea> {
        match field {
            FormField::Description => Some(&mut self.description),
            FormField::Design => Some(&mut self.design),
            FormField::Acceptance => Some(&mut self.acceptance),
            FormField::Notes => Some(&mut self.notes),
            _ => None,
        }
    }

    /// The one-line text field of `field`, if it has one.
    fn input_mut(&mut self, field: FormField) -> Option<&mut Input> {
        match field {
            FormField::Title => Some(&mut self.title),
            FormField::Assignee => Some(&mut self.assignee),
            FormField::Feature => Some(&mut self.feature_branch),
            FormField::Labels => Some(&mut self.labels),
            _ => None,
        }
    }

    /// `Ctrl-g`: the command that opens the active multi-line field in the
    /// editor. In another field, `None`.
    fn editor_cmd(&mut self) -> Option<Cmd> {
        let field = self.field;
        let text = self.text(field)?.value();
        let bead = self
            .target
            .as_ref()
            .map_or_else(|| NEW_BEAD_LABEL.to_owned(), |t| t.id.to_string());
        Some(Cmd::OpenEditor {
            target: EditorTarget::Form(field),
            label: format!("{bead}-{}", field.label().to_lowercase()),
            text,
        })
    }

    /// Replaces the text of a multi-line field with the text of the editor,
    /// without the spaces and the line breaks at the end. Returns true when
    /// the text changed.
    pub(super) fn set_text(&mut self, field: FormField, text: &str) -> bool {
        let text = text.trim_end();
        let Some(area) = self.text_mut(field) else {
            return false;
        };
        let changed = area.value().trim_end() != text;
        *area = TextArea::new(text);
        changed
    }

    /// Inserts pasted text into the active text field. In a one-line field,
    /// a control character, for example a line break, becomes a space.
    pub(super) fn paste(&mut self, text: &str) {
        let field = self.field;
        if let Some(area) = self.text_mut(field) {
            area.insert_str(text);
        } else if let Some(input) = self.input_mut(field) {
            for c in text.chars() {
                let c = if c.is_control() { ' ' } else { c };
                input.handle(InputRequest::InsertChar(c));
            }
        }
    }

    /// Starts a new line in the active multi-line field.
    fn newline(&mut self) {
        let field = self.field;
        if let Some(area) = self.text_mut(field) {
            area.newline();
        }
    }

    /// `↑` or `↓`: moves the cursor one line in a multi-line field. With
    /// `paragraph` (`Alt-↑` or `Alt-↓`), moves the cursor to the start or the
    /// end of a paragraph. When the cursor cannot move, and in the other
    /// fields, selects the previous or the next field.
    fn arrow(&mut self, down: bool, paragraph: bool) {
        let field = self.field;
        let moved = self
            .text_mut(field)
            .is_some_and(|area| match (down, paragraph) {
                (false, false) => area.up(),
                (true, false) => area.down(),
                (false, true) => area.paragraph_up(),
                (true, true) => area.paragraph_down(),
            });
        if !moved {
            self.step(down);
        }
    }

    /// Applies a key that does not move between the fields.
    fn edit(&mut self, key: KeyEvent) {
        let field = self.field;
        if let Some(area) = self.text_mut(field) {
            area.handle(key);
            return;
        }
        if let Some(input) = self.input_mut(field) {
            textarea::edit(input, key);
            return;
        }
        let left = matches!(key.code, KeyCode::Left | KeyCode::Char('h'));
        let right = matches!(key.code, KeyCode::Right | KeyCode::Char('l' | ' '));
        match field {
            FormField::Type => {
                let count = self.types.len();
                if left {
                    self.kind = (self.kind + count - 1) % count;
                } else if right {
                    self.kind = (self.kind + 1) % count;
                } else if let KeyCode::Char(c) = key.code
                    && let Some(index) = BEAD_TYPES.iter().position(|(_, k)| *k == c)
                {
                    self.kind = index;
                }
            }
            FormField::Status => {
                let count = self.statuses.len();
                if left {
                    self.status = (self.status + count - 1) % count;
                } else if right {
                    self.status = (self.status + 1) % count;
                } else if let KeyCode::Char(c) = key.code
                    && let Some((status, _)) = STATUS_CHOICES.iter().find(|(_, k)| *k == c)
                {
                    self.select_status(*status);
                }
            }
            FormField::Priority => {
                if left {
                    self.priority = self.priority.saturating_sub(1);
                } else if right {
                    self.priority = (self.priority + 1).min(NewBead::MAX_PRIORITY);
                } else if let KeyCode::Char(c) = key.code
                    && let Some(digit) = c.to_digit(10)
                    && let Ok(priority) = u8::try_from(digit)
                    && priority <= NewBead::MAX_PRIORITY
                {
                    self.priority = priority;
                }
            }
            FormField::Promote if left || right => {
                let count = self.promotes.len();
                let step = if right { 1 } else { count - 1 };
                self.promote = (self.promote + step) % count;
            }
            FormField::Parent if left || right => self.step_parent(right),
            _ => {}
        }
    }

    /// Selects the next or the previous parent. No parent comes before the
    /// first choice and after the last choice.
    fn step_parent(&mut self, forward: bool) {
        let count = self.parents.len();
        self.parent = match (self.parent, forward) {
            (None, true) => (count > 0).then_some(0),
            (None, false) => count.checked_sub(1),
            (Some(i), true) => (i + 1 < count).then_some(i + 1),
            (Some(i), false) => i.checked_sub(1),
        };
    }
}

/// The keys that start a new line in a multi-line field: `Ctrl-j`,
/// `Shift-Enter` and `Alt-Enter`. Some terminals send `Alt-Enter` for
/// `Shift-Enter`.
pub fn is_newline(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('j') => key.modifiers == KeyModifiers::CONTROL,
        KeyCode::Enter => key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT),
        _ => false,
    }
}

/// The labels that the most beads use, at most `limit`. The order is the
/// number of beads, from high to low, then the name.
fn top_labels<'a>(beads: impl IntoIterator<Item = &'a Bead>, limit: usize) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for bead in beads {
        let labels: BTreeSet<&str> = bead
            .labels
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        for label in labels {
            *counts.entry(label).or_default() += 1;
        }
    }
    let mut counts: Vec<(&str, usize)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    counts
        .into_iter()
        .take(limit)
        .map(|(label, _)| label.to_owned())
        .collect()
}

/// The changes from the values of `target` to `after` and `status`.
fn edit_between(target: &EditTarget, after: &NewBead, status: BeadStatus) -> BeadEdit {
    fn changed<T: PartialEq + Clone>(before: &T, after: &T) -> Option<T> {
        (before != after).then(|| after.clone())
    }
    let before = &target.before;
    BeadEdit {
        title: changed(&before.title, &after.title),
        issue_type: changed(&before.issue_type, &after.issue_type),
        status: changed(&target.status, &status),
        priority: changed(&before.priority, &after.priority),
        parent: changed(&before.parent, &after.parent),
        description: changed(&before.description, &after.description),
        design: changed(&before.design, &after.design),
        acceptance_criteria: changed(&before.acceptance_criteria, &after.acceptance_criteria),
        notes: changed(&before.notes, &after.notes),
        assignee: changed(&before.assignee, &after.assignee),
        labels: changed(&before.labels, &after.labels),
        metadata: before
            .metadata
            .keys()
            .chain(after.metadata.keys())
            .filter(|key| before.metadata.get(*key) != after.metadata.get(*key))
            .map(|key| (key.clone(), after.metadata.get(key).cloned()))
            .collect(),
    }
}

/// The values with the changes of `edit`. [`NewBead`] has no status: the
/// caller selects the status of `edit`.
fn with_edit(values: NewBead, edit: BeadEdit) -> NewBead {
    let mut metadata = values.metadata;
    for (key, value) in edit.metadata {
        match value {
            Some(value) => metadata.insert(key, value),
            None => metadata.remove(&key),
        };
    }
    NewBead {
        title: edit.title.unwrap_or(values.title),
        issue_type: edit.issue_type.unwrap_or(values.issue_type),
        priority: edit.priority.unwrap_or(values.priority),
        parent: edit.parent.unwrap_or(values.parent),
        description: edit.description.unwrap_or(values.description),
        design: edit.design.unwrap_or(values.design),
        acceptance_criteria: edit
            .acceptance_criteria
            .unwrap_or(values.acceptance_criteria),
        notes: edit.notes.unwrap_or(values.notes),
        assignee: edit.assignee.unwrap_or(values.assignee),
        labels: edit.labels.unwrap_or(values.labels),
        metadata,
    }
}

impl App {
    /// `+`: opens the form for a new bead. After a failed create, the form
    /// shows the values of that create again.
    pub(super) fn open_new_bead(&mut self) {
        let (parents, parent) = self.parent_choices();
        let mut form = BeadForm::new(parents, parent, self.top_labels(), &self.project.promote);
        if let Some(draft) = self.draft.take() {
            self.fill_form(&mut form, draft);
        }
        self.overlay = Some(Overlay::BeadForm(Box::new(form)));
    }

    /// `e`: opens the form with the values of the selected bead. After a
    /// failed change of the same bead, the form shows the values of that
    /// change again.
    pub(super) fn open_edit_bead(&mut self) {
        let Some(bead) = self.selected_bead() else {
            return;
        };
        let id = bead.id.clone();
        let status = bead.status;
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        let current = NewBead {
            title: bead.title.clone(),
            issue_type: bead.issue_type.clone(),
            priority: bead.priority,
            parent: bead.parent_id().cloned(),
            description: text(&bead.description),
            design: text(&bead.design),
            acceptance_criteria: text(&bead.acceptance_criteria),
            notes: text(&bead.notes),
            assignee: text(&bead.assignee),
            labels: bead.labels.clone(),
            metadata: bead.metadata.clone(),
        };
        let mut form = BeadForm::new(
            self.ancestor_choices(&id),
            None,
            self.top_labels(),
            &self.project.promote,
        );
        self.fill_form(&mut form, current);
        form.select_status(status);
        let before = form.values();
        if let Some((_, edit)) = self.edit_draft.take_if(|(draft, _)| *draft == id) {
            if let Some(status) = edit.status {
                form.select_status(status);
            }
            self.fill_form(&mut form, with_edit(before.clone(), edit));
        }
        form.target = Some(EditTarget { id, before, status });
        self.overlay = Some(Overlay::BeadForm(Box::new(form)));
    }

    /// Puts the values in the form. A type or a parent that the form does
    /// not offer becomes one more choice.
    fn fill_form(&self, form: &mut BeadForm, values: NewBead) {
        form.title = Input::new(values.title);
        form.description = TextArea::new(&values.description);
        form.design = TextArea::new(&values.design);
        form.acceptance = TextArea::new(&values.acceptance_criteria);
        form.notes = TextArea::new(&values.notes);
        form.assignee = Input::new(values.assignee);
        form.labels = Input::new(values.labels.join(LABEL_SEPARATOR));
        form.kind = match form.types.iter().position(|t| *t == values.issue_type) {
            Some(index) => index,
            None => {
                form.types.push(values.issue_type);
                form.types.len() - 1
            }
        };
        let value = |key: &str| values.metadata.get(key).filter(|v| !v.is_empty());
        form.promote = value(PROMOTE_KEY).map_or(0, |value| {
            let index = form.promotes.iter().position(|p| p == value);
            index.unwrap_or_else(|| {
                form.promotes.push(value.clone());
                form.promotes.len() - 1
            })
        });
        form.feature_branch = Input::new(value(FEATURE_BRANCH_KEY).cloned().unwrap_or_default());
        form.paths = values.metadata.get(PATHS_KEY).cloned();
        form.priority = values.priority.min(NewBead::MAX_PRIORITY);
        form.parent = values.parent.map(|id| {
            form.parents
                .iter()
                .position(|c| c.id == id)
                .unwrap_or_else(|| {
                    let bead = self.tree.as_ref().and_then(|t| t.bead(&id));
                    form.parents.push(bead.map_or_else(
                        || ParentChoice {
                            id: id.clone(),
                            title: String::new(),
                        },
                        ParentChoice::of,
                    ));
                    form.parents.len() - 1
                })
        });
    }

    /// The top labels of the loaded beads, for the form.
    fn top_labels(&self) -> Vec<String> {
        self.tree
            .as_ref()
            .map(|tree| top_labels(tree.beads(), TOP_LABELS))
            .unwrap_or_default()
    }

    /// The parent choices to change a bead: the parent of the bead, the
    /// parent of the parent, and so on to the root. A bead below the bead
    /// cannot be the parent, because `bd` refuses a cycle.
    fn ancestor_choices(&self, id: &BeadId) -> Vec<ParentChoice> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut choices: Vec<ParentChoice> = Vec::new();
        let mut next = tree.bead(id).and_then(Bead::parent_id);
        while let Some(parent) = next.and_then(|p| tree.bead(p)) {
            if parent.id == *id || choices.iter().any(|c| c.id == parent.id) {
                break;
            }
            choices.push(ParentChoice::of(parent));
            next = parent.parent_id();
        }
        choices
    }

    /// The parent choices for the selected bead, and the default choice.
    ///
    /// The choices are the parent of the selected bead and the selected bead.
    /// The default is the selected bead when it is an epic, else the parent
    /// of the selected bead: the new bead goes next to the selected bead.
    fn parent_choices(&self) -> (Vec<ParentChoice>, Option<usize>) {
        let Some(tree) = &self.tree else {
            return (Vec::new(), None);
        };
        let Some(bead) = self.selected_bead() else {
            return (Vec::new(), None);
        };
        let mut choices = Vec::new();
        if let Some(parent) = bead.parent.as_ref().and_then(|id| tree.bead(id)) {
            choices.push(ParentChoice::of(parent));
        }
        choices.push(ParentChoice::of(bead));
        let default = if bead.issue_type == "epic" {
            Some(choices.len() - 1)
        } else if choices.len() > 1 {
            Some(0)
        } else {
            None
        };
        (choices, default)
    }

    pub(super) fn on_form_key(
        &mut self,
        mut form: Box<BeadForm>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match key.code {
            KeyCode::Esc => return None,
            _ if is_editor_key(key) => cmds.extend(form.editor_cmd()),
            _ if form.field.is_text() && is_newline(key) => form.newline(),
            KeyCode::Enter => {
                let values = form.values();
                if values.title.is_empty() {
                    form.field = FormField::Title;
                    let text = match form.target {
                        Some(_) => "Type a title for the bead.",
                        None => "Type a title for the new bead.",
                    };
                    self.flash(Level::Info, text);
                } else if let Some(error) = self.feature_branch_error(&form, &values) {
                    form.field = FormField::Feature;
                    self.flash(Level::Warn, error);
                } else {
                    let status = form.status_choice();
                    self.submit(form.target, values, status, cmds);
                    return None;
                }
            }
            KeyCode::Tab => form.step(true),
            KeyCode::BackTab => form.step(false),
            KeyCode::Down | KeyCode::Up => {
                let paragraph = key.modifiers == KeyModifiers::ALT;
                form.arrow(key.code == KeyCode::Down, paragraph);
            }
            KeyCode::Right | KeyCode::Char(' ' | 'l') if form.field == FormField::Paths => {
                cmds.push(Cmd::LoadFolders);
                return Some(Overlay::Folders(Box::new(FolderPicker::new(form))));
            }
            _ => form.edit(key),
        }
        Some(Overlay::BeadForm(form))
    }

    /// Why the feature branch of `values` is not valid. A value that the bead
    /// had before does not stop the other changes.
    fn feature_branch_error(&self, form: &BeadForm, values: &NewBead) -> Option<String> {
        let branch = values.metadata.get(FEATURE_BRANCH_KEY)?;
        let before = form.target.as_ref().map(|target| &target.before);
        if before.and_then(|b| b.metadata.get(FEATURE_BRANCH_KEY)) == Some(branch) {
            return None;
        }
        self.project.promote.check_feature_branch(branch).err()
    }

    /// Creates the bead, or changes the bead of `target`. A new bead has no
    /// `status`. A change with no new value sends nothing.
    fn submit(
        &mut self,
        target: Option<EditTarget>,
        values: NewBead,
        status: BeadStatus,
        cmds: &mut Vec<Cmd>,
    ) {
        let Some(target) = target else {
            let text = format!("Creating the bead \"{}\"…", values.title);
            self.flash(Level::Info, text);
            cmds.push(Cmd::CreateBead(values));
            return;
        };
        let edit = edit_between(&target, &values, status);
        let id = target.id;
        if edit.is_empty() {
            self.flash(Level::Info, format!("No change to {id}."));
        } else {
            self.bead_action(
                BeadAction::Edit {
                    bead: id,
                    edit: Box::new(edit),
                },
                cmds,
            );
        }
    }

    /// After a success, reloads the beads and selects the new bead when it
    /// is in the tree. After a failure, shows the error and keeps the values
    /// for the next `+`.
    pub(super) fn on_bead_created(
        &mut self,
        bead: NewBead,
        result: Result<BeadId, String>,
        cmds: &mut Vec<Cmd>,
    ) {
        match result {
            Ok(id) => {
                self.used_create(&bead);
                if let Some(entry) = bead.parent.as_ref().and_then(|p| self.details.get_mut(p)) {
                    entry.key = None;
                }
                self.flash(Level::Info, format!("Created {id}."));
                self.created = Some(id);
                cmds.push(Cmd::ReloadBeads);
            }
            Err(error) => {
                self.draft = Some(bead);
                let body = format!("{error}\n\nPress + to open the form again with your values.");
                self.report_error("Cannot create the bead".to_owned(), body);
            }
        }
    }

    /// Selects the new bead when the tree has it. The live focus keeps the
    /// selection.
    pub(super) fn select_created(&mut self) {
        let Some(tree) = &self.tree else {
            return;
        };
        let Some(id) = self.created.take_if(|id| tree.bead(id).is_some()) else {
            return;
        };
        if self.focus.is_some() || self.tree_state.reveal(tree, &id) {
            return;
        }
        self.flash(Level::Info, format!("Created {id}. The filter hides it."));
    }
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;

    use super::{TOP_LABELS, top_labels};

    #[test]
    fn top_labels_sort_by_the_count_then_by_the_name() {
        let labeled = |id: &str, labels: &[&str]| {
            let mut b = bead(id, id);
            b.labels = labels.iter().map(|l| (*l).to_owned()).collect();
            b
        };
        let beads = [
            labeled("x-a", &["ui", "auth", "api"]),
            labeled("x-b", &["ui", "auth"]),
            // A label that a bead has two times counts one time.
            labeled("x-c", &["cli", "cli", " "]),
            labeled("x-d", &["docs", "api", "ui"]),
            labeled("x-e", &[]),
        ];
        assert_eq!(top_labels(&beads, 20), ["ui", "api", "auth", "cli", "docs"]);
        assert_eq!(top_labels(&beads, 2), ["ui", "api"]);
        assert!(top_labels(&beads[4..], 20).is_empty(), "no labels");
        let many: Vec<_> = (0..25)
            .map(|i| labeled(&format!("y-{i}"), &[&format!("l{i:02}")]))
            .collect();
        let top = top_labels(&many, TOP_LABELS);
        assert_eq!(top.len(), 20);
        assert_eq!((top[0].as_str(), top[19].as_str()), ("l00", "l19"));
    }
}
