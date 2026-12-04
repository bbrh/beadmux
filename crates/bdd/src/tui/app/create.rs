//! The form for a new bead (`+`) and the result of `bd create`.

use bdd_beads::{Bead, BeadId, NewBead};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tui_input::backend::crossterm::EventHandler;
use tui_input::{Input, InputRequest};

use super::{App, Cmd, Level, Overlay};
use crate::tui::textarea::TextArea;

/// The types that the form offers, with their keys.
pub const BEAD_TYPES: [(&str, char); 5] = [
    ("task", 't'),
    ("bug", 'b'),
    ("feature", 'f'),
    ("epic", 'e'),
    ("chore", 'c'),
];

/// The priority of a new form.
const DEFAULT_PRIORITY: u8 = 2;

/// A field of the form, in the order of the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormField {
    Title,
    Type,
    Priority,
    Parent,
    Description,
}

impl FormField {
    pub const ALL: [Self; 5] = [
        Self::Title,
        Self::Type,
        Self::Priority,
        Self::Parent,
        Self::Description,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Type => "Type",
            Self::Priority => "Priority",
            Self::Parent => "Parent",
            Self::Description => "Description",
        }
    }

    /// The next field, or the previous field. The order wraps around.
    fn step(self, forward: bool) -> Self {
        let count = Self::ALL.len();
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        let next = if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        };
        Self::ALL[next]
    }
}

/// A bead that can be the parent of the new bead.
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

/// The state of the form for a new bead.
#[derive(Debug, Clone)]
pub struct NewBeadForm {
    pub field: FormField,
    pub title: Input,
    /// The index of the type in [`BEAD_TYPES`].
    pub kind: usize,
    pub priority: u8,
    /// The beads that can be the parent.
    pub parents: Vec<ParentChoice>,
    /// The index of the parent in `parents`. `None`: no parent.
    pub parent: Option<usize>,
    pub description: TextArea,
}

impl NewBeadForm {
    /// The type of the new bead.
    pub fn issue_type(&self) -> &'static str {
        BEAD_TYPES.get(self.kind).map_or("task", |(name, _)| name)
    }

    /// The parent of the new bead.
    pub fn parent_choice(&self) -> Option<&ParentChoice> {
        self.parents.get(self.parent?)
    }

    /// The new bead, or `None` when the title is blank.
    fn new_bead(&self) -> Option<NewBead> {
        let title = self.title.value().trim();
        (!title.is_empty()).then(|| NewBead {
            title: title.to_owned(),
            issue_type: self.issue_type().to_owned(),
            priority: self.priority,
            parent: self.parent_choice().map(|c| c.id.clone()),
            description: self.description.value().trim().to_owned(),
        })
    }

    /// Inserts pasted text into the active text field. In the title, a
    /// control character, for example a line break, becomes a space.
    pub(super) fn paste(&mut self, text: &str) {
        match self.field {
            FormField::Title => {
                for c in text.chars() {
                    let c = if c.is_control() { ' ' } else { c };
                    self.title.handle(InputRequest::InsertChar(c));
                }
            }
            FormField::Description => self.description.insert_str(text),
            _ => {}
        }
    }

    /// `↑` or `↓`: moves the cursor one line in the description. On the
    /// first or the last line, and in the other fields, selects the
    /// previous or the next field.
    fn arrow(&mut self, down: bool) {
        let moved = self.field == FormField::Description
            && if down {
                self.description.down()
            } else {
                self.description.up()
            };
        if !moved {
            self.field = self.field.step(down);
        }
    }

    /// Applies a key that does not move between the fields.
    fn edit(&mut self, key: KeyEvent) {
        let left = matches!(key.code, KeyCode::Left | KeyCode::Char('h'));
        let right = matches!(key.code, KeyCode::Right | KeyCode::Char('l' | ' '));
        match self.field {
            FormField::Title => {
                self.title.handle_event(&Event::Key(key));
            }
            FormField::Description => self.description.handle(key),
            FormField::Type => {
                let count = BEAD_TYPES.len();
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
            FormField::Parent if left || right => self.step_parent(right),
            FormField::Parent => {}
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

/// The keys that start a new line in the description: `Ctrl-j`,
/// `Shift-Enter` and `Alt-Enter`. Some terminals send `Alt-Enter` for
/// `Shift-Enter`.
fn is_newline(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('j') => key.modifiers == KeyModifiers::CONTROL,
        KeyCode::Enter => key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT),
        _ => false,
    }
}

impl App {
    /// `+`: opens the form for a new bead. After a failed create, the form
    /// shows the values of that create again.
    pub(super) fn open_new_bead(&mut self) {
        let (mut parents, mut parent) = self.parent_choices();
        let mut form = NewBeadForm {
            field: FormField::Title,
            title: Input::default(),
            kind: 0,
            priority: DEFAULT_PRIORITY,
            parents: Vec::new(),
            parent: None,
            description: TextArea::default(),
        };
        if let Some(draft) = self.draft.take() {
            form.title = Input::new(draft.title);
            form.description = TextArea::new(&draft.description);
            form.kind = BEAD_TYPES
                .iter()
                .position(|(name, _)| *name == draft.issue_type)
                .unwrap_or(0);
            form.priority = draft.priority.min(NewBead::MAX_PRIORITY);
            parent = None;
            if let Some(id) = draft.parent {
                if !parents.iter().any(|c| c.id == id) {
                    let bead = self.tree.as_ref().and_then(|t| t.bead(&id));
                    parents.push(bead.map_or_else(
                        || ParentChoice {
                            id: id.clone(),
                            title: String::new(),
                        },
                        ParentChoice::of,
                    ));
                }
                parent = parents.iter().position(|c| c.id == id);
            }
        }
        form.parents = parents;
        form.parent = parent;
        self.overlay = Some(Overlay::NewBead(form));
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

    pub(super) fn on_new_bead_key(
        &mut self,
        mut form: NewBeadForm,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match key.code {
            KeyCode::Esc => return None,
            _ if form.field == FormField::Description && is_newline(key) => {
                form.description.newline();
            }
            KeyCode::Enter => {
                if let Some(bead) = form.new_bead() {
                    self.flash(
                        Level::Info,
                        format!("Creating the bead \"{}\"…", bead.title),
                    );
                    cmds.push(Cmd::CreateBead(bead));
                    return None;
                }
                form.field = FormField::Title;
                self.flash(Level::Info, "Type a title for the new bead.");
            }
            KeyCode::Tab => form.field = form.field.step(true),
            KeyCode::BackTab => form.field = form.field.step(false),
            KeyCode::Down | KeyCode::Up => form.arrow(key.code == KeyCode::Down),
            _ => form.edit(key),
        }
        Some(Overlay::NewBead(form))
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
