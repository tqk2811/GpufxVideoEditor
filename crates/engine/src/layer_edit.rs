//! Edit commands of the layer model (layer model phase 3, see `docs/plans/spec-layer-model-vi.md`
//! "Thao tác sửa và undo" and the rules in `docs/designs/LayerRules-vi.md`).
//!
//! Every command takes a [`LayerProject`] and returns a new one, or an [`EditError`] naming the
//! layer and why; the input is never changed, so one command is one undo step ([`LayerHistory`]).
//! Layers are named by their durable [`LayerId`], never by an index: the ids stay through every
//! edit and through saving and loading ([`LayerProject::to_json`] / [`LayerProject::from_json`]).
//! A new layer gets the id after the largest in the project.
//!
//! Time: every time inside a layer (its clips, its keyframes and path, the layers of a group)
//! counts from the start of the layer, so moving a layer moves everything in it. Trimming or
//! splitting a layer keeps every keyframe at its place on the project: the times inside are
//! shifted by what the start moved.
//!
//! Clip-level work that the flat model already does right (trimming a clip against its source,
//! splitting it with its fades, holds and karaoke, changing its speed) runs through
//! [`crate::edit`] on a one-track flat project of the clips of one layer, and the result goes back
//! into the layer. Its refusals come back as [`EditError::Clip`] with the layer id.

use crate::edit::EditError as FlatEditError;
use crate::keyframe::{sample_keyframes, upsert_keyframe, Easing, Keyframe};
use crate::ken_burns::{plan as ken_burns_plan, KenBurnsPreset, MAX_KEN_BURNS_STRENGTH};
use crate::layer::{validate_layers, AudioTrack, ClipContent, ContentFit, ContentProperty, Layer, LayerClip, LayerError, LayerFollow, LayerTransition, LayerFrame, LayerId, LayerKind, LayerMotion, LayerProject, LayerProperty, Track};
use crate::motion_path::MotionPath;
use crate::project::{Clip, ClipOrigin, Effect, Output, Project, Track as FlatTrack, TrackKind, SUPPORTED_VERSION};
use crate::render::ClipKey as FlatClipKey;
use crate::time::{Time, TICKS_PER_SECOND};
use crate::tracking::TrackLock;
use std::collections::VecDeque;
use std::fmt;

/// A clip inside a layer: the layer's id and the index of the clip in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClipKey {
    pub layer: LayerId,
    pub clip: usize,
}

/// A clip of a sound track: the index of the track in [`LayerProject::audio_tracks`] and of the
/// clip in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioClipKey {
    pub track: usize,
    pub clip: usize,
}

/// Which edge of a layer [`trim_layer`] moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
}

/// Why a layer edit was refused. The input project is unchanged in every case.
#[derive(Debug, Clone, PartialEq)]
pub enum EditError {
    /// No layer has this id.
    LayerNotFound { id: LayerId },
    /// The parent (the project with `None`, else a group) has no track with this index.
    TrackNotFound { parent: Option<LayerId>, track: usize },
    /// No sound track has this index.
    AudioTrackNotFound { track: usize },
    /// The layer has no clip with this index.
    ClipNotFound { key: ClipKey },
    /// The sound track has no clip with this index.
    AudioClipNotFound { key: AudioClipKey },
    /// The layer is no group, so it holds no tracks.
    NotGroup { id: LayerId },
    /// The layer is a group, so it holds no clips.
    IsGroup { id: LayerId },
    /// A layer of this kind does not take a clip of this source.
    WrongLayerKind { id: LayerId, kind: LayerKind, source: String },
    /// The track (or the track of a group above it) is locked.
    TrackLocked { parent: Option<LayerId>, track: usize },
    /// The layer would overlap another layer of the track.
    Overlap { parent: Option<LayerId>, track: usize, id: LayerId, start: Time, end: Time },
    /// A group cannot go inside itself or inside one of its own layers.
    IntoItself { id: LayerId, parent: LayerId },
    /// The layers to group do not all sit under the same parent.
    NotSiblings { ids: Vec<LayerId> },
    /// No layer was given to group, or one was given twice.
    NothingToGroup,
    /// A transition touches the layer; the command would cut it loose. Remove it first.
    TransitionInTheWay { id: LayerId },
    /// The group cannot be undone without changing the picture: `field` of the group (its frame,
    /// motion, effects...) has no place on its layers.
    UngroupRefused { id: LayerId, field: &'static str },
    /// Grouping would put layer `id` (a member on a higher track) under layer `under`, a layer
    /// left out of the group on a track between, which it overlaps in time: the picture would change.
    GroupRestacks { id: LayerId, under: LayerId },
    /// The time is not inside the layer (or, for a cut, not strictly inside it).
    OutsideLayer { id: LayerId, at: Time },
    /// The time is not inside the clip.
    OutsideClip { key: ClipKey, at: Time },
    /// There is no keyframe at this time.
    KeyframeNotFound { id: LayerId, at: Time },
    /// A value is out of its limits.
    BadValue { id: LayerId, field: String, problem: String },
    /// The layer follows no motion track.
    NotFollowing { id: LayerId },
    /// The follow pins the corners in perspective, which keyframes cannot hold.
    BakePerspective { id: LayerId },
    /// The pose of the follow is unknown at this time (layer-local).
    NoPose { id: LayerId, at: Time },
    /// At this time (layer-local) the follow does more to the frame than move, scale and turn it
    /// (it stretches or skews it), which the keyframes of the layer cannot hold.
    BakeDistorts { id: LayerId, at: Time },
    /// Ken Burns moves a still image, not video, text or a censor box.
    NotImage { key: ClipKey },
    /// The Ken Burns strength is not from 0 to [`MAX_KEN_BURNS_STRENGTH`].
    KenBurnsStrength { strength: f64 },
    /// The project has no motion track with this id on the source of the clip.
    MotionTrackNotFound { id: u32 },
    /// A clip-level edit of the clips of `layer` was refused; `error` names the clip by its index
    /// on the one-track flat project of the edit (its `track` is always 0): its index in the layer
    /// for the edits of the layer's own clips, its index on the row of the layer (each other layer
    /// of the track one bare clip, in order) for [`change_clip_flat`].
    Clip { layer: LayerId, error: FlatEditError },
    /// A clip-level edit of a clip of sound track `track` was refused; `error` names the clip by
    /// its index in the track (its `track` is always 0).
    AudioClip { track: usize, error: FlatEditError },
    /// A flat edit of what the project holds beside its tracks (markers, beats, motion tracks) was
    /// refused, see [`change_extras_flat`].
    Extras(FlatEditError),
    /// An edit of the flat view ([`LayerProject::apply_flat`]) has no faithful place on the layer
    /// project, so it is refused rather than written with a loss.
    ViewEdit { problem: String },
    /// The result has problems (see [`validate_layers`]).
    Invalid(Vec<LayerError>),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = |parent: &Option<LayerId>, track: &usize| match parent {
            Some(parent) => format!("group {parent}, track {track}"),
            None => format!("track {track}"),
        };
        match self {
            EditError::LayerNotFound { id } => write!(f, "layer {id}: no such layer"),
            EditError::TrackNotFound { parent, track } => write!(f, "{}: no such track", place(parent, track)),
            EditError::AudioTrackNotFound { track } => write!(f, "audio track {track}: no such track"),
            EditError::ClipNotFound { key } => write!(f, "layer {}, clip {}: no such clip", key.layer, key.clip),
            EditError::AudioClipNotFound { key } => write!(f, "audio track {}, clip {}: no such clip", key.track, key.clip),
            EditError::NotGroup { id } => write!(f, "layer {id}: not a group"),
            EditError::IsGroup { id } => write!(f, "layer {id}: a group holds layers, not clips"),
            EditError::WrongLayerKind { id, kind, source } => write!(f, "layer {id}: a {} layer does not take `{source}`", kind.name()),
            EditError::TrackLocked { parent, track } => write!(f, "{}: locked", place(parent, track)),
            EditError::Overlap { parent, track, id, start, end } => write!(f, "layer {id}: {start}..{end} overlaps another layer on {}", place(parent, track)),
            EditError::IntoItself { id, parent } => write!(f, "layer {id}: cannot go into group {parent}, which is itself or inside it"),
            EditError::NotSiblings { ids } => {
                let ids: Vec<String> = ids.iter().map(LayerId::to_string).collect();
                write!(f, "layers {}: not all under the same parent", ids.join(", "))
            }
            EditError::NothingToGroup => write!(f, "no layer to group, or a layer named twice"),
            EditError::TransitionInTheWay { id } => write!(f, "layer {id}: a transition touches it; remove the transition first"),
            EditError::UngroupRefused { id, field } => write!(f, "group {id}: its {field} cannot move onto its layers, so ungrouping would change the picture"),
            EditError::GroupRestacks { id, under } => write!(f, "layer {id}: grouping would put it under layer {under}, which sits on a track between and is not grouped; group that layer too or move it"),
            EditError::OutsideLayer { id, at } => write!(f, "layer {id}: {at} is not inside the layer"),
            EditError::OutsideClip { key, at } => write!(f, "layer {}, clip {}: {at} is not inside the clip", key.layer, key.clip),
            EditError::KeyframeNotFound { id, at } => write!(f, "layer {id}: no keyframe at {at}"),
            EditError::BadValue { id, field, problem } => write!(f, "layer {id}, {field}: {problem}"),
            EditError::NotFollowing { id } => write!(f, "layer {id}: follows no motion track"),
            EditError::BakePerspective { id } => write!(f, "layer {id}: a follow in perspective has no keyframes"),
            EditError::NoPose { id, at } => write!(f, "layer {id}: the follow has no pose at {at}"),
            EditError::BakeDistorts { id, at } => write!(f, "layer {id}: at {at} the follow stretches or skews the frame, which keyframes of position, scale and rotation cannot hold"),
            EditError::NotImage { key } => write!(f, "layer {}, clip {}: Ken Burns moves a still image", key.layer, key.clip),
            EditError::KenBurnsStrength { strength } => write!(f, "Ken Burns strength {strength} is not within 0..{MAX_KEN_BURNS_STRENGTH}"),
            EditError::MotionTrackNotFound { id } => write!(f, "motion track {id}: not found on the source of the clip"),
            EditError::Clip { layer, error } => write!(f, "layer {layer}: {error}"),
            EditError::AudioClip { track, error } => write!(f, "sound track {track}: {error}"),
            EditError::Extras(error) => write!(f, "{error}"),
            EditError::ViewEdit { problem } => write!(f, "the edit cannot be written onto the layers: {problem}"),
            EditError::Invalid(errors) => {
                let errors: Vec<String> = errors.iter().map(LayerError::to_string).collect();
                write!(f, "{}", errors.join("; "))
            }
        }
    }
}

impl std::error::Error for EditError {}

// ---------------------------------------------------------------------------------------------
// Finding layers.

/// Where a layer sits: its parent (`None` for the project), the track and the index in it, and
/// whether that track or a track of a group above it is locked (with the first locked place).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerPlace {
    pub parent: Option<LayerId>,
    pub track: usize,
    pub index: usize,
    locked: Option<(Option<LayerId>, usize)>,
}

impl LayerPlace {
    /// Whether the track of the layer, or one of a group above it, is locked.
    pub fn is_locked(&self) -> bool {
        self.locked.is_some()
    }
}

fn find_in(tracks: &[Track], id: LayerId, parent: Option<LayerId>, locked: Option<(Option<LayerId>, usize)>) -> Option<LayerPlace> {
    for (t, track) in tracks.iter().enumerate() {
        let locked = locked.or(track.locked.then_some((parent, t)));
        for (index, layer) in track.layers.iter().enumerate() {
            if layer.id == id {
                return Some(LayerPlace { parent, track: t, index, locked });
            }
            if let Some(found) = find_in(&layer.tracks, id, Some(layer.id), locked) {
                return Some(found);
            }
        }
    }
    None
}

/// Where layer `id` sits.
pub fn layer_place(project: &LayerProject, id: LayerId) -> Option<LayerPlace> {
    find_in(&project.tracks, id, None, None)
}

/// Layer `id`, wherever it is.
pub fn find_layer(project: &LayerProject, id: LayerId) -> Option<&Layer> {
    fn walk(tracks: &[Track], id: LayerId) -> Option<&Layer> {
        tracks.iter().flat_map(|track| &track.layers).find_map(|layer| if layer.id == id { Some(layer) } else { walk(&layer.tracks, id) })
    }
    walk(&project.tracks, id)
}

pub fn walk_mut(tracks: &mut [Track], id: LayerId) -> Option<&mut Layer> {
    for track in tracks.iter_mut() {
        for layer in track.layers.iter_mut() {
            if layer.id == id {
                return Some(layer);
            }
            if let Some(found) = walk_mut(&mut layer.tracks, id) {
                return Some(found);
            }
        }
    }
    None
}

fn layer_mut(project: &mut LayerProject, id: LayerId) -> Result<&mut Layer, EditError> {
    walk_mut(&mut project.tracks, id).ok_or(EditError::LayerNotFound { id })
}

fn layer_ref(project: &LayerProject, id: LayerId) -> Result<&Layer, EditError> {
    find_layer(project, id).ok_or(EditError::LayerNotFound { id })
}

/// The place of layer `id`, refused when it is locked.
fn writable(project: &LayerProject, id: LayerId) -> Result<LayerPlace, EditError> {
    let place = layer_place(project, id).ok_or(EditError::LayerNotFound { id })?;
    match place.locked {
        Some((parent, track)) => Err(EditError::TrackLocked { parent, track }),
        None => Ok(place),
    }
}

pub(crate) fn tracks_mut(project: &mut LayerProject, parent: Option<LayerId>) -> Result<&mut Vec<Track>, EditError> {
    match parent {
        None => Ok(&mut project.tracks),
        Some(id) => {
            let layer = layer_mut(project, id)?;
            if !layer.is_group() {
                return Err(EditError::NotGroup { id });
            }
            Ok(&mut layer.tracks)
        }
    }
}

/// Whether the tracks of `parent` may change: the parent itself is not on a locked track.
fn parent_writable(project: &LayerProject, parent: Option<LayerId>) -> Result<(), EditError> {
    if let Some(id) = parent {
        writable(project, id)?;
        if !layer_ref(project, id)?.is_group() {
            return Err(EditError::NotGroup { id });
        }
    }
    Ok(())
}

fn track_writable(project: &mut LayerProject, parent: Option<LayerId>, track: usize) -> Result<&mut Track, EditError> {
    let target = tracks_mut(project, parent)?.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?;
    if target.locked {
        return Err(EditError::TrackLocked { parent, track });
    }
    Ok(target)
}

/// The id after the largest in the project.
pub fn next_layer_id(project: &LayerProject) -> LayerId {
    LayerId(project.max_layer_id() + 1)
}

fn finish(mut project: LayerProject) -> Result<LayerProject, EditError> {
    grow_groups(&mut project)?;
    // An automatic stabilization zoom follows the settings, the source range and the track.
    let motion_tracks = project.motion_tracks.clone();
    project.for_each_clip_mut(|clip| crate::stabilize::refresh_zoom(clip, &motion_tracks));
    let errors = validate_layers(&project);
    if errors.is_empty() {
        Ok(project)
    } else {
        Err(EditError::Invalid(errors))
    }
}

/// The latest end of the layers of `tracks`. A layer whose end overflows is refused here, as the
/// validation does, instead of being skipped (which would leave its group too short for it).
fn latest_end(tracks: &[Track]) -> Result<Time, EditError> {
    let mut latest = Time::ZERO;
    for layer in tracks.iter().flat_map(|track| &track.layers) {
        let end = layer.end().ok_or_else(|| EditError::BadValue {
            id: layer.id,
            field: "duration".to_owned(),
            problem: "the end of the layer overflows".to_owned(),
        })?;
        latest = latest.max(end);
    }
    Ok(latest)
}

/// Grows every group whose layers now end past it (a layer moved or put into it late, a clip
/// grown inside), deepest first, with the ripple of [`fit_layer_to_clips`], so a layer always
/// lies inside its group (tạm, chờ user duyệt).
fn grow_groups(project: &mut LayerProject) -> Result<(), EditError> {
    fn groups(tracks: &[Track], out: &mut Vec<LayerId>) {
        for layer in tracks.iter().flat_map(|track| &track.layers).filter(|layer| layer.is_group()) {
            groups(&layer.tracks, out);
            out.push(layer.id);
        }
    }
    let mut ids = Vec::new();
    groups(&project.tracks, &mut ids);
    for id in ids {
        let needed = latest_end(&layer_ref(project, id)?.tracks)?;
        grow_layer_to(project, id, needed)?;
    }
    Ok(())
}

/// Puts `layer` into `track` in start order, refused when it overlaps a layer there.
fn insert_layer(track: &mut Track, layer: Layer, parent: Option<LayerId>, index: usize) -> Result<(), EditError> {
    let end = layer.end().unwrap_or(Time::MAX);
    if track.layers.iter().any(|other| other.start < end && other.end().unwrap_or(Time::MAX) > layer.start) {
        return Err(EditError::Overlap { parent, track: index, id: layer.id, start: layer.start, end });
    }
    let at = track.layers.partition_point(|other| other.start < layer.start);
    track.layers.insert(at, layer);
    Ok(())
}

/// Whether a transition of `track` touches layer `id` (after it, or after the layer before it).
fn touches_transition(track: &Track, id: LayerId) -> bool {
    let Some(at) = track.layers.iter().position(|layer| layer.id == id) else {
        return false;
    };
    let before = at.checked_sub(1).map(|i| track.layers[i].id);
    track.transitions.iter().any(|tr| tr.after_layer == id || Some(tr.after_layer) == before)
}

/// Takes layer `id` out of its track, with the transitions touching it.
fn take_layer(project: &mut LayerProject, place: LayerPlace) -> Result<Layer, EditError> {
    let track = &mut tracks_mut(project, place.parent)?[place.track];
    let layer = track.layers.remove(place.index);
    let before = place.index.checked_sub(1).map(|i| track.layers[i].id);
    track.transitions.retain(|tr| tr.after_layer != layer.id && Some(tr.after_layer) != before);
    Ok(layer)
}

/// Every layer id inside `layer` (not its own).
fn ids_inside(layer: &Layer, ids: &mut Vec<LayerId>) {
    for child in layer.tracks.iter().flat_map(|track| &track.layers) {
        ids.push(child.id);
        ids_inside(child, ids);
    }
}

// ---------------------------------------------------------------------------------------------
// Shifting time inside a layer.

fn shift_keys(keys: &mut [Keyframe], delta: Time) {
    for key in keys {
        key.at = key.at.saturating_add(delta);
    }
}

fn seconds(time: Time) -> f64 {
    time.ticks() as f64 / TICKS_PER_SECOND as f64
}

/// Shifts the keyframes and the path of `motion` by `delta`, for a layer of `length` whose start
/// moves by `-delta` while its motion keeps its place on the project. The path keeps its span.
pub(crate) fn shift_motion(motion: &mut LayerMotion, delta: Time, length: Time) {
    for keys in motion.keyframes.values_mut() {
        shift_keys(keys, delta);
    }
    if let Some(path) = motion.path.as_mut() {
        path.span = Some(path.local_time(0.0, seconds(length)).1);
        path.origin = path.local_time(0.0, 0.0).0 - seconds(delta);
    }
}

pub(crate) fn shift_effects(effects: &mut [Effect], delta: Time) {
    for effect in effects {
        for keys in effect.keyframes.values_mut() {
            shift_keys(keys, delta);
        }
    }
}

fn shift_content(content: &mut ClipContent, delta: Time) {
    for keys in content.keyframes.values_mut() {
        shift_keys(keys, delta);
    }
}

/// Moves everything inside `layer` by `delta` (its clips, its keyframes, its path, its child
/// layers), for a start that moves by `-delta`: what is inside keeps its place on the project.
fn shift_inside(layer: &mut Layer, delta: Time) {
    let length = layer.duration;
    shift_motion(&mut layer.motion, delta, length);
    shift_effects(&mut layer.effects, delta);
    for held in &mut layer.clips {
        held.clip.start = held.clip.start.saturating_add(delta);
    }
    for child in layer.tracks.iter_mut().flat_map(|track| &mut track.layers) {
        child.start = child.start.saturating_add(delta);
    }
}

// ---------------------------------------------------------------------------------------------
// The clips of a layer on a flat track.

/// Whether a layer of `kind` takes `clip` (the rule of [`TrackKind::accepts_clip`]; censor and
/// adjustment clips go in sticker layers, adjustment also in video layers).
pub fn kind_accepts(kind: LayerKind, clip: &Clip) -> bool {
    match kind {
        LayerKind::Video => TrackKind::Video.accepts_clip(clip),
        LayerKind::Sticker => clip.is_adjustment() || TrackKind::Sticker.accepts_clip(clip),
        LayerKind::Text | LayerKind::Subtitle => clip.is_text(),
        LayerKind::Group => false,
    }
}

/// A one-track flat project of the clips of `layer`, at their project times (`origin` is the
/// start of the layer), for the clip-level commands of [`crate::edit`].
fn clip_project(output: &Output, layer: &Layer) -> Project {
    let clips: Vec<Clip> = layer.clips.iter().map(|held| Clip { start: held.clip.start.saturating_add(layer.start), ..held.clip.clone() }).collect();
    let kind = [TrackKind::Video, TrackKind::Sticker, TrackKind::Text].into_iter().find(|kind| clips.iter().all(|clip| kind.accepts_clip(clip))).unwrap_or(TrackKind::Video);
    Project {
        version: SUPPORTED_VERSION,
        output: output.clone(),
        tracks: vec![FlatTrack { origin: Default::default(), kind, clips, transitions: layer.transitions.clone(), locked: false, hidden: false, subtitle: layer.subtitle.clone() }],
        markers: Vec::new(),
        beats: Default::default(),
        motion_tracks: Vec::new(),
        template: None,
        layer_origin: Default::default(),
    }
}

fn flat_key(clip: usize) -> FlatClipKey {
    FlatClipKey { track: 0, clip }
}

/// Puts the clips of `temp` back into `layer`, whose start is now `start`, with `contents` (one
/// per clip, in order).
fn clips_back(layer: &mut Layer, temp: Project, contents: Vec<ClipContent>) {
    let track = temp.tracks.into_iter().next().expect("a clip project has one track");
    debug_assert_eq!(track.clips.len(), contents.len());
    layer.clips = track.clips.into_iter().zip(contents).map(|(clip, content)| LayerClip { clip: Clip { start: clip.start.saturating_sub(layer.start), ..clip }, content }).collect();
    layer.transitions = track.transitions;
}

fn clip_error(layer: LayerId) -> impl Fn(FlatEditError) -> EditError {
    move |error| EditError::Clip { layer, error }
}

/// Whether `layer` holds one clip that fills it: dragging the edge of such a layer drags the
/// clip (user decision 11 of 2026-12-13).
fn one_filling_clip(layer: &Layer) -> bool {
    layer.clips.len() == 1 && layer.clips[0].clip.start == Time::ZERO && layer.clips[0].clip.duration == layer.duration
}

/// Grows layer `id` to hold its clips when one now ends past it, and moves the later layers of
/// its track by as much (ripple, user decision 12 of 2026-12-13). A layer never shrinks here.
/// The groups around it grow the same way when it now ends past them, so it stays inside.
fn fit_layer_to_clips(project: &mut LayerProject, id: LayerId) -> Result<(), EditError> {
    let end = {
        let layer = layer_ref(project, id)?;
        layer.clips.iter().filter_map(|held| held.clip.end()).max().unwrap_or(Time::ZERO)
    };
    grow_layer_to(project, id, end)
}

/// Grows layer `id` to last `end` (from its start) with the ripple of [`fit_layer_to_clips`], then
/// its parent group to hold it, up to the project.
fn grow_layer_to(project: &mut LayerProject, id: LayerId, end: Time) -> Result<(), EditError> {
    let place = layer_place(project, id).ok_or(EditError::LayerNotFound { id })?;
    let track = &mut tracks_mut(project, place.parent)?[place.track];
    let layer = &mut track.layers[place.index];
    if end <= layer.duration {
        return Ok(());
    }
    let grow = end.saturating_sub(layer.duration);
    let old_end = layer.end().unwrap_or(Time::MAX);
    layer.duration = end;
    for later in track.layers.iter_mut().skip(place.index + 1) {
        if later.start >= old_end {
            later.start = later.start.saturating_add(grow);
        }
    }
    let Some(group) = place.parent else { return Ok(()) };
    let needed = latest_end(tracks_of(project, Some(group))?)?;
    grow_layer_to(project, group, needed)
}

// ---------------------------------------------------------------------------------------------
// Tracks.

/// Adds an empty picture track on top of the tracks of `parent` (the project, or a group).
/// Returns the project and the index of the new track.
pub fn add_track(project: &LayerProject, parent: Option<LayerId>) -> Result<(LayerProject, usize), EditError> {
    parent_writable(project, parent)?;
    let mut next = project.clone();
    let tracks = tracks_mut(&mut next, parent)?;
    tracks.push(Track::default());
    let index = tracks.len() - 1;
    Ok((finish(next)?, index))
}

/// Removes track `track` of `parent` with every layer on it.
pub fn remove_track(project: &LayerProject, parent: Option<LayerId>, track: usize) -> Result<LayerProject, EditError> {
    parent_writable(project, parent)?;
    let mut next = project.clone();
    track_writable(&mut next, parent, track)?;
    tracks_mut(&mut next, parent)?.remove(track);
    finish(next)
}

/// Adds an empty sound track after the others. Returns the project and its index.
pub fn add_audio_track(project: &LayerProject) -> Result<(LayerProject, usize), EditError> {
    let mut next = project.clone();
    next.audio_tracks.push(AudioTrack::default());
    let index = next.audio_tracks.len() - 1;
    Ok((finish(next)?, index))
}

/// Writes into the `view_hint` of each track the row the flat view showed it on, `rows` being the
/// origins of the rows of that view in order, as [`LayerProject::apply_flat`] does, so a track
/// added after (which goes where its own hint says) leaves the others where they were.
pub fn pin_view_order(project: &LayerProject, rows: &[Option<crate::project::TrackRef>]) -> LayerProject {
    let mut next = project.clone();
    for (row, origin) in rows.iter().enumerate() {
        let hint = match *origin {
            Some(crate::project::TrackRef::Audio(index)) => next.audio_tracks.get_mut(index).map(|track| &mut track.view_hint),
            Some(crate::project::TrackRef::Picture { parent, index }) => tracks_mut(&mut next, parent).ok().and_then(|tracks| tracks.get_mut(index)).map(|track| &mut track.view_hint),
            None => None,
        };
        if let Some(hint) = hint {
            hint.position = Some(row);
        }
    }
    next
}

/// Removes sound track `track` with its clips.
pub fn remove_audio_track(project: &LayerProject, track: usize) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    let target = next.audio_tracks.get(track).ok_or(EditError::TrackNotFound { parent: None, track })?;
    if target.locked {
        return Err(EditError::TrackLocked { parent: None, track });
    }
    next.audio_tracks.remove(track);
    finish(next)
}

/// Mutes or unmutes sound track `track` (the view hides it).
pub fn set_audio_track_muted(project: &LayerProject, track: usize, muted: bool) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    next.audio_tracks.get_mut(track).ok_or(EditError::TrackNotFound { parent: None, track })?.muted = muted;
    finish(next)
}

/// Sets the output (size, frame rate, sound) of the project; refused when the project would not
/// validate with it.
pub fn set_output(project: &LayerProject, output: Output) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    next.output = output;
    finish(next)
}

/// Runs `change`, a flat edit of what the project holds beside its tracks (markers, the beats of
/// sources, motion tracks and their samples), on the flat view of the project, and takes them
/// back: the tracks and layers are not touched. The command sees the clips of the view (read only),
/// so its checks against them hold: a motion track a clip or layer still follows, the beats of a
/// source in use. An edit that would change a track (a flat edit of clips) is a mistake of the
/// caller and refused as [`EditError::ViewEdit`].
pub fn change_extras_flat(project: &LayerProject, change: impl FnOnce(&Project) -> Result<Project, FlatEditError>) -> Result<LayerProject, EditError> {
    let bare = project.to_flat();
    let after = change(&bare).map_err(EditError::Extras)?;
    // A flat command repairs the follows of the clips it sees; only a change past that is the
    // command's own.
    let mut kept = bare.clone();
    kept.repair_follows(&bare);
    // The automatic zoom of a stabilized clip follows its motion track, so it may change with it.
    kept.motion_tracks = after.motion_tracks.clone();
    kept.refresh_stabilize_zoom();
    if after.tracks != kept.tracks || after.output != bare.output || after.template != bare.template {
        return Err(EditError::ViewEdit { problem: "an edit of the markers, beats or motion tracks would change clips or layers (a follow, lock or region link to a motion track, for one); use the command of the layers".to_owned() });
    }
    let mut next = project.clone();
    (next.markers, next.beats, next.motion_tracks) = (after.markers, after.beats, after.motion_tracks);
    finish(next)
}

/// What [`change_links`] does to the links to one motion track.
#[derive(Clone, Copy)]
enum LinkChange {
    /// Sets their smoothing.
    Smooth(f64),
    /// Drops the follows, locks and effect region links.
    Drop,
}

/// Applies `change` to every follow, lock and effect region link to motion track `id`, of layers
/// and of their clips, at every depth.
fn change_links(tracks: &mut [Track], id: u32, change: LinkChange) {
    fn link(link: &mut crate::tracking::TrackLink, change: LinkChange) {
        if let LinkChange::Smooth(smooth) = change {
            link.smooth = smooth;
        }
    }
    fn drop_it(change: LinkChange) -> bool {
        matches!(change, LinkChange::Drop)
    }
    fn effects(effects: &mut [Effect], id: u32, change: LinkChange) {
        for region in effects.iter_mut().filter_map(|effect| effect.region.as_mut()) {
            if region.link.is_some_and(|known| known.track_id == id) {
                if drop_it(change) {
                    region.link = None;
                } else if let Some(known) = region.link.as_mut() {
                    link(known, change);
                }
            }
        }
    }
    for layer in tracks.iter_mut().flat_map(|track| &mut track.layers) {
        if layer.motion.follow.is_some_and(|follow| follow.link.track_id == id) {
            if drop_it(change) {
                layer.motion.follow = None;
            } else if let Some(follow) = layer.motion.follow.as_mut() {
                link(&mut follow.link, change);
            }
        }
        if layer.motion.lock.as_ref().is_some_and(|lock| lock.link.track_id == id) {
            if drop_it(change) {
                layer.motion.lock = None;
            } else if let Some(lock) = layer.motion.lock.as_mut() {
                link(&mut lock.link, change);
            }
        }
        effects(&mut layer.effects, id, change);
        for held in &mut layer.clips {
            let clip = &mut held.clip;
            if clip.follow.is_some_and(|follow| follow.link.track_id == id) {
                if drop_it(change) {
                    clip.follow = None;
                } else if let Some(follow) = clip.follow.as_mut() {
                    link(&mut follow.link, change);
                }
            }
            if clip.lock.as_ref().is_some_and(|lock| lock.link.track_id == id) {
                if drop_it(change) {
                    clip.lock = None;
                } else if let Some(lock) = clip.lock.as_mut() {
                    link(&mut lock.link, change);
                }
            }
            if drop_it(change) && clip.stabilize.is_some_and(|stabilize| stabilize.track_id == id) {
                clip.stabilize = None;
            }
            effects(&mut clip.effects, id, change);
        }
        change_links(&mut layer.tracks, id, change);
    }
}

/// Sets the smoothing of everything that follows motion track `id`, `smooth` seconds of source
/// time (0 is off): the follows and locks of layers and of their clips, and the effect regions of
/// layers and clips linked to it, at every depth. Like the flat [`crate::edit::set_track_smooth`],
/// it reaches locked tracks too, since it is a setting of the motion track. A value out of its
/// limits is refused by the validation of the links it is written on.
pub fn set_track_smooth(project: &LayerProject, id: u32, smooth: f64) -> Result<LayerProject, EditError> {
    if !project.motion_tracks.iter().any(|track| track.id == id) {
        return Err(EditError::MotionTrackNotFound { id });
    }
    let mut next = project.clone();
    change_links(&mut next.tracks, id, LinkChange::Smooth(smooth));
    finish(next)
}

/// Removes motion track `id`; what followed it stays where it was placed: the follows, locks and
/// effect region links to it are dropped, as the flat [`crate::edit::remove_motion_track`] drops
/// them, on locked tracks too.
pub fn remove_motion_track(project: &LayerProject, id: u32) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    let index = next.motion_tracks.iter().position(|track| track.id == id).ok_or(EditError::MotionTrackNotFound { id })?;
    next.motion_tracks.remove(index);
    change_links(&mut next.tracks, id, LinkChange::Drop);
    finish(next)
}

/// Locks or unlocks track `track` of `parent`. Allowed on a locked track.
pub fn set_track_locked(project: &LayerProject, parent: Option<LayerId>, track: usize, locked: bool) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    tracks_mut(&mut next, parent)?.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?.locked = locked;
    finish(next)
}

/// Hides or shows track `track` of `parent`.
pub fn set_track_hidden(project: &LayerProject, parent: Option<LayerId>, track: usize, hidden: bool) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    tracks_mut(&mut next, parent)?.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?.hidden = hidden;
    finish(next)
}

// ---------------------------------------------------------------------------------------------
// Layers.

/// Adds an empty layer of `kind` on track `track` of `parent` from `start` for `duration`. A text
/// layer fits its frame to its text (`auto_size`). Returns the project and the new layer's id.
pub fn add_layer(project: &LayerProject, kind: LayerKind, parent: Option<LayerId>, track: usize, start: Time, duration: Time) -> Result<(LayerProject, LayerId), EditError> {
    parent_writable(project, parent)?;
    let id = next_layer_id(project);
    let mut layer = Layer::new(id, kind, start, duration);
    // Content pushes the frame by default on text and subtitle layers, not on pictures (user
    // chốt 2026-12-19).
    layer.frame.auto_size = matches!(kind, LayerKind::Text | LayerKind::Subtitle);
    let mut next = project.clone();
    insert_layer(track_writable(&mut next, parent, track)?, layer, parent, track)?;
    Ok((finish(next)?, id))
}

/// Adds a layer of `kind` wrapping `clip` on track `track` of `parent`: the layer starts where the
/// clip starts (`clip.start` is a time of the parent) and lasts as long. Video and image layers
/// fill the parent frame and show the whole source (`fit: contain`); a sticker layer gets the
/// shape of its source (`source_aspect`, width over height) at the width of the parent frame; a
/// text layer fits its frame to its text (user decision 1 of 2026-12-13).
pub fn add_clip_layer(project: &LayerProject, kind: LayerKind, parent: Option<LayerId>, track: usize, clip: Clip, source_aspect: Option<f64>) -> Result<(LayerProject, LayerId), EditError> {
    parent_writable(project, parent)?;
    let id = next_layer_id(project);
    if !kind_accepts(kind, &clip) {
        return Err(EditError::WrongLayerKind { id, kind, source: clip.source.clone() });
    }
    let mut layer = Layer::new(id, kind, clip.start, clip.duration);
    let mut content = ClipContent { fit: ContentFit::Contain, ..ClipContent::default() };
    match kind {
        LayerKind::Sticker => {
            layer.frame.aspect = source_aspect.filter(|aspect| aspect.is_finite() && *aspect > 0.0);
        }
        LayerKind::Text => {
            layer.frame.auto_size = true;
            content.fit = ContentFit::Cover;
        }
        _ => {}
    }
    layer.clips.push(LayerClip { clip: Clip { start: Time::ZERO, ..clip }, content });
    let mut next = project.clone();
    insert_layer(track_writable(&mut next, parent, track)?, layer, parent, track)?;
    Ok((finish(next)?, id))
}

/// Adds an empty picture track on top of the project for a new row of `kind` of the flat view at
/// row `position`, which the row keeps while it is empty (`view_hint`). Returns the project and
/// the index of the new track. The track always goes on top: `position` is only where the view
/// shows it, so a caller adding a row between others first pins the rows shown now
/// ([`pin_view_order`]), else the other rows could move in the view.
pub fn add_view_track(project: &LayerProject, kind: TrackKind, position: usize) -> Result<(LayerProject, usize), EditError> {
    let mut next = project.clone();
    next.tracks.push(Track { view_hint: crate::layer::ViewHint { position: Some(position), kind: Some(kind), subtitle: None }, ..Track::default() });
    let index = next.tracks.len() - 1;
    Ok((finish(next)?, index))
}

/// Adds `clip` of the flat model (`clip.start` a time of `parent`), as an edit of a row of `row`
/// kind of the flat view adds it, as a new layer wrapping it on track `track` of `parent`. The
/// layer kind follows the clip (censor and adjustment regions are sticker layers, text is a text
/// layer), else the row. The place of the clip (placement, rotation, its keyframes, path, lock)
/// becomes the motion of the layer, crop and opacity its content, as the flat view writes them
/// back. As [`add_clip_layer`]: a sticker takes the shape of its source (`source_aspect`), a
/// censor the shape of its box, a text layer fits its frame to its text; the anchor is the
/// middle (user chốt 2026-12-19). A clip with a follow is refused: a follow names a layer, so it is
/// set on the new layer ([`set_layer_follow`]). Returns the project and the new layer's id.
pub fn add_flat_clip(project: &LayerProject, parent: Option<LayerId>, track: usize, clip: Clip, row: TrackKind, source_aspect: Option<f64>) -> Result<(LayerProject, LayerId), EditError> {
    parent_writable(project, parent)?;
    let id = next_layer_id(project);
    if clip.follow.is_some() {
        return Err(EditError::ViewEdit { problem: format!("a new clip of {} comes with a follow; set it on its layer", clip.source) });
    }
    let kind = match row {
        _ if clip.is_censor() || clip.is_adjustment() => LayerKind::Sticker,
        _ if clip.is_text() => LayerKind::Text,
        TrackKind::Sticker => LayerKind::Sticker,
        TrackKind::Text => LayerKind::Text,
        TrackKind::Video | TrackKind::Audio => LayerKind::Video,
    };
    if !kind_accepts(kind, &clip) {
        return Err(EditError::WrongLayerKind { id, kind, source: clip.source.clone() });
    }
    let mut layer = crate::layer::layer_of_flat_clip(id, kind, &Clip { origin: ClipOrigin::default(), ..clip.clone() }, |_| None).map_err(|error| EditError::Invalid(vec![error]))?;
    match kind {
        LayerKind::Sticker if !clip.is_censor() && !clip.is_adjustment() => {
            layer.frame.aspect = source_aspect.filter(|aspect| aspect.is_finite() && *aspect > 0.0);
        }
        LayerKind::Text => {
            layer.frame.auto_size = true;
            // With `auto_size` the text keeps its natural size and `fit` has no effect (LayerRules);
            // it gets the fit of a new text layer of [`add_clip_layer`], which shows once the
            // user turns `auto_size` off.
            if let Some(held) = layer.clips.first_mut() {
                held.content.fit = ContentFit::Cover;
            }
        }
        _ => {}
    }
    let mut next = project.clone();
    insert_layer(track_writable(&mut next, parent, track)?, layer, parent, track)?;
    Ok((finish(next)?, id))
}

/// A cue of a subtitle layer from `clip` of the flat model: its place, crop, follow, lock and
/// motion are left out, since the subtitle layer places its cues (as [`LayerProject::apply_flat`]).
fn subtitle_cue(clip: &Clip, start: Time) -> Clip {
    let mut cue = Clip { origin: ClipOrigin::default(), start, ..clip.clone() };
    (cue.placement, cue.crop, cue.follow, cue.lock) = (None, None, None, None);
    cue.motion = Default::default();
    cue
}

/// Adds `clips` (texts, times of the project, not overlapping) as the cues of a new subtitle layer
/// of `subtitle` on a new picture track on top of the project, shown as a text row of the flat
/// view at row `position` (`view_hint`). The layer lasts from the first cue to the end of the last;
/// its frame is pushed out by the largest cue (`auto_size`), anchored at the middle, and the middle
/// sits at `anchor_y` of the frame of the project (user chốt 2026-12-19). Returns the project, the
/// index of the new track and the id of the layer.
pub fn add_subtitle_layer(project: &LayerProject, subtitle: crate::project::SubtitleTrack, mut clips: Vec<Clip>, position: usize, anchor_y: f64) -> Result<(LayerProject, usize, LayerId), EditError> {
    let id = next_layer_id(project);
    if let Some(clip) = clips.iter().find(|clip| !clip.is_text()) {
        return Err(EditError::WrongLayerKind { id, kind: LayerKind::Subtitle, source: clip.source.clone() });
    }
    clips.sort_by_key(|clip| clip.start);
    let start = clips.first().map_or(Time::ZERO, |clip| clip.start);
    let end = clips.iter().filter_map(Clip::end).max().unwrap_or(start);
    let mut layer = new_subtitle_layer(id, subtitle.clone(), start, end.saturating_sub(start), anchor_y);
    layer.clips = clips.iter().map(|clip| LayerClip::new(subtitle_cue(clip, clip.start.saturating_sub(start)))).collect();
    let (mut next, track) = add_view_track(project, TrackKind::Text, position)?;
    next.tracks[track].view_hint.subtitle = Some(subtitle);
    insert_layer(&mut next.tracks[track], layer, None, track)?;
    Ok((finish(next)?, track, id))
}

/// A subtitle layer of `subtitle` with no cues yet, from `start` for `duration` (at least a tick):
/// its frame pushed out by the largest cue (`auto_size`), anchored at the middle, the middle at
/// `anchor_y` of the frame of its parent (user chốt 2026-12-19).
fn new_subtitle_layer(id: LayerId, subtitle: crate::project::SubtitleTrack, start: Time, duration: Time, anchor_y: f64) -> Layer {
    let mut layer = Layer::new(id, LayerKind::Subtitle, start, duration.max(Time::from_ticks(1)));
    layer.subtitle = Some(subtitle);
    layer.frame = LayerFrame { auto_size: true, ..LayerFrame::default() };
    layer.motion.y = anchor_y;
    layer
}

/// Adds `clips` (texts, times of `parent`) as cues of the subtitle layer on track `track` of
/// `parent`, which grows to hold them; with no subtitle layer there, a new one of the subtitle
/// style the row shows (`view_hint`), made as [`add_subtitle_layer`] makes it with its middle at
/// `anchor_y`. Returns the project and the id of the subtitle layer.
pub fn add_subtitle_cues(project: &LayerProject, parent: Option<LayerId>, track: usize, clips: Vec<Clip>, anchor_y: f64) -> Result<(LayerProject, LayerId), EditError> {
    parent_writable(project, parent)?;
    let fresh = next_layer_id(project);
    if let Some(clip) = clips.iter().find(|clip| !clip.is_text()) {
        return Err(EditError::WrongLayerKind { id: fresh, kind: LayerKind::Subtitle, source: clip.source.clone() });
    }
    let mut next = project.clone();
    let row = track_writable(&mut next, parent, track)?;
    let id = match row.layers.iter().find(|layer| layer.kind == LayerKind::Subtitle) {
        Some(layer) => layer.id,
        None => {
            let subtitle = row.view_hint.subtitle.clone().ok_or_else(|| EditError::ViewEdit { problem: format!("track {track} holds no subtitle layer and is not a subtitle row") })?;
            let start = clips.iter().map(|clip| clip.start).min().unwrap_or(Time::ZERO);
            let layer = new_subtitle_layer(fresh, subtitle, start, Time::ZERO, anchor_y);
            insert_layer(row, layer, parent, track)?;
            fresh
        }
    };
    let layer = row.layers.iter_mut().find(|layer| layer.id == id).expect("found above");
    for clip in &clips {
        if clip.start < layer.start {
            let delta = layer.start.saturating_sub(clip.start);
            // The cues, keyframes and effects keep their place on the project.
            shift_inside(layer, delta);
            layer.duration = layer.duration.saturating_add(delta);
            layer.start = clip.start;
        }
        let cue = subtitle_cue(clip, clip.start.saturating_sub(layer.start));
        if let Some(end) = cue.end() {
            layer.duration = layer.duration.max(end);
        }
        layer.clips.push(LayerClip::new(cue));
    }
    layer.clips.sort_by_key(|held| held.clip.start);
    row.layers.sort_by_key(|layer| layer.start);
    Ok((finish(next)?, id))
}

/// Removes layer `id` (a group with everything in it) and the transitions touching it.
pub fn remove_layer(project: &LayerProject, id: LayerId) -> Result<LayerProject, EditError> {
    let place = writable(project, id)?;
    let mut next = project.clone();
    take_layer(&mut next, place)?;
    finish(next)
}

/// Moves layer `id`, keeping its times, onto track `track` of `parent` (the project or a group,
/// at any depth). A group cannot go into itself. Refused when a transition touches the layer.
pub fn move_layer(project: &LayerProject, id: LayerId, parent: Option<LayerId>, track: usize) -> Result<LayerProject, EditError> {
    let place = writable(project, id)?;
    if let Some(target) = parent {
        let mut inside = vec![id];
        ids_inside(layer_ref(project, id)?, &mut inside);
        if inside.contains(&target) {
            return Err(EditError::IntoItself { id, parent: target });
        }
    }
    parent_writable(project, parent)?;
    if touches_transition(&tracks_of(project, place.parent)?[place.track], id) {
        return Err(EditError::TransitionInTheWay { id });
    }
    let mut next = project.clone();
    let layer = take_layer(&mut next, place)?;
    insert_layer(track_writable(&mut next, parent, track)?, layer, parent, track)?;
    finish(next)
}

/// The tracks of `parent` (the project, or a group), `None` when there is no such group.
pub fn find_parent_tracks(project: &LayerProject, parent: Option<LayerId>) -> Option<&[Track]> {
    tracks_of(project, parent).ok().map(Vec::as_slice)
}

fn tracks_of(project: &LayerProject, parent: Option<LayerId>) -> Result<&Vec<Track>, EditError> {
    match parent {
        None => Ok(&project.tracks),
        Some(id) => Ok(&layer_ref(project, id)?.tracks),
    }
}

/// Moves layer `id` to start at `start` (a time of its parent), on track `track` of the same
/// parent when given. Everything inside moves with it, as its times count from its start.
/// Refused when a transition touches the layer.
pub fn move_layer_time(project: &LayerProject, id: LayerId, start: Time, track: Option<usize>) -> Result<LayerProject, EditError> {
    let place = writable(project, id)?;
    let layer = layer_ref(project, id)?;
    let to_track = track.unwrap_or(place.track);
    if layer.start == start && to_track == place.track {
        return Ok(project.clone());
    }
    if touches_transition(&tracks_of(project, place.parent)?[place.track], id) {
        return Err(EditError::TransitionInTheWay { id });
    }
    let mut next = project.clone();
    let mut layer = take_layer(&mut next, place)?;
    layer.start = start;
    insert_layer(track_writable(&mut next, place.parent, to_track)?, layer, place.parent, to_track)?;
    finish(next)
}

/// Moves layer `id` (not a group) onto track `track` of `parent` at `start` (a time of that
/// parent), dropping the transitions touching it, as the flat timeline did with a clip moved to
/// another track. Refused when the layer would overlap another one there.
pub fn move_layer_to(project: &LayerProject, id: LayerId, parent: Option<LayerId>, track: usize, start: Time) -> Result<LayerProject, EditError> {
    let place = writable(project, id)?;
    if layer_ref(project, id)?.is_group() {
        return Err(EditError::IsGroup { id });
    }
    parent_writable(project, parent)?;
    let mut next = project.clone();
    let mut layer = take_layer(&mut next, place)?;
    layer.start = start;
    insert_layer(track_writable(&mut next, parent, track)?, layer, parent, track)?;
    finish(next)
}

/// Gives the subtitle layers of track `track` of `parent` the subtitle style `subtitle`, and the
/// track the same view hint (so a track of subtitles shows it in the flat view).
pub fn set_track_subtitle(project: &LayerProject, parent: Option<LayerId>, track: usize, subtitle: Option<crate::project::SubtitleTrack>) -> Result<LayerProject, EditError> {
    parent_writable(project, parent)?;
    let mut next = project.clone();
    let row = track_writable(&mut next, parent, track)?;
    for layer in row.layers.iter_mut().filter(|layer| layer.kind == LayerKind::Subtitle) {
        layer.subtitle = subtitle.clone();
    }
    row.view_hint.subtitle = subtitle;
    finish(next)
}

/// Changes one layer by `change`, refused when it is locked.
fn change_layer(project: &LayerProject, id: LayerId, change: impl FnOnce(&mut Layer) -> Result<(), EditError>) -> Result<LayerProject, EditError> {
    writable(project, id)?;
    let mut next = project.clone();
    change(layer_mut(&mut next, id)?)?;
    finish(next)
}

/// Sets the frame of layer `id`.
pub fn set_layer_frame(project: &LayerProject, id: LayerId, frame: LayerFrame) -> Result<LayerProject, EditError> {
    change_layer(project, id, |layer| {
        layer.frame = frame;
        Ok(())
    })
}

/// Sets the whole motion of layer `id` (position, scale, turn, skew, anchor, opacity, keyframes,
/// path, follow and lock).
pub fn set_layer_motion(project: &LayerProject, id: LayerId, motion: LayerMotion) -> Result<LayerProject, EditError> {
    change_layer(project, id, |layer| {
        layer.motion = motion;
        Ok(())
    })
}

/// The size in pixels of the frame layer `id` sits in: the output, or the frame of its group at
/// scale 1 (through every group around it), with the pictures of the project measured in
/// `sources`. `None` for a layer not in the project.
pub fn parent_pixels(project: &LayerProject, id: LayerId, sources: &crate::layer_render::SourceAspects) -> Option<[f64; 2]> {
    let output = [f64::from(project.output.width), f64::from(project.output.height)];
    match layer_place(project, id)?.parent {
        None => Some(output),
        Some(group) => {
            let around = parent_pixels(project, group, sources)?;
            Some(crate::layer_render::frame_size(find_layer(project, group)?, around, sources))
        }
    }
}

/// The motion properties that turn the frame around its anchor, whose keyframes make the shift of
/// a new anchor change over time.
const TURNING: [LayerProperty; 4] = [LayerProperty::Scale, LayerProperty::Rotation, LayerProperty::SkewX, LayerProperty::SkewY];

/// Moves the anchor of layer `id` to `anchor` (in the 0..1 space of its frame) without moving the
/// frame on screen: `x`, `y` move by where the new anchor is from the old one, through the scale,
/// skew and turn of the layer (user chốt 2026-12-19), in one step.
///
/// With keyframes of scale, turn or skew the shift changes over time: every keyframe of X and Y
/// moves by the shift at its own time, and X and Y get a keyframe (the value they had, with the
/// easing of the keyframe found there) at every time one of those has a keyframe, so the frame
/// stays put at every keyframe; between keyframes it may drift a little, as the turn is not
/// linear (tạm, chờ user duyệt). A path that scales, skews or turns the frame makes the shift
/// follow its equations, which no keyframe can carry: refused, as is an anchor that is not finite
/// or too far from the frame (by the checks). `sources`: the pictures of the project measured,
/// for the size of a frame its content pushes out.
pub fn set_layer_anchor(project: &LayerProject, id: LayerId, anchor: [f64; 2], sources: &crate::layer_render::SourceAspects) -> Result<LayerProject, EditError> {
    let parent = parent_pixels(project, id, sources).ok_or(EditError::LayerNotFound { id })?;
    change_layer(project, id, |layer| {
        if anchor == layer.motion.anchor {
            return Ok(());
        }
        if let Some(path) = &layer.motion.path {
            let turned = [("rotation", &path.rotation), ("scale_x", &path.scale_x), ("scale_y", &path.scale_y), ("skew_x", &path.skew_x), ("skew_y", &path.skew_y)];
            if let Some((field, _)) = turned.iter().find(|(_, equation)| equation.is_some()) {
                return Err(EditError::BadValue { id, field: "motion.anchor".into(), problem: format!("the path turns the frame with its {field} equation, so the frame cannot be kept in place by moving x and y; take that equation off first") });
            }
        }
        let [w, h] = crate::layer_render::frame_size(layer, parent, sources);
        let motion = &layer.motion;
        let offset = [(anchor[0] - motion.anchor[0]) * w, (anchor[1] - motion.anchor[1]) * h];
        let value = |motion: &LayerMotion, property: LayerProperty, still: f64, at: Option<Time>| at.and_then(|at| motion.keyframes.get(&property).and_then(|keys| sample_keyframes(keys, at))).unwrap_or(still);
        // The shift of x, y in parts of the parent at `at` (`None`: the static values).
        let shift = |motion: &LayerMotion, at: Option<Time>| {
            let scale = value(motion, LayerProperty::Scale, motion.scale, at);
            let (dx, dy) = (offset[0] * scale, offset[1] * scale);
            let (kx, ky) = (value(motion, LayerProperty::SkewX, motion.skew_x, at).to_radians().tan(), value(motion, LayerProperty::SkewY, motion.skew_y, at).to_radians().tan());
            let (dx, dy) = (dx + kx * dy, ky * dx + dy);
            let (sine, cosine) = value(motion, LayerProperty::Rotation, motion.rotation, at).to_radians().sin_cos();
            // Not finite (a bad anchor): x, y fail the checks with the anchor, never skipped.
            [(cosine * dx - sine * dy) / parent[0], (sine * dx + cosine * dy) / parent[1]]
        };
        let turning = TURNING.iter().any(|property| motion.keyframes.get(property).is_some_and(|keys| !keys.is_empty()));
        // The times X and Y need a keyframe at: theirs, and those of the turning properties.
        let mut times: Vec<(Time, Easing)> = Vec::new();
        if turning {
            for property in [LayerProperty::X, LayerProperty::Y].iter().chain(&TURNING) {
                for key in motion.keyframes.get(property).into_iter().flatten() {
                    if !times.iter().any(|(at, _)| *at == key.at) {
                        times.push((key.at, key.easing));
                    }
                }
            }
            times.sort_by_key(|(at, _)| *at);
        }
        let still = shift(motion, None);
        let mut next = motion.keyframes.clone();
        for (axis, property, base) in [(0, LayerProperty::X, motion.x), (1, LayerProperty::Y, motion.y)] {
            let keys = motion.keyframes.get(&property).cloned().unwrap_or_default();
            let moved: Vec<Keyframe> = if turning {
                times
                    .iter()
                    .map(|(at, easing)| {
                        let own = keys.iter().find(|key| key.at == *at);
                        let start = own.map_or_else(|| sample_keyframes(&keys, *at).unwrap_or(base), |key| key.value);
                        Keyframe { at: *at, value: start + shift(motion, Some(*at))[axis], easing: own.map_or(*easing, |key| key.easing) }
                    })
                    .collect()
            } else {
                keys.iter().map(|key| Keyframe { value: key.value + still[axis], ..*key }).collect()
            };
            if !moved.is_empty() {
                next.insert(property, moved);
            }
        }
        let motion = &mut layer.motion;
        motion.keyframes = next;
        motion.x += still[0];
        motion.y += still[1];
        motion.anchor = anchor;
        Ok(())
    })
}

/// Sets the effects of layer `id`, drawn on the composed picture of the layer.
pub fn set_layer_effects(project: &LayerProject, id: LayerId, effects: Vec<Effect>) -> Result<LayerProject, EditError> {
    change_layer(project, id, |layer| {
        layer.effects = effects;
        Ok(())
    })
}

/// Sets `value` of `property` of layer `id` at `at` (from the start of the layer, inside it),
/// replacing a keyframe there. `easing` of `None` keeps the easing of the one replaced.
pub fn set_layer_keyframe(project: &LayerProject, id: LayerId, property: LayerProperty, at: Time, value: f64, easing: Option<Easing>) -> Result<LayerProject, EditError> {
    change_layer(project, id, |layer| {
        if at < Time::ZERO || at >= layer.duration {
            return Err(EditError::OutsideLayer { id, at });
        }
        if !property.accepts(value) {
            return Err(EditError::BadValue { id, field: format!("motion.keyframes.{}", property.name()), problem: format!("{value} is out of its limits") });
        }
        upsert_keyframe(layer.motion.keyframes.entry(property).or_default(), at, value, easing);
        Ok(())
    })
}

/// Removes the keyframe of `property` of layer `id` at `at`.
pub fn remove_layer_keyframe(project: &LayerProject, id: LayerId, property: LayerProperty, at: Time) -> Result<LayerProject, EditError> {
    change_layer(project, id, |layer| {
        let keys = layer.motion.keyframes.get_mut(&property).ok_or(EditError::KeyframeNotFound { id, at })?;
        let index = keys.iter().position(|key| key.at == at).ok_or(EditError::KeyframeNotFound { id, at })?;
        keys.remove(index);
        if keys.is_empty() {
            layer.motion.keyframes.remove(&property);
        }
        Ok(())
    })
}

/// Sets or clears the motion path of layer `id`.
pub fn set_layer_path(project: &LayerProject, id: LayerId, path: Option<MotionPath>) -> Result<LayerProject, EditError> {
    change_layer(project, id, |layer| {
        layer.motion.path = path;
        Ok(())
    })
}

/// Sets or clears the follow of layer `id`; a follow takes the place of a lock.
pub fn set_layer_follow(project: &LayerProject, id: LayerId, follow: Option<LayerFollow>) -> Result<LayerProject, EditError> {
    if let Some(follow) = &follow {
        layer_ref(project, follow.ref_layer)?;
    }
    change_layer(project, id, |layer| {
        if follow.is_some() {
            layer.motion.lock = None;
        }
        layer.motion.follow = follow;
        Ok(())
    })
}

/// Sets or clears the lock of layer `id`; a lock takes the place of a follow. A lock is checked as
/// [`Project::lock_problem`] checks one on a clip: a valid link and zoom, an existing motion track
/// of the source of every clip of the layer (a group has none), and a planar track for a lock in
/// perspective. A refusal is [`EditError::Invalid`] naming `motion.lock`.
pub fn set_layer_lock(project: &LayerProject, id: LayerId, lock: Option<TrackLock>) -> Result<LayerProject, EditError> {
    if let Some(lock) = &lock {
        if let Some(problem) = layer_lock_problem(project, layer_ref(project, id)?, lock) {
            return Err(EditError::Invalid(vec![LayerError::Layer { id, field: "motion.lock".to_owned(), problem }]));
        }
    }
    change_layer(project, id, |layer| {
        if lock.is_some() {
            layer.motion.follow = None;
        }
        layer.motion.lock = lock;
        Ok(())
    })
}

/// Why `lock` cannot sit on `layer`, see [`set_layer_lock`].
fn layer_lock_problem(project: &LayerProject, layer: &Layer, lock: &TrackLock) -> Option<String> {
    if let Some(problem) = lock.link.problem() {
        return Some(problem);
    }
    if !(lock.zoom.is_finite() && (crate::tracking::MIN_LOCK_ZOOM..=crate::tracking::MAX_LOCK_ZOOM).contains(&lock.zoom)) {
        return Some(format!("zoom {} not from {} to {}", lock.zoom, crate::tracking::MIN_LOCK_ZOOM, crate::tracking::MAX_LOCK_ZOOM));
    }
    let Some(motion) = project.motion_tracks.iter().find(|track| track.id == lock.link.track_id) else {
        return Some(format!("no motion track {}", lock.link.track_id));
    };
    if layer.is_group() {
        return Some("a group has no source to lock to a motion track".to_owned());
    }
    if let Some(other) = layer.clips.iter().find(|held| held.clip.source != motion.media_path) {
        return Some(format!("motion track {} is of {}, not of the clip's source {}", lock.link.track_id, motion.media_path, other.clip.source));
    }
    if lock.perspective && !motion.is_planar() {
        return Some(format!("motion track {} has no four corners, and a lock in perspective needs a planar track", lock.link.track_id));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Clips in layers.

fn held_mut(layer: &mut Layer, key: ClipKey) -> Result<&mut LayerClip, EditError> {
    if layer.is_group() {
        return Err(EditError::IsGroup { id: key.layer });
    }
    layer.clips.get_mut(key.clip).ok_or(EditError::ClipNotFound { key })
}

/// Adds `clip` (its start counts from the start of the layer) to layer `id`, which must take its
/// source. A clip that ends past the layer grows it, and the later layers of the track move by as
/// much. The clip keeps the default content (`cover`).
pub fn add_clip(project: &LayerProject, id: LayerId, clip: Clip) -> Result<LayerProject, EditError> {
    writable(project, id)?;
    let mut next = project.clone();
    let layer = layer_mut(&mut next, id)?;
    if layer.is_group() {
        return Err(EditError::IsGroup { id });
    }
    if !kind_accepts(layer.kind, &clip) {
        return Err(EditError::WrongLayerKind { id, kind: layer.kind, source: clip.source.clone() });
    }
    let at = layer.clips.partition_point(|held| held.clip.start < clip.start);
    layer.clips.insert(at, LayerClip::new(clip));
    for transition in &mut layer.transitions {
        if transition.after_clip >= at {
            transition.after_clip += 1;
        }
    }
    fit_layer_to_clips(&mut next, id)?;
    finish(next)
}

/// Removes clip `key` and the transitions touching it. The layer keeps its time.
pub fn remove_clip(project: &LayerProject, key: ClipKey) -> Result<LayerProject, EditError> {
    writable(project, key.layer)?;
    let mut next = project.clone();
    let layer = layer_mut(&mut next, key.layer)?;
    held_mut(layer, key)?;
    layer.clips.remove(key.clip);
    layer.transitions.retain(|tr| tr.after_clip != key.clip && tr.after_clip + 1 != key.clip);
    for transition in &mut layer.transitions {
        if transition.after_clip > key.clip {
            transition.after_clip -= 1;
        }
    }
    finish(next)
}

/// Sets the content of clip `key`: fit, pan, zoom, turn, crop of the source, opacity, keyframes.
/// A clip moved to another layer keeps its content and sits by the frame of its new layer.
pub fn set_clip_content(project: &LayerProject, key: ClipKey, content: ClipContent) -> Result<LayerProject, EditError> {
    change_layer(project, key.layer, |layer| {
        held_mut(layer, key)?.content = content;
        Ok(())
    })
}

/// Sets `value` of `property` of the content of clip `key` at `at` (from the start of the clip,
/// inside it), replacing a keyframe there.
pub fn set_content_keyframe(project: &LayerProject, key: ClipKey, property: ContentProperty, at: Time, value: f64, easing: Option<Easing>) -> Result<LayerProject, EditError> {
    change_layer(project, key.layer, |layer| {
        let held = held_mut(layer, key)?;
        if at < Time::ZERO || at >= held.clip.duration {
            return Err(EditError::OutsideClip { key, at });
        }
        if !property.accepts(value) {
            return Err(EditError::BadValue { id: key.layer, field: format!("clips[{}].content.keyframes.{}", key.clip, property.name()), problem: format!("{value} is out of its limits") });
        }
        upsert_keyframe(held.content.keyframes.entry(property).or_default(), at, value, easing);
        Ok(())
    })
}

/// Removes the keyframe of `property` of the content of clip `key` at `at`.
pub fn remove_content_keyframe(project: &LayerProject, key: ClipKey, property: ContentProperty, at: Time) -> Result<LayerProject, EditError> {
    change_layer(project, key.layer, |layer| {
        let held = held_mut(layer, key)?;
        let keys = held.content.keyframes.get_mut(&property).ok_or(EditError::KeyframeNotFound { id: key.layer, at })?;
        let index = keys.iter().position(|k| k.at == at).ok_or(EditError::KeyframeNotFound { id: key.layer, at })?;
        keys.remove(index);
        if keys.is_empty() {
            held.content.keyframes.remove(&property);
        }
        Ok(())
    })
}

/// Changes the speed of clip `key` (through [`crate::edit::set_speed`]). A clip that now lasts
/// past its layer grows the layer, and the later layers of the track move by as much (ripple,
/// user decision 12 of 2026-12-13).
pub fn set_clip_speed(project: &LayerProject, key: ClipKey, speed: f64) -> Result<LayerProject, EditError> {
    writable(project, key.layer)?;
    let layer = layer_ref(project, key.layer)?;
    if layer.is_group() {
        return Err(EditError::IsGroup { id: key.layer });
    }
    if key.clip >= layer.clips.len() {
        return Err(EditError::ClipNotFound { key });
    }
    let temp = clip_project(&project.output, layer);
    let temp = crate::edit::set_speed(&temp, flat_key(key.clip), speed).map_err(clip_error(key.layer))?;
    let contents = layer.clips.iter().map(|held| held.content.clone()).collect();
    let mut next = project.clone();
    clips_back(layer_mut(&mut next, key.layer)?, temp, contents);
    fit_layer_to_clips(&mut next, key.layer)?;
    finish(next)
}

/// Runs `change`, an edit of the flat model on one clip, on clip `key` of its layer, as the flat
/// timeline did: the clips of the layer are laid on a one-track flat project at their project
/// times, between the other layers of its track (each a bare clip of the span of the layer)
/// and with the transitions of the layer and those joining it to its neighbours, plus the
/// project's markers, beats and motion tracks; what the change leaves is put back after. The
/// neighbours give the room the flat timeline gave and must come out unchanged
/// ([`EditError::ViewEdit`] otherwise).
///
/// A clip cut in pieces (split, freeze frame) gives each piece a copy of its content; a removed
/// clip takes its content with it. The content keyframes of a piece that starts later on its
/// source, or of every piece after the first, shift so they keep their place on the project.
///
/// A layer of one clip that fills it follows its clip, as the flat timeline showed it: it moves,
/// grows and shrinks with it (its keyframes and path shift when the clip starts elsewhere on its
/// source), a clip cut in pieces makes one layer per piece (the right ones copies with new ids,
/// the last taking the transition after the layer; the slot stays on the left one), and a removed
/// clip removes the layer. A subtitle layer keeps its cues in it, as a layer of several clips. A
/// layer of several clips grows to hold its clips, at the start too (what is inside keeps its
/// place on the project); grown across its end from inside, it pushes the later layers of its
/// track by as much and grows the groups around it (user decision 12). Keyframes left before the
/// start of a piece become one keyframe of the value at its start.
///
/// For the fields a clip keeps in both models and the timeline edits (move on its row, trim,
/// split, freeze, delete, source in). A field the layer model keeps on the layer or the content
/// (placement, motion, follow, lock, crop, opacity) set by `change` fails the validation of the
/// layers, never dropped.
pub fn change_clip_flat(project: &LayerProject, key: ClipKey, change: impl FnOnce(&Project, FlatClipKey) -> Result<Project, FlatEditError>) -> Result<LayerProject, EditError> {
    let place = writable(project, key.layer)?;
    let layer = layer_ref(project, key.layer)?;
    if layer.is_group() {
        return Err(EditError::IsGroup { id: key.layer });
    }
    if key.clip >= layer.clips.len() {
        return Err(EditError::ClipNotFound { key });
    }
    let offset = parent_start(project, place.parent);
    let row = &tracks_of(project, place.parent)?[place.track];
    // The order of the row before the edit, which names the layer after each transition.
    let old_order: Vec<LayerId> = row.layers.iter().map(|other| other.id).collect();
    let old_end = layer.end().ok_or_else(|| EditError::BadValue { id: key.layer, field: "duration".to_owned(), problem: "the end of the layer overflows".to_owned() })?;
    let mut temp = clip_project(&project.output, layer);
    (temp.markers, temp.beats, temp.motion_tracks) = (project.markers.clone(), project.beats.clone(), project.motion_tracks.clone());
    // The clips of the row in project time, each named by its layer and index.
    let mut clips: Vec<Clip> = Vec::new();
    let mut own_first = 0;
    let mut views: Vec<Clip> = Vec::new();
    for other in &row.layers {
        if other.id == key.layer {
            own_first = clips.len();
            for (index, held) in layer.clips.iter().enumerate() {
                // As the flat view shows it, so an edit of the place writes onto the layer.
                let shown = Clip { origin: ClipOrigin(Some((key.layer, index))), follow: None, ..crate::layer::flat_clip_of_layer(layer, held, offset) };
                views.push(shown.clone());
                clips.push(shown);
            }
            continue;
        }
        // The whole span of the layer, so the flat command sees no room in its empty parts.
        clips.push(Clip { origin: ClipOrigin(Some((other.id, 0))), ..bare_clip(layer, other.start.saturating_add(offset), other.duration) });
    }
    let blockers: Vec<Clip> = clips.iter().filter(|clip| clip.origin.0.is_some_and(|(id, _)| id != key.layer)).cloned().collect();
    // The transitions of the layer, then those joining it to the layer before or after it.
    let mut transitions: Vec<crate::project::Transition> = layer.transitions.iter().map(|tr| crate::project::Transition { after_clip: tr.after_clip + own_first, ..tr.clone() }).collect();
    let position = place.index;
    for tr in &row.transitions {
        let Some(left) = row.layers.iter().position(|other| other.id == tr.after_layer) else { continue };
        if left + 1 != position && left != position {
            continue;
        }
        let Some(right) = row.layers.get(left + 1) else { continue };
        let last_of_left = clips.iter().rposition(|clip| clip.origin.0.is_some_and(|(id, _)| id == tr.after_layer));
        let first_of_right = clips.iter().position(|clip| clip.origin.0.is_some_and(|(id, _)| id == right.id));
        if let (Some(a), Some(b)) = (last_of_left, first_of_right) {
            if a + 1 == b {
                transitions.push(crate::project::Transition { after_clip: a, package: tr.package.clone(), duration: tr.duration, params: tr.params.clone() });
            }
        }
    }
    transitions.sort_by_key(|tr| tr.after_clip);
    temp.tracks[0].clips = clips;
    temp.tracks[0].transitions = transitions;
    let after = change(&temp, flat_key(own_first + key.clip)).map_err(clip_error(key.layer))?;
    let [track] = &after.tracks[..] else {
        return Err(EditError::ViewEdit { problem: format!("the edit of clip {} of layer {} adds or removes tracks", key.clip, key.layer) });
    };
    // The neighbours stay as they were, or all move by one amount each (a hold ripples the clips
    // after it): that layer moves.
    let others: Vec<&Clip> = track.clips.iter().filter(|clip| clip.origin.0.is_some_and(|(id, _)| id != key.layer)).collect();
    let changed = || EditError::ViewEdit { problem: format!("the edit of clip {} of layer {} changes the layers next to it", key.clip, key.layer) };
    if others.len() != blockers.len() {
        return Err(changed());
    }
    let mut shifts: Vec<(LayerId, i64)> = Vec::new();
    for (now, was) in others.iter().zip(&blockers) {
        let (Some((id, _)), true) = (now.origin.0, now.origin.0 == was.origin.0) else { return Err(changed()) };
        if (Clip { start: was.start, ..(*now).clone() }) != *was {
            return Err(changed());
        }
        let delta = now.start.ticks() - was.start.ticks();
        match shifts.iter().find(|(other, _)| *other == id) {
            Some(&(_, known)) if known != delta => return Err(changed()),
            Some(_) => {}
            None => shifts.push((id, delta)),
        }
    }
    if let Some(stray) = track.clips.iter().position(|clip| clip.origin.0.is_none()) {
        return Err(EditError::ViewEdit { problem: format!("the edit of clip {} of layer {} adds clip {stray}, which has no place", key.clip, key.layer) });
    }

    // The pieces of the layer's clips, in order, with their contents.
    let mut pieces: Vec<(usize, Clip, ClipContent)> = Vec::new();
    let mut seen: Vec<usize> = Vec::new();
    let mut index_of: Vec<Option<usize>> = vec![None; track.clips.len()];
    for (at, clip) in track.clips.iter().enumerate() {
        let Some((_, from)) = clip.origin.0.filter(|(id, _)| *id == key.layer) else { continue };
        let old = &layer.clips[from];
        let old_start = old.clip.start.saturating_add(layer.start).saturating_add(offset);
        let mut content = old.content.clone();
        if seen.contains(&from) || clip.source_in != old.clip.source_in {
            shift_content(&mut content, old_start.saturating_sub(clip.start));
        }
        seen.push(from);
        index_of[at] = Some(pieces.len());
        pieces.push((from, Clip { start: clip.start.saturating_sub(offset), origin: ClipOrigin::default(), ..clip.clone() }, content));
    }

    let mut next = project.clone();
    (next.markers, next.beats, next.motion_tracks) = (after.markers.clone(), after.beats.clone(), after.motion_tracks.clone());
    // An edit may give the output another shape (auto reframe).
    next.output = after.output.clone();
    if pieces.is_empty() {
        let mut next = remove_layer(&next, key.layer)?;
        apply_shifts(&mut tracks_mut(&mut next, place.parent)?[place.track], &shifts);
        return finish(next);
    }
    // A subtitle layer holds many cues (user decision 3), so a cut keeps its cues in it.
    let single = layer.kind != LayerKind::Subtitle && one_filling_clip(layer);
    // A subtitle cue has no place of its own: the subtitle layer places every cue.
    let placed = layer.kind != LayerKind::Subtitle;
    // A layer of one clip keeps its slot on the layer, as the flat view shows it on the clip.
    let slot_on_layer = placed && layer.clips.len() == 1;
    let mut follows: Vec<(LayerId, Option<crate::tracking::Follow>)> = Vec::new();
    // The layer each piece goes to, and the layers made.
    let mut made: Vec<Layer> = Vec::new();
    let mut piece_layer: Vec<LayerId> = Vec::new();
    if single {
        let mut next_id = next.max_layer_id() + 1;
        for (n, (from, clip, content)) in pieces.iter().enumerate() {
            let mut piece = layer.clone();
            if n > 0 {
                piece.id = LayerId(next_id);
                next_id += 1;
            }
            let delta = layer.start.saturating_sub(clip.start);
            if n > 0 || clip.source_in != layer.clips[0].clip.source_in {
                shift_motion(&mut piece.motion, delta, clip.duration);
                shift_effects(&mut piece.effects, delta);
            }
            piece.start = clip.start;
            piece.duration = clip.duration;
            let mut content = content.clone();
            if placed {
                crate::layer_view::write_place(&mut piece, &mut content, &views[*from], &Clip { start: clip.start.saturating_add(offset), ..clip.clone() }, &mut follows);
            }
            let mut inner = placeless(clip, Time::ZERO);
            piece.slot = if n == 0 && slot_on_layer { inner.slot.take() } else { None };
            inner.slot = inner.slot.filter(|_| !slot_on_layer);
            piece.clips = vec![LayerClip { clip: inner, content }];
            piece.transitions.clear();
            piece_layer.push(piece.id);
            made.push(piece);
        }
    } else {
        let mut grown = layer.clone();
        let low = pieces.iter().map(|(_, clip, _)| clip.start).min().unwrap_or(grown.start);
        if low < grown.start {
            let delta = grown.start.saturating_sub(low);
            shift_motion(&mut grown.motion, delta, grown.duration);
            shift_effects(&mut grown.effects, delta);
            grown.duration = grown.duration.saturating_add(delta);
            grown.start = low;
        }
        let mut held = Vec::new();
        for (from, clip, content) in &pieces {
            let mut content = content.clone();
            if placed {
                crate::layer_view::write_place(&mut grown, &mut content, &views[*from], &Clip { start: clip.start.saturating_add(offset), ..clip.clone() }, &mut follows);
            }
            let mut inner = placeless(clip, clip.start.saturating_sub(grown.start));
            // The view shows the slot of the layer on its clip: it stays on the layer only (the
            // first piece's), never on the clips too.
            if slot_on_layer {
                let slot = inner.slot.take();
                if held.is_empty() {
                    grown.slot = slot;
                }
            }
            held.push(LayerClip { clip: inner, content });
        }
        grown.clips = held;
        let end = grown.clips.iter().filter_map(|held| held.clip.end()).max().unwrap_or(Time::ZERO);
        grown.duration = grown.duration.max(end);
        // Transitions between two clips of the layer.
        grown.transitions = track
            .transitions
            .iter()
            .filter_map(|tr| {
                let (a, b) = (index_of.get(tr.after_clip).copied().flatten()?, index_of.get(tr.after_clip + 1).copied().flatten()?);
                (b == a + 1).then(|| crate::project::Transition { after_clip: a, ..tr.clone() })
            })
            .collect();
        piece_layer = vec![grown.id; pieces.len()];
        made.push(grown);
    }
    made.iter_mut().for_each(layer_keys_from_zero);
    for (id, follow) in follows {
        if follow.is_some() {
            return Err(EditError::ViewEdit { problem: format!("the edit of clip {} of layer {} sets a follow, which goes on the layer", key.clip, key.layer) });
        }
        if let Some(piece) = made.iter_mut().find(|piece| piece.id == id) {
            piece.motion.follow = None;
        }
    }
    let row = &mut tracks_mut(&mut next, place.parent)?[place.track];
    row.layers.retain(|other| other.id != key.layer);
    apply_shifts(row, &shifts);
    let rippled = shifts.iter().any(|(_, delta)| *delta != 0);
    // The full length of a layer of several clips that grows across its end from inside (not by
    // a clip moved past it): it goes in up to its old end, then grows with the ripple.
    let mut grows = None;
    for mut piece in made {
        if !single && !rippled && piece.id == key.layer && piece.start < old_end && piece.end().is_some_and(|end| end > old_end) && crossing_end(&piece, old_end) {
            grows = Some(piece.duration);
            piece.duration = old_end.saturating_sub(piece.start);
        }
        insert_layer(row, piece, place.parent, place.track)?;
    }
    // Which layer each clip of the flat row ends in.
    let owners: Vec<Option<LayerId>> = track.clips.iter().enumerate().map(|(at, clip)| match index_of[at] {
        Some(piece) => Some(piece_layer[piece]),
        None => clip.origin.0.map(|(id, _)| id),
    }).collect();
    let ids: Vec<LayerId> = piece_layer.iter().copied().fold(Vec::new(), |mut ids, id| {
        if !ids.contains(&id) {
            ids.push(id);
        }
        ids
    });
    rejoin_with(&mut next, place.parent, place.track, &ids, key.layer, &old_order, track, &owners)?;
    // A layer of several clips grown past its end pushes the later layers of its track and grows
    // the groups around it (user decision 12 of 2026-12-13).
    if let Some(full) = grows {
        grow_layer_to(&mut next, key.layer, full)?;
    }
    finish(next)
}

/// Puts back the transitions between layers of track `track` of `parent` that touch layer `old`
/// (now the layers `ids`): those of the flat row `flat` joining clips of two layers, whose owners
/// are `owners`. The other transitions of the track stay.
#[allow(clippy::too_many_arguments)]
fn rejoin_with(project: &mut LayerProject, parent: Option<LayerId>, track: usize, ids: &[LayerId], old: LayerId, old_order: &[LayerId], flat: &FlatTrack, owners: &[Option<LayerId>]) -> Result<(), EditError> {
    let row = tracks_mut(project, parent)?.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?;
    let touched: Vec<LayerId> = ids.iter().copied().chain([old]).collect();
    let right_of = |order: &[LayerId], left: LayerId| order.iter().position(|id| *id == left).and_then(|at| order.get(at + 1)).copied();
    // A transition touching the layer before the edit was in the flat row; drop those (by the
    // order before the edit, as the layer may have moved past its neighbours) and add the row's
    // back.
    row.transitions.retain(|tr| {
        let left = tr.after_layer;
        !touched.contains(&left) && right_of(old_order, left).is_none_or(|right| !touched.contains(&right))
    });
    // A kept transition now before another layer (the layer moved in between) would join two
    // layers it never joined.
    let order: Vec<LayerId> = row.layers.iter().map(|layer| layer.id).collect();
    if let Some(tr) = row.transitions.iter().find(|tr| right_of(&order, tr.after_layer) != right_of(old_order, tr.after_layer)) {
        return Err(EditError::TransitionInTheWay { id: tr.after_layer });
    }
    for tr in &flat.transitions {
        let (Some(Some(a)), Some(Some(b))) = (owners.get(tr.after_clip), owners.get(tr.after_clip + 1)) else { continue };
        if a == b || !(touched.contains(a) || touched.contains(b)) {
            continue;
        }
        if !row.transitions.iter().any(|kept| kept.after_layer == *a) {
            row.transitions.push(LayerTransition { after_layer: *a, package: tr.package.clone(), duration: tr.duration, params: tr.params.clone() });
        }
    }
    let order: Vec<LayerId> = row.layers.iter().map(|layer| layer.id).collect();
    row.transitions.sort_by_key(|tr| order.iter().position(|id| *id == tr.after_layer));
    Ok(())
}

/// Moves the layers of `row` by the shifts a flat command gave the clips standing for them.
fn apply_shifts(row: &mut Track, shifts: &[(LayerId, i64)]) {
    for &(id, delta) in shifts.iter().filter(|(_, delta)| *delta != 0) {
        if let Some(other) = row.layers.iter_mut().find(|other| other.id == id) {
            other.start = Time::from_ticks(other.start.ticks() + delta);
        }
    }
}

/// Whether a clip of `layer` (in its parent time) starts before `end` and ends past it: the layer
/// grows across its old end, not by a clip moved past it.
fn crossing_end(layer: &Layer, end: Time) -> bool {
    layer.clips.iter().any(|held| {
        let start = layer.start.saturating_add(held.clip.start);
        start < end && held.clip.end().is_some_and(|clip_end| layer.start.saturating_add(clip_end) > end)
    })
}

/// Drops the keyframes of `keys` before 0 (left before the start of a piece by a trim or a cut),
/// keeping the value at 0 in a keyframe there, so the piece shows what it showed.
fn keys_from_zero(keys: &mut Vec<Keyframe>) {
    let Some(last_before) = keys.iter().rposition(|key| key.at < Time::ZERO) else { return };
    let easing = keys[last_before].easing;
    let value = sample_keyframes(keys, Time::ZERO);
    keys.retain(|key| key.at >= Time::ZERO);
    if let Some(value) = value {
        if keys.first().is_none_or(|key| key.at != Time::ZERO) {
            keys.insert(0, Keyframe { at: Time::ZERO, value, easing });
        }
    }
}

/// [`keys_from_zero`] on every keyframe of the motion and effects of `layer` and of its contents.
fn layer_keys_from_zero(layer: &mut Layer) {
    layer.motion.keyframes.values_mut().for_each(keys_from_zero);
    for effect in &mut layer.effects {
        effect.keyframes.values_mut().for_each(keys_from_zero);
    }
    for held in &mut layer.clips {
        held.content.keyframes.values_mut().for_each(keys_from_zero);
    }
}

/// `clip` of the flat view as a clip of a layer starting at `start` in it: its place (placement,
/// crop, motion, follow, lock) is on the layer and the content.
fn placeless(clip: &Clip, start: Time) -> Clip {
    Clip { start, placement: None, crop: None, follow: None, lock: None, motion: Default::default(), origin: ClipOrigin::default(), ..clip.clone() }
}

/// Where the timeline of `parent` starts on the project: the starts of the groups around it.
fn parent_start(project: &LayerProject, mut parent: Option<LayerId>) -> Time {
    let mut start = Time::ZERO;
    while let Some(group) = parent {
        let Some(layer) = find_layer(project, group) else { break };
        start = start.saturating_add(layer.start);
        parent = layer_place(project, group).and_then(|place| place.parent);
    }
    start
}

/// A bare clip of `layer`'s kind (the source, text and censor of its last clip, so a flat track
/// of its clips still takes it) at `start` for `duration`, standing for a clip of another layer.
fn bare_clip(layer: &Layer, start: Time, duration: Time) -> Clip {
    let mut clip = crate::edit::text_clip(start, duration, crate::TextContent::new(" ", 40.0));
    if let Some(last) = layer.clips.last() {
        (clip.source, clip.text, clip.censor) = (last.clip.source.clone(), last.clip.text.clone(), last.clip.censor.clone());
    }
    clip
}

/// [`change_clip_flat`] for clip `key` of a sound track: the track is laid on a one-track flat
/// project and put back after. Refused when the track is locked.
pub fn change_audio_clip_flat(project: &LayerProject, key: AudioClipKey, change: impl FnOnce(&Project, FlatClipKey) -> Result<Project, FlatEditError>) -> Result<LayerProject, EditError> {
    let track = project.audio_tracks.get(key.track).ok_or(EditError::AudioTrackNotFound { track: key.track })?;
    if track.locked {
        return Err(EditError::TrackLocked { parent: None, track: key.track });
    }
    if key.clip >= track.clips.len() {
        return Err(EditError::AudioClipNotFound { key });
    }
    let temp = Project {
        version: SUPPORTED_VERSION,
        output: project.output.clone(),
        tracks: vec![FlatTrack { origin: Default::default(), kind: TrackKind::Audio, clips: track.clips.clone(), transitions: track.transitions.clone(), locked: false, hidden: false, subtitle: None }],
        markers: project.markers.clone(),
        beats: project.beats.clone(),
        motion_tracks: project.motion_tracks.clone(),
        template: None,
        layer_origin: Default::default(),
    };
    let after = change(&temp, FlatClipKey { track: 0, clip: key.clip }).map_err(|error| EditError::AudioClip { track: key.track, error })?;
    let Ok([back]) = <[FlatTrack; 1]>::try_from(after.tracks) else {
        return Err(EditError::ViewEdit { problem: format!("the edit of clip {} of sound track {} adds or removes tracks", key.clip, key.track) });
    };
    if back.kind != TrackKind::Audio {
        return Err(EditError::ViewEdit { problem: format!("the edit of clip {} of sound track {} makes it a {:?} track", key.clip, key.track, back.kind) });
    }
    let mut next = project.clone();
    (next.markers, next.beats, next.motion_tracks) = (after.markers, after.beats, after.motion_tracks);
    let target = &mut next.audio_tracks[key.track];
    (target.clips, target.transitions) = (back.clips, back.transitions);
    finish(next)
}

/// Adds `clip` to sound track `track` (its start is a project time).
pub fn add_audio_clip(project: &LayerProject, track: usize, clip: Clip) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    let target = next.audio_tracks.get_mut(track).ok_or(EditError::AudioTrackNotFound { track })?;
    if target.locked {
        return Err(EditError::TrackLocked { parent: None, track });
    }
    let at = target.clips.partition_point(|other| other.start < clip.start);
    target.clips.insert(at, clip);
    for transition in &mut target.transitions {
        if transition.after_clip >= at {
            transition.after_clip += 1;
        }
    }
    finish(next)
}

/// Removes clip `key` of a sound track and the transitions touching it.
pub fn remove_audio_clip(project: &LayerProject, key: AudioClipKey) -> Result<LayerProject, EditError> {
    let mut next = project.clone();
    let target = next.audio_tracks.get_mut(key.track).ok_or(EditError::AudioTrackNotFound { track: key.track })?;
    if target.locked {
        return Err(EditError::TrackLocked { parent: None, track: key.track });
    }
    if key.clip >= target.clips.len() {
        return Err(EditError::AudioClipNotFound { key });
    }
    target.clips.remove(key.clip);
    target.transitions.retain(|tr| tr.after_clip != key.clip && tr.after_clip + 1 != key.clip);
    for transition in &mut target.transitions {
        if transition.after_clip > key.clip {
            transition.after_clip -= 1;
        }
    }
    finish(next)
}

// ---------------------------------------------------------------------------------------------
// Trimming and splitting layers.

/// Moves the `edge` of layer `id` to `at` (a time of its parent). Keyframes, the path and the
/// clips keep their place on the project: trimming the start shifts the times inside by what the
/// start moved. Clips that fall out are removed, a clip across the new edge is cut with it (for a
/// group, the layers inside likewise). A layer of one clip that fills it drags the clip: its edge
/// goes out as far as the source allows (user decision 11 of 2026-12-13). Refused when the layer
/// would overlap its neighbour or a transition holds the edge.
pub fn trim_layer(project: &LayerProject, id: LayerId, edge: Edge, at: Time) -> Result<LayerProject, EditError> {
    let place = writable(project, id)?;
    let track = &tracks_of(project, place.parent)?[place.track];
    let layer = &track.layers[place.index];
    let before = place.index.checked_sub(1).map(|i| track.layers[i].id);
    let held = match edge {
        Edge::Start => before.is_some_and(|before| track.transitions.iter().any(|tr| tr.after_layer == before)),
        Edge::End => track.transitions.iter().any(|tr| tr.after_layer == id),
    };
    if held {
        return Err(EditError::TransitionInTheWay { id });
    }
    let mut trimmed = layer.clone();
    match edge {
        Edge::Start => trim_start_of(&project.output, &mut trimmed, at)?,
        Edge::End => trim_end_of(&project.output, &mut trimmed, at)?,
    }
    let mut next = project.clone();
    let target = &mut tracks_mut(&mut next, place.parent)?[place.track];
    target.layers.remove(place.index);
    insert_layer(target, trimmed, place.parent, place.track)?;
    finish(next)
}

fn trim_start_of(output: &Output, layer: &mut Layer, at: Time) -> Result<(), EditError> {
    let id = layer.id;
    let end = layer.end().ok_or(EditError::OutsideLayer { id, at })?;
    if at >= end || at < Time::ZERO {
        return Err(EditError::OutsideLayer { id, at });
    }
    if at == layer.start {
        return Ok(());
    }
    let old_start = layer.start;
    if one_filling_clip(layer) {
        let temp = crate::edit::trim_start(&clip_project(output, layer), flat_key(0), at).map_err(clip_error(id))?;
        let new_start = temp.tracks[0].clips[0].start;
        let mut content = layer.clips[0].content.clone();
        shift_content(&mut content, old_start.saturating_sub(new_start));
        clips_back(layer, temp, vec![content]);
        set_start(layer, new_start, end);
        return Ok(());
    }
    if layer.is_group() {
        let cut = at.saturating_sub(old_start);
        if let Some(held) = layer.tracks.iter().find_map(|track| transition_across(track, cut, Edge::Start)) {
            return Err(EditError::TransitionInTheWay { id: held });
        }
        for track in &mut layer.tracks {
            let gone: Vec<LayerId> = track.layers.iter().filter(|child| child.end().is_some_and(|e| e <= cut)).map(|child| child.id).collect();
            drop_layers(track, &gone);
            for child in &mut track.layers {
                if child.start < cut {
                    trim_start_of(output, child, cut)?;
                }
            }
        }
    } else if at > old_start {
        let mut temp = clip_project(output, layer);
        let mut contents: Vec<ClipContent> = layer.clips.iter().map(|held| held.content.clone()).collect();
        while temp.tracks[0].clips.first().is_some_and(|clip| clip.end().is_some_and(|e| e <= at)) {
            temp = crate::edit::delete_clip(&temp, flat_key(0)).map_err(clip_error(id))?;
            contents.remove(0);
        }
        if let Some(first) = temp.tracks[0].clips.first().filter(|clip| clip.start < at) {
            let was = first.start;
            temp = crate::edit::trim_start(&temp, flat_key(0), at).map_err(clip_error(id))?;
            shift_content(&mut contents[0], was.saturating_sub(temp.tracks[0].clips[0].start));
        }
        clips_back(layer, temp, contents);
    }
    set_start(layer, at, end);
    Ok(())
}

/// Moves the start of `layer` to `start` keeping its end at `end` and everything inside at its
/// place on the project. Clip starts are in layer time already shifted by `clips_back` for the
/// non-group case, so only motion, effects and children move here when the clips came back.
fn set_start(layer: &mut Layer, start: Time, end: Time) {
    let delta = layer.start.saturating_sub(start);
    // The clips that came back through `clips_back` count from the old start; shift them with the
    // rest.
    shift_inside(layer, delta);
    layer.start = start;
    layer.duration = end.saturating_sub(start);
}

/// The layer of `track` whose transition the `edge` of its group, moved to `cut` (group time),
/// would cut into: at the end, a transition after a layer that stays and joins it at or after
/// the cut; at the start, one joining at or before the cut a layer that stays. Transitions
/// between layers that all fall out go with them.
fn transition_across(track: &Track, cut: Time, edge: Edge) -> Option<LayerId> {
    track.transitions.iter().find_map(|transition| {
        let i = track.layers.iter().position(|layer| layer.id == transition.after_layer)?;
        let (before, after) = (&track.layers[i], track.layers.get(i + 1)?);
        let join = before.end().unwrap_or(Time::MAX);
        match edge {
            Edge::End => (before.start < cut && join >= cut).then_some(before.id),
            Edge::Start => (join <= cut && after.end().is_some_and(|end| end > cut)).then_some(after.id),
        }
    })
}

fn drop_layers(track: &mut Track, gone: &[LayerId]) {
    if gone.is_empty() {
        return;
    }
    let positions: Vec<usize> = gone.iter().filter_map(|id| track.layers.iter().position(|layer| layer.id == *id)).collect();
    let befores: Vec<LayerId> = positions.iter().filter_map(|i| i.checked_sub(1).map(|b| track.layers[b].id)).collect();
    track.transitions.retain(|tr| !gone.contains(&tr.after_layer) && !befores.contains(&tr.after_layer));
    track.layers.retain(|layer| !gone.contains(&layer.id));
}

fn trim_end_of(output: &Output, layer: &mut Layer, at: Time) -> Result<(), EditError> {
    let id = layer.id;
    if at <= layer.start {
        return Err(EditError::OutsideLayer { id, at });
    }
    let end = layer.end().ok_or(EditError::OutsideLayer { id, at })?;
    if at == end {
        return Ok(());
    }
    if one_filling_clip(layer) {
        let content = layer.clips[0].content.clone();
        let temp = crate::edit::trim_end(&clip_project(output, layer), flat_key(0), at).map_err(clip_error(id))?;
        let new_end = temp.tracks[0].clips[0].end().unwrap_or(at);
        clips_back(layer, temp, vec![content]);
        layer.duration = new_end.saturating_sub(layer.start);
        return Ok(());
    }
    let cut = at.saturating_sub(layer.start);
    if layer.is_group() {
        if let Some(held) = layer.tracks.iter().find_map(|track| transition_across(track, cut, Edge::End)) {
            return Err(EditError::TransitionInTheWay { id: held });
        }
        for track in &mut layer.tracks {
            let gone: Vec<LayerId> = track.layers.iter().filter(|child| child.start >= cut).map(|child| child.id).collect();
            drop_layers(track, &gone);
            for child in &mut track.layers {
                if child.end().is_some_and(|e| e > cut) {
                    trim_end_of(output, child, cut)?;
                }
            }
        }
    } else if at < end {
        let mut temp = clip_project(output, layer);
        let mut contents: Vec<ClipContent> = layer.clips.iter().map(|held| held.content.clone()).collect();
        while temp.tracks[0].clips.last().is_some_and(|clip| clip.start >= at) {
            let last = temp.tracks[0].clips.len() - 1;
            temp = crate::edit::delete_clip(&temp, flat_key(last)).map_err(clip_error(id))?;
            contents.pop();
        }
        if temp.tracks[0].clips.last().is_some_and(|clip| clip.end().is_some_and(|e| e > at)) {
            let index = temp.tracks[0].clips.len() - 1;
            temp = crate::edit::trim_end(&temp, flat_key(index), at).map_err(clip_error(id))?;
        }
        clips_back(layer, temp, contents);
    }
    layer.duration = cut;
    Ok(())
}

/// Splits layer `id` at `at` (a time of its parent) into two layers on the same track: both copy
/// the frame, the motion and the effects; each keeps its own part of the clips and of the layers
/// inside, and the right one's times shift so that every keyframe keeps its place on the project.
/// A clip across the cut is split by [`crate::edit::split_clip`], which may move the cut a little
/// to keep the sound aligned; the layer is cut where the clip was. Returns the project and the id
/// of the right part, which also takes the transition after the layer.
pub fn split_layer(project: &LayerProject, id: LayerId, at: Time) -> Result<(LayerProject, LayerId), EditError> {
    let place = writable(project, id)?;
    let mut next_id = next_layer_id(project).0;
    let mut next = project.clone();
    let track = &mut tracks_mut(&mut next, place.parent)?[place.track];
    let mut left = track.layers[place.index].clone();
    let right = split_of(&project.output, &mut left, at, &mut next_id)?;
    let right_id = right.id;
    track.layers[place.index] = left;
    track.layers.insert(place.index + 1, right);
    for transition in &mut track.transitions {
        if transition.after_layer == id {
            transition.after_layer = right_id;
        }
    }
    Ok((finish(next)?, right_id))
}

/// Splits `layer` at `at` (parent time); `layer` keeps the left part, the right part is returned.
fn split_of(output: &Output, layer: &mut Layer, at: Time, next_id: &mut u64) -> Result<Layer, EditError> {
    let id = layer.id;
    let end = layer.end().ok_or(EditError::OutsideLayer { id, at })?;
    if at <= layer.start || at >= end {
        return Err(EditError::OutsideLayer { id, at });
    }
    let mut cut = at.saturating_sub(layer.start);
    let mut right = layer.clone();
    right.id = LayerId(*next_id);
    *next_id += 1;
    // The template slot stays with the left part: a slot is one place to fill, not two.
    right.slot = None;
    if layer.is_group() {
        right.tracks = Vec::new();
        let mut left_tracks = Vec::new();
        for track in std::mem::take(&mut layer.tracks) {
            let mut left_track = Track { layers: Vec::new(), transitions: Vec::new(), ..track.clone() };
            let mut right_track = Track { layers: Vec::new(), transitions: Vec::new(), ..track.clone() };
            let mut renamed = Vec::new();
            for mut child in track.layers {
                let child_end = child.end().unwrap_or(Time::MAX);
                if child_end <= cut {
                    left_track.layers.push(child);
                } else if child.start >= cut {
                    right_track.layers.push(child);
                } else {
                    let tail = split_of(output, &mut child, cut, next_id)?;
                    if tail.start != cut {
                        return Err(EditError::BadValue { id: child.id, field: "split".to_owned(), problem: format!("the clip inside could only be cut at {}, not at the cut of group {id}", tail.start) });
                    }
                    renamed.push((child.id, tail.id));
                    left_track.layers.push(child);
                    right_track.layers.push(tail);
                }
            }
            for mut transition in track.transitions {
                let after = renamed.iter().find(|(old, _)| *old == transition.after_layer).map(|(_, new)| *new);
                if let Some(new) = after {
                    transition.after_layer = new;
                }
                let on_left = left_track.layers.iter().position(|l| l.id == transition.after_layer);
                let on_right = right_track.layers.iter().position(|l| l.id == transition.after_layer);
                match (on_left, on_right) {
                    (Some(i), _) if i + 1 < left_track.layers.len() => left_track.transitions.push(transition),
                    (_, Some(i)) if i + 1 < right_track.layers.len() => right_track.transitions.push(transition),
                    _ => return Err(EditError::TransitionInTheWay { id: transition.after_layer }),
                }
            }
            left_tracks.push(left_track);
            right.tracks.push(right_track);
        }
        layer.tracks = left_tracks;
    } else {
        let mut temp = clip_project(output, layer);
        let mut contents: Vec<ClipContent> = layer.clips.iter().map(|held| held.content.clone()).collect();
        if let Some(index) = temp.tracks[0].clips.iter().position(|clip| clip.start < at && clip.end().is_some_and(|e| e > at)) {
            let was = temp.tracks[0].clips[index].start;
            temp = crate::edit::split_clip(&temp, flat_key(index), at).map_err(clip_error(id))?;
            let second = temp.tracks[0].clips[index + 1].start;
            let mut tail = contents[index].clone();
            shift_content(&mut tail, was.saturating_sub(second));
            contents.insert(index + 1, tail);
            cut = second.saturating_sub(layer.start);
        }
        let absolute = layer.start.saturating_add(cut);
        let flat = temp.tracks.remove(0);
        let split_at = flat.clips.partition_point(|clip| clip.start < absolute);
        let mut left_transitions = Vec::new();
        let mut right_transitions = Vec::new();
        for mut transition in flat.transitions {
            if transition.after_clip + 1 < split_at {
                left_transitions.push(transition);
            } else if transition.after_clip >= split_at {
                transition.after_clip -= split_at;
                right_transitions.push(transition);
            } else {
                return Err(EditError::TransitionInTheWay { id });
            }
        }
        let mut clips: Vec<LayerClip> = flat.clips.into_iter().zip(contents).map(|(clip, content)| LayerClip { clip: Clip { start: clip.start.saturating_sub(layer.start), ..clip }, content }).collect();
        let tail = clips.split_off(split_at);
        layer.clips = clips;
        layer.transitions = left_transitions;
        right.clips = tail;
        right.transitions = right_transitions;
    }
    // The right part starts at the cut: shift what it holds back by the cut.
    let length = layer.duration;
    right.duration = length.saturating_sub(cut);
    right.start = layer.start.saturating_add(cut);
    let delta = Time::from_ticks(-cut.ticks());
    shift_motion(&mut right.motion, delta, length);
    shift_effects(&mut right.effects, delta);
    for held in &mut right.clips {
        held.clip.start = held.clip.start.saturating_add(delta);
    }
    for child in right.tracks.iter_mut().flat_map(|track| &mut track.layers) {
        child.start = child.start.saturating_add(delta);
    }
    // The left part keeps its path span, so the path does not stretch over the shorter layer.
    if let Some(path) = layer.motion.path.as_mut() {
        path.span = Some(path.local_time(0.0, seconds(length)).1);
    }
    layer.duration = cut;
    Ok(right)
}

/// Splits layer `id` at every time of `times` (parent times, strictly inside it), for a cut by
/// scenes or by beats: each part is a layer of its own with a copy of the frame and the motion
/// (user decision 13 of 2026-12-13). Returns the project and the ids of the parts in order.
pub fn split_layer_at_times(project: &LayerProject, id: LayerId, times: &[Time]) -> Result<(LayerProject, Vec<LayerId>), EditError> {
    let mut sorted: Vec<Time> = times.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut next = project.clone();
    let mut parts = vec![id];
    let mut current = id;
    for at in sorted {
        let (split, right) = split_layer(&next, current, at)?;
        next = split;
        parts.push(right);
        current = right;
    }
    Ok((next, parts))
}

/// Lays layers `ids` (in that order, on their own tracks) out on `beats` as
/// [`crate::edit::beat_layout`] does with clips: each moves to start on a beat and its end is
/// trimmed to the next beat it reaches. The transitions touching those layers are removed first,
/// as the flat [`crate::edit::arrange_on_beats`] does, since the layers no longer meet.
pub fn arrange_layers_on_beats(project: &LayerProject, ids: &[LayerId], beats: &[Time], every: usize) -> Result<LayerProject, EditError> {
    let layers: Vec<&Layer> = ids.iter().map(|id| layer_ref(project, *id)).collect::<Result<_, _>>()?;
    let Some(first) = layers.first() else {
        return Ok(project.clone());
    };
    let durations: Vec<Time> = layers.iter().map(|layer| layer.duration).collect();
    let layout = crate::edit::beat_layout(&durations, first.start, beats, every);
    let mut next = project.clone();
    for id in ids {
        let place = writable(&next, *id)?;
        let track = &mut tracks_mut(&mut next, place.parent)?[place.track];
        while let Some(index) = track.transitions.iter().position(|tr| {
            let after = track.layers.iter().position(|layer| layer.id == tr.after_layer);
            tr.after_layer == *id || after.and_then(|a| track.layers.get(a + 1)).is_some_and(|layer| layer.id == *id)
        }) {
            track.transitions.remove(index);
        }
    }
    // Cut every end first (that only frees room), then move: a layer whose place is still taken
    // by one not moved yet waits for the next round.
    for (id, &(_, duration)) in ids.iter().zip(&layout) {
        let layer = layer_ref(&next, *id)?;
        if layer.duration != duration {
            next = trim_layer(&next, *id, Edge::End, layer.start.saturating_add(duration))?;
        }
    }
    let mut pending: Vec<(LayerId, Time)> = ids.iter().copied().zip(layout.iter().map(|&(start, _)| start)).collect();
    while !pending.is_empty() {
        let mut waiting = Vec::new();
        let mut refusal = None;
        for (id, start) in pending.iter().copied() {
            match move_layer_time(&next, id, start, None) {
                Ok(moved) => next = moved,
                Err(error @ EditError::Overlap { .. }) => {
                    refusal = Some(error);
                    waiting.push((id, start));
                }
                Err(error) => return Err(error),
            }
        }
        if waiting.len() == pending.len() {
            return Err(refusal.expect("a layer waits only after an overlap"));
        }
        pending = waiting;
    }
    Ok(next)
}

// ---------------------------------------------------------------------------------------------
// Groups.

/// Puts layers `ids`, which must all sit under the same parent, into a new group. The group is
/// as large as the parent frame and does not move, so the picture stays as it was: every layer
/// keeps its frame and motion (user rule of 2026-12-12). The group goes on the lowest track of the
/// layers and spans them all; inside, each track that held some of them becomes a track of the
/// group, in the same order. Refused when a transition touches one of them, when the group would
/// overlap another layer of its track, or when a layer left out sits on a track between the
/// lowest and a higher member it overlaps in time (the group would draw that member under it,
/// [`EditError::GroupRestacks`]). Returns the project and the group's id.
pub fn group_layers(project: &LayerProject, ids: &[LayerId]) -> Result<(LayerProject, LayerId), EditError> {
    if ids.is_empty() || (1..ids.len()).any(|i| ids[..i].contains(&ids[i])) {
        return Err(EditError::NothingToGroup);
    }
    let places: Vec<LayerPlace> = ids.iter().map(|id| writable(project, *id)).collect::<Result<_, _>>()?;
    let parent = places[0].parent;
    if places.iter().any(|place| place.parent != parent) {
        return Err(EditError::NotSiblings { ids: ids.to_vec() });
    }
    let tracks = tracks_of(project, parent)?;
    for (id, place) in ids.iter().zip(&places) {
        if touches_transition(&tracks[place.track], *id) {
            return Err(EditError::TransitionInTheWay { id: *id });
        }
    }
    let lowest = places.iter().map(|place| place.track).min().unwrap_or(0);
    for (id, place) in ids.iter().zip(&places) {
        let member = &tracks[place.track].layers[place.index];
        for track in tracks.get(lowest + 1..place.track).unwrap_or_default() {
            let between = track.layers.iter().find(|other| !ids.contains(&other.id) && overlaps(other, member));
            if let Some(other) = between {
                return Err(EditError::GroupRestacks { id: *id, under: other.id });
            }
        }
    }
    let group_id = next_layer_id(project);
    let mut next = project.clone();
    let parent_tracks = tracks_mut(&mut next, parent)?;
    let mut members: Vec<(usize, Layer)> = Vec::new();
    for id in ids {
        for (t, track) in parent_tracks.iter_mut().enumerate() {
            if let Some(i) = track.layers.iter().position(|layer| layer.id == *id) {
                members.push((t, track.layers.remove(i)));
            }
        }
    }
    let start = members.iter().map(|(_, layer)| layer.start).min().unwrap_or(Time::ZERO);
    let end = members.iter().filter_map(|(_, layer)| layer.end()).max().unwrap_or(start);
    let mut used: Vec<usize> = members.iter().map(|(t, _)| *t).collect();
    used.sort();
    used.dedup();
    let mut group = Layer::new(group_id, LayerKind::Group, start, end.saturating_sub(start));
    for t in &used {
        let mut inner = Track { name: parent_tracks[*t].name.clone(), hidden: parent_tracks[*t].hidden, ..Track::default() };
        for (_, layer) in members.iter().filter(|(mt, _)| mt == t) {
            let mut layer = layer.clone();
            layer.start = layer.start.saturating_sub(start);
            let at = inner.layers.partition_point(|other| other.start < layer.start);
            inner.layers.insert(at, layer);
        }
        group.tracks.push(inner);
    }
    let lowest = used[0];
    insert_layer(&mut parent_tracks[lowest], group, parent, lowest)?;
    Ok((finish(next)?, group_id))
}

/// Whether layers `a` and `b` show at a same time.
fn overlaps(a: &Layer, b: &Layer) -> bool {
    a.start < b.start.saturating_add(b.duration) && b.start < a.start.saturating_add(a.duration)
}

/// Takes the layers of group `id` out of it, back into its parent: each track of the group becomes
/// a track of the parent right above the group's track, so the stacking stays. The opacity of the
/// group multiplies into each layer (user decision 10 of 2026-12-13). Refused, with the field,
/// when the group has what its layers cannot take without changing the picture: a frame other
/// than the parent frame, any motion but a static opacity, effects, or a template slot.
pub fn ungroup(project: &LayerProject, id: LayerId) -> Result<LayerProject, EditError> {
    let place = writable(project, id)?;
    let group = layer_ref(project, id)?;
    if !group.is_group() {
        return Err(EditError::NotGroup { id });
    }
    let refuse = |field| Err(EditError::UngroupRefused { id, field });
    if !group.frame.is_default() {
        return refuse("frame");
    }
    let motion = LayerMotion { opacity: 1.0, ..group.motion.clone() };
    if !motion.is_default() {
        return refuse("motion");
    }
    if !group.effects.is_empty() {
        return refuse("effects");
    }
    if group.slot.is_some() {
        return refuse("slot");
    }
    if touches_transition(&tracks_of(project, place.parent)?[place.track], id) {
        return Err(EditError::TransitionInTheWay { id });
    }
    let opacity = group.motion.opacity;
    let group_track_hidden = tracks_of(project, place.parent)?[place.track].hidden;
    let mut next = project.clone();
    let group = take_layer(&mut next, place)?;
    let parent_tracks = tracks_mut(&mut next, place.parent)?;
    for (k, mut inner) in group.tracks.into_iter().enumerate() {
        for layer in &mut inner.layers {
            layer.start = layer.start.saturating_add(group.start);
            layer.motion.opacity *= opacity;
            if let Some(keys) = layer.motion.keyframes.get_mut(&LayerProperty::Opacity) {
                for key in keys {
                    key.value *= opacity;
                }
            }
        }
        // A hidden group hid its layers: they stay hidden once out of it.
        inner.hidden |= group_track_hidden;
        parent_tracks.insert(place.track + 1 + k, inner);
    }
    finish(next)
}

/// A censor layer for [`add_censor_group`]: its clip (start from the start of the video layer),
/// frame and motion.
#[derive(Debug, Clone, PartialEq)]
pub struct CensorLayer {
    pub clip: Clip,
    pub frame: LayerFrame,
    pub motion: LayerMotion,
}

/// Puts video layer `video` and new censor layers (kind sticker, each on a track of its own above
/// the video) into a new group as large as the parent frame, so the censors only cover that video
/// (automatic face censoring, user decision 4 of 2026-12-13). Returns the project, the group id
/// and the censor layer ids.
pub fn add_censor_group(project: &LayerProject, video: LayerId, censors: Vec<CensorLayer>) -> Result<(LayerProject, LayerId, Vec<LayerId>), EditError> {
    let (mut next, group) = group_layers(project, &[video])?;
    let mut ids = Vec::new();
    let offset = layer_ref(&next, video)?.start;
    for censor in censors {
        let (added, track) = add_track(&next, Some(group))?;
        let (added, id) = add_clip_layer(&added, LayerKind::Sticker, Some(group), track, Clip { start: censor.clip.start.saturating_add(offset), ..censor.clip }, None)?;
        next = added;
        let layer = layer_mut(&mut next, id)?;
        layer.frame = censor.frame;
        layer.motion = censor.motion;
        layer.clips[0].content.fit = ContentFit::Cover;
        ids.push(id);
    }
    Ok((finish(next)?, group, ids))
}

/// [`add_censor_group`] from censor clips of the flat model: `censors` (times of the project, each
/// placed on the output and following clip `video_clip` of video layer `video`, as
/// [`crate::edit::add_censor_clip`] and [`crate::edit::set_follow`] make them) become censor layers
/// framed and moved as their placement says, following the video layer; `motion_tracks` (the
/// motion tracks they follow) are added to the project first; one already there with the same
/// content is kept, one with the same id and other content is refused. The group is as large as
/// the parent frame, so the placements (made on the output) hold only when that frame is the
/// output: a video layer inside a group is refused rather than its censors misplaced (tạm, chờ user
/// duyệt), as is a censor starting before or ending after the video layer. Returns the project,
/// the group id and the censor layer ids.
pub fn add_flat_censor_group(project: &LayerProject, video: LayerId, video_clip: usize, motion_tracks: Vec<crate::tracking::MotionTrack>, censors: Vec<Clip>) -> Result<(LayerProject, LayerId, Vec<LayerId>), EditError> {
    let place = writable(project, video)?;
    if let Some(parent) = place.parent {
        return Err(EditError::ViewEdit { problem: format!("layer {video} lies inside group {parent}: censors are placed on the output, so the video layer must be at the top level") });
    }
    let video_layer = layer_ref(project, video)?;
    let video_start = video_layer.start;
    let video_end = video_layer.end().ok_or_else(|| EditError::BadValue { id: video, field: "duration".to_owned(), problem: "the end of the layer overflows".to_owned() })?;
    let mut next = project.clone();
    for track in motion_tracks {
        match next.motion_tracks.iter().find(|known| known.id == track.id) {
            Some(known) if *known == track => {}
            Some(_) => return Err(EditError::ViewEdit { problem: format!("motion track {} is already in the project with other content", track.id) }),
            None => next.motion_tracks.push(track),
        }
    }
    let mut layers = Vec::new();
    let mut follows = Vec::new();
    for clip in &censors {
        if !clip.is_censor() {
            return Err(EditError::WrongLayerKind { id: video, kind: LayerKind::Sticker, source: clip.source.clone() });
        }
        if clip.start < video_start {
            return Err(EditError::OutsideLayer { id: video, at: clip.start });
        }
        let clip_end = clip.start.checked_add(clip.duration).ok_or_else(|| EditError::BadValue { id: video, field: "duration".to_owned(), problem: "the end of the censor overflows".to_owned() })?;
        if clip_end > video_end {
            return Err(EditError::OutsideLayer { id: video, at: clip_end });
        }
        let start = clip.start.saturating_sub(video_start);
        let bare = Clip { origin: ClipOrigin::default(), follow: None, start, ..clip.clone() };
        let layer = crate::layer::layer_of_flat_clip(video, LayerKind::Sticker, &bare, |_| None).map_err(|error| EditError::Invalid(vec![error]))?;
        let held = layer.clips[0].clip.clone();
        layers.push(CensorLayer { clip: Clip { start, ..held }, frame: layer.frame, motion: layer.motion });
        follows.push(clip.follow.map(|follow| LayerFollow { link: follow.link, ref_layer: video, ref_clip: video_clip, offset: follow.offset, follow_distance_scale: follow.follow_distance_scale, perspective: follow.perspective }));
    }
    let (mut next, group, ids) = add_censor_group(&next, video, layers)?;
    for (id, follow) in ids.iter().zip(follows) {
        if follow.is_some() {
            next = set_layer_follow(&next, *id, follow)?;
        }
    }
    Ok((finish(next)?, group, ids))
}

// ---------------------------------------------------------------------------------------------
// Content motion: Ken Burns and auto reframe.

/// The width over height of the frame of `layer` (the output when it has no aspect of its own).
fn frame_aspect(project: &LayerProject, layer: &Layer) -> f64 {
    layer.frame.aspect.unwrap_or(f64::from(project.output.width) / f64::from(project.output.height.max(1)))
}

/// Gives the still image of clip `key` (a picture of `source_aspect`) a slow zoom or pan as
/// content keyframes (zoom, pan x, pan y) at its first and last frame, eased; the content shows
/// `cover` (see [`crate::ken_burns`]).
pub fn set_content_ken_burns(project: &LayerProject, key: ClipKey, preset: KenBurnsPreset, strength: f64, seed: u64, source_aspect: f64) -> Result<LayerProject, EditError> {
    if !(0.0..=MAX_KEN_BURNS_STRENGTH).contains(&strength) {
        return Err(EditError::KenBurnsStrength { strength });
    }
    let layer = layer_ref(project, key.layer)?;
    let aspect = frame_aspect(project, layer);
    let frame = project.output.frame_rate.frame_duration();
    change_layer(project, key.layer, |layer| {
        let held = held_mut(layer, key)?;
        let clip = &held.clip;
        if !clip.is_image() || clip.is_text() || clip.is_censor() {
            return Err(EditError::NotImage { key });
        }
        let last = clip.duration.saturating_sub(frame);
        if last <= Time::ZERO {
            return Err(EditError::OutsideClip { key, at: last });
        }
        let plan = ken_burns_plan(preset, strength, seed, aspect, source_aspect);
        let relative = aspect / source_aspect;
        let cover = if relative <= 1.0 { 1.0 / relative } else { 1.0 };
        // A placement of the flat plan, as zoom over `cover` and the centre of the picture.
        let view = |place: crate::project::ClipPlacement| {
            let height = place.width * relative;
            [place.width / cover, place.x + place.width / 2.0, place.y + height / 2.0]
        };
        let (from, to) = (view(plan.start), view(plan.end));
        let content = &mut held.content;
        content.fit = ContentFit::Cover;
        content.zoom = from[0];
        content.pan = [from[1], from[2]];
        for (i, property) in [ContentProperty::Zoom, ContentProperty::PanX, ContentProperty::PanY].into_iter().enumerate() {
            content.keyframes.insert(property, vec![Keyframe { at: Time::ZERO, value: from[i], easing: Easing::EaseInOut }, Keyframe { at: last, value: to[i], easing: Easing::Linear }]);
        }
        Ok(())
    })
}

/// Reframes clip `key` to follow motion track `track_id` of its source: the clip shows `cover`
/// with the zoom that makes the reframe window fill the frame, and pan keyframes at the output
/// frames the simplified path keeps (see [`crate::reframe`]). The layer frame stays the whole
/// output. `output_size`, when given, first becomes the size of the output.
pub fn auto_reframe_content(project: &LayerProject, key: ClipKey, track_id: u32, options: &crate::reframe::ReframeOptions, output_size: Option<(u32, u32)>) -> Result<LayerProject, EditError> {
    use crate::reframe::{crop_path, crop_size, simplify_path};
    writable(project, key.layer)?;
    let layer = layer_ref(project, key.layer)?;
    let held = layer.clips.get(key.clip).ok_or(EditError::ClipNotFound { key })?;
    let clip = &held.clip;
    let track = project.motion_tracks.iter().find(|track| track.id == track_id && track.media_path == clip.source).ok_or(EditError::MotionTrackNotFound { id: track_id })?;
    let mut next = project.clone();
    if let Some((width, height)) = output_size {
        next.output.width = width;
        next.output.height = height;
    }
    let rate = next.output.frame_rate;
    let clip_start = layer.start.saturating_add(clip.start);
    let first = rate.frame_at(clip_start).max(0);
    let end = clip_start.saturating_add(clip.duration);
    let count = (rate.frames_before(end) - first).max(1);
    let offsets: Vec<Time> = (0..count).filter_map(|i| rate.frame_start(first + i)).map(|t| t.max(clip_start).saturating_sub(clip_start)).collect();
    let subject: Vec<Option<[f64; 2]>> = offsets.iter().map(|offset| track.point_at(clip.source_time_at(*offset), 0.0).map(|p| [p.cx, p.cy])).collect();
    let frame_seconds = seconds(rate.frame_duration());
    let size = crop_size(track.aspect, options.target_aspect);
    let path = crop_path(&subject, frame_seconds, size, options).ok_or(EditError::MotionTrackNotFound { id: track_id })?;
    let mut tolerance = options.tolerance.max(1e-6);
    let mut kept = simplify_path(&path, tolerance);
    while kept.len() > crate::keyframe::MAX_KEYFRAMES {
        tolerance *= 2.0;
        kept = simplify_path(&path, tolerance);
    }
    // The window fills the frame: the source is 1/size of the frame, and its centre sits so that
    // the window's centre is at the centre of the frame.
    let target_aspect = options.target_aspect;
    let relative = target_aspect / track.aspect;
    let cover = if relative <= 1.0 { 1.0 / relative } else { 1.0 };
    let zoom = (1.0 / size[0]) / cover;
    let limit = crate::layer::MAX_LAYER_OFFSET;
    let mut pan_x = Vec::new();
    let mut pan_y = Vec::new();
    for index in kept {
        let [cx, cy] = path[index];
        pan_x.push(Keyframe { at: offsets[index], value: (0.5 + (0.5 - cx) / size[0]).clamp(-limit, limit), easing: Easing::Linear });
        pan_y.push(Keyframe { at: offsets[index], value: (0.5 + (0.5 - cy) / size[1]).clamp(-limit, limit), easing: Easing::Linear });
    }
    let target = layer_mut(&mut next, key.layer)?;
    target.motion.lock = None;
    let content = &mut held_mut(target, key)?.content;
    content.fit = ContentFit::Cover;
    content.zoom = zoom.clamp(*crate::layer::SCALE_RANGE.start(), *crate::layer::SCALE_RANGE.end());
    content.pan = [pan_x[0].value, pan_y[0].value];
    content.keyframes.insert(ContentProperty::PanX, pan_x);
    content.keyframes.insert(ContentProperty::PanY, pan_y);
    finish(next)
}

// ---------------------------------------------------------------------------------------------
// Baking a follow.

/// Where a follow puts a layer at one time: the values of its X, Y, Scale and Rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerPose {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub rotation: f64,
}

/// Turns the follow of layer `id` into layer keyframes: X and Y at every output frame of the layer
/// (every few frames past [`crate::keyframe::MAX_KEYFRAMES`]), Scale when the follow follows the
/// scale and Rotation when it follows the turn, each at `pose(t)` for `t` from the start of the
/// layer; then the follow goes. The keyframes replace those of the same properties. A follow in
/// perspective is refused. `pose` comes from the schedule of the layer model (phase 2); a time it
/// has no pose for is refused with that time.
pub fn bake_layer_follow(project: &LayerProject, id: LayerId, pose: impl Fn(Time) -> Result<LayerPose, EditError>) -> Result<LayerProject, EditError> {
    writable(project, id)?;
    let layer = layer_ref(project, id)?;
    let follow = layer.motion.follow.ok_or(EditError::NotFollowing { id })?;
    if follow.perspective {
        return Err(EditError::BakePerspective { id });
    }
    let rate = project.output.frame_rate;
    let first = rate.frame_at(layer.start).max(0);
    let end = layer.end().unwrap_or(layer.start);
    let count = (rate.frames_before(end) - first).max(1) as usize;
    let max = crate::keyframe::MAX_KEYFRAMES;
    let step = count.div_ceil(max - 1).max(1);
    let mut times: Vec<Time> = (0..count).step_by(step).filter_map(|i| rate.frame_start(first + i as i64)).map(|t| t.max(layer.start).saturating_sub(layer.start)).collect();
    let last = rate.frame_start(first + count as i64 - 1).unwrap_or(layer.start).max(layer.start).saturating_sub(layer.start);
    if step > 1 && times.last().is_none_or(|at| *at < last) {
        times.push(last);
    }
    times.dedup();
    let mut baked: [Vec<Keyframe>; 4] = Default::default();
    for at in times {
        let pose = pose(at)?;
        let values = [
            pose.x.clamp(-crate::layer::MAX_LAYER_OFFSET, crate::layer::MAX_LAYER_OFFSET),
            pose.y.clamp(-crate::layer::MAX_LAYER_OFFSET, crate::layer::MAX_LAYER_OFFSET),
            pose.scale.clamp(*crate::layer::SCALE_RANGE.start(), *crate::layer::SCALE_RANGE.end()),
            pose.rotation.clamp(-crate::keyframe::MAX_ROTATION, crate::keyframe::MAX_ROTATION),
        ];
        for (list, value) in baked.iter_mut().zip(values) {
            list.push(Keyframe { at, value, easing: Easing::Linear });
        }
    }
    let [x, y, scale, rotation] = baked;
    change_layer(project, id, |layer| {
        let keyframes = &mut layer.motion.keyframes;
        keyframes.insert(LayerProperty::X, x);
        keyframes.insert(LayerProperty::Y, y);
        if follow.link.follow_scale {
            keyframes.insert(LayerProperty::Scale, scale);
        }
        if follow.link.follow_rotation {
            keyframes.insert(LayerProperty::Rotation, rotation);
        }
        layer.motion.follow = None;
        Ok(())
    })
}

// ---------------------------------------------------------------------------------------------
// Pasting attributes.

/// Which groups of attributes [`paste_layer_attributes`] copies ("Chuyển động layer", user
/// decision 22 of 2026-12-13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayerAttributes {
    pub motion: bool,
    pub frame: bool,
    pub effects: bool,
}

/// A part of a paste left out for one target, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct PasteSkip {
    pub id: LayerId,
    pub part: &'static str,
    pub reason: &'static str,
}

/// Copies the chosen attributes of layer `from` onto layers `to`, in one step. What a target
/// cannot take is left out and reported, never silently: the frame's `auto_size` on a layer that
/// cannot have it (see [`crate::layer_render::takes_auto_size`]; the rest of the frame is copied), a follow of the target itself (the rest of
/// the motion is copied), and the source itself as a target.
pub fn paste_layer_attributes(project: &LayerProject, from: LayerId, to: &[LayerId], parts: LayerAttributes) -> Result<(LayerProject, Vec<PasteSkip>), EditError> {
    let source = layer_ref(project, from)?.clone();
    let mut next = project.clone();
    let mut skipped = Vec::new();
    for id in to {
        writable(project, *id)?;
        if *id == from {
            skipped.push(PasteSkip { id: *id, part: "all", reason: "the layer copied from" });
            continue;
        }
        let target = layer_mut(&mut next, *id)?;
        if parts.frame {
            let mut frame = source.frame.clone();
            if frame.auto_size && !crate::layer_render::takes_auto_size(target) {
                frame.auto_size = false;
                skipped.push(PasteSkip { id: *id, part: "frame.auto_size", reason: "only a text, subtitle, video or sticker layer has its frame pushed out by its content" });
            }
            target.frame = frame;
        }
        if parts.motion {
            let mut motion = source.motion.clone();
            if motion.follow.is_some_and(|follow| follow.ref_layer == *id) {
                motion.follow = None;
                skipped.push(PasteSkip { id: *id, part: "motion.follow", reason: "a layer cannot follow an object of its own clip" });
            }
            target.motion = motion;
        }
        if parts.effects {
            target.effects = source.effects.clone();
        }
    }
    Ok((finish(next)?, skipped))
}

/// Copies the content of clip `from` (fit, pan, zoom, turn, crop, opacity, keyframes) onto clips
/// `to`, in one step: the "Transform" group of a clip paste (user decision 22 of 2026-12-13).
pub fn paste_clip_content(project: &LayerProject, from: ClipKey, to: &[ClipKey]) -> Result<LayerProject, EditError> {
    let content = layer_ref(project, from.layer)?.clips.get(from.clip).ok_or(EditError::ClipNotFound { key: from })?.content.clone();
    let mut next = project.clone();
    for key in to {
        writable(project, key.layer)?;
        held_mut(layer_mut(&mut next, key.layer)?, *key)?.content = content.clone();
    }
    finish(next)
}

// ---------------------------------------------------------------------------------------------
// Undo.

/// Snapshot undo and redo over a layer project, keeping at most `depth` undo steps; the layer
/// model's counterpart of [`crate::edit::EditHistory`].
#[derive(Debug, Clone)]
pub struct LayerHistory {
    current: LayerProject,
    undo: VecDeque<LayerProject>,
    redo: Vec<LayerProject>,
    depth: usize,
}

impl LayerHistory {
    pub fn new(project: LayerProject, depth: usize) -> Self {
        Self { current: project, undo: VecDeque::new(), redo: Vec::new(), depth }
    }

    pub fn current(&self) -> &LayerProject {
        &self.current
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Runs `command` on the current project and records the result as one step. A refused
    /// command, or one that changes nothing, adds no step.
    pub fn apply(&mut self, command: impl FnOnce(&LayerProject) -> Result<LayerProject, EditError>) -> Result<&LayerProject, EditError> {
        let next = command(&self.current)?;
        if next != self.current {
            let previous = std::mem::replace(&mut self.current, next);
            if self.depth > 0 {
                if self.undo.len() == self.depth {
                    self.undo.pop_front();
                }
                self.undo.push_back(previous);
            }
            self.redo.clear();
        }
        Ok(&self.current)
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop_back() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.current, previous));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        let previous = std::mem::replace(&mut self.current, next);
        self.undo.push_back(previous);
        true
    }
}

/// The value of `property` of a layer's motion at `at` (from its start): the keyframes when it
/// has some, else the static value.
pub fn layer_value_at(motion: &LayerMotion, property: LayerProperty, at: Time) -> f64 {
    if let Some(value) = motion.keyframes.get(&property).and_then(|keys| sample_keyframes(keys, at)) {
        return value;
    }
    match property {
        LayerProperty::X => motion.x,
        LayerProperty::Y => motion.y,
        LayerProperty::Scale => motion.scale,
        LayerProperty::Rotation => motion.rotation,
        LayerProperty::SkewX => motion.skew_x,
        LayerProperty::SkewY => motion.skew_y,
        LayerProperty::Opacity => motion.opacity,
    }
}
