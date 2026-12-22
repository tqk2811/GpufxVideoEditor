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
use crate::layer::{ClipContent, ContentCrop, ContentFit, ContentProperty, Layer, LayerClip, LayerId, LayerKind, LayerProject, LayerProperty, Track};
use crate::project::{Clip, ClipPlacement, Project, TextContent, Track as FlatTrack};
use crate::render::RenderError;
use crate::schedule::{content_at, sample_at, without_empty_slots, LayerContent, Progress};
use crate::time::{Time, TICKS_PER_SECOND};
use crate::tracker::homography::Homography;
use crate::tracking::{Follow, FollowPose};
use std::collections::HashMap;
use std::sync::OnceLock;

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
        // A stabilized picture moves inside its own space first.
        let in_box = match transform.stabilize {
            Some(warp) => in_box.map(|point| warp.apply(point)),
            None => in_box,
        };
        match self {
            PictureLayout::Quad(quad) => ResolvedLayout { cut: None, corners: through(quad, in_box) },
            PictureLayout::Content(content) => {
                let crop = content.crop;
                // A stabilized picture is moved and zoomed inside its box, so it is cut by the box as
                // a crop is: it never spills past it.
                if crop.is_default() && transform.stabilize.is_none() {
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

/// Measures the box of a text at scale 1: its width and height in parts of the height it is laid
/// out for (a text of `size` 0.1 laid out for 1000 pixels is about 100 pixels high). `None` when it
/// cannot be measured now. The backend that draws text gives it ([`set_text_measure`]).
pub type TextMeasure = fn(&TextContent) -> Option<[f64; 2]>;

static TEXT_MEASURE: OnceLock<TextMeasure> = OnceLock::new();

/// Gives the engine the measure of text boxes, which the frame of a text layer with `auto_size`
/// and the size of the text in a subtitle layer are read from. The first one given stays.
pub fn set_text_measure(measure: TextMeasure) {
    let _ = TEXT_MEASURE.set(measure);
}

/// The box of `text` at scale 1 laid out for a parent `parent_height` pixels high, in pixels, or
/// `None` without a measure.
pub fn text_box(text: &TextContent, parent_height: f64) -> Option<[f64; 2]> {
    let [w, h] = TEXT_MEASURE.get()?(text)?;
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some([w * parent_height, h * parent_height])
}

/// The measured shapes of the picture sources of one project (width over height as shown, turned
/// by their orientation), keyed by the clip's `source` as written in the project, which the frame
/// of a video or sticker layer with `auto_size` is read from. Whoever holds the project measures
/// them with its own paths ([`SourceAspects::gather`]): the renderer with its compositor, the
/// editor and the MCP tools with the project's paths, so all of them get the same frame. A source
/// that could not be measured keeps its error, which [`frame_problem`] reports; nothing falls back
/// silently.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceAspects(HashMap<String, Result<f64, String>>);

impl SourceAspects {
    /// The picture sources `project` needs measured (those of the video and sticker layers with
    /// `auto_size`), each measured once by `measure`.
    pub fn gather(project: &LayerProject, mut measure: impl FnMut(&str) -> Result<f64, String>) -> SourceAspects {
        fn walk(tracks: &[Track], found: &mut HashMap<String, Result<f64, String>>, measure: &mut dyn FnMut(&str) -> Result<f64, String>) {
            for layer in tracks.iter().flat_map(|track| &track.layers) {
                walk(&layer.tracks, found, measure);
                if natural_picture(layer) {
                    for held in layer.clips.iter().filter(|held| measured_source(held)) {
                        if !found.contains_key(&held.clip.source) {
                            found.insert(held.clip.source.clone(), measure(&held.clip.source));
                        }
                    }
                }
            }
        }
        let mut found = HashMap::new();
        walk(&project.tracks, &mut found, &mut measure);
        SourceAspects(found)
    }

    /// Records the measure of `source`.
    pub fn insert(&mut self, source: impl Into<String>, aspect: Result<f64, String>) {
        self.0.insert(source.into(), aspect);
    }

    /// The shape of `source`, or why it is not known.
    pub fn get(&self, source: &str) -> Result<f64, String> {
        match self.0.get(source) {
            Some(Ok(aspect)) if aspect.is_finite() && *aspect > 0.0 => Ok(*aspect),
            Some(Ok(aspect)) => Err(format!("its shape {aspect} is not a width over height")),
            Some(Err(error)) => Err(error.clone()),
            None => Err("it was not measured".into()),
        }
    }
}

/// Whether the picture of clip `held` is measured for a frame its content pushes out: a picture
/// with a source (not a text, nor an empty slot of a template).
fn measured_source(held: &LayerClip) -> bool {
    held.clip.text.is_none() && !held.clip.source.is_empty()
}

/// The width over height of the source of `clip` inside its crop, `None` when not measured.
fn source_aspect(clip: &Clip, crop: ContentCrop, sources: &SourceAspects) -> Option<f64> {
    let aspect = sources.get(&clip.source).ok()? * (crop.right - crop.left) / (crop.bottom - crop.top);
    (aspect.is_finite() && aspect > 0.0).then_some(aspect)
}

/// Why the frame of `layer` cannot be pushed out by its content: a picture of a video or sticker
/// layer with `auto_size` whose shape could not be measured. The renderer fails the layer with it
/// and the inspector shows it; the frame meanwhile is the one set by hand. `None` when nothing is
/// wrong.
pub fn frame_problem(layer: &Layer, sources: &SourceAspects) -> Option<String> {
    if !(natural_picture(layer) && takes_auto_size(layer)) {
        return None;
    }
    layer.clips.iter().enumerate().filter(|(_, held)| measured_source(held)).find_map(|(index, held)| {
        sources.get(&held.clip.source).err().map(|error| format!("clip {index}: the shape of the picture of {:?}, which pushes the frame out, cannot be measured: {error}", held.clip.source))
    })
}

/// Whether a layer of `kind` may have its frame pushed out by its content (`auto_size`): text,
/// subtitle, video and sticker layers; not a group (tạm, chờ user duyệt) and not a layer holding a
/// censor or adjustment clip (see [`takes_auto_size`]) (user chốt 2026-12-19).
pub fn kind_takes_auto_size(kind: LayerKind) -> bool {
    matches!(kind, LayerKind::Text | LayerKind::Subtitle | LayerKind::Video | LayerKind::Sticker)
}

/// Whether `layer` may have `auto_size`: [`kind_takes_auto_size`], and no clip of it is a censor
/// or an adjustment, whose frame is the region it acts on (user chốt 2026-12-19).
pub fn takes_auto_size(layer: &Layer) -> bool {
    kind_takes_auto_size(layer.kind) && !layer.clips.iter().any(|held| held.clip.is_censor() || held.clip.is_adjustment())
}

/// Whether the clips of `layer` are drawn at the natural size of their text instead of fitted to
/// the frame: a text layer with `auto_size` (its frame is the largest of the boxes, decision 23)
/// and a subtitle layer (decision 24).
pub fn natural_text(layer: &Layer) -> bool {
    (layer.kind == LayerKind::Text && layer.frame.auto_size) || layer.kind == LayerKind::Subtitle
}

/// Whether the pictures of `layer` are drawn at their natural size (the frame width set by hand,
/// their own shape) instead of fitted to the frame: a video or sticker layer with `auto_size`.
fn natural_picture(layer: &Layer) -> bool {
    layer.frame.auto_size && matches!(layer.kind, LayerKind::Video | LayerKind::Sticker)
}

/// The largest absolute value of content `property` of `content`: its static value `still` and
/// its keyframes.
fn largest_content(content: &ClipContent, property: ContentProperty, still: f64) -> f64 {
    let keys = content.keyframes.get(&property).map_or(&[][..], Vec::as_slice);
    keys.iter().map(|key| key.value.abs()).filter(|value| value.is_finite()).fold(still.abs(), f64::max)
}

/// The natural box of clip `held` of `layer` in a parent of `parent` pixels, at content zoom 1 and
/// unturned, in pixels: the box of its text, or for a picture the frame width set by hand with the
/// shape of the source inside its crop. `None` when it is drawn fitted to the frame or cannot be
/// measured.
fn natural_box(layer: &Layer, held: &LayerClip, parent: [f64; 2], sources: &SourceAspects) -> Option<[f64; 2]> {
    if natural_text(layer) {
        return text_box(held.clip.text.as_ref()?, parent[1]);
    }
    if natural_picture(layer) && held.clip.text.is_none() {
        let aspect = source_aspect(&held.clip, held.content.crop, sources)?;
        let width = layer.frame.width * parent[0];
        return Some([width, width / aspect]);
    }
    None
}

/// The frame of a layer with `auto_size` in a parent of `parent` pixels: the box around the
/// natural boxes of all its clips, grown by the largest content zoom and how far their preset
/// animations scale them; a picture also turned by its largest content rotation (its bounding
/// box). Plus the padding on each side. The frame stays the same for the whole layer (decision
/// 23, user chốt 2026-12-19). Animations that move the content without scaling it and the content
/// pan are not counted (tạm, chờ user duyệt). `None` when nothing can be measured.
fn auto_frame(layer: &Layer, parent: [f64; 2], sources: &SourceAspects) -> Option<[f64; 2]> {
    let boxes = layer.clips.iter().filter_map(|held| {
        let [w, h] = natural_box(layer, held, parent, sources)?;
        let content = &held.content;
        let zoom = largest_content(content, ContentProperty::Zoom, content.zoom);
        let grow = crate::clip_animation::animation_max_scale(&held.clip.animation).max(1.0) * zoom.max(f64::MIN_POSITIVE);
        let (w, h) = (w * grow, h * grow);
        if held.clip.text.is_some() {
            return Some([w, h]);
        }
        // The bounding box of the box turned by any of its rotations.
        let turns = content.keyframes.get(&ContentProperty::Rotation).map_or(&[][..], Vec::as_slice).iter().map(|key| key.value).chain([content.rotation]);
        turns.filter(|value| value.is_finite()).map(|degrees| {
            let (sine, cosine) = degrees.to_radians().sin_cos();
            [w * cosine.abs() + h * sine.abs(), w * sine.abs() + h * cosine.abs()]
        }).reduce(|a, b| [a[0].max(b[0]), a[1].max(b[1])])
    });
    let [w, h] = boxes.reduce(|a, b| [a[0].max(b[0]), a[1].max(b[1])])?;
    let pad = 2.0 * layer.frame.padding.max(0.0) * parent[0];
    Some([w + pad, h + pad])
}

/// The size in pixels of the frame of `layer` set by hand at scale 1 in a parent of `parent`
/// pixels: `width` and `aspect`.
fn hand_frame(layer: &Layer, parent: [f64; 2]) -> [f64; 2] {
    let frame = &layer.frame;
    let width = frame.width * parent[0];
    [width, frame.aspect.map_or(frame.width * parent[1], |aspect| width / aspect)]
}

/// The size in pixels of the frame of `layer` at scale 1 in a parent of `parent` pixels, with the
/// pictures of the project measured in `sources`.
///
/// A layer with `auto_size` has its frame pushed out by its content ([`auto_frame`]); while
/// nothing can be measured it takes the frame set by hand (a text layer the parent's frame), and a
/// picture that could not be measured is reported by [`frame_problem`]. Every other layer has the
/// frame set by hand. [`LayerScene`] measures each frame once ([`LayerScene::frame_size`]).
pub fn frame_size(layer: &Layer, parent: [f64; 2], sources: &SourceAspects) -> [f64; 2] {
    if layer.frame.auto_size && takes_auto_size(layer) {
        if let Some(found) = auto_frame(layer, parent, sources) {
            return found;
        }
        if layer.kind == LayerKind::Text {
            return parent;
        }
    }
    hand_frame(layer, parent)
}

/// Lays clip `held` of `layer` at its natural size in a frame laid by `placement` in a parent of
/// `parent` pixels (see [`natural_box`]): the zoom on top of the content zoom, and the pan moved so
/// a box smaller than the frame sits in it by the anchor of the layer (anchor at the bottom: the
/// box keeps to the bottom of the frame; the middle: centred) (user chốt 2026-12-19). Nothing when
/// the layer fits its content to the frame or the content cannot be measured.
pub fn natural_layout(layer: &Layer, held: &LayerClip, placement: &mut ContentPlacement, parent: [f64; 2], sources: &SourceAspects) {
    let Some([w, h]) = natural_box(layer, held, parent, sources) else { return };
    let crop = placement.crop;
    // The crop of a text is taken here; that of a picture is already in its natural box (its
    // shape is measured inside the crop, [`source_aspect`]), so neither is cropped twice.
    let (w, h) = if held.clip.text.is_some() { (w * (crop.right - crop.left), h * (crop.bottom - crop.top)) } else { (w, h) };
    // The fit has no effect on content drawn at its natural size (user chốt 2026-12-19): laid as
    // contain, which keeps its shape, so a stretch does not squash it and a cover does not cut it.
    placement.fit = ContentFit::Contain;
    let fitted = fitted_size(placement.fit, w / h, placement.frame);
    let zoom = w / fitted[0];
    if !(zoom.is_finite() && zoom > 0.0) {
        return;
    }
    let [fw, fh] = placement.frame;
    let anchor = layer.motion.anchor;
    // The room the box leaves in the frame, in parts of the frame, at the content zoom.
    let room = [1.0 - w * placement.zoom / fw, 1.0 - h * placement.zoom / fh];
    placement.zoom *= zoom;
    for axis in 0..2 {
        if room[axis].is_finite() && room[axis] > 0.0 {
            placement.pan[axis] += (anchor[axis] - 0.5) * room[axis];
        }
    }
}

/// The zoom that draws the text of `text` at its natural size in a frame laid by `placement` in a
/// parent `parent_height` pixels high, on top of the content zoom: 1 when the layer does not draw
/// its text at natural size ([`natural_text`]) or the text cannot be measured.
pub fn natural_zoom(layer: &Layer, text: Option<&TextContent>, placement: &ContentPlacement, parent_height: f64) -> f64 {
    let Some(text) = text.filter(|_| natural_text(layer)) else { return 1.0 };
    let Some([w, h]) = text_box(text, parent_height) else { return 1.0 };
    let crop = placement.crop;
    let aspect = w / h * (crop.right - crop.left) / (crop.bottom - crop.top);
    let fitted = fitted_size(placement.fit, aspect, placement.frame);
    let zoom = w * (crop.right - crop.left) / fitted[0];
    if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 }
}

/// How many moments of a layer's path are read for the largest factor its scale takes.
const PATH_SCALE_SAMPLES: u32 = 64;

/// The largest scale `layer` takes: its static scale and its scale keyframes, times the largest
/// factor of its path (read at [`PATH_SCALE_SAMPLES`] moments, the larger of its two axes; tạm,
/// chờ user duyệt). A value of the path that is not finite is skipped here: drawing that moment
/// fails with it ([`layer_place`]).
fn max_scale(layer: &Layer) -> f64 {
    let keys = layer.motion.keyframes.get(&LayerProperty::Scale).map_or(&[][..], Vec::as_slice);
    let scale = keys.iter().map(|key| key.value.abs()).filter(|value| value.is_finite()).fold(layer.motion.scale.abs(), f64::max);
    scale * max_path_scale(layer)
}

/// The largest factor the path of `layer` puts on its scale, 1 without a path.
fn max_path_scale(layer: &Layer) -> f64 {
    let Some(path) = &layer.motion.path else { return 1.0 };
    let length = seconds(layer.duration);
    (0..=PATH_SCALE_SAMPLES)
        .filter_map(|step| {
            let (t, d) = path.local_time(length * f64::from(step) / f64::from(PATH_SCALE_SAMPLES), length);
            path.layer_sample(t, d, 1.0).ok()
        })
        .map(|sample| sample.scale[0].abs().max(sample.scale[1].abs()))
        .filter(|value| value.is_finite())
        .fold(None, |most: Option<f64>, value| Some(most.map_or(value, |most| most.max(value))))
        .unwrap_or(1.0)
}

/// The largest side of a layer canvas, the texture limit every Direct3D 12 GPU has. A backend
/// that makes less clamps the canvas further ([`within_side`]).
pub const MAX_CANVAS_SIDE: u32 = 16384;
/// A layer canvas is at most this many times the output on each side (tạm, chờ user duyệt).
pub const MAX_CANVAS_OUTPUTS: f64 = 2.0;
/// A side of a layer canvas larger than the output grows in steps of this part of the output
/// side, so layers of near sizes share pool images and a drag of the scale makes few sizes
/// (tạm, chờ user duyệt).
pub const CANVAS_STEPS_PER_OUTPUT: u32 = 8;

/// The most a side of a layer canvas takes for an output side of `out` pixels.
fn canvas_side_cap(out: u32) -> f64 {
    (f64::from(out) * MAX_CANVAS_OUTPUTS).min(f64::from(MAX_CANVAS_SIDE)).floor().max(f64::from(out))
}

/// The size in pixels of the canvas of a layer whose frame is `frame` pixels at scale 1 and takes
/// at most scale `scale` on the output (its own and its groups'), for an output of `output`
/// pixels: the frame's largest size on the output, so a frame shown larger than the output stays
/// sharp, never less than the output (as before), rounded up to a step of
/// 1/[`CANVAS_STEPS_PER_OUTPUT`] of the output, and at most [`MAX_CANVAS_OUTPUTS`] times it and
/// [`MAX_CANVAS_SIDE`] on each side. `None` when that is the output size.
pub fn canvas_size(frame: [f64; 2], scale: f64, output: [u32; 2]) -> Option<[u32; 2]> {
    let side = |length: f64, out: u32| -> u32 {
        let most = canvas_side_cap(out);
        let wanted = (length * scale).ceil();
        if !wanted.is_finite() || wanted <= f64::from(out) {
            return out;
        }
        let step = f64::from(out.div_ceil(CANVAS_STEPS_PER_OUTPUT).max(1));
        let stepped = f64::from(out) + ((wanted - f64::from(out)) / step).ceil() * step;
        stepped.min(most) as u32
    };
    let size = [side(frame[0], output[0]), side(frame[1], output[1])];
    (size != output).then_some(size)
}

/// `size`, a canvas of [`canvas_size`] (`None` for the output size), with no side past `most`,
/// the largest image side the compositor makes, nor below the output side: a sharper canvas is a
/// best effort, so a GPU that makes less only draws it less sharp. `None` when that is the output.
pub fn within_side(size: Option<[u32; 2]>, most: Option<u32>, output: [u32; 2]) -> Option<[u32; 2]> {
    let (Some(size), Some(most)) = (size, most) else { return size };
    let size = [size[0].min(most).max(output[0]), size[1].min(most).max(output[1])];
    (size != output).then_some(size)
}

/// The widest the text of clip `held` of `layer` is shown, in parts of the output width: the
/// width it has in the frame (its natural width, or the frame's), times the largest content zoom,
/// the largest scale of the layer and of every group around it (`scale_around`), for a frame laid
/// in a parent of `parent` pixels in an output `output_width` pixels wide. The text is rasterized
/// sharp for that width ([`crate::text_raster_scale`]).
fn widest_text(layer: &Layer, held: &LayerClip, parent: [f64; 2], scale_around: f64, output_width: f64) -> Option<f64> {
    let text = held.clip.text.as_ref()?;
    let frame = frame_size(layer, parent, &SourceAspects::default());
    let content = &held.content;
    let zooms = content.keyframes.get(&ContentProperty::Zoom).map_or(&[][..], Vec::as_slice);
    let zoom = zooms.iter().map(|key| key.value.abs()).filter(|value| value.is_finite()).fold(content.zoom.abs(), f64::max);
    let width = natural_text(layer).then(|| text_box(text, parent[1])).flatten().map_or(frame[0], |[w, _]| w);
    // Past the canvas cap the frame is only stretched, so a larger raster adds nothing.
    let scale = max_scale(layer) * scale_around;
    let canvas = (frame[0] * scale).clamp(output_width, canvas_side_cap(output_width as u32));
    let scale = if frame[0] > 0.0 { scale.min(canvas / frame[0]) } else { scale };
    let widest = width * zoom * scale / output_width;
    (widest.is_finite() && widest > 0.0).then_some(widest)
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
/// `x`, `y` are where the anchor of the frame is in the parent, so a frame that grows (its content
/// pushes it out) grows around its anchor, which stays put (user chốt 2026-12-19). The frame turns,
/// scales and skews around its anchor; the order is scale, then skew, then turn (tạm, chờ user
/// duyệt). The anchor of the path's equations moves the pivot without moving the frame (user chốt
/// 2026-12-12). A value that is not finite fails with the layer, the field and the time (user chốt
/// 2026-12-12).
pub fn layer_place(layer: &Layer, at: Time, parent: [f64; 2], sources: &SourceAspects) -> Result<LayerPlace, RenderError> {
    layer_place_sized(layer, at, parent, frame_size(layer, parent, sources))
}

/// [`layer_place`] with the frame of the layer already measured: `frame` pixels at scale 1.
pub fn layer_place_sized(layer: &Layer, at: Time, parent: [f64; 2], frame: [f64; 2]) -> Result<LayerPlace, RenderError> {
    let motion = &layer.motion;
    let mut x = motion_value(layer, LayerProperty::X, motion.x, at)?;
    let mut y = motion_value(layer, LayerProperty::Y, motion.y, at)?;
    let scale = motion_value(layer, LayerProperty::Scale, motion.scale, at)?;
    let mut rotation = motion_value(layer, LayerProperty::Rotation, motion.rotation, at)?;
    let mut skew = [motion_value(layer, LayerProperty::SkewX, motion.skew_x, at)?, motion_value(layer, LayerProperty::SkewY, motion.skew_y, at)?];
    let opacity = motion_value(layer, LayerProperty::Opacity, motion.opacity, at)?.clamp(0.0, 1.0);
    let mut anchor = motion.anchor;
    let placed = motion.anchor;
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
    // The anchor of the layer is at x, y; the pivot in the parent, in pixels, is where the anchor
    // of the path is while the frame stands unturned.
    let pivot = [x * pw + (anchor[0] - placed[0]) * w, y * ph + (anchor[1] - placed[1]) * h];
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
    /// The frames of the layers with `auto_size`, measured once, in parts of their parent frame.
    frames: HashMap<LayerId, [f64; 2]>,
    /// The picture sources measured for the scene.
    sources: SourceAspects,
    /// Why the frame of a layer cannot be pushed out by its content ([`frame_problem`]).
    problems: HashMap<LayerId, String>,
    /// The canvas size of the layers whose canvas is not the output size ([`canvas_size`]).
    canvases: HashMap<LayerId, [u32; 2]>,
}

impl LayerScene {
    /// The scene of `project`, whose picture sources are measured in `sources` (see
    /// [`SourceAspects::gather`]).
    pub fn new(project: LayerProject, sources: SourceAspects) -> LayerScene {
        let (flat, places) = project.flat_view();
        let mut lanes = HashMap::new();
        let mut frames = HashMap::new();
        let mut problems = HashMap::new();
        struct Found<'a> {
            lanes: &'a mut HashMap<LayerId, FlatTrack>,
            frames: &'a mut HashMap<LayerId, [f64; 2]>,
            problems: &'a mut HashMap<LayerId, String>,
            canvases: &'a mut HashMap<LayerId, [u32; 2]>,
            sources: &'a SourceAspects,
            output: [u32; 2],
        }
        /// `parent`: the parent frame in pixels; `scale_around`: the largest scale of the groups
        /// around the tracks; `output_width`: the output width in pixels.
        fn collect(tracks: &[Track], found: &mut Found, parent: [f64; 2], scale_around: f64, output_width: f64) {
            for layer in tracks.iter().flat_map(|track| &track.layers) {
                if layer.frame.auto_size {
                    let [w, h] = frame_size(layer, parent, found.sources);
                    found.frames.insert(layer.id, [w / parent[0], h / parent[1]]);
                    if let Some(problem) = frame_problem(layer, found.sources) {
                        found.problems.insert(layer.id, problem);
                    }
                }
                // A frame shown larger than the output gets a canvas as large, so it stays sharp.
                if let Some(size) = canvas_size(frame_size(layer, parent, found.sources), scale_around * max_scale(layer), found.output) {
                    found.canvases.insert(layer.id, size);
                }
                if layer.is_group() {
                    collect(&layer.tracks, found, frame_size(layer, parent, found.sources), scale_around * max_scale(layer), output_width);
                } else {
                    let mut clips: Vec<Clip> = layer
                        .clips
                        .iter()
                        .map(|held| {
                            let mut clip = held.clip.clone();
                            // A text is rasterized for the widest it is shown on the output (the
                            // placement of a text clip of the flat model said so), so it stays
                            // sharp under the scale of its layer and of the groups around it.
                            if let Some(width) = widest_text(layer, held, parent, scale_around, output_width) {
                                clip.placement = Some(ClipPlacement { x: 0.0, y: 0.0, width });
                            }
                            clip
                        })
                        .collect();
                    // The slot of a template sits on the layer; a lone clip of an empty slot
                    // draws nothing, as an empty slot of the flat model.
                    if let ([clip], Some(slot)) = (clips.as_mut_slice(), &layer.slot) {
                        clip.slot.get_or_insert_with(|| slot.clone());
                    }
                    found.lanes.insert(layer.id, FlatTrack { origin: Default::default(), kind: Default::default(), clips, transitions: layer.transitions.clone(), locked: false, hidden: false, subtitle: None });
                }
            }
        }
        let mut canvases = HashMap::new();
        let output = [f64::from(project.output.width), f64::from(project.output.height)];
        let pixels = [project.output.width, project.output.height.max(1)];
        collect(&project.tracks, &mut Found { lanes: &mut lanes, frames: &mut frames, problems: &mut problems, canvases: &mut canvases, sources: &sources, output: pixels }, output, 1.0, output[0]);
        LayerScene { project, flat, places, lanes, frames, sources, problems, canvases }
    }

    /// [`frame_size`] of `layer` in a parent of `parent` pixels; a frame pushed out by its content
    /// is measured once, when the scene is made.
    pub fn frame_size(&self, layer: &Layer, parent: [f64; 2]) -> [f64; 2] {
        match self.frames.get(&layer.id) {
            Some([w, h]) => [w * parent[0], h * parent[1]],
            None => frame_size(layer, parent, &self.sources),
        }
    }

    /// The size of the canvas layer `id` draws on when it has one of its own, `None` for the
    /// output size ([`canvas_size`]).
    pub fn canvas_size(&self, id: LayerId) -> Option<[u32; 2]> {
        self.canvases.get(&id).copied()
    }

    /// The picture sources measured for the scene.
    pub fn sources(&self) -> &SourceAspects {
        &self.sources
    }

    /// Why the frame of layer `id` cannot be pushed out by its content ([`frame_problem`]).
    pub fn frame_problem(&self, id: LayerId) -> Option<&str> {
        self.problems.get(&id).map(String::as_str)
    }

    /// [`layer_place`] with the frame measured by the scene ([`Self::frame_size`]).
    pub fn layer_place(&self, layer: &Layer, at: Time, parent: [f64; 2]) -> Result<LayerPlace, RenderError> {
        layer_place_sized(layer, at, parent, self.frame_size(layer, parent))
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

/// The point of `corners` at `uv` of the frame (bilinear, exact for a frame that is not in
/// perspective).
fn corner_point(corners: &[[f64; 2]; 4], [u, v]: [f64; 2]) -> [f64; 2] {
    let w = [(1.0 - u) * (1.0 - v), u * (1.0 - v), u * v, (1.0 - u) * v];
    [0, 1].map(|axis| corners.iter().zip(w).map(|(c, w)| c[axis] * w).sum())
}

/// Where the follow of layer `id` puts it `at` ticks from its start, as the values of its X, Y,
/// Scale and Rotation that draw the frame there without the follow: the anchor moves by as much as
/// the follow moves it, the scale by the ratio of the top edge, the rotation by the turn of the top
/// edge (in pixels of the parent frame). For [`crate::layer_edit::bake_layer_follow`]. The groups
/// around the layer keep their own follow; a group is placed at the time clamped into it, which
/// only matters at its very end, since a layer always lies inside its group. Refused as
/// [`crate::layer_edit::EditError::NoPose`] when the layer is not in the scene, the motion track
/// has no box then, or the frame is flat, and as [`crate::layer_edit::EditError::BakeDistorts`]
/// when the followed frame is not the frame moved, scaled and turned (a corner off by more than
/// [`BAKE_TOLERANCE`] of the top edge): the bake would distort it.
pub fn follow_pose(scene: &LayerScene, id: LayerId, at: Time) -> Result<crate::layer_edit::LayerPose, crate::layer_edit::EditError> {
    let (pose, before, after) = follow_pose_parts(scene, id, at).ok_or(crate::layer_edit::EditError::NoPose { id, at })?;
    let (place, moved, parent, anchor_before, anchor_after, turn, ratio) = (before.0, after, before.1, before.2, before.3, pose.1, pose.2);
    let (sine, cosine) = turn.to_radians().sin_cos();
    let px = |p: [f64; 2]| [p[0] * parent[0], p[1] * parent[1]];
    let (from, to) = (px(anchor_before), px(anchor_after));
    let top = { let e = [(moved[1][0] - moved[0][0]) * parent[0], (moved[1][1] - moved[0][1]) * parent[1]]; e[0].hypot(e[1]) };
    for (c0, c1) in place.iter().zip(&moved) {
        let (d, got) = (px(*c0), px(*c1));
        let (dx, dy) = ((d[0] - from[0]) * ratio, (d[1] - from[1]) * ratio);
        let want = [to[0] + cosine * dx - sine * dy, to[1] + sine * dx + cosine * dy];
        if (want[0] - got[0]).hypot(want[1] - got[1]) > BAKE_TOLERANCE * top.max(1.0) {
            return Err(crate::layer_edit::EditError::BakeDistorts { id, at });
        }
    }
    Ok(pose.0)
}

/// How far (in parts of the top edge) a corner of a followed frame may sit from where moving,
/// scaling and turning the frame puts it, for [`follow_pose`] to bake it.
pub const BAKE_TOLERANCE: f64 = 0.01;

type PoseParts = ((crate::layer_edit::LayerPose, f64, f64), ([[f64; 2]; 4], [f64; 2], [f64; 2], [f64; 2]), [[f64; 2]; 4]);

/// [`follow_pose`]: the pose, the turn and the scale ratio; the frame before the follow, the size
/// of the parent in pixels and the anchor before and after; the frame after the follow.
fn follow_pose_parts(scene: &LayerScene, id: LayerId, at: Time) -> Option<PoseParts> {
    fn walk<'a>(tracks: &'a [Track], id: LayerId, path: &mut Vec<&'a Layer>) -> bool {
        for layer in tracks.iter().flat_map(|track| &track.layers) {
            path.push(layer);
            if layer.id == id || walk(&layer.tracks, id, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut chain = Vec::new();
    if !walk(&scene.project().tracks, id, &mut chain) {
        return None;
    }
    let (target, around) = chain.split_last()?;
    let output = [f64::from(scene.project().output.width), f64::from(scene.project().output.height)];
    let mut parent = output;
    let time = around.iter().fold(target.start.saturating_add(at), |sum, layer| sum.saturating_add(layer.start));
    let mut start = Time::ZERO;
    let mut map = frame_map(&UNIT_CORNERS)?;
    for layer in around {
        start = start.saturating_add(layer.start);
        let offset = time.saturating_sub(start).clamp(Time::ZERO, layer.duration.saturating_sub(Time::from_ticks(1)).max(Time::ZERO));
        let place = scene.layer_place(layer, offset, parent).ok()?;
        let local = scene.tracked_corners(layer, None, place.corners, &map, time).ok()?;
        let corners = local.map(|c| map.apply(c).unwrap_or([f64::NAN, f64::NAN]));
        map = frame_map(&corners)?;
        parent = place.frame;
    }
    let place = scene.layer_place(target, at, parent).ok()?;
    let shown = (!target.is_group()).then(|| target.clips.iter().rposition(|held| held.clip.start <= at)).flatten();
    let moved = scene.tracked_corners(target, shown, place.corners, &map, time).ok()?;
    let anchor = target.motion.anchor;
    let (before, after) = (corner_point(&place.corners, anchor), corner_point(&moved, anchor));
    let edge = |c: &[[f64; 2]; 4]| [(c[1][0] - c[0][0]) * parent[0], (c[1][1] - c[0][1]) * parent[1]];
    let (e0, e1) = (edge(&place.corners), edge(&moved));
    let (l0, l1) = (e0[0].hypot(e0[1]), e1[0].hypot(e1[1]));
    if !(l0 > 0.0 && l1.is_finite()) {
        return None;
    }
    let motion = &target.motion;
    let value = |property| crate::layer_edit::layer_value_at(motion, property, at);
    let turn = (e1[1].atan2(e1[0]) - e0[1].atan2(e0[0])).to_degrees();
    let turn = (turn + 540.0).rem_euclid(360.0) - 180.0;
    let pose = crate::layer_edit::LayerPose {
        x: value(LayerProperty::X) + after[0] - before[0],
        y: value(LayerProperty::Y) + after[1] - before[1],
        scale: value(LayerProperty::Scale) * l1 / l0,
        rotation: value(LayerProperty::Rotation) + turn,
    };
    [pose.x, pose.y, pose.scale, pose.rotation].iter().all(|v| v.is_finite()).then_some(((pose, turn, l1 / l0), (place.corners, parent, before, after), moved))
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

    #[test]
    fn a_stabilized_picture_is_cut_by_its_box() {
        // A picture in picture: half the frame, in its middle; stabilized with a zoom of 1.5 and a
        // shift, which takes the picture past its box.
        let content = ContentPlacement { fit: ContentFit::Stretch, pan: [0.5, 0.5], zoom: 0.5, rotation: 0.0, crop: ContentCrop::default(), frame: [1600.0, 900.0] };
        let warp = crate::stabilize::PictureWarp { m: [1.5, 0.0, -0.2, 0.0, 1.5, -0.3] };
        let transform = ClipTransform { stabilize: Some(warp), ..ClipTransform::default() };
        let resolved = PictureLayout::Content(content).resolve(&transform, 16.0 / 9.0, (0.0, 0.0));
        // Drawn on the box, the picture moved inside it by the first pass.
        close(resolved.corners, [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
        let cut = resolved.cut.expect("the box cuts the stabilized picture");
        close(cut, UNIT_CORNERS.map(|point| warp.apply(point)));
        // Without stabilization nothing is cut.
        assert_eq!(PictureLayout::Content(content).resolve(&ClipTransform::default(), 16.0 / 9.0, (0.0, 0.0)).cut, None);
    }

    /// Backlog 8(a): the canvas of a frame is as large as the frame shows on the output, never
    /// less than the output, at most twice it on each side and the texture limit.
    #[test]
    fn a_canvas_is_the_size_the_frame_shows_within_its_caps() {
        assert_eq!(canvas_size([1920.0, 1080.0], 1.0, [1920, 1080]), None, "the output size");
        assert_eq!(canvas_size([960.0, 540.0], 1.5, [1920, 1080]), None, "smaller than the output keeps the output size");
        assert_eq!(canvas_size([1920.0, 540.0], 1.5, [1920, 1080]), Some([2880, 1080]), "each side on its own");
        assert_eq!(canvas_size([1920.0, 1080.0], 1.01, [1920, 1080]), Some([2160, 1215]), "rounded up to an eighth of the output");
        assert_eq!(canvas_size([1920.0, 1080.0], 1.1, [1920, 1080]), canvas_size([1920.0, 1080.0], 1.12, [1920, 1080]), "near scales share a size");
        assert_eq!(canvas_size([1920.0, 1080.0], 10.0, [1920, 1080]), Some([3840, 2160]), "twice the output at most");
        assert_eq!(canvas_size([10000.0, 10000.0], 1.0, [10000, 10000]), None, "an output past the cap keeps its size");
        assert_eq!(canvas_size([8000.0, 100.0], 4.0, [8000, 100]), Some([16000, 200]), "twice the output on each side");
        assert_eq!(canvas_size([9000.0, 100.0], 4.0, [9000, 100]), Some([MAX_CANVAS_SIDE, 200]), "the texture limit");
        assert_eq!(canvas_size([1920.0, 1080.0], 1e9, [1920, 1080]), Some([3840, 2160]), "a huge scale stops at the cap");
    }

    /// Review 3: a canvas past what the GPU makes is clamped to it, never below the output, so a
    /// 5K or 8K project scaled up still draws on a GPU limited to 8192.
    #[test]
    fn a_canvas_past_the_gpu_limit_is_clamped_to_it() {
        let output = [7680, 4320];
        let size = canvas_size([7680.0, 4320.0], 2.0, output);
        assert_eq!(size, Some([15360, 8640]));
        assert_eq!(within_side(size, Some(8192), output), Some([8192, 8192]));
        assert_eq!(within_side(size, None, output), size, "no limit known");
        assert_eq!(within_side(Some([9000, 4320]), Some(7680), output), None, "clamped to the output is the output");
        assert_eq!(within_side(None, Some(4096), output), None, "the output size stays, its own limit is checked elsewhere");
        assert_eq!(canvas_size([1920.0, 1080.0], f64::NAN, [1920, 1080]), None, "a scale that is not a number");
    }

    /// The factors of a path count in the largest scale, the larger of its axes.
    #[test]
    fn the_largest_scale_counts_keyframes_and_the_path() {
        let mut moving = layer();
        moving.motion.scale = 1.5;
        assert!((max_scale(&moving) - 1.5).abs() < 1e-9);
        moving.motion.path = Some(serde_json::from_value(serde_json::json!({"x": "0", "y": "0", "scale_x": "0.5", "scale_y": "-2"})).expect("a path"));
        assert!((max_scale(&moving) - 3.0).abs() < 1e-9, "{}", max_scale(&moving));
        moving.motion.path = Some(serde_json::from_value(serde_json::json!({"x": "0", "y": "0", "scale_x": "1 / 0"})).expect("a path"));
        assert!((max_scale(&moving) - 1.5).abs() < 1e-9, "a factor that is not finite is left to the render to report");
    }

    fn content(fit: ContentFit) -> ContentPlacement {
        ContentPlacement { fit, pan: [0.5, 0.5], zoom: 1.0, rotation: 0.0, crop: ContentCrop::default(), frame: [1920.0, 1080.0] }
    }

    /// A measure for the tests: half the size wide per character of the longest line, 1.2 the
    /// size high per line.
    fn fake_measure(text: &TextContent) -> Option<[f64; 2]> {
        let size = f64::from(text.size);
        let longest = text.content.lines().map(|line| line.chars().count()).max().unwrap_or(0);
        Some([longest as f64 * size * 0.5, size * 1.2 * text.content.lines().count() as f64])
    }

    fn text_layer(texts: &[&str]) -> Layer {
        set_text_measure(fake_measure);
        let mut layer = Layer::new(LayerId(1), LayerKind::Text, Time::ZERO, Time::from_ticks(90_000));
        layer.frame.auto_size = true;
        for (index, content) in texts.iter().enumerate() {
            let text: TextContent = serde_json::from_value(serde_json::json!({"content": content, "size": 0.1})).expect("a text");
            layer.clips.push(LayerClip::new(crate::edit::text_clip(Time::from_ticks(index as i64 * 1000), Time::from_ticks(1000), text)));
        }
        layer
    }

    #[test]
    fn an_auto_size_frame_is_the_largest_text_box_of_its_clips_and_the_padding() {
        let mut layer = text_layer(&["Hi", "Hello"]);
        layer.frame.padding = 0.01;
        let [w, h] = frame_size(&layer, [1920.0, 1080.0], &SourceAspects::default());
        // "Hello": 5 * 0.05 * 1080 = 270 px wide, 0.12 * 1080 = 129.6 px high, plus 19.2 px each side.
        assert!((w - (270.0 + 38.4)).abs() < 1e-3 && (h - (129.6 + 38.4)).abs() < 1e-3, "{w} {h}");
        // An animation that grows the text grows the frame, so it is not cut.
        layer.clips[1].clip.animation.enter = Some(crate::project::AnimationRef { preset: "zoom-in".into(), duration: Time::from_ticks(100) });
        let grown = crate::clip_animation::animation_max_scale(&layer.clips[1].clip.animation);
        let [w, _] = frame_size(&layer, [1920.0, 1080.0], &SourceAspects::default());
        assert!((w - (270.0 * grown.max(1.0) + 38.4)).abs() < 1e-3, "{w} {grown}");
        // A zoom keyframe grows the frame as the static zoom does, as widest_text counts it.
        layer.clips[1].clip.animation.enter = None;
        layer.clips[1].content.keyframes.insert(ContentProperty::Zoom, vec![crate::Keyframe { at: Time::ZERO, value: 2.0, easing: Default::default() }]);
        let [w, _] = frame_size(&layer, [1920.0, 1080.0], &SourceAspects::default());
        assert!((w - (540.0 + 38.4)).abs() < 1e-3, "{w}");
        // A frame set by hand ignores the text.
        layer.frame.auto_size = false;
        assert_eq!(frame_size(&layer, [1920.0, 1080.0], &SourceAspects::default()), [1920.0, 1080.0]);
    }

    #[test]
    fn the_text_of_an_auto_size_layer_keeps_its_natural_size_in_the_largest_frame() {
        // "Hi" is 108 x 129.6 px; the frame is that of "Hello\nWorld", 270 x 259.2 px.
        let layer = text_layer(&["Hi", "Hello\nWorld"]);
        let frame = frame_size(&layer, [1920.0, 1080.0], &SourceAspects::default());
        let placement = ContentPlacement { frame, ..content(ContentFit::Contain) };
        let short = layer.clips[0].clip.text.as_ref();
        let zoom = natural_zoom(&layer, short, &placement, 1080.0);
        let fitted = fitted_size(ContentFit::Contain, 108.0 / 129.6, frame);
        assert!((zoom - 0.5).abs() < 1e-3 && (fitted[0] * zoom - 108.0).abs() < 1e-3, "\"Hi\" is 108 px wide, not stretched to the frame: {zoom}");
        let mut video = layer.clone();
        video.kind = LayerKind::Video;
        assert_eq!(natural_zoom(&video, short, &placement, 1080.0), 1.0, "only text and subtitle layers");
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
        let place = layer_place(&layer(), Time::ZERO, [1920.0, 1080.0], &SourceAspects::default()).unwrap();
        assert!(place.is_parent_frame());
        assert_eq!(place.frame, [1920.0, 1080.0]);
    }

    #[test]
    fn rotation_turns_the_frame_around_its_anchor_in_pixels() {
        let mut layer = layer();
        layer.frame.width = 0.5;
        layer.frame.aspect = Some(1.0);
        layer.motion.rotation = 90.0;
        let place = layer_place(&layer, Time::ZERO, [1920.0, 1080.0], &SourceAspects::default()).unwrap();
        assert!(!place.is_parent_frame());
        // A 960 px square around the middle, turned a quarter clockwise: the top-left corner goes
        // to the top-right.
        let (h, v) = (480.0 / 1920.0, 480.0 / 1080.0);
        close(place.corners, [[0.5 + h, 0.5 - v], [0.5 + h, 0.5 + v], [0.5 - h, 0.5 + v], [0.5 - h, 0.5 - v]]);
    }

    #[test]
    fn x_and_y_place_the_anchor_which_scale_turns_around() {
        let mut layer = layer();
        layer.frame.width = 0.5;
        layer.motion.anchor = [0.0, 0.0];
        (layer.motion.x, layer.motion.y) = (0.25, 0.25);
        let still = layer_place(&layer, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap();
        // The top-left corner (the anchor) is at x, y.
        close(still.corners, [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
        layer.motion.scale = 2.0;
        let scaled = layer_place(&layer, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap();
        // Scaled around the top-left corner, which stays.
        close(scaled.corners, [[0.25, 0.25], [1.25, 0.25], [1.25, 1.25], [0.25, 1.25]]);
        // The default anchor is the middle: x, y are the centre, as before.
        let mut centred = self::layer();
        centred.frame.width = 0.5;
        close(layer_place(&centred, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap().corners, [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
    }

    #[test]
    fn a_frame_pushed_out_by_its_text_grows_around_its_anchor() {
        // Anchored at the middle of its bottom edge, at y 0.9: a longer text grows the frame up and
        // to both sides, the bottom edge stays at 0.9.
        let parent = [1920.0, 1080.0];
        for texts in [&["Hi"][..], &["Hello world"][..]] {
            let mut layer = text_layer(texts);
            layer.motion.anchor = [0.5, 1.0];
            layer.motion.y = 0.9;
            let corners = layer_place(&layer, Time::ZERO, parent, &SourceAspects::default()).unwrap().corners;
            assert!((corners[2][1] - 0.9).abs() < 1e-9 && (corners[3][1] - 0.9).abs() < 1e-9, "{corners:?}");
            assert!(((corners[2][0] + corners[3][0]) / 2.0 - 0.5).abs() < 1e-9, "{corners:?}");
            // Turned a quarter, it grows along its own turned axes: the anchor still stays.
            layer.motion.rotation = 90.0;
            let turned = layer_place(&layer, Time::ZERO, parent, &SourceAspects::default()).unwrap().corners;
            let bottom = [(turned[2][0] + turned[3][0]) / 2.0, (turned[2][1] + turned[3][1]) / 2.0];
            assert!((bottom[0] - 0.5).abs() < 1e-9 && (bottom[1] - 0.9).abs() < 1e-9, "{turned:?}");
        }
    }

    #[test]
    fn a_short_text_sits_in_the_pushed_frame_by_the_anchor() {
        // "Hi" (108 x 129.6 px) in the frame of "Hello\nWorld" (270 x 259.2 px).
        let mut layer = text_layer(&["Hi", "Hello\nWorld"]);
        let parent = [1920.0, 1080.0];
        let frame = frame_size(&layer, parent, &SourceAspects::default());
        let lay = |layer: &Layer| {
            let mut placement = ContentPlacement { frame, ..content(ContentFit::Contain) };
            natural_layout(layer, &layer.clips[0], &mut placement, parent, &SourceAspects::default());
            placement
        };
        let centred = lay(&layer);
        assert_eq!(centred.pan, [0.5, 0.5], "the default anchor centres it");
        layer.motion.anchor = [0.5, 1.0];
        let low = lay(&layer);
        let corners = low.box_corners(108.0 / 129.6, &ClipTransform::default());
        assert!((corners[2][1] - 1.0).abs() < 1e-6 && (low.pan[0] - 0.5).abs() < 1e-9, "the bottom of the box is the bottom of the frame: {corners:?}");
    }

    #[test]
    fn a_short_text_keeps_its_natural_size_by_an_off_centre_anchor_whatever_the_fit() {
        // "Hi" (108 x 129.6 px) in the frame of "Hello\nWorld" (270 x 259.2 px), anchored at the
        // bottom-left corner: whatever the fit, it is drawn at its own size in that corner.
        let mut layer = text_layer(&["Hi", "Hello\nWorld"]);
        layer.motion.anchor = [0.0, 1.0];
        let parent = [1920.0, 1080.0];
        let frame = frame_size(&layer, parent, &SourceAspects::default());
        for fit in [ContentFit::Contain, ContentFit::Cover, ContentFit::Stretch] {
            for zoom in [1.0, 0.5] {
                let mut placement = ContentPlacement { frame, zoom, ..content(fit) };
                natural_layout(&layer, &layer.clips[0], &mut placement, parent, &SourceAspects::default());
                let c = placement.box_corners(108.0 / 129.6, &ClipTransform::default());
                let (w, h) = (c[1][0] - c[0][0], c[3][1] - c[0][1]);
                assert!((w - zoom * 108.0 / 270.0).abs() < 1e-6 && (h - zoom * 129.6 / 259.2).abs() < 1e-6, "{fit:?} {zoom}: its own size: {c:?}");
                assert!(c[0][0].abs() < 1e-6 && (c[3][1] - 1.0).abs() < 1e-6, "{fit:?} {zoom}: in the bottom-left corner: {c:?}");
            }
        }
    }

    /// The sources of `project` measured for the tests: "wide" sources are 2:1, the rest square.
    fn fake_sources(project: &LayerProject) -> SourceAspects {
        SourceAspects::gather(project, |source| Ok(if source.contains("wide") { 2.0 } else { 1.0 }))
    }

    /// A one-track project of `layers` in a 1920 x 1080 output.
    fn project_of(layers: Vec<Layer>) -> LayerProject {
        LayerProject { version: crate::project::SUPPORTED_VERSION, output: serde_json::from_str(r#"{"width":1920,"height":1080,"frame_rate":{"num":30,"den":1}}"#).unwrap(), tracks: vec![Track { layers, ..Track::default() }], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() }
    }

    /// A video layer with `auto_size` showing `source`, half the parent wide.
    fn picture_layer(source: &str) -> Layer {
        let mut layer = layer();
        let mut clip = crate::project::tests_support::clip();
        clip.source = source.into();
        layer.clips.push(LayerClip::new(clip));
        layer.frame.width = 0.5;
        layer.frame.auto_size = true;
        layer
    }

    #[test]
    fn a_picture_pushing_its_frame_out_gets_its_turned_and_zoomed_bounding_box() {
        let mut layer = layer();
        let mut clip = crate::project::tests_support::clip();
        clip.source = "wide.mp4".into();
        layer.clips.push(LayerClip::new(clip));
        layer.frame.width = 0.5;
        layer.frame.auto_size = true;
        let sources = fake_sources(&project_of(vec![layer.clone()]));
        let parent = [1000.0, 1000.0];
        // 500 px wide, 2:1: a 500 x 250 frame, whatever the aspect set by hand.
        layer.frame.aspect = Some(1.0);
        let [w, h] = frame_size(&layer, parent, &sources);
        assert!((w - 500.0).abs() < 1e-9 && (h - 250.0).abs() < 1e-9, "{w} {h}");
        // Turned a quarter and zoomed twice: 500 x 1000.
        layer.clips[0].content.rotation = 90.0;
        layer.clips[0].content.zoom = 2.0;
        let [w, h] = frame_size(&layer, parent, &sources);
        assert!((w - 500.0).abs() < 1e-6 && (h - 1000.0).abs() < 1e-6, "{w} {h}");
        // The picture is drawn at that natural size in the frame: nothing cut.
        let mut placement = content_placement(&layer, 0, &layer.clips[0].content, Time::ZERO, [w, h]).unwrap().0;
        natural_layout(&layer, &layer.clips[0], &mut placement, parent, &sources);
        let corners = placement.box_corners(2.0, &ClipTransform::default());
        for corner in corners {
            assert!(corner.iter().all(|v| (-1e-9..=1.0 + 1e-9).contains(v)), "{corners:?}");
        }
        // Off, the frame is the one set by hand.
        layer.frame.auto_size = false;
        assert_eq!(frame_size(&layer, parent, &sources), [500.0, 500.0]);
    }

    #[test]
    fn a_picture_that_cannot_be_measured_is_a_problem_not_a_silent_hand_frame() {
        let layer = picture_layer("gone.mp4");
        let project = project_of(vec![layer.clone()]);
        let sources = SourceAspects::gather(&project, |_| Err("the file is gone".into()));
        let problem = frame_problem(&layer, &sources).expect("a problem");
        assert!(problem.contains("gone.mp4") && problem.contains("the file is gone"), "{problem}");
        // A source nobody measured is a problem too, never the hand frame without a word.
        assert!(frame_problem(&layer, &SourceAspects::default()).unwrap().contains("not measured"));
        let scene = LayerScene::new(project.clone(), sources);
        assert!(scene.frame_problem(layer.id).is_some());
        // Measured, no problem; a layer without auto_size never has one.
        let scene = LayerScene::new(project.clone(), fake_sources(&project));
        assert_eq!(scene.frame_problem(layer.id), None);
        let mut off = layer.clone();
        off.frame.auto_size = false;
        assert_eq!(frame_problem(&off, &SourceAspects::default()), None);
    }

    #[test]
    fn the_sources_gathered_are_those_of_pushed_pictures_only() {
        let mut hand = picture_layer("hand.mp4");
        hand.id = LayerId(2);
        hand.frame.auto_size = false;
        let project = project_of(vec![picture_layer("wide.mp4"), hand]);
        let mut asked = Vec::new();
        SourceAspects::gather(&project, |source| {
            asked.push(source.to_owned());
            Ok(1.0)
        });
        assert_eq!(asked, ["wide.mp4"]);
    }

    #[test]
    fn the_scene_measures_a_pushed_frame_once() {
        let layer = text_layer(&["Hello"]);
        let id = layer.id;
        let project = project_of(vec![layer.clone()]);
        let scene = LayerScene::new(project, SourceAspects::default());
        assert!(scene.frames.contains_key(&id));
        let parent = [960.0, 540.0];
        let [a, b] = [scene.frame_size(&layer, parent), frame_size(&layer, parent, &SourceAspects::default())];
        assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9, "{a:?} {b:?}");
        // A scene of the project with a longer text measures a wider frame.
        let longer = text_layer(&["Hello, a much longer text"]);
        let scene = LayerScene::new(project_of(vec![longer.clone()]), SourceAspects::default());
        assert!(scene.frame_size(&longer, parent)[0] > a[0] + 1.0);
    }

    #[test]
    fn skew_leans_the_frame_into_a_parallelogram() {
        let mut layer = layer();
        layer.motion.skew_x = 45.0;
        let place = layer_place(&layer, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap();
        close(place.corners, [[-0.5, 0.0], [0.5, 0.0], [1.5, 1.0], [0.5, 1.0]]);
    }

    #[test]
    fn path_equations_of_scale_and_anchor_are_read() {
        let mut layer = layer();
        let mut path = crate::MotionPath::new("", "", None);
        path.scale_x = Some("0.5".into());
        path.anchor_x = Some("0".into());
        layer.motion.path = Some(path);
        let place = layer_place(&layer, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap();
        close(place.corners, [[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]]);
    }

    #[test]
    fn a_path_value_that_is_not_finite_fails_with_the_layer_field_and_time() {
        let mut layer = layer();
        let mut path = crate::MotionPath::new("exp(1000 * t)", "", None);
        path.skew_x = Some("0".into());
        layer.motion.path = Some(path);
        let error = layer_place(&layer, Time::from_ticks(90_000), [1000.0, 1000.0], &SourceAspects::default()).unwrap_err();
        assert!(error.0.contains("layer 1") && error.0.contains("motion.path.x") && error.0.contains("1.000 s"), "{error}");
        let mut layer = self::layer();
        let mut path = crate::MotionPath::new("", "", None);
        path.scale_y = Some("exp(1000)".into());
        layer.motion.path = Some(path);
        let error = layer_place(&layer, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap_err();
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
        let outer = layer_place(&group, Time::ZERO, [1000.0, 1000.0], &SourceAspects::default()).unwrap();
        let place = layer_place(&inner, Time::ZERO, outer.frame, &SourceAspects::default()).unwrap();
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
        let place = layer_place(&layer(), Time::ZERO, [1920.0, 1080.0], &SourceAspects::default()).unwrap();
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
        let project = LayerProject { version: crate::project::SUPPORTED_VERSION, output: serde_json::from_str(r#"{"width":64,"height":36,"frame_rate":{"num":30,"den":1}}"#).unwrap(), tracks: vec![Track { layers: vec![group], hidden: true, ..Track::default() }], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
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
