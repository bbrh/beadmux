//! The screen layout (ARCHITECTURE 9.2). `update` and the view use the same
//! function, so the agent pane size agrees with the drawn panel.

use beadmux_core::config::TREE_WIDTH_RANGE;
use ratatui::layout::Rect;

/// Below this width the TUI shows one panel at a time.
pub const NARROW_WIDTH: u16 = 100;
/// The minimum width of the tree panel, with its border.
pub const MIN_TREE_WIDTH: u16 = 32;
/// The minimum width of the right panel, with its border.
pub const MIN_RIGHT_WIDTH: u16 = 40;
/// The change of the tree panel width for one `<` or `>`, in percent of the
/// screen width.
pub const TREE_WIDTH_STEP: u16 = 5;
/// The smallest screen that the TUI can draw.
pub const MIN_SIZE: (u16, u16) = (24, 8);

/// The panel that has the screen in the narrow layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Panel {
    #[default]
    Tree,
    Right,
}

/// The areas of one screen. Content areas exclude the border and the one
/// column of padding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    pub frame: Rect,
    pub tree: Option<Rect>,
    pub right: Option<Rect>,
    /// The column of the separator between the panels, in the wide layout.
    pub separator: Option<u16>,
    /// The row of the line above the status bar.
    pub rule: u16,
    pub status: Rect,
    tree_percent: u16,
    full_screen: bool,
}

impl Areas {
    /// The size of the right panel content, also when the screen shows
    /// only the tree panel.
    pub fn right_size(&self) -> (u16, u16) {
        let full = compute(
            self.frame,
            Panel::Right,
            self.tree_percent,
            self.full_screen,
        );
        full.right.map_or((0, 0), |r| (r.width, r.height))
    }

    /// The panel at a screen position. A panel has its columns from the
    /// outer border to the separator, and the rows from the top border to
    /// the rule above the status bar. The separator is in no panel.
    pub fn panel_at(&self, column: u16, row: u16) -> Option<Panel> {
        let frame = self.frame;
        if row < frame.y || row >= self.rule || column < frame.x || column >= frame.right() {
            return None;
        }
        match self.separator {
            Some(separator) if column < separator => Some(Panel::Tree),
            Some(separator) if column > separator => Some(Panel::Right),
            Some(_) => None,
            None if self.tree.is_some() => Some(Panel::Tree),
            None => Some(Panel::Right),
        }
    }

    /// True when a screen position is on the separator: its column, from
    /// the top border to the rule above the status bar.
    pub fn on_separator(&self, column: u16, row: u16) -> bool {
        self.separator == Some(column) && (self.frame.y..=self.rule).contains(&row)
    }

    /// The columns of the right panel title in the top border: the first
    /// column after the corner or the separator, and the column of the
    /// right corner. `None` when the right panel is not on the screen.
    pub fn right_title(&self) -> Option<(u16, u16)> {
        self.right?;
        let left = self.separator.unwrap_or(self.frame.x) + 1;
        Some((left, self.frame.right().saturating_sub(1)))
    }
}

/// Returns false when the screen is too small to draw.
pub fn fits(area: Rect) -> bool {
    area.width >= MIN_SIZE.0 && area.height >= MIN_SIZE.1
}

pub fn is_narrow(area: Rect) -> bool {
    area.width < NARROW_WIDTH
}

/// The pane of the Agent view in the right panel content `right`: the rows
/// below the status line.
pub fn pane_area(right: Rect) -> Rect {
    Rect::new(
        right.x,
        right.y + 1,
        right.width,
        right.height.saturating_sub(1),
    )
}

/// The width of the tree panel in the wide layout, with its border:
/// `tree_percent` of the screen width, but not less than
/// [`MIN_TREE_WIDTH`] and not more than the screen width less
/// [`MIN_RIGHT_WIDTH`].
pub fn tree_width(screen_width: u16, tree_percent: u16) -> u16 {
    let wanted = u32::from(screen_width) * u32::from(tree_percent) / 100;
    u16::try_from(wanted)
        .unwrap_or(u16::MAX)
        .min(screen_width.saturating_sub(MIN_RIGHT_WIDTH))
        .max(MIN_TREE_WIDTH)
}

/// The value of `ui.tree_width` that puts the separator nearest to the
/// column `width` of a screen of `screen_width` columns. The value stays in
/// [`TREE_WIDTH_RANGE`]. Of the values with the same distance, the value
/// nearest to `current` wins. Thus a drag that cannot move the separator
/// keeps `current`.
pub fn tree_percent_at(screen_width: u16, width: u16, current: u16) -> u16 {
    TREE_WIDTH_RANGE
        .min_by_key(|&percent| {
            let distance = tree_width(screen_width, percent).abs_diff(width);
            (distance, percent.abs_diff(current))
        })
        .unwrap_or(current)
}

/// Calculates the areas. The screen shows one panel in the narrow layout
/// and in the full-screen mode (`full_screen`): `panel` selects it.
/// `tree_percent` sets the width of the tree panel when the screen shows
/// the two panels (`ui.tree_width`).
pub fn compute(area: Rect, panel: Panel, tree_percent: u16, full_screen: bool) -> Areas {
    let left = area.x;
    let right = area.x + area.width;
    let top = area.y + 1;
    let main_height = area.height.saturating_sub(4);
    let rule = area.y + area.height.saturating_sub(3);
    let status = Rect::new(
        left + 2,
        area.y + area.height.saturating_sub(2),
        area.width.saturating_sub(4),
        1,
    );
    let content = |from: u16, to: u16| Rect::new(from, top, to.saturating_sub(from), main_height);
    if is_narrow(area) || full_screen {
        let full = content(left + 2, right.saturating_sub(2));
        let (tree, right_panel) = match panel {
            Panel::Tree => (Some(full), None),
            Panel::Right => (None, Some(full)),
        };
        return Areas {
            frame: area,
            tree,
            right: right_panel,
            separator: None,
            rule,
            status,
            tree_percent,
            full_screen,
        };
    }
    let separator = left + tree_width(area.width, tree_percent);
    Areas {
        frame: area,
        tree: Some(content(left + 2, separator.saturating_sub(1))),
        right: Some(content(separator + 2, right.saturating_sub(2))),
        separator: Some(separator),
        rule,
        status,
        tree_percent,
        full_screen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_layout_splits_forty_percent() {
        let areas = compute(Rect::new(0, 0, 160, 45), Panel::Tree, 40, false);
        assert_eq!(areas.separator, Some(64));
        assert_eq!(areas.tree, Some(Rect::new(2, 1, 61, 41)));
        assert_eq!(areas.right, Some(Rect::new(66, 1, 92, 41)));
        assert_eq!(areas.status, Rect::new(2, 43, 156, 1));
        assert_eq!(areas.rule, 42);
        assert_eq!(areas.right_size(), (92, 41));
    }

    #[test]
    fn tree_keeps_its_minimum_width() {
        let areas = compute(Rect::new(0, 0, 100, 30), Panel::Tree, 40, false);
        assert_eq!(areas.separator, Some(40));
        let areas = compute(Rect::new(0, 0, 70, 30), Panel::Right, 40, false);
        assert_eq!(areas.separator, None);
        assert_eq!(areas.tree, None);
        assert_eq!(areas.right, Some(Rect::new(2, 1, 66, 26)));
    }

    #[test]
    fn wide_layout_uses_the_tree_percent() {
        let areas = compute(Rect::new(0, 0, 160, 45), Panel::Tree, 25, false);
        assert_eq!(areas.separator, Some(40));
        assert_eq!(areas.tree, Some(Rect::new(2, 1, 37, 41)));
        assert_eq!(areas.right, Some(Rect::new(42, 1, 116, 41)));
        assert_eq!(areas.right_size(), (116, 41));
        let areas = compute(Rect::new(0, 0, 160, 45), Panel::Right, 65, false);
        assert_eq!(areas.separator, Some(104));
        assert_eq!(areas.right_size(), (52, 41));
    }

    #[test]
    fn both_panels_keep_their_minimum_widths() {
        assert_eq!(tree_width(160, 10), MIN_TREE_WIDTH);
        assert_eq!(tree_width(160, 90), 160 - MIN_RIGHT_WIDTH);
        assert_eq!(tree_width(100, 90), 60);
        assert_eq!(tree_width(u16::MAX, 90), 58_981, "no overflow");
        let areas = compute(Rect::new(0, 0, 100, 30), Panel::Tree, 90, false);
        assert_eq!(areas.separator, Some(60));
        assert_eq!(areas.right_size().0, MIN_RIGHT_WIDTH - 4);
    }

    #[test]
    fn panel_at_follows_the_separator_and_the_narrow_panel() {
        let areas = compute(Rect::new(0, 0, 160, 45), Panel::Tree, 40, false);
        assert_eq!(areas.panel_at(0, 0), Some(Panel::Tree));
        assert_eq!(areas.panel_at(63, 41), Some(Panel::Tree));
        assert_eq!(areas.panel_at(64, 10), None, "the separator");
        assert_eq!(areas.panel_at(65, 10), Some(Panel::Right));
        assert_eq!(areas.panel_at(159, 0), Some(Panel::Right));
        assert_eq!(areas.panel_at(160, 10), None);
        assert_eq!(areas.panel_at(10, 42), None, "the rule");
        assert_eq!(areas.panel_at(10, 43), None, "the status bar");
        assert_eq!(areas.right_title(), Some((65, 159)));
        for (panel, title) in [(Panel::Tree, None), (Panel::Right, Some((1, 79)))] {
            let areas = compute(Rect::new(0, 0, 80, 24), panel, 40, false);
            assert_eq!(areas.panel_at(0, 0), Some(panel));
            assert_eq!(areas.panel_at(79, 20), Some(panel));
            assert_eq!(areas.panel_at(40, 21), None);
            assert_eq!(areas.right_title(), title);
        }
    }

    #[test]
    fn tree_percent_at_puts_the_separator_nearest_to_the_column() {
        assert_eq!(tree_percent_at(120, 60, 40), 50);
        assert_eq!(tree_width(120, 50), 60);
        assert_eq!(tree_percent_at(120, 48, 40), 40, "no change");
        // 160 columns: 26% gives 41 columns and 27% gives 43.
        assert_eq!(tree_percent_at(160, 42, 20), 26);
        assert_eq!(tree_percent_at(160, 42, 30), 27);
        // The minimum widths and the range of `ui.tree_width`.
        assert_eq!(tree_percent_at(120, 0, 40), 27);
        assert_eq!(tree_width(120, 27), MIN_TREE_WIDTH);
        assert_eq!(tree_percent_at(120, 119, 40), 67);
        assert_eq!(tree_width(120, 67), 120 - MIN_RIGHT_WIDTH);
        assert_eq!(tree_percent_at(1000, 0, 40), 10);
        assert_eq!(tree_percent_at(1000, 999, 40), 90);
        assert_eq!(tree_percent_at(120, 20, 15), 15, "keeps the current value");
    }

    #[test]
    fn on_separator_takes_the_separator_column_to_the_rule() {
        let areas = compute(Rect::new(0, 0, 160, 45), Panel::Tree, 40, false);
        assert!(areas.on_separator(64, 0), "the top border");
        assert!(areas.on_separator(64, 20));
        assert!(areas.on_separator(64, 42), "the rule");
        assert!(!areas.on_separator(64, 43), "the status bar");
        assert!(!areas.on_separator(63, 20));
        assert!(!areas.on_separator(65, 20));
        let narrow = compute(Rect::new(0, 0, 80, 24), Panel::Tree, 40, false);
        assert!(!narrow.on_separator(32, 10));
    }

    #[test]
    fn narrow_layout_ignores_the_tree_percent() {
        let area = Rect::new(0, 0, 80, 24);
        for panel in [Panel::Tree, Panel::Right] {
            let (narrow, default) = (
                compute(area, panel, 15, false),
                compute(area, panel, 40, false),
            );
            assert_eq!(narrow.tree, default.tree);
            assert_eq!(narrow.right, default.right);
            assert_eq!(narrow.right_size(), (76, 20));
        }
    }

    #[test]
    fn full_screen_mode_gives_a_wide_screen_to_one_panel() {
        let area = Rect::new(0, 0, 160, 45);
        let tree = compute(area, Panel::Tree, 40, true);
        assert_eq!(tree.separator, None);
        assert_eq!(tree.tree, Some(Rect::new(2, 1, 156, 41)));
        assert_eq!(tree.right, None);
        assert_eq!(tree.right_size(), (156, 41), "the size of the hidden panel");
        assert_eq!(tree.panel_at(159, 10), Some(Panel::Tree));
        let right = compute(area, Panel::Right, 40, true);
        assert_eq!(right.tree, None);
        assert_eq!(right.right, Some(Rect::new(2, 1, 156, 41)));
        assert_eq!(right.right_title(), Some((1, 159)));
        assert_eq!(right.panel_at(0, 10), Some(Panel::Right));
    }
}
