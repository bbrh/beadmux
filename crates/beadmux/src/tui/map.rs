//! The cells of the map of the beads in the right panel (ARCHITECTURE
//! 9.13): one cell for each bead, and the moves between the beads.

use std::collections::HashMap;

/// A cell is about two times as high as it is wide.
const ROW_COLUMNS: i32 = 2;
/// A bead whose cell is taken goes to a free cell at this distance or
/// less, in columns.
const REACH: i32 = 4;
/// The lines below the map: an empty line, the selected bead and its
/// nearest beads.
const INFO_LINES: u16 = 5;
/// A panel with fewer lines shows only the selected bead below the map.
const FULL_INFO_HEIGHT: u16 = 12;

/// The lines of the map and of the text below it in a panel of `height`
/// lines.
pub fn split(height: u16) -> (u16, u16) {
    let info = if height >= FULL_INFO_HEIGHT {
        INFO_LINES
    } else {
        height.min(3).saturating_sub(1).min(1)
    };
    (height - info, info)
}

/// A direction of the arrow keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// The cells of the points of a map for one size.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grid {
    width: u16,
    height: u16,
    cells: Vec<Option<(u16, u16)>>,
    by_cell: HashMap<(u16, u16), usize>,
    hidden: usize,
}

impl Grid {
    /// Gives each point of `order` a cell, the first point first. A point
    /// has a position from 0 to 1 on each axis. A point whose cell is
    /// taken gets the nearest free cell. Without a free cell near it, the
    /// point is hidden. A point that is not in `order` gets no cell.
    pub fn place(points: &[(f64, f64)], order: &[usize], width: u16, height: u16) -> Self {
        let mut grid = Self {
            width,
            height,
            cells: vec![None; points.len()],
            ..Self::default()
        };
        if width == 0 || height == 0 {
            grid.hidden = order.len();
            return grid;
        }
        let scale = |v: f64, size: u16| (v.clamp(0.0, 1.0) * f64::from(size - 1)).round() as i32;
        for &i in order {
            let Some(&(x, y)) = points.get(i) else {
                continue;
            };
            let (x, y) = (scale(x, width), scale(y, height));
            match grid.free_near(x, y) {
                Some(cell) => {
                    grid.cells[i] = Some(cell);
                    grid.by_cell.insert(cell, i);
                }
                None => grid.hidden += 1,
            }
        }
        grid
    }

    fn free_near(&self, x: i32, y: i32) -> Option<(u16, u16)> {
        let mut best: Option<(i32, (u16, u16))> = None;
        for dy in -REACH / ROW_COLUMNS..=REACH / ROW_COLUMNS {
            for dx in -REACH..=REACH {
                let cost = dx.abs() + ROW_COLUMNS * dy.abs();
                let cell = (u16::try_from(x + dx), u16::try_from(y + dy));
                let (Ok(cx), Ok(cy)) = cell else { continue };
                if cost > REACH || cx >= self.width || cy >= self.height {
                    continue;
                }
                if !self.by_cell.contains_key(&(cx, cy)) && best.is_none_or(|(c, _)| cost < c) {
                    best = Some((cost, (cx, cy)));
                }
            }
        }
        best.map(|(_, cell)| cell)
    }

    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// The cell of a point: the column and the line in the map.
    pub fn cell(&self, point: usize) -> Option<(u16, u16)> {
        self.cells.get(point).copied().flatten()
    }

    /// The point in a cell.
    pub fn at(&self, column: u16, line: u16) -> Option<usize> {
        self.by_cell.get(&(column, line)).copied()
    }

    /// The number of points without a cell.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// The nearest point from `from` in a direction, of the points that
    /// `keep` accepts. A point straight ahead wins over a nearer point to
    /// the side.
    pub fn step(
        &self,
        from: usize,
        direction: Direction,
        keep: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let (x, y) = self.cell(from)?;
        let mut best: Option<(i32, usize)> = None;
        for (point, cell) in self.cells.iter().enumerate() {
            let Some((cx, cy)) = *cell else { continue };
            let dx = i32::from(cx) - i32::from(x);
            let dy = (i32::from(cy) - i32::from(y)) * ROW_COLUMNS;
            let (ahead, side) = match direction {
                Direction::Left => (-dx, dy),
                Direction::Right => (dx, dy),
                Direction::Up => (-dy, dx),
                Direction::Down => (dy, dx),
            };
            if ahead <= 0 || !keep(point) {
                continue;
            }
            let cost = ahead + 2 * side.abs();
            if best.is_none_or(|(c, _)| cost < c) {
                best = Some((cost, point));
            }
        }
        best.map(|(_, point)| point)
    }

    /// The point that `keep` accepts with the cell nearest to the cell of
    /// `from`.
    pub fn nearest(&self, from: usize, keep: impl Fn(usize) -> bool) -> Option<usize> {
        let (x, y) = self.cell(from)?;
        let distance = |&(cx, cy): &(u16, u16)| {
            (i32::from(cx) - i32::from(x)).abs()
                + (i32::from(cy) - i32::from(y)).abs() * ROW_COLUMNS
        };
        let cells = self.cells.iter().enumerate();
        cells
            .filter_map(|(point, cell)| Some((distance(cell.as_ref()?), point)))
            .filter(|&(_, point)| keep(point))
            .min()
            .map(|(_, point)| point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_gets_the_cell_of_its_position() {
        let points = [(0.0, 0.0), (1.0, 1.0), (0.5, 0.5)];
        let grid = Grid::place(&points, &[0, 1, 2], 11, 5);
        assert_eq!(grid.cell(0), Some((0, 0)));
        assert_eq!(grid.cell(1), Some((10, 4)));
        assert_eq!(grid.cell(2), Some((5, 2)));
        assert_eq!(grid.at(5, 2), Some(2));
        assert_eq!(grid.at(4, 2), None);
        assert_eq!(grid.hidden(), 0);
    }

    #[test]
    fn a_taken_cell_moves_the_later_point_to_a_free_cell() {
        let points = [(0.5, 0.5), (0.5, 0.5), (0.5, 0.5)];
        let grid = Grid::place(&points, &[1, 0, 2], 11, 5);
        assert_eq!(grid.cell(1), Some((5, 2)));
        assert_eq!(grid.cell(0), Some((4, 2)));
        assert_eq!(grid.cell(2), Some((6, 2)));
    }

    #[test]
    fn a_point_without_a_free_cell_is_hidden() {
        let points = vec![(0.0, 0.0); 4];
        let grid = Grid::place(&points, &[0, 1, 2, 3], 2, 1);
        assert_eq!(grid.cell(0), Some((0, 0)));
        assert_eq!(grid.cell(1), Some((1, 0)));
        assert_eq!((grid.cell(2), grid.cell(3)), (None, None));
        assert_eq!(grid.hidden(), 2);
    }

    #[test]
    fn a_point_that_is_not_in_the_order_gets_no_cell() {
        let grid = Grid::place(&[(0.0, 0.0), (1.0, 1.0)], &[1], 4, 4);
        assert_eq!(grid.cell(0), None);
        assert_eq!(grid.hidden(), 0);
    }

    #[test]
    fn a_step_goes_to_the_nearest_point_in_the_direction() {
        // 0 . . 1 .
        // . . . . .
        // 2 . . . 3
        let points = [(0.0, 0.0), (0.75, 0.0), (0.0, 1.0), (1.0, 1.0)];
        let grid = Grid::place(&points, &[0, 1, 2, 3], 5, 3);
        assert_eq!(grid.step(0, Direction::Right, |_| true), Some(1));
        assert_eq!(grid.step(0, Direction::Down, |_| true), Some(2));
        assert_eq!(grid.step(0, Direction::Left, |_| true), None);
        assert_eq!(grid.step(0, Direction::Up, |_| true), None);
        assert_eq!(grid.step(3, Direction::Left, |_| true), Some(2));
        assert_eq!(grid.step(3, Direction::Up, |_| true), Some(1));
        assert_eq!(grid.step(2, Direction::Right, |_| true), Some(3));
    }

    #[test]
    fn a_step_and_the_nearest_point_use_only_the_kept_points() {
        // 0 . 1 . 2
        let points = [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0)];
        let grid = Grid::place(&points, &[0, 1, 2], 5, 1);
        assert_eq!(grid.step(0, Direction::Right, |p| p != 1), Some(2));
        assert_eq!(grid.step(0, Direction::Right, |p| p == 0), None);
        assert_eq!(grid.nearest(1, |_| true), Some(1));
        assert_eq!(grid.nearest(1, |p| p != 1), Some(0));
        assert_eq!(grid.nearest(0, |p| p != 0), Some(1));
        assert_eq!(grid.nearest(0, |_| false), None);
    }

    #[test]
    fn the_split_keeps_room_for_the_map() {
        assert_eq!(split(30), (25, 5));
        assert_eq!(split(12), (7, 5));
        assert_eq!(split(11), (10, 1));
        assert_eq!(split(2), (1, 1));
        assert_eq!(split(1), (1, 0));
        assert_eq!(split(0), (0, 0));
    }
}
