//! Layer model phase 2: what the renderer draws a [`LayerProject`] from (see
//! `docs/plans/spec-layer-model-vi.md`, "Render và thứ tự ghép", and the rules in
//! `docs/designs/LayerRules-vi.md`, "Render").
//!
//! Every layer is drawn on a canvas that stands for its frame: an image of the output size whose
//! 0..1 space is the 0..1 space of the frame, so everything outside the frame is cut. The clips of
//! the layer are laid in that canvas by their content ([`ContentPlacement`]: crop, fit, pan, zoom,
//! turn, and the pose of their preset animations, measured in the frame); the canvas is then put
//! on the canvas of the parent (a group, or the output frame) on the four corners of the frame
//! ([`LayerPlace`]), which carry the motion of the layer (position, scale, rotation, skew, anchor,
//! keyframes, path, follow or lock, perspective included). A layer that is exactly its parent's
//! frame, with no motion, no opacity and no effects, needs no canvas of its own: its clips are
//! laid straight on the parent (the fast path, the cost of a clip placed as before).
//!
//! Coordinates are those of the GPU, 0..1 from the top left with y going down (spec, "Hệ toạ
//! độ"); turns are done in pixels, so a frame that is not square does not shear.

use crate::keyframe::{sample_keyframes, ClipTransform};
use crate::layer::{ClipContent, ContentCrop, ContentFit, ContentProperty, Layer, LayerId, LayerKind, LayerProject, LayerProperty, Track};
use crate::project::{Clip, Project, Track as FlatTrack};
use crate::render::RenderError;
use crate::schedule::{content_at, sample_at, transition_window, without_empty_slots, LayerContent, Progress};
use crate::time::{Time, TICKS_PER_SECOND};
use crate::tracker::homography::Homography;
use crate::tracking::{Follow, FollowPose};
use std::collections::HashMap;

/// The corners of the unit square: top-left, top-right, bottom-right, bottom-left.
pub const UNIT_CORNERS: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

/// How far a corner may be from the unit square for a layer to count as its parent's frame.
const SAME_FRAME: f64 = 1e-9;

/// Where a picture goes in the image it is drawn on, for [`ClipTransform::layout`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PictureLayout {
    /// The picture (its margin left out) on these corners, in the 0..1 space of the image drawn on:
    /// the canvas of a layer put on its parent.
    Quad([[f64; 2]; 4]),
    /// A clip in the canvas of its layer.
    Content(ContentPlacement),
}

/// The content of a clip at one moment ([`ClipContent`] with its keyframes read), and the size of
/// the frame it is laid in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentPlacement {
    pub fit: ContentFit,
    pub pan: [f64; 2],
    pub zoom: f64,
    /// Clockwise degrees.
    pub rotation: f64,
    pub crop: ContentCrop,
    /// The size of the frame in pixels (the canvas stands for it at whatever size it has).
    pub frame: [f64; 2],
}

/// What a backend draws for a [`PictureLayout`] (see [`PictureLayout::resolve`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedLayout {
    /// When the source is cropped: a first pass draws the picture on these corners (in the 0..1
    /// space of the image), which puts the crop on the whole image and cuts the rest; the second
    /// pass then draws that image on `corners`.
    pub cut: Option<[[f64; 2]; 4]>,
    /// Where the corners of the picture (of the first pass's image, when there is a cut) go.
    pub corners: [[f64; 2]; 4],
}

/// The size of a box of `aspect` (width over height) in a frame of `frame` pixels, by `fit`.
pub fn fitted_size(fit: ContentFit, aspect: f64, frame: [f64; 2]) -> [f64; 2] {
    let [w, h] = frame;
    let wider = aspect > w / h;
    match fit {
        ContentFit::Stretch => [w, h],
        ContentFit::Contain if wider => [w, w / aspect],
        ContentFit::Contain => [h * aspect, h],
        ContentFit::Cover if wider => [h * aspect, h],
        ContentFit::Cover => [w, w / aspect],
    }
}

impl ContentPlacement {
    /// The corners, in the 0..1 space of the frame, of the part of a source of `source_aspect`
    /// inside the crop, with the pose of `transform` on top (its `shift` in parts of the frame,
    /// `zoom`, `stretch` and `rotation`: the preset animations of the clip, measured in the frame,
    /// user chốt 2026-12-13).
    pub fn box_corners(&self, source_aspect: f64, transform: &ClipTransform) -> [[f64; 2]; 4] {
        let crop = self.crop;
        let aspect = source_aspect * (crop.right - crop.left) / (crop.bottom - crop.top);
        let [w, h] = self.frame;
        let [bw, bh] = fitted_size(self.fit, aspect, self.frame);
        let (bw, bh) = (bw * self.zoom * transform.zoom * transform.stretch[0], bh * self.zoom * transform.zoom * transform.stretch[1]);
        let (cx, cy) = ((self.pan[0] + transform.shift[0]) * w, (self.pan[1] + transform.shift[1]) * h);
        let (sine, cosine) = (self.rotation + transform.rotation).to_radians().sin_cos();
        [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]].map(|[u, v]| {
            let (dx, dy) = (u * bw, v * bh);
            [(cx + cosine * dx - sine * dy) / w, (cy + sine * dx + cosine * dy) / h]
        })
    }
}

impl PictureLayout {
    /// What to draw for a picture of `source_aspect` (width over height of the box, without its
    /// margin), whose `margin` is its room past the box on each side, in parts of the box (as a
    /// still picture of text has). `transform` gives the pose of a clip.
    pub fn resolve(&self, transform: &ClipTransform, source_aspect: f64, margin: (f64, f64)) -> ResolvedLayout {
        // Picture corner (0 or 1 per axis) in the 0..1 space of the box.
        let (mx, my) = margin;
        let in_box = UNIT_CORNERS.map(|[u, v]| [-mx + (1.0 + 2.0 * mx) * u, -my + (1.0 + 2.0 * my) * v]);
        match self {
            PictureLayout::Quad(quad) => ResolvedLayout { cut: None, corners: through(quad, in_box) },
            PictureLayout::Content(content) => {
                let crop = content.crop;
                if crop.is_default() {
                    return ResolvedLayout { cut: None, corners: through(&content.box_corners(source_aspect, transform), in_box) };
                }
                // The picture in the 0..1 space of the crop: the first pass puts the crop on the
                // whole image, the second places that image (no margin left on it).
                let cut = in_box.map(|[u, v]| [(u - crop.left) / (crop.right - crop.left), (v - crop.top) / (crop.bottom - crop.top)]);
                ResolvedLayout { cut: Some(cut), corners: content.box_corners(source_aspect, transform) }
            }
        }
    }
}

/// `points` (in the 0..1 space of a box) on the box whose corners are `quad`.
fn through(quad: &[[f64; 2]; 4], points: [[f64; 2]; 4]) -> [[f64; 2]; 4] {
    match Homography::from_quads(&UNIT_CORNERS, quad) {
        Some(map) => points.map(|p| map.apply(p).unwrap_or([f64::NAN, f64::NAN])),
        // A flat quad: nothing shows, whatever the points.
        None => *quad,
    }
}

/// Whether `corners` are the unit square.
pub fn is_unit(corners: &[[f64; 2]; 4]) -> bool {
    corners.iter().zip(UNIT_CORNERS).all(|(c, u)| (c[0] - u[0]).abs() < SAME_FRAME && (c[1] - u[1]).abs() < SAME_FRAME)
}

/// Seconds of `time`.
fn seconds(time: Time) -> f64 {
    time.ticks() as f64 / TICKS_PER_SECOND as f64
}

/// The size in pixels of the frame of `layer` at scale 1 in a parent of `parent` pixels.
///
/// A text layer with `auto_size` and a subtitle layer take the parent's frame, their text fitted
/// in it (tạm, chờ user duyệt: the text box is measured by the backend, which the frame cannot ask
/// yet).
pub fn frame_size(layer: &Layer, parent: [f64; 2]) -> [f64; 2] {
    let frame = &layer.frame;
    if (frame.auto_size && layer.kind == LayerKind::Text) || layer.kind == LayerKind::Subtitle {
        return parent;
    }
    let width = frame.width * parent[0];
    [width, frame.aspect.map_or(frame.width * parent[1], |aspect| width / aspect)]
}

/// Where the frame of a layer is at one moment, in the 0..1 space of its parent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerPlace {
    /// The corners of the frame (top-left, top-right, bottom-right, bottom-left).
    pub corners: [[f64; 2]; 4],
    /// The size of the frame in pixels at scale 1, which its content is laid in.
    pub frame: [f64; 2],
    /// The opacity of the layer, 0 to 1.
    pub opacity: f64,
}

impl LayerPlace {
    /// Whether the layer is its parent's frame, unmoved and opaque: the fast path.
    pub fn is_parent_frame(&self) -> bool {
        self.opacity >= 1.0 && is_unit(&self.corners)
    }
}

/// The error of a value of layer `id` that is not finite.
fn not_finite(id: LayerId, field: &str, at: Time, why: &str) -> RenderError {
    RenderError(format!("layer {id}, {field} at {:.3} s: {why}", seconds(at)))
}

/// Value of `property` of `layer` `at` ticks from its start: its keyframes, else `still`. Never
/// a value that is not finite.
fn motion_value(layer: &Layer, property: LayerProperty, still: f64, at: Time) -> Result<f64, RenderError> {
    let value = layer.motion.keyframes.get(&property).and_then(|keys| sample_keyframes(keys, at)).unwrap_or(still);
    if value.is_finite() {
        Ok(value)
    } else {
        Err(not_finite(layer.id, &format!("motion.{}", property.name()), at, &format!("the value is {value}, not a finite number")))
    }
}

/// Where `layer` is `at` ticks after its start, in a parent frame of `parent` pixels: its static
/// motion, keyframes and path, without follow or lock (see [`LayerScene::tracked_corners`]).
///
/// The frame turns, scales and skews around its anchor; the order is scale, then skew, then turn
/// (tạm, chờ user duyệt). The anchor of the path's equations moves the pivot without moving the
/// frame (user chốt 2026-12-12). A value that is not finite fails with the layer, the field and the
/// time (user chốt 2026-12-12).
pub fn layer_place(layer: &Layer, at: Time, parent: [f64; 2]) -> Result<LayerPlace, RenderError> {
    let motion = &layer.motion;
    let frame = frame_size(layer, parent);
    let mut x = motion_value(layer, LayerProperty::X, motion.x, at)?;
    let mut y = motion_value(layer, LayerProperty::Y, motion.y, at)?;
    let scale = motion_value(layer, LayerProperty::Scale, motion.scale, at)?;
    let mut rotation = motion_value(layer, LayerProperty::Rotation, motion.rotation, at)?;
    let mut skew = [motion_value(layer, LayerProperty::SkewX, motion.skew_x, at)?, motion_value(layer, LayerProperty::SkewY, motion.skew_y, at)?];
    let opacity = motion_value(layer, LayerProperty::Opacity, motion.opacity, at)?.clamp(0.0, 1.0);
    let mut anchor = motion.anchor;
    let mut stretch = [1.0, 1.0];
    if let Some(path) = &motion.path {
        let (t, d) = path.local_time(seconds(at), seconds(layer.duration));
        let sample = path.layer_sample(t, d, parent[0] / parent[1]).map_err(|(field, why)| not_finite(layer.id, &format!("motion.path.{}", field.name()), at, &why))?;
        x += sample.offset[0];
        y += sample.offset[1];
        rotation += sample.rotation;
        skew = [skew[0] + sample.skew[0], skew[1] + sample.skew[1]];
        stretch = sample.scale;
        anchor = [sample.anchor[0].unwrap_or(anchor[0]), sample.anchor[1].unwrap_or(anchor[1])];
    }
    let [w, h] = frame;
    let [pw, ph] = parent;
    // The pivot in the parent, in pixels: where the anchor is while the frame stands unturned.
    let pivot = [x * pw + (anchor[0] - 0.5) * w, y * ph + (anchor[1] - 0.5) * h];
    let (sx, sy) = (scale * stretch[0], scale * stretch[1]);
    let (kx, ky) = (skew[0].to_radians().tan(), skew[1].to_radians().tan());
    let (sine, cosine) = rotation.to_radians().sin_cos();
    let corners = UNIT_CORNERS.map(|[u, v]| {
        let (dx, dy) = ((u - anchor[0]) * w * sx, (v - anchor[1]) * h * sy);
        let (dx, dy) = (dx + kx * dy, ky * dx + dy);
        [(pivot[0] + cosine * dx - sine * dy) / pw, (pivot[1] + sine * dx + cosine * dy) / ph]
    });
    if let Some(bad) = corners.iter().flatten().find(|value| !value.is_finite()) {
        return Err(not_finite(layer.id, "motion", at, &format!("the frame lands at {bad}, not a finite number")));
    }
    Ok(LayerPlace { corners, frame, opacity })
}

/// The content of clip `index` of `layer` `offset` ticks after the start of the clip, in a frame of
/// `frame` pixels, and its opacity. Never a value that is not finite.
pub fn content_placement(layer: &Layer, index: usize, content: &ClipContent, offset: Time, frame: [f64; 2]) -> Result<(ContentPlacement, f64), RenderError> {
    let value = |property: ContentProperty, still: f64| -> Result<f64, RenderError> {
        let value = content.keyframes.get(&property).and_then(|keys| sample_keyframes(keys, offset)).unwrap_or(still);
        if value.is_finite() {
            Ok(value)
        } else {
            Err(not_finite(layer.id, &format!("clip {index}, content.{}", property.name()), offset, &format!("the value is {value}, not a finite number")))
        }
    };
    let placement = ContentPlacement {
        fit: content.fit,
        pan: [value(ContentProperty::PanX, content.pan[0])?, value(ContentProperty::PanY, content.pan[1])?],
        zoom: value(ContentProperty::Zoom, content.zoom)?,
        rotation: value(ContentProperty::Rotation, content.rotation)?,
        crop: content.crop,
        frame,
    };
    Ok((placement, value(ContentProperty::Opacity, content.opacity)?.clamp(0.0, 1.0)))
}

/// What a track of layers shows at one moment.
#[derive(Debug, Clone, Copy)]
pub enum TrackShow<'a> {
    Layer(&'a Layer),
    /// A transition between two layers next to each other on the track.
    Transition { package: &'a str, params: &'a serde_json::Map<String, serde_json::Value>, from: &'a Layer, to: &'a Layer, progress: Progress },
}

/// What `track` shows `at` (in the time of its parent), transitions between layers first, as the
/// windows of the transitions between clips (see [`crate::schedule`]).
pub fn track_show(track: &Track, at: Time) -> Option<TrackShow<'_>> {
    for tr in &track.transitions {
        let Some(index) = track.layers.iter().position(|layer| layer.id == tr.after_layer) else { continue };
        let (Some(from), Some(to)) = (track.layers.get(index), track.layers.get(index + 1)) else { continue };
        let start = to.start.saturating_sub(tr.duration.half_floor());
        let end = start.saturating_add(tr.duration);
        if at >= start && at < end {
            return Some(TrackShow::Transition { package: &tr.package, params: &tr.params, from, to, progress: Progress { elapsed: at.saturating_sub(start), total: tr.duration } });
        }
    }
    track.layers.iter().find(|layer| at >= layer.start && at < layer.start.saturating_add(layer.duration)).map(TrackShow::Layer)
}

/// A layer project ready to be drawn: the project, its flat view (which the motion tracks of
/// follow and lock are read through) and, for every layer that is not a group, its clips as a flat
/// track (times from the start of the layer), which the clip clocks, transitions between clips,
/// speed and preset animations are read from.
pub struct LayerScene {
    project: LayerProject,
    flat: Project,
    places: HashMap<LayerId, (usize, usize)>,
    lanes: HashMap<LayerId, FlatTrack>,
}

impl LayerScene {
    pub fn new(project: LayerProject) -> LayerScene {
        let (flat, places) = project.flat_view();
        let mut lanes = HashMap::new();
        fn collect(tracks: &[Track], lanes: &mut HashMap<LayerId, FlatTrack>) {
            for layer in tracks.iter().flat_map(|track| &track.layers) {
                if layer.is_group() {
                    collect(&layer.tracks, lanes);
                } else {
                    let mut clips: Vec<Clip> = layer.clips.iter().map(|held| held.clip.clone()).collect();
                    // The slot of a template sits on the layer; a lone clip of an empty slot
                    // draws nothing, as an empty slot of the flat model.
                    if let ([clip], Some(slot)) = (clips.as_mut_slice(), &layer.slot) {
                        clip.slot.get_or_insert_with(|| slot.clone());
                    }
                    lanes.insert(layer.id, FlatTrack { origin: Default::default(), kind: Default::default(), clips, transitions: layer.transitions.clone(), locked: false, hidden: false, subtitle: None });
                }
            }
        }
        collect(&project.tracks, &mut lanes);
        LayerScene { project, flat, places, lanes }
    }

    pub fn project(&self) -> &LayerProject {
        &self.project
    }

    /// The flat view the scene was made with.
    pub fn flat(&self) -> &Project {
        &self.flat
    }

    /// What `layer` (not a group) shows `at` ticks from its start. With `held`, a time outside its
    /// clips (inside a transition between layers) shows the nearest clip, its clock running on.
    pub fn layer_content(&self, layer: &Layer, at: Time, held: bool) -> Option<LayerContent<'_>> {
        let lane = self.lanes.get(&layer.id)?;
        let aspect = self.flat.output_aspect();
        let content = content_at(lane, at, aspect).or_else(|| {
            if !held || lane.clips.is_empty() {
                return None;
            }
            let index = if at < Time::ZERO { 0 } else { lane.clips.iter().rposition(|clip| clip.start <= at).unwrap_or(0) };
            Some(LayerContent::Clip(sample_at(lane, index, at, aspect)))
        })?;
        without_empty_slots(content)
    }

    /// `corners` of the frame of `layer` (in the 0..1 space of its parent, whose map to the output
    /// frame is `to_output`) moved by its follow or lock at project time `t`, in perspective
    /// included: the whole frame follows the object (user chốt 2026-12-12, 2026-12-13). `clip` is
    /// the clip of the layer shown now, which a lock reads its motion track through. Unchanged
    /// without follow or lock, or while the motion track cannot be read.
    pub fn tracked_corners(&self, layer: &Layer, clip: Option<usize>, corners: [[f64; 2]; 4], to_output: &Homography, t: Time) -> Result<[[f64; 2]; 4], RenderError> {
        let motion = &layer.motion;
        if motion.follow.is_none() && motion.lock.is_none() {
            return Ok(corners);
        }
        let flat = &self.flat;
        let aspect = flat.output_aspect();
        let out = corners.map(|c| to_output.apply(c).unwrap_or([f64::NAN, f64::NAN]));
        let moved = if let Some(follow) = motion.follow {
            let (ref_track, first) = *self.places.get(&follow.ref_layer).ok_or_else(|| RenderError(format!("layer {}, motion.follow: follows layer {}, which is a group or not in the project", layer.id, follow.ref_layer)))?;
            let follow = Follow { link: follow.link, ref_track, ref_clip: first + follow.ref_clip, offset: follow.offset, follow_distance_scale: follow.follow_distance_scale, perspective: follow.perspective };
            match flat.follow_pin(&follow, t) {
                Some(pin) => Some(out.map(|c| pin.apply(c).unwrap_or([f64::NAN, f64::NAN]))),
                None => flat.follow_pose(&follow, t).map(|pose| posed(out, &pose, aspect)),
            }
        } else {
            let lock = motion.lock.expect("checked above");
            let (track, first) = *self.places.get(&layer.id).ok_or_else(|| RenderError(format!("layer {}, motion.lock: a group cannot lock to a motion track", layer.id)))?;
            let clip = first + clip.ok_or_else(|| RenderError(format!("layer {}, motion.lock: no clip shows now to read the motion track through", layer.id)))?;
            if lock.perspective {
                flat.lock_pin(track, clip, t).map(|pin| out.map(|c| pin.apply(c).unwrap_or([f64::NAN, f64::NAN])))
            } else {
                flat.lock_pose(track, clip, t).map(|pose| posed(out, &pose, aspect))
            }
        };
        let Some(moved) = moved else { return Ok(corners) };
        let back = to_output.inverse().ok_or_else(|| RenderError(format!("layer {}: the frame around it is flat, so a follow cannot be drawn in it", layer.id)))?;
        let local = moved.map(|c| back.apply(c).unwrap_or([f64::NAN, f64::NAN]));
        if local.iter().flatten().any(|value| !value.is_finite()) {
            return Err(RenderError(format!("layer {}, motion.follow: the followed frame lands outside the plane of its parent", layer.id)));
        }
        Ok(local)
    }
}

/// `corners` (in the output frame of `aspect`) moved by `pose`: the middle where the pose takes it,
/// the frame scaled by its size and turned by its rotation around it, as a clip follows.
fn posed(corners: [[f64; 2]; 4], pose: &FollowPose, aspect: f64) -> [[f64; 2]; 4] {
    let middle = [corners.iter().map(|c| c[0]).sum::<f64>() / 4.0, corners.iter().map(|c| c[1]).sum::<f64>() / 4.0];
    let to = pose.map(middle, aspect);
    let (sine, cosine) = pose.rotation.to_radians().sin_cos();
    corners.map(|[x, y]| {
        let (dx, dy) = ((x - middle[0]) * aspect * pose.size, (y - middle[1]) * pose.size);
        [to[0] + (cosine * dx - sine * dy) / aspect, to[1] + sine * dx + cosine * dy]
    })
}

/// The map from the 0..1 space of a frame on `corners` to the space `corners` are in.
pub fn frame_map(corners: &[[f64; 2]; 4]) -> Option<Homography> {
    Homography::from_quads(&UNIT_CORNERS, corners)
}

/// The time window of a transition between clips of a lane (re-exported for the tests).
#[doc(hidden)]
pub fn clip_transition_window(transition: &crate::project::Transition, next: &Clip) -> (Time, Time) {
    transition_window(transition, next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer::{Layer, LayerKind};

    fn close(a: [[f64; 2]; 4], b: [[f64; 2]; 4]) {
        for (p, q) in a.iter().zip(&b) {
            assert!((p[0] - q[0]).abs() < 1e-9 && (p[1] - q[1]).abs() < 1e-9, "{a:?} != {b:?}");
        }
    }

    fn layer() -> Layer {
        Layer::new(LayerId(1), LayerKind::Video, Time::ZERO, Time::from_ticks(90_000))
    }

    fn content(fit: ContentFit) -> ContentPlacement {
        ContentPlacement { fit, pan: [0.5, 0.5], zoom: 1.0, rotation: 0.0, crop: ContentCrop::default(), frame: [1920.0, 1080.0] }
    }

    #[test]
    fn contain_fits_a_tall_source_inside_a_wide_frame() {
        // 9:16 source in a 16:9 frame: full height, width 1080 * 9/16 = 607.5 px.
        let corners = content(ContentFit::Contain).box_corners(9.0 / 16.0, &ClipTransform::default());
        let half = 607.5 / 1920.0 / 2.0;
        close(corners, [[0.5 - half, 0.0], [0.5 + half, 0.0], [0.5 + half, 1.0], [0.5 - half, 1.0]]);
    }

    #[test]
    fn cover_fills_the_frame_and_cuts_the_rest() {
        // 9:16 source covering a 16:9 frame: full width, height 1920 * 16/9 px.
        let corners = content(ContentFit::Cover).box_corners(9.0 / 16.0, &ClipTransform::default());
        let half = 1920.0 * 16.0 / 9.0 / 1080.0 / 2.0;
        close(corners, [[0.0, 0.5 - half], [1.0, 0.5 - half], [1.0, 0.5 + half], [0.0, 0.5 + half]]);
    }

    #[test]
    fn stretch_puts_any_source_on_the_whole_frame() {
        close(content(ContentFit::Stretch).box_corners(0.3, &ClipTransform::default()), UNIT_CORNERS);
    }

    #[test]
    fn a_source_of_the_frame_shape_lands_on_the_whole_frame_whatever_the_fit() {
        for fit in [ContentFit::Contain, ContentFit::Cover, ContentFit::Stretch] {
            assert!(is_unit(&content(fit).box_corners(16.0 / 9.0, &ClipTransform::default())));
        }
    }

    #[test]
    fn content_rotation_turns_in_pixels_so_the_box_keeps_its_shape() {
        let mut placement = content(ContentFit::Contain);
        placement.rotation = 90.0;
        let c = placement.box_corners(1.0, &ClipTransform::default());
        // A 1080 px square turned a quarter is still 1080 px wide and high.
        let width_px = (c[0][0] - c[2][0]).abs() * 1920.0;
        let height_px = (c[0][1] - c[2][1]).abs() * 1080.0;
        assert!((width_px - 1080.0).abs() < 1e-6 && (height_px - 1080.0).abs() < 1e-6, "{c:?}");
        // Clockwise: the top-left corner goes to the top-right.
        assert!(c[0][0] > 0.5 && c[0][1] < 0.5, "{c:?}");
    }

    #[test]
    fn crop_draws_in_two_passes_with_the_crop_on_the_whole_first_image() {
        let mut placement = content(ContentFit::Stretch);
        placement.crop = ContentCrop { left: 0.25, top: 0.0, right: 0.75, bottom: 1.0 };
        let resolved = PictureLayout::Content(placement).resolve(&ClipTransform::default(), 16.0 / 9.0, (0.0, 0.0));
        close(resolved.cut.unwrap(), [[-0.5, 0.0], [1.5, 0.0], [1.5, 1.0], [-0.5, 1.0]]);
        close(resolved.corners, UNIT_CORNERS);
    }

    #[test]
    fn a_still_layer_of_the_parent_frame_is_the_fast_path() {
        let place = layer_place(&layer(), Time::ZERO, [1920.0, 1080.0]).unwrap();
        assert!(place.is_parent_frame());
        assert_eq!(place.frame, [1920.0, 1080.0]);
    }

    #[test]
    fn rotation_turns_the_frame_around_its_anchor_in_pixels() {
        let mut layer = layer();
        layer.frame.width = 0.5;
        layer.frame.aspect = Some(1.0);
        layer.motion.rotation = 90.0;
        let place = layer_place(&layer, Time::ZERO, [1920.0, 1080.0]).unwrap();
        assert!(!place.is_parent_frame());
        // A 960 px square around the middle, turned a quarter clockwise: the top-left corner goes
        // to the top-right.
        let (h, v) = (480.0 / 1920.0, 480.0 / 1080.0);
        close(place.corners, [[0.5 + h, 0.5 - v], [0.5 + h, 0.5 + v], [0.5 - h, 0.5 + v], [0.5 - h, 0.5 - v]]);
    }

    #[test]
    fn an_anchor_moves_the_pivot_not_the_frame() {
        let mut layer = layer();
        layer.frame.width = 0.5;
        layer.motion.anchor = [0.0, 0.0];
        let still = layer_place(&layer, Time::ZERO, [1000.0, 1000.0]).unwrap();
        close(still.corners, [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
        layer.motion.scale = 2.0;
        let scaled = layer_place(&layer, Time::ZERO, [1000.0, 1000.0]).unwrap();
        // Scaled around the top-left corner, which stays.
        close(scaled.corners, [[0.25, 0.25], [1.25, 0.25], [1.25, 1.25], [0.25, 1.25]]);
    }

    #[test]
    fn skew_leans_the_frame_into_a_parallelogram() {
        let mut layer = layer();
        layer.motion.skew_x = 45.0;
        let place = layer_place(&layer, Time::ZERO, [1000.0, 1000.0]).unwrap();
        close(place.corners, [[-0.5, 0.0], [0.5, 0.0], [1.5, 1.0], [0.5, 1.0]]);
    }

    #[test]
    fn path_equations_of_scale_and_anchor_are_read() {
        let mut layer = layer();
        let mut path = crate::MotionPath::new("", "", None);
        path.scale_x = Some("0.5".into());
        path.anchor_x = Some("0".into());
        layer.motion.path = Some(path);
        let place = layer_place(&layer, Time::ZERO, [1000.0, 1000.0]).unwrap();
        close(place.corners, [[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]]);
    }

    #[test]
    fn a_path_value_that_is_not_finite_fails_with_the_layer_field_and_time() {
        let mut layer = layer();
        let mut path = crate::MotionPath::new("exp(1000 * t)", "", None);
        path.skew_x = Some("0".into());
        layer.motion.path = Some(path);
        let error = layer_place(&layer, Time::from_ticks(90_000), [1000.0, 1000.0]).unwrap_err();
        assert!(error.0.contains("layer 1") && error.0.contains("motion.path.x") && error.0.contains("1.000 s"), "{error}");
        let mut layer = self::layer();
        let mut path = crate::MotionPath::new("", "", None);
        path.scale_y = Some("exp(1000)".into());
        layer.motion.path = Some(path);
        let error = layer_place(&layer, Time::ZERO, [1000.0, 1000.0]).unwrap_err();
        assert!(error.0.contains("motion.path.scale_y"), "{error}");
    }

    #[test]
    fn nested_frames_compose_through_their_maps() {
        // A group of the left half of the output, holding a layer of the right half of the group.
        let mut group = layer();
        group.frame.width = 0.5;
        group.motion.x = 0.25;
        let mut inner = layer();
        inner.frame.width = 0.5;
        inner.motion.x = 0.75;
        let outer = layer_place(&group, Time::ZERO, [1000.0, 1000.0]).unwrap();
        let place = layer_place(&inner, Time::ZERO, outer.frame).unwrap();
        let map = frame_map(&outer.corners).unwrap();
        let out = place.corners.map(|c| map.apply(c).unwrap());
        // With no aspect a frame keeps its parent's shape: the group is 500 x 500 px in the left
        // half, the inner frame 250 x 250 px in the right half of the group.
        close(out, [[0.25, 0.375], [0.5, 0.375], [0.5, 0.625], [0.25, 0.625]]);
    }

    #[test]
    fn the_fast_path_lays_the_content_where_the_canvas_of_the_full_path_puts_it() {
        // A layer of the parent frame: its canvas lands on the unit square, so content laid on the
        // canvas and taken through it is where it lands laid straight on the parent.
        let place = layer_place(&layer(), Time::ZERO, [1920.0, 1080.0]).unwrap();
        let map = frame_map(&place.corners).unwrap();
        let mut placement = content(ContentFit::Contain);
        placement.rotation = 30.0;
        placement.zoom = 0.7;
        let direct = placement.box_corners(4.0 / 3.0, &ClipTransform::default());
        close(direct.map(|c| map.apply(c).unwrap()), direct);
    }

    #[test]
    fn a_hidden_track_hides_and_mutes_the_layers_of_its_groups_in_the_flat_view() {
        let mut video = layer();
        video.clips.push(crate::layer::LayerClip::new(crate::project::tests_support::clip()));
        let mut group = Layer::new(LayerId(2), LayerKind::Group, Time::from_ticks(9_000), Time::from_ticks(90_000));
        group.tracks.push(Track { layers: vec![video], ..Track::default() });
        let project = LayerProject { version: crate::project::SUPPORTED_VERSION, output: serde_json::from_str(r#"{"width":64,"height":36,"frame_rate":{"num":30,"den":1}}"#).unwrap(), tracks: vec![Track { layers: vec![group], hidden: true, ..Track::default() }], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None };
        let (flat, places) = project.flat_view();
        let (track, first) = places[&LayerId(1)];
        assert!(flat.tracks[track].hidden, "the sound mix skips hidden tracks");
        assert_eq!(flat.tracks[track].clips[first].start, Time::from_ticks(9_000), "moved by the start of the group");
    }

    #[test]
    fn a_transition_between_layers_is_shown_around_the_cut() {
        let mut track = Track::default();
        let a = layer();
        let mut b = Layer::new(LayerId(2), LayerKind::Video, Time::from_ticks(90_000), Time::from_ticks(90_000));
        b.frame.width = 1.0;
        track.layers = vec![a, b];
        track.transitions.push(crate::layer::LayerTransition { after_layer: LayerId(1), package: "fade".into(), duration: Time::from_ticks(30_000), params: Default::default() });
        assert!(matches!(track_show(&track, Time::from_ticks(60_000)), Some(TrackShow::Layer(layer)) if layer.id == LayerId(1)));
        assert!(matches!(track_show(&track, Time::from_ticks(80_000)), Some(TrackShow::Transition { progress, .. }) if progress.elapsed == Time::from_ticks(5_000)));
        assert!(matches!(track_show(&track, Time::from_ticks(110_000)), Some(TrackShow::Layer(layer)) if layer.id == LayerId(2)));
    }
}
