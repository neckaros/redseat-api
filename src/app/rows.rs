//! A grid of rows whose cells have the shape of their media ([`MediaRows`]), beside the
//! grid of square cells: an app shows either.
//!
//! Every row has the same height and fills the width, so a list of rows of one height
//! shows it, and a place in the grid is a row's number times that height. The cells of a
//! row are widened or narrowed together to fill it: a picture that covers its cell is cut
//! a little at its edges. The last row is left as it is, never widened.
//!
//! It takes the shape of every media of the grid (`ServerCopy::shapes`, in the grid's
//! order), not the medias: those are read where they show, as for square cells. Made
//! again when the medias, their order or the width change: a few milliseconds for a
//! hundred thousand medias.

use std::ops::Range;
use std::sync::Arc;

/// The narrowest and the widest a cell is by itself, its width over its height: a
/// panorama does not take a row alone, nor a tall screenshot a sliver.
const SHAPES: (f32, f32) = (0.6, 2.8);

/// The rows of a grid: see the [module](self).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaRows {
    shapes: Arc<[f32]>,
    /// The position of the first media of each row.
    firsts: Vec<usize>,
    width: f32,
    height: f32,
    gap: f32,
}

/// The place of a media in its row, in the unit of the width given.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowCell {
    /// The media's position in the grid.
    pub position: usize,
    pub x: f32,
    pub width: f32,
}

/// What a cell of `shape` is wide for each unit of height.
fn cell_shape(shape: f32) -> f32 {
    if shape.is_finite() {
        shape.clamp(SHAPES.0, SHAPES.1)
    } else {
        1.
    }
}

impl MediaRows {
    /// Rows `width` wide and `height` high, `gap` between two cells, for medias of these
    /// shapes in the grid's order. No row without a width or a height; a gap without a
    /// sense is none.
    pub fn new(shapes: Arc<[f32]>, width: f32, height: f32, gap: f32) -> MediaRows {
        let mut firsts = Vec::new();
        let gap = if gap.is_finite() { gap.max(0.) } else { 0. };
        let sized = |side: f32| side.is_finite() && side > 0.;
        if sized(width) && sized(height) {
            // The row being filled: its first media, and the shapes in it.
            let (mut first, mut sum) = (0, 0.);
            for (position, shape) in shapes.iter().enumerate() {
                let shape = cell_shape(*shape);
                let count = position - first;
                // How far the cells of a row are from their own shape, once they fill it.
                let change = |room: f32, sum: f32| (room / (sum * height)).ln();
                if count > 0 {
                    let room = width - gap * count as f32;
                    let with = change(room, sum + shape);
                    // No room left beside the gaps; or full, and nearer to its shapes
                    // without this one.
                    if room < 1. || with < 0. && change(room + gap, sum).abs() <= with.abs() {
                        firsts.push(first);
                        (first, sum) = (position, 0.);
                    }
                }
                sum += shape;
            }
            if !shapes.is_empty() {
                firsts.push(first);
            }
        }
        MediaRows {
            shapes,
            firsts,
            width,
            height,
            gap,
        }
    }

    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.firsts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.firsts.is_empty()
    }

    /// How many medias there are.
    pub fn medias(&self) -> usize {
        self.shapes.len()
    }

    /// The height of every row.
    pub fn height(&self) -> f32 {
        self.height
    }

    /// The row a media is in; the last one for a position past the end.
    pub fn row_of(&self, position: usize) -> usize {
        self.firsts
            .partition_point(|first| *first <= position)
            .saturating_sub(1)
    }

    /// The positions of the medias of these rows, whatever is past the last left out:
    /// what to read for the rows on screen.
    pub fn positions(&self, rows: Range<usize>) -> Range<usize> {
        let first = |row: usize| {
            let first = self.firsts.get(row).copied();
            first.unwrap_or(if self.is_empty() { 0 } else { self.medias() })
        };
        let start = first(rows.start);
        start..first(rows.end).max(start)
    }

    /// The cells of a row, from left to right, their edges on whole units. None for a row
    /// past the last.
    pub fn cells(&self, row: usize) -> Vec<RowCell> {
        let positions = self.positions(row..row.saturating_add(1));
        let shapes = match self.shapes.get(positions.clone()) {
            Some(shapes) if !shapes.is_empty() => shapes,
            _ => return Vec::new(),
        };
        let own: f32 = shapes.iter().map(|s| cell_shape(*s) * self.height).sum();
        let gaps = self.gap * shapes.len().saturating_sub(1) as f32;
        let mut fill = (self.width - gaps) / own;
        if positions.end == self.medias() {
            fill = fill.min(1.);
        }
        let mut x = 0.;
        (positions.zip(shapes))
            .map(|(position, shape)| {
                let left: f32 = x;
                let right = left + cell_shape(*shape) * self.height * fill;
                x = right + self.gap;
                RowCell {
                    position,
                    x: left.round(),
                    width: (right.round() - left.round()).max(1.),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(shapes: &[f32], width: f32) -> MediaRows {
        MediaRows::new(shapes.into(), width, 200., 2.)
    }

    /// Shapes of photos and videos, some without a sense.
    fn mixed(count: usize) -> Vec<f32> {
        let some = [
            1.333, 0.75, 1.778, 0.562, 1., 1.5, 4.2, 0.1, 0.667, 1.333, 1.333, 0.75, 0.462,
        ];
        let mut seed = 7_usize;
        (0..count)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345) % (1 << 31);
                some[(seed >> 8) % some.len()]
            })
            .collect()
    }

    #[test]
    fn every_media_has_its_place_in_rows_that_fill_the_width() {
        let shapes = mixed(5_000);
        for width in [150., 360., 811., 1_280., 2_560.] {
            let rows = rows(&shapes, width);
            let mut next = 0;
            for row in 0..rows.len() {
                let cells = rows.cells(row);
                assert_eq!(rows.positions(row..row + 1), next..next + cells.len());
                let mut x = 0.;
                for cell in &cells {
                    assert_eq!((cell.position, rows.row_of(next)), (next, row));
                    assert!((cell.x - x).abs() <= 1., "{cells:?}");
                    x = cell.x + cell.width + 2.;
                    next += 1;
                }
                if row + 1 < rows.len() {
                    assert!((x - 2. - width).abs() <= 1., "{width} {cells:?}");
                } else {
                    assert!(x - 2. <= width + 1., "{width} {cells:?}");
                }
            }
            assert_eq!(next, shapes.len());
            assert_eq!(rows.positions(0..rows.len() + 9), 0..shapes.len());
        }
    }

    /// The cut is what the rows of one height cost: small on a window's width.
    #[test]
    fn cells_stay_near_the_shape_of_their_media() {
        let shapes = mixed(5_000);
        let rows = rows(&shapes, 1_280.);
        let mut total = 0.;
        for row in 0..rows.len() - 1 {
            for cell in rows.cells(row) {
                let own = cell_shape(shapes[cell.position]) * 200.;
                let change = (cell.width / own).ln().abs();
                assert!(change < 0.26, "{} for {own}", cell.width);
                total += change;
            }
        }
        assert!(total / (shapes.len() as f32) < 0.09, "{total}");
    }

    #[test]
    fn the_last_row_is_not_widened() {
        let rows = rows(&[1., 1.5], 2_000.);
        let cells = rows.cells(0);
        assert_eq!((cells[0].x, cells[0].width), (0., 200.));
        assert_eq!((cells[1].x, cells[1].width), (202., 300.));
        assert_eq!(rows.cells(1), []);
    }

    #[test]
    fn a_grid_without_medias_or_width_has_no_row() {
        for rows in [
            rows(&[], 800.),
            rows(&[1., 2.], 0.),
            rows(&[1.], f32::NAN),
            rows(&[1.], f32::INFINITY),
            MediaRows::new([1.].into(), 800., f32::INFINITY, 2.),
            MediaRows::default(),
        ] {
            assert!(rows.is_empty());
            assert_eq!(rows.positions(0..3), 0..0);
            assert_eq!((rows.row_of(5), rows.cells(0)), (0, Vec::new()));
            assert_eq!(rows.cells(usize::MAX), []);
        }
        // A shape without a sense is a square; one alone wider than the grid fits it.
        let odd = rows(&[f32::NAN, 1.], 100.);
        assert_eq!(odd.len(), 2);
        assert_eq!(odd.cells(0)[0].width, 100.);
        assert_eq!(odd.cells(usize::MAX), []);
    }

    #[test]
    fn no_gap_pushes_a_media_out_of_the_width() {
        for gap in [f32::NAN, f32::INFINITY, -250.] {
            let rows = MediaRows::new([1.; 4].into(), 800., 200., gap);
            let cells = rows.cells(0);
            let places: Vec<_> = cells.iter().map(|c| (c.x, c.width)).collect();
            assert_eq!(
                places,
                [(0., 200.), (200., 200.), (400., 200.), (600., 200.)]
            );
        }
        // Gaps as wide as the grid: a media in each row.
        for (height, gap) in [(5., 100.), (0.2, 100.), (5., 99.5)] {
            let rows = MediaRows::new([0.6; 6].into(), 100., height, gap);
            assert_eq!(rows.len(), 6);
        }
        for (height, gap) in [(0.2, 60.), (5., 30.)] {
            let rows = MediaRows::new([1.; 60].into(), 100., height, gap);
            for row in 0..rows.len() {
                let last = rows.cells(row).pop().unwrap();
                assert!(last.x + last.width <= 101., "{last:?}");
            }
        }
    }
}
