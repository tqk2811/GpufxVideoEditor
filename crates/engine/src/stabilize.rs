//! Video stabilization of a clip (see `docs/plans/plan-stabilization-vi.md`).
//!
//! The camera motion of a source file is a [`MotionTrack`] like any other: each sample says where
//! the whole picture of the first analysed frame (the reference) stands in the frame at its source
//! time, its middle (`cx`, `cy`), its size (`w` = `h`, the scale) and its turn (`angle`). The
//! analysis that makes it is [`crate::tracker::camera::CameraTracker`].
//!
//! A clip that stabilizes ([`ClipStabilize`]) is moved inside its own picture, at source time `s`,
//! by `W = M(s) ∘ C(s)⁻¹`: `C` the camera path of the track, `M` that path smoothed (a Gaussian over
//! source time) or, for a tripod, held at the clip's first source frame; then zoomed around the
//! middle of the picture to hide the edges this reveals. Nothing depends on what was drawn before,
//! so preview and export agree frame for frame.

use crate::project::{Clip, Project};
use crate::time::Time;
use crate::tracker::similarity::Similarity;
use crate::tracking::{gaussian_mean, smooth_reach, MotionTrack, MotionTrackKind, TrackPoint};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

/// The default smoothing, in seconds of source time (provisional).
pub const DEFAULT_STABILIZE_SMOOTH: f64 = 1.0;
/// The largest smoothing, in seconds of source time (provisional).
pub const MAX_STABILIZE_SMOOTH: f64 = 5.0;
/// The largest zoom of a stabilized picture, automatic or by hand (provisional).
pub const MAX_STABILIZE_ZOOM: f64 = 2.0;

/// How a video clip is stabilized.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClipStabilize {
    /// The motion track holding the camera motion of the clip's source.
    pub track_id: u32,
    /// Gaussian smoothing of the camera path, seconds of source time, 0 to
    /// [`MAX_STABILIZE_SMOOTH`]. 0 leaves the shake as it is. Ignored for a tripod.
    #[serde(default = "default_smooth")]
    pub smooth: f64,
    /// Hold the camera where it stood at the frame the clip shows first ([`stabilize_anchor`]), as
    /// on a tripod, instead of following its smoothed path.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tripod: bool,
    /// Scale of the stabilized picture around its middle, 1 to [`MAX_STABILIZE_ZOOM`], so the
    /// edges the correction reveals stay out of the picture.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub zoom: f64,
    /// `zoom` is worked out from the track ([`auto_zoom`]) whenever the settings or the track
    /// change, rather than set by hand.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub auto_zoom: bool,
}

fn default_smooth() -> f64 {
    DEFAULT_STABILIZE_SMOOTH
}

fn one() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_one(value: &f64) -> bool {
    *value == 1.0
}

impl ClipStabilize {
    /// Stabilization on track `track_id` with the default settings: the zoom automatic.
    pub fn new(track_id: u32) -> Self {
        Self { track_id, smooth: DEFAULT_STABILIZE_SMOOTH, tripod: false, zoom: 1.0, auto_zoom: true }
    }

    /// Why the settings cannot be used, apart from the track they name.
    pub fn problem(&self) -> Option<String> {
        if !(self.smooth.is_finite() && (0.0..=MAX_STABILIZE_SMOOTH).contains(&self.smooth)) {
            return Some(format!("smooth {} not from 0 to {MAX_STABILIZE_SMOOTH}", self.smooth));
        }
        if !(self.zoom.is_finite() && (1.0..=MAX_STABILIZE_ZOOM).contains(&self.zoom)) {
            return Some(format!("zoom {} not from 1 to {MAX_STABILIZE_ZOOM}", self.zoom));
        }
        None
    }
}

/// An affine map of the 0..1 space of a picture (x right, y down):
/// `x' = m[0] x + m[1] y + m[2]`, `y' = m[3] x + m[4] y + m[5]`. Point `p` of the picture as
/// decoded is drawn where the map takes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureWarp {
    pub m: [f64; 6],
}

impl PictureWarp {
    pub const IDENTITY: Self = Self { m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0] };

    pub fn apply(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let m = &self.m;
        [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]]
    }
}

/// `f ∘ g`.
fn after(f: &Similarity, g: &Similarity) -> Similarity {
    Similarity { a: f.a * g.a - f.b * g.b, b: f.a * g.b + f.b * g.a, tx: f.a * g.tx - f.b * g.ty + f.tx, ty: f.b * g.tx + f.a * g.ty + f.ty }
}

/// The inverse of `s`, `None` when it has no scale.
fn inverse(s: &Similarity) -> Option<Similarity> {
    let length = s.a * s.a + s.b * s.b;
    if !(length > 1.0e-18) {
        return None;
    }
    let (a, b) = (s.a / length, -s.b / length);
    Some(Similarity { a, b, tx: -(a * s.tx - b * s.ty), ty: -(b * s.tx + a * s.ty) })
}

/// The camera pose of `point`: where the reference picture lands, in pixels of a picture of
/// `aspect` (x from 0 to `aspect`, y from 0 to 1): turned and scaled around its middle, then its
/// middle put at the point's middle.
pub fn camera_pose(point: &TrackPoint, aspect: f64) -> Similarity {
    let scale = (point.w * point.h).max(0.0).sqrt();
    let (sine, cosine) = point.angle.to_radians().sin_cos();
    let (a, b) = (scale * cosine, scale * sine);
    let (mx, my) = (aspect / 2.0, 0.5);
    let (cx, cy) = (point.cx * aspect, point.cy);
    Similarity { a, b, tx: cx - (a * mx - b * my), ty: cy - (b * mx + a * my) }
}

/// The correction of the frame at source time `at`, in pixels of the track's picture (see
/// [`camera_pose`]), before the zoom: from where the camera put the picture to where the smoothed
/// (or held) camera would. `anchor` is the source time a tripod holds. The smoothing weighs each
/// sample by its confidence too, so a frame the analysis could not measure moves the path less.
/// `None` without samples.
pub fn correction(track: &MotionTrack, stabilize: &ClipStabilize, anchor: Time, at: Time) -> Option<Similarity> {
    let wanted = if stabilize.tripod { track.point_at(anchor, 0.0)? } else { track.weighted_point_at(at, stabilize.smooth, true)? };
    correction_to(track, wanted, at)
}

/// The correction at source time `at` that takes the camera to `wanted`.
fn correction_to(track: &MotionTrack, wanted: TrackPoint, at: Time) -> Option<Similarity> {
    let raw = track.point_at(at, 0.0)?;
    let aspect = track.aspect;
    Some(after(&camera_pose(&wanted, aspect), &inverse(&camera_pose(&raw, aspect))?))
}

/// `correction` zoomed `zoom` times around the middle of a picture of `aspect`, as a map of its
/// 0..1 space.
pub fn picture_warp(correction: &Similarity, zoom: f64, aspect: f64) -> PictureWarp {
    let (mx, my) = (aspect / 2.0, 0.5);
    let zoomed = Similarity { a: zoom * correction.a, b: zoom * correction.b, tx: zoom * correction.tx + (1.0 - zoom) * mx, ty: zoom * correction.ty + (1.0 - zoom) * my };
    let Similarity { a, b, tx, ty } = zoomed;
    PictureWarp { m: [a, -b / aspect, tx / aspect, b * aspect, a, ty] }
}

/// Whether the picture of `aspect` corrected by `correction` and zoomed `zoom` times still covers
/// every corner of its own frame.
fn covers(correction: &Similarity, zoom: f64, aspect: f64) -> bool {
    let Some(back) = inverse(correction) else { return false };
    let (mx, my) = (aspect / 2.0, 0.5);
    let slack = 1.0e-9;
    [[0.0, 0.0], [aspect, 0.0], [aspect, 1.0], [0.0, 1.0]].iter().all(|&[x, y]| {
        let shown = back.apply([mx + (x - mx) / zoom, my + (y - my) / zoom]);
        (-slack..=aspect + slack).contains(&shown[0]) && (-slack..=1.0 + slack).contains(&shown[1])
    })
}

/// What [`auto_zoom`] found: the zoom, and whether it hides the edges (false when even
/// [`MAX_STABILIZE_ZOOM`] leaves some showing, the zoom then being that).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomFit {
    pub zoom: f64,
    pub covered: bool,
}

/// The smallest zoom from 1 to [`MAX_STABILIZE_ZOOM`] at which the stabilized picture covers its
/// frame at every sample of `track` from source time `from` to `to` (and at those two), for the
/// settings of `stabilize`; [`MAX_STABILIZE_ZOOM`], not covered, when even that does not.
///
/// It runs after every edit for every stabilized clip (and for the warning of the inspector), so the answers are kept by what they depend
/// on (the samples the range reads, the settings, the range): an edit that changes none of that
/// costs a hash of those samples. The smoothed path is worked out in one sweep over them.
pub fn auto_zoom(track: &MotionTrack, stabilize: &ClipStabilize, anchor: Time, from: Time, to: Time) -> ZoomFit {
    auto_zoom_in(fits(), track, stabilize, anchor, from, to)
}

/// [`auto_zoom`] keeping its answers in `fits` (the tests give their own, so what others keep or
/// clear does not change what they count).
fn auto_zoom_in(fits: &Mutex<HashMap<u64, ZoomFit>>, track: &MotionTrack, stabilize: &ClipStabilize, anchor: Time, from: Time, to: Time) -> ZoomFit {
    let key = fit_key(track, stabilize, anchor, from, to);
    if let Some(fit) = fits.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
        return *fit;
    }
    let fit = work_out_zoom(track, stabilize, anchor, from, to);
    let mut kept = fits.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if kept.len() >= MAX_KEPT_FITS {
        kept.clear();
    }
    kept.insert(key, fit);
    fit
}

/// The most answers of [`auto_zoom`] kept at once.
const MAX_KEPT_FITS: usize = 256;

fn fits() -> &'static Mutex<HashMap<u64, ZoomFit>> {
    static FITS: OnceLock<Mutex<HashMap<u64, ZoomFit>>> = OnceLock::new();
    FITS.get_or_init(Default::default)
}

/// A hash of everything [`work_out_zoom`] reads: the settings, the times, the aspect and the
/// samples within the reach of the smoothing of the range, with one more on each side (which the
/// interpolation at its ends reads).
fn fit_key(track: &MotionTrack, stabilize: &ClipStabilize, anchor: Time, from: Time, to: Time) -> u64 {
    let samples = &track.samples;
    let reach = smooth_reach(stabilize.smooth).unwrap_or(Time::ZERO);
    let (first, last) = (from.min(anchor), to.max(anchor));
    let low = samples.partition_point(|s| s.source_time < first.saturating_sub(reach)).saturating_sub(1);
    let high = (samples.partition_point(|s| s.source_time <= last.saturating_add(reach)) + 1).min(samples.len());
    let mut hasher = DefaultHasher::new();
    (track.aspect.to_bits(), stabilize.smooth.to_bits(), stabilize.tripod, anchor, from, to).hash(&mut hasher);
    for s in &samples[low.min(high)..high] {
        (s.source_time, [s.cx, s.cy, s.w, s.h, s.angle, s.confidence].map(f64::to_bits)).hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
thread_local! {
    /// How many times [`work_out_zoom`] ran on this thread.
    static WORKED_OUT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`auto_zoom`] without the answers kept.
fn work_out_zoom(track: &MotionTrack, stabilize: &ClipStabilize, anchor: Time, from: Time, to: Time) -> ZoomFit {
    #[cfg(test)]
    WORKED_OUT.with(|count| count.set(count.get() + 1));
    let aspect = track.aspect;
    let samples = &track.samples;
    let mut times: Vec<Time> = samples.iter().map(|s| s.source_time).filter(|t| (from..=to).contains(t)).collect();
    times.push(from);
    times.push(to);
    times.sort_unstable();
    times.dedup();
    let held = if stabilize.tripod { track.point_at(anchor, 0.0) } else { None };
    let reach = smooth_reach(stabilize.smooth);
    // The window of each smoothed time only moves forward, so it is found in one sweep.
    let (mut low, mut high) = (0, 0);
    let mut needed: f64 = 1.0;
    for at in times {
        let wanted = match (held, reach) {
            (Some(held), _) => Some(held),
            (None, Some(reach)) => {
                while low < samples.len() && samples[low].source_time < at.saturating_sub(reach) {
                    low += 1;
                }
                high = high.max(low);
                while high < samples.len() && samples[high].source_time <= at.saturating_add(reach) {
                    high += 1;
                }
                gaussian_mean(&samples[low..high], at, stabilize.smooth, true).or_else(|| track.point_at(at, 0.0))
            }
            (None, None) => track.point_at(at, 0.0),
        };
        let Some(correction) = wanted.and_then(|wanted| correction_to(track, wanted, at)) else { continue };
        if covers(&correction, needed, aspect) {
            continue;
        }
        if !covers(&correction, MAX_STABILIZE_ZOOM, aspect) {
            return ZoomFit { zoom: MAX_STABILIZE_ZOOM, covered: false };
        }
        let (mut short, mut enough) = (needed, MAX_STABILIZE_ZOOM);
        for _ in 0..40 {
            let middle = (short + enough) / 2.0;
            if covers(&correction, middle, aspect) {
                enough = middle;
            } else {
                short = middle;
            }
        }
        needed = enough;
    }
    // A hair more, so rounding never shows a one pixel edge.
    ZoomFit { zoom: (needed * 1.0005).min(MAX_STABILIZE_ZOOM), covered: true }
}

impl Project {
    /// How the picture of `clip` is moved at source time `source_time` by its stabilization, `None`
    /// when it has none or its track cannot be read.
    pub fn stabilize_warp(&self, clip: &Clip, source_time: Time) -> Option<PictureWarp> {
        let stabilize = clip.stabilize?;
        let track = self.motion_track(stabilize.track_id).filter(|track| track.media_path == clip.source)?;
        let correction = correction(track, &stabilize, stabilize_anchor(clip), source_time)?;
        Some(picture_warp(&correction, stabilize.zoom, track.aspect))
    }

    /// Whether the stabilized picture of `clip` leaves some of its edges showing somewhere in the
    /// source range it plays: the zoom it has is less than the one that hides them, or none up to
    /// [`MAX_STABILIZE_ZOOM`] does. `None` when it does not stabilize or its track cannot be read.
    pub fn stabilize_edges_show(&self, clip: &Clip) -> Option<bool> {
        let stabilize = clip.stabilize?;
        let track = self.motion_track(stabilize.track_id).filter(|track| track.media_path == clip.source)?;
        let fit = auto_zoom(track, &stabilize, stabilize_anchor(clip), clip.source_in, clip.source_end());
        // The zoom found has a hair more than it needs (see [`work_out_zoom`]).
        Some(!fit.covered || stabilize.zoom * 1.0005 < fit.zoom - 1.0e-9)
    }

    /// Why the stabilization of the clip at (`track`, `clip`) cannot be used, if it cannot.
    pub fn stabilize_problem(&self, stabilize: &ClipStabilize, track: usize, clip: usize) -> Option<String> {
        if let Some(problem) = stabilize.problem() {
            return Some(problem);
        }
        let Some(own) = self.tracks.get(track).and_then(|t| t.clips.get(clip)) else {
            return Some(format!("no clip {clip} on track {track}"));
        };
        if own.is_still() {
            return Some("only a video clip can be stabilized".to_owned());
        }
        if own.follow.is_some() || own.lock.is_some() {
            return Some("a clip cannot both stabilize and follow or lock to a motion track".to_owned());
        }
        let Some(motion) = self.motion_track(stabilize.track_id) else {
            return Some(format!("no motion track {}", stabilize.track_id));
        };
        if motion.media_path != own.source {
            return Some(format!("motion track {} is of {}, not of the clip's source {}", stabilize.track_id, motion.media_path, own.source));
        }
        if motion.kind != MotionTrackKind::Camera {
            return Some(format!("motion track {} follows an object, not the camera", stabilize.track_id));
        }
        None
    }

    /// Works out again the zoom of every clip whose stabilization is automatic (see [`auto_zoom`]),
    /// over the source range it plays.
    pub(crate) fn refresh_stabilize_zoom(&mut self) {
        let motion_tracks = &self.motion_tracks;
        for clip in self.tracks.iter_mut().flat_map(|track| track.clips.iter_mut()) {
            refresh_zoom(clip, motion_tracks);
        }
    }
}

/// Works out again the zoom of `clip` when its stabilization is automatic, from its track among
/// `motion_tracks`, over the source range it plays.
pub(crate) fn refresh_zoom(clip: &mut Clip, motion_tracks: &[MotionTrack]) {
    refresh_zoom_in(fits(), clip, motion_tracks);
}

fn refresh_zoom_in(fits: &Mutex<HashMap<u64, ZoomFit>>, clip: &mut Clip, motion_tracks: &[MotionTrack]) {
    let (source, from, to, anchor) = (clip.source.clone(), clip.source_in, clip.source_end(), stabilize_anchor(clip));
    let Some(stabilize) = clip.stabilize.as_mut().filter(|s| s.auto_zoom) else { return };
    let Some(track) = motion_tracks.iter().find(|t| t.id == stabilize.track_id && t.media_path == source) else { return };
    stabilize.zoom = auto_zoom_in(fits, track, stabilize, anchor, from, to).zoom;
}

/// The source time a tripod holds the camera at: the frame the clip shows first on the timeline
/// (its last source frame when it plays backwards).
pub fn stabilize_anchor(clip: &Clip) -> Time {
    clip.source_time_at(Time::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracking::TrackSample;

    fn sample(seconds: f64, cx: f64, cy: f64, scale: f64, angle: f64) -> TrackSample {
        TrackSample { source_time: Time::from_ticks((seconds * 90_000.0) as i64), cx, cy, w: scale, h: scale, angle, confidence: 1.0, manual: false, quad: None }
    }

    fn track(samples: Vec<TrackSample>) -> MotionTrack {
        MotionTrack { kind: MotionTrackKind::Camera, id: 1, media_path: "a.mp4".into(), aspect: 16.0 / 9.0, samples }
    }

    #[test]
    fn a_still_camera_needs_no_correction() {
        let still = track((0..30).map(|i| sample(f64::from(i) / 30.0, 0.5, 0.5, 1.0, 0.0)).collect());
        let settings = ClipStabilize::new(1);
        let c = correction(&still, &settings, Time::ZERO, Time::from_ticks(45_000)).unwrap();
        assert!((c.a - 1.0).abs() < 1e-12 && c.b.abs() < 1e-12 && c.tx.abs() < 1e-12 && c.ty.abs() < 1e-12, "{c:?}");
        assert!((auto_zoom(&still, &settings, Time::ZERO, Time::ZERO, Time::from_ticks(90_000)).zoom - 1.0005).abs() < 1e-9);
    }

    #[test]
    fn a_tripod_puts_every_frame_back_where_the_first_was() {
        // The picture shakes right and turns; the tripod brings the content back to frame 0.
        let shaky = track(vec![sample(0.0, 0.5, 0.5, 1.0, 0.0), sample(1.0, 0.55, 0.48, 1.02, 2.0)]);
        let settings = ClipStabilize { tripod: true, ..ClipStabilize::new(1) };
        let at = Time::from_ticks(90_000);
        let c = correction(&shaky, &settings, Time::ZERO, at).unwrap();
        let aspect = shaky.aspect;
        // A point of the reference picture, where the camera shows it at 1 s, goes back to itself.
        let reference = [0.3 * aspect, 0.7];
        let shown = camera_pose(&shaky.point_at(at, 0.0).unwrap(), aspect).apply(reference);
        let back = c.apply(shown);
        assert!((back[0] - reference[0]).abs() < 1e-9 && (back[1] - reference[1]).abs() < 1e-9, "{back:?}");
        let zoom = auto_zoom(&shaky, &settings, Time::ZERO, Time::ZERO, at).zoom;
        assert!(zoom > 1.05 && zoom < MAX_STABILIZE_ZOOM, "{zoom}");
        let warp = picture_warp(&c, zoom, aspect);
        // The zoomed picture covers its frame: every corner of the frame shows some of it.
        let inverse_check = covers(&c, zoom, aspect);
        assert!(inverse_check);
        assert!(warp.m.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn smoothing_removes_a_fast_shake_but_keeps_a_slow_pan() {
        // A pan of 0.2 of the width over 4 s with a shake of 0.01 at 7.5 Hz.
        let samples = (0..120).map(|i| {
            let t = f64::from(i) / 30.0;
            let shake = if i % 4 < 2 { 0.01 } else { -0.01 };
            sample(t, 0.4 + 0.05 * t + shake, 0.5, 1.0, 0.0)
        });
        let shaky = track(samples.collect());
        let settings = ClipStabilize { smooth: 0.5, ..ClipStabilize::new(1) };
        let aspect = shaky.aspect;
        for i in 46..74 {
            let at = Time::from_ticks(i64::from(i) * 3000);
            let c = correction(&shaky, &settings, Time::ZERO, at).unwrap();
            let raw = shaky.point_at(at, 0.0).unwrap();
            // Where the middle of the reference ends up after the correction: on the pan, without the shake.
            let middle = c.apply([raw.cx * aspect, raw.cy]);
            let pan = (0.4 + 0.05 * f64::from(i) / 30.0) * aspect;
            assert!((middle[0] - pan).abs() < 0.002 * aspect, "frame {i}: {} vs {pan}", middle[0]);
        }
    }

    #[test]
    fn the_sweep_finds_the_zoom_that_reading_each_frame_needs() {
        // A long shaky walk with turns and confidence dips; the zoom found in one sweep covers
        // every frame as the renderer reads it, and only just.
        let samples = (0..900).map(|i| {
            let t = f64::from(i) / 30.0;
            let mut s = sample(t, 0.5 + 0.02 * (t * 7.0).sin(), 0.5 + 0.015 * (t * 5.0).cos(), 1.0 + 0.01 * (t * 3.0).sin(), 0.8 * (t * 4.0).sin());
            s.confidence = if i % 7 == 0 { 0.2 } else { 1.0 };
            s
        });
        let shaky = track(samples.collect());
        let aspect = shaky.aspect;
        for settings in [ClipStabilize { smooth: 0.7, ..ClipStabilize::new(1) }, ClipStabilize { tripod: true, ..ClipStabilize::new(1) }] {
            let (from, to) = (Time::from_ticks(90_000), Time::from_ticks(20 * 90_000));
            let fit = work_out_zoom(&shaky, &settings, from, from, to);
            assert!(fit.covered && fit.zoom > 1.0, "{fit:?}");
            let mut tightest = f64::MAX;
            for s in shaky.samples.iter().filter(|s| (from..=to).contains(&s.source_time)) {
                let c = correction(&shaky, &settings, from, s.source_time).unwrap();
                assert!(covers(&c, fit.zoom, aspect), "{:?}", s.source_time);
                tightest = tightest.min(fit.zoom - (1..=200).map(|k| 1.0 + f64::from(k) * 0.005).find(|z| covers(&c, *z, aspect)).unwrap_or(MAX_STABILIZE_ZOOM));
            }
            assert!(tightest < 0.01, "the zoom is larger than any frame needs: {tightest}");
        }
    }

    #[test]
    fn the_zoom_is_worked_out_again_only_when_what_it_reads_changes() {
        let samples = (0..300).map(|i| sample(f64::from(i) / 30.0, 0.5 + if i % 2 == 0 { 0.01 } else { -0.01 }, 0.5, 1.0, 0.0));
        let mut tracks = vec![track(samples.collect())];
        let mut clip = crate::project::tests_support::clip();
        clip.stabilize = Some(ClipStabilize { smooth: 0.37, ..ClipStabilize::new(1) });
        let fits = Mutex::new(HashMap::new());
        let refresh_zoom = |clip: &mut Clip, tracks: &[MotionTrack]| refresh_zoom_in(&fits, clip, tracks);
        let count = || WORKED_OUT.with(|count| count.get());
        let before = count();
        refresh_zoom(&mut clip, &tracks);
        assert_eq!(count(), before + 1);
        // The same clip, settings and track: the zoom is not worked out again.
        for _ in 0..5 {
            refresh_zoom(&mut clip, &tracks);
        }
        assert_eq!(count(), before + 1);
        // A sample far past the range read changes nothing either.
        tracks[0].samples.push(sample(60.0, 0.9, 0.5, 1.0, 0.0));
        refresh_zoom(&mut clip, &tracks);
        assert_eq!(count(), before + 1);
        // A sample inside it, the settings or the range do.
        tracks[0].samples[10].cx = 0.6;
        refresh_zoom(&mut clip, &tracks);
        assert_eq!(count(), before + 2);
        clip.stabilize = clip.stabilize.map(|s| ClipStabilize { smooth: 0.38, ..s });
        refresh_zoom(&mut clip, &tracks);
        assert_eq!(count(), before + 3);
        clip.duration = Time::from_ticks(45_000);
        refresh_zoom(&mut clip, &tracks);
        assert_eq!(count(), before + 4);
    }
}
