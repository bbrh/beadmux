//! The screen layout (ARCHITECTURE 9.2). `update` and the view use the same
//! function, so the agent pane size agrees with the drawn panel.

use ratatui::layout::Rect;

/// Below this width the TUI shows one panel at a time.
pub const NARROW_WIDTH: u16 = 100;
/// The minimum width of the tree panel, with its border.
pub const MIN_TREE_WIDTH: u16 = 32;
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
}

impl Areas {
    /// The size of the right panel content, also when the narrow layout
    /// shows the tree.
    pub fn right_size(&self) -> (u16, u16) {
        let full = compute(self.frame, Panel::Right);
        full.right.map_or((0, 0), |r| (r.width, r.height))
    }
}

/// Returns false when the screen is too small to draw.
pub fn fits(area: Rect) -> bool {
    area.width >= MIN_SIZE.0 && area.height >= MIN_SIZE.1
}

pub fn is_narrow(area: Rect) -> bool {
    area.width < NARROW_WIDTH
}

/// Calculates the areas. `panel` selects the visible panel of the narrow
/// layout.
pub fn compute(area: Rect, panel: Panel) -> Areas {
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
    if is_narrow(area) {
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
        };
    }
    let tree_width = (area.width * 2 / 5).max(MIN_TREE_WIDTH);
    let separator = left + tree_width;
    Areas {
        frame: area,
        tree: Some(content(left + 2, separator.saturating_sub(1))),
        right: Some(content(separator + 2, right.saturating_sub(2))),
        separator: Some(separator),
        rule,
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_layout_splits_forty_percent() {
        let areas = compute(Rect::new(0, 0, 160, 45), Panel::Tree);
        assert_eq!(areas.separator, Some(64));
        assert_eq!(areas.tree, Some(Rect::new(2, 1, 61, 41)));
        assert_eq!(areas.right, Some(Rect::new(66, 1, 92, 41)));
        assert_eq!(areas.status, Rect::new(2, 43, 156, 1));
        assert_eq!(areas.rule, 42);
        assert_eq!(areas.right_size(), (92, 41));
    }

    #[test]
    fn tree_keeps_its_minimum_width() {
        let areas = compute(Rect::new(0, 0, 100, 30), Panel::Tree);
        assert_eq!(areas.separator, Some(40));
        let areas = compute(Rect::new(0, 0, 70, 30), Panel::Right);
        assert_eq!(areas.separator, None);
        assert_eq!(areas.tree, None);
        assert_eq!(areas.right, Some(Rect::new(2, 1, 66, 26)));
    }
}
