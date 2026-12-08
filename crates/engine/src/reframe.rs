//! Auto reframe: turns a landscape clip into a narrower frame (9:16, 1:1, 4:5) that follows the
//! object of one of its motion tracks. The crop window keeps the target shape, as large as fits in
//! the source, and moves along a smoothed path with a dead zone, never past the source edges. The
//! result is written as keyframes of the clip's X, Y and Width, so it can be edited by hand.

use crate::edit::{clip_mut, clip_of, finish, unlocked, EditError};
use crate::keyframe::{ClipProperty, Easing, Keyframe, MAX_KEYFRAMES};
use crate::project::{ClipPlacement, Project, MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_WIDTH, MIN_PLACEMENT_WIDTH};
use crate::render::ClipKey;
use crate::time::{Time, TICKS_PER_SECOND};

/// How the crop window follows the object.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReframeOptions {
    /// Width over height of the crop window.
    pub target_aspect: f64,
    /// Time constant of the smoothing, in seconds. 0 follows the dead zone exactly.
    pub smoothing: f64,
    /// Half the size of the dead zone, in parts of the crop window: an object that moves less
    /// than this from the middle of the window does not move it.
    pub dead_zone: f64,
    /// Largest distance, in parts of the source, the simplified path may leave the computed one.
    pub tolerance: f64,
}

impl ReframeOptions {
    /// The defaults for a target shape: 0.5 s smoothing, a dead zone of a tenth of the window
    /// each side, keyframes within 0.2% of the source of the computed path.
    pub fn new(target_aspect: f64) -> Self {
        Self { target_aspect, smoothing: 0.5, dead_zone: 0.1, tolerance: 0.002 }
    }
}

/// The size of the largest crop window of `target_aspect` in a source of `source_aspect`, in
/// parts of the source width and height.
pub fn crop_size(source_aspect: f64, target_aspect: f64) -> [f64; 2] {
    if target_aspect < source_aspect {
        [target_aspect / source_aspect, 1.0]
    } else {
        [1.0, source_aspect / target_aspect]
    }
}

/// The middles of the crop window, one per frame `frame_seconds` apart, for an object at
/// `subject` (parts of the source; `None` where the track has nothing, which holds the nearest
/// known place). `size` is the window size from [`crop_size`]. `None` when no frame is known.
///
/// Each axis: the window first moves only as far as needed to keep the object inside the dead
/// zone, then that path is smoothed forwards and backwards (so it does not lag), then clamped so
/// the window stays inside the source.
pub fn crop_path(subject: &[Option<[f64; 2]>], frame_seconds: f64, size: [f64; 2], options: &ReframeOptions) -> Option<Vec<[f64; 2]>> {
    let first = subject.iter().flatten().next().copied()?;
    let mut held = Vec::with_capacity(subject.len());
    let mut last = first;
    for point in subject {
        if let Some(point) = point.filter(|p| p[0].is_finite() && p[1].is_finite()) {
            last = point;
        }
        held.push(last);
    }
    let alpha = if options.smoothing > 0.0 { 1.0 - (-frame_seconds / options.smoothing).exp() } else { 1.0 };
    let mut path = vec![[0.0; 2]; held.len()];
    for axis in 0..2 {
        let half = size[axis] / 2.0;
        let clamp = |v: f64| if half >= 0.5 { 0.5 } else { v.clamp(half, 1.0 - half) };
        let zone = (options.dead_zone.max(0.0) * size[axis]).min(half);
        // Dead zone, on the clamped object: a window at an edge does not wait for the object to
        // come back through the whole zone.
        let mut camera = clamp(held[0][axis]);
        let mut target: Vec<f64> = Vec::with_capacity(held.len());
        for point in &held {
            let object = clamp(point[axis]);
            if object > camera + zone {
                camera = object - zone;
            } else if object < camera - zone {
                camera = object + zone;
            }
            target.push(camera);
        }
        // Forward then backward exponential smoothing: no lag, no overshoot.
        for i in 1..target.len() {
            target[i] = target[i - 1] + (target[i] - target[i - 1]) * alpha;
        }
        for i in (0..target.len().saturating_sub(1)).rev() {
            target[i] = target[i + 1] + (target[i] - target[i + 1]) * alpha;
        }
        for (slot, value) in path.iter_mut().zip(target) {
            slot[axis] = clamp(value);
        }
    }
    Some(path)
}

/// The indices of `path` kept by Ramer-Douglas-Peucker with frames evenly spaced: a point goes
/// when the straight line between the kept points around it passes within `tolerance` of it on
/// both axes. The first and last always stay.
pub fn simplify_path(path: &[[f64; 2]], tolerance: f64) -> Vec<usize> {
    if path.len() <= 2 {
        return (0..path.len()).collect();
    }
    let mut keep = vec![false; path.len()];
    keep[0] = true;
    keep[path.len() - 1] = true;
    let mut spans = vec![(0, path.len() - 1)];
    while let Some((from, to)) = spans.pop() {
        let mut worst = (0.0, from);
        for i in from + 1..to {
            let along = (i - from) as f64 / (to - from) as f64;
            let error = (0..2).map(|axis| (path[from][axis] + (path[to][axis] - path[from][axis]) * along - path[i][axis]).abs()).fold(0.0, f64::max);
            if error > worst.0 {
                worst = (error, i);
            }
        }
        if worst.0 > tolerance {
            keep[worst.1] = true;
            spans.push((from, worst.1));
            spans.push((worst.1, to));
        }
    }
    (0..path.len()).filter(|i| keep[*i]).collect()
}

/// Where a picture of `source_aspect` stands (top-left and width, in parts of an output frame of
/// `output_aspect`) so that the crop window of `size` with its middle at `middle` fills the largest
/// box of `target_aspect` in the middle of the frame (the whole frame when the two shapes match).
pub fn placement_for(middle: [f64; 2], size: [f64; 2], output_aspect: f64, target_aspect: f64) -> ClipPlacement {
    let (box_w, box_h) = if target_aspect < output_aspect { (target_aspect / output_aspect, 1.0) } else { (1.0, output_aspect / target_aspect) };
    let (box_x, box_y) = ((1.0 - box_w) / 2.0, (1.0 - box_h) / 2.0);
    let width = box_w / size[0];
    let height = box_h / size[1];
    let left = middle[0] - size[0] / 2.0;
    let top = middle[1] - size[1] / 2.0;
    ClipPlacement { x: box_x - left * width, y: box_y - top * height, width }
}

/// An output size of `aspect` whose short side is the short side of `width` x `height`: a
/// 1920x1080 project becomes 1080x1920 for 9:16, 1080x1080 for 1:1, 1080x1350 for 4:5. Sides are
/// even, as encoders want.
pub fn output_size_for(width: u32, height: u32, aspect: f64) -> (u32, u32) {
    let short = width.min(height).max(2) as f64;
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    if aspect <= 1.0 {
        (even(short), even(short / aspect))
    } else {
        (even(short * aspect), even(short))
    }
}

/// Reframes clip `key` to follow motion track `track_id`, which must be of the clip's source: X,
/// Y and Width keyframes at the output frames the simplified path keeps replace the clip's own,
/// its place is set to the first of them, and a lock goes (it would move the picture again).
/// `output_size`, when given, first becomes the size of the output. One command: one undo step.
pub fn auto_reframe(project: &Project, key: ClipKey, track_id: u32, options: &ReframeOptions, output_size: Option<(u32, u32)>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    let track = project.motion_track(track_id).filter(|track| track.media_path == clip.source).ok_or(EditError::MotionTrackNotFound { id: track_id })?;
    let mut next = project.clone();
    if let Some((width, height)) = output_size {
        next.output.width = width;
        next.output.height = height;
    }
    let output_aspect = f64::from(next.output.width) / f64::from(next.output.height.max(1));
    let rate = next.output.frame_rate;
    let first = rate.frame_at(clip.start).max(0);
    let end = clip.start.saturating_add(clip.duration);
    let count = (rate.frames_before(end) - first).max(1);
    let offsets: Vec<Time> = (0..count).filter_map(|i| rate.frame_start(first + i)).map(|t| t.max(clip.start).saturating_sub(clip.start)).collect();
    let subject: Vec<Option<[f64; 2]>> = offsets.iter().map(|offset| track.point_at(clip.source_time_at(*offset), 0.0).map(|p| [p.cx, p.cy])).collect();
    let frame_seconds = rate.frame_duration().ticks() as f64 / TICKS_PER_SECOND as f64;
    let size = crop_size(track.aspect, options.target_aspect);
    let path = crop_path(&subject, frame_seconds, size, options).ok_or(EditError::MotionTrackNotFound { id: track_id })?;
    let mut tolerance = options.tolerance.max(1e-6);
    let mut kept = simplify_path(&path, tolerance);
    while kept.len() > MAX_KEYFRAMES {
        tolerance *= 2.0;
        kept = simplify_path(&path, tolerance);
    }
    let mut keys: [Vec<Keyframe>; 3] = Default::default();
    for index in kept {
        let placed = placement_for(path[index], size, output_aspect, options.target_aspect);
        let values = [placed.x.clamp(-MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_OFFSET), placed.y.clamp(-MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_OFFSET), placed.width.clamp(MIN_PLACEMENT_WIDTH, MAX_PLACEMENT_WIDTH)];
        for (list, value) in keys.iter_mut().zip(values) {
            list.push(Keyframe { at: offsets[index], value, easing: Easing::Linear });
        }
    }
    let target = clip_mut(&mut next, key)?;
    target.placement = Some(ClipPlacement { x: keys[0][0].value, y: keys[1][0].value, width: keys[2][0].value });
    let [x, y, width] = keys;
    target.motion.keyframes.insert(ClipProperty::X, x);
    target.motion.keyframes.insert(ClipProperty::Y, y);
    target.motion.keyframes.insert(ClipProperty::Width, width);
    target.lock = None;
    finish(project, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f64 = 16.0 / 9.0;
    const TALL: f64 = 9.0 / 16.0;

    fn still_options() -> ReframeOptions {
        ReframeOptions { smoothing: 0.0, ..ReframeOptions::new(TALL) }
    }

    #[test]
    fn the_window_is_as_large_as_fits() {
        let [w, h] = crop_size(WIDE, TALL);
        assert!((w - 0.31640625).abs() < 1e-9 && h == 1.0);
        let [w, h] = crop_size(TALL, 1.0);
        assert!(w == 1.0 && (h - TALL).abs() < 1e-9);
    }

    #[test]
    fn the_window_stays_inside_the_source() {
        let size = crop_size(WIDE, TALL);
        let subject = vec![Some([0.0, 0.5]), Some([1.0, 0.1]), Some([0.5, 0.9])];
        let path = crop_path(&subject, 1.0 / 30.0, size, &ReframeOptions { dead_zone: 0.0, ..still_options() }).unwrap();
        assert!((path[0][0] - size[0] / 2.0).abs() < 1e-9);
        assert!((path[1][0] - (1.0 - size[0] / 2.0)).abs() < 1e-9);
        // The window is the full height, so it never moves up or down.
        assert!(path.iter().all(|p| p[1] == 0.5));
    }

    #[test]
    fn a_small_move_inside_the_dead_zone_does_not_move_the_window() {
        let size = crop_size(WIDE, TALL);
        let zone = 0.1 * size[0];
        let subject: Vec<_> = (0..30).map(|i| Some([0.5 + zone * 0.9 * (i as f64).sin(), 0.5])).collect();
        let path = crop_path(&subject, 1.0 / 30.0, size, &still_options()).unwrap();
        assert!(path.iter().all(|p| (p[0] - path[0][0]).abs() < 1e-12));
        // Past the zone it follows, keeping the object at the zone's edge.
        let moved = crop_path(&[Some([0.5, 0.5]), Some([0.7, 0.5])], 1.0 / 30.0, size, &still_options()).unwrap();
        assert!((moved[1][0] - (0.7 - zone)).abs() < 1e-9);
    }

    #[test]
    fn smoothing_spreads_a_jump_without_overshoot() {
        let size = crop_size(WIDE, TALL);
        let subject: Vec<_> = (0..60).map(|i| Some([if i < 30 { 0.3 } else { 0.7 }, 0.5])).collect();
        let options = ReframeOptions { dead_zone: 0.0, ..ReframeOptions::new(TALL) };
        let path = crop_path(&subject, 1.0 / 30.0, size, &options).unwrap();
        // Rises steadily, starts before the jump (no lag), never beyond the two places.
        assert!(path.windows(2).all(|w| w[1][0] >= w[0][0] - 1e-12));
        assert!(path[29][0] > 0.3 + 0.05 && path[30][0] < 0.7 - 0.05);
        assert!(path.iter().all(|p| p[0] >= 0.3 - 1e-9 && p[0] <= 0.7 + 1e-9));
    }

    #[test]
    fn missing_frames_hold_the_nearest_known_place() {
        let size = crop_size(WIDE, TALL);
        let path = crop_path(&[None, Some([0.6, 0.5]), None], 1.0 / 30.0, size, &ReframeOptions { dead_zone: 0.0, ..still_options() }).unwrap();
        assert!(path.iter().all(|p| (p[0] - 0.6).abs() < 1e-9));
        assert!(crop_path(&[None, None], 1.0 / 30.0, size, &still_options()).is_none());
    }

    #[test]
    fn simplifying_keeps_the_corners_of_the_path() {
        let path: Vec<[f64; 2]> = (0..21).map(|i| [if i <= 10 { i as f64 * 0.01 } else { 0.1 }, 0.5]).collect();
        assert_eq!(simplify_path(&path, 0.001), vec![0, 10, 20]);
        let wobble: Vec<[f64; 2]> = (0..50).map(|i| [0.5 + 0.0005 * (i % 2) as f64, 0.5]).collect();
        assert_eq!(simplify_path(&wobble, 0.002), vec![0, 49]);
    }

    #[test]
    fn the_window_fills_the_frame_or_the_middle_box() {
        let size = crop_size(WIDE, TALL);
        let placed = placement_for([0.5, 0.5], size, TALL, TALL);
        assert!((placed.width - 1.0 / size[0]).abs() < 1e-9);
        assert!((placed.x + (0.5 - size[0] / 2.0) * placed.width).abs() < 1e-9);
        assert!(placed.y.abs() < 1e-9);
        // In a landscape frame the window lands in a 9:16 box in the middle.
        let placed = placement_for([size[0] / 2.0, 0.5], size, WIDE, TALL);
        let box_w = TALL / WIDE;
        assert!((placed.x - (1.0 - box_w) / 2.0).abs() < 1e-9);
        assert!((placed.width * size[0] - box_w).abs() < 1e-9);
    }

    #[test]
    fn output_sizes_keep_the_short_side() {
        assert_eq!(output_size_for(1920, 1080, TALL), (1080, 1920));
        assert_eq!(output_size_for(1920, 1080, 1.0), (1080, 1080));
        assert_eq!(output_size_for(1920, 1080, 4.0 / 5.0), (1080, 1350));
    }
}
