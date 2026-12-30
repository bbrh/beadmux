//! The diff of a pull request or of a session branch (ARCHITECTURE 8.19):
//! the cache of the diffs, the loads and the diff view of the right panel.

use std::sync::Arc;

use beadmux_core::WorktreeState;
use beadmux_core::config::PanelView;
use beadmux_core::diff::{DiffSource, FileDiff};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

use super::{App, Cmd, Level, Panel, PrItem};
use crate::tui::diff::DiffDoc;

/// The owner of a diff.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DiffTarget {
    /// An open pull request, by its number.
    Pr(u64),
    /// The branch of an agent session with a worktree, by the session name.
    Branch(String),
}

/// The output of the filter for each file of a diff. `None` for a file
/// that the filter did not color: the view shows it in plain colors.
pub type RenderedFiles = Vec<Option<Vec<Line<'static>>>>;

/// The output of the filter for a panel width.
#[derive(Debug, Clone)]
struct Rendered {
    width: u16,
    files: RenderedFiles,
}

/// The cached diff of one target, for one head commit.
#[derive(Debug, Clone, Default)]
pub struct DiffEntry {
    /// The head commit of the diff.
    head: String,
    pub loading: bool,
    /// The files of the diff, or the error text.
    pub data: Option<Result<Arc<Vec<FileDiff>>, String>>,
    rendered: Option<Rendered>,
    /// The width of the filter run that did not end.
    rendering: Option<u16>,
}

/// The diff view of the right panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffView {
    pub target: DiffTarget,
    /// The first visible line. [`App::diff_scroll`] gives the value in the
    /// limits of the diff.
    scroll: usize,
}

/// What the diff view shows.
#[derive(Debug)]
pub enum DiffStatus<'a> {
    /// The head commit of the session branch is not known.
    NoHead,
    Loading,
    Failed(&'a str),
    Ready(DiffDoc<'a>),
}

impl App {
    /// The diff target of the selected row: an open pull request, else the
    /// branch of the selected agent session with a worktree.
    pub fn diff_target(&self) -> Option<DiffTarget> {
        match self.selected_pr() {
            Some(PrItem::Open(pr)) => return Some(DiffTarget::Pr(pr.number)),
            Some(PrItem::Gone(_)) => return None,
            None => {}
        }
        let view = self.selected_session()?;
        let tree = view.session.worktree.as_ref()?;
        (!tree.branch.is_empty() && view.session.review.is_none())
            .then(|| DiffTarget::Branch(view.session.name.clone()))
    }

    /// The head commit of a target and the source of its diff. `None` for
    /// a target that is gone, and for a session branch without a known head
    /// commit.
    fn diff_source(&self, target: &DiffTarget) -> Option<(String, DiffSource)> {
        match target {
            DiffTarget::Pr(number) => {
                let pr = self.prs.all().iter().find(|pr| pr.number == *number)?;
                let source = DiffSource::PullRequest { number: *number };
                Some((pr.head_oid.clone(), source))
            }
            DiffTarget::Branch(name) => {
                let view = self.sessions.iter().find(|s| s.session.name == *name)?;
                let tree = view.session.worktree.as_ref()?;
                let Some(WorktreeState::Known(counts)) = &view.worktree_state else {
                    return None;
                };
                let source = DiffSource::Branch {
                    worktree: tree.path.clone(),
                    base: counts.base.clone(),
                };
                Some((counts.head.clone()?, source))
            }
        }
    }

    /// The diff of a target for its current head commit, if the cache has
    /// it or loads it.
    pub fn diff_entry(&self, target: &DiffTarget) -> Option<&DiffEntry> {
        let (head, _) = self.diff_source(target)?;
        self.diffs.get(target).filter(|entry| entry.head == head)
    }

    /// The files of the diff of a target, if they are loaded.
    fn diff_doc_of(&self, target: &DiffTarget) -> Option<DiffDoc<'_>> {
        let entry = self.diff_entry(target)?;
        let Some(Ok(files)) = &entry.data else {
            return None;
        };
        let rendered = entry.rendered.as_ref().map(|r| r.files.as_slice());
        Some(DiffDoc::new(files, rendered))
    }

    /// What the open diff view shows.
    pub fn diff_status(&self) -> Option<DiffStatus<'_>> {
        let target = &self.diff_view.as_ref()?.target;
        if self.diff_source(target).is_none() {
            return Some(DiffStatus::NoHead);
        }
        let status = match self.diff_entry(target).and_then(|e| e.data.as_ref()) {
            None => DiffStatus::Loading,
            Some(Err(error)) => DiffStatus::Failed(error),
            Some(Ok(_)) => match self.diff_doc_of(target) {
                Some(doc) => DiffStatus::Ready(doc),
                None => DiffStatus::Loading,
            },
        };
        Some(status)
    }

    /// The width of the diff view in columns.
    fn diff_width(&self) -> u16 {
        self.areas().right_size().0.max(1)
    }

    /// The number of diff lines on the screen: the right panel without the
    /// title line of the view.
    fn diff_height(&self) -> usize {
        usize::from(self.areas().right_size().1.saturating_sub(1))
    }

    /// The largest scroll position: the last line is at the bottom of the
    /// panel, or the last file starts at the top.
    fn diff_max_scroll(&self) -> usize {
        let Some(DiffStatus::Ready(doc)) = self.diff_status() else {
            return 0;
        };
        let last_file = doc.starts().last().copied().unwrap_or(0);
        doc.total()
            .saturating_sub(self.diff_height())
            .max(last_file)
    }

    /// The first visible line of the diff view.
    pub fn diff_scroll(&self) -> usize {
        let scroll = self.diff_view.as_ref().map_or(0, |view| view.scroll);
        scroll.min(self.diff_max_scroll())
    }

    fn set_diff_scroll(&mut self, scroll: usize) {
        let scroll = scroll.min(self.diff_max_scroll());
        if let Some(view) = &mut self.diff_view {
            view.scroll = scroll;
        }
    }

    /// Scrolls the diff view by `delta` lines.
    pub(super) fn scroll_diff(&mut self, delta: isize) {
        self.set_diff_scroll(self.diff_scroll().saturating_add_signed(delta));
    }

    /// `]` and `[`: the next file, or the start of the file and then the
    /// previous file, goes to the top of the view.
    fn step_diff_file(&mut self, forward: bool) {
        let Some(DiffStatus::Ready(doc)) = self.diff_status() else {
            return;
        };
        let scroll = self.diff_scroll();
        let starts = doc.starts();
        let next = if forward {
            starts.iter().find(|start| **start > scroll)
        } else {
            starts.iter().rev().find(|start| **start < scroll)
        };
        if let Some(start) = next.copied() {
            let file = |scroll: usize| starts.partition_point(|start| *start <= scroll);
            let before = file(scroll);
            self.set_diff_scroll(start);
            if file(self.diff_scroll()) != before {
                self.used(Feature::DiffFile);
            }
        }
    }

    /// `d`: opens the diff view of the selected row, or closes it.
    pub(super) fn toggle_diff(&mut self) {
        if self.diff_view.take().is_some() {
            return;
        }
        let Some(target) = self.diff_target() else {
            let text = match self.selected_pr() {
                Some(_) => "A pull request that is not in the list has no diff.",
                None => "No diff: select a pull request, or an agent with a worktree.",
            };
            self.flash(Level::Info, text);
            return;
        };
        self.diff_view = Some(DiffView { target, scroll: 0 });
        self.used(Feature::DiffShow);
        self.selection = None;
        if self.one_panel() {
            self.panel = Panel::Right;
            self.narrow_toggled = false;
        }
    }

    /// A key while the diff view is open. Returns false for a key that the
    /// view does not use.
    pub(super) fn on_diff_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::SHIFT) && !matches!(key.code, KeyCode::Char(_)) {
            return false;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('d') => self.diff_view = None,
            KeyCode::Char('j') | KeyCode::Down => self.scroll_diff(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_diff(-1),
            KeyCode::Char('g') | KeyCode::Home => self.set_diff_scroll(0),
            KeyCode::Char('G') | KeyCode::End => self.set_diff_scroll(usize::MAX),
            KeyCode::Char(']') => self.step_diff_file(true),
            KeyCode::Char('[') => self.step_diff_file(false),
            _ => return false,
        }
        true
    }

    /// The pull request whose files the Details view shows.
    fn files_target(&self) -> Option<DiffTarget> {
        let Some(PrItem::Open(pr)) = self.selected_pr() else {
            return None;
        };
        (self.right_view() == PanelView::Details).then_some(DiffTarget::Pr(pr.number))
    }

    /// Closes the diff view when its row is not selected, when an agent has
    /// the live focus, and when the right panel is not on the screen: a
    /// hidden view never has the keys. Loads the diff that the right panel
    /// shows, when the cache does not have it for the head commit. Runs the
    /// filter for the open diff view when the cache does not have its
    /// output for the panel width. One filter run at a time for each diff.
    pub(super) fn sync_diff(&mut self, cmds: &mut Vec<Cmd>) {
        if let Some(view) = &self.diff_view
            && (self.focus.is_some()
                || !self.right_visible()
                || self.diff_target().as_ref() != Some(&view.target))
        {
            self.diff_view = None;
        }
        let open = self.diff_view.as_ref().map(|view| view.target.clone());
        let shown = open.is_some();
        let Some(target) = open.or_else(|| self.files_target()) else {
            return;
        };
        if !self.right_visible() {
            return;
        }
        let Some((head, source)) = self.diff_source(&target) else {
            return;
        };
        let filter = shown && !self.ui.diff_filter.is_empty() && !self.filter_missing;
        let width = self.diff_width();
        let entry = self.diffs.entry(target.clone()).or_default();
        if entry.head != head || (entry.data.is_none() && !entry.loading) {
            *entry = DiffEntry {
                head: head.clone(),
                loading: true,
                ..DiffEntry::default()
            };
            // The loader runs only the newest request.
            self.diffs.retain(|other, e| *other == target || !e.loading);
            cmds.push(Cmd::LoadDiff {
                target,
                head,
                source,
            });
            return;
        }
        let Some(Ok(files)) = &entry.data else {
            return;
        };
        let current = entry.rendered.as_ref().map(|r| r.width) == Some(width);
        if filter && !current && entry.rendering.is_none() && !files.is_empty() {
            entry.rendering = Some(width);
            cmds.push(Cmd::RenderDiff {
                target,
                head,
                width,
                files: Arc::clone(files),
            });
        }
    }

    /// The result of a load. A result for an old head commit has no entry.
    pub(super) fn on_diff_loaded(
        &mut self,
        target: &DiffTarget,
        head: &str,
        result: Result<Vec<FileDiff>, String>,
    ) {
        if let Some(entry) = self.diffs.get_mut(target).filter(|e| e.head == head) {
            entry.loading = false;
            entry.rendered = None;
            entry.data = Some(result.map(Arc::new));
        }
    }

    /// The result of a filter run. `Err` has the name of a filter that is
    /// not on the `PATH`: the view then uses plain colors, and no filter
    /// runs again.
    pub(super) fn on_diff_rendered(
        &mut self,
        target: &DiffTarget,
        head: &str,
        width: u16,
        result: Result<RenderedFiles, String>,
    ) {
        let entry = self.diffs.get_mut(target).filter(|e| e.head == head);
        match (result, entry) {
            (Ok(files), Some(entry)) => {
                entry.rendering = None;
                entry.rendered = Some(Rendered { width, files });
            }
            (Ok(_), None) => {}
            (Err(program), entry) => {
                if let Some(entry) = entry {
                    entry.rendering = None;
                }
                if !std::mem::replace(&mut self.filter_missing, true) {
                    let text = format!(
                        "{program} (ui.diff_filter) is not on the PATH. The diff view uses plain colors."
                    );
                    self.notice(Level::Info, text);
                }
            }
        }
    }

    /// Removes the diffs of the pull requests and the sessions that are
    /// gone.
    pub(super) fn prune_diffs(&mut self) {
        let gone: Vec<DiffTarget> = self
            .diffs
            .keys()
            .filter(|target| match target {
                DiffTarget::Pr(number) => !self.prs.all().iter().any(|pr| pr.number == *number),
                DiffTarget::Branch(name) => !self.sessions.iter().any(|s| s.session.name == *name),
            })
            .cloned()
            .collect();
        for target in gone {
            self.diffs.remove(&target);
        }
    }

    /// `R`: the diffs load again.
    pub(super) fn reload_diffs(&mut self) {
        self.diffs.clear();
    }
}
