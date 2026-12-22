//! Camera motion for video stabilization (see [`crate::stabilize`]): how the whole picture moves
//! from frame to frame. Corners spread over the frame are followed by the pyramidal Lucas-Kanade
//! flow, checked forwards and backwards, and one similarity (move, uniform scale, turn) is fitted to
//! them with RANSAC, so what moves on its own in the scene (people, cars) is left out as long as
//! most of the picture is background. The steps are chained into the path of the first frame's
//! picture, the box of [`TrackStep`]: the whole frame, moved, scaled and turned.
//!
//! A frame where too few corners agree (dark, blurred, a cut) counts as a still camera with no
//! confidence; the run is never lost, so one bad stretch does not end the analysis of a file.

use super::flow::{self, FlowOptions};
use super::image::{GrayImage, Pyramid};
use super::similarity::{self, Similarity};
use super::{features, StepTracker, TrackBox, TrackStep};

/// How the camera motion is measured. The defaults suit frames a few hundred pixels high.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraOptions {
    /// Pyramid levels, the picture itself included.
    pub levels: usize,
    /// The most corners followed in one step.
    pub max_corners: usize,
    /// Part of each side left out around the frame (black bars, a burned in logo near the edge).
    pub border: f64,
    /// Fewer agreeing corners than this and the step is not trusted.
    pub min_points: usize,
    pub flow: FlowOptions,
    /// A corner more than this many pixels off the fitted transform does not agree with it.
    pub ransac_threshold: f64,
    pub ransac_iterations: usize,
    /// A corner followed forwards then backwards that lands farther than this (pixels) is dropped.
    pub round_trip: f32,
}

impl Default for CameraOptions {
    fn default() -> Self {
        Self { levels: 4, max_corners: 200, border: 0.04, min_points: 8, flow: FlowOptions::default(), ransac_threshold: 1.0, ransac_iterations: 300, round_trip: 1.0 }
    }
}

/// Follows the camera from frame to frame.
pub struct CameraTracker {
    options: CameraOptions,
    previous: Pyramid,
    width: usize,
    height: usize,
    /// From the first frame's pixels to the current frame's.
    total: Similarity,
    /// The last step's transform, the guess for the next.
    last: Similarity,
}

impl CameraTracker {
    /// Starts at `first`, the reference frame.
    pub fn new(first: GrayImage, options: CameraOptions) -> Self {
        let (width, height) = (first.width, first.height);
        Self { options, previous: Pyramid::new(first, options.levels), width, height, total: Similarity::IDENTITY, last: Similarity::IDENTITY }
    }

    /// From the first frame's pixels to the current frame's (pixel centres at whole numbers).
    pub fn motion(&self) -> Similarity {
        self.total
    }

    /// The whole first frame as it stands in the current one.
    fn area(&self) -> TrackBox {
        let (w, h) = (self.width as f64, self.height as f64);
        let [cx, cy] = self.total.apply([(w - 1.0) / 2.0, (h - 1.0) / 2.0]);
        let scale = self.total.scale();
        TrackBox { cx, cy, w: w * scale, h: h * scale, angle: self.total.angle() }
    }

    /// Measures the move into `frame`. A step that cannot be measured counts as no move.
    pub fn step(&mut self, frame: GrayImage) -> TrackStep {
        let next = Pyramid::new(frame, self.options.levels);
        let (step, confidence) = self.measure(&next).unwrap_or((Similarity::IDENTITY, 0.0));
        self.total = compose(&step, &self.total);
        self.last = step;
        self.previous = next;
        TrackStep { area: self.area(), confidence, lost: false, recovered: false, quad: None }
    }

    /// The transform from the previous frame's pixels to `next`'s and the part of the corners
    /// that agreed with it; `None` when too few could be followed or agreed.
    fn measure(&self, next: &Pyramid) -> Option<(Similarity, f64)> {
        let options = &self.options;
        let (w, h) = (self.width as f32, self.height as f32);
        let (bx, by) = (w * options.border as f32, h * options.border as f32);
        let inside = |x: f32, y: f32| x >= bx && x <= w - 1.0 - bx && y >= by && y <= h - 1.0 - by;
        let spacing = (w.max(h) / 40.0).max(4.0);
        let corners = features::good_features(self.previous.base(), (0, 0, self.width as isize, self.height as isize), inside, options.max_corners, 0.01, spacing);
        if corners.len() < options.min_points {
            return None;
        }
        let mut pairs = Vec::with_capacity(corners.len());
        for corner in &corners {
            let start = [f64::from(corner[0]), f64::from(corner[1])];
            let guessed = self.last.apply(start);
            let guess = [guessed[0] as f32, guessed[1] as f32];
            let Some(found) = flow::track_point(&self.previous, next, *corner, guess, &options.flow) else { continue };
            let Some(back) = flow::track_point(next, &self.previous, found, *corner, &options.flow) else { continue };
            if (back[0] - corner[0]).hypot(back[1] - corner[1]) > options.round_trip {
                continue;
            }
            pairs.push((start, [f64::from(found[0]), f64::from(found[1])]));
        }
        if pairs.len() < options.min_points {
            return None;
        }
        let (model, mask) = similarity::ransac(&pairs, true, options.ransac_threshold, options.ransac_iterations)?;
        let agreeing = mask.iter().filter(|inside| **inside).count();
        if agreeing < options.min_points {
            return None;
        }
        let scale = model.scale();
        if !(scale.is_finite() && (0.8..=1.25).contains(&scale)) {
            return None;
        }
        Some((model, agreeing as f64 / corners.len() as f64))
    }
}

/// `f ∘ g`.
fn compose(f: &Similarity, g: &Similarity) -> Similarity {
    Similarity { a: f.a * g.a - f.b * g.b, b: f.a * g.b + f.b * g.a, tx: f.a * g.tx - f.b * g.ty + f.tx, ty: f.b * g.tx + f.a * g.ty + f.ty }
}

impl StepTracker<GrayImage> for CameraTracker {
    fn step(&mut self, frame: GrayImage) -> TrackStep {
        CameraTracker::step(self, frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A smooth random texture over the whole plane: value noise on a grid of `cell` pixels,
    /// two octaves.
    fn texture(x: f64, y: f64) -> f32 {
        fn hash(ix: i64, iy: i64) -> f64 {
            let mut h = (ix as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (iy as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
            h ^= h >> 31;
            h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h ^= h >> 29;
            (h % 10_000) as f64 / 10_000.0
        }
        fn noise(x: f64, y: f64, cell: f64) -> f64 {
            let (gx, gy) = (x / cell, y / cell);
            let (ix, iy) = (gx.floor() as i64, gy.floor() as i64);
            let (fx, fy) = (gx - gx.floor(), gy - gy.floor());
            let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
            let top = hash(ix, iy) * (1.0 - sx) + hash(ix + 1, iy) * sx;
            let bottom = hash(ix, iy + 1) * (1.0 - sx) + hash(ix + 1, iy + 1) * sx;
            top * (1.0 - sy) + bottom * sy
        }
        (0.6 * noise(x, y, 7.0) + 0.4 * noise(x, y, 19.0)) as f32
    }

    /// The camera of frame `k`: from the reference picture's pixels to frame `k`'s, a known shake
    /// on a slow pan, turned and scaled around the middle of a `width` x `height` frame.
    fn camera(k: usize, width: usize, height: usize) -> Similarity {
        let k = k as f64;
        let (dx, dy) = (3.0 * (k * 1.3).sin() + 0.6 * k, 2.0 * (k * 0.7).cos() - 2.0);
        let angle = (0.6 * (k * 0.9).sin()).to_radians();
        let scale = 1.0 + 0.006 * (k * 0.5).sin();
        let (a, b) = (scale * angle.cos(), scale * angle.sin());
        let (mx, my) = ((width as f64 - 1.0) / 2.0, (height as f64 - 1.0) / 2.0);
        Similarity { a, b, tx: mx - (a * mx - b * my) + dx, ty: my - (b * mx + a * my) + dy }
    }

    /// Frame `k`: pixel `q` shows the texture where the camera of frame `k` takes from, so a point
    /// of the reference picture is at `camera(k)` of it.
    fn frame(k: usize, width: usize, height: usize) -> GrayImage {
        let pose = camera(k, width, height);
        let length = pose.a * pose.a + pose.b * pose.b;
        let (ia, ib) = (pose.a / length, -pose.b / length);
        let mut data = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let (qx, qy) = (x as f64 - pose.tx, y as f64 - pose.ty);
                data.push(texture(ia * qx - ib * qy, ib * qx + ia * qy));
            }
        }
        GrayImage::new(width, height, data)
    }

    #[test]
    fn the_measured_path_follows_a_known_shake() {
        let (width, height) = (320, 180);
        let mut tracker = CameraTracker::new(frame(0, width, height), CameraOptions::default());
        let reference = [(width as f64 - 1.0) / 2.0, (height as f64 - 1.0) / 2.0];
        for k in 1..40 {
            let step = tracker.step(frame(k, width, height));
            assert!(!step.lost && step.confidence > 0.5, "frame {k}: {step:?}");
            let truth = camera(k, width, height);
            let measured = tracker.motion();
            let (want, got) = (truth.apply(reference), measured.apply(reference));
            assert!((want[0] - got[0]).hypot(want[1] - got[1]) < 0.5, "frame {k}: middle {got:?}, truth {want:?}");
            assert!((truth.angle() - measured.angle()).abs() < 0.1, "frame {k}: angle {} truth {}", measured.angle(), truth.angle());
            assert!((truth.scale() - measured.scale()).abs() < 0.002, "frame {k}: scale {} truth {}", measured.scale(), truth.scale());
            assert!((step.area.cx - got[0]).abs() < 1e-9 && (step.area.cy - got[1]).abs() < 1e-9);
        }
    }

    #[test]
    fn a_blank_frame_counts_as_a_still_camera_and_is_not_lost() {
        let (width, height) = (160, 90);
        let mut tracker = CameraTracker::new(frame(0, width, height), CameraOptions::default());
        let step = tracker.step(GrayImage::new(width, height, vec![0.5; width * height]));
        assert!(!step.lost);
        assert_eq!(step.confidence, 0.0);
        assert_eq!(tracker.motion(), Similarity::IDENTITY);
    }
}
