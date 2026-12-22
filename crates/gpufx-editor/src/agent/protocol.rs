//! The requests an agent can make and the errors it can get, as JSON. The same types go over the
//! pipe to an open window.

use engine::{ClipPlacement, Easing, EditError, FontRef, KeyframeTarget, Rgba, TextAlign, AnimationRef, TextBackground, TextOutline, TextShadow, TextGlow, TextTransform, Time};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

/// One clip of the project. An agent names a picture clip by its layer and its index in that
/// layer (`{layer, clip}`), a sound clip by its sound track (`{audio_track, clip}`), and the last
/// clip of a layer by `{after_layer}` (for a transition after the layer). [`resolve_request`]
/// turns them into the place of the clip in the editor's flat view (`{track, clip}`), the only
/// form the commands work on; [`to_layer_addresses`] turns results back. Layer ids are durable;
/// the flat form is internal and changes after an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ClipRef {
    Flat { track: usize, clip: usize },
    Layer { layer: engine::layer::LayerId, clip: usize },
    Audio { audio_track: usize, clip: usize },
    LayerEnd { after_layer: engine::layer::LayerId },
}

impl ClipRef {
    /// The flat place; a form not resolved yet names no clip.
    pub fn key(self) -> engine::ClipKey {
        match self {
            ClipRef::Flat { track, clip } => engine::ClipKey { track, clip },
            _ => engine::ClipKey { track: usize::MAX, clip: usize::MAX },
        }
    }

    pub fn track(self) -> usize {
        self.key().track
    }

    pub fn clip(self) -> usize {
        self.key().clip
    }
}

impl From<ClipRef> for engine::ClipKey {
    fn from(clip: ClipRef) -> Self {
        clip.key()
    }
}

impl From<engine::ClipKey> for ClipRef {
    fn from(key: engine::ClipKey) -> Self {
        ClipRef::Flat { track: key.track, clip: key.clip }
    }
}

/// One track of the project: a picture track by its parent (`null` for the project, else a group's
/// layer id) and index there (`{parent, index}`, user decision 20 of 2026-12-13), or a sound
/// track (`{audio_track}`). Like [`ClipRef`], turned into the index of the track in the flat view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TrackAddr {
    Flat(usize),
    Picture { parent: Option<engine::layer::LayerId>, index: usize },
    Audio { audio_track: usize },
}

impl TrackAddr {
    /// The flat index; a form not resolved yet names no track.
    pub fn flat(self) -> usize {
        match self {
            TrackAddr::Flat(track) => track,
            _ => usize::MAX,
        }
    }
}

fn object_keys(object: &Map<String, Value>) -> Vec<&str> {
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

fn index_of(value: &Value) -> Option<usize> {
    value.as_u64().and_then(|n| usize::try_from(n).ok())
}

/// Where the clip `layer`/`clip` is in the flat view.
fn flat_clip_of(view: &engine::Project, layer: u64, clip: usize) -> Option<(usize, usize)> {
    view.tracks.iter().enumerate().find_map(|(t, track)| track.clips.iter().position(|shown| shown.origin.0 == Some((engine::layer::LayerId(layer), clip))).map(|c| (t, c)))
}

/// The refusal for a clip address that names nothing.
fn missing_clip(view: &engine::Project, layer: u64, clip: usize) -> AgentError {
    let exists = match view.layer_project() {
        Ok(layers) => layers,
        Err(error) => return AgentError::new("internal", format!("the layers of the project: {error}")),
    };
    if engine::layer_edit::find_layer(&exists, engine::layer::LayerId(layer)).is_none() {
        AgentError::new("layer_not_found", format!("layer {layer}: no such layer"))
    } else {
        AgentError::new("clip_not_found", format!("layer {layer}, clip {clip}: no such clip"))
    }
}

fn resolve_value(view: &engine::Project, value: &mut Value) -> Result<(), AgentError> {
    match value {
        Value::Array(items) => items.iter_mut().try_for_each(|item| resolve_value(view, item)),
        Value::Object(object) => {
            let keys = object_keys(object);
            let replaced = match keys.as_slice() {
                ["clip", "layer"] => {
                    let (Some(layer), Some(clip)) = (object["layer"].as_u64(), index_of(&object["clip"])) else { return Ok(()) };
                    let (t, c) = flat_clip_of(view, layer, clip).ok_or_else(|| missing_clip(view, layer, clip))?;
                    Some(json!({"track": t, "clip": c}))
                }
                ["audio_track", "clip"] => {
                    let (Some(a), Some(clip)) = (index_of(&object["audio_track"]), index_of(&object["clip"])) else { return Ok(()) };
                    let t = view.tracks.iter().position(|track| track.origin.0 == Some(engine::TrackRef::Audio(a))).ok_or_else(|| AgentError::new("track_not_found", format!("audio track {a}: no such track")))?;
                    Some(json!({"track": t, "clip": clip}))
                }
                ["after_layer"] => {
                    let Some(layer) = object["after_layer"].as_u64() else { return Ok(()) };
                    let found = view.tracks.iter().enumerate().find_map(|(t, track)| track.clips.iter().rposition(|shown| shown.origin.0.is_some_and(|(id, _)| id.0 == layer)).map(|c| (t, c)));
                    let (t, c) = found.ok_or_else(|| AgentError::new("layer_not_found", format!("layer {layer}: no such layer with clips")))?;
                    Some(json!({"track": t, "clip": c}))
                }
                ["index", "parent"] => {
                    let Some(index) = index_of(&object["index"]) else { return Ok(()) };
                    let parent = object["parent"].as_u64().map(engine::layer::LayerId);
                    if !object["parent"].is_null() && parent.is_none() {
                        return Ok(());
                    }
                    let t = view.tracks.iter().position(|track| track.origin.0 == Some(engine::TrackRef::Picture { parent, index })).ok_or_else(|| AgentError::new("track_not_found", format!("track {index} of {}: no such track", parent.map_or("the project".to_owned(), |id| format!("group {id}")))))?;
                    Some(json!(t))
                }
                ["audio_track"] => {
                    let Some(a) = index_of(&object["audio_track"]) else { return Ok(()) };
                    let t = view.tracks.iter().position(|track| track.origin.0 == Some(engine::TrackRef::Audio(a))).ok_or_else(|| AgentError::new("track_not_found", format!("audio track {a}: no such track")))?;
                    Some(json!(t))
                }
                _ => None,
            };
            match replaced {
                Some(flat) => *value = flat,
                None => object.values_mut().try_for_each(|item| resolve_value(view, item))?,
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `request` with every clip and track address in it ([`ClipRef`], [`TrackAddr`]) turned into
/// its place in the flat view `view`. Refused with `layer_not_found`, `clip_not_found` or
/// `track_not_found` when one names nothing.
///
/// A request naming an `expected_revision` other than `revision` is refused as stale first, so an
/// agent whose addresses are out of date learns that, not that a layer is missing.
pub fn resolve_request(view: &engine::Project, revision: u64, request: AgentRequest) -> Result<AgentRequest, AgentError> {
    let mut value = serde_json::to_value(&request).map_err(|error| AgentError::new("invalid_params", error.to_string()))?;
    if let Some(expected) = expected_revision_in(&value).filter(|expected| *expected != revision) {
        return Err(AgentError::stale(revision, expected));
    }
    resolve_value(view, &mut value)?;
    serde_json::from_value(value).map_err(|error| AgentError::new("invalid_params", error.to_string()))
}

/// Track `t` of the flat view as the agent names tracks ([`TrackAddr`]): `{parent, index}` for a
/// picture track, `{audio_track}` for a sound track, the bare index for a view with no layers.
pub fn track_address(view: &engine::Project, t: usize) -> Value {
    match view.tracks.get(t).and_then(|track| track.origin.0) {
        Some(engine::TrackRef::Picture { parent, index }) => json!({"parent": parent, "index": index}),
        Some(engine::TrackRef::Audio(a)) => json!({"audio_track": a}),
        None => json!(t),
    }
}

/// The `expected_revision` a serialized request names, wherever it sits in it.
fn expected_revision_in(value: &Value) -> Option<u64> {
    match value {
        Value::Object(object) => object.get("expected_revision").and_then(Value::as_u64).or_else(|| object.values().find_map(expected_revision_in)),
        Value::Array(items) => items.iter().find_map(expected_revision_in),
        _ => None,
    }
}

/// `value` (a result) with every flat clip address in it (an object with `track` and `clip`)
/// turned into the agent's form: `{layer, clip}` for a picture clip, `{audio_track, clip}` for a
/// sound clip, by the clips of `view`. Other keys of the object stay.
pub fn to_layer_addresses(view: &engine::Project, value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| to_layer_addresses(view, item)),
        Value::Object(object) => {
            if let (Some(t), Some(c)) = (object.get("track").and_then(index_of), object.get("clip").and_then(index_of)) {
                if let Some(track) = view.tracks.get(t) {
                    match (track.origin.0, track.clips.get(c).and_then(|clip| clip.origin.0)) {
                        (_, Some((layer, index))) => {
                            object.remove("track");
                            object.insert("layer".to_owned(), json!(layer));
                            object.insert("clip".to_owned(), json!(index));
                        }
                        (Some(engine::TrackRef::Audio(a)), None) => {
                            object.remove("track");
                            object.insert("audio_track".to_owned(), json!(a));
                        }
                        _ => {}
                    }
                }
            }
            object.values_mut().for_each(|item| to_layer_addresses(view, item));
        }
        _ => {}
    }
}

/// Reads a field where absent, `null` and a value mean different things: absent is `None`, `null`
/// is `Some(None)` and a value is `Some(Some(value))`.
pub fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// What to change of a text. A field that is absent stays; `null` takes off an outline, a box, a
/// shadow, a glow or an animation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<FontRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Rgba>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub outline: Option<Option<TextOutline>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub background: Option<Option<TextBackground>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Option<TextShadow>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub glow: Option<Option<TextGlow>>,
    /// The whole fill, any kind of paint; not together with `color`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<engine::TextPaint>,
    /// Every outline, replacing the text's (an empty list takes them off); not together with
    /// `outline`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outlines: Option<Vec<TextOutline>>,
    /// Every shadow, replacing the text's; not together with `shadow`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadows: Option<Vec<TextShadow>>,
    /// Every inner shadow, replacing the text's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_shadows: Option<Vec<engine::TextInnerShadow>>,
    /// The bloom; `null` takes it off.
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub bloom: Option<Option<engine::TextBloom>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<TextAlign>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_spacing: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<TextTransform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter_spacing: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animation: Option<TextAnimationPatch>,
    /// Changes the karaoke; `null` takes it off.
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub karaoke: Option<Option<KaraokePatch>>,
    /// A style of an installed text or subtitle style pack, `"<pack id>/<item id>"`, applied
    /// before the other fields, which override it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<String>,
}

impl TextPatch {
    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == TextPatch::default()
    }
}

/// What to change of the karaoke of a text. A field that is absent stays; a look given is merged
/// into that state's look field by field, and `null` takes the state's look off. `words` gives one time per word of the text as shaped (an empty list
/// shares the cue by characters again).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KaraokePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<engine::KaraokeMode>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub active: Option<Option<engine::KaraokeLook>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub spoken: Option<Option<engine::KaraokeLook>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub upcoming: Option<Option<engine::KaraokeLook>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub emphasis: Option<Option<engine::KaraokeLook>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<engine::KaraokeWord>>,
}

/// What to change of the animation of a text, one group at a time, like [`TextPatch`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextAnimationPatch {
    #[serde(default, rename = "in", deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub enter: Option<Option<AnimationRef>>,
    #[serde(default, rename = "out", deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub exit: Option<Option<AnimationRef>>,
    #[serde(default, rename = "loop", deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Option<AnimationRef>>,
}

//// One word of a recognised speech, with its time on the timeline in ticks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpokenWord {
    pub text: String,
    pub start: Time,
    pub end: Time,
}

/// One segment of a recognised speech: its span in ticks, its words, or its text when it has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpokenSegment {
    pub start: Time,
    pub end: Time,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub words: Vec<SpokenWord>,
}

// A change of the timeline; each is one undo step, except locking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "edit", rename_all = "snake_case")]
pub enum AgentEdit {
    /// Adds an empty sound track; answers its index.
    AudioTrackAdd,
    /// Adds an empty picture track on top of `parent` (the project, or a group); `kind` is what the
    /// editor's flat view shows it as until a layer lands on it. Answers `{parent, index}`.
    TrackAdd { kind: engine::TrackKind, parent: Option<engine::layer::LayerId> },
    TrackSetLocked { track: TrackAddr, locked: bool },
    TrackSetHidden { track: TrackAddr, hidden: bool },
    /// Changes the output frame size and frame rate; `None` keeps that one. An odd side is
    /// rounded down to even, as encoders of 4:2:0 video need. The rate is an exact fraction, such
    /// as 30000/1001 for 29.97 fps.
    ProjectSetOutput { width: Option<u32>, height: Option<u32>, frame_rate: Option<engine::FrameRate> },
    /// `duration` defaults to the length of the stream the track plays.
    ClipAdd { track: TrackAddr, source: PathBuf, start: Time, source_in: Option<Time>, duration: Option<Time>, speed: Option<f64> },
    /// A text clip with `content` in the style of `style` on top of a new text. `track` of `None`
    /// takes the first video track with room at `start`, or a new one.
    TextAdd { track: Option<TrackAddr>, start: Time, duration: Time, content: String, style: TextPatch },
    /// Changes the text of a text clip; its place follows the size of the picture.
    TextSet { clip: ClipRef, patch: TextPatch },
    /// Changes the preset animations of a clip with a picture, one group at a time.
    ClipSetAnimation { clip: ClipRef, animation: TextAnimationPatch },
    ClipMove { clip: ClipRef, track: TrackAddr, start: Time },
    ClipTrimStart { clip: ClipRef, start: Time },
    ClipTrimEnd { clip: ClipRef, end: Time },
    ClipSplit { clip: ClipRef, at: Time },
    ClipDelete { clip: ClipRef },
    EffectAdd { clip: ClipRef, package: String, params: Map<String, Value> },
    EffectRemove { clip: ClipRef, effect: usize },
    /// Limits effect `effect` of `clip` (a blur or pixelate) to `region`, in parts of the clip's
    /// picture. With `track_id` the region moves with that motion track of the clip's own source,
    /// anchored at the source time the clip shows at timeline time `at` (its start when absent);
    /// `follow_scale`, `follow_rotation` and `perspective` say how.
    EffectRegionSet { clip: ClipRef, effect: usize, region: engine::EffectRegion, track_id: Option<u32>, at: Option<Time>, follow_scale: bool, follow_rotation: bool, perspective: bool },
    /// Gives effect `effect` of `clip` the whole picture again.
    EffectRegionClear { clip: ClipRef, effect: usize },
    /// A transition after clip `after` (in a layer: to the next clip of the layer; the last clip
    /// of a layer, `{after_layer}`: to the next layer of the track).
    TransitionAdd { after: ClipRef, package: String, duration: Option<Time>, params: Map<String, Value> },
    TransitionRemove { after: ClipRef },
    ClipSetGain { clip: ClipRef, gain_db: f64 },
    ClipSetSpeed { clip: ClipRef, speed: f64 },
    /// Gives a clip a speed curve, or takes it away with `None`.
    ClipSetSpeedRamp { clip: ClipRef, ramp: Option<engine::SpeedRamp> },
    /// Freezes the frame shown at timeline time `at` for `length` (2 seconds when absent).
    ClipFreezeFrame { clip: ClipRef, at: Time, length: Option<Time> },
    ClipSetMuted { clip: ClipRef, muted: bool },
    ClipSetReverse { clip: ClipRef, reverse: bool },
    /// Pastes the attribute `groups` (effects, color, transform, animation) of clip `source` onto
    /// every clip of `targets`, replacing theirs, as one undo step.
    ClipPasteAttributes { source: ClipRef, targets: Vec<ClipRef>, groups: Vec<String> },
    ClipSetFades { clip: ClipRef, fade_in: Time, fade_out: Time },
    /// Sets the noise reduction of a clip; `None` keeps the clip's current value.
    ClipSetDenoise { clip: ClipRef, mode: Option<engine::DenoiseMode>, strength: Option<f64> },
    /// Sets the AI background removal of a clip; `None` keeps the clip's current value.
    ClipSetMatte { clip: ClipRef, model: Option<engine::MatteModel>, threshold: Option<f64>, feather: Option<f64>, edge: Option<f64>, invert: Option<bool>, temporal: Option<u32> },
    /// Sets the motion path of a clip, or removes it with `None`.
    ClipSetPath { clip: ClipRef, path: Option<engine::MotionPath> },
    /// Gives a still image a slow zoom or pan; `seed` of `None` is the clip's own.
    ClipKenBurns { clip: ClipRef, preset: engine::KenBurnsPreset, strength: f64, seed: Option<u64> },
    /// Sets the pitch shift and audio filter of a clip; `None` keeps the clip's current value. The
    /// audio filter is a built-in id (`robot`), `"<pack id>/<item id>"` of an audio filter pack, or
    /// `none` to remove it.
    ClipSetVoice { clip: ClipRef, semitones: Option<f64>, audio_filter: Option<String> },
    /// Sets the values of the plugin parameters of a clip's audio filter (`id -> value`), replacing
    /// those set before; empty gives every parameter the preset's value. An id no plugin of the
    /// filter has, or a value out of its range, is refused.
    ClipSetAudioFilterParams { clip: ClipRef, params: std::collections::BTreeMap<String, f64> },
    /// Sets how a clip fills the frame of its layer (its content); `None` leaves that one alone.
    /// `clip_set_transform` gives pan, zoom, rotation and opacity; `clip_set_content` also fit
    /// and crop.
    ClipSetContent { clip: ClipRef, fit: Option<engine::layer::ContentFit>, pan: Option<[f64; 2]>, zoom: Option<f64>, rotation: Option<f64>, opacity: Option<f64>, crop: Option<engine::layer::ContentCrop> },
    /// A keyframe of the content of a clip, `at` ticks from the start of the clip.
    ContentKeyframeSet { clip: ClipRef, property: engine::layer::ContentProperty, at: Time, value: f64, easing: Option<Easing> },
    ContentKeyframeRemove { clip: ClipRef, property: engine::layer::ContentProperty, at: Time },
    /// A new empty layer of `kind` on track `track` of `parent` (the project or a group), a new
    /// track on top of `parent` when `track` is absent.
    LayerAdd { kind: engine::layer::LayerKind, parent: Option<engine::layer::LayerId>, track: Option<usize>, start: Time, duration: Time, name: Option<String> },
    LayerRemove { layer: engine::layer::LayerId },
    /// Moves a layer onto track `track` of `parent` (when `track` is given) and to `start`.
    LayerMove { layer: engine::layer::LayerId, parent: Option<engine::layer::LayerId>, track: Option<usize>, start: Option<Time> },
    LayerGroup { layers: Vec<engine::layer::LayerId> },
    LayerUngroup { layer: engine::layer::LayerId },
    /// Sets the frame of a layer; `None` leaves that one alone, `aspect: Some(None)` takes the
    /// shape of the parent frame.
    LayerSetFrame { layer: engine::layer::LayerId, width: Option<f64>, #[serde(default, deserialize_with = "double_option")] aspect: Option<Option<f64>>, auto_size: Option<bool>, padding: Option<f64> },
    /// Sets the static motion of a layer; `None` leaves that one alone.
    LayerSetTransform { layer: engine::layer::LayerId, x: Option<f64>, y: Option<f64>, scale: Option<f64>, rotation: Option<f64>, skew_x: Option<f64>, skew_y: Option<f64>, anchor: Option<[f64; 2]>, opacity: Option<f64> },
    LayerKeyframeSet { layer: engine::layer::LayerId, property: engine::layer::LayerProperty, at: Time, value: f64, easing: Option<Easing> },
    LayerKeyframeRemove { layer: engine::layer::LayerId, property: engine::layer::LayerProperty, at: Time },
    LayerSetPath { layer: engine::layer::LayerId, path: Option<engine::MotionPath> },
    /// Makes a layer follow motion track `link.track_id` as seen through clip `ref_clip` of layer
    /// `ref_layer`.
    LayerFollowSet { layer: engine::layer::LayerId, link: engine::TrackLink, ref_layer: engine::layer::LayerId, ref_clip: usize, offset: [f64; 2], follow_distance_scale: bool, perspective: bool },
    LayerFollowClear { layer: engine::layer::LayerId },
    /// Adds an effect to a layer, at `index` of its effects (the end when absent).
    LayerEffectAdd { layer: engine::layer::LayerId, package: String, params: Map<String, Value>, index: Option<usize> },
    LayerEffectRemove { layer: engine::layer::LayerId, effect: usize },
    /// Moves effect `effect` of a layer to index `to`.
    LayerEffectMove { layer: engine::layer::LayerId, effect: usize, to: usize },
    /// Sets parameters of effect `effect` of a layer; the others stay.
    LayerEffectSetParams { layer: engine::layer::LayerId, effect: usize, params: Map<String, Value> },
    /// A keyframe of a parameter of an effect of a layer, `at` from the start of the layer.
    LayerEffectKeyframeSet { layer: engine::layer::LayerId, effect: usize, param: String, at: Time, value: f64, easing: Option<Easing> },
    LayerEffectKeyframeRemove { layer: engine::layer::LayerId, effect: usize, param: String, at: Time },
    /// `at` is in ticks from the start of the clip. `easing` of `None` keeps the one replaced.
    KeyframeSet { clip: ClipRef, target: KeyframeTarget, at: Time, value: f64, easing: Option<Easing> },
    KeyframeRemove { clip: ClipRef, target: KeyframeTarget, at: Time },
    /// Adds an SRT file, read from `path` or given as `content` (exactly one), as a new subtitle
    /// track with one text clip per cue, in the subtitle style `style_id` when given.
    SubtitleImport { path: Option<PathBuf>, content: Option<String>, style_id: Option<String> },
    /// Adds subtitles timed by word as text clips, as one undo step: in subtitle track `track`, or
    /// in a new subtitle track when absent. The clips are in the subtitle style `style_id` when
    /// given (else the track's own), cut as the limits say.
    SubtitleAddWords { track: Option<TrackAddr>, style_id: Option<String>, segments: Vec<SpokenSegment>, max_chars_per_line: Option<usize>, max_words_per_clip: Option<usize> },
    /// Gives subtitle track `track` the subtitle style `style_id`. A cue with a style of its own
    /// keeps it unless `all`.
    SubtitleSetStyle { track: TrackAddr, style_id: String, all: bool },
    /// Adds a marker to the ruler at `at` (timeline ticks); answers the index it got.
    MarkerAdd { at: Time, label: Option<String>, color: Option<Rgba> },
    MarkerRemove { marker: usize },
    /// Moves a marker; answers the index it now has.
    MarkerMove { marker: usize, at: Time },
    /// Takes the beats off a clip.
    ClipBeatsClear { clip: ClipRef },
    /// Lays the clips of the track of `clip`, from it on, out on the beats the clips of the other
    /// tracks play, a cut every `every` beats (1 when absent); answers how many clips moved.
    ClipsArrangeOnBeats { clip: ClipRef, every: Option<usize> },
    /// A censor region from `start` for `duration`: a new sticker layer on track `track` of
    /// `parent` (the project, or a group), or on a new track on top of `parent`. The layer's frame
    /// is the region; `placement` absent: a third of the frame wide in the middle. It hides only
    /// what is below it in its group: at the top level it does nothing (warning `no_effect`).
    CensorAdd { parent: Option<engine::layer::LayerId>, track: Option<usize>, start: Time, duration: Time, placement: Option<ClipPlacement>, censor: engine::CensorContent },
    /// An adjustment clip, with no effects yet, from `start` for `duration`, in a new sticker
    /// layer placed as for [`AgentEdit::CensorAdd`]; it changes only what is below it in its group.
    AdjustmentAdd { parent: Option<engine::layer::LayerId>, track: Option<usize>, start: Time, duration: Time },
    /// Makes `clip` follow motion track `track_id` through `reference`, the clip that shows the
    /// tracked file, anchored at the source time `reference` shows at timeline time `at` (its start
    /// when absent): there the clip stands where it is placed.
    ClipFollowSet { clip: ClipRef, track_id: u32, reference: ClipRef, at: Option<Time>, follow_scale: bool, follow_distance_scale: bool, follow_rotation: bool, smooth: f64, perspective: bool },
    /// Stops `clip` following a motion track.
    ClipFollowClear { clip: ClipRef },
    /// Locks the frame of video clip `clip` to motion track `track_id` of its own source, anchored
    /// at the source time it shows at timeline time `at` (its start when absent): the object stays
    /// where it is at the anchor and the frame moves against it. `zoom` absent: 1.
    ClipLockSet { clip: ClipRef, track_id: u32, at: Option<Time>, lock_scale: bool, lock_rotation: bool, zoom: Option<f64>, smooth: f64, perspective: bool },
    /// Ends the lock of `clip`.
    ClipLockClear { clip: ClipRef },
    /// Stabilizes video clip `clip` on the camera track of its file (made, with its start sample,
    /// when the file has none), or ends it with `remove`. What is absent keeps the clip's value; a
    /// `zoom` turns the automatic zoom off unless `auto_zoom` says otherwise. Answers the track id.
    ClipSetStabilize { clip: ClipRef, remove: bool, smooth: Option<f64>, tripod: Option<bool>, zoom: Option<f64>, auto_zoom: Option<bool> },
    /// Adds or replaces a sample of motion track `track_id`, or starts a new track of the source
    /// of `clip` with it when `track_id` is absent. Answers the track id.
    TrackSetSample { track_id: Option<u32>, clip: Option<ClipRef>, sample: engine::TrackSample },
    /// Starts a new motion track of the source of `clip` with one sample placed by hand: the box
    /// `sample` (its `source_time` ignored) at the source time `clip` shows at timeline time `at`
    /// (its start when absent). Answers the track id.
    TrackCreate { clip: ClipRef, at: Option<Time>, sample: engine::TrackSample },
    /// Sets the smoothing of everything that follows motion track `track_id`, in seconds of source.
    TrackSmooth { track_id: u32, smooth: f64 },
    /// Turns the follow of `clip`, or its lock when it has one, into keyframes and drops it.

    TrackBakeKeyframes { clip: ClipRef },
    /// Reframes `clip` to `aspect` (9:16, 1:1 or 4:5) following motion track `track_id` (the first
    /// track of its file when absent); `set_output` (default: when the output is landscape) first
    /// gives the output that shape.
    AutoReframe { clip: ClipRef, track_id: Option<u32>, aspect: Option<String>, set_output: Option<bool> },
}

/// Which output frame to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTarget {
    Time(Time),
    Frame(i64),
}

/// One thing asked of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum AgentRequest {
    SessionStatus,
    ProjectNew { discard_changes: bool },
    ProjectOpen { path: PathBuf, discard_changes: bool },
    ProjectSave { path: Option<PathBuf>, overwrite: bool },
    ProjectGet,
    /// The history of projects opened lately (the launcher's list), newest first; the first
    /// `limit` when given.
    ProjectRecent { limit: Option<usize> },
    /// The effects and transitions matching `filter`; a list tool keeps the first `limit` items of
    /// each list it returns, every one when `None`.
    PackagesList { filter: Option<String>, limit: Option<usize> },
    /// The installed packs of every kind, or of `kind`, as the package manager lists them. Read only.
    InstalledPacks { kind: Option<String> },
    /// The font families a text can name, only those matching `filter` (see [`crate::search`]).
    FontList { filter: Option<String>, limit: Option<usize> },
    /// The preset animations a clip with a picture can name: id, group and default duration, only
    /// those matching `filter`.
    ClipAnimationList { filter: Option<String>, limit: Option<usize> },
    /// The audio filters a clip can name: the built-in ones and those of the installed audio filter
    /// packs, only those matching `filter`.
    AudioFilterList { filter: Option<String>, limit: Option<usize> },
    /// The styles of the installed text (`text`) or subtitle (`subtitle`) style packs; both when
    /// `kind` is `None`, only those matching `filter`.
    TextStyleList { kind: Option<String>, filter: Option<String>, limit: Option<usize> },
    /// The items of the installed music, sfx and sticker packs, each with the `asset:` source
    /// `clip_add` takes; only `kind` when given, and only items matching every word of `filter`.
    AssetList { kind: Option<String>, filter: Option<String>, limit: Option<usize> },
    /// The text clips of subtitle track `track` as an SRT file, also written to `path` when given.
    SubtitleExport { track: TrackAddr, path: Option<PathBuf>, overwrite: bool },
    /// The markers of the ruler and the beats every clip plays, in timeline time.
    MarkersList,
    /// Detects the beats of the sound of the source of `clip` and writes them to that source as one
    /// undo step. A session without a window waits for the result; an open window detects in the
    /// background and answers `running` with the progress until a later call finds the result
    /// ready. A failed detection is reported, not run again, unless `retry` is set.
    BeatsDetect {
        expected_revision: u64,
        clip: ClipRef,
        #[serde(default)]
        retry: bool,
    },
    /// Detects the scene cuts of video clip `clip` and splits it there (or, with `markers_only`,
    /// adds markers there) as one undo step. Waits or answers `running` like [`Self::BeatsDetect`].
    ScenesDetect {
        expected_revision: u64,
        clip: ClipRef,
        #[serde(default)]
        markers_only: bool,
        #[serde(default)]
        retry: bool,
    },
    /// Runs the object tracker on motion track `track_id` from its sample at source time `from`
    /// (by default the last sample placed by hand going forward, the first going backward),
    /// `forward` (default) or `backward`, up to the next sample placed by hand, the end of the file
    /// or a lost frame; `rotation` (default true) follows the object's turn. The samples are written
    /// as one undo step when it ends. `both` tracks forwards, then backwards from the same sample. A session without a window waits and answers the outcome; an
    /// open window answers the job at once, for [`AgentRequest::TrackStatus`].
    TrackRun {
        expected_revision: u64,
        track_id: u32,
        from: Option<Time>,
        direction: Option<String>,
        rotation: Option<bool>,
        /// `fast` (classical, the default) or `robust` (NanoTrack).
        mode: Option<String>,
    },
    /// Where tracker job `job` (the last one when absent) stands.
    TrackStatus { job: Option<u64> },
    /// Stops tracker job `job` (the last one when absent); it writes the samples made so far.
    TrackCancel { job: Option<u64> },
    /// Finds every face in video `clip` (the part of its file it shows, the preview proxy when
    /// there is one) with the face detector, joins them into face tracks, and adds a motion track
    /// and a censor region following it per face, as one undo step when the job ends. `shape`,
    /// `feather` and `mode` style the regions (ellipse, 0.3 and a blur by default). A session
    /// without a window waits and answers the outcome; an open window answers the job at once, for
    /// [`AgentRequest::CensorFacesStatus`].
    CensorFaces {
        expected_revision: u64,
        clip: ClipRef,
        shape: Option<engine::RegionShape>,
        feather: Option<f64>,
        mode: Option<engine::CensorMode>,
    },
    /// Where face censor job `job` (the last one when absent) stands.
    CensorFacesStatus { job: Option<u64> },
    /// Stops face censor job `job` (the last one when absent); it then adds nothing.
    CensorFacesCancel { job: Option<u64> },
    Edit { expected_revision: u64, edit: AgentEdit },
    Undo { expected_revision: u64 },
    Redo { expected_revision: u64 },
    FrameCapture { target: CaptureTarget, max_width: u32 },
    /// The animated preview of transition package `id`, at the long edge `size`, as `frames`
    /// pictures or as an MP4 file. The MCP server answers it itself in both modes, so a window
    /// never renders it; see [`super::previews`].
    TransitionPreview { id: String, format: super::previews::PreviewFormat, frames: u32, size: u32 },
    /// The picture of sticker `source` (an `asset:` source), at most `size` on its long edge, as
    /// `frames` pictures or an MP4 file when it is animated. Answered by the MCP server too.
    AssetPreview { source: String, format: super::previews::PreviewFormat, frames: u32, size: u32 },
    /// `codec` is h264 (default) or hevc; `encoder` is auto (default) or an encoder name.
    ExportStart { out: PathBuf, overwrite: bool, codec: Option<String>, encoder: Option<String> },
    ExportStatus { job: Option<u64> },
    ExportCancel { job: Option<u64> },
    /// The installed templates and their slots; see [`super::template`].
    TemplateList,
    /// A new project made from the installed template `id`, in place of the open one.
    TemplateApply { id: String, slots: Vec<super::template::SlotGiven>, expected_revision: Option<u64>, discard_changes: bool },
    /// The open project saved as a template pack, installed in the user's root unless `install` is false.
    /// With no `out` a window asks the user where to save it; no window refuses it. An existing
    /// `out` is replaced only when `overwrite` is true.
    TemplateSave { name: String, description: Option<String>, tags: Vec<String>, slots: Option<Vec<super::template::SlotMark>>, out: Option<PathBuf>, overwrite: bool, install: bool, expected_revision: Option<u64> },
}

/// A refused or failed request. `code` is stable, `message` is for reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub data: Value,
}

/// What a request gives: a JSON object carrying `revision`, or an error.
pub type AgentResult = Result<Value, AgentError>;

impl AgentError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into(), data: Value::Null }
    }

    pub fn stale(current: u64, expected: u64) -> Self {
        Self { code: "stale_revision".to_owned(), message: format!("the project is at revision {current}, not {expected}: read it again"), data: json!({"revision": current}) }
    }

    pub fn from_edit(error: &EditError) -> Self {
        Self::new(edit_error_code(error), error.to_string())
    }
}

/// The stable code of a refusal. No `_` arm: a new reason must be given one.
pub fn edit_error_code(error: &EditError) -> &'static str {
    match error {
        EditError::TrackNotFound { .. } => "track_not_found",
        EditError::ClipNotFound { .. } => "clip_not_found",
        EditError::EffectNotFound { .. } => "effect_not_found",
        EditError::TransitionNotFound { .. } => "transition_not_found",
        EditError::TrackKindMismatch { .. } => "track_kind_mismatch",
        EditError::NoRoom { .. } => "no_room",
        EditError::Overlap { .. } => "overlap",
        EditError::TimeOverflow { .. } => "time_overflow",
        EditError::TransitionOnEdge { .. } => "transition_on_edge",
        EditError::BeforeSourceStart { .. } => "before_source_start",
        EditError::SplitOutsideClip { .. } => "split_outside_clip",
        EditError::SplitInsideFade { .. } => "split_inside_fade",
        EditError::SplitInsideTransition { .. } => "split_inside_transition",
        EditError::SplitInsideHold { .. } => "split_inside_hold",
        EditError::TrackLocked { .. } => "track_locked",
        EditError::SpeedOverlap { .. } => "speed_overlap",
        EditError::SpeedOfImage { .. } => "speed_of_image",
        EditError::RampedClip { .. } => "ramped_clip",
        EditError::FreezeOfStill { .. } => "freeze_of_still",
        EditError::FreezeLength { .. } => "freeze_length",
        EditError::ReverseOfStill { .. } => "reverse_of_still",
        EditError::KeyframeOutsideClip { .. } => "keyframe_outside_clip",
        EditError::KeyframeNotFound { .. } => "keyframe_not_found",
        EditError::NoPlacement { .. } => "no_placement",
        EditError::NotText { .. } => "not_text",
        EditError::NotCensor { .. } => "not_censor",
        EditError::MotionTrackNotFound { .. } => "motion_track_not_found",
        EditError::TrackRunStale { .. } => "track_run_stale",
        EditError::NotFollowing { .. } => "not_following",
        EditError::BakePerspective { .. } => "bake_perspective",
        EditError::NotLocked { .. } => "not_locked",
        EditError::NotImage { .. } => "not_image",
        EditError::KenBurnsStrength { .. } => "out_of_range",
        EditError::AudioFilterParams { .. } => "invalid_params",
        EditError::MarkerNotFound { .. } => "marker_not_found",
        EditError::Invalid(_) => "invalid_project",
        EditError::Layer(error) => layer_error_code(error),
    }
}

/// The stable code of a refusal of the layer project. No `_` arm: a new reason must be given one.
pub fn layer_error_code(error: &engine::layer_edit::EditError) -> &'static str {
    use engine::layer_edit::EditError as E;
    match error {
        E::LayerNotFound { .. } => "layer_not_found",
        E::TrackNotFound { .. } | E::AudioTrackNotFound { .. } => "track_not_found",
        E::ClipNotFound { .. } | E::AudioClipNotFound { .. } => "clip_not_found",
        E::NotGroup { .. } | E::IsGroup { .. } | E::WrongLayerKind { .. } => "wrong_layer_kind",
        E::TrackLocked { .. } => "track_locked",
        E::Overlap { .. } => "overlap",
        E::IntoItself { .. } | E::NotSiblings { .. } | E::NothingToGroup | E::UngroupRefused { .. } | E::GroupRestacks { .. } => "group_refused",
        E::TransitionInTheWay { .. } => "transition_in_the_way",
        E::OutsideLayer { .. } | E::OutsideClip { .. } => "outside_layer",
        E::KeyframeNotFound { .. } => "keyframe_not_found",
        E::BadValue { .. } | E::KenBurnsStrength { .. } => "out_of_range",
        E::NotFollowing { .. } => "not_following",
        E::BakePerspective { .. } => "bake_perspective",
        E::NoPose { .. } => "no_pose",
        E::BakeDistorts { .. } => "bake_distorts",
        E::NotImage { .. } => "not_image",
        E::MotionTrackNotFound { .. } => "motion_track_not_found",
        E::Clip { error, .. } | E::AudioClip { error, .. } | E::Extras(error) => edit_error_code(error),
        E::ViewEdit { .. } => "layer_view_refused",
        E::Invalid(errors) if errors.iter().any(|e| matches!(e, engine::layer::LayerError::GroupTooDeep { .. })) => "group_too_deep",
        E::Invalid(_) => "invalid_project",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A track in a result is named the way the agent names tracks, not by its flat index.
    #[test]
    fn a_track_of_a_layered_view_is_named_by_parent_and_index() {
        let empty = engine::layer::LayerProject { version: engine::SUPPORTED_VERSION, output: engine::Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![engine::layer::Track::default(), engine::layer::Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
        let clip = crate::editor::new_clip("b.mp4", engine::Time::ZERO, engine::Time::from_ticks(90_000));
        let (p, b) = engine::layer_edit::add_clip_layer(&empty, engine::layer::LayerKind::Video, None, 1, clip, None).unwrap();
        let (p, group) = engine::layer_edit::group_layers(&p, &[b]).unwrap();
        let view = p.view();
        let t = view.tracks.iter().position(|track| track.clips.iter().any(|clip| clip.origin.0.is_some_and(|(id, _)| id == b))).unwrap();
        assert_eq!(track_address(&view, t), json!({"parent": group, "index": 0}));
        let mut flat = view.clone();
        flat.tracks[t].origin = Default::default();
        assert_eq!(track_address(&flat, t), json!(t), "a view with no layers keeps the index");
    }
}
