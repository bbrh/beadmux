//! The expected paths of a bead (ARCHITECTURE 8.26, 9.6): the folder picker of
//! the bead form, and the window of an agent session (`p`) where the operator
//! accepts the changes outside its paths.

use std::collections::BTreeSet;

use beadmux_core::expected::{self, PathState, SessionPaths, covers};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent};

use super::{App, BeadForm, Cmd, JUMP_ROWS, Level, Overlay};
use crate::tui::fields::scroll_key;

/// The changes of one step of the page keys.
const PAGE: usize = 10;

/// The checkbox of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The folder is selected.
    On,
    /// A folder above it is selected, so the folder is permitted too.
    Above,
    /// A folder below it is selected.
    Below,
    Off,
}

/// A visible row of the folder picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow<'a> {
    /// The path from the top directory of the repository.
    pub path: &'a str,
    pub check: Check,
    /// The picker shows the folders below it. `None`: there are none.
    pub open: Option<bool>,
}

/// The folder picker: a folder tree with checkboxes. It keeps the bead form,
/// and `Enter` gives the selected folders to it.
#[derive(Debug, Clone)]
pub struct FolderPicker {
    form: Box<BeadForm>,
    /// Why the present value of the bead or the list of the folders is not
    /// available.
    pub note: Option<String>,
    /// `bdm` reads the folders of the repository.
    pub loading: bool,
    /// Each folder, a parent before its children. A selected path that the
    /// repository does not have is in it too.
    folders: Vec<String>,
    /// The folders that show their children.
    open: BTreeSet<String>,
    selected: BTreeSet<String>,
    /// The index of the cursor in the visible rows.
    pub cursor: usize,
}

impl FolderPicker {
    /// The picker with the paths of `form`, before the folders come.
    pub(super) fn new(form: Box<BeadForm>) -> Self {
        let (selected, note) = match form.paths.as_deref().map(expected::parse) {
            Some(Ok(paths)) => (paths.into_iter().collect(), None),
            Some(Err(error)) => (BTreeSet::new(), Some(error)),
            None => (BTreeSet::new(), None),
        };
        let mut picker = Self {
            form,
            note,
            loading: true,
            folders: Vec::new(),
            open: BTreeSet::new(),
            selected,
            cursor: 0,
        };
        picker.set_folders(Vec::new());
        picker
    }

    /// Sets the folders of the repository, and opens the folders above each
    /// selected path.
    fn set_folders(&mut self, mut folders: Vec<String>) {
        for path in &self.selected {
            for (at, _) in path.match_indices('/') {
                folders.push(path[..at].to_owned());
                self.open.insert(path[..at].to_owned());
            }
            folders.push(path.clone());
        }
        // By the parts of the path: `a/b` comes before `a-b`.
        folders.sort_by(|a, b| a.split('/').cmp(b.split('/')));
        folders.dedup();
        self.folders = folders;
    }

    /// The rows that the operator sees.
    pub fn rows(&self) -> Vec<FolderRow<'_>> {
        let mut rows = Vec::new();
        // The closed folder that hides the next folders.
        let mut closed: Option<&str> = None;
        for (index, path) in self.folders.iter().enumerate() {
            if closed.is_some_and(|folder| covers(folder, path)) {
                continue;
            }
            let next = self.folders.get(index + 1);
            let has_children = next.is_some_and(|next| covers(path, next));
            let open = self.open.contains(path);
            closed = (has_children && !open).then_some(path);
            rows.push(FolderRow {
                path,
                check: self.check(path),
                open: has_children.then_some(open),
            });
        }
        rows
    }

    fn check(&self, path: &str) -> Check {
        if self.selected.contains(path) {
            Check::On
        } else if self.selected.iter().any(|above| covers(above, path)) {
            Check::Above
        } else if self.selected.iter().any(|below| covers(path, below)) {
            Check::Below
        } else {
            Check::Off
        }
    }

    /// The folder of the cursor, and if it shows its children.
    fn current(&self) -> Option<(String, Option<bool>)> {
        let rows = self.rows();
        let row = rows.get(self.cursor)?;
        Some((row.path.to_owned(), row.open))
    }

    fn move_by(&mut self, rows: isize) {
        let last = self.rows().len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(rows).min(last);
    }

    /// `←`: closes the folder, else goes to its parent.
    fn close(&mut self) {
        let Some((path, open)) = self.current() else {
            return;
        };
        if open == Some(true) {
            self.open.remove(&path);
        } else if let Some((parent, _)) = path.rsplit_once('/') {
            let index = self.rows().iter().position(|row| row.path == parent);
            self.cursor = index.unwrap_or(self.cursor);
        }
    }

    /// `space`: selects the folder, or removes it. A selected folder permits
    /// all below it, so the folders below it lose their own selection. False:
    /// a folder above it is selected, and nothing changes.
    fn toggle(&mut self) -> bool {
        let Some((path, _)) = self.current() else {
            return true;
        };
        match self.check(&path) {
            Check::On => {
                self.selected.remove(&path);
            }
            Check::Above => return false,
            Check::Below | Check::Off => {
                self.selected.retain(|below| !covers(&path, below));
                self.selected.insert(path);
            }
        }
        true
    }

    /// `Enter`: the bead form with the selected folders. Without a selected
    /// folder, the bead has no value of its own.
    fn done(mut self: Box<Self>) -> Result<Box<BeadForm>, (Box<Self>, String)> {
        let paths: Vec<String> = self.selected.iter().cloned().collect();
        self.form.paths = if paths.is_empty() {
            None
        } else {
            match expected::to_value(&paths) {
                Ok(value) => Some(value),
                Err(error) => return Err((self, error)),
            }
        };
        Ok(self.form)
    }
}

/// The window of the expected paths of an agent session (`p`). It keeps the
/// changes that it shows, so `y` never accepts a change that came later.
#[derive(Debug, Clone)]
pub struct PathsWindow {
    /// The session name.
    pub name: String,
    pub paths: SessionPaths,
    pub state: PathState,
    /// The first visible change.
    pub scroll: usize,
}

impl PathsWindow {
    /// The changes outside the paths that the operator did not accept.
    pub fn outside(&self) -> &[String] {
        match &self.state {
            PathState::Outside(paths) => paths,
            PathState::NotSet | PathState::Inside | PathState::Unknown => &[],
        }
    }
}

impl App {
    /// The folders for the open folder picker.
    pub(super) fn on_folders(&mut self, result: Result<Vec<String>, String>) {
        let Some(Overlay::Folders(picker)) = &mut self.overlay else {
            return;
        };
        picker.loading = false;
        match result {
            Ok(folders) => picker.set_folders(folders),
            Err(error) => picker.note = Some(format!("cannot read the folders: {error}")),
        }
    }

    pub(super) fn on_folders_key(
        &mut self,
        mut picker: Box<FolderPicker>,
        key: KeyEvent,
    ) -> Option<Overlay> {
        match key.code {
            KeyCode::Esc => return Some(Overlay::BeadForm(picker.form)),
            KeyCode::Enter => match picker.done() {
                Ok(form) => return Some(Overlay::BeadForm(form)),
                Err((back, error)) => {
                    self.flash(Level::Warn, error);
                    picker = back;
                }
            },
            KeyCode::Down | KeyCode::Char('j') => picker.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => picker.move_by(-1),
            KeyCode::PageDown | KeyCode::Char('J') => picker.move_by(JUMP_ROWS),
            KeyCode::PageUp | KeyCode::Char('K') => picker.move_by(-JUMP_ROWS),
            KeyCode::Left | KeyCode::Char('h') => picker.close(),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some((path, Some(false))) = picker.current() {
                    picker.open.insert(path);
                }
            }
            KeyCode::Char(' ') => {
                if !picker.toggle() {
                    self.flash(Level::Info, "A folder above it is selected.");
                }
            }
            _ => {}
        }
        Some(Overlay::Folders(picker))
    }

    /// `p`: opens the window of the expected paths of the selected session.
    pub(super) fn open_paths(&mut self) {
        let Some(view) = self.selected_session() else {
            self.flash(Level::Info, "Select an agent to see its expected paths.");
            return;
        };
        let Some(paths) = view.session.paths.clone() else {
            self.flash(Level::Info, "The agent has no expected paths.");
            return;
        };
        self.overlay = Some(Overlay::Paths(PathsWindow {
            name: view.session.name.clone(),
            state: view.path_state(),
            paths,
            scroll: 0,
        }));
        self.used(Feature::PathsShow);
    }

    pub(super) fn on_paths_key(
        &mut self,
        mut window: PathsWindow,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let last = window.outside().len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'n' | 'p') => return None,
            // `Enter` does not accept: the acceptance ends a hold.
            KeyCode::Char('y') if !window.outside().is_empty() => {
                cmds.push(Cmd::AcceptPaths {
                    paths: window.outside().to_vec(),
                    name: window.name,
                });
                return None;
            }
            code => {
                if let Some(scroll) = scroll_key(code, window.scroll, PAGE, last) {
                    window.scroll = scroll;
                }
            }
        }
        Some(Overlay::Paths(window))
    }
}
