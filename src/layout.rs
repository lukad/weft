//! Where the rows sit vertically. Rows can be several units tall, and rows
//! inside a folded group take no space at all, so a row's place on screen is
//! not its index times the row height. The layout lists the shown rows as
//! lines with their tops in row units, so it holds whatever the row height
//! setting is.

use std::ops::Range;

/// Most units one row may take.
pub const MAX_UNITS: u8 = 8;

/// One shown row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// Index of the row in the document.
    pub row: usize,
    /// Top in row units from the top of the first line.
    pub top: u32,
    pub units: u32,
}

impl Line {
    pub fn bottom(&self) -> u32 {
        self.top + self.units
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    lines: Vec<Line>,
}

impl Layout {
    /// Lays out the shown rows, given as row index and height in units, in
    /// increasing row order.
    pub fn build(rows: impl IntoIterator<Item = (usize, u32)>) -> Layout {
        let mut top = 0;
        let lines = rows
            .into_iter()
            .map(|(row, units)| {
                let units = units.max(1);
                let line = Line { row, top, units };
                top += units;
                line
            })
            .collect();
        Layout { lines }
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    pub fn get(&self, line: usize) -> Option<&Line> {
        self.lines.get(line)
    }

    /// Height of all lines, in units.
    pub fn total(&self) -> u32 {
        self.lines.last().map_or(0, Line::bottom)
    }

    /// The line covering `y` units from the top.
    pub fn line_at(&self, y: f32) -> Option<usize> {
        if y < 0.0 {
            return None;
        }
        let ix = self.lines.partition_point(|l| (l.bottom() as f32) <= y);
        (ix < self.lines.len()).then_some(ix)
    }

    /// The lines that overlap `y0..y1`, in units.
    pub fn visible(&self, y0: f32, y1: f32) -> Range<usize> {
        let first = self.lines.partition_point(|l| (l.bottom() as f32) <= y0);
        let end = self.lines.partition_point(|l| (l.top as f32) < y1);
        first..end.max(first)
    }

    /// The line that shows row `row`, if it is shown.
    pub fn line_of_row(&self, row: usize) -> Option<usize> {
        self.lines.binary_search_by_key(&row, |l| l.row).ok()
    }

    /// The line boundary nearest to `y`, from 0 (above the first line) to
    /// `len()` (below the last).
    pub fn boundary_at(&self, y: f32) -> usize {
        let Some(ix) = self.line_at(y.max(0.0)) else {
            return self.lines.len();
        };
        let line = &self.lines[ix];
        if y - line.top as f32 > line.units as f32 / 2.0 {
            ix + 1
        } else {
            ix
        }
    }

    /// Top of boundary `b` in units. The boundary below the last line is
    /// the total height.
    pub fn boundary_top(&self, b: usize) -> u32 {
        self.lines.get(b).map_or(self.total(), |l| l.top)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows 0 to 3, with row 2 hidden and row 1 three units tall.
    fn layout() -> Layout {
        Layout::build([(0, 1), (1, 3), (3, 1)])
    }

    #[test]
    fn tops_follow_heights() {
        let l = layout();
        let tops: Vec<u32> = l.lines().iter().map(|l| l.top).collect();
        assert_eq!(tops, [0, 1, 4]);
        assert_eq!(l.total(), 5);
        assert_eq!(Layout::default().total(), 0);
        // Zero units count as one.
        assert_eq!(Layout::build([(0, 0)]).total(), 1);
    }

    #[test]
    fn finds_lines_by_y_and_row() {
        let l = layout();
        assert_eq!(l.line_at(-0.5), None);
        assert_eq!(l.line_at(0.0), Some(0));
        assert_eq!(l.line_at(0.99), Some(0));
        assert_eq!(l.line_at(1.0), Some(1));
        assert_eq!(l.line_at(3.9), Some(1));
        assert_eq!(l.line_at(4.5), Some(2));
        assert_eq!(l.line_at(5.0), None);
        assert_eq!(l.line_of_row(3), Some(2));
        assert_eq!(l.line_of_row(2), None);
    }

    #[test]
    fn visible_lines() {
        let l = layout();
        assert_eq!(l.visible(0.0, 1.0), 0..1);
        assert_eq!(l.visible(0.5, 1.5), 0..2);
        assert_eq!(l.visible(2.0, 3.0), 1..2);
        assert_eq!(l.visible(2.0, 100.0), 1..3);
        assert_eq!(l.visible(6.0, 7.0), 3..3);
    }

    #[test]
    fn boundaries() {
        let l = layout();
        assert_eq!(l.boundary_at(-3.0), 0);
        assert_eq!(l.boundary_at(0.4), 0);
        assert_eq!(l.boundary_at(0.6), 1);
        // The tall line splits at its middle.
        assert_eq!(l.boundary_at(2.4), 1);
        assert_eq!(l.boundary_at(2.6), 2);
        assert_eq!(l.boundary_at(9.0), 3);
        assert_eq!(l.boundary_top(2), 4);
        assert_eq!(l.boundary_top(3), 5);
    }
}
