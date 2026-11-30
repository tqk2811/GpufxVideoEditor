//! The fixed bands of the main window. The panels between them are docked; see `dock`.

use egui::{Pos2, Rect, Vec2};

pub const GAP: f32 = 6.0;
pub const TOP_BAR_HEIGHT: f32 = 46.0;
pub const STATUS_HEIGHT: f32 = 22.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bands {
    pub top_bar: Rect,
    /// Where the docked panels go.
    pub body: Rect,
    pub status: Rect,
}

/// Divides a window of `size` points.
pub fn bands(size: Vec2) -> Bands {
    let width = size.x.max(0.0);
    let height = size.y.max(0.0);
    let top_bar = Rect::from_min_size(Pos2::ZERO, Vec2::new(width, TOP_BAR_HEIGHT.min(height)));
    let status_top = (height - STATUS_HEIGHT).max(top_bar.bottom());
    let status = Rect::from_min_max(Pos2::new(0.0, status_top), Pos2::new(width, height));
    let body_bottom = (status_top - GAP).max(top_bar.bottom());
    let body = Rect::from_min_max(Pos2::new(GAP.min(width / 2.0), top_bar.bottom()), Pos2::new((width - GAP).max(width / 2.0), body_bottom));
    Bands { top_bar, body, status }
}

/// How many thumbnails fit in a row `width` wide with cells at least `cell` wide.
pub fn grid_columns(width: f32, cell: f32, spacing: f32) -> usize {
    (((width + spacing) / (cell + spacing)).floor() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bands_never_overlap_at_any_window_size() {
        for size in [(1920.0, 1080.0), (1280.0, 720.0), (640.0, 400.0), (50.0, 30.0), (0.0, 0.0)] {
            let b = bands(Vec2::new(size.0, size.1));
            assert!(b.top_bar.bottom() <= b.body.top() && b.body.bottom() <= b.status.top(), "{b:?}");
            assert!(b.body.width() >= 0.0 && b.body.height() >= 0.0, "{b:?}");
        }
    }

    #[test]
    fn the_usual_window_gives_the_body_most_of_the_room() {
        let b = bands(Vec2::new(1280.0, 720.0));
        assert_eq!(b.body, Rect::from_min_max(Pos2::new(GAP, TOP_BAR_HEIGHT), Pos2::new(1280.0 - GAP, 720.0 - STATUS_HEIGHT - GAP)));
    }

    #[test]
    fn the_grid_fits_whole_cells_only() {
        assert_eq!(grid_columns(400.0, 120.0, 8.0), 3);
        assert_eq!(grid_columns(120.0, 120.0, 8.0), 1);
        assert_eq!(grid_columns(30.0, 120.0, 8.0), 1, "never no column");
    }
}
