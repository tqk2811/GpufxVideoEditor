//! Object tracking data: the motion tracks of source files and what follows them.
//!
//! A [`MotionTrack`] is the path of one object through one source file, in the time and the
//! picture of that source, so a split, a trim, a new speed, playing backwards or a proxy keep every
//! clip of the file on it. An overlay ([`Follow`]) or the region of an effect ([`TrackLink`])
//! moves with it: the track is read through the clip that shows the object at each moment.
//!
//! Smoothing is applied when the track is read, never written into the samples: a Gaussian over
//! source time. It was chosen over One-Euro because it needs no state, so a frame looks the same
//! whatever was played or sought before it (preview and export agree).

use crate::keyframe::ClipTransform;
use crate::project::{Clip, Project};
use crate::time::{Time, TICKS_PER_SECOND};
use serde::{Deserialize, Serialize};

/// The most samples one track may have (an hour at 120 fps).
pub const MAX_TRACK_SAMPLES: usize = 432_000;
/// The largest smoothing of a follow, in seconds of source time.
pub const MAX_FOLLOW_SMOOTH: f64 = 2.0;
/// The largest offset of a follow, in parts of the frame.
pub const MAX_FOLLOW_OFFSET: f64 = 8.0;
/// The farthest a corner of a quad may lie, in parts of the picture (it may leave the picture).
pub const MAX_QUAD_COORDINATE: f64 = 8.0;

/// The path of one object through one source file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MotionTrack {
    /// Unique among the tracks of the project; what a [`TrackLink`] names.
    pub id: u32,
    /// The `source` of the clips that show the file.
    pub media_path: String,
    /// Width over height of the source picture as displayed (its rotation applied), the shape the
    /// sample coordinates are parts of.
    pub aspect: f64,
    /// Samples sorted by `source_time`, no two at the same time.
    #[serde(default)]
    pub samples: Vec<TrackSample>,
    /// What the track follows: an object, or the camera (the whole picture, for stabilization).
    /// Only the tracker of its kind may write it.
    #[serde(default, skip_serializing_if = "MotionTrackKind::is_object")]
    pub kind: MotionTrackKind,
}

/// What a [`MotionTrack`] follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionTrackKind {
    /// An object, followed by the object trackers.
    #[default]
    Object,
    /// The motion of the whole picture, measured by the camera tracker (see [`crate::stabilize`]).
    Camera,
}

impl MotionTrackKind {
    fn is_object(&self) -> bool {
        *self == Self::Object
    }

    /// The name used in the project file and by the agent.
    pub fn code(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Camera => "camera",
        }
    }
}

/// Where the object is at one moment of the source.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackSample {
    /// Time in the source file.
    pub source_time: Time,
    /// Middle of the object, in parts of the source picture width and height.
    pub cx: f64,
    pub cy: f64,
    /// Size of the object, in parts of the source picture width and height.
    pub w: f64,
    pub h: f64,
    /// Clockwise degrees.
    #[serde(default)]
    pub angle: f64,
    /// How sure the tracker was, 0 to 1. 1 when absent.
    #[serde(default = "full_confidence")]
    pub confidence: f64,
    /// Placed by the user rather than the tracker.
    #[serde(default, skip_serializing_if = "is_false")]
    pub manual: bool,
    /// The four corners of a flat object followed in perspective (a planar track), in parts of
    /// the source picture width and height, in the order top-left, top-right, bottom-right,
    /// bottom-left of the object. The box above then stands for them (see
    /// [`crate::tracker::planar::quad_box`]), so whatever reads only the box still works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quad: Option<Quad>,
}

/// Four corners (top-left, top-right, bottom-right, bottom-left), in parts of a picture.
pub type Quad = [[f64; 2]; 4];

impl TrackSample {
    /// Its corners in parts of the picture, for a picture of `aspect` (width over height): the
    /// quad, or the corners of the turned box.
    pub fn corners(&self, aspect: f64) -> Quad {
        if let Some(quad) = self.quad {
            return quad;
        }
        box_corners(self.cx, self.cy, self.w, self.h, self.angle, aspect)
    }

    /// The sample whose box stands for `quad` (parts of a picture of `aspect`), with the quad.
    pub fn from_quad(source_time: Time, quad: Quad, aspect: f64, confidence: f64, manual: bool) -> Self {
        let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.0 };
        let pixels = quad.map(|[x, y]| [x * aspect, y]);
        let area = crate::tracker::planar::quad_box(&pixels);
        Self { source_time, cx: area.cx / aspect, cy: area.cy, w: area.w / aspect, h: area.h, angle: area.angle, confidence, manual, quad: Some(quad) }
    }
}

/// The corners of a box (middle, size in parts of a picture of `aspect`, clockwise degrees) in the
/// order of a [`Quad`].
pub fn box_corners(cx: f64, cy: f64, w: f64, h: f64, angle: f64, aspect: f64) -> Quad {
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.0 };
    let area = crate::tracker::TrackBox { cx: cx * aspect, cy, w: w * aspect, h, angle };
    crate::tracker::planar::box_quad(&area).map(|[x, y]| [x / aspect, y])
}

fn full_confidence() -> f64 {
    1.0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Which track something follows and how.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackLink {
    /// The [`MotionTrack::id`] followed.
    pub track_id: u32,
    /// The source time at which the follower stands where it was placed: its own place is where it
    /// is at this moment, and it moves by how the object moved since.
    pub anchor_source_time: Time,
    /// Also grow and shrink with the object.
    #[serde(default, skip_serializing_if = "is_false")]
    pub follow_scale: bool,
    /// Also turn with the object.
    #[serde(default, skip_serializing_if = "is_false")]
    pub follow_rotation: bool,
    /// Gaussian smoothing of the track, in seconds of source time; 0 is off.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub smooth: f64,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

fn is_zero_pair(value: &[f64; 2]) -> bool {
    *value == [0.0, 0.0]
}

/// An overlay clip (sticker, text, image, censor region) that moves with a motion track seen
/// through another clip, the reference clip that shows the tracked file.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Follow {
    #[serde(flatten)]
    pub link: TrackLink,
    /// Track index of the reference clip.
    pub ref_track: usize,
    /// Clip index of the reference clip in its track.
    pub ref_clip: usize,
    /// Extra shift of the overlay, in parts of the frame width and height.
    #[serde(default, skip_serializing_if = "is_zero_pair")]
    pub offset: [f64; 2],
    /// Scale the distance from the object to the overlay, and `offset`, by how much the object
    /// grew since the anchor, so the overlay keeps its place on the object as it nears or goes
    /// away. Independent of `follow_scale` of the link, which scales the overlay's own size.
    #[serde(default, skip_serializing_if = "is_false")]
    pub follow_distance_scale: bool,
    /// Pin the overlay's four corners to the object's four corners in perspective (corner pin):
    /// the overlay is warped by the homography that takes the object's corners at the anchor to
    /// its corners now. Scale and rotation then come with it, whatever `follow_scale`,
    /// `follow_distance_scale` and `follow_rotation` say. A track without quads gives the corners of its turned box.
    #[serde(default, skip_serializing_if = "is_false")]
    pub perspective: bool,
}

/// The largest extra zoom of a lock.
pub const MAX_LOCK_ZOOM: f64 = 8.0;
/// The smallest extra zoom of a lock.
pub const MIN_LOCK_ZOOM: f64 = 0.1;

/// A video clip whose whole picture moves against a motion track of its own source ("lock to the
/// object", stabilize on a track): at every moment the picture is moved, and with `follow_scale`
/// and `follow_rotation` of [`TrackLink`] scaled and turned, so the object stands in the frame where
/// it stood at the anchor. The rest of the frame moves the other way; the edges it reveals show what
/// is under the clip (no automatic zoom: `zoom` is set by hand, provisional).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackLock {
    /// The track, of the clip's own source, and the anchor. `follow_scale` keeps the object's size,
    /// `follow_rotation` its angle; the position is always kept.
    #[serde(flatten)]
    pub link: TrackLink,
    /// Extra scale of the locked picture around the object, to hide the revealed edges; 1 is none.
    #[serde(default = "unit_zoom", skip_serializing_if = "is_unit")]
    pub zoom: f64,
    /// Hold the planar object's four corners where they stood at the anchor (inverse corner pin):
    /// the picture is warped by the homography from the corners now to the corners at the anchor,
    /// so the flat surface stays fixed on screen, scale, turn and perspective included, whatever
    /// `follow_scale` and `follow_rotation` say. The track must be planar.
    #[serde(default, skip_serializing_if = "is_false")]
    pub perspective: bool,
}

fn unit_zoom() -> f64 {
    1.0
}

fn is_unit(value: &f64) -> bool {
    *value == 1.0
}

impl TrackLock {
    /// A lock on track `track_id` at `anchor_source_time` that keeps only the position.
    pub fn new(track_id: u32, anchor_source_time: Time) -> Self {
        Self { link: TrackLink { track_id, anchor_source_time, follow_scale: false, follow_rotation: false, smooth: 0.0 }, zoom: 1.0, perspective: false }
    }
}

/// How a following picture moves at one moment, applied by [`ClipTransform::rect`]: its middle
/// keeps its place relative to the object, which went from `from` to `to` (parts of the frame) and
/// turned `rotation` clockwise degrees; the vector from the object to the picture grows `distance`
/// times and the picture itself `size` times.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FollowPose {
    pub from: [f64; 2],
    pub to: [f64; 2],
    pub distance: f64,
    pub size: f64,
    pub rotation: f64,
}

impl FollowPose {
    /// Where point `point` of the frame goes, for a frame of `aspect` (width over height).
    pub fn map(&self, point: [f64; 2], aspect: f64) -> [f64; 2] {
        let vx = (point[0] - self.from[0]) * aspect;
        let vy = point[1] - self.from[1];
        let (sine, cosine) = self.rotation.to_radians().sin_cos();
        let rx = (cosine * vx - sine * vy) * self.distance;
        let ry = (sine * vx + cosine * vy) * self.distance;
        [self.to[0] + rx / aspect, self.to[1] + ry]
    }

    /// The point of the frame that [`FollowPose::map`] takes to `point`: undoes the pose.
    pub fn unmap(&self, point: [f64; 2], aspect: f64) -> [f64; 2] {
        let scale = if self.distance.abs() > 1.0e-12 { self.distance } else { 1.0 };
        let vx = (point[0] - self.to[0]) * aspect / scale;
        let vy = (point[1] - self.to[1]) / scale;
        let (sine, cosine) = self.rotation.to_radians().sin_cos();
        let rx = cosine * vx + sine * vy;
        let ry = -sine * vx + cosine * vy;
        [self.from[0] + rx / aspect, self.from[1] + ry]
    }
}

/// The object at one moment: middle, size and angle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackPoint {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    pub angle: f64,
}

/// How far from the time read a Gaussian smoothing of `smooth` seconds reaches (three sigma),
/// `None` when it does not smooth.
pub(crate) fn smooth_reach(smooth: f64) -> Option<Time> {
    (smooth > 0.0 && smooth.is_finite()).then(|| Time::from_ticks((smooth * TICKS_PER_SECOND as f64 * 3.0).ceil() as i64))
}

/// The Gaussian mean of `samples` (those within [`smooth_reach`] of `at`) around source time `at`,
/// over `smooth` seconds; each weighted by its confidence too when `by_confidence` is true. `None`
/// when no weight is left.
pub(crate) fn gaussian_mean(samples: &[TrackSample], at: Time, smooth: f64, by_confidence: bool) -> Option<TrackPoint> {
    let sigma = smooth * TICKS_PER_SECOND as f64;
    let base = samples.first()?.angle;
    let mut sum = [0.0; 5];
    let mut total = 0.0;
    for sample in samples {
        let d = (sample.source_time.ticks() - at.ticks()) as f64 / sigma;
        let mut weight = (-0.5 * d * d).exp();
        if by_confidence {
            weight *= sample.confidence.clamp(0.0, 1.0);
        }
        let angle = base + wrap_degrees(sample.angle - base);
        for (slot, value) in sum.iter_mut().zip([sample.cx, sample.cy, sample.w, sample.h, angle]) {
            *slot += weight * value;
        }
        total += weight;
    }
    if !(total > 0.0) {
        return None;
    }
    let [cx, cy, w, h, angle] = sum.map(|value| value / total);
    Some(TrackPoint { cx, cy, w, h, angle })
}

impl MotionTrack {
    /// The object at source time `at`: interpolated between the samples around it (held at the ends),
    /// then smoothed over `smooth` seconds when that is above 0. `None` without samples.
    pub fn point_at(&self, at: Time, smooth: f64) -> Option<TrackPoint> {
        self.weighted_point_at(at, smooth, false)
    }

    /// [`Self::point_at`], each sample of the smoothing weighted by its confidence as well when
    /// `by_confidence` is true, so a frame the tracker was unsure of moves the result less.
    pub fn weighted_point_at(&self, at: Time, smooth: f64, by_confidence: bool) -> Option<TrackPoint> {
        let samples = &self.samples;
        if samples.is_empty() {
            return None;
        }
        if let Some(reach) = smooth_reach(smooth) {
            let low = samples.partition_point(|s| s.source_time < at.saturating_sub(reach));
            let high = samples.partition_point(|s| s.source_time <= at.saturating_add(reach));
            if let Some(point) = gaussian_mean(&samples[low..high], at, smooth, by_confidence) {
                return Some(point);
            }
        }
        Some(self.raw_point_at(at))
    }

    /// The object at source time `at`, interpolated between the samples around it (held at the
    /// ends), not smoothed. The track must have samples.
    pub(crate) fn raw_point_at(&self, at: Time) -> TrackPoint {
        let samples = &self.samples;
        let next = samples.partition_point(|s| s.source_time <= at);
        let point = |s: &TrackSample| TrackPoint { cx: s.cx, cy: s.cy, w: s.w, h: s.h, angle: s.angle };
        if next == 0 {
            return point(&samples[0]);
        }
        if next == samples.len() {
            return point(&samples[next - 1]);
        }
        let (a, b) = (&samples[next - 1], &samples[next]);
        let span = (b.source_time.ticks() - a.source_time.ticks()) as f64;
        let k = (at.ticks() - a.source_time.ticks()) as f64 / span;
        let lerp = |x: f64, y: f64| x + (y - x) * k;
        TrackPoint { cx: lerp(a.cx, b.cx), cy: lerp(a.cy, b.cy), w: lerp(a.w, b.w), h: lerp(a.h, b.h), angle: a.angle + wrap_degrees(b.angle - a.angle) * k }
    }

    /// Whether any sample has four corners (a planar track).
    pub fn is_planar(&self) -> bool {
        self.samples.iter().any(|sample| sample.quad.is_some())
    }

    /// The object's four corners at source time `at` (parts of the source picture): interpolated
    /// between the corners of the samples around it (held at the ends), then smoothed over `smooth`
    /// seconds when that is above 0, as [`Self::point_at`] does the box. `None` without samples.
    pub fn quad_at(&self, at: Time, smooth: f64) -> Option<Quad> {
        let samples = &self.samples;
        if samples.is_empty() {
            return None;
        }
        let corners = |s: &TrackSample| s.corners(self.aspect);
        if smooth > 0.0 && smooth.is_finite() {
            let sigma = smooth * TICKS_PER_SECOND as f64;
            let reach = Time::from_ticks((sigma * 3.0).ceil() as i64);
            let low = samples.partition_point(|s| s.source_time < at.saturating_sub(reach));
            let high = samples.partition_point(|s| s.source_time <= at.saturating_add(reach));
            if high > low {
                let mut sum = [[0.0; 2]; 4];
                let mut total = 0.0;
                for sample in &samples[low..high] {
                    let d = (sample.source_time.ticks() - at.ticks()) as f64 / sigma;
                    let weight = (-0.5 * d * d).exp();
                    for (slot, corner) in sum.iter_mut().zip(corners(sample)) {
                        slot[0] += weight * corner[0];
                        slot[1] += weight * corner[1];
                    }
                    total += weight;
                }
                if total > 0.0 {
                    return Some(self.unfolded(sum.map(|[x, y]| [x / total, y / total]), at));
                }
            }
        }
        let next = samples.partition_point(|s| s.source_time <= at);
        if next == 0 {
            return Some(corners(&samples[0]));
        }
        if next == samples.len() {
            return Some(corners(&samples[next - 1]));
        }
        let (a, b) = (&samples[next - 1], &samples[next]);
        let span = (b.source_time.ticks() - a.source_time.ticks()) as f64;
        let k = (at.ticks() - a.source_time.ticks()) as f64 / span;
        let (qa, qb) = (corners(a), corners(b));
        let mixed: Quad = std::array::from_fn(|i| [qa[i][0] + (qb[i][0] - qa[i][0]) * k, qa[i][1] + (qb[i][1] - qa[i][1]) * k]);
        Some(self.unfolded(mixed, at))
    }

    /// `quad`, or, when mixing samples folded it (no longer convex in the shape of the picture,
    /// which a corner pin cannot draw), the corners of the sample nearest `at`, which validation
    /// keeps convex. Holding them keeps a pin on screen instead of dropping back to the box.
    fn unfolded(&self, quad: Quad, at: Time) -> Quad {
        let square = quad.map(|[x, y]| [x * self.aspect, y]);
        if crate::tracker::homography::is_convex(&square) {
            return quad;
        }
        let next = self.samples.partition_point(|s| s.source_time <= at).min(self.samples.len() - 1);
        let before = next.saturating_sub(1);
        let nearest = if (at.ticks() - self.samples[before].source_time.ticks()).abs() <= (self.samples[next].source_time.ticks() - at.ticks()).abs() { before } else { next };
        self.samples[nearest].corners(self.aspect)
    }

    /// Adds `sample`, or replaces the one at the same source time, keeping the order.
    pub fn upsert(&mut self, sample: TrackSample) {
        match self.samples.binary_search_by_key(&sample.source_time, |s| s.source_time) {
            Ok(index) => self.samples[index] = sample,
            Err(index) => self.samples.insert(index, sample),
        }
    }

    /// Why the track cannot be used, if it cannot.
    pub fn problem(&self) -> Option<String> {
        if self.media_path.is_empty() {
            return Some("media_path is empty".to_owned());
        }
        if !(self.aspect.is_finite() && self.aspect > 0.0) {
            return Some(format!("aspect {} must be a positive number", self.aspect));
        }
        if self.samples.len() > MAX_TRACK_SAMPLES {
            return Some(format!("{} samples, at most {MAX_TRACK_SAMPLES}", self.samples.len()));
        }
        for (i, s) in self.samples.iter().enumerate() {
            if s.source_time < Time::ZERO {
                return Some(format!("sample {i}: negative source_time"));
            }
            if i > 0 && s.source_time <= self.samples[i - 1].source_time {
                return Some(format!("sample {i}: source_time not after the sample before"));
            }
            let finite = [s.cx, s.cy, s.w, s.h, s.angle].iter().all(|v| v.is_finite() && v.abs() <= 1.0e6);
            if !finite || s.w < 0.0 || s.h < 0.0 {
                return Some(format!("sample {i}: coordinates must be finite and the size not negative"));
            }
            if !(0.0..=1.0).contains(&s.confidence) {
                return Some(format!("sample {i}: confidence {} not from 0 to 1", s.confidence));
            }
            if let Some(quad) = &s.quad {
                if !quad.iter().flatten().all(|v| v.is_finite() && v.abs() <= MAX_QUAD_COORDINATE) {
                    return Some(format!("sample {i}: quad corners must be finite and within {MAX_QUAD_COORDINATE}"));
                }
                let pixels = quad.map(|[x, y]| [x * self.aspect, y]);
                if !crate::tracker::homography::is_convex(&pixels) {
                    return Some(format!("sample {i}: the quad must be convex with its corners in order, clockwise on screen (top-left, top-right, bottom-right, bottom-left)"));
                }
            }
        }
        None
    }
}

/// `degrees` brought into -180..180.
fn wrap_degrees(degrees: f64) -> f64 {
    (degrees + 180.0).rem_euclid(360.0) - 180.0
}

/// Below this size (parts of the frame height) an object is taken as gone, and a lock does not
/// scale by it.
const MIN_POSE_SIZE: f64 = 1.0e-6;

impl TrackLink {
    /// Why the link cannot be used, apart from the track it names.
    pub fn problem(&self) -> Option<String> {
        if self.anchor_source_time < Time::ZERO {
            return Some("negative anchor_source_time".to_owned());
        }
        if !(self.smooth.is_finite() && (0.0..=MAX_FOLLOW_SMOOTH).contains(&self.smooth)) {
            return Some(format!("smooth {} not from 0 to {MAX_FOLLOW_SMOOTH}", self.smooth));
        }
        None
    }
}

impl Project {
    /// The motion track with `id`.
    pub fn motion_track(&self, id: u32) -> Option<&MotionTrack> {
        self.motion_tracks.iter().find(|track| track.id == id)
    }

    /// The smallest id no motion track has.
    pub fn next_motion_track_id(&self) -> u32 {
        self.motion_tracks.iter().map(|track| track.id.saturating_add(1)).max().unwrap_or(1)
    }

    /// Why `follow` on the clip at (`track`, `clip`) cannot be used, if it cannot.
    pub fn follow_problem(&self, follow: &Follow, track: usize, clip: usize) -> Option<String> {
        if let Some(problem) = follow.link.problem() {
            return Some(problem);
        }
        if !follow.offset.iter().all(|v| v.is_finite() && v.abs() <= MAX_FOLLOW_OFFSET) {
            return Some(format!("offset must be finite and within {MAX_FOLLOW_OFFSET}"));
        }
        let Some(motion) = self.motion_track(follow.link.track_id) else {
            return Some(format!("no motion track {}", follow.link.track_id));
        };
        if (follow.ref_track, follow.ref_clip) == (track, clip) {
            return Some("a clip cannot follow itself".to_owned());
        }
        if self.tracks.get(track).and_then(|t| t.clips.get(clip)).is_some_and(|own| own.lock.is_some()) {
            return Some("a clip cannot both follow a track and lock to one".to_owned());
        }
        let Some(reference) = self.tracks.get(follow.ref_track).and_then(|t| t.clips.get(follow.ref_clip)) else {
            return Some(format!("no reference clip {} on track {}", follow.ref_clip, follow.ref_track));
        };
        if reference.source != motion.media_path {
            return Some(format!("the reference clip shows {}, not the tracked {}", reference.source, motion.media_path));
        }
        if reference.follow.is_some() {
            return Some(format!("the reference clip {} on track {} follows a track itself; a reference clip cannot follow", follow.ref_clip, follow.ref_track));
        }
        if !reference.plays_source(follow.link.anchor_source_time) {
            return Some("the reference clip does not show the anchor".to_owned());
        }
        None
    }

    /// Why `lock` on the clip at (`track`, `clip`) cannot be used, if it cannot.
    pub fn lock_problem(&self, lock: &TrackLock, track: usize, clip: usize) -> Option<String> {
        if let Some(problem) = lock.link.problem() {
            return Some(problem);
        }
        if !(lock.zoom.is_finite() && (MIN_LOCK_ZOOM..=MAX_LOCK_ZOOM).contains(&lock.zoom)) {
            return Some(format!("zoom {} not from {MIN_LOCK_ZOOM} to {MAX_LOCK_ZOOM}", lock.zoom));
        }
        let Some(motion) = self.motion_track(lock.link.track_id) else {
            return Some(format!("no motion track {}", lock.link.track_id));
        };
        let Some(own) = self.tracks.get(track).and_then(|t| t.clips.get(clip)) else {
            return Some(format!("no clip {clip} on track {track}"));
        };
        if own.source != motion.media_path {
            return Some(format!("motion track {} is of {}, not of the clip's source {}", lock.link.track_id, motion.media_path, own.source));
        }
        if own.follow.is_some() {
            return Some("a clip cannot both follow a track and lock to one".to_owned());
        }
        if lock.perspective && !motion.is_planar() {
            return Some(format!("motion track {} has no four corners, and a lock in perspective needs a planar track", lock.link.track_id));
        }
        None
    }

    /// The inverse corner pin of the locked clip `clip` of track `track` at timeline time `t`
    /// when its lock is in perspective: the homography, in parts of the output frame, that takes
    /// the object's four corners as the clip shows them now (its own place, keyframes and
    /// animations, without the lock) to where they stood at the anchor, then scales by the lock's
    /// zoom around the corners' middle. `None` without a lock in perspective, when the track cannot
    /// be read or the corners fix no map.
    pub fn lock_pin(&self, track: usize, clip: usize, t: Time) -> Option<crate::tracker::homography::Homography> {
        let lane = self.tracks.get(track)?;
        let own = lane.clips.get(clip)?;
        let lock = own.lock.filter(|lock| lock.perspective)?;
        let motion = self.motion_track(lock.link.track_id)?;
        let output_aspect = f64::from(self.output.width) / f64::from(self.output.height.max(1));
        let mapping = |transform: ClipTransform| FrameMapping { rect: transform.rect(output_aspect, motion.aspect), rotation: transform.rotation, output_aspect, pin: None };
        // The anchor side is the clip's own place and keyframes, as in [`Self::lock_pose`].
        let last = own.duration.saturating_sub(Time::from_ticks(1)).max(Time::ZERO);
        let anchor_offset = own.timeline_time_of(lock.link.anchor_source_time).saturating_sub(own.start).clamp(Time::ZERO, last);
        let anchor_mapping = mapping(own.transform_at(anchor_offset));
        let to = motion.quad_at(lock.link.anchor_source_time, lock.link.smooth)?.map(|corner| anchor_mapping.to_frame(corner));
        let source = own.source_time_at(t.saturating_sub(own.start)).max(Time::ZERO);
        let now_mapping = mapping(crate::schedule::clip_transform_at(lane, clip, t, output_aspect));
        let from = motion.quad_at(source, lock.link.smooth)?.map(|corner| now_mapping.to_frame(corner));
        let pin = crate::tracker::homography::Homography::from_quads(&from, &to)?;
        let (mx, my) = (to.iter().map(|c| c[0]).sum::<f64>() / 4.0, to.iter().map(|c| c[1]).sum::<f64>() / 4.0);
        let z = lock.zoom;
        let zoom = crate::tracker::homography::Homography { m: [z, 0.0, mx * (1.0 - z), 0.0, z, my * (1.0 - z), 0.0, 0.0, 1.0] };
        Some(zoom.after(&pin))
    }

    /// How the picture of the locked clip `clip` of track `track` moves at timeline time `t` so the
    /// object stays where it stood at the anchor, applied by [`ClipTransform::rect`]: from where its
    /// own place and keyframes put the object now to where they put it at the anchor, scaled and
    /// turned back by how the object grew and turned when the lock keeps those, times the extra
    /// zoom. `None` without a lock or when the track cannot be read. A split piece that does not
    /// play the anchor still locks to it: the anchor is in source time.
    pub fn lock_pose(&self, track: usize, clip: usize, t: Time) -> Option<FollowPose> {
        let lane = self.tracks.get(track)?;
        let own = lane.clips.get(clip)?;
        let lock = own.lock?;
        let motion = self.motion_track(lock.link.track_id)?;
        let output_aspect = f64::from(self.output.width) / f64::from(self.output.height.max(1));
        // The anchor side is the clip's own place and keyframes, without its preset animations
        // (a zoom from nothing would lock the object to nothing, a slide to where it slid from),
        // read at the anchor's time kept inside the clip, so a split piece that does not play the
        // anchor reads its own first or last keyframe.
        let last = own.duration.saturating_sub(Time::from_ticks(1)).max(Time::ZERO);
        let anchor_offset = own.timeline_time_of(lock.link.anchor_source_time).saturating_sub(own.start).clamp(Time::ZERO, last);
        let anchor_point = motion.point_at(lock.link.anchor_source_time, lock.link.smooth)?;
        let (to, to_size, to_angle) = to_output(anchor_point, own.transform_at(anchor_offset), output_aspect, motion.aspect);
        let source = own.source_time_at(t.saturating_sub(own.start)).max(Time::ZERO);
        let point = motion.point_at(source, lock.link.smooth)?;
        let (from, from_size, from_angle) = to_output(point, crate::schedule::clip_transform_at(lane, clip, t, output_aspect), output_aspect, motion.aspect);
        let scale = if lock.link.follow_scale && from_size > MIN_POSE_SIZE && to_size > MIN_POSE_SIZE { to_size / from_size } else { 1.0 };
        let rotation = if lock.link.follow_rotation { to_angle - from_angle } else { 0.0 };
        Some(FollowPose { from, to, distance: scale * lock.zoom, size: scale * lock.zoom, rotation })
    }

    /// The clip that follows with the clip at (`track`, `clip`) as its reference, if one does.
    pub fn follower_of(&self, track: usize, clip: usize) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(t, other)| {
            other.clips.iter().position(|c| c.follow.is_some_and(|follow| (follow.ref_track, follow.ref_clip) == (track, clip))).map(|c| (t, c))
        })
    }

    /// After an edit from `before`: points every follow at the clip that shows its anchor (the
    /// piece of a split, the clip renumbered by a move, a delete or an insert, or moved to another
    /// track), and drops the follows whose anchor no clip shows any more, or whose track is gone.
    /// The reference indices of a follow count in `before`, whose reference clip played the anchor
    /// at some timeline time: of the clips that show the anchor now, the one that plays it nearest
    /// that time wins, then one on the same track, so a copy put in front of the reference does not
    /// take the follow by its index. Also drops the tracks of effect regions that no longer exist or
    /// no longer match their clip.
    pub(crate) fn repair_follows(&mut self, before: &Project) {
        for t in 0..self.tracks.len() {
            for c in 0..self.tracks[t].clips.len() {
                let clip = &self.tracks[t].clips[c];
                if let Some(follow) = clip.follow {
                    let repaired = self.motion_track(follow.link.track_id).and_then(|motion| {
                        let anchor = follow.link.anchor_source_time;
                        let old = before.tracks.get(follow.ref_track).and_then(|track| track.clips.get(follow.ref_clip)).filter(|old| old.source == motion.media_path && old.plays_source(anchor));
                        // Without the old reference, the clip at the same place stands for it.
                        let old = old.or_else(|| self.tracks.get(follow.ref_track).and_then(|track| track.clips.get(follow.ref_clip)));
                        let wanted = old.map(|old| old.timeline_time_of(anchor).ticks());
                        let mut best: Option<((i64, bool, bool), usize, usize)> = None;
                        for (i, track) in self.tracks.iter().enumerate() {
                            for (j, other) in track.clips.iter().enumerate() {
                                if (i, j) == (t, c) || other.follow.is_some() || other.source != motion.media_path || !other.plays_source(anchor) {
                                    continue;
                                }
                                let distance = wanted.map_or(0, |time| (other.timeline_time_of(anchor).ticks() - time).saturating_abs());
                                let rank = (distance, i != follow.ref_track, (i, j) != (follow.ref_track, follow.ref_clip));
                                if best.is_none_or(|(known, _, _)| rank < known) {
                                    best = Some((rank, i, j));
                                }
                            }
                        }
                        best.map(|(_, i, j)| Follow { ref_track: i, ref_clip: j, ..follow })
                    });
                    self.tracks[t].clips[c].follow = repaired;
                }
                let source = self.tracks[t].clips[c].source.clone();
                if self.tracks[t].clips[c].lock.is_some_and(|lock| self.motion_track(lock.link.track_id).is_none_or(|motion| motion.media_path != source)) {
                    self.tracks[t].clips[c].lock = None;
                }
                if self.tracks[t].clips[c].stabilize.is_some_and(|stabilize| self.motion_track(stabilize.track_id).is_none_or(|motion| motion.media_path != source)) {
                    self.tracks[t].clips[c].stabilize = None;
                }
                let regions: Vec<bool> = self.tracks[t].clips[c].effects.iter().map(|effect| effect.region.and_then(|region| region.link).is_some_and(|link| self.motion_track(link.track_id).is_none_or(|motion| motion.media_path != source))).collect();
                for (effect, drop) in self.tracks[t].clips[c].effects.iter_mut().zip(regions) {
                    if drop {
                        if let Some(region) = effect.region.as_mut() {
                            region.link = None;
                        }
                    }
                }
            }
        }
    }

    /// The pose of a clip following `follow` at timeline time `t`, or `None` when it cannot be
    /// worked out (no samples, or a reference that is gone).
    pub fn follow_pose(&self, follow: &Follow, t: Time) -> Option<FollowPose> {
        let motion = self.motion_track(follow.link.track_id)?;
        let track = self.tracks.get(follow.ref_track)?;
        let reference = track.clips.get(follow.ref_clip)?;
        // Past the ends of the reference clip `t` is not held at its ends on purpose: the source
        // time goes on by the clip's speed, so a follower longer than the piece of a split it
        // refers to goes on moving through the other piece, which shows the same source. The track
        // itself is held past its first and last samples (see [`MotionTrack::point_at`]).
        let output_aspect = f64::from(self.output.width) / f64::from(self.output.height.max(1));
        let anchor_time = reference.timeline_time_of(follow.link.anchor_source_time);
        let place = |time: Time| -> Option<(TrackPoint, ClipTransform)> {
            let source = reference.source_time_at(time.saturating_sub(reference.start)).max(Time::ZERO);
            let point = motion.point_at(source, follow.link.smooth)?;
            Some((point, crate::schedule::placed_transform_at(self, follow.ref_track, follow.ref_clip, time)))
        };
        let (anchor_point, anchor_transform) = place(anchor_time)?;
        let (point, transform) = place(t)?;
        let (from, from_size, from_angle) = to_output(anchor_point, anchor_transform, output_aspect, motion.aspect);
        let (to, to_size, to_angle) = to_output(point, transform, output_aspect, motion.aspect);
        // A corner pin brings scale and rotation with it; the pose then stands for it where only a
        // placed rectangle is wanted (a gizmo, a box on the preview).
        let ratio = if from_size > 0.0 { to_size / from_size } else { 1.0 };
        let size = if follow.link.follow_scale || follow.perspective { ratio } else { 1.0 };
        let distance = if follow.follow_distance_scale || follow.perspective { ratio } else { 1.0 };
        let rotation = if follow.link.follow_rotation || follow.perspective { to_angle - from_angle } else { 0.0 };
        // The offset grows only with the distance flag; a corner pin keeps it as it is (see `follow_pin`).
        let offset_scale = if follow.follow_distance_scale { ratio } else { 1.0 };
        let offset = [follow.offset[0] * offset_scale, follow.offset[1] * offset_scale];
        Some(FollowPose { from, to: [to[0] + offset[0], to[1] + offset[1]], distance, size, rotation })
    }
}

impl Project {
    /// The corner pin of a clip following `follow` with [`Follow::perspective`] at timeline time
    /// `t`: the homography, in parts of the output frame, that takes the object's corners as shown
    /// at the anchor to its corners as shown now (through the reference clip's place, keyframes,
    /// animations and lock at each moment), then shifts by the follow's offset. `None` without
    /// `perspective`, when the track cannot be read or the corners do not fix a map.
    pub fn follow_pin(&self, follow: &Follow, t: Time) -> Option<crate::tracker::homography::Homography> {
        if !follow.perspective {
            return None;
        }
        let motion = self.motion_track(follow.link.track_id)?;
        let reference = self.tracks.get(follow.ref_track)?.clips.get(follow.ref_clip)?;
        let anchor_time = reference.timeline_time_of(follow.link.anchor_source_time);
        let shown = |time: Time| -> Option<Quad> {
            let source = reference.source_time_at(time.saturating_sub(reference.start)).max(Time::ZERO);
            let quad = motion.quad_at(source, follow.link.smooth)?;
            let mapping = self.clip_frame_mapping(follow.ref_track, follow.ref_clip, time, motion.aspect)?;
            Some(quad.map(|corner| mapping.to_frame(corner)))
        };
        let (from, to) = (shown(anchor_time)?, shown(t)?);
        let pin = crate::tracker::homography::Homography::from_quads(&from, &to)?;
        let shift = crate::tracker::homography::Homography { m: [1.0, 0.0, follow.offset[0], 0.0, 1.0, follow.offset[1], 0.0, 0.0, 1.0] };
        Some(shift.after(&pin))
    }
}

/// A tracked point of a source of `source_aspect`, shown by a clip drawn with `transform`, in the
/// output frame: its middle (parts of the frame), its size (geometric mean of width and height, in
/// parts of the frame height) and its angle (clockwise degrees).
fn to_output(point: TrackPoint, transform: ClipTransform, output_aspect: f64, source_aspect: f64) -> ([f64; 2], f64, f64) {
    // A reference clip never follows ([`Project::follow_problem`] refuses one that does), so a pose
    // in `transform` is that of its lock, which moves the picture and the object with it.
    let rect = transform.rect(output_aspect, source_aspect);
    let (x, y) = (rect.x + point.cx * rect.width, rect.y + point.cy * rect.height);
    let (mx, my) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let (sine, cosine) = transform.rotation.to_radians().sin_cos();
    let (dx, dy) = ((x - mx) * output_aspect, y - my);
    let middle = [mx + (cosine * dx - sine * dy) / output_aspect, my + sine * dx + cosine * dy];
    let size = (point.w * rect.width * output_aspect * point.h * rect.height).max(0.0).sqrt();
    (middle, size, point.angle + transform.rotation)
}

/// A rectangle or an ellipse inside a picture, in parts of its width and height, before turning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionBox {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    pub angle: f64,
}

/// Moves `region` (parts of the picture of `clip`) with the track `link` names, whose samples are
/// in the same picture, at timeline time `t`.
pub fn follow_region(project: &Project, clip: &Clip, link: &TrackLink, region: RegionBox, t: Time) -> RegionBox {
    let Some(motion) = project.motion_track(link.track_id) else { return region };
    let now = clip.source_time_at(t.saturating_sub(clip.start)).max(Time::ZERO);
    let (Some(anchor), Some(point)) = (motion.point_at(link.anchor_source_time, link.smooth), motion.point_at(now, link.smooth)) else {
        return region;
    };
    let aspect = motion.aspect;
    let scale = if link.follow_scale {
        let (a, b) = ((anchor.w * anchor.h).max(0.0).sqrt(), (point.w * point.h).max(0.0).sqrt());
        if a > 0.0 { b / a } else { 1.0 }
    } else {
        1.0
    };
    let rotation = if link.follow_rotation { point.angle - anchor.angle } else { 0.0 };
    let pose = FollowPose { from: [anchor.cx, anchor.cy], to: [point.cx, point.cy], distance: scale, size: scale, rotation };
    let [cx, cy] = pose.map([region.cx, region.cy], aspect);
    RegionBox { cx, cy, w: region.w * scale, h: region.h * scale, angle: region.angle + rotation }
}

/// The corners of `region` (parts of the picture of `clip`, top-left, top-right, bottom-right,
/// bottom-left of the turned box) carried in perspective by the planar track `link` names at
/// timeline time `t`: through the homography from the object's four corners at the anchor to its
/// corners now. `None` when the track is not planar, cannot be read, or the corners fix no map.
pub fn follow_region_quad(project: &Project, clip: &Clip, link: &TrackLink, region: RegionBox, t: Time) -> Option<Quad> {
    let motion = project.motion_track(link.track_id).filter(|motion| motion.is_planar())?;
    let now = clip.source_time_at(t.saturating_sub(clip.start)).max(Time::ZERO);
    let (from, to) = (motion.quad_at(link.anchor_source_time, link.smooth)?, motion.quad_at(now, link.smooth)?);
    let warp = crate::tracker::homography::Homography::from_quads(&from, &to)?;
    let corners = box_corners(region.cx, region.cy, region.w, region.h, region.angle, motion.aspect);
    let mut moved = [[0.0; 2]; 4];
    for (out, corner) in moved.iter_mut().zip(corners) {
        *out = warp.apply(corner)?;
    }
    Some(moved)
}

/// Where the picture of one clip lies in the output frame at one moment: its placed rectangle
/// (parts of the frame) turned `rotation` clockwise degrees around its middle. It takes a point of
/// the picture (parts of its width and height, as a [`TrackSample`] is) to the frame and back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameMapping {
    pub rect: crate::project::PlacedRect,
    pub rotation: f64,
    /// Width over height of the output frame.
    pub output_aspect: f64,
    /// The corner pin the picture is drawn warped by after its place (a lock in perspective, see
    /// [`Project::lock_pin`]), in parts of the frame.
    pub pin: Option<crate::tracker::homography::Homography>,
}

impl FrameMapping {
    /// The point of the frame that shows point `point` of the picture.
    pub fn to_frame(&self, point: [f64; 2]) -> [f64; 2] {
        let rect = self.rect;
        let (x, y) = (rect.x + point[0] * rect.width, rect.y + point[1] * rect.height);
        let (mx, my) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let (sine, cosine) = self.rotation.to_radians().sin_cos();
        let (dx, dy) = ((x - mx) * self.output_aspect, y - my);
        let placed = [mx + (cosine * dx - sine * dy) / self.output_aspect, my + sine * dx + cosine * dy];
        self.pin.and_then(|pin| pin.apply(placed)).unwrap_or(placed)
    }

    /// The point of the picture shown at point `point` of the frame: undoes [`FrameMapping::to_frame`].
    pub fn to_source(&self, point: [f64; 2]) -> [f64; 2] {
        let point = self.pin.and_then(|pin| pin.inverse()).and_then(|back| back.apply(point)).unwrap_or(point);
        let rect = self.rect;
        let (mx, my) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let (sine, cosine) = self.rotation.to_radians().sin_cos();
        let (dx, dy) = ((point[0] - mx) * self.output_aspect, point[1] - my);
        let (x, y) = (mx + (cosine * dx + sine * dy) / self.output_aspect, my - sine * dx + cosine * dy);
        let width = if rect.width.abs() > 1.0e-12 { rect.width } else { 1.0 };
        let height = if rect.height.abs() > 1.0e-12 { rect.height } else { 1.0 };
        [(x - rect.x) / width, (y - rect.y) / height]
    }
}

impl Project {
    /// How the picture of clip `clip` of track `track`, a source of `source_aspect`, lies in the
    /// output frame at timeline time `t`, its keyframes, preset animations and lock applied. A clip
    /// that follows a motion track is taken at its own place, without the motion.
    pub fn clip_frame_mapping(&self, track: usize, clip: usize, t: Time, source_aspect: f64) -> Option<FrameMapping> {
        self.clip_frame_mapping_for(track, clip, t, source_aspect, None)
    }

    /// [`Self::clip_frame_mapping`] for drawing or editing the box of motion track `motion_track`:
    /// when the clip locks to that very track its lock is left out, since the lock is worked out
    /// from the box itself and would take it back to the anchor whatever an edit does.
    pub fn clip_frame_mapping_for(&self, track: usize, clip: usize, t: Time, source_aspect: f64, motion_track: Option<u32>) -> Option<FrameMapping> {
        let lane = self.tracks.get(track)?;
        let own = lane.clips.get(clip)?;
        let unlocked = motion_track.is_some_and(|id| own.lock.is_some_and(|lock| lock.link.track_id == id));
        let output_aspect = f64::from(self.output.width) / f64::from(self.output.height.max(1));
        let transform = if unlocked { crate::schedule::clip_transform_at(lane, clip, t, output_aspect) } else { crate::schedule::placed_transform_at(self, track, clip, t) };
        Some(FrameMapping { rect: transform.rect(output_aspect, source_aspect), rotation: transform.rotation, output_aspect, pin: transform.pin })
    }
}
