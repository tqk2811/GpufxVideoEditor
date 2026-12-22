//! The layer model: the project file of format version 2 (see `docs/plans/spec-layer-model-vi.md`
//! and the rules in `docs/designs/LayerRules-vi.md`).
//!
//! A [`Track`] is a row of [`Layer`]s that decides the stacking order; a layer is a block of time
//! with a frame ([`LayerFrame`]) that cuts everything drawn in it and owns all motion
//! ([`LayerMotion`]); the clips in a layer are its content ([`ClipContent`]). A layer of kind
//! [`LayerKind::Group`] holds tracks of its own instead of clips. Sound tracks are apart
//! ([`AudioTrack`]).
//!
//! Layer model phase 1: the schedule, the renderer, the edits and the editor still work on the
//! flat model of [`crate::project::Project`] (tracks of clips, each clip moving itself). A file is
//! read as a [`LayerProject`] and turned into the flat model with [`LayerProject::to_flat`], and the
//! flat model is written back through [`LayerProject::from_flat`]. That mapping is temporary: it
//! goes away when the later phases move the engine onto the layer model.

use crate::keyframe::{keyframes_problem, ClipMotion, ClipProperty, Keyframe, MAX_ROTATION};
use crate::motion_path::MotionPath;
use crate::project::{Clip, ClipBeats, ClipCrop, ClipPlacement, ClipSlot, Effect, LoadError, Marker, Output, Project, SubtitleTrack, Track as FlatTrack, TrackKind, Transition, SUPPORTED_VERSION};
use crate::time::Time;
use crate::tracking::{Follow, TrackLink, TrackLock};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

/// How deep groups may nest: a group on a track of the project is depth 1.
pub const MAX_GROUP_DEPTH: usize = 8;
/// The narrowest a frame may be, in parts of the width of the frame it sits in.
pub const MIN_FRAME_WIDTH: f64 = 0.001;
/// The widest a frame may be, in parts of the width of the frame it sits in.
pub const MAX_FRAME_WIDTH: f64 = 16.0;
/// The range of [`LayerFrame::aspect`] (width over height).
pub const FRAME_ASPECT_RANGE: std::ops::RangeInclusive<f64> = 0.01..=100.0;
/// The largest [`LayerFrame::padding`], in parts of the width of the parent frame.
pub const MAX_FRAME_PADDING: f64 = 1.0;
/// How far from the parent frame the centre of a layer may be, in parts of it.
pub const MAX_LAYER_OFFSET: f64 = 16.0;
/// The range of [`LayerMotion::scale`] and of [`ClipContent::zoom`].
pub const SCALE_RANGE: std::ops::RangeInclusive<f64> = 0.001..=1000.0;
/// The largest skew, in degrees either way: at 90 the frame would be flat.
pub const MAX_SKEW: f64 = 89.0;

/// The durable id of a layer in a project: what selection, undo, MCP and templates name it by. It
/// does not change when layers are reordered or moved into a group. Never 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LayerId(pub u64);

impl fmt::Display for LayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What a layer holds; picks the sources it takes, its icon and its inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerKind {
    /// Video files and images; also censor and adjustment clips are not here but on stickers.
    #[default]
    Video,
    /// Stickers and images; also the censor and adjustment clips.
    Sticker,
    /// Text clips, the frame fitted to the text when [`LayerFrame::auto_size`] is on.
    Text,
    /// Subtitle cues: text clips with gaps between them, as wide as the output.
    Subtitle,
    /// A layer of layers: tracks of its own instead of clips.
    Group,
}

impl LayerKind {
    /// The name in the file.
    pub fn name(self) -> &'static str {
        match self {
            LayerKind::Video => "video",
            LayerKind::Sticker => "sticker",
            LayerKind::Text => "text",
            LayerKind::Subtitle => "subtitle",
            LayerKind::Group => "group",
        }
    }
}

/// A project of format version 2: output settings, picture tracks of layers (bottom track first)
/// and sound tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerProject {
    /// Format version; must be [`SUPPORTED_VERSION`].
    pub version: u32,
    /// Output frame size and cadence.
    pub output: Output,
    /// Picture tracks in compositing order, index 0 at the bottom.
    #[serde(default)]
    pub tracks: Vec<Track>,
    /// Sound tracks. The sound of a video clip on a layer plays with that clip, not here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_tracks: Vec<AudioTrack>,
    /// As [`Project::markers`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// As [`Project::beats`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub beats: BTreeMap<String, Arc<ClipBeats>>,
    /// As [`Project::motion_tracks`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub motion_tracks: Vec<crate::tracking::MotionTrack>,
    /// As [`Project::template`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The version of each pack the project uses, by its key under `packages/`, as it was when the
    /// project was last saved by the editor. Opening the project warns about a pack installed in
    /// another version; it does not stop it opening. Left out of the file when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pack_versions: BTreeMap<String, String>,
}

/// A row of layers. It has no kind: layers of every kind may share it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    /// Layers sorted by `start`, which must not overlap.
    #[serde(default)]
    pub layers: Vec<Layer>,
    /// Transitions between two neighbouring layers, drawn on the frame the track sits in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<LayerTransition>,
    /// Whether every edit of the track is refused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// Whether the track is left out of the picture and the sound.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    /// The name shown on the track header; absent: the editor numbers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the flat view shows this track as while no layer on it says (see [`ViewHint`]). Not
    /// part of the file.
    #[serde(skip)]
    pub view_hint: ViewHint,
}

/// The kind and subtitle settings the flat view ([`LayerProject::flat_view`]) last gave a track,
/// so an empty track added in the view as a sticker or subtitle track stays one until a layer
/// lands on it. Not saved: an empty track reads back as a video track. Compares equal to any
/// other. Layer model phase 6, until the timeline works on layers (phase 4).
#[derive(Debug, Clone, Default)]
pub struct ViewHint {
    /// Where the track was in the view, so adding a track in the view (which appends it) does not
    /// move the others.
    pub position: Option<usize>,
    pub kind: Option<TrackKind>,
    pub subtitle: Option<SubtitleTrack>,
}

impl PartialEq for ViewHint {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// A transition between layer `after_layer` and the layer right after it on the same track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerTransition {
    /// The first of the two layers.
    pub after_layer: LayerId,
    /// Transition package name.
    pub package: String,
    /// Length of the transition window, centred on the cut as in [`Transition`].
    pub duration: Time,
    /// Static parameters, passed through to the package.
    #[serde(default)]
    pub params: Map<String, Value>,
}

/// A sound track: clips that only give sound.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AudioTrack {
    /// Clips, which must not overlap.
    #[serde(default)]
    pub clips: Vec<Clip>,
    /// Crossfades between clip `after_clip` and the next.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<Transition>,
    /// Whether every edit of the track is refused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// Whether the track is left out of the mix.
    #[serde(default, skip_serializing_if = "is_false")]
    pub muted: bool,
    /// The name shown on the track header; absent: the editor numbers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// See [`ViewHint`]; only its position counts here. Not part of the file.
    #[serde(skip)]
    pub view_hint: ViewHint,
}

/// A block of time on a track with a frame and a motion of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// See [`LayerId`].
    pub id: LayerId,
    pub kind: LayerKind,
    /// A name shown on the block; absent: the name of its first clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where the block starts, in the time of the timeline it sits in (the project, or the group
    /// it is in). Every time inside the layer counts from here.
    pub start: Time,
    /// The length of the block.
    pub duration: Time,
    /// The frame that cuts everything drawn in the layer.
    #[serde(default, skip_serializing_if = "LayerFrame::is_default")]
    pub frame: LayerFrame,
    /// Where the frame sits and how it moves.
    #[serde(default, skip_serializing_if = "LayerMotion::is_default")]
    pub motion: LayerMotion,
    /// Effects on the picture of the whole layer, after those of its clips. Their keyframe times
    /// count from the start of the layer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<Effect>,
    /// The clips of a layer that is not a group, sorted, not overlapping, inside the layer; their
    /// `start` counts from the start of the layer. Usually one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<LayerClip>,
    /// Transitions between two neighbouring clips of the layer, drawn inside the frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<Transition>,
    /// The tracks of a group (bottom first); times count from the start of the group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<Track>,
    /// Whether a group is folded on the timeline. Only on groups.
    #[serde(default, skip_serializing_if = "is_false")]
    pub collapsed: bool,
    /// What makes a subtitle layer; present only on kind `subtitle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<SubtitleTrack>,
    /// Marks the layer as a picture slot of a template (its aspect is that of the frame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<ClipSlot>,
}

impl Layer {
    /// An empty layer of `kind` from `start` for `duration`, as large as the frame it sits in.
    pub fn new(id: LayerId, kind: LayerKind, start: Time, duration: Time) -> Layer {
        Layer {
            id,
            kind,
            name: None,
            start,
            duration,
            frame: LayerFrame::default(),
            motion: LayerMotion::default(),
            effects: Vec::new(),
            clips: Vec::new(),
            transitions: Vec::new(),
            tracks: Vec::new(),
            collapsed: false,
            subtitle: None,
            slot: None,
        }
    }

    /// The end of the block, `None` when it overflows.
    pub fn end(&self) -> Option<Time> {
        self.start.checked_add(self.duration)
    }

    /// Whether the layer is a group.
    pub fn is_group(&self) -> bool {
        self.kind == LayerKind::Group
    }
}

/// A clip in a layer: the clip with how it fills the frame.
///
/// Layer model phase 1: [`Clip`] still carries the fields of the flat model (`placement`, `crop`,
/// `motion`, `follow`, `lock`); in a layer they must be empty (see [`validate_layers`]), the
/// content says how the clip fills the frame. Phase 3 moves `content` into [`Clip`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerClip {
    #[serde(flatten)]
    pub clip: Clip,
    /// How the clip fills the frame of its layer.
    #[serde(default, skip_serializing_if = "ClipContent::is_default")]
    pub content: ClipContent,
}

impl LayerClip {
    /// `clip` with the default content.
    pub fn new(clip: Clip) -> LayerClip {
        LayerClip { clip, content: ClipContent::default() }
    }
}

/// The frame of a layer: the rectangle that cuts everything drawn in it. Its size at scale 1 is set
/// by hand (`width`, `aspect`) or, with `auto_size`, pushed out by its content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerFrame {
    /// Width in parts of the width of the frame the layer sits in (the output, or its group);
    /// 1 is as wide. With `auto_size` on a video or sticker layer: the width of its picture before
    /// the content zoom; ignored on a text or subtitle layer.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub width: f64,
    /// Width over height. Absent: that of the frame the layer sits in, so a new output size keeps
    /// a background layer filling it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect: Option<f64>,
    /// "Content pushes the frame": the size comes from the content, the largest over every clip of
    /// the layer and its animation, plus `padding` (text and subtitle: the box of the text; video
    /// and sticker: the bounding box of the picture at its natural size, zoomed and turned), and
    /// grows around the anchor. Text, subtitle, video and sticker layers only; never a group or a
    /// censor or adjustment layer (user chốt 2026-12-19).
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_size: bool,
    /// The margin around the content of an `auto_size` frame, in parts of the parent frame width.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub padding: f64,
    /// Whether what falls outside the frame is cut. Always true in this version.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub clip_content: bool,
}

impl Default for LayerFrame {
    fn default() -> Self {
        LayerFrame { width: 1.0, aspect: None, auto_size: false, padding: 0.0, clip_content: true }
    }
}

impl LayerFrame {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A property of a layer that can have keyframes; the times count from the start of the layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerProperty {
    X,
    Y,
    Scale,
    Rotation,
    SkewX,
    SkewY,
    Opacity,
}

impl LayerProperty {
    pub const ALL: [LayerProperty; 7] = [LayerProperty::X, LayerProperty::Y, LayerProperty::Scale, LayerProperty::Rotation, LayerProperty::SkewX, LayerProperty::SkewY, LayerProperty::Opacity];

    /// The name in the file.
    pub fn name(self) -> &'static str {
        match self {
            LayerProperty::X => "x",
            LayerProperty::Y => "y",
            LayerProperty::Scale => "scale",
            LayerProperty::Rotation => "rotation",
            LayerProperty::SkewX => "skew_x",
            LayerProperty::SkewY => "skew_y",
            LayerProperty::Opacity => "opacity",
        }
    }

    /// Whether `value` is allowed for the property.
    pub fn accepts(self, value: f64) -> bool {
        match self {
            LayerProperty::X | LayerProperty::Y => value.is_finite() && value.abs() <= MAX_LAYER_OFFSET,
            LayerProperty::Scale => SCALE_RANGE.contains(&value),
            LayerProperty::Rotation => value.is_finite() && value.abs() <= MAX_ROTATION,
            LayerProperty::SkewX | LayerProperty::SkewY => value.is_finite() && value.abs() <= MAX_SKEW,
            LayerProperty::Opacity => (0.0..=1.0).contains(&value),
        }
    }
}

/// Where the frame of a layer sits in the frame of its parent and how it moves. Positions are in
/// the 0..1 UV space of the parent frame (top left 0, 0; y down); angles in clockwise degrees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerMotion {
    /// Where the anchor of the frame is; 0.5, 0.5 is the middle of the parent. With the default
    /// anchor (the middle of the frame) it is the centre of the frame.
    #[serde(default = "half", skip_serializing_if = "is_half")]
    pub x: f64,
    #[serde(default = "half", skip_serializing_if = "is_half")]
    pub y: f64,
    /// Scale of the frame and its content together, after the size of the frame.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub scale: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rotation: f64,
    /// Skew of the frame into a parallelogram, in degrees.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skew_x: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skew_y: f64,
    /// The anchor point of the frame, in the 0..1 space of the frame itself: the point placed at
    /// `x`, `y`, turned, scaled and skewed around, and that stays put when the frame grows (user
    /// chốt 2026-12-19). Default the middle.
    #[serde(default = "centre", skip_serializing_if = "is_centre")]
    pub anchor: [f64; 2],
    /// Opacity of the whole layer, times that of its clips and of its groups.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub opacity: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyframes: BTreeMap<LayerProperty, Vec<Keyframe>>,
    /// Equations of the frame over `t` (seconds from the start of the layer), `d` (its duration)
    /// and `p`; see [`MotionPath`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<MotionPath>,
    /// The frame follows an object tracked through a clip of another layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<LayerFollow>,
    /// The frame moves against an object tracked on the source of the clip shown at each moment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<TrackLock>,
}

impl Default for LayerMotion {
    fn default() -> Self {
        LayerMotion { x: 0.5, y: 0.5, scale: 1.0, rotation: 0.0, skew_x: 0.0, skew_y: 0.0, anchor: [0.5, 0.5], opacity: 1.0, keyframes: BTreeMap::new(), path: None, follow: None, lock: None }
    }
}

impl LayerMotion {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A layer whose frame follows a motion track seen through clip `ref_clip` of layer `ref_layer`
/// (the reference clip, which shows the tracked file). As [`Follow`], with the reference named by
/// the durable layer id.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayerFollow {
    #[serde(flatten)]
    pub link: TrackLink,
    pub ref_layer: LayerId,
    /// Index of the reference clip in that layer.
    #[serde(default)]
    pub ref_clip: usize,
    /// As [`Follow::offset`].
    #[serde(default, skip_serializing_if = "is_zero_pair")]
    pub offset: [f64; 2],
    /// As [`Follow::follow_distance_scale`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub follow_distance_scale: bool,
    /// As [`Follow::perspective`]: the canvas of the frame is warped by the homography.
    #[serde(default, skip_serializing_if = "is_false")]
    pub perspective: bool,
}

/// How a clip's picture fills the frame of its layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentFit {
    /// Fills the frame, the overflow cut.
    #[default]
    Cover,
    /// Fits inside the frame, transparent around.
    Contain,
    /// Pressed into the frame, its shape changed.
    Stretch,
}

/// A property of a clip's content that can have keyframes; the times count from the start of the
/// clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentProperty {
    PanX,
    PanY,
    Zoom,
    Rotation,
    Opacity,
}

impl ContentProperty {
    pub const ALL: [ContentProperty; 5] = [ContentProperty::PanX, ContentProperty::PanY, ContentProperty::Zoom, ContentProperty::Rotation, ContentProperty::Opacity];

    /// The name in the file.
    pub fn name(self) -> &'static str {
        match self {
            ContentProperty::PanX => "pan_x",
            ContentProperty::PanY => "pan_y",
            ContentProperty::Zoom => "zoom",
            ContentProperty::Rotation => "rotation",
            ContentProperty::Opacity => "opacity",
        }
    }

    /// Whether `value` is allowed for the property.
    pub fn accepts(self, value: f64) -> bool {
        match self {
            ContentProperty::PanX | ContentProperty::PanY => value.is_finite() && value.abs() <= MAX_LAYER_OFFSET,
            ContentProperty::Zoom => SCALE_RANGE.contains(&value),
            ContentProperty::Rotation => value.is_finite() && value.abs() <= MAX_ROTATION,
            ContentProperty::Opacity => (0.0..=1.0).contains(&value),
        }
    }
}

/// The part of the source a clip shows, in the 0..1 space of the source, before it is fitted.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentCrop {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Default for ContentCrop {
    fn default() -> Self {
        ContentCrop { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 }
    }
}

impl ContentCrop {
    /// The smallest side of a crop.
    pub const MIN_SIZE: f64 = 0.001;

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Why the crop cannot be used, if it cannot.
    pub fn problem(&self) -> Option<&'static str> {
        let sides = [self.left, self.top, self.right, self.bottom];
        if sides.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) {
            Some("each side must be within 0..1 of the source")
        } else if self.right - self.left < Self::MIN_SIZE || self.bottom - self.top < Self::MIN_SIZE {
            Some("right must be past left and bottom past top")
        } else {
            None
        }
    }
}

/// How a clip fills the frame of its layer: the part of the source (`crop`), how it is fitted
/// (`fit`), then its own zoom, pan and turn inside the frame, and its opacity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipContent {
    #[serde(default)]
    pub fit: ContentFit,
    /// The centre of the content in the 0..1 space of the frame.
    #[serde(default = "centre", skip_serializing_if = "is_centre")]
    pub pan: [f64; 2],
    /// Times the size `fit` gives.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub zoom: f64,
    /// Turn of the content inside the frame, clockwise degrees.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rotation: f64,
    #[serde(default, skip_serializing_if = "ContentCrop::is_default")]
    pub crop: ContentCrop,
    /// Opacity of the clip.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub opacity: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyframes: BTreeMap<ContentProperty, Vec<Keyframe>>,
}

impl Default for ClipContent {
    fn default() -> Self {
        ClipContent { fit: ContentFit::Cover, pan: [0.5, 0.5], zoom: 1.0, rotation: 0.0, crop: ContentCrop::default(), opacity: 1.0, keyframes: BTreeMap::new() }
    }
}

impl ClipContent {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn one() -> f64 {
    1.0
}

fn is_one(value: &f64) -> bool {
    *value == 1.0
}

fn half() -> f64 {
    0.5
}

fn is_half(value: &f64) -> bool {
    *value == 0.5
}

fn centre() -> [f64; 2] {
    [0.5, 0.5]
}

fn is_centre(value: &[f64; 2]) -> bool {
    *value == [0.5, 0.5]
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

fn is_zero_pair(value: &[f64; 2]) -> bool {
    *value == [0.0, 0.0]
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// A problem of a [`LayerProject`], found by [`validate_layers`]. Each names where it is.
#[derive(Debug, Clone, PartialEq)]
pub enum LayerError {
    /// Two layers share `id`, or a layer has id 0.
    BadId { id: LayerId, problem: &'static str },
    /// A field of layer `id` is not usable. `field` is its path in the layer, such as
    /// `motion.path.anchor_x` or `clips[0].content.zoom`.
    Layer { id: LayerId, field: String, problem: String },
    /// Track `track` of the project (`parent` `None`) or of group `parent` is not usable.
    Track { parent: Option<LayerId>, track: usize, problem: String },
    /// Groups nest deeper than [`MAX_GROUP_DEPTH`]; `path` is the ids from the outermost group to
    /// the layer too deep.
    GroupTooDeep { path: Vec<LayerId> },
    /// Sound track `track`, or its clip `clip`, is not usable.
    AudioTrack { track: usize, clip: Option<usize>, problem: String },
}

impl fmt::Display for LayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayerError::BadId { id, problem } => write!(f, "layer {id}: {problem}"),
            LayerError::Layer { id, field, problem } => write!(f, "layer {id}, {field}: {problem}"),
            LayerError::Track { parent: None, track, problem } => write!(f, "track {track}: {problem}"),
            LayerError::Track { parent: Some(parent), track, problem } => write!(f, "group {parent}, track {track}: {problem}"),
            LayerError::GroupTooDeep { path } => {
                let path: Vec<String> = path.iter().map(LayerId::to_string).collect();
                write!(f, "layer {}: groups nest more than {MAX_GROUP_DEPTH} deep", path.join(" > "))
            }
            LayerError::AudioTrack { track, clip: None, problem } => write!(f, "audio track {track}: {problem}"),
            LayerError::AudioTrack { track, clip: Some(clip), problem } => write!(f, "audio track {track}, clip {clip}: {problem}"),
        }
    }
}

/// Checks the structure of `project`: ids, layer times, frames, motion and content, group depth,
/// transitions and sound tracks. The checks of the clips themselves (sources, effects, text...)
/// stay with [`crate::validate::validate`] on the flat model in phase 1.
pub fn validate_layers(project: &LayerProject) -> Vec<LayerError> {
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    let mut path = Vec::new();
    validate_tracks(&project.tracks, None, None, &mut path, &mut ids, &mut errors);
    for (t, track) in project.audio_tracks.iter().enumerate() {
        let problem = |clip: Option<usize>, problem: String| LayerError::AudioTrack { track: t, clip, problem };
        for (c, clip) in track.clips.iter().enumerate() {
            if clip.is_text() || clip.is_censor() || clip.is_adjustment() || clip.is_image() || crate::project::is_sticker_source(&clip.source) {
                errors.push(problem(Some(c), "a sound track takes media with sound, not text, censor, adjustment, image or sticker clips".to_owned()));
            }
            if clip.duration <= Time::ZERO || clip.start < Time::ZERO || clip.end().is_none() {
                errors.push(problem(Some(c), "the clip must start at 0 or later and last more than 0".to_owned()));
            }
            if let Some(field) = flat_field(clip) {
                errors.push(problem(Some(c), format!("`{field}` has no meaning on a sound clip")));
            }
        }
        if let Some(problem_text) = clips_overlap(track.clips.iter()) {
            errors.push(problem(None, problem_text));
        }
        for transition in &track.transitions {
            if transition.after_clip + 1 >= track.clips.len() {
                errors.push(problem(None, format!("a transition after clip {} has no clip after it", transition.after_clip)));
            }
        }
    }
    errors
}

/// The first field of the flat model that `clip` still uses, which a clip of the layer model must
/// leave empty (the layer or the content holds it now).
fn flat_field(clip: &Clip) -> Option<&'static str> {
    if clip.placement.is_some() {
        Some("placement")
    } else if clip.crop.is_some() {
        Some("crop")
    } else if !clip.motion.is_default() {
        Some("motion")
    } else if clip.follow.is_some() {
        Some("follow")
    } else if clip.lock.is_some() {
        Some("lock")
    } else {
        None
    }
}

/// Why `clips` (in their order) are not sorted apart, if they are not.
fn clips_overlap<'a>(clips: impl Iterator<Item = &'a Clip>) -> Option<String> {
    let mut end = Time::ZERO;
    for (c, clip) in clips.enumerate() {
        if c > 0 && clip.start < end {
            return Some(format!("clip {c} starts before the clip before it ends"));
        }
        end = clip.end().unwrap_or(Time::MAX);
    }
    None
}

/// `within` is the duration of the parent group: its layers lie inside it (`None` for the project).
fn validate_tracks(tracks: &[Track], parent: Option<LayerId>, within: Option<Time>, path: &mut Vec<LayerId>, ids: &mut HashSet<LayerId>, errors: &mut Vec<LayerError>) {
    for (t, track) in tracks.iter().enumerate() {
        let mut end = Time::ZERO;
        for (l, layer) in track.layers.iter().enumerate() {
            if l > 0 && layer.start < end {
                errors.push(LayerError::Track { parent, track: t, problem: format!("layer {} starts before layer {} ends", layer.id, track.layers[l - 1].id) });
            }
            if let Some(within) = within {
                if layer.start < Time::ZERO || layer.end().is_none_or(|end| end > within) {
                    errors.push(LayerError::Track { parent, track: t, problem: format!("layer {} must lie inside its group (its start counts from the start of the group)", layer.id) });
                }
            }
            end = layer.end().unwrap_or(Time::MAX);
            validate_layer(layer, path, ids, errors);
        }
        for transition in &track.transitions {
            let at = track.layers.iter().position(|layer| layer.id == transition.after_layer);
            let problem = match at {
                None => Some(format!("a transition names layer {}, which is not on the track", transition.after_layer)),
                Some(i) if i + 1 >= track.layers.len() => Some(format!("a transition after layer {} has no layer after it", transition.after_layer)),
                Some(i) if changes_below(&track.layers[i]) || changes_below(&track.layers[i + 1]) => Some(format!("the transition after layer {} joins a censor or adjustment layer, which takes no transition", transition.after_layer)),
                Some(i) if track.layers[i].end() != Some(track.layers[i + 1].start) => Some(format!("the layers around the transition after layer {} do not touch", transition.after_layer)),
                Some(_) if transition.duration <= Time::ZERO => Some(format!("the transition after layer {} must last more than 0", transition.after_layer)),
                Some(_) if transition.package.trim().is_empty() => Some(format!("the transition after layer {} names no package", transition.after_layer)),
                Some(_) => None,
            };
            if let Some(problem) = problem {
                errors.push(LayerError::Track { parent, track: t, problem });
            }
        }
        if track.name.as_deref().is_some_and(|name| name.trim().is_empty()) {
            errors.push(LayerError::Track { parent, track: t, problem: "the name must not be blank".to_owned() });
        }
    }
}

fn validate_layer(layer: &Layer, path: &mut Vec<LayerId>, ids: &mut HashSet<LayerId>, errors: &mut Vec<LayerError>) {
    let id = layer.id;
    if id.0 == 0 {
        errors.push(LayerError::BadId { id, problem: "a layer id must not be 0" });
    } else if !ids.insert(id) {
        errors.push(LayerError::BadId { id, problem: "two layers have this id" });
    }
    if layer.start < Time::ZERO {
        push_layer_error(errors, id, "start", "must be 0 or later");
    }
    if layer.duration <= Time::ZERO || layer.end().is_none() {
        push_layer_error(errors, id, "duration", "must be more than 0, and the end must not overflow");
    }
    if layer.name.as_deref().is_some_and(|name| name.trim().is_empty()) {
        push_layer_error(errors, id, "name", "must not be blank");
    }

    // The frame.
    let frame = &layer.frame;
    if !frame.width.is_finite() || !(MIN_FRAME_WIDTH..=MAX_FRAME_WIDTH).contains(&frame.width) {
        push_layer_error(errors, id, "frame.width", "must be a part of the parent frame width within its limits");
    }
    if frame.aspect.is_some_and(|aspect| !FRAME_ASPECT_RANGE.contains(&aspect)) {
        push_layer_error(errors, id, "frame.aspect", "must be a width over height within 0.01..100");
    }
    if frame.auto_size && !crate::layer_render::kind_takes_auto_size(layer.kind) {
        push_layer_error(errors, id, "frame.auto_size", "only a text, subtitle, video or sticker layer has its frame pushed out by its content");
    } else if frame.auto_size && !crate::layer_render::takes_auto_size(layer) {
        push_layer_error(errors, id, "frame.auto_size", "the frame of a censor or adjustment layer is the region it acts on, so its content cannot push it out");
    }
    if !(0.0..=MAX_FRAME_PADDING).contains(&frame.padding) {
        push_layer_error(errors, id, "frame.padding", "must be within 0..1 of the parent frame width");
    }
    if !frame.clip_content {
        push_layer_error(errors, id, "frame.clip_content", "a frame always cuts what falls outside it in this version");
    }

    // The motion.
    let motion = &layer.motion;
    for (field, value) in [("motion.x", motion.x), ("motion.y", motion.y)] {
        if !LayerProperty::X.accepts(value) {
            push_layer_error(errors, id, field, "must be a finite position near the parent frame");
        }
    }
    if !LayerProperty::Scale.accepts(motion.scale) {
        push_layer_error(errors, id, "motion.scale", "must be within 0.001..1000");
    }
    if !LayerProperty::Rotation.accepts(motion.rotation) {
        push_layer_error(errors, id, "motion.rotation", "must be a finite angle within its limits");
    }
    for (field, value) in [("motion.skew_x", motion.skew_x), ("motion.skew_y", motion.skew_y)] {
        if !LayerProperty::SkewX.accepts(value) {
            push_layer_error(errors, id, field, "must be within -89..89 degrees");
        }
    }
    if motion.anchor.iter().any(|v| !v.is_finite() || v.abs() > MAX_LAYER_OFFSET) {
        push_layer_error(errors, id, "motion.anchor", "must be a finite point near the frame");
    }
    if !LayerProperty::Opacity.accepts(motion.opacity) {
        push_layer_error(errors, id, "motion.opacity", "must be within 0..1");
    }
    for (property, keys) in &motion.keyframes {
        if let Some(reason) = keyframes_problem(keys, |value| property.accepts(value)) {
            errors.push(LayerError::Layer { id, field: format!("motion.keyframes.{}", property.name()), problem: reason.to_owned() });
        }
    }
    if let Some(path_curve) = &motion.path {
        for (field, problem) in path_curve.problems() {
            errors.push(LayerError::Layer { id, field: format!("motion.path.{}", field.name()), problem });
        }
    }
    if motion.follow.is_some() && motion.lock.is_some() {
        errors.push(LayerError::Layer { id, field: "motion.lock".to_owned(), problem: "a layer cannot both follow and lock".to_owned() });
    }
    let links = [("motion.follow.link", motion.follow.map(|follow| follow.link)), ("motion.lock.link", motion.lock.as_ref().map(|lock| lock.link))];
    for (field, link) in links {
        if let Some(problem) = link.and_then(|link| link.problem()) {
            errors.push(LayerError::Layer { id, field: field.to_owned(), problem });
        }
    }
    for (e, effect) in layer.effects.iter().enumerate() {
        if effect.package.trim().is_empty() {
            errors.push(LayerError::Layer { id, field: format!("effects[{e}].package"), problem: "names no package".to_owned() });
        }
        for (name, keys) in &effect.keyframes {
            if let Some(reason) = keyframes_problem(keys, f64::is_finite) {
                errors.push(LayerError::Layer { id, field: format!("effects[{e}].keyframes.{name}"), problem: reason.to_owned() });
            }
        }
    }

    // What the layer holds.
    if layer.subtitle.is_some() != (layer.kind == LayerKind::Subtitle) {
        errors.push(LayerError::Layer { id, field: "subtitle".to_owned(), problem: "present exactly on a layer of kind subtitle".to_owned() });
    }
    if layer.collapsed && !layer.is_group() {
        errors.push(LayerError::Layer { id, field: "collapsed".to_owned(), problem: "only a group folds".to_owned() });
    }
    if layer.is_group() {
        if !layer.clips.is_empty() || !layer.transitions.is_empty() {
            errors.push(LayerError::Layer { id, field: "clips".to_owned(), problem: "a group holds tracks, not clips".to_owned() });
        }
        path.push(id);
        if path.len() > MAX_GROUP_DEPTH {
            errors.push(LayerError::GroupTooDeep { path: path.clone() });
        } else {
            validate_tracks(&layer.tracks, Some(id), Some(layer.duration), path, ids, errors);
        }
        path.pop();
        return;
    }
    if !layer.tracks.is_empty() {
        errors.push(LayerError::Layer { id, field: "tracks".to_owned(), problem: "only a group holds tracks".to_owned() });
    }
    for (c, held) in layer.clips.iter().enumerate() {
        let clip = &held.clip;
        let field = |name: &str| format!("clips[{c}].{name}");
        if let Some(name) = flat_field(clip) {
            errors.push(LayerError::Layer { id, field: field(name), problem: "belongs to the layer or to the content of the clip in a version 2 project".to_owned() });
        }
        if clip.start < Time::ZERO || clip.duration <= Time::ZERO || clip.end().is_none_or(|end| end > layer.duration) {
            errors.push(LayerError::Layer { id, field: field("start"), problem: "the clip must lie inside the layer (its start counts from the start of the layer) and last more than 0".to_owned() });
        }
        if clip.slot.is_some() {
            errors.push(LayerError::Layer { id, field: field("slot"), problem: "a picture slot is on the layer, not on its clip".to_owned() });
        }
        if let Some(problem) = content_problem(&held.content) {
            errors.push(LayerError::Layer { id, field: field(problem.0), problem: problem.1 });
        }
    }
    if let Some(problem) = clips_overlap(layer.clips.iter().map(|held| &held.clip)) {
        push_layer_error(errors, id, "clips", &problem);
    }
    if !layer.transitions.is_empty() && changes_below(layer) {
        push_layer_error(errors, id, "transitions", "a layer of censor or adjustment clips takes no transition");
    }
    for transition in &layer.transitions {
        if transition.after_clip + 1 >= layer.clips.len() {
            errors.push(LayerError::Layer { id, field: "transitions".to_owned(), problem: format!("a transition after clip {} has no clip after it", transition.after_clip) });
        } else if layer.clips[transition.after_clip].clip.end() != Some(layer.clips[transition.after_clip + 1].clip.start) {
            errors.push(LayerError::Layer { id, field: "transitions".to_owned(), problem: format!("the clips around the transition after clip {} do not touch", transition.after_clip) });
        }
    }
}

/// Whether `layer` holds a censor or an adjustment clip: it changes what is below it rather than
/// showing a picture, so no transition goes into or out of it (tạm, chờ user duyệt).
fn changes_below(layer: &Layer) -> bool {
    layer.clips.iter().any(|held| held.clip.is_censor() || held.clip.is_adjustment())
}

fn push_layer_error(errors: &mut Vec<LayerError>, id: LayerId, field: &str, problem: &str) {
    errors.push(LayerError::Layer { id, field: field.to_owned(), problem: problem.to_owned() });
}

/// The first problem of `content`: the field (under the clip) and why.
fn content_problem(content: &ClipContent) -> Option<(&'static str, String)> {
    if content.pan.iter().any(|v| !ContentProperty::PanX.accepts(*v)) {
        return Some(("content.pan", "must be a finite point near the frame".to_owned()));
    }
    if !ContentProperty::Zoom.accepts(content.zoom) {
        return Some(("content.zoom", "must be within 0.001..1000".to_owned()));
    }
    if !ContentProperty::Rotation.accepts(content.rotation) {
        return Some(("content.rotation", "must be a finite angle within its limits".to_owned()));
    }
    if !ContentProperty::Opacity.accepts(content.opacity) {
        return Some(("content.opacity", "must be within 0..1".to_owned()));
    }
    if let Some(problem) = content.crop.problem() {
        return Some(("content.crop", problem.to_owned()));
    }
    for (property, keys) in &content.keyframes {
        if let Some(reason) = keyframes_problem(keys, |value| property.accepts(value)) {
            return Some(("content.keyframes", format!("{}: {reason}", property.name())));
        }
    }
    None
}

impl LayerProject {
    /// Calls `visit` on every clip of the project: the clips of every layer at any depth, then
    /// those of the sound tracks.
    pub fn for_each_clip_mut(&mut self, mut visit: impl FnMut(&mut Clip)) {
        fn walk(tracks: &mut [Track], visit: &mut dyn FnMut(&mut Clip)) {
            for layer in tracks.iter_mut().flat_map(|track| &mut track.layers) {
                for held in &mut layer.clips {
                    visit(&mut held.clip);
                }
                walk(&mut layer.tracks, visit);
            }
        }
        walk(&mut self.tracks, &mut visit);
        for clip in self.audio_tracks.iter_mut().flat_map(|track| &mut track.clips) {
            visit(clip);
        }
    }

    /// A project of `output` with `picture_tracks` empty picture tracks and nothing else.
    pub fn empty(output: crate::Output, picture_tracks: usize) -> LayerProject {
        LayerProject { version: SUPPORTED_VERSION, output, tracks: (0..picture_tracks).map(|_| Track::default()).collect(), audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() }
    }

    /// A project of `output` that shows `clip` (of the flat model, on a video row) as the one layer
    /// of its one track: the projects the editor makes in memory (a preview, a proxy).
    pub fn of_clip(output: crate::Output, clip: Clip) -> Result<LayerProject, crate::layer_edit::EditError> {
        crate::layer_edit::add_flat_clip(&LayerProject::empty(output, 1), None, 0, clip, TrackKind::Video, None).map(|(project, _)| project)
    }

    /// Reads a project file. Refuses a file of another version than [`SUPPORTED_VERSION`] (version
    /// 1, the track/clip format, has no conversion) and a project [`validate_layers`] finds
    /// problems in.
    pub fn from_json(text: &str) -> Result<LayerProject, LoadError> {
        /// Only the version, read first, so a file of another version is refused as such and not
        /// as a field that does not parse.
        #[derive(Deserialize)]
        struct Versioned {
            version: u32,
        }
        let versioned: Versioned = serde_json::from_str(text).map_err(LoadError::Json)?;
        if versioned.version != SUPPORTED_VERSION {
            return Err(LoadError::UnsupportedVersion(versioned.version));
        }
        let project: LayerProject = serde_json::from_str(text).map_err(LoadError::Json)?;
        let errors = validate_layers(&project);
        if !errors.is_empty() {
            return Err(LoadError::Layers(errors));
        }
        Ok(project)
    }

    /// The project as file text.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a layer project always serializes")
    }

    /// The largest layer id in the project, 0 when it has no layer.
    pub fn max_layer_id(&self) -> u64 {
        fn max_in(tracks: &[Track]) -> u64 {
            tracks.iter().flat_map(|track| &track.layers).map(|layer| layer.id.0.max(max_in(&layer.tracks))).max().unwrap_or(0)
        }
        max_in(&self.tracks)
    }

    /// The layer project of the flat model `project` (temporary, layer model phases 1-2): each
    /// picture track becomes a track whose layers each wrap one clip (a subtitle track one layer
    /// holding every cue), audio tracks become sound tracks after them. Layer ids are given from 1
    /// in order, so they are not kept between two conversions. The tracks up to the highest one
    /// with a censor or adjustment clip go into one group of the output frame, so those clips
    /// still change every track below them.
    ///
    /// A clip's place becomes its layer: `placement` the frame width and the centre (the centre y
    /// is taken as if the source had the shape of the output, provisional), rotation, keyframes of
    /// x, y, width and rotation, motion path, follow and lock move to the layer motion; opacity
    /// and crop to the content, which shows the whole source inside the frame (`contain`). A
    /// follow whose reference clip is not on a picture track is an error, not dropped.
    pub fn from_flat(project: &Project) -> Result<LayerProject, LayerError> {
        let mut next_id = 1u64;
        // The layer id of each flat (track, clip), for the follows.
        let mut ids: HashMap<(usize, usize), (LayerId, usize)> = HashMap::new();
        for (t, track) in project.tracks.iter().enumerate().filter(|(_, track)| track.kind != TrackKind::Audio) {
            if track.subtitle.is_some() {
                let id = LayerId(next_id);
                next_id += 1;
                for c in 0..track.clips.len() {
                    ids.insert((t, c), (id, c));
                }
            } else {
                for c in 0..track.clips.len() {
                    ids.insert((t, c), (LayerId(next_id), 0));
                    next_id += 1;
                }
            }
        }
        let mut tracks = Vec::new();
        let mut audio_tracks = Vec::new();
        for (t, track) in project.tracks.iter().enumerate() {
            if track.kind == TrackKind::Audio {
                audio_tracks.push(AudioTrack { clips: track.clips.clone(), transitions: track.transitions.clone(), locked: track.locked, muted: track.hidden, name: None, view_hint: ViewHint { position: Some(t), ..ViewHint::default() } });
                continue;
            }
            let mut layers = Vec::new();
            let mut transitions = Vec::new();
            if let Some(subtitle) = &track.subtitle {
                let start = track.clips.iter().map(|clip| clip.start).min().unwrap_or(Time::ZERO);
                let end = track.clips.iter().filter_map(Clip::end).max().unwrap_or(start);
                let mut layer = Layer::new(ids.get(&(t, 0)).map_or(LayerId(next_id), |id| id.0), LayerKind::Subtitle, start, end.saturating_sub(start).max(Time::from_ticks(1)));
                layer.subtitle = Some(subtitle.clone());
                // The largest sentence pushes the frame out (user chốt 2026-12-19).
                layer.frame.auto_size = true;
                layer.clips = track.clips.iter().map(|clip| LayerClip::new(Clip { start: clip.start.saturating_sub(start), ..clip.clone() })).collect();
                layer.transitions = track.transitions.clone();
                if layer.clips.is_empty() {
                    next_id += 1;
                } else {
                    layers.push(layer);
                }
            } else {
                for (c, clip) in track.clips.iter().enumerate() {
                    let id = ids[&(t, c)].0;
                    let kind = match track.kind {
                        _ if clip.is_censor() || clip.is_adjustment() => LayerKind::Sticker,
                        TrackKind::Sticker => LayerKind::Sticker,
                        TrackKind::Text => LayerKind::Text,
                        TrackKind::Video | TrackKind::Audio => LayerKind::Video,
                    };
                    layers.push(layer_of_flat_clip(id, kind, clip, |r: &Follow| ids.get(&(r.ref_track, r.ref_clip)).copied())?);
                }
                transitions = track.transitions.iter().filter_map(|tr| ids.get(&(t, tr.after_clip)).map(|id| LayerTransition { after_layer: id.0, package: tr.package.clone(), duration: tr.duration, params: tr.params.clone() })).collect();
            }
            tracks.push(Track { layers, transitions, locked: track.locked, hidden: track.hidden, name: None, view_hint: ViewHint { position: Some(t), kind: Some(track.kind), subtitle: track.subtitle.clone() } });
        }
        // A censor or adjustment clip of the flat model changes every track below it; in the layer
        // model it changes only what is below it in its group. The tracks up to the highest one
        // holding such a clip go into one group of the output frame, so the picture stays (layer
        // model phase 2, tạm, chờ user duyệt).
        let changes_below = |track: &Track| track.layers.iter().any(|layer| layer.clips.iter().any(|held| held.clip.is_censor() || held.clip.is_adjustment()));
        if let Some(top) = tracks.iter().rposition(changes_below) {
            fn max_in(tracks: &[Track]) -> u64 {
                tracks.iter().flat_map(|track| &track.layers).map(|layer| layer.id.0.max(max_in(&layer.tracks))).max().unwrap_or(0)
            }
            let id = LayerId(max_in(&tracks).max(next_id - 1) + 1);
            let inner: Vec<Track> = tracks.drain(..=top).collect();
            let end = inner.iter().flat_map(|track| &track.layers).filter_map(Layer::end).max().unwrap_or(Time::ZERO).max(Time::from_ticks(1));
            let mut group = Layer::new(id, LayerKind::Group, Time::ZERO, end);
            group.tracks = inner;
            tracks.insert(0, Track { layers: vec![group], transitions: Vec::new(), locked: false, hidden: false, name: None, view_hint: ViewHint { position: Some(usize::MAX), ..ViewHint::default() } });
        }
        Ok(LayerProject {
            version: SUPPORTED_VERSION,
            output: project.output.clone(),
            tracks,
            audio_tracks,
            markers: project.markers.clone(),
            beats: project.beats.clone(),
            motion_tracks: project.motion_tracks.clone(),
            template: project.template.clone(),
            pack_versions: BTreeMap::new(),
        })
    }

    /// The flat view of the project (temporary, until layer model phases 4-6 move the editor onto
    /// the layer model): what the timeline, the inspector, the flat edits and the sound mix still
    /// read. Each layer's clips go on a track of the kind of its layers, moved by the start of the
    /// layer (and of the groups around it); the tracks inside a group come right after the track
    /// of the group, hidden or locked when a track around them is (a hidden group track mutes the
    /// video clips inside, user chá»‘t 2026-12-13); the sound tracks come after the picture tracks.
    ///
    /// Nothing is refused: what the flat model cannot show (a group itself, layer effects and
    /// opacity, skew, a moved anchor, the frame equations of a path, `auto_size`, a frame aspect,
    /// content zoom, pan, turn) is left out of the view. The picture is not drawn from this view
    /// but from the layer project itself ([`crate::layer_render`]); a flat project read from a file
    /// keeps the layer project it came from ([`Project::layer_project`]), which is the one boundary.
    pub fn to_flat(&self) -> Project {
        self.flat_view().0
    }

    /// [`Self::to_flat`] and where the clips of each layer that is not a group landed: the flat
    /// track and the index of its first clip there.
    pub fn flat_view(&self) -> (Project, HashMap<LayerId, (usize, usize)>) {
        let mut placed: HashMap<LayerId, (usize, usize)> = HashMap::new();
        let mut tracks = Vec::new();
        // The follows, set once every layer has its place: (flat track, flat clip, follow).
        let mut follows: Vec<(usize, usize, LayerFollow)> = Vec::new();
        flatten_tracks(&self.tracks, None, Time::ZERO, false, false, &mut tracks, &mut placed, &mut follows);
        for (a, audio) in self.audio_tracks.iter().enumerate() {
            tracks.push(FlatTrack { origin: crate::project::TrackOrigin(Some(crate::project::TrackRef::Audio(a))), kind: TrackKind::Audio, clips: audio.clips.clone(), transitions: audio.transitions.clone(), locked: audio.locked, hidden: audio.muted, subtitle: None });
        }
        // The order the view last had (see [`ViewHint::position`]); a track without one follows
        // the track before it in the natural order (pictures bottom first, groups' tracks after
        // their group's track, sounds last).
        let mut keys = Vec::with_capacity(tracks.len());
        let mut last = (0usize, 0usize);
        for track in &tracks {
            let position = match track.origin.0 {
                Some(crate::project::TrackRef::Audio(a)) => self.audio_tracks[a].view_hint.position,
                Some(crate::project::TrackRef::Picture { parent, index }) => self.picture_track(parent, index).and_then(|track| track.view_hint.position),
                None => None,
            };
            last = match position {
                Some(position) => (position, 0),
                None => (last.0, last.1 + 1),
            };
            keys.push(last);
        }
        let mut order: Vec<usize> = (0..tracks.len()).collect();
        order.sort_by_key(|&i| keys[i]);
        let mut new_index = vec![0; tracks.len()];
        for (new, &old) in order.iter().enumerate() {
            new_index[old] = new;
        }
        let mut slots: Vec<Option<FlatTrack>> = tracks.into_iter().map(Some).collect();
        let mut tracks: Vec<FlatTrack> = order.iter().map(|&old| slots[old].take().expect("each track once")).collect();
        for place in placed.values_mut() {
            place.0 = new_index[place.0];
        }
        let follows: Vec<(usize, usize, LayerFollow)> = follows.into_iter().map(|(t, c, follow)| (new_index[t], c, follow)).collect();
        for (t, c, follow) in follows {
            if let Some((ref_track, first)) = placed.get(&follow.ref_layer).copied() {
                tracks[t].clips[c].follow = Some(Follow { link: follow.link, ref_track, ref_clip: first + follow.ref_clip, offset: follow.offset, follow_distance_scale: follow.follow_distance_scale, perspective: follow.perspective });
            }
        }
        let project = Project {
            version: SUPPORTED_VERSION,
            output: self.output.clone(),
            tracks,
            markers: self.markers.clone(),
            beats: self.beats.clone(),
            motion_tracks: self.motion_tracks.clone(),
            template: self.template.clone(),
            layer_origin: Default::default(),
        };
        (project, placed)
    }

    /// Picture track `index` of `parent` (the project, or a group).
    pub fn picture_track(&self, parent: Option<LayerId>, index: usize) -> Option<&Track> {
        match parent {
            None => self.tracks.get(index),
            Some(id) => {
                fn find(tracks: &[Track], id: LayerId) -> Option<&Layer> {
                    tracks.iter().flat_map(|track| &track.layers).find_map(|layer| if layer.id == id { Some(layer) } else { find(&layer.tracks, id) })
                }
                find(&self.tracks, id)?.tracks.get(index)
            }
        }
    }
}

/// Puts `layer_tracks` (whose times count from `offset`) on `tracks` for [`LayerProject::flat_view`].
fn flatten_tracks(layer_tracks: &[Track], parent: Option<LayerId>, offset: Time, hidden: bool, locked: bool, tracks: &mut Vec<FlatTrack>, placed: &mut HashMap<LayerId, (usize, usize)>, follows: &mut Vec<(usize, usize, LayerFollow)>) {
    for (track_index, track) in layer_tracks.iter().enumerate() {
        let (hidden, locked) = (hidden || track.hidden, locked || track.locked);
        let mut kind = None;
        let mut subtitle = None;
        for layer in track.layers.iter().filter(|layer| !layer.is_group()) {
            let this = match layer.kind {
                LayerKind::Video => TrackKind::Video,
                // An adjustment clip goes on a video track in the flat model.
                LayerKind::Sticker if layer.clips.iter().any(|held| held.clip.is_adjustment()) => TrackKind::Video,
                LayerKind::Sticker => TrackKind::Sticker,
                LayerKind::Text | LayerKind::Subtitle | LayerKind::Group => TrackKind::Text,
            };
            // A video track takes the others' layers in the view.
            kind = match kind {
                None => Some(this),
                Some(TrackKind::Video) => Some(TrackKind::Video),
                Some(_) if this == TrackKind::Video => Some(TrackKind::Video),
                Some(k) => Some(k),
            };
            if layer.subtitle.is_some() {
                subtitle = layer.subtitle.clone();
            }
        }
        if kind.is_none() {
            kind = track.view_hint.kind;
        }
        if subtitle.is_none() && track.layers.iter().all(|layer| layer.kind == LayerKind::Subtitle) {
            subtitle = track.view_hint.subtitle.clone();
        }
        let index = tracks.len();
        let mut clips = Vec::new();
        let mut transitions = Vec::new();
        for layer in track.layers.iter().filter(|layer| !layer.is_group()) {
            placed.insert(layer.id, (index, clips.len()));
            let base = clips.len();
            for (held_index, held) in layer.clips.iter().enumerate() {
                if let Some(follow) = layer.motion.follow {
                    follows.push((index, clips.len(), follow));
                }
                let mut clip = flat_clip_of_layer(layer, held, offset);
                clip.origin = crate::project::ClipOrigin(Some((layer.id, held_index)));
                clips.push(clip);
            }
            transitions.extend(layer.transitions.iter().map(|tr| Transition { after_clip: tr.after_clip + base, ..tr.clone() }));
        }
        for tr in &track.transitions {
            let Some(at) = track.layers.iter().position(|layer| layer.id == tr.after_layer) else { continue };
            let (layer, next) = (&track.layers[at], track.layers.get(at + 1));
            // A transition next to a group has no clip on this track to stand on.
            if layer.is_group() || next.is_none_or(Layer::is_group) || layer.clips.is_empty() {
                continue;
            }
            let (_, first) = placed[&layer.id];
            transitions.push(Transition { after_clip: first + layer.clips.len() - 1, package: tr.package.clone(), duration: tr.duration, params: tr.params.clone() });
        }
        transitions.sort_by_key(|tr| tr.after_clip);
        tracks.push(FlatTrack { origin: crate::project::TrackOrigin(Some(crate::project::TrackRef::Picture { parent, index: track_index })), kind: kind.unwrap_or_default(), clips, transitions, locked, hidden, subtitle });
        for group in track.layers.iter().filter(|layer| layer.is_group()) {
            flatten_tracks(&group.tracks, Some(group.id), offset.saturating_add(group.start), hidden, locked, tracks, placed, follows);
        }
    }
}

/// The layer wrapping one clip of the flat model (see [`LayerProject::from_flat`]). `reference`
/// gives the layer and clip index of the clip a follow names; a follow it cannot place is an error.
pub(crate) fn layer_of_flat_clip(id: LayerId, kind: LayerKind, clip: &Clip, reference: impl Fn(&Follow) -> Option<(LayerId, usize)>) -> Result<Layer, LayerError> {
    let mut layer = Layer::new(id, kind, clip.start, clip.duration);
    let mut inner = clip.clone();
    inner.start = Time::ZERO;
    layer.slot = inner.slot.take();
    let width = clip.placement.map_or(1.0, |placement| placement.width);
    layer.frame.width = width;
    if let Some(placement) = clip.placement {
        layer.motion.x = placement.x + width / 2.0;
        layer.motion.y = placement.y + width / 2.0;
    }
    let motion = std::mem::take(&mut inner.motion);
    layer.motion.rotation = motion.rotation;
    layer.motion.path = motion.path;
    // A censor region is the frame of its layer (decision 5): the shape of its box goes there.
    if let Some(censor) = &inner.censor {
        layer.frame.aspect = Some(censor.aspect);
    }
    let mut content = ClipContent { fit: ContentFit::Contain, opacity: motion.opacity, ..ClipContent::default() };
    for (property, keys) in motion.keyframes {
        let shifted = |offset: f64, factor: f64| keys.iter().map(|key| Keyframe { value: key.value * factor + offset, ..key.clone() }).collect::<Vec<_>>();
        match property {
            ClipProperty::X => {
                layer.motion.keyframes.insert(LayerProperty::X, shifted(width / 2.0, 1.0));
            }
            ClipProperty::Y => {
                layer.motion.keyframes.insert(LayerProperty::Y, shifted(width / 2.0, 1.0));
            }
            ClipProperty::Width => {
                layer.motion.keyframes.insert(LayerProperty::Scale, shifted(0.0, 1.0 / width));
            }
            ClipProperty::Rotation => {
                layer.motion.keyframes.insert(LayerProperty::Rotation, keys);
            }
            ClipProperty::Opacity => {
                content.keyframes.insert(ContentProperty::Opacity, keys);
            }
        }
    }
    if let Some(crop) = inner.crop.take() {
        content.crop = ContentCrop { left: crop.x, top: crop.y, right: crop.x + crop.width, bottom: crop.y + crop.height };
    }
    layer.motion.lock = inner.lock.take();
    if let Some(follow) = inner.follow.take() {
        let Some((ref_layer, ref_clip)) = reference(&follow) else {
            return Err(LayerError::Layer { id, field: "motion.follow".to_owned(), problem: format!("follows clip {} of track {}, which is not a clip of a picture track", follow.ref_clip, follow.ref_track) });
        };
        layer.motion.follow = Some(LayerFollow { link: follow.link, ref_layer, ref_clip, offset: follow.offset, follow_distance_scale: follow.follow_distance_scale, perspective: follow.perspective });
    }
    inner.placement = None;
    layer.clips.push(LayerClip { clip: inner, content });
    Ok(layer)
}

/// `value` without the last bits of rounding error a round trip through the layer model adds
/// (a placement x of 0.1 comes back as 0.1, not 0.09999999999999998).
fn tidy(value: f64) -> f64 {
    let rounded = (value * 1e12).round() / 1e12;
    if rounded.is_finite() && (rounded - value).abs() <= 1e-15 { rounded } else { value }
}

/// The clip of the flat view for clip `held` of `layer`, whose times count from `offset` (see
/// [`LayerProject::flat_view`]); its follow is set by the caller. What the flat model cannot show
/// is left out of the view (the picture is drawn from the layer model).
pub(crate) fn flat_clip_of_layer(layer: &Layer, held: &LayerClip, offset: Time) -> Clip {
    let (frame, motion, content) = (&layer.frame, &layer.motion, &held.content);
    let mut clip = held.clip.clone();
    clip.start = offset.saturating_add(layer.start).saturating_add(clip.start);
    if layer.kind != LayerKind::Subtitle && layer.clips.len() == 1 {
        clip.slot = clip.slot.take().or_else(|| layer.slot.clone());
    }
    let width = frame.width * motion.scale;
    // x, y are where the anchor of the frame is (user chốt 2026-12-19); the placement of the flat
    // model is the top left corner of the unturned frame.
    let [ax, ay] = motion.anchor;
    let moved = motion.x != 0.5 || motion.y != 0.5 || motion.anchor != [0.5, 0.5] || width != 1.0 || motion.keyframes.contains_key(&LayerProperty::X) || motion.keyframes.contains_key(&LayerProperty::Y) || motion.keyframes.contains_key(&LayerProperty::Scale);
    clip.placement = moved.then(|| ClipPlacement { x: tidy(motion.x - width * ax), y: tidy(motion.y - width * ay), width: tidy(width) });
    let path = motion.path.as_ref().map(|path| {
        let mut path = path.fresh();
        (path.anchor_x, path.anchor_y, path.scale_x, path.scale_y, path.skew_x, path.skew_y) = (None, None, None, None, None, None);
        path
    });
    let mut flat = ClipMotion { opacity: content.opacity, rotation: motion.rotation, keyframes: BTreeMap::new(), path };
    for (property, keys) in &motion.keyframes {
        let shifted = |offset: f64, factor: f64| keys.iter().map(|key| Keyframe { value: tidy(key.value * factor + offset), ..key.clone() }).collect::<Vec<_>>();
        let (property, keys) = match property {
            LayerProperty::X => (ClipProperty::X, shifted(-width * ax, 1.0)),
            LayerProperty::Y => (ClipProperty::Y, shifted(-width * ay, 1.0)),
            LayerProperty::Scale => (ClipProperty::Width, shifted(0.0, frame.width)),
            LayerProperty::Rotation => (ClipProperty::Rotation, keys.clone()),
            LayerProperty::SkewX | LayerProperty::SkewY | LayerProperty::Opacity => continue,
        };
        flat.keyframes.insert(property, keys);
    }
    if let Some(keys) = content.keyframes.get(&ContentProperty::Opacity) {
        flat.keyframes.insert(ClipProperty::Opacity, keys.clone());
    }
    clip.motion = flat;
    if !content.crop.is_default() {
        let crop = content.crop;
        clip.crop = Some(ClipCrop { x: crop.left, y: crop.top, width: crop.right - crop.left, height: crop.bottom - crop.top });
    }
    clip.lock = motion.lock;
    if let (Some(censor), Some(aspect)) = (clip.censor.as_mut(), frame.aspect) {
        censor.aspect = aspect;
    }
    clip
}
