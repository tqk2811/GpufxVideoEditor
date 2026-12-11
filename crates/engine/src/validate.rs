//! Project validation. Every error names its location (track, clip, transition, effect index).

use crate::keyframe::{keyframes_problem, ClipProperty, MAX_ROTATION};
use crate::frame_rate::FrameRate;
use crate::project::{speed_in_range, Clip, Project, MAX_COMPOUND_DEPTH, TextContent, TextOutline, TextPaint, MAX_GRADIENT_STOPS, MAX_TEXT_OUTLINES, MAX_TEXT_OUTLINE_WIDTH, MAX_TEXT_SHADOWS, MAX_TEXT_SHADOW_BLUR, MAX_TEXT_SHADOW_DISTANCE, TEXT_TEXTURE_SCALE_RANGE, MAX_TEXTURE_CELLS, GLOW_FALLOFF_RANGE, MAX_BLOOM_DIR, MAX_GLOW_INTENSITY, MAX_GLOW_RADIUS, MAX_LETTER_SPACING, TEXT_SOURCE, TEXT_WEIGHT_RANGE, MAX_SPEED, MIN_SPEED, MAX_PITCH_SEMITONES, MAX_MATTE_PIXELS, MAX_MATTE_TEMPORAL, MAX_BEATS, MAX_MARKER_LABEL, MAX_TEMPO, ClipBeats, is_image_source, CENSOR_SOURCE, EffectRegion};
use crate::clip_animation::{find_preset, is_pack_preset, preset_is_per_unit, AnimationGroup, ANIMATION_PRESETS};
use crate::time::Time;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// A style value of a text that is not a number or outside what it may be.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyleProblem {
    pub field: String,
    pub value: f32,
    /// What the value may be, such as `from 100 to 900`.
    pub allowed: String,
}

/// The checks of a text's `weight`, `letter_spacing` and glow that validation makes, for a reader
/// of styles (such as a text style pack) to make the same ones.
pub fn text_style_problems(text: &TextContent) -> Vec<TextStyleProblem> {
    let mut problems = Vec::new();
    let mut style = |field: &str, value: f32, ok: bool, allowed: String| {
        if !ok {
            problems.push(TextStyleProblem { field: field.to_owned(), value, allowed });
        }
    };
    layer_problems(text, &mut style);
    style("weight", text.weight as f32, TEXT_WEIGHT_RANGE.contains(&text.weight), format!("from {} to {}", TEXT_WEIGHT_RANGE.start(), TEXT_WEIGHT_RANGE.end()));
    style("letter_spacing", text.letter_spacing, text.letter_spacing.is_finite() && text.letter_spacing.abs() <= MAX_LETTER_SPACING, format!("from -{MAX_LETTER_SPACING} to {MAX_LETTER_SPACING}"));
    if let Some(glow) = &text.glow {
        style("glow.radius", glow.radius, glow.radius.is_finite() && (0.0..=MAX_GLOW_RADIUS).contains(&glow.radius), format!("from 0 to {MAX_GLOW_RADIUS}"));
        style("glow.intensity", glow.intensity, glow.intensity.is_finite() && (0.0..=MAX_GLOW_INTENSITY).contains(&glow.intensity), format!("from 0 to {MAX_GLOW_INTENSITY}"));
        style("glow.falloff", glow.falloff, glow.falloff.is_finite() && GLOW_FALLOFF_RANGE.contains(&glow.falloff), format!("from {} to {}", GLOW_FALLOFF_RANGE.start(), GLOW_FALLOFF_RANGE.end()));
    }
    if let Some(bloom) = &text.bloom {
        style("bloom.strength", bloom.strength, bloom.strength.is_finite() && (0.0..=1.0).contains(&bloom.strength), "from 0 to 1".to_owned());
        style("bloom.range", bloom.range, bloom.range.is_finite() && (0.0..=1.0).contains(&bloom.range), "from 0 to 1".to_owned());
        for (field, value) in [("bloom.dir_x", bloom.dir_x), ("bloom.dir_y", bloom.dir_y)] {
            style(field, value, value.is_finite() && value.abs() <= MAX_BLOOM_DIR, format!("from -{MAX_BLOOM_DIR} to {MAX_BLOOM_DIR}"));
        }
    }
    problems
}

/// The checks of the fill, outlines, shadows and inner shadows of `text`: how many there are, and
/// each width, distance, blur, gradient and texture value.
fn layer_problems(text: &TextContent, style: &mut dyn FnMut(&str, f32, bool, String)) {
    fn range(style: &mut dyn FnMut(&str, f32, bool, String), field: &str, value: f32, max: f32) {
        style(field, value, value.is_finite() && (0.0..=max).contains(&value), format!("from 0 to {max}"));
    }
    fn finite(style: &mut dyn FnMut(&str, f32, bool, String), field: &str, value: f32) {
        style(field, value, value.is_finite(), "a number".to_owned());
    }
    fn paint(style: &mut dyn FnMut(&str, f32, bool, String), field: &str, layer: &TextPaint) {
        match layer {
            TextPaint::Solid { .. } => {}
            TextPaint::Gradient { stops, angle, .. } => {
                let count = stops.len();
                style(&format!("{field}.stops"), count as f32, (2..=MAX_GRADIENT_STOPS).contains(&count), format!("from 2 to {MAX_GRADIENT_STOPS} stops"));
                let mut last = 0.0f32;
                for (i, stop) in stops.iter().enumerate() {
                    let ok = stop.position.is_finite() && (last..=1.0).contains(&stop.position);
                    style(&format!("{field}.stops[{i}].position"), stop.position, ok, format!("from {last} to 1, not below the stop before"));
                    if ok {
                        last = stop.position;
                    }
                }
                finite(style, &format!("{field}.angle"), *angle);
            }
            TextPaint::Texture(texture) => {
                let scale = texture.scale;
                style(&format!("{field}.scale"), scale, scale.is_finite() && TEXT_TEXTURE_SCALE_RANGE.contains(&scale), format!("from {} to {}", TEXT_TEXTURE_SCALE_RANGE.start(), TEXT_TEXTURE_SCALE_RANGE.end()));
                finite(style, &format!("{field}.angle"), texture.angle);
                range(style, &format!("{field}.opacity"), texture.opacity, 1.0);
                range(style, &format!("{field}.mix"), texture.mix, 1.0);
                let cells = texture.cells;
                style(&format!("{field}.cells"), cells as f32, (1..=MAX_TEXTURE_CELLS).contains(&cells), format!("from 1 to {MAX_TEXTURE_CELLS}"));
                if let Some(base) = texture.base.as_deref() {
                    let nested = matches!(base, TextPaint::Texture(_));
                    style(&format!("{field}.base"), 0.0, !nested, "a solid colour or a gradient, not a texture".to_owned());
                    if !nested {
                        paint(style, &format!("{field}.base"), base);
                    }
                }

            }
        }
    }
    fn outlines(style: &mut dyn FnMut(&str, f32, bool, String), field: &str, outlines: &[TextOutline]) {
        style(field, outlines.len() as f32, outlines.len() <= MAX_TEXT_OUTLINES, format!("at most {MAX_TEXT_OUTLINES} outlines"));
        for (i, outline) in outlines.iter().enumerate() {
            range(style, &format!("{field}[{i}].width"), outline.width, MAX_TEXT_OUTLINE_WIDTH);
            paint(style, &format!("{field}[{i}].paint"), &outline.paint);
        }
    }
    paint(style, "fill", &text.fill);
    outlines(style, "outlines", &text.outlines);
    style("shadows", text.shadows.len() as f32, text.shadows.len() <= MAX_TEXT_SHADOWS, format!("at most {MAX_TEXT_SHADOWS} shadows"));
    for (i, shadow) in text.shadows.iter().enumerate() {
        range(style, &format!("shadows[{i}].distance"), shadow.distance, MAX_TEXT_SHADOW_DISTANCE);
        finite(style, &format!("shadows[{i}].angle"), shadow.angle);
        range(style, &format!("shadows[{i}].blur"), shadow.blur, MAX_TEXT_SHADOW_BLUR);
        range(style, &format!("shadows[{i}].spread"), shadow.spread, MAX_TEXT_OUTLINE_WIDTH);
        paint(style, &format!("shadows[{i}].paint"), &shadow.paint);
        outlines(style, &format!("shadows[{i}].outlines"), &shadow.outlines);
    }
    style("inner_shadows", text.inner_shadows.len() as f32, text.inner_shadows.len() <= MAX_TEXT_SHADOWS, format!("at most {MAX_TEXT_SHADOWS} inner shadows"));
    for (i, shadow) in text.inner_shadows.iter().enumerate() {
        range(style, &format!("inner_shadows[{i}].distance"), shadow.distance, MAX_TEXT_SHADOW_DISTANCE);
        finite(style, &format!("inner_shadows[{i}].angle"), shadow.angle);
        range(style, &format!("inner_shadows[{i}].blur"), shadow.blur, MAX_TEXT_SHADOW_BLUR);
        paint(style, &format!("inner_shadows[{i}].paint"), &shadow.paint);
    }
}

/// Answers the questions validation cannot decide from the project text alone.
/// Tests pass an in-memory implementation, so no real files or packages are needed.
pub trait Resolver {
    /// Whether the source media file exists.
    fn source_exists(&self, source: &str) -> bool;
    /// Why a source that may not exist cannot be used, when more can be said than that it is
    /// missing, such as the pack that must be installed. The default says nothing.
    fn source_problem(&self, _source: &str) -> Option<String> {
        None
    }
    /// Whether an effect or transition package can be found.
    fn package_exists(&self, package: &str) -> bool;
    /// Whether the source has an audio stream. Asked only for existing sources of audio tracks.
    /// The default accepts every source, so resolvers that cannot tell keep working.
    fn source_has_audio(&self, _source: &str) -> bool {
        true
    }
}

/// A resolver that accepts everything, for checking structure only.
pub struct AcceptAll;

impl Resolver for AcceptAll {
    fn source_exists(&self, _source: &str) -> bool {
        true
    }
    fn package_exists(&self, _package: &str) -> bool {
        true
    }
}

/// One validation problem. Indices are zero-based positions in the project JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    /// `output.width` or `output.height` is zero.
    InvalidOutputSize { width: u32, height: u32 },
    /// A part of `output.frame_rate` is zero.
    InvalidFrameRate { frame_rate: FrameRate },
    /// `output.frame_rate` is faster than [`FrameRate::MAX`], 60 fps.
    FrameRateTooHigh { frame_rate: FrameRate },
    /// `output.frame_rate` is slower than [`FrameRate::MIN`], 1 fps.
    FrameRateTooLow { frame_rate: FrameRate },
    /// `output.audio.sample_rate` is not 48000.
    UnsupportedSampleRate { sample_rate: u32 },
    /// `output.audio.channels` is not 2.
    UnsupportedChannelCount { channels: u32 },
    /// A clip duration is zero or negative.
    NonPositiveClipDuration {
        track: usize,
        clip: usize,
        duration: Time,
    },
    /// A clip `start` or `source_in` is negative.
    NegativeClipTime {
        track: usize,
        clip: usize,
        field: &'static str,
        value: Time,
    },
    /// `start + duration` overflows.
    ClipTimeOverflow { track: usize, clip: usize },
    /// Two clips of one track overlap in time.
    ClipOverlap {
        track: usize,
        clip: usize,
        other_clip: usize,
    },
    /// A clip source exists as a name, such as a sound of an installed pack, but cannot be used;
    /// `reason` says why.
    SourceUnavailable {
        track: usize,
        clip: usize,
        source: String,
        reason: String,
    },
    /// A clip source file was not found.
    SourceNotFound {
        track: usize,
        clip: usize,
        source: String,
    },
    /// An effect package of a clip was not found.
    EffectPackageNotFound {
        track: usize,
        clip: usize,
        effect: usize,
        package: String,
    },
    /// A transition duration is zero or negative.
    NonPositiveTransitionDuration {
        track: usize,
        transition: usize,
        duration: Time,
    },
    /// A transition package was not found.
    TransitionPackageNotFound {
        track: usize,
        transition: usize,
        package: String,
    },
    /// `after_clip + 1` is not a clip of the track.
    TransitionClipMissing {
        track: usize,
        transition: usize,
        after_clip: usize,
    },
    /// Two transitions use the same `after_clip`.
    DuplicateTransition {
        track: usize,
        transition: usize,
        after_clip: usize,
    },
    /// The clips around the transition do not touch (clip end != next clip start).
    TransitionNotAdjacent {
        track: usize,
        transition: usize,
        after_clip: usize,
    },
    /// A clip `placement` is not finite or is out of its limits.
    InvalidPlacement { track: usize, clip: usize },
    /// A clip `crop` is not finite, has no size or is out of its limits.
    InvalidCrop { track: usize, clip: usize },
    /// A clip `opacity` is not a number from 0 to 1.
    InvalidOpacity { track: usize, clip: usize, opacity: f64 },
    /// A clip `rotation` is not a number within [`MAX_ROTATION`] degrees.
    InvalidRotation { track: usize, clip: usize, rotation: f64 },
    /// A list of keyframes is not usable; `what` names the list and `reason` says why.
    InvalidKeyframes {
        track: usize,
        clip: usize,
        what: String,
        reason: &'static str,
    },
    /// A clip on a track of kind `audio` has opacity, rotation or keyframes.
    AudioTrackMotion { track: usize, clip: usize },
    /// A clip `speed` is not a number between [`MIN_SPEED`] and [`MAX_SPEED`].
    InvalidSpeed { track: usize, clip: usize, speed: f64 },
    /// The speed ramp of the clip cannot be used, or the clip is a still, a freeze frame or a text.
    InvalidRamp { track: usize, clip: usize, problem: String },
    /// A freeze frame on a still, a text or a censor clip, or one that also has a ramp or plays backwards.
    InvalidFreeze { track: usize, clip: usize },
    /// A clip `gain_db` is infinite or not a number.
    NonFiniteGain { track: usize, clip: usize },
    /// A clip `fade_in` or `fade_out` is negative.
    NegativeFade {
        track: usize,
        clip: usize,
        field: &'static str,
        value: Time,
    },
    /// A clip has a `fade_in` while it is the later clip of a transition, or a `fade_out` while it
    /// is the earlier clip. The fade would leave a silent hole inside the transition window.
    FadeBesideTransition {
        track: usize,
        clip: usize,
        field: &'static str,
    },
    /// A clip `gain_db` is above 60.
    GainTooLarge { track: usize, clip: usize, gain_db: f64 },
    /// A clip `denoise.strength` is not a number from 0 to 1.
    InvalidDenoiseStrength { track: usize, clip: usize, strength: f64 },
    /// A clip `voice.semitones` is not a number from -12 to 12.
    InvalidPitch { track: usize, clip: usize, semitones: f64 },
    /// A clip `voice.effect` is neither a built-in effect nor `"<pack id>/<item id>"`.
    UnknownAudioFilter { track: usize, clip: usize, effect: String },
    /// A clip `matte` value is out of its range: `field` names it.
    InvalidMatte { track: usize, clip: usize, field: &'static str, value: f64 },
    /// `output.audio.bitrate` is zero.
    InvalidAudioBitrate,
    /// A marker is at a negative time.
    NegativeMarkerTime { marker: usize, at: Time },
    /// A marker comes before the one ahead of it in the list: markers must be sorted by time.
    MarkersOutOfOrder { marker: usize },
    /// A marker label is longer than [`MAX_MARKER_LABEL`] characters.
    MarkerLabelTooLong { marker: usize, length: usize },
    /// The beats kept for a source are for a still or text, at a negative or repeated time, out of
    /// order, too many, or with a tempo that is not a number from 0 to [`MAX_TEMPO`]; `problem` says
    /// which.
    InvalidBeats { source: String, problem: String },
    /// `fade_in + fade_out` is longer than the clip.
    FadesExceedClip {
        track: usize,
        clip: usize,
        fade_in: Time,
        fade_out: Time,
        duration: Time,
    },
    /// A track of kind `audio` has a transition.
    AudioTrackTransition { track: usize, transition: usize },
    /// A clip on a track of kind `audio` has an effect.
    AudioTrackEffect {
        track: usize,
        clip: usize,
        effect: usize,
    },
    /// A clip on a track of kind `audio` shows a still image.
    ImageOnAudioTrack {
        track: usize,
        clip: usize,
        source: String,
    },
    /// A track that is not of kind `text` is marked as a subtitle track.
    SubtitleNotOnTextTrack { track: usize },
    /// A clip is on a picture track whose kind does not take it; see
    /// [`crate::TrackKind::accepts_clip`]. Audio tracks report their own errors instead.
    ClipNotAllowedOnTrack { track: usize, clip: usize, kind: crate::TrackKind, source: String },
    /// The `subtitle.style` of a track is empty or blank.
    EmptySubtitleStyle { track: usize },
    /// A text clip is on a track of kind `audio`.
    TextOnAudioTrack { track: usize, clip: usize },
    /// A text clip has no text, or its `source` is not [`crate::project::TEXT_SOURCE`].
    EmptyText { track: usize, clip: usize },
    /// A text clip `size` is zero, negative or not a number.
    InvalidTextSize { track: usize, clip: usize, size: f32 },
    /// A text clip `line_spacing` is zero, negative or not a number.
    InvalidLineSpacing { track: usize, clip: usize, line_spacing: f32 },
    /// A text clip `weight`, `letter_spacing` or glow value (`glow.radius`, `glow.intensity`,
    /// `glow.falloff`) is not a number or outside `allowed`.
    InvalidTextStyle { track: usize, clip: usize, field: String, value: f32, allowed: String },
    /// A text clip's karaoke has a look out of range, or word times that are not one per word, in
    /// order and not overlapping.
    InvalidKaraoke { track: usize, clip: usize, problem: String },
    /// A clip names a preset animation that is not in [`crate::ANIMATION_PRESETS`] for
    /// its group (`in`, `out` or `loop`). It is left out when drawing.
    UnknownAnimation { track: usize, clip: usize, group: &'static str, preset: String },
    /// A preset animation lasts zero ticks, or a repeat is negative (only an enter or exit may be
    /// a hold).
    InvalidAnimationDuration { track: usize, clip: usize, group: &'static str, duration: Time },
    /// The holds of a clip (see [`Clip::hold_start`]) leave no moving part.
    HoldsFillClip { track: usize, clip: usize, holds: Time, duration: Time },
    /// A clip edge has both a hold and a transition; only one of them may be on a cut.
    HoldBesideTransition { track: usize, clip: usize, edge: &'static str },
    /// A clip on a track of kind `audio` has a preset animation, which has no picture to move.
    AnimationOnAudioTrack { track: usize, clip: usize },
    /// A clip that is not text names a built-in preset that moves the units of a text, such as
    /// `typewriter`.
    PerUnitAnimationNotText { track: usize, clip: usize, group: &'static str, preset: String },
    /// The source of a clip on a track of kind `audio` has no audio stream.
    SourceHasNoAudio {
        track: usize,
        clip: usize,
        source: String,
    },
    /// One side of the transition window is longer than the part of its clip that is
    /// not already used by the neighbouring transition of the same clip.
    TransitionTooLong {
        track: usize,
        transition: usize,
        /// Index of the clip whose usable length is exceeded.
        clip: usize,
        /// Ticks the window needs from that clip.
        needed: Time,
        /// Ticks of that clip left for this transition.
        usable: Time,
    },
    /// A motion track (index in `motion_tracks`) is not usable; `problem` says why.
    InvalidMotionTrack { track: usize, problem: String },
    /// The `follow` of a clip is not usable; `problem` says why.
    InvalidFollow { track: usize, clip: usize, problem: String },
    /// The `lock` of a clip is not usable; `problem` says why.
    InvalidLock { track: usize, clip: usize, problem: String },
    /// An expression of the motion path of a clip does not parse; `field` is x, y or rotation.
    InvalidMotionPath { track: usize, clip: usize, field: &'static str, problem: String },
    /// A censor clip is not usable; `problem` says why.
    InvalidCensor { track: usize, clip: usize, problem: String },
    /// A template slot that cannot be used: its numbers, or a kind that does not fit its track or clip.
    InvalidSlot { track: usize, clip: usize, problem: String },
    /// An adjustment clip is not usable; `problem` says why.
    InvalidAdjustment { track: usize, clip: usize, problem: String },
    /// A compound clip, or the sub-timeline `id` (empty for a clip naming none), is not usable;
    /// `problem` says why.
    InvalidCompound { id: String, problem: String },
    /// The region of an effect is not usable; `problem` says why.
    InvalidEffectRegion { track: usize, clip: usize, effect: usize, problem: String },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use ValidationError::*;
        match self {
            InvalidOutputSize { width, height } => {
                write!(f, "output: size {width}x{height} must be positive")
            }
            InvalidFrameRate { frame_rate } => {
                write!(f, "output: frame_rate {frame_rate} must have a positive numerator and denominator")
            }
            FrameRateTooHigh { frame_rate } => {
                write!(f, "output: frame_rate {frame_rate} is more than {} fps", FrameRate::MAX)
            }
            FrameRateTooLow { frame_rate } => {
                write!(f, "output: frame_rate {frame_rate} is less than {} fps", FrameRate::MIN)
            }
            UnsupportedSampleRate { sample_rate } => {
                write!(f, "output: audio sample_rate {sample_rate} must be 48000")
            }
            UnsupportedChannelCount { channels } => {
                write!(f, "output: audio channels {channels} must be 2")
            }
            NonPositiveClipDuration { track, clip, duration } => {
                write!(f, "track {track}, clip {clip}: duration {duration} must be positive")
            }
            NegativeClipTime { track, clip, field, value } => {
                write!(f, "track {track}, clip {clip}: {field} {value} must not be negative")
            }
            ClipTimeOverflow { track, clip } => {
                write!(f, "track {track}, clip {clip}: start + duration overflows")
            }
            ClipOverlap { track, clip, other_clip } => {
                write!(f, "track {track}: clip {clip} overlaps clip {other_clip}")
            }
            SourceNotFound { track, clip, source } => {
                write!(f, "track {track}, clip {clip}: source '{source}' not found")
            }
            SourceUnavailable { track, clip, reason, .. } => {
                write!(f, "track {track}, clip {clip}: {reason}")
            }
            EffectPackageNotFound { track, clip, effect, package } => write!(
                f,
                "track {track}, clip {clip}, effect {effect}: package '{package}' not found"
            ),
            NonPositiveTransitionDuration { track, transition, duration } => write!(
                f,
                "track {track}, transition {transition}: duration {duration} must be positive"
            ),
            TransitionPackageNotFound { track, transition, package } => write!(
                f,
                "track {track}, transition {transition}: package '{package}' not found"
            ),
            TransitionClipMissing { track, transition, after_clip } => write!(
                f,
                "track {track}, transition {transition}: no clip after clip {after_clip}"
            ),
            DuplicateTransition { track, transition, after_clip } => write!(
                f,
                "track {track}, transition {transition}: after_clip {after_clip} already has a transition"
            ),
            TransitionNotAdjacent { track, transition, after_clip } => write!(
                f,
                "track {track}, transition {transition}: clips {after_clip} and {} are not adjacent",
                after_clip + 1
            ),
            InvalidPlacement { track, clip } => {
                write!(f, "track {track}, clip {clip}: placement is out of its limits")
            }
            InvalidCrop { track, clip } => write!(f, "track {track}, clip {clip}: crop is out of its limits"),
            InvalidOpacity { track, clip, opacity } => {
                write!(f, "track {track}, clip {clip}: opacity {opacity} must be from 0 to 1")
            }
            InvalidRotation { track, clip, rotation } => {
                write!(f, "track {track}, clip {clip}: rotation {rotation} must be within {MAX_ROTATION} degrees")
            }
            InvalidKeyframes { track, clip, what, reason } => {
                write!(f, "track {track}, clip {clip}: keyframes of {what}: {reason}")
            }
            AudioTrackMotion { track, clip } => {
                write!(f, "track {track}, clip {clip}: a clip on an audio track has no picture to animate")
            }
            InvalidSpeed { track, clip, speed } => {
                write!(f, "track {track}, clip {clip}: speed {speed} must be between {MIN_SPEED} and {MAX_SPEED}")
            }
            InvalidRamp { track, clip, problem } => write!(f, "track {track}, clip {clip}: {problem}"),
            InvalidFreeze { track, clip } => write!(f, "track {track}, clip {clip}: only a video clip without a ramp or reverse can be a freeze frame"),
            NonFiniteGain { track, clip } => {
                write!(f, "track {track}, clip {clip}: gain_db must be finite")
            }
            NegativeFade { track, clip, field, value } => {
                write!(f, "track {track}, clip {clip}: {field} {value} must not be negative")
            }
            FadeBesideTransition { track, clip, field } => write!(
                f,
                "track {track}, clip {clip}: {field} cannot be used on the side of a transition"
            ),
            GainTooLarge { track, clip, gain_db } => {
                write!(f, "track {track}, clip {clip}: gain_db {gain_db} must not be above 60")
            }
            InvalidDenoiseStrength { track, clip, strength } => {
                write!(f, "track {track}, clip {clip}: denoise strength {strength} must be from 0 to 1")
            }
            InvalidPitch { track, clip, semitones } => {
                write!(f, "track {track}, clip {clip}: voice semitones {semitones} must be from -{MAX_PITCH_SEMITONES} to {MAX_PITCH_SEMITONES}")
            }
            UnknownAudioFilter { track, clip, effect } => {
                write!(f, "track {track}, clip {clip}: unknown audio filter \"{effect}\" (a built-in effect or \"<pack id>/<item id>\")")
            }
            InvalidMatte { track, clip, field, value } => {
                write!(f, "track {track}, clip {clip}: matte {field} {value} is out of range")
            }
            InvalidAudioBitrate => write!(f, "output: audio bitrate must be positive"),
            NegativeMarkerTime { marker, at } => write!(f, "marker {marker}: time {at} is negative"),
            MarkersOutOfOrder { marker } => write!(f, "marker {marker}: comes before the marker ahead of it; markers must be sorted by time"),
            MarkerLabelTooLong { marker, length } => write!(f, "marker {marker}: the label has {length} characters, more than {MAX_MARKER_LABEL}"),
            InvalidBeats { source, problem } => write!(f, "beats of {source:?}: {problem}"),
            InvalidMotionTrack { track, problem } => write!(f, "motion track {track}: {problem}"),
            InvalidMotionPath { track, clip, field, problem } => write!(f, "track {track}, clip {clip}: motion path {field}: {problem}"),
            InvalidFollow { track, clip, problem } => write!(f, "track {track}, clip {clip}: follow: {problem}"),
            InvalidLock { track, clip, problem } => write!(f, "track {track}, clip {clip}: lock: {problem}"),
            InvalidCensor { track, clip, problem } => write!(f, "track {track}, clip {clip}: censor: {problem}"),
            InvalidSlot { track, clip, problem } => write!(f, "track {track}, clip {clip}: slot: {problem}"),
            InvalidAdjustment { track, clip, problem } => write!(f, "track {track}, clip {clip}: adjustment: {problem}"),
            InvalidCompound { id, problem } => write!(f, "compound {id:?}: {problem}"),
            InvalidEffectRegion { track, clip, effect, problem } => write!(f, "track {track}, clip {clip}, effect {effect}: region: {problem}"),
            FadesExceedClip { track, clip, fade_in, fade_out, duration } => write!(
                f,
                "track {track}, clip {clip}: fade_in {fade_in} plus fade_out {fade_out} is longer than duration {duration}"
            ),
            AudioTrackTransition { track, transition } => {
                write!(f, "track {track}, transition {transition}: an audio track cannot have transitions")
            }
            AudioTrackEffect { track, clip, effect } => {
                write!(f, "track {track}, clip {clip}, effect {effect}: an audio track cannot have effects")
            }
            ImageOnAudioTrack { track, clip, source } => {
                write!(f, "track {track}, clip {clip}: the image '{source}' cannot go on an audio track")
            }
            SubtitleNotOnTextTrack { track } => write!(f, "track {track}: only a text track can hold subtitles"),
            ClipNotAllowedOnTrack { track, clip, kind, source } => {
                write!(f, "track {track}, clip {clip}: '{source}' cannot go on a {} track", format!("{kind:?}").to_lowercase())
            }
            EmptySubtitleStyle { track } => write!(f, "track {track}: the subtitle style is empty"),
            TextOnAudioTrack { track, clip } => write!(f, "track {track}, clip {clip}: text cannot go on an audio track"),
            EmptyText { track, clip } => write!(f, "track {track}, clip {clip}: the text is empty or its source is not '{TEXT_SOURCE}'"),
            InvalidTextSize { track, clip, size } => write!(f, "track {track}, clip {clip}: text size {size} must be above 0"),
            InvalidLineSpacing { track, clip, line_spacing } => write!(f, "track {track}, clip {clip}: line spacing {line_spacing} must be above 0"),
            InvalidTextStyle { track, clip, field, value, allowed } => write!(f, "track {track}, clip {clip}: text {field} {value} must be {allowed}"),
            InvalidKaraoke { track, clip, problem } => write!(f, "track {track}, clip {clip}: {problem}"),
            UnknownAnimation { track, clip, group, preset } => {
                write!(f, "track {track}, clip {clip}: there is no '{group}' animation '{preset}'")?;
                // A preset of another group is most likely in the wrong place.
                let groups: Vec<&str> = ANIMATION_PRESETS.iter().filter(|p| p.id == preset.as_str() && p.group.name() != *group).map(|p| p.group.name()).collect();
                if groups.is_empty() {
                    Ok(())
                } else {
                    write!(f, " (it is a '{}' animation)", groups.join("' or '"))
                }
            }
            InvalidAnimationDuration { track, clip, group, duration } => write!(f, "track {track}, clip {clip}: the '{group}' animation lasts {duration}, which must not be 0 (only 'in' and 'out' may be negative, as a hold)"),
            HoldsFillClip { track, clip, holds, duration } => write!(f, "track {track}, clip {clip}: its holds last {holds}, which leaves nothing of its duration {duration} to play"),
            HoldBesideTransition { track, clip, edge } => write!(f, "track {track}, clip {clip}: its {edge} has both a hold and a transition"),
            AnimationOnAudioTrack { track, clip } => write!(f, "track {track}, clip {clip}: a clip on an audio track has no picture to animate"),
            PerUnitAnimationNotText { track, clip, group, preset } => write!(f, "track {track}, clip {clip}: the '{group}' animation '{preset}' moves the characters of a text, and the clip is not text"),
            SourceHasNoAudio { track, clip, source } => {
                write!(f, "track {track}, clip {clip}: source '{source}' has no audio stream")
            }
            TransitionTooLong { track, transition, clip, needed, usable } => write!(
                f,
                "track {track}, transition {transition}: needs {needed} from clip {clip} but only {usable} is usable"
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

/// What is wrong with the beats kept for `source`, if anything. An empty list is kept by no edit
/// but harmless.
fn beats_problem(source: &str, beats: &ClipBeats) -> Option<String> {
    if beats.is_empty() {
        return None;
    }
    if source == TEXT_SOURCE || is_image_source(source) {
        return Some("the source is a still or text, which has no sound".to_owned());
    }
    if !beats.tempo.is_finite() || !(0.0..=MAX_TEMPO).contains(&beats.tempo) {
        return Some(format!("tempo {} must be from 0 to {MAX_TEMPO}", beats.tempo));
    }
    if beats.beats.len() > MAX_BEATS {
        return Some(format!("are {}, more than {MAX_BEATS}", beats.beats.len()));
    }
    if let Some(first) = beats.beats.first().filter(|beat| beat.at < Time::ZERO) {
        return Some(format!("start at {}, before the start of the source", first.at));
    }
    beats.beats.windows(2).position(|pair| pair[1].at <= pair[0].at).map(|index| format!("{} and {} are not in increasing time", index, index + 1))
}

/// Adds the problems of the opacity, rotation and keyframes of one clip to `errors`.
fn motion_errors(clip: &Clip, track: usize, c: usize, on_audio_track: bool, errors: &mut Vec<ValidationError>) {
    use ValidationError::*;
    let motion = &clip.motion;
    if !ClipProperty::Opacity.accepts(motion.opacity) {
        errors.push(InvalidOpacity { track, clip: c, opacity: motion.opacity });
    }
    if !ClipProperty::Rotation.accepts(motion.rotation) {
        errors.push(InvalidRotation { track, clip: c, rotation: motion.rotation });
    }
    if let Some((field, problem)) = motion.path.as_ref().and_then(|path| path.problem()) {
        errors.push(InvalidMotionPath { track, clip: c, field: field.name(), problem });
    }
    if on_audio_track && !motion.is_default() {
        errors.push(AudioTrackMotion { track, clip: c });
    }
    for (property, keys) in &motion.keyframes {
        if let Some(reason) = keyframes_problem(keys, |value| property.accepts(value)) {
            errors.push(InvalidKeyframes { track, clip: c, what: property.name().to_owned(), reason });
        }
    }
    for (e, effect) in clip.effects.iter().enumerate() {
        for (name, keys) in &effect.keyframes {
            if let Some(reason) = keyframes_problem(keys, f64::is_finite) {
                errors.push(InvalidKeyframes { track, clip: c, what: format!("effect {e} parameter {name}"), reason });
            }
        }
    }
}

/// Checks `project` and returns every problem found (empty when valid).
///
/// Transition geometry is defined in [`crate::schedule`]: the window is centred on the cut,
/// `duration / 2` (rounded down) ticks on the first clip and the rest on the second.
pub fn validate(project: &Project, resolver: &dyn Resolver) -> Vec<ValidationError> {
    let mut errors = validate_tracks(project, resolver, false);
    validate_compounds(project, resolver, &mut errors);
    errors
}

/// The checks of the compounds: unique ids, no cycle, nesting at most [`MAX_COMPOUND_DEPTH`],
/// and the tracks of each, checked as those of a project.
fn validate_compounds(project: &Project, resolver: &dyn Resolver, errors: &mut Vec<ValidationError>) {
    use ValidationError::InvalidCompound;
    for (i, compound) in project.compounds.iter().enumerate() {
        if compound.id.is_empty() || compound.id.contains(char::is_whitespace) {
            errors.push(InvalidCompound { id: compound.id.clone(), problem: "the id must be a word".to_owned() });
        }
        if project.compounds[..i].iter().any(|other| other.id == compound.id) {
            errors.push(InvalidCompound { id: compound.id.clone(), problem: "two compounds have this id".to_owned() });
        }
    }
    // The depth of each compound: 1 plus the deepest it shows; `None` while on the path (a cycle).
    fn depth<'a>(project: &'a Project, id: &'a str, memo: &mut BTreeMap<&'a str, Option<usize>>) -> Result<usize, ()> {
        match memo.get(id) {
            Some(Some(depth)) => return Ok(*depth),
            Some(None) => return Err(()),
            None => {}
        }
        memo.insert(id, None);
        let mut deepest = 0;
        if let Some(compound) = project.compound(id) {
            for inner in compound.tracks.iter().flat_map(|track| &track.clips).filter_map(Clip::compound_id) {
                deepest = deepest.max(depth(project, inner, memo)?);
            }
        }
        memo.insert(id, Some(deepest + 1));
        Ok(deepest + 1)
    }
    let mut memo = BTreeMap::new();
    let mut graph_ok = true;
    for compound in &project.compounds {
        match depth(project, &compound.id, &mut memo) {
            Err(()) => {
                errors.push(InvalidCompound { id: compound.id.clone(), problem: "it shows itself, through the compounds inside it".to_owned() });
                graph_ok = false;
                memo.clear();
            }
            Ok(d) if d > MAX_COMPOUND_DEPTH => {
                errors.push(InvalidCompound { id: compound.id.clone(), problem: format!("compounds nest {d} deep, more than {MAX_COMPOUND_DEPTH}") });
                graph_ok = false;
            }
            Ok(_) => {}
        }
    }
    if !graph_ok {
        return;
    }
    for compound in &project.compounds {
        let inner = project.compound_project(compound);
        for error in validate_tracks(&inner, resolver, true) {
            errors.push(InvalidCompound { id: compound.id.clone(), problem: error.to_string() });
        }
    }
}

/// The checks of the output (unless `nested`), the markers and the tracks of `project`.
fn validate_tracks(project: &Project, resolver: &dyn Resolver, nested: bool) -> Vec<ValidationError> {
    use ValidationError::*;
    let mut errors = Vec::new();

    // The output of a compound is that of the project, checked once.
    if !nested && (project.output.width == 0 || project.output.height == 0) {
        errors.push(InvalidOutputSize {
            width: project.output.width,
            height: project.output.height,
        });
    }
    let frame_rate = project.output.frame_rate;
    if nested {
    } else if !frame_rate.is_valid() {
        errors.push(InvalidFrameRate { frame_rate });
    } else if frame_rate.is_faster_than(FrameRate::MAX) {
        errors.push(FrameRateTooHigh { frame_rate });
    } else if FrameRate::MIN.is_faster_than(frame_rate) {
        errors.push(FrameRateTooLow { frame_rate });
    }
    if let Some(audio) = project.output.audio.as_ref().filter(|_| !nested) {
        if audio.sample_rate != 48_000 {
            errors.push(UnsupportedSampleRate {
                sample_rate: audio.sample_rate,
            });
        }
        if audio.channels != 2 {
            errors.push(UnsupportedChannelCount {
                channels: audio.channels,
            });
        }
        if audio.bitrate == 0 {
            errors.push(InvalidAudioBitrate);
        }
    }

    for (m, marker) in project.markers.iter().enumerate() {
        if marker.at < Time::ZERO {
            errors.push(NegativeMarkerTime { marker: m, at: marker.at });
        }
        if m > 0 && marker.at < project.markers[m - 1].at {
            errors.push(MarkersOutOfOrder { marker: m });
        }
        let length = marker.label.chars().count();
        if length > MAX_MARKER_LABEL {
            errors.push(MarkerLabelTooLong { marker: m, length });
        }
    }

    for (source, beats) in &project.beats {
        if let Some(problem) = beats_problem(source, beats) {
            errors.push(InvalidBeats { source: source.clone(), problem });
        }
    }

    for (m, motion) in project.motion_tracks.iter().enumerate() {
        let problem = motion.problem().or_else(|| project.motion_tracks[..m].iter().any(|other| other.id == motion.id).then(|| format!("id {} is used twice", motion.id)));
        if let Some(problem) = problem {
            errors.push(InvalidMotionTrack { track: m, problem });
        }
    }

    for (t, track) in project.tracks.iter().enumerate() {
        if let Some(subtitle) = &track.subtitle {
            if track.kind != crate::TrackKind::Text {
                errors.push(SubtitleNotOnTextTrack { track: t });
            }
            if subtitle.style.as_deref().is_some_and(|style| style.trim().is_empty()) {
                errors.push(EmptySubtitleStyle { track: t });
            }
        }
        // Clips whose own fields are sound enough to take part in overlap/transition checks.
        let mut sound: Vec<(usize, Time, Time)> = Vec::new();
        for (c, clip) in track.clips.iter().enumerate() {
            let mut ok = true;
            if clip.duration <= Time::ZERO {
                errors.push(NonPositiveClipDuration {
                    track: t,
                    clip: c,
                    duration: clip.duration,
                });
                ok = false;
            }
            if track.kind.shows_picture() && !track.kind.accepts_clip(clip) {
                errors.push(ClipNotAllowedOnTrack { track: t, clip: c, kind: track.kind, source: clip.source.clone() });
            }
            if let Some(slot) = &clip.slot {
                let problem = slot.problem().or_else(|| {
                    if !slot.kind.fits_track(track.kind) {
                        Some(format!("a {:?} slot cannot be on a {:?} track", slot.kind, track.kind))
                    } else if (slot.kind == crate::SlotKind::Text) != clip.is_text() {
                        Some("a text slot goes on a text clip, and only there".to_owned())
                    } else {
                        None
                    }
                });
                if let Some(problem) = problem {
                    errors.push(InvalidSlot { track: t, clip: c, problem });
                }
            }
            let animation = &clip.animation;
            if track.is_audio() && !animation.is_empty() {
                errors.push(AnimationOnAudioTrack { track: t, clip: c });
            }
            for (group, reference) in [(AnimationGroup::Enter, &animation.enter), (AnimationGroup::Exit, &animation.exit), (AnimationGroup::Repeat, &animation.repeat)] {
                let Some(reference) = reference else { continue };
                // A preset of a pack may be missing on this machine: it is left out, not refused.
                if !is_pack_preset(&reference.preset) {
                    match find_preset(group, &reference.preset) {
                        None => errors.push(UnknownAnimation { track: t, clip: c, group: group.name(), preset: reference.preset.clone() }),
                        Some(preset) if preset.per_unit().is_some() && !clip.is_text() => errors.push(PerUnitAnimationNotText { track: t, clip: c, group: group.name(), preset: reference.preset.clone() }),
                        Some(_) => {}
                    }
                } else if !clip.is_text() && preset_is_per_unit(group, &reference.preset) {
                    // A pack preset found on this machine is checked like a built-in one.
                    errors.push(PerUnitAnimationNotText { track: t, clip: c, group: group.name(), preset: reference.preset.clone() });
                }
                if reference.duration == Time::ZERO || (group == AnimationGroup::Repeat && reference.duration < Time::ZERO) {
                    errors.push(InvalidAnimationDuration { track: t, clip: c, group: group.name(), duration: reference.duration });
                }
            }
            let holds = clip.hold_start().saturating_add(clip.hold_end());
            if holds > Time::ZERO && clip.duration > Time::ZERO && holds >= clip.duration {
                errors.push(HoldsFillClip { track: t, clip: c, holds, duration: clip.duration });
            }
            if clip.start < Time::ZERO {
                errors.push(NegativeClipTime {
                    track: t,
                    clip: c,
                    field: "start",
                    value: clip.start,
                });
                ok = false;
            }
            if clip.source_in < Time::ZERO {
                errors.push(NegativeClipTime {
                    track: t,
                    clip: c,
                    field: "source_in",
                    value: clip.source_in,
                });
                ok = false;
            }
            let end = clip.end();
            if end.is_none() {
                errors.push(ClipTimeOverflow { track: t, clip: c });
                ok = false;
            }
            // A hidden track's file and package are not needed for the output, so one that is missing does not matter.
            if let Some(text) = &clip.text {
                // A text clip names no file, so the resolver is not asked about it.
                if text.content.is_empty() || clip.source != TEXT_SOURCE {
                    errors.push(EmptyText { track: t, clip: c });
                }
                if !(text.size.is_finite() && text.size > 0.0) {
                    errors.push(InvalidTextSize { track: t, clip: c, size: text.size });
                }
                if !(text.line_spacing.is_finite() && text.line_spacing > 0.0) {
                    errors.push(InvalidLineSpacing { track: t, clip: c, line_spacing: text.line_spacing });
                }
                for problem in text_style_problems(text) {
                    errors.push(InvalidTextStyle { track: t, clip: c, field: problem.field, value: problem.value, allowed: problem.allowed });
                }
                if let Some(problem) = crate::karaoke::karaoke_problem(text) {
                    errors.push(InvalidKaraoke { track: t, clip: c, problem });
                }
                if track.is_audio() {
                    errors.push(TextOnAudioTrack { track: t, clip: c });
                }
            } else if clip.source == TEXT_SOURCE {
                // A text source without its text: nothing to draw, and no file to ask the resolver about.
                errors.push(EmptyText { track: t, clip: c });
            } else if clip.source == CENSOR_SOURCE || clip.censor.is_some() {
                // A censor region names no file either.
                let problem = match &clip.censor {
                    None => Some("a censor source without its region".to_owned()),
                    Some(_) if clip.source != CENSOR_SOURCE => Some(format!("source must be {CENSOR_SOURCE:?}")),
                    Some(_) if !clip.effects.is_empty() => Some("a censor region takes no effects".to_owned()),
                    Some(censor) => censor.problem(),
                };
                if let Some(problem) = problem {
                    errors.push(InvalidCensor { track: t, clip: c, problem });
                }
            } else if let Some(id) = clip.compound_id() {
                if project.compound(id).is_none() {
                    errors.push(InvalidCompound { id: id.to_owned(), problem: format!("track {t}, clip {c} shows a compound the project does not have") });
                }
            } else if clip.is_empty_slot() {
                // A slot with no media names no file yet; an export leaves it out.
            } else if clip.is_adjustment() {
                // An adjustment clip names no file; it changes the picture of the tracks below.
                if track.is_audio() {
                    errors.push(InvalidAdjustment { track: t, clip: c, problem: "an adjustment clip goes on a video track".to_owned() });
                }
            } else if track.hidden {
                // Its structure is still checked below.
            } else if let Some(reason) = resolver.source_problem(&clip.source) {
                errors.push(SourceUnavailable {
                    track: t,
                    clip: c,
                    source: clip.source.clone(),
                    reason,
                });
            } else if !resolver.source_exists(&clip.source) {
                errors.push(SourceNotFound {
                    track: t,
                    clip: c,
                    source: clip.source.clone(),
                });
            } else if track.is_audio() && clip.is_image() {
                errors.push(ImageOnAudioTrack {
                    track: t,
                    clip: c,
                    source: clip.source.clone(),
                });
            } else if track.is_audio() && !resolver.source_has_audio(&clip.source) {
                errors.push(SourceHasNoAudio {
                    track: t,
                    clip: c,
                    source: clip.source.clone(),
                });
            }
            if clip.placement.is_some_and(|placement| !placement.is_valid()) {
                errors.push(InvalidPlacement { track: t, clip: c });
            }
            if clip.crop.is_some_and(|crop| !crop.is_valid()) {
                errors.push(InvalidCrop { track: t, clip: c });
            }
            motion_errors(clip, t, c, track.is_audio(), &mut errors);
            if !speed_in_range(clip.speed) {
                errors.push(InvalidSpeed {
                    track: t,
                    clip: c,
                    speed: clip.speed,
                });
            }
            if let Some(ramp) = &clip.ramp {
                let problem = if clip.is_still() || clip.freeze { Some("a still or a freeze frame has no speed ramp".to_owned()) } else { ramp.problem() };
                if let Some(problem) = problem {
                    errors.push(InvalidRamp { track: t, clip: c, problem });
                }
            }
            if clip.freeze && (clip.is_still() || clip.reverse || clip.ramp.is_some()) {
                errors.push(InvalidFreeze { track: t, clip: c });
            }
            if !clip.gain_db.is_finite() {
                errors.push(NonFiniteGain { track: t, clip: c });
            } else if clip.gain_db > 60.0 {
                errors.push(GainTooLarge {
                    track: t,
                    clip: c,
                    gain_db: clip.gain_db,
                });
            }
            if !(0.0..=1.0).contains(&clip.denoise.strength) {
                errors.push(InvalidDenoiseStrength { track: t, clip: c, strength: clip.denoise.strength });
            }
            if !(-MAX_PITCH_SEMITONES..=MAX_PITCH_SEMITONES).contains(&clip.voice.semitones) {
                errors.push(InvalidPitch { track: t, clip: c, semitones: clip.voice.semitones });
            }
            if let Some(effect) = clip.audio_filter.as_deref().filter(|effect| !crate::audio_filter::is_known_audio_filter_id(effect)) {
                errors.push(UnknownAudioFilter { track: t, clip: c, effect: effect.to_owned() });
            }
            let matte = &clip.matte;
            for (field, value, range) in [
                ("threshold", matte.threshold, 0.0..=1.0),
                ("feather", matte.feather, 0.0..=MAX_MATTE_PIXELS),
                ("edge", matte.edge, -MAX_MATTE_PIXELS..=MAX_MATTE_PIXELS),
                ("temporal", f64::from(matte.temporal), 0.0..=f64::from(MAX_MATTE_TEMPORAL)),
            ] {
                if !range.contains(&value) {
                    errors.push(InvalidMatte { track: t, clip: c, field, value });
                }
            }
            let mut fades_ok = true;
            for (field, value) in [("fade_in", clip.fade_in), ("fade_out", clip.fade_out)] {
                if value < Time::ZERO {
                    errors.push(NegativeFade {
                        track: t,
                        clip: c,
                        field,
                        value,
                    });
                    fades_ok = false;
                }
            }
            // A duration that is not positive has its own error already.
            if fades_ok
                && clip.duration > Time::ZERO
                && clip
                    .fade_in
                    .checked_add(clip.fade_out)
                    .is_none_or(|total| total > clip.media_duration())
            {
                // The fades shape the sound, which only the moving part between the holds has.
                errors.push(FadesExceedClip {
                    track: t,
                    clip: c,
                    fade_in: clip.fade_in,
                    fade_out: clip.fade_out,
                    duration: clip.media_duration(),
                });
            }
            if let Some(follow) = &clip.follow {
                if let Some(problem) = project.follow_problem(follow, t, c) {
                    errors.push(InvalidFollow { track: t, clip: c, problem });
                }
            }
            if let Some(lock) = &clip.lock {
                if let Some(problem) = project.lock_problem(lock, t, c) {
                    errors.push(InvalidLock { track: t, clip: c, problem });
                }
            }
            for (e, effect) in clip.effects.iter().enumerate() {
                if let Some(region) = &effect.region {
                    let problem = region.problem().or_else(|| (!EffectRegion::takes_region(&effect.package)).then(|| format!("{} takes no region", effect.package))).or_else(|| {
                        let link = region.link?;
                        match project.motion_track(link.track_id) {
                            None => Some(format!("no motion track {}", link.track_id)),
                            Some(motion) if motion.media_path != clip.source => Some(format!("motion track {} is of {}, not of the clip's source", link.track_id, motion.media_path)),
                            Some(_) => None,
                        }
                    });
                    if let Some(problem) = problem {
                        errors.push(InvalidEffectRegion { track: t, clip: c, effect: e, problem });
                    }
                }
                if track.is_audio() {
                    errors.push(AudioTrackEffect {
                        track: t,
                        clip: c,
                        effect: e,
                    });
                }
                if !track.hidden && !resolver.package_exists(&effect.package) {
                    errors.push(EffectPackageNotFound {
                        track: t,
                        clip: c,
                        effect: e,
                        package: effect.package.clone(),
                    });
                }
            }
            if let (true, Some(end)) = (ok, end) {
                sound.push((c, clip.start, end));
            }
        }

        // Overlap: after sorting by start, any overlap shows up between neighbours.
        sound.sort_by_key(|&(c, start, _)| (start, c));
        for pair in sound.windows(2) {
            let (a, _, a_end) = pair[0];
            let (b, b_start, _) = pair[1];
            if a_end > b_start {
                errors.push(ClipOverlap {
                    track: t,
                    clip: a,
                    other_clip: b,
                });
            }
        }

        // Transitions. `head_used[k]`/`tail_used[k]` are the ticks other transitions already take
        // from the start and end of clip k.
        let mut seen: HashMap<usize, usize> = HashMap::new();
        let mut valid: Vec<(usize, usize, Time)> = Vec::new(); // (transition, after_clip, duration)
        for (i, tr) in track.transitions.iter().enumerate() {
            if track.is_audio() {
                errors.push(AudioTrackTransition {
                    track: t,
                    transition: i,
                });
            }
            let mut ok = true;
            if tr.duration <= Time::ZERO {
                errors.push(NonPositiveTransitionDuration {
                    track: t,
                    transition: i,
                    duration: tr.duration,
                });
                ok = false;
            }
            if !track.hidden && !resolver.package_exists(&tr.package) {
                errors.push(TransitionPackageNotFound {
                    track: t,
                    transition: i,
                    package: tr.package.clone(),
                });
            }
            if tr
                .after_clip
                .checked_add(1)
                .is_none_or(|n| n >= track.clips.len())
            {
                errors.push(TransitionClipMissing {
                    track: t,
                    transition: i,
                    after_clip: tr.after_clip,
                });
                continue;
            }
            if seen.insert(tr.after_clip, i).is_some() {
                errors.push(DuplicateTransition {
                    track: t,
                    transition: i,
                    after_clip: tr.after_clip,
                });
                continue;
            }
            let a = &track.clips[tr.after_clip];
            let b = &track.clips[tr.after_clip + 1];
            if a.is_censor() || b.is_censor() {
                // A censor region changes what is under it; it has no picture to blend into another.
                let clip = if a.is_censor() { tr.after_clip } else { tr.after_clip + 1 };
                errors.push(InvalidCensor { track: t, clip, problem: "a censor region takes no transition".to_owned() });
                continue;
            }
            if a.is_adjustment() || b.is_adjustment() {
                // An adjustment clip has no picture of its own to blend into another.
                let clip = if a.is_adjustment() { tr.after_clip } else { tr.after_clip + 1 };
                errors.push(InvalidAdjustment { track: t, clip, problem: "an adjustment clip takes no transition".to_owned() });
                continue;
            }
            if a.end() != Some(b.start) {
                errors.push(TransitionNotAdjacent {
                    track: t,
                    transition: i,
                    after_clip: tr.after_clip,
                });
                continue;
            }
            if ok {
                valid.push((i, tr.after_clip, tr.duration));
            }
        }

        // A fade beside a transition would silence part of its window.
        for tr in &track.transitions {
            let Some(next) = tr.after_clip.checked_add(1) else {
                continue;
            };
            if next >= track.clips.len() {
                continue;
            }
            if track.clips[tr.after_clip].fade_out > Time::ZERO {
                errors.push(FadeBesideTransition {
                    track: t,
                    clip: tr.after_clip,
                    field: "fade_out",
                });
            }
            if track.clips[next].fade_in > Time::ZERO {
                errors.push(FadeBesideTransition {
                    track: t,
                    clip: next,
                    field: "fade_in",
                });
            }
            // A hold and a transition on the same cut exclude each other.
            if track.clips[tr.after_clip].hold_end() > Time::ZERO {
                errors.push(HoldBesideTransition { track: t, clip: tr.after_clip, edge: "end" });
            }
            if track.clips[next].hold_start() > Time::ZERO {
                errors.push(HoldBesideTransition { track: t, clip: next, edge: "start" });
            }
        }

        let before_of = |d: Time| d.half_floor();
        let after_of = |d: Time| Time::from_ticks(d.ticks() - d.half_floor().ticks());
        let duration_by_after: HashMap<usize, Time> =
            valid.iter().map(|&(_, after, d)| (after, d)).collect();
        for &(i, after, d) in &valid {
            let a = &track.clips[after];
            let b = &track.clips[after + 1];
            // Clip `after` also gives its head to the transition after `after - 1`.
            let head_used = after
                .checked_sub(1)
                .and_then(|p| duration_by_after.get(&p))
                .map_or(Time::ZERO, |&pd| after_of(pd));
            // Clip `after + 1` also gives its tail to the transition after `after + 1`.
            let tail_used = duration_by_after
                .get(&(after + 1))
                .map_or(Time::ZERO, |&nd| before_of(nd));
            let usable_a = a.duration.saturating_sub(head_used);
            let usable_b = b.duration.saturating_sub(tail_used);
            if before_of(d) > usable_a {
                errors.push(TransitionTooLong {
                    track: t,
                    transition: i,
                    clip: after,
                    needed: before_of(d),
                    usable: usable_a,
                });
            }
            if after_of(d) > usable_b {
                errors.push(TransitionTooLong {
                    track: t,
                    transition: i,
                    clip: after + 1,
                    needed: after_of(d),
                    usable: usable_b,
                });
            }
        }
    }
    errors
}
