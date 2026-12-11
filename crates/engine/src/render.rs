//! The render loop: scheduler results driven through decoder, compositor and sink traits.
//!
//! This module holds no GPU, FFmpeg or platform code. A backend implements [`Decoder`],
//! [`Compositor`] and [`FrameSink`]; the D3D12 one lives in the `d3d12-backend` crate. A Vulkan
//! backend would implement the same traits and leave the project model and scheduler untouched.
//!
//! The loop is single threaded. Within one output frame it decodes the frames of a layer, calls
//! [`Decoder::wait_idle`] on every decoder involved, composites, and reads the result. Decoders are
//! opened per clip the first time the clip is needed and dropped once the clip is no longer in use.

use crate::audio_mix::{mix_audio_with, AudioSource, MixReport};
use crate::stretch::StretchStates;
use crate::audio_schedule::{MIX_CHANNELS, MIX_SAMPLE_RATE};
use crate::clip_animation::animation_effects;
use crate::keyframe::effects_at;
use crate::keyframe::ClipTransform;
use crate::keyframe::ClipProperty;
use crate::project::{text_step_up, CensorContent, CensorMode, Clip, ClipMatte, Effect, PlacedRect, Project, RegionShape, TextContent, MAX_COMPOUND_DEPTH};
use crate::tracking::{follow_region, RegionBox};
use std::borrow::Cow;
use crate::schedule::{
    frame_count, frame_time, layers_at_frame, ClipClock, LayerContent, Progress, SourceSample,
};
use crate::time::Time;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt;

/// A failure anywhere in the render. The text names the frame or file when it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderError(pub String);

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RenderError {}

impl From<String> for RenderError {
    fn from(message: String) -> Self {
        RenderError(message)
    }
}

impl From<&str> for RenderError {
    fn from(message: &str) -> Self {
        RenderError(message.to_owned())
    }
}

/// Sequential access to the frames of one source.
pub trait Decoder {
    /// A decoded frame, valid at least until the compositor has finished reading it.
    type Frame;

    /// The frame shown at `time` inside the source. Times before the first frame give the first
    /// frame and times after the last frame give the last one.
    fn frame_at(&mut self, time: Time) -> Result<Self::Frame, RenderError>;

    /// Waits until no decode still running can touch a frame this decoder returned. Called after
    /// the frames of a layer are decoded and before they enter the compositor.
    fn wait_idle(&mut self) -> Result<(), RenderError>;
}

/// Identifies one clip of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClipKey {
    /// Index of the track.
    pub track: usize,
    /// Index of the clip in its track.
    pub clip: usize,
}

/// The output frame being composited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameContext {
    /// Index of the output frame.
    pub index: i64,
    /// Start time of the output frame.
    pub time: Time,
}

/// GPU compositing, behind whatever graphics API the backend uses.
///
/// An image has the project's output size and belongs to the compositor. Every image the loop
/// obtains is given back through [`Compositor::release`], exactly once.
pub trait Compositor {
    /// The decoder this backend opens.
    type Decoder: Decoder;
    /// A handle to an image of the project's output size.
    type Image: Copy;

    /// Opens the source of `clip`: the file its `source` names, as written in the project, or for a
    /// text clip its text, drawn into a still picture sharp enough for the widest the clip gets.
    fn open_decoder(&mut self, clip: &Clip) -> Result<Self::Decoder, RenderError>;

    /// Resizes `frame` to the project size, applies the clip's `effects` to it and puts the picture
    /// where `transform` says, with its opacity and rotation. What the picture does not cover is
    /// transparent. `effects` have no keyframes left: they carry the values of this frame. `clock`
    /// is how far the clip has played, for effects that follow it. `matte` cuts the person out of
    /// the picture before the effects (off for a text clip).
    #[allow(clippy::too_many_arguments)]
    fn prepare_clip(
        &mut self,
        key: ClipKey,
        frame: &mut <Self::Decoder as Decoder>::Frame,
        effects: &[Effect],
        matte: &ClipMatte,
        transform: ClipTransform,
        clock: ClipClock,
        at: FrameContext,
    ) -> Result<Self::Image, RenderError>;

    /// Runs the transition `package` from `from` to `to`.
    fn transition(
        &mut self,
        package: &str,
        params: &Map<String, Value>,
        from: Self::Image,
        to: Self::Image,
        progress: Progress,
        at: FrameContext,
    ) -> Result<Self::Image, RenderError>;

    /// Changes `base`, the picture of the tracks below a censor clip, inside `region`, and returns
    /// the result as a new image; the caller still releases `base`. `base` may be the image of
    /// [`Compositor::blank`]. The default refuses, for a backend without censor regions.
    fn censor(&mut self, _base: Self::Image, _region: &CensorRegion, _at: FrameContext) -> Result<Self::Image, RenderError> {
        Err(RenderError("censor regions are not supported by this compositor".to_owned()))
    }

    /// Runs `effects` on `base`, the picture of the tracks below an adjustment clip, and returns
    /// that picture mixed with `base` by the opacity of `transform` (placed as `transform` says, so a
    /// clip with no placement covers the frame), as a new image; the caller still releases `base`.
    /// `base` may be the image of [`Compositor::blank`]. The default refuses, for a backend without
    /// adjustment clips.
    #[allow(clippy::too_many_arguments)]
    fn adjust(&mut self, _key: ClipKey, _base: Self::Image, _effects: &[Effect], _transform: ClipTransform, _clock: ClipClock, _at: FrameContext) -> Result<Self::Image, RenderError> {
        Err(RenderError("adjustment clips are not supported by this compositor".to_owned()))
    }

    /// Runs `effects` on `image`, a picture at the project size (the frame of a compound clip,
    /// with transparency), as on the frame of a clip, and puts it where `transform` says, as a new
    /// image; the caller still releases `image`. The default refuses, for a backend without
    /// compound clips.
    #[allow(clippy::too_many_arguments)]
    fn place_canvas(&mut self, _key: ClipKey, _image: Self::Image, _effects: &[Effect], _transform: ClipTransform, _clock: ClipClock, _at: FrameContext) -> Result<Self::Image, RenderError> {
        Err(RenderError("compound clips are not supported by this compositor".to_owned()))
    }

    /// Draws `top` over `base`.
    fn composite(
        &mut self,
        base: Self::Image,
        top: Self::Image,
        at: FrameContext,
    ) -> Result<Self::Image, RenderError>;

    /// An opaque black image, for frames no clip covers.
    fn blank(&mut self) -> Result<Self::Image, RenderError>;

    /// Waits for `image` and writes it to `rgba` as tightly packed RGBA8 rows.
    fn read(&mut self, image: Self::Image, rgba: &mut Vec<u8>) -> Result<(), RenderError>;

    /// Gives an image back.
    fn release(&mut self, image: Self::Image);

    /// Called once a frame is finished, with the clips it used, so caches built for clips gone
    /// from the project (or not drawn for a while) can be let go.
    fn end_frame(&mut self, _used: &[ClipKey]) {}

    /// Frees whatever is kept only for the next frames, for a caller that stopped rendering
    /// (a paused preview, a finished export). The next frame builds what it needs again.
    fn trim(&mut self) {}
}

/// The box of a censor clip in the output frame and how it hides, see [`Compositor::censor`].
#[derive(Debug, Clone, PartialEq)]
pub struct CensorRegion {
    /// The box before turning, in parts of the frame.
    pub rect: PlacedRect,
    /// Clockwise degrees around the middle of the box.
    pub rotation: f64,
    pub shape: RegionShape,
    /// The points of a [`RegionShape::Polygon`], in parts of the box; empty for the other shapes.
    pub points: Vec<[f64; 2]>,
    /// Softness of the edge, in parts of half the smaller side of the box.
    pub feather: f64,
    /// Strengths in pixels of a 1080-line frame.
    pub mode: CensorMode,
    /// How much of the change shows, 0 to 1.
    pub opacity: f64,
    /// The four corners of the box (top-left, top-right, bottom-right, bottom-left, in the same
    /// parts as `rect`) when it lies in perspective on a planar track: the shape is then the box
    /// warped onto this quadrilateral, and `rect` and `rotation` are not used for the shape.
    pub quad: Option<[[f64; 2]; 4]>,
}

impl CensorRegion {
    /// The region of censor clip `sample` at this frame, for a frame of `output_aspect`. A censor
    /// clip following a track in perspective (a corner pin) gives its pinned corners.
    pub fn of(sample: &SourceSample<'_>, censor: &CensorContent, output_aspect: f64) -> CensorRegion {
        let rect = sample.transform.rect(output_aspect, censor.aspect);
        let quad = sample.transform.pinned_corners(sample.transform.unfollowed_rect(output_aspect, censor.aspect), output_aspect);
        CensorRegion { rect, rotation: sample.transform.rotation, shape: censor.shape, points: censor.points.clone(), feather: censor.feather, mode: censor.mode, opacity: sample.transform.opacity.clamp(0.0, 1.0), quad }
    }
}

/// `effects` (of clip `sample`, at this frame) with the regions that follow a motion track moved
/// where the track puts them and their link dropped, so the compositor reads a still box.
fn regions_now<'a>(project: &Project, sample: &SourceSample<'_>, effects: Cow<'a, [Effect]>, t: Time) -> Cow<'a, [Effect]> {
    if !effects.iter().any(|effect| effect.region.is_some_and(|region| region.link.is_some())) {
        return effects;
    }
    let mut effects = effects.into_owned();
    for effect in &mut effects {
        let Some(region) = effect.region.as_mut() else { continue };
        let Some(link) = region.link.take() else { continue };
        if region.perspective {
            if let Some(corners) = crate::tracking::follow_region_quad(project, sample.model, &link, RegionBox { cx: region.cx, cy: region.cy, w: region.w, h: region.h, angle: region.angle }, t) {
                region.corners = Some(corners);
                continue;
            }
        }
        let moved = follow_region(project, sample.model, &link, RegionBox { cx: region.cx, cy: region.cy, w: region.w, h: region.h, angle: region.angle }, t);
        (region.cx, region.cy, region.w, region.h, region.angle) = (moved.cx, moved.cy, moved.w, moved.h, moved.angle);
    }
    Cow::Owned(effects)
}

/// Where the finished frames go.
pub trait FrameSink {
    /// Receives output frame `index` as tightly packed RGBA8 rows. Frames arrive in order.
    fn write_frame(&mut self, index: i64, rgba: &[u8]) -> Result<(), RenderError>;

    /// Receives the next mixed samples, interleaved stereo at 48 kHz, in order and without gaps.
    /// Called only for a project that has an audio output, after the frame they accompany.
    fn write_audio(&mut self, _samples: &[f32]) -> Result<(), RenderError> {
        Ok(())
    }
}

/// What a finished render produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderSummary {
    /// Number of frames given to the sink.
    pub frames: i64,
    /// Number of mixed stereo samples given to the sink; 0 for a project without audio output.
    pub audio_samples: i64,
    /// Channel samples that had to be clamped during the audio mix.
    pub clamped_samples: u64,
}

/// Things built for a clip, each remembered with what it was built from. An edit renumbers clips,
/// so a key alone does not identify a clip across projects: an entry whose recorded spec differs
/// from the one asked for belongs to another clip and is rebuilt.
///
/// A key may keep up to `per_key` entries of different specs, the most recently used first, so a
/// clip whose spec goes back and forth (the effects of its preset animations coming and going at
/// the edges of their windows) finds what it was built for again instead of building it anew.
pub struct ClipCache<S: ToOwned + PartialEq + ?Sized, V> {
    entries: HashMap<ClipKey, Vec<(S::Owned, V)>>,
    per_key: usize,
}

impl<S: ToOwned + PartialEq + ?Sized, V> Default for ClipCache<S, V> {
    fn default() -> Self {
        Self::with_per_key(1)
    }
}

impl<S: ToOwned + PartialEq + ?Sized, V> ClipCache<S, V> {
    /// A cache keeping up to `per_key` (at least 1) entries for each key.
    pub fn with_per_key(per_key: usize) -> Self {
        Self { entries: HashMap::new(), per_key: per_key.max(1) }
    }

    /// The entry of `key` for `wanted`, built by `build` when missing. When the key already holds
    /// `per_key` entries, the least recently used one goes. A failed build leaves no entry, so the
    /// next call tries again.
    pub fn get_or_build<E>(&mut self, key: ClipKey, wanted: &S, build: impl FnOnce() -> Result<V, E>) -> Result<&mut V, E> {
        let list = self.entries.entry(key).or_default();
        match list.iter().position(|(spec, _)| <S::Owned as std::borrow::Borrow<S>>::borrow(spec) == wanted) {
            Some(index) => {
                let found = list.remove(index);
                list.insert(0, found);
            }
            None => {
                let value = match build() {
                    Ok(value) => value,
                    Err(e) => {
                        // With one entry a key, what is left belongs to another clip.
                        if list.is_empty() || self.per_key == 1 {
                            self.entries.remove(&key);
                        }
                        return Err(e);
                    }
                };
                list.truncate(self.per_key - 1);
                list.insert(0, (wanted.to_owned(), value));
            }
        }
        Ok(&mut self.entries.get_mut(&key).expect("present or just inserted")[0].1)
    }

    /// The most recently used entry of `key`, whatever it was built from.
    pub fn get_mut(&mut self, key: ClipKey) -> Option<&mut V> {
        self.entries.get_mut(&key).and_then(|list| list.first_mut()).map(|(_, value)| value)
    }

    /// How many entries there are, over every key.
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    /// Whether there is no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keeps only the entries whose key passes `keep`.
    pub fn retain(&mut self, mut keep: impl FnMut(ClipKey) -> bool) {
        self.entries.retain(|key, _| keep(*key));
    }
}

/// What a decoder was opened from. A media clip needs only its path; a text clip also its text and
/// the step of the widest it is shown at (see [`text_step_up`]), which decide how sharp its picture
/// is drawn. Anything else about the clip changing, such as where it sits, leaves the decoder alone.
#[derive(Debug, Clone, PartialEq)]
pub struct DecoderSpec {
    pub source: String,
    pub text: Option<TextSpec>,
    /// Whether the clip plays backwards, which takes a decoder of its own (see [`Clip::plays_reversed`]).
    pub reverse: bool,
}

/// The part of a text clip its picture is drawn from.
#[derive(Debug, Clone, PartialEq)]
pub struct TextSpec {
    pub text: TextContent,
    /// Whether the clip is fitted to the frame (no placement), so its widest also counts the fitted
    /// width, which follows from the text alone.
    pub fitted: bool,
    /// The step of the widest placed or keyframed width, `None` when there is neither.
    pub widest_step: Option<u64>,
    /// Where the cue ends when karaoke shares it among the words by their characters, so a clip
    /// made longer or shorter times its words again. `None` otherwise.
    pub karaoke_cue_end: Option<crate::time::Time>,
}

impl DecoderSpec {
    pub fn of(clip: &Clip) -> DecoderSpec {
        let text = clip.text.as_ref().map(|text| {
            let keys = clip.motion.keyframes.get(&ClipProperty::Width).map_or(&[][..], Vec::as_slice);
            let widest = clip.placement.map(|placement| placement.width).into_iter().chain(keys.iter().map(|key| key.value)).filter(|value| value.is_finite()).reduce(f64::max);
            TextSpec { text: text.clone(), fitted: clip.placement.is_none(), widest_step: widest.map(|value| text_step_up(value).to_bits()), karaoke_cue_end: text.karaoke.as_ref().filter(|karaoke| karaoke.is_on() && karaoke.words.is_empty()).map(|_| crate::karaoke::cue_end(clip)) }
        });
        DecoderSpec { source: clip.source.clone(), text, reverse: clip.plays_reversed() }
    }
}

/// Decoded frames kept alive until the compositor has read the output of the current frame.
struct FrameStore<F>(Vec<F>);

fn decode_sample<C: Compositor>(
    compositor: &mut C,
    decoders: &mut ClipCache<DecoderSpec, C::Decoder>,
    key: ClipKey,
    sample: &SourceSample<'_>,
) -> Result<<C::Decoder as Decoder>::Frame, RenderError> {
    let decoder = decoders.get_or_build(key, &DecoderSpec::of(sample.model), || compositor.open_decoder(sample.model))?;
    decoder.frame_at(sample.source_time)
}

/// Prepares `sample` with its own effects and those of its preset animations (see
/// [`animation_effects`]). When that fails and a preset added an effect, the clip is prepared again
/// with its own effects only: a preset effect whose package went away since the packs were read
/// leaves the clip drawn without it, as a missing package does when the packs are read.
fn prepare_sample<C: Compositor>(compositor: &mut C, project: &Project, key: ClipKey, frame: &mut <C::Decoder as Decoder>::Frame, sample: &SourceSample<'_>, at: FrameContext) -> Result<C::Image, RenderError> {
    let frame_rate = project.output.frame_rate;
    let own = regions_now(project, sample, effects_at(sample.effects, sample.offset), at.time);
    let added = animation_effects(&sample.model.animation, sample.clock, frame_rate);
    let matte = if sample.model.text.is_some() { ClipMatte::default() } else { sample.model.matte };
    with_preset_fallback(&own, added, |effects| compositor.prepare_clip(key, frame, effects, &matte, sample.transform, sample.clock, at))
}

/// Runs `prepare` with `own` then `added`, and with `own` alone when that fails and `added` is not
/// empty.
fn with_preset_fallback<T, E>(own: &[Effect], added: Vec<Effect>, mut prepare: impl FnMut(&[Effect]) -> Result<T, E>) -> Result<T, E> {
    if added.is_empty() {
        return prepare(own);
    }
    let mut all = own.to_vec();
    all.extend(added);
    prepare(&all).or_else(|_| prepare(own))
}

/// Decodes the one or two samples of a layer and makes the decoders idle, then prepares them.
fn render_layer<C: Compositor>(
    compositor: &mut C,
    decoders: &mut ClipCache<DecoderSpec, C::Decoder>,
    kept: &mut FrameStore<<C::Decoder as Decoder>::Frame>,
    track: usize,
    content: &LayerContent<'_>,
    at: FrameContext,
    project: &Project,
) -> Result<C::Image, RenderError> {
    let key = |clip| ClipKey { track, clip };
    match content {
        LayerContent::Clip(sample) => {
            let mut frame = decode_sample(compositor, decoders, key(sample.clip), sample)?;
            decoders
                .get_mut(key(sample.clip))
                .expect("just used")
                .wait_idle()?;
            let image = prepare_sample(compositor, project, key(sample.clip), &mut frame, sample, at)?;
            kept.0.push(frame);
            Ok(image)
        }
        LayerContent::Transition {
            package,
            params,
            from,
            to,
            progress,
        } => {
            let mut from_frame = decode_sample(compositor, decoders, key(from.clip), from)?;
            let mut to_frame = decode_sample(compositor, decoders, key(to.clip), to)?;
            decoders
                .get_mut(key(from.clip))
                .expect("just used")
                .wait_idle()?;
            decoders
                .get_mut(key(to.clip))
                .expect("just used")
                .wait_idle()?;
            let from_image = prepare_sample(compositor, project, key(from.clip), &mut from_frame, from, at)?;
            let to_image =
                match prepare_sample(compositor, project, key(to.clip), &mut to_frame, to, at) {
                    Ok(image) => image,
                    Err(e) => {
                        compositor.release(from_image);
                        return Err(e);
                    }
                };
            let result =
                compositor.transition(package, params, from_image, to_image, *progress, at);
            compositor.release(from_image);
            compositor.release(to_image);
            kept.0.push(from_frame);
            kept.0.push(to_frame);
            result
        }
    }
}

fn layer_clips(content: &LayerContent<'_>, track: usize) -> Vec<ClipKey> {
    match content {
        LayerContent::Clip(sample) => vec![ClipKey {
            track,
            clip: sample.clip,
        }],
        LayerContent::Transition { from, to, .. } => vec![
            ClipKey {
                track,
                clip: from.clip,
            },
            ClipKey {
                track,
                clip: to.clip,
            },
        ],
    }
}

/// Renders single frames of one project or of successive edits of it, reusing decoders. A failed
/// frame keeps no image from the compositor, and the renderer stays usable.
///
/// The clips inside a compound clip are keyed apart from those of the project: their track index
/// is moved up by a base drawn from the key of the compound clip (see [`compound_base`]), so the
/// decoders and the per-clip state of the compositor of each stay their own.
pub struct FrameRenderer<C: Compositor> {
    decoders: ClipCache<DecoderSpec, C::Decoder>,
    /// The project of each compound, kept while the project shows it unchanged.
    compounds: HashMap<String, Project>,
}

impl<C: Compositor> Default for FrameRenderer<C> {
    fn default() -> Self {
        Self { decoders: ClipCache::default(), compounds: HashMap::new() }
    }
}

/// The track base of the clips inside the compound clip `key` (itself keyed with its base): a
/// hash with the top bit set and the low 16 bits clear, so the track indices added to it never
/// meet those of the project or of another compound clip.
fn compound_base(key: ClipKey) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (key.track, key.clip).hash(&mut hasher);
    ((hasher.finish() as usize) | (1 << (usize::BITS - 1))) & !0xFFFF
}

/// Whether the layer is a compound clip or a transition with one.
fn has_compound(content: &LayerContent<'_>) -> bool {
    match content {
        LayerContent::Clip(sample) => sample.model.is_compound(),
        LayerContent::Transition { from, to, .. } => from.model.is_compound() || to.model.is_compound(),
    }
}

impl<C: Compositor> FrameRenderer<C> {
    /// Composites output frame `index` and hands the image to `consume`, which must not release
    /// it. The decoded frames stay alive until `consume` returns.
    pub fn render_frame<R>(
        &mut self,
        project: &Project,
        compositor: &mut C,
        index: i64,
        consume: impl FnOnce(&mut C, C::Image) -> Result<R, RenderError>,
    ) -> Result<R, RenderError> {
        let mut kept = FrameStore(Vec::new());
        let mut used = Vec::new();
        let canvas = self.compose(project, compositor, index, 0, 0, &mut kept, &mut used)?;
        let image = match canvas {
            Some(image) => image,
            None => compositor.blank()?,
        };
        let result = consume(compositor, image).map_err(|e| RenderError(format!("frame {index}: {e}")));
        compositor.release(image);
        drop(kept);
        // A clip is contiguous on its track, so a clip unused in this frame is finished.
        self.decoders.retain(|key| used.contains(&key));
        let shown: Vec<&str> = project.all_clips().filter_map(Clip::compound_id).collect();
        self.compounds.retain(|id, _| shown.contains(&id.as_str()));
        compositor.end_frame(&used);
        result
    }

    /// The picture of frame `index` of `project` (the project or a compound, whose clips are keyed
    /// with track base `base`, `depth` compounds deep), or `None` when nothing shows.
    #[allow(clippy::too_many_arguments)]
    fn compose(
        &mut self,
        project: &Project,
        compositor: &mut C,
        index: i64,
        base: usize,
        depth: usize,
        kept: &mut FrameStore<<C::Decoder as Decoder>::Frame>,
        used: &mut Vec<ClipKey>,
    ) -> Result<Option<C::Image>, RenderError> {
        let time = frame_time(project, index)
            .ok_or_else(|| RenderError(format!("frame {index}: time overflows")))?;
        let at = FrameContext { index, time };
        let layers = layers_at_frame(project, index);
        let mut canvas: Option<C::Image> = None;
        for layer in &layers {
            let track = layer.track + base;
            used.extend(layer_clips(&layer.content, track));
            let failed = |e: RenderError| RenderError(format!("frame {index}, track {}: {e}", layer.track));
            // A censor clip draws no picture of its own: it changes what the tracks below made.
            if let LayerContent::Clip(sample) = &layer.content {
                if let Some(censor) = &sample.model.censor {
                    let region = CensorRegion::of(sample, censor, f64::from(project.output.width) / f64::from(project.output.height.max(1)));
                    let base = match canvas {
                        Some(base) => base,
                        None => compositor.blank().map_err(failed)?,
                    };
                    let hidden = compositor.censor(base, &region, at);
                    compositor.release(base);
                    canvas = Some(hidden.map_err(failed)?);
                    continue;
                }
                // Nor does an adjustment clip: its effects change what the tracks below made.
                if sample.model.is_adjustment() {
                    let base = match canvas {
                        Some(base) => base,
                        None => compositor.blank().map_err(failed)?,
                    };
                    let key = ClipKey { track, clip: sample.clip };
                    let own = regions_now(project, sample, effects_at(sample.effects, sample.offset), at.time);
                    let added = animation_effects(&sample.model.animation, sample.clock, project.output.frame_rate);
                    let adjusted = with_preset_fallback(&own, added, |effects| compositor.adjust(key, base, effects, sample.transform, sample.clock, at));
                    compositor.release(base);
                    canvas = Some(adjusted.map_err(failed)?);
                    continue;
                }
            }
            let image = if has_compound(&layer.content) {
                self.compound_layer(project, compositor, track, &layer.content, at, depth, kept, used)
            } else {
                render_layer(compositor, &mut self.decoders, kept, track, &layer.content, at, project).map(Some)
            };
            let image = match image {
                Ok(Some(image)) => image,
                // A compound clip with nothing inside at this time adds nothing.
                Ok(None) => continue,
                Err(e) => {
                    if let Some(base) = canvas {
                        compositor.release(base);
                    }
                    return Err(failed(e));
                }
            };
            canvas = Some(match canvas {
                None => image,
                Some(base) => {
                    let joined = compositor.composite(base, image, at);
                    compositor.release(base);
                    compositor.release(image);
                    joined.map_err(failed)?
                }
            });
        }
        Ok(canvas)
    }

    /// The picture of a layer with a compound clip: one clip, or a transition where one side or
    /// both are compound clips; `None` when nothing shows. A transition with a compound clip that
    /// shows nothing at this time gives the picture of the other side alone.
    #[allow(clippy::too_many_arguments)]
    fn compound_layer(
        &mut self,
        project: &Project,
        compositor: &mut C,
        track: usize,
        content: &LayerContent<'_>,
        at: FrameContext,
        depth: usize,
        kept: &mut FrameStore<<C::Decoder as Decoder>::Frame>,
        used: &mut Vec<ClipKey>,
    ) -> Result<Option<C::Image>, RenderError> {
        match content {
            LayerContent::Clip(sample) => self.sample_image(project, compositor, track, sample, at, depth, kept, used),
            LayerContent::Transition { package, params, from, to, progress } => {
                let from_image = self.sample_image(project, compositor, track, from, at, depth, kept, used)?;
                let to_image = match self.sample_image(project, compositor, track, to, at, depth, kept, used) {
                    Ok(image) => image,
                    Err(e) => {
                        if let Some(image) = from_image {
                            compositor.release(image);
                        }
                        return Err(e);
                    }
                };
                let (from_image, to_image) = match (from_image, to_image) {
                    (Some(from), Some(to)) => (from, to),
                    (one, other) => return Ok(one.or(other)),
                };
                let result = compositor.transition(package, params, from_image, to_image, *progress, at);
                compositor.release(from_image);
                compositor.release(to_image);
                result.map(Some)
            }
        }
    }

    /// The prepared picture of one sample: a decoded clip, or a compound clip drawn from its
    /// compound at its source time, or `None` for a compound clip with nothing inside then.
    #[allow(clippy::too_many_arguments)]
    fn sample_image(
        &mut self,
        project: &Project,
        compositor: &mut C,
        track: usize,
        sample: &SourceSample<'_>,
        at: FrameContext,
        depth: usize,
        kept: &mut FrameStore<<C::Decoder as Decoder>::Frame>,
        used: &mut Vec<ClipKey>,
    ) -> Result<Option<C::Image>, RenderError> {
        let key = ClipKey { track, clip: sample.clip };
        let Some(id) = sample.model.compound_id() else {
            return render_layer(compositor, &mut self.decoders, kept, track, &LayerContent::Clip(*sample), at, project).map(Some);
        };
        if depth >= MAX_COMPOUND_DEPTH {
            return Err(RenderError(format!("compound {id:?}: compounds nest more than {MAX_COMPOUND_DEPTH} deep")));
        }
        let compound = project.compound(id).ok_or_else(|| RenderError(format!("compound {id:?} does not exist")))?;
        let sub = match self.compounds.remove(id) {
            Some(sub) if sub.tracks == compound.tracks && sub.output == project.output && sub.compounds == project.compounds && sub.beats == project.beats && sub.motion_tracks == project.motion_tracks => sub,
            _ => project.compound_project(compound),
        };
        let index = sub.output.frame_rate.frame_at(sample.source_time);
        let inner = self.compose(&sub, compositor, index, compound_base(key), depth + 1, kept, used);
        self.compounds.insert(id.to_owned(), sub);
        let Some(inner) = inner.map_err(|e| RenderError(format!("compound {id:?}: {e}")))? else {
            return Ok(None);
        };
        let own = regions_now(project, sample, effects_at(sample.effects, sample.offset), at.time);
        let added = animation_effects(&sample.model.animation, sample.clock, project.output.frame_rate);
        let placed = with_preset_fallback(&own, added, |effects| compositor.place_canvas(key, inner, effects, sample.transform, sample.clock, at));
        compositor.release(inner);
        placed.map(Some)
    }
}

/// Refuses `project` while a clip's audio filter cannot play: an export never writes the silence
/// (or dry sound) of a failed plugin (user chốt 2026-12-11). The error names every such clip.
pub fn audio_filter_check(project: &Project, probe: bool) -> Result<(), RenderError> {
    let problems = crate::audio_filter::audio_filter_problems(project, &crate::audio_filter::audio_filters(), probe);
    if problems.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = problems.iter().map(ToString::to_string).collect();
    Err(RenderError(format!("remove or fix the audio filter of these clips first: {}", list.join("; "))))
}

/// Renders every frame of `project` (which must have passed [`crate::validate`]) into `sink`,
/// without audio. A project with an audio output is refused, because the sink would get an audio
/// stream with nothing in it; use [`render_with_audio`] for those.
pub fn render<C: Compositor, S: FrameSink>(
    project: &Project,
    compositor: &mut C,
    sink: &mut S,
) -> Result<RenderSummary, RenderError> {
    if project.output.audio.is_some() {
        return Err(RenderError(
            "the project has an audio output: render it with render_with_audio".to_owned(),
        ));
    }
    render_with_audio(project, compositor, sink, None)
}

/// Like [`render`], and after each frame also mixes audio up to the end of that frame and sends it
/// to the sink, so a muxer can interleave the streams. Audio is produced only when `audio` is given
/// and the project has an audio output.
pub fn render_with_audio<C: Compositor, S: FrameSink>(
    project: &Project,
    compositor: &mut C,
    sink: &mut S,
    audio: Option<&mut dyn AudioSource>,
) -> Result<RenderSummary, RenderError> {
    let mut audio = audio.filter(|_| project.output.audio.is_some());
    if audio.is_some() {
        audio_filter_check(project, true)?;
    }
    let mut mixed = 0i64;
    let mut clamped_samples = 0u64;
    let mut samples: Vec<f32> = Vec::new();
    let mut stretch = StretchStates::default();
    let mut renderer = FrameRenderer::default();
    let mut rgba = Vec::new();
    let frames = frame_count(project);
    for index in 0..frames {
        renderer.render_frame(project, compositor, index, |compositor, image| compositor.read(image, &mut rgba))?;
        sink.write_frame(index, &rgba)
            .map_err(|e| RenderError(format!("frame {index}: {e}")))?;
        if let Some(source) = &mut audio {
            let end = project.output.frame_rate.frame_sample(index + 1, MIX_SAMPLE_RATE)
                .ok_or_else(|| RenderError(format!("frame {index}: time overflows")))?;
            samples.resize((end - mixed) as usize * MIX_CHANNELS, 0.0);
            let MixReport { clamped_samples: clamped, silenced_segments } =
                mix_audio_with(project, &mut **source, &mut stretch, mixed, &mut samples)
                    .map_err(|e| RenderError(format!("frame {index}, audio: {e}")))?;
            if silenced_segments > 0 {
                audio_filter_check(project, false).map_err(|e| RenderError(format!("frame {index}, audio: {}", e.0)))?;
                return Err(RenderError(format!("frame {index}, audio: an audio filter failed")));
            }
            clamped_samples += clamped;
            sink.write_audio(&samples)
                .map_err(|e| RenderError(format!("frame {index}, audio: {e}")))?;
            mixed = end;
        }
    }
    Ok(RenderSummary {
        frames,
        audio_samples: mixed,
        clamped_samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyframe::Keyframe;
    use crate::project::{ClipPlacement, Project};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Journal {
        events: Vec<String>,
        released: usize,
        acquired: usize,
        /// The clips each finished frame used, as `end_frame` got them.
        ended: Vec<Vec<ClipKey>>,
        /// `prepare_clip` fails on this track.
        failing_track: Option<usize>,
    }

    struct FakeDecoder {
        name: String,
        journal: Rc<RefCell<Journal>>,
    }

    impl Decoder for FakeDecoder {
        type Frame = String;

        fn frame_at(&mut self, time: Time) -> Result<String, RenderError> {
            Ok(format!("{}@{}", self.name, time.ticks()))
        }

        fn wait_idle(&mut self) -> Result<(), RenderError> {
            self.journal
                .borrow_mut()
                .events
                .push(format!("idle {}", self.name));
            Ok(())
        }
    }

    struct FakeCompositor {
        journal: Rc<RefCell<Journal>>,
    }

    impl Compositor for FakeCompositor {
        type Decoder = FakeDecoder;
        type Image = usize;

        fn open_decoder(&mut self, clip: &Clip) -> Result<FakeDecoder, RenderError> {
            let source = match &clip.text {
                Some(text) => format!("{}{}", clip.source, text.content),
                None => clip.source.clone(),
            };
            self.journal
                .borrow_mut()
                .events
                .push(format!("open {source}"));
            Ok(FakeDecoder {
                name: source,
                journal: self.journal.clone(),
            })
        }

        fn censor(&mut self, _base: usize, region: &CensorRegion, at: FrameContext) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            journal.acquired += 1;
            journal.events.push(format!("f{} censor {:?} x{:.2}", at.index, region.mode, region.rect.x));
            Ok(journal.acquired)
        }

        fn adjust(&mut self, key: ClipKey, _base: usize, effects: &[Effect], transform: ClipTransform, _clock: ClipClock, at: FrameContext) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            journal.acquired += 1;
            let packages: Vec<&str> = effects.iter().map(|effect| effect.package.as_str()).collect();
            journal.events.push(format!("f{} adjust {}:{} {packages:?} x{:.2}", at.index, key.track, key.clip, transform.opacity));
            Ok(journal.acquired)
        }

        fn place_canvas(&mut self, key: ClipKey, _image: usize, effects: &[Effect], transform: ClipTransform, _clock: ClipClock, at: FrameContext) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            journal.acquired += 1;
            let packages: Vec<&str> = effects.iter().map(|effect| effect.package.as_str()).collect();
            journal.events.push(format!("f{} place {}:{} {packages:?} x{:.2}", at.index, key.track, key.clip, transform.opacity));
            Ok(journal.acquired)
        }

        fn prepare_clip(
            &mut self,
            key: ClipKey,
            frame: &mut String,
            effects: &[Effect],
            matte: &ClipMatte,
            _transform: ClipTransform,
            _clock: ClipClock,
            at: FrameContext,
        ) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            if journal.failing_track == Some(key.track) {
                return Err(RenderError("broken effect".to_owned()));
            }
            journal.acquired += 1;
            let mut matted = if matte.is_off() { String::new() } else { format!(" matte {:?}", matte.model) };
            for region in effects.iter().filter_map(|effect| effect.region) {
                matted.push_str(&format!(" region {:.2}", region.cx));
            }
            journal.events.push(format!(
                "f{} clip {}:{} {frame}{matted}",
                at.index, key.track, key.clip
            ));
            Ok(journal.acquired)
        }

        fn transition(
            &mut self,
            package: &str,
            _params: &Map<String, Value>,
            _from: usize,
            _to: usize,
            progress: Progress,
            at: FrameContext,
        ) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            journal.acquired += 1;
            journal.events.push(format!(
                "f{} transition {package} {}",
                at.index,
                progress.parts_per_million()
            ));
            Ok(journal.acquired)
        }

        fn composite(
            &mut self,
            _base: usize,
            _top: usize,
            at: FrameContext,
        ) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            journal.acquired += 1;
            journal.events.push(format!("f{} composite", at.index));
            Ok(journal.acquired)
        }

        fn blank(&mut self) -> Result<usize, RenderError> {
            let mut journal = self.journal.borrow_mut();
            journal.acquired += 1;
            journal.events.push("blank".to_owned());
            Ok(journal.acquired)
        }

        fn read(&mut self, _image: usize, rgba: &mut Vec<u8>) -> Result<(), RenderError> {
            rgba.clear();
            Ok(())
        }

        fn release(&mut self, _image: usize) {
            self.journal.borrow_mut().released += 1;
        }

        fn end_frame(&mut self, used: &[ClipKey]) {
            self.journal.borrow_mut().ended.push(used.to_vec());
        }
    }

    struct CountSink(i64);

    impl FrameSink for CountSink {
        fn write_frame(&mut self, index: i64, _rgba: &[u8]) -> Result<(), RenderError> {
            assert_eq!(index, self.0, "frames arrive in order");
            self.0 += 1;
            Ok(())
        }
    }

    fn run(json: &str) -> (Journal, RenderSummary) {
        let project = Project::from_json(json).expect("valid json");
        let journal = Rc::new(RefCell::new(Journal::default()));
        let mut compositor = FakeCompositor {
            journal: journal.clone(),
        };
        let mut sink = CountSink(0);
        let summary =
            render(&project, &mut compositor, &mut sink).expect("fake render never fails");
        drop(compositor);
        assert_eq!(sink.0, summary.frames);
        (
            Rc::try_unwrap(journal)
                .ok()
                .expect("no other owner")
                .into_inner(),
            summary,
        )
    }

    const TWO_TRACKS: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"a","start":0,"source_in":0,"duration":200}]},
        {"clips":[{"source":"b","start":100,"source_in":500,"duration":100}]}]}"#;

    const TRANSITION: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"a","start":0,"source_in":0,"duration":300},{"source":"b","start":300,"source_in":0,"duration":300}],
         "transitions":[{"after_clip":0,"package":"mix","duration":200}]}]}"#;

    const GAP: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"a","start":0,"source_in":0,"duration":100},{"source":"b","start":200,"source_in":0,"duration":100}]}]}"#;

    #[test]
    fn composites_tracks_bottom_up_and_balances_images() {
        let (journal, summary) = run(TWO_TRACKS);
        assert_eq!(summary.frames, 2);
        let frame_one: Vec<_> = journal
            .events
            .iter()
            .filter(|e| e.starts_with("f1 "))
            .cloned()
            .collect();
        assert_eq!(
            frame_one,
            ["f1 clip 0:0 a@100", "f1 clip 1:0 b@500", "f1 composite"]
        );
        assert_eq!(
            journal.acquired, journal.released,
            "every image comes back exactly once"
        );
    }

    #[test]
    fn waits_for_idle_before_preparing_each_layer() {
        let (journal, _) = run(TWO_TRACKS);
        let idle = journal
            .events
            .iter()
            .position(|e| e == "idle b")
            .expect("b idle wait");
        let prepared = journal
            .events
            .iter()
            .position(|e| e == "f1 clip 1:0 b@500")
            .expect("b prepared");
        assert!(idle < prepared, "{:?}", journal.events);
    }

    #[test]
    fn runs_transitions_and_keeps_two_decoders_inside_the_window() {
        let (journal, _) = run(TRANSITION);
        // The window is [200, 400); frames 2 and 3 are inside it.
        assert!(
            journal.events.contains(&"f2 transition mix 0".to_owned()),
            "{:?}",
            journal.events
        );
        assert!(
            journal
                .events
                .contains(&"f3 transition mix 500000".to_owned()),
            "{:?}",
            journal.events
        );
        assert_eq!(
            journal.events.iter().filter(|e| *e == "open a").count(),
            1,
            "one decoder per clip"
        );
        assert_eq!(
            journal.events.iter().filter(|e| *e == "open b").count(),
            1,
            "one decoder per clip"
        );
        assert_eq!(journal.acquired, journal.released);
    }

    #[test]
    fn gaps_give_blank_frames_and_finished_decoders_are_dropped() {
        let (journal, summary) = run(GAP);
        assert_eq!(summary.frames, 3);
        assert_eq!(journal.events.iter().filter(|e| *e == "blank").count(), 1);
        assert_eq!(journal.acquired, journal.released);
        let open_a = journal.events.iter().filter(|e| *e == "open a").count();
        assert_eq!(open_a, 1);
    }

    /// Samples equal to their own source position.
    struct CountingSource;

    impl AudioSource for CountingSource {
        fn read(
            &mut self,
            _key: ClipKey,
            _source: &str,
            position: i64,
            out: &mut [f32],
        ) -> Result<(), RenderError> {
            for (i, frame) in out.chunks_exact_mut(2).enumerate() {
                let value = (position + i as i64) as f32 * 1e-4;
                frame[0] = value;
                frame[1] = value;
            }
            Ok(())
        }
    }

    struct FailingSource;

    impl AudioSource for FailingSource {
        fn read(
            &mut self,
            _key: ClipKey,
            _source: &str,
            _position: i64,
            _out: &mut [f32],
        ) -> Result<(), RenderError> {
            Err(RenderError("broken audio".to_owned()))
        }
    }

    #[derive(Default)]
    struct AudioSink {
        events: Vec<String>,
        samples: Vec<f32>,
    }

    impl FrameSink for AudioSink {
        fn write_frame(&mut self, index: i64, _rgba: &[u8]) -> Result<(), RenderError> {
            self.events.push(format!("frame {index}"));
            Ok(())
        }

        fn write_audio(&mut self, samples: &[f32]) -> Result<(), RenderError> {
            self.events.push(format!("audio {}", samples.len() / 2));
            self.samples.extend_from_slice(samples);
            Ok(())
        }
    }

    const WITH_AUDIO: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1},"audio":{"sample_rate":48000,"channels":2,"bitrate":128000}},"tracks":[
        {"clips":[{"source":"a","start":0,"source_in":0,"duration":300}]}]}"#;

    fn run_audio(json: &str, source: &mut dyn AudioSource) -> Result<(AudioSink, RenderSummary), RenderError> {
        let project = Project::from_json(json).expect("valid json");
        let journal = Rc::new(RefCell::new(Journal::default()));
        let mut compositor = FakeCompositor { journal };
        let mut sink = AudioSink::default();
        let summary = render_with_audio(&project, &mut compositor, &mut sink, Some(source))?;
        Ok((sink, summary))
    }

    #[test]
    fn each_frame_is_followed_by_the_audio_up_to_its_end() {
        let (sink, summary) = run_audio(WITH_AUDIO, &mut CountingSource).expect("render");
        // 100 ticks is 53.33 samples: the blocks round so that they add up exactly.
        assert_eq!(
            sink.events,
            ["frame 0", "audio 53", "frame 1", "audio 53", "frame 2", "audio 54"]
        );
        assert_eq!(summary.audio_samples, 160);
        assert_eq!(sink.samples.len(), 320);
        for (i, frame) in sink.samples.chunks_exact(2).enumerate() {
            assert_eq!(frame[0], i as f32 * 1e-4, "no gap or overlap at sample {i}");
        }
    }

    #[test]
    fn a_project_without_audio_output_sends_no_audio() {
        let json = WITH_AUDIO.replace(
            r#","audio":{"sample_rate":48000,"channels":2,"bitrate":128000}"#,
            "",
        );
        let (sink, summary) = run_audio(&json, &mut FailingSource).expect("the source is not read");
        assert_eq!(sink.events, ["frame 0", "frame 1", "frame 2"]);
        assert_eq!(summary.audio_samples, 0);
    }

    #[test]
    fn render_without_a_source_refuses_a_project_with_audio_output() {
        let project = Project::from_json(WITH_AUDIO).expect("valid json");
        let journal = Rc::new(RefCell::new(Journal::default()));
        let mut compositor = FakeCompositor { journal: journal.clone() };
        let mut sink = AudioSink::default();
        let error = render(&project, &mut compositor, &mut sink)
            .err()
            .expect("must be refused");
        assert!(error.0.contains("render_with_audio"), "{}", error.0);
        assert!(sink.events.is_empty(), "nothing is rendered: {:?}", sink.events);
        assert!(journal.borrow().events.is_empty(), "no decoder is opened");
    }

    #[test]
    fn an_audio_failure_fails_the_render() {
        let error = run_audio(WITH_AUDIO, &mut FailingSource).err().expect("must fail");
        assert!(error.0.contains("audio"), "{}", error.0);
        assert!(error.0.contains("broken audio"), "{}", error.0);
    }

    fn single_frame_rig() -> (FakeCompositor, FrameRenderer<FakeCompositor>, Rc<RefCell<Journal>>) {
        let journal = Rc::new(RefCell::new(Journal::default()));
        (FakeCompositor { journal: journal.clone() }, FrameRenderer::default(), journal)
    }

    fn consume_nothing(_: &mut FakeCompositor, _: usize) -> Result<(), RenderError> {
        Ok(())
    }

    #[test]
    fn every_finished_frame_tells_the_compositor_its_clips() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let project = Project::from_json(TWO_TRACKS).expect("valid json");
        renderer.render_frame(&project, &mut compositor, 0, consume_nothing).expect("frame 0");
        renderer.render_frame(&project, &mut compositor, 1, consume_nothing).expect("frame 1");
        let key = |track| ClipKey { track, clip: 0 };
        assert_eq!(journal.borrow().ended, [vec![key(0)], vec![key(0), key(1)]]);
    }

    #[test]
    fn a_renumbered_clip_reopens_its_decoder() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let first = Project::from_json(TWO_TRACKS).expect("valid json");
        let renumbered = Project::from_json(&TWO_TRACKS.replace(r#""source":"a""#, r#""source":"c""#)).expect("valid json");
        renderer.render_frame(&first, &mut compositor, 0, consume_nothing).expect("first frame");
        renderer.render_frame(&renumbered, &mut compositor, 0, consume_nothing).expect("edited frame");
        let opened: Vec<_> = journal.borrow().events.iter().filter(|e| e.starts_with("open")).cloned().collect();
        assert_eq!(opened, ["open a", "open c"]);
    }

    const TEXT: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"text:","start":0,"source_in":0,"duration":300,"text":{"content":"Hi","size":0.1}}]}]}"#;

    #[test]
    fn a_text_clip_reaches_the_compositor_with_its_text() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let project = Project::from_json(TEXT).expect("valid json");
        renderer.render_frame(&project, &mut compositor, 0, consume_nothing).expect("frame");
        renderer.render_frame(&project, &mut compositor, 1, consume_nothing).expect("same text, same decoder");
        let opened: Vec<_> = journal.borrow().events.iter().filter(|e| e.starts_with("open")).cloned().collect();
        assert_eq!(opened, ["open text:Hi"]);
        assert!(journal.borrow().events.iter().any(|e| e.starts_with("f0 clip 0:0 text:Hi@")), "{:?}", journal.borrow().events);
    }

    #[test]
    fn the_matte_of_a_clip_reaches_the_compositor_but_not_that_of_a_text() {
        let matted = TWO_TRACKS.replace(r#""duration":200}"#, r#""duration":200,"matte":{"model":"fast","feather":2.0}}"#);
        let (journal, _) = run(&matted);
        assert!(journal.events.iter().any(|e| e == "f1 clip 0:0 a@100 matte Fast"), "{:?}", journal.events);
        assert!(journal.events.iter().any(|e| e == "f1 clip 1:0 b@500"), "the other clip has none: {:?}", journal.events);
        let text = TEXT.replace(r#""size":0.1}"#, r#""size":0.1},"matte":{"model":"quality"}"#);
        let (journal, _) = run(&text);
        assert!(journal.events.iter().any(|e| e.starts_with("f0 clip 0:0 text:Hi@") && !e.contains("matte")), "{:?}", journal.events);
    }

    #[test]
    fn new_text_or_width_reopens_but_opacity_does_not() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let base = Project::from_json(TEXT).expect("valid json");
        let mut faded = base.clone();
        faded.tracks[0].clips[0].motion.opacity = 0.5;
        let mut retyped = faded.clone();
        retyped.tracks[0].clips[0].text.as_mut().unwrap().content = "Yo".into();
        let mut wider = retyped.clone();
        wider.tracks[0].clips[0].placement = Some(ClipPlacement { x: 0.0, y: 0.0, width: 2.0 });
        for project in [&base, &faded, &retyped, &wider] {
            renderer.render_frame(project, &mut compositor, 0, consume_nothing).expect("frame");
        }
        let opened: Vec<_> = journal.borrow().events.iter().filter(|e| e.starts_with("open")).cloned().collect();
        assert_eq!(opened, ["open text:Hi", "open text:Yo", "open text:Yo"]);
    }

    #[test]
    fn moving_a_text_or_widening_it_within_a_step_keeps_its_decoder() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let mut placed = Project::from_json(TEXT).expect("valid json");
        placed.tracks[0].clips[0].placement = Some(ClipPlacement { x: 0.1, y: 0.1, width: 0.5 });
        let mut moved = placed.clone();
        moved.tracks[0].clips[0].placement = Some(ClipPlacement { x: 0.3, y: 0.6, width: 0.5 });
        let mut nudged = moved.clone();
        // 0.5 is a step; the next one is 0.5 * 2^(1/4), about 0.595.
        nudged.tracks[0].clips[0].placement = Some(ClipPlacement { x: 0.3, y: 0.6, width: 0.45 });
        let mut keyed = nudged.clone();
        keyed.tracks[0].clips[0].motion.keyframes.insert(ClipProperty::Width, vec![Keyframe { at: Time::from_ticks(0), value: 0.48, easing: Default::default() }]);
        let mut past_step = keyed.clone();
        past_step.tracks[0].clips[0].placement = Some(ClipPlacement { x: 0.3, y: 0.6, width: 0.55 });
        for project in [&placed, &moved, &nudged, &keyed, &past_step] {
            renderer.render_frame(project, &mut compositor, 0, consume_nothing).expect("frame");
        }
        let opened = journal.borrow().events.iter().filter(|e| e.starts_with("open")).count();
        assert_eq!(opened, 2, "only crossing the 0.5 step reopens: {:?}", journal.borrow().events);
    }

    #[test]
    fn a_failed_layer_returns_the_images_of_earlier_layers_and_the_next_frame_works() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let project = Project::from_json(TWO_TRACKS).expect("valid json");
        journal.borrow_mut().failing_track = Some(1);
        let error = renderer.render_frame(&project, &mut compositor, 1, consume_nothing).expect_err("track 1 is broken");
        assert!(error.0.contains("broken effect"), "{}", error.0);
        assert_eq!(journal.borrow().acquired, journal.borrow().released, "the image of track 0 came back");
        journal.borrow_mut().failing_track = None;
        renderer.render_frame(&project, &mut compositor, 1, consume_nothing).expect("the next frame works");
        assert_eq!(journal.borrow().acquired, journal.borrow().released);
    }

    #[test]
    fn a_frame_past_the_end_is_blank_without_opening_a_decoder() {
        let (mut compositor, mut renderer, journal) = single_frame_rig();
        let project = Project::from_json(TWO_TRACKS).expect("valid json");
        renderer.render_frame(&project, &mut compositor, 99, consume_nothing).expect("blank");
        assert_eq!(journal.borrow().events, ["blank"]);
    }

    fn key(clip: usize) -> ClipKey {
        ClipKey { track: 0, clip }
    }

    #[test]
    fn clip_cache_keeps_an_entry_for_the_same_spec() {
        let mut cache: ClipCache<str, i32> = ClipCache::default();
        assert_eq!(*cache.get_or_build(key(0), "a", || Ok::<_, ()>(1)).unwrap(), 1);
        assert_eq!(*cache.get_or_build(key(0), "a", || Ok::<_, ()>(2)).unwrap(), 1);
    }

    #[test]
    fn clip_cache_rebuilds_when_the_key_now_names_another_clip() {
        let mut cache: ClipCache<str, i32> = ClipCache::default();
        cache.get_or_build(key(0), "a", || Ok::<_, ()>(1)).unwrap();
        assert_eq!(*cache.get_or_build(key(0), "b", || Ok::<_, ()>(2)).unwrap(), 2);
        assert_eq!(*cache.get_or_build(key(1), "b", || Ok::<_, ()>(3)).unwrap(), 3);
    }

    #[test]
    fn clip_cache_compares_effect_lists() {
        let effect = |package: &str| Effect { package: package.to_owned(), params: Map::new(), keyframes: Default::default(), region: None };
        let mut cache: ClipCache<[Effect], i32> = ClipCache::default();
        cache.get_or_build(key(0), &[effect("blur")], || Ok::<_, ()>(1)).unwrap();
        assert_eq!(*cache.get_or_build(key(0), &[effect("sharpen")], || Ok::<_, ()>(2)).unwrap(), 2);
    }

    #[test]
    fn clip_cache_keeps_no_stale_entry_after_a_failed_rebuild() {
        let mut cache: ClipCache<str, i32> = ClipCache::default();
        cache.get_or_build(key(0), "a", || Ok::<_, ()>(1)).unwrap();
        assert!(cache.get_or_build(key(0), "b", || Err::<i32, _>(())).is_err());
        assert_eq!(cache.get_mut(key(0)), None, "must not leave a's value under b");
        assert_eq!(*cache.get_or_build(key(0), "b", || Ok::<_, ()>(3)).unwrap(), 3);
    }

    #[test]
    fn a_failing_preset_effect_leaves_the_clip_drawn_with_its_own_effects() {
        let effect = |package: &str| Effect { package: package.to_owned(), params: Map::new(), keyframes: Default::default(), region: None };
        let own = [effect("blur")];
        let mut tried = Vec::new();
        let drawn = with_preset_fallback(&own, vec![effect("gone")], |effects| {
            tried.push(effects.iter().map(|e| e.package.clone()).collect::<Vec<_>>());
            if effects.iter().any(|e| e.package == "gone") { Err("missing package") } else { Ok(effects.len()) }
        });
        assert_eq!(drawn, Ok(1));
        assert_eq!(tried, vec![vec!["blur".to_owned(), "gone".to_owned()], vec!["blur".to_owned()]]);
        // Without a preset effect, a failure is the clip's own and is not tried again.
        let mut calls = 0;
        assert!(with_preset_fallback(&own, Vec::new(), |_| {
            calls += 1;
            Err::<(), _>("broken")
        })
        .is_err());
        assert_eq!(calls, 1);
    }

    /// A clip whose preset animation has an effect in and out: its graph shape changes at each
    /// edge of the windows. Every shape is built once, and a second play builds none.
    #[test]
    fn clip_cache_keeps_the_shapes_a_clip_goes_back_and_forth_between() {
        let mut cache: ClipCache<str, i32> = ClipCache::with_per_key(3);
        let builds = std::cell::Cell::new(0);
        let mut play = || {
            let before = builds.get();
            for shape in ["own+in", "own+in", "own", "own", "own+out", "own+out"] {
                cache.get_or_build(key(0), shape, || {
                    builds.set(builds.get() + 1);
                    Ok::<_, ()>(0)
                })
                .unwrap();
            }
            builds.get() - before
        };
        assert_eq!(play(), 3, "the first play builds each shape once");
        assert_eq!(play(), 0, "a second play or a seek back builds none");
        assert_eq!(cache.len(), 3);
        cache.get_or_build(key(0), "own+other", || Ok::<_, ()>(9)).unwrap();
        assert_eq!(cache.len(), 3, "the least recently used shape makes room");
        cache.retain(|_| false);
        assert!(cache.is_empty(), "a clip that leaves takes all its shapes with it");
    }

    #[test]
    fn export_and_a_single_frame_pick_the_same_source_time_at_any_speed() {
        for speed in ["2", "0.5", "1.234", "10"] {
            let json = TWO_TRACKS.replace(r#""duration":200}"#, &format!(r#""duration":200,"speed":{speed}}}"#));
            let (exported, _) = run(&json);
            let project = Project::from_json(&json).expect("valid json");
            let (mut compositor, mut renderer, journal) = single_frame_rig();
            for frame in 0..2 {
                renderer.render_frame(&project, &mut compositor, frame, consume_nothing).expect("frame");
            }
            let picked = |events: &[String]| events.iter().filter(|e| e.contains(" clip ")).cloned().collect::<Vec<_>>();
            assert_eq!(picked(&journal.borrow().events), picked(&exported.events), "speed {speed}");
        }
    }

    const CENSOR: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"a","start":100,"source_in":0,"duration":100}]},
        {"kind":"sticker","clips":[{"source":"censor:","start":0,"source_in":0,"duration":200,"placement":{"x":0.25,"y":0.25,"width":0.5},"censor":{"aspect":1.0,"mode":{"kind":"pixelate","block":8}}}]}]}"#;

    #[test]
    fn a_censor_clip_changes_the_picture_below_and_opens_no_decoder() {
        let (journal, summary) = run(CENSOR);
        assert_eq!(summary.frames, 2);
        assert!(!journal.events.iter().any(|event| event.contains("censor:")), "no decoder for the region: {:?}", journal.events);
        assert_eq!(journal.events.iter().filter(|event| event.contains("censor Pixelate")).count(), 2, "{:?}", journal.events);
        // With nothing below, the region changes the blank frame.
        assert_eq!(journal.events[0], "blank");
        assert_eq!(journal.acquired, journal.released, "every image is given back");
    }

    const ADJUSTMENT: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"a","start":0,"source_in":0,"duration":300}]},
        {"clips":[{"source":"adjustment:","start":100,"source_in":0,"duration":100,"motion":{"opacity":0.5},"effects":[{"package":"invert","params":{}}]}]},
        {"clips":[{"source":"b","start":0,"source_in":0,"duration":300}]}]}"#;

    #[test]
    fn an_adjustment_clip_changes_the_tracks_below_inside_its_range_and_opens_no_decoder() {
        let (journal, summary) = run(ADJUSTMENT);
        assert_eq!(summary.frames, 3);
        assert!(!journal.events.iter().any(|event| event.contains("adjustment:")), "no decoder for the clip: {:?}", journal.events);
        let adjusted: Vec<&String> = journal.events.iter().filter(|event| event.contains(" adjust ")).collect();
        assert_eq!(adjusted, vec![&"f1 adjust 1:0 [\"invert\"] x0.50".to_owned()], "{:?}", journal.events);
        // Drawn after the track below and before the track above.
        let at = |needle: &str| journal.events.iter().position(|event| event.starts_with(needle)).unwrap_or_else(|| panic!("{needle}: {:?}", journal.events));
        assert!(at("f1 clip 0:0") < at("f1 adjust") && at("f1 adjust") < at("f1 clip 2:0"), "{:?}", journal.events);
        assert_eq!(journal.acquired, journal.released, "every image is given back");
    }

    const COMPOUND: &str = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[
        {"clips":[{"source":"compound:1","start":100,"source_in":100,"duration":200,"motion":{"opacity":0.5},"effects":[{"package":"invert","params":{}}]}]}],
        "compounds":[{"id":"1","tracks":[
            {"clips":[{"source":"a","start":0,"source_in":0,"duration":300}]},
            {"clips":[{"source":"b","start":200,"source_in":0,"duration":100}]}]}]}"#;

    #[test]
    fn a_compound_clip_draws_its_compound_at_its_source_time_and_places_it() {
        let (journal, summary) = run(COMPOUND);
        assert_eq!(summary.frames, 3);
        let placed: Vec<&String> = journal.events.iter().filter(|event| event.contains(" place ")).collect();
        assert_eq!(placed, vec![&"f1 place 0:0 [\"invert\"] x0.50".to_owned(), &"f2 place 0:0 [\"invert\"] x0.50".to_owned()], "{:?}", journal.events);
        // Frame 1 shows compound frame 1 (a alone), frame 2 compound frame 2 (a and b), keyed apart
        // from the tracks of the project.
        let inner: Vec<&String> = journal.events.iter().filter(|event| event.contains(" clip ")).collect();
        assert_eq!(inner.len(), 3, "{:?}", journal.events);
        assert!(inner.iter().all(|event| !event.contains(" clip 0:") && !event.contains(" clip 1:")), "{:?}", journal.events);
        assert!(!journal.events.iter().any(|event| event.contains("compound:")), "no decoder for the clip: {:?}", journal.events);
        assert_eq!(journal.acquired, journal.released, "every image is given back");
    }

    #[test]
    fn an_effect_region_reaches_the_compositor_moved_by_its_track() {
        let json = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},
            "motion_tracks":[{"id":1,"media_path":"a","aspect":1.0,"samples":[{"source_time":0,"cx":0.2,"cy":0.5,"w":0.1,"h":0.1},{"source_time":100,"cx":0.6,"cy":0.5,"w":0.1,"h":0.1}]}],
            "tracks":[{"clips":[{"source":"a","start":0,"source_in":0,"duration":200,
            "effects":[{"package":"pixelate","params":{"block":4},"region":{"cx":0.3,"cy":0.5,"w":0.2,"h":0.2,"link":{"track_id":1,"anchor_source_time":0}}}]}]}]}"#;
        let (journal, _) = run(json);
        assert!(journal.events.iter().any(|event| event.starts_with("f0 clip") && event.ends_with("region 0.30")), "{:?}", journal.events);
        assert!(journal.events.iter().any(|event| event.starts_with("f1 clip") && event.ends_with("region 0.70")), "{:?}", journal.events);
    }

    #[test]
    fn empty_project_renders_nothing() {
        let (journal, summary) = run(
            r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":900,"den":1}},"tracks":[]}"#,
        );
        assert_eq!(summary.frames, 0);
        assert!(journal.events.is_empty());
    }
}
