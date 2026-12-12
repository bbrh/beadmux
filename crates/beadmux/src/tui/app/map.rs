//! The map of the beads (ARCHITECTURE 9.13): the row of the project
//! section, the layout requests, the cells in the right panel, the map
//! focus and the time mode.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use beadmux_beads::{Bead, BeadId, BeadStatus};
use beadmux_core::bead_map::{BeadMap, MapDoc};
use beadmux_core::map_time::{self, AtStep, BeadTimes, TimeStep};
use chrono::NaiveDate;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;

use super::{App, Cmd, Level, Panel, ProjectRow};
use crate::tui::map::{self, Direction, Grid};

/// The state of the map of the beads.
#[derive(Debug, Default)]
pub struct MapState {
    /// The last map.
    pub data: Option<Arc<BeadMap>>,
    /// A layout runs.
    loading: bool,
    /// The beads changed after the last layout request.
    stale: bool,
    /// The user asked for a new layout of all beads.
    fresh: bool,
    /// The hash of the texts of the last layout request.
    requested: Option<u64>,
    /// The arrow keys move the highlight on the map.
    pub focus: bool,
    /// The highlighted bead.
    cursor: Option<BeadId>,
    /// The cells of `data` for the size of the right panel.
    grid: Option<Grid>,
    /// The time mode of the map focus.
    time: Option<TimeMode>,
}

/// The time mode: the map shows the beads of one step of the history.
#[derive(Debug)]
struct TimeMode {
    /// The days with an event, the oldest first. Not empty.
    steps: Vec<TimeStep>,
    /// The step of the time cursor.
    at: usize,
    /// The beads changed after `steps` was made.
    stale: bool,
}

/// The event times of a bead. A closed bead without a close time has its
/// close at its last change.
fn bead_times(bead: &Bead) -> BeadTimes {
    let closed = bead.status == BeadStatus::Closed;
    BeadTimes {
        created_at: bead.created_at,
        closed_at: closed.then(|| bead.closed_at.unwrap_or(bead.updated_at)),
    }
}

impl App {
    /// True when the right panel gets the keys: in the live focus, in the
    /// diff view and in the map focus. Else the tree panel gets the keys.
    /// The view draws the border of the panel with the keys in the accent
    /// color. Add each new focus state of the right panel here.
    pub fn right_has_keys(&self) -> bool {
        self.focus.is_some() || self.diff_view.is_some() || self.map.focus
    }

    /// True when the row `Map of the beads` is selected.
    pub fn map_selected(&self) -> bool {
        self.project_row == Some(ProjectRow::Map)
    }

    /// Selects the row `Map of the beads`.
    pub(super) fn select_map(&mut self) {
        self.project_row = Some(ProjectRow::Map);
        self.select_sub(None);
    }

    /// The cells of the map, when the right panel shows the map.
    pub fn map_grid(&self) -> Option<&Grid> {
        self.map.grid.as_ref()
    }

    /// The highlighted bead of the map: its position in the points of the
    /// map, and the bead.
    pub fn map_cursor(&self) -> Option<(usize, &Bead)> {
        let id = self.map.cursor.as_ref()?;
        let data = self.map.data.as_ref()?;
        let point = data.points.iter().position(|p| p.id == *id)?;
        self.map.grid.as_ref()?.cell(point)?;
        let bead = self.tree.as_ref()?.bead(id)?;
        self.map_shows_bead(bead).then_some((point, bead))
    }

    /// The step of the time cursor, its number from 1 and the number of
    /// steps. `None` without the time mode.
    pub fn map_time(&self) -> Option<(TimeStep, usize, usize)> {
        let time = self.map.time.as_ref()?;
        let step = time.steps.get(time.at)?;
        Some((*step, time.at + 1, time.steps.len()))
    }

    /// The state of a bead at the end of the local day `date`. `None` for
    /// a bead with its creation after the day.
    pub fn map_bead_at(&self, bead: &Bead, date: NaiveDate) -> Option<AtStep> {
        bead_times(bead).at(date, &self.local_offset)
    }

    /// False for a bead that the step of the time mode does not show.
    fn map_shows_bead(&self, bead: &Bead) -> bool {
        self.map_time()
            .is_none_or(|(step, _, _)| self.map_bead_at(bead, step.date).is_some())
    }

    /// True for a point with a bead that the map shows.
    fn map_shows(&self, data: &BeadMap, point: usize) -> bool {
        let bead = (data.points.get(point)).and_then(|p| self.tree.as_ref()?.bead(&p.id));
        bead.is_some_and(|bead| self.map_shows_bead(bead))
    }

    /// The steps of the beads of the snapshot.
    fn map_time_steps(&self) -> Vec<TimeStep> {
        let beads = self.tree.iter().flat_map(|tree| tree.beads());
        map_time::steps(beads.map(bead_times), &self.local_offset)
    }

    /// The area of the map in the right panel.
    fn map_area(&self) -> Option<Rect> {
        let area = self.areas().right?;
        let (height, _) = map::split(area.height);
        Some(Rect { height, ..area })
    }

    /// The points of the map in the order of their cells: the beads that
    /// are not closed first, then the closed beads, the newest change
    /// first. A point without a bead in the snapshot is not in the order.
    fn map_order(&self, data: &BeadMap) -> Vec<usize> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut order: Vec<(bool, std::cmp::Reverse<_>, usize)> = data
            .points
            .iter()
            .enumerate()
            .filter_map(|(i, point)| {
                let bead = tree.bead(&point.id)?;
                let closed = bead.status == BeadStatus::Closed;
                Some((closed, std::cmp::Reverse(bead.updated_at), i))
            })
            .collect();
        order.sort();
        order.into_iter().map(|(_, _, i)| i).collect()
    }

    /// The beads changed: the map needs a check of the texts, and the
    /// cells need the new statuses.
    pub(super) fn map_beads_changed(&mut self) {
        self.map.stale = true;
        self.map.grid = None;
        if let Some(time) = &mut self.map.time {
            time.stale = true;
        }
    }

    /// Makes the steps of the time mode again after a change of the
    /// beads. The time cursor stays on the last step, or on its day.
    fn refresh_map_time(&mut self) {
        let Some(time) = self.map.time.as_ref().filter(|time| time.stale) else {
            return;
        };
        let date = time.steps.get(time.at).map(|step| step.date);
        let steps = self.map_time_steps();
        let at = if time.at + 1 == time.steps.len() {
            steps.len().saturating_sub(1)
        } else {
            let before = steps.iter().rposition(|step| Some(step.date) <= date);
            before.unwrap_or(0)
        };
        let stale = false;
        self.map.time = (!steps.is_empty()).then_some(TimeMode { steps, at, stale });
    }

    /// Asks for a layout when the map is on the screen and the texts of
    /// the beads changed, and makes the cells for the size of the panel.
    /// Ends the map focus when the row is not selected, and the time mode
    /// when the map has no focus.
    pub(super) fn sync_map(&mut self, cmds: &mut Vec<Cmd>) {
        self.map.focus &= self.map_selected();
        if !self.map.focus {
            self.map.time = None;
        }
        if !self.map_selected() {
            return;
        }
        let Some(area) = self.map_area() else {
            return;
        };
        let wanted = self.map.data.is_none() || self.map.stale || self.map.fresh;
        if wanted
            && !self.map.loading
            && let Some(tree) = &self.tree
        {
            // The order of the texts must not change with the statuses.
            let mut docs: Vec<MapDoc> = tree.beads().map(MapDoc::of).collect();
            docs.sort_by(|a, b| a.id.cmp(&b.id));
            let mut hasher = DefaultHasher::new();
            docs.hash(&mut hasher);
            let hash = hasher.finish();
            let fresh = std::mem::take(&mut self.map.fresh);
            self.map.stale = false;
            if fresh || self.map.data.is_none() || self.map.requested != Some(hash) {
                self.map.requested = Some(hash);
                self.map.loading = true;
                cmds.push(Cmd::LayoutMap { docs, fresh });
            }
        }
        let size = (area.width, area.height);
        if self.map.grid.as_ref().is_none_or(|g| g.size() != size)
            && let Some(data) = self.map.data.clone()
        {
            let points: Vec<(f64, f64)> = data.points.iter().map(|p| (p.x, p.y)).collect();
            let order = self.map_order(&data);
            self.map.grid = Some(Grid::place(&points, &order, size.0, size.1));
        }
        self.refresh_map_time();
        if self.map.focus && self.map_cursor().is_none() {
            self.map.cursor = self.near_map_bead().or_else(|| self.first_map_bead());
        }
    }

    /// The first bead of the order that the map shows.
    fn first_map_bead(&self) -> Option<BeadId> {
        let data = self.map.data.as_ref()?;
        let grid = self.map.grid.as_ref()?;
        let first = self
            .map_order(data)
            .into_iter()
            .find(|&i| grid.cell(i).is_some() && self.map_shows(data, i))?;
        Some(data.points[first].id.clone())
    }

    /// The bead that the map shows nearest to the highlighted bead.
    fn near_map_bead(&self) -> Option<BeadId> {
        let id = self.map.cursor.as_ref()?;
        let data = self.map.data.as_ref()?;
        let from = data.points.iter().position(|p| p.id == *id)?;
        let grid = self.map.grid.as_ref()?;
        let near = grid.nearest(from, |point| self.map_shows(data, point))?;
        Some(data.points[near].id.clone())
    }

    /// True while the first layout runs.
    pub fn map_loading(&self) -> bool {
        self.map.loading && self.map.data.is_none()
    }

    pub(super) fn on_map_ready(&mut self, map: Arc<BeadMap>) {
        self.map.loading = false;
        self.map.data = Some(map);
        self.map.grid = None;
    }

    /// `Enter` on the row: the arrow keys now move the highlight.
    pub(super) fn focus_map(&mut self) {
        if self.one_panel() {
            self.panel = Panel::Right;
            self.narrow_toggled = false;
        }
        self.map.focus = true;
    }

    /// `Esc` or the exit key in the map focus: the keys go to the tree
    /// again. In the narrow layout, the tree panel shows again.
    pub(super) fn end_map_focus(&mut self) {
        self.map.focus = false;
        if self.one_panel() {
            self.panel = Panel::Tree;
        }
    }

    /// The exit key in the map focus: it ends the time mode first, then
    /// the focus, as `Esc` does.
    pub(super) fn on_map_exit_key(&mut self) {
        if self.map.time.take().is_none() {
            self.end_map_focus();
        }
    }

    /// True when the exit key ends the map focus: the map has the focus,
    /// and no dialog is open.
    pub(super) fn exits_map_focus(&self, key: &KeyEvent) -> bool {
        self.map.focus && self.overlay.is_none() && self.exit_key.matches(key)
    }

    /// A key of the map focus. Returns false for a key that the map does
    /// not use.
    pub(super) fn on_map_key(&mut self, key: KeyEvent) -> bool {
        if self.on_map_time_key(key) {
            return true;
        }
        let direction = match key.code {
            KeyCode::Char('h') | KeyCode::Left => Direction::Left,
            KeyCode::Char('l') | KeyCode::Right => Direction::Right,
            KeyCode::Char('k') | KeyCode::Up => Direction::Up,
            KeyCode::Char('j') | KeyCode::Down => Direction::Down,
            KeyCode::Esc => {
                self.end_map_focus();
                return true;
            }
            KeyCode::Enter => {
                self.open_map_bead();
                return true;
            }
            KeyCode::Char('r') => {
                self.map.fresh = true;
                self.flash(Level::Info, "Making a new layout of the map…");
                return true;
            }
            _ => return false,
        };
        let next = self.map_cursor().and_then(|(point, _)| {
            let data = self.map.data.as_ref()?;
            let shows = |point| self.map_shows(data, point);
            let next = (self.map.grid.as_ref()?).step(point, direction, shows)?;
            Some(data.points.get(next)?.id.clone())
        });
        if let Some(id) = next {
            self.map.cursor = Some(id);
        }
        true
    }

    /// A key of the time mode. `t` starts the time mode at the last step
    /// and ends it. Returns false for a key that the time mode does not
    /// use.
    fn on_map_time_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('t') {
            if self.map.time.take().is_some() {
                return true;
            }
            let steps = self.map_time_steps();
            let Some(at) = steps.len().checked_sub(1) else {
                self.flash(Level::Info, "The workspace has no beads.");
                return true;
            };
            let stale = false;
            self.map.time = Some(TimeMode { steps, at, stale });
            return true;
        }
        let Some(time) = &mut self.map.time else {
            return false;
        };
        let last = time.steps.len().saturating_sub(1);
        time.at = match key.code {
            KeyCode::Char('[') => time.at.saturating_sub(1),
            KeyCode::Char(']') => (time.at + 1).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::Esc => {
                self.map.time = None;
                return true;
            }
            KeyCode::Char('r') => {
                let text = "The time mode has no new layout. Press t to end the time mode.";
                self.flash(Level::Info, text);
                return true;
            }
            _ => return false,
        };
        true
    }

    /// `Enter` in the map focus: selects the highlighted bead in the tree.
    /// A closed bead makes the tree show the closed beads.
    fn open_map_bead(&mut self) {
        let Some((_, bead)) = self.map_cursor() else {
            return;
        };
        let (id, closed) = (bead.id.clone(), bead.status == BeadStatus::Closed);
        if closed && !self.filter.show_closed {
            self.filter.show_closed = true;
            self.apply_filter();
        }
        let shown = self.tree.as_ref().is_some_and(|tree| tree.is_visible(&id));
        if !shown {
            self.flash(Level::Info, format!("The filter of the tree hides {id}."));
            return;
        }
        self.end_map_focus();
        self.select_row(&id);
    }

    /// A click in the right panel while it shows the map: the click gives
    /// the focus to the map and highlights the bead of the cell.
    pub(super) fn click_map(&mut self, column: u16, row: u16) -> bool {
        let Some(area) = self.map_area() else {
            return false;
        };
        let hit = (|| {
            let cell = (column.checked_sub(area.x)?, row.checked_sub(area.y)?);
            let point = self.map.grid.as_ref()?.at(cell.0, cell.1)?;
            let data = self.map.data.as_ref()?;
            let shown = self.map_shows(data, point);
            Some(data.points.get(point).filter(|_| shown)?.id.clone())
        })();
        let changed = !self.map.focus || hit.is_some();
        self.map.focus = true;
        if hit.is_some() {
            self.map.cursor = hit;
        }
        changed
    }
}
