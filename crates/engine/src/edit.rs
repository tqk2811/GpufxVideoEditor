//! Timeline edit commands: pure functions from a project to a new project or a typed error.
//!
//! No command touches its input. Each result has passed [`crate::validate`] with
//! [`crate::AcceptAll`], and a command that cannot produce a valid project returns an error.
//!
//! # Rules
//!
//! * **Clip order.** A command that changes a track leaves its clips sorted by `start`, with
//!   [`Transition::after_clip`] renumbered. A [`ClipKey`] names a clip of the project passed in;
//!   [`clip_at`] finds a clip again in the result.
//! * **Moving.** A clip never overlaps another and never pushes one: it lands at the valid start
//!   nearest the one asked for, the earlier one on a tie, see [`nearest_free_start`]. A clip that
//!   really moves loses the transitions touching it, because they require touching clips.
//! * **Trimming.** An edge holding a transition cannot be trimmed, because the cut would leave the
//!   neighbouring clip. Remove the transition first.
//! * **Splitting.** The two halves play exactly what the clip played, frame for frame and sample
//!   for sample. Audio reads source samples relative to rounded positions, so a cut at an arbitrary
//!   tick can shift the second half by one sample; the cut moves to the nearest tick where it does
//!   not (at most 14 ticks away, under 0.2 ms; the picture does not depend on the cut). A fade
//!   cannot be divided between two clips, so a cut inside a fade is refused, as is a cut inside a
//!   transition window.
//! * **Speed.** A clip at another speed keeps every source position exactly across a split or a
//!   start trim: both land on a multiple of [`Clip::speed_grid`] (at most 11 ms away, and never
//!   before the requested position on a trim). [`set_speed`] keeps the source range constant and
//!   refuses what cannot follow it. Sound positions at a cut can differ by a sample at another
//!   speed; the time stretcher starts a new grain chain there.
//! * **Keyframes.** A keyframe stays on the source frame under it: a start trim and a source-in trim
//!   move it back by what was cut, the second half of a split counts from the cut, a speed change
//!   scales it, and an end trim or a move leaves it. A keyframe that lands outside the clip is kept:
//!   the curve inside does not change, and growing the clip again brings it back. [`set_keyframe`]
//!   and [`remove_keyframe`] only work inside the clip.
//! * **Holds.** An enter or exit animation with a negative duration adds a still to the clip (see
//!   [`Clip::hold_start`]), which is part of its `duration`. Setting, changing or removing one
//!   ripples: the clip grows or shrinks at that edge and every later clip of the same track moves
//!   by as much, and the keyframes keep their place on the moving part. A hold and a transition
//!   never share a cut: [`set_animation_report`] removes the transition on an edge that gets a hold,
//!   and [`add_transition_report`] turns the holds on its cut into plain animations of the same
//!   length. Trims, splits and speed changes act on the moving part and keep the holds; a split
//!   inside a hold is refused.
//! * **Locked tracks.** Every command that changes the clips, effects or transitions of a locked
//!   track is refused with [`EditError::TrackLocked`], so that every caller gets the same rule.
//!   A move is refused when either its source track or its target track is locked. Locking and
//!   hiding themselves stay possible, as does adding a track.
//! * **Markers and beats.** A marker counts in timeline time, so no clip edit moves it. Beats are
//!   kept per source file in [`Project::beats`], in the time of that source, so they follow the
//!   sound through every edit without being touched: a move, a trim, a split (both halves share the
//!   list) or a speed change only changes which of them a clip plays and where, see
//!   [`Project::clip_beat_times`]. Setting them through a clip ([`set_beats`]) is refused on a
//!   locked track and changes the list of every clip of that source; [`set_source_beats`] names
//!   the source itself. Markers belong to no track.

use crate::audio_schedule::sample_position;
use crate::frame_rate::FrameRate;
use crate::keyframe::{keyframe_tolerance, nearest_keyframe_inside, sample_keyframes, upsert_keyframe, ClipProperty, Easing, Keyframe, KeyframeTarget};
use crate::keyframe::ClipMotion;
use crate::ken_burns::{plan as ken_burns_plan, KenBurnsPreset, MAX_KEN_BURNS_STRENGTH};
use crate::project::{PlacedRect, ClipPlacement, speed_in_range, speed_milli, Clip, ClipAnimation, ClipBeats, ClipDenoise, ClipMatte, ClipVoice, Effect, Marker, Project, SubtitleTrack, TextContent, Track, TrackKind, Transition, SPEED_SCALE, TEXT_SOURCE, CensorContent, EffectRegion, CENSOR_SOURCE, ADJUSTMENT_SOURCE, Compound, COMPOUND_SOURCE_PREFIX, MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_WIDTH, MIN_PLACEMENT_WIDTH};
use crate::tracking::{Follow, MotionTrack, TrackLock, TrackSample};
use crate::render::ClipKey;
use crate::speed_ramp::SpeedRamp;
use crate::time::Time;
use crate::validate::{validate, AcceptAll, ValidationError};
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::fmt;

/// Why an edit command was refused. The input project is unchanged in every case.
#[derive(Debug, Clone, PartialEq)]
pub enum EditError {
    /// No track has this index.
    TrackNotFound { track: usize },
    /// The track has no clip with this index.
    ClipNotFound { key: ClipKey },
    /// The clip has no effect with this index.
    EffectNotFound { key: ClipKey, effect: usize },
    /// The track has no transition after this clip.
    TransitionNotFound { track: usize, after_clip: usize },
    /// The target track does not take this clip: between an audio track and a picture track, or
    /// onto a picture track of a kind that refuses it (see [`TrackKind::accepts_clip`]).
    TrackKindMismatch { from: TrackKind, to: TrackKind },
    /// The target track has no valid position for the clip.
    NoRoom { track: usize },
    /// The clip would overlap another clip of the track.
    Overlap { track: usize, start: Time, end: Time },
    /// Time arithmetic overflowed.
    TimeOverflow { key: ClipKey },
    /// The edge to trim holds a transition; `edge` is `start` or `end`.
    TransitionOnEdge { key: ClipKey, edge: &'static str },
    /// Extending the start would read before the beginning of the source.
    BeforeSourceStart { key: ClipKey, source_in: Time },
    /// The cut is not strictly inside the clip, or no cut near it keeps the audio aligned.
    SplitOutsideClip { key: ClipKey, at: Time },
    /// The cut falls inside a fade of the clip.
    SplitInsideFade { key: ClipKey, at: Time },
    /// The cut falls inside the window of a transition of the clip.
    SplitInsideTransition { key: ClipKey, at: Time },
    /// The split point is inside a hold of the clip.
    SplitInsideHold { key: ClipKey, at: Time },
    /// The track is locked: nothing on it can be changed.
    TrackLocked { track: usize },
    /// At this speed the clip would need to last past the start of the next clip.
    SpeedOverlap { key: ClipKey, end: Time, next_start: Time },
    /// A still image or a text clip has no playback speed to change.
    SpeedOfImage { key: ClipKey },
    /// A clip with a speed ramp cannot be split or frozen: the curve covers the whole clip.
    RampedClip { key: ClipKey },
    /// A freeze frame needs a video clip that is not a still or a freeze frame already.
    FreezeOfStill { key: ClipKey },
    /// A freeze frame must last longer than zero.
    FreezeLength { key: ClipKey, length: Time },
    /// A still image or a text clip has no source to play backwards.
    ReverseOfStill { key: ClipKey },
    /// A keyframe time is not inside the clip.
    KeyframeOutsideClip { key: ClipKey, at: Time },
    /// There is no keyframe at this time.
    KeyframeNotFound { key: ClipKey, at: Time },
    /// A number of the place of the clip was set while the clip has no place yet.
    NoPlacement { key: ClipKey },
    /// The clip is no text clip, so it has no text to change.
    NotText { key: ClipKey },
    /// The project has no marker at this index.
    MarkerNotFound { marker: usize },
    /// The clip is no censor region.
    NotCensor { key: ClipKey },
    /// The project has no motion track with this id.
    MotionTrackNotFound { id: u32 },
    /// A tracker run ended after its motion track changed under it: another file, or the sample
    /// it started from moved or went. Its samples would no longer fit, so none are written.
    TrackRunStale { id: u32 },
    /// The clip follows no motion track.
    NotFollowing { key: ClipKey },
    /// The clip follows or locks with its corners pinned in perspective, which keyframes cannot hold.
    BakePerspective { key: ClipKey },
    /// The clip is not locked to a motion track.
    NotLocked { key: ClipKey },
    /// The clip is not a compound clip.
    NotCompound { key: ClipKey },
    /// Making or breaking apart a compound clip is refused; `reason` says why.
    CompoundRefused { reason: &'static str },
    /// The clip is no still image (Ken Burns moves an image file, not text, a censor box or a video).
    NotImage { key: ClipKey },
    /// The Ken Burns strength is not from 0 to [`MAX_KEN_BURNS_STRENGTH`].
    KenBurnsStrength { strength: f64 },
    /// The values set for the plugin parameters of the clip's audio filter are refused: an id no
    /// plugin of the filter has, a value outside its range, or a clip without an audio filter.
    AudioFilterParams { key: ClipKey, problem: String },
    /// The result would not pass validation.
    Invalid(Vec<ValidationError>),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use EditError::*;
        match self {
            TrackNotFound { track } => write!(f, "track {track} does not exist"),
            ClipNotFound { key } => write!(f, "track {}: clip {} does not exist", key.track, key.clip),
            NotCompound { key } => write!(f, "track {}, clip {}: not a compound clip", key.track, key.clip),
            CompoundRefused { reason } => write!(f, "{reason}"),
            EffectNotFound { key, effect } => {
                write!(f, "track {}, clip {}: effect {effect} does not exist", key.track, key.clip)
            }
            TransitionNotFound { track, after_clip } => {
                write!(f, "track {track}: no transition after clip {after_clip}")
            }
            TrackKindMismatch { from, to } => {
                write!(f, "a clip cannot move from a {from:?} track to a {to:?} track")
            }
            NoRoom { track } => write!(f, "track {track}: no room for the clip"),
            Overlap { track, start, end } => {
                write!(f, "track {track}: {start} to {end} overlaps another clip")
            }
            TimeOverflow { key } => {
                write!(f, "track {}, clip {}: time overflow", key.track, key.clip)
            }
            TransitionOnEdge { key, edge } => write!(
                f,
                "track {}, clip {}: the {edge} edge holds a transition",
                key.track, key.clip
            ),
            BeforeSourceStart { key, source_in } => write!(
                f,
                "track {}, clip {}: source_in {source_in} would be negative",
                key.track, key.clip
            ),
            SplitOutsideClip { key, at } => {
                write!(f, "track {}, clip {}: cannot split at {at}", key.track, key.clip)
            }
            SplitInsideFade { key, at } => {
                write!(f, "track {}, clip {}: {at} is inside a fade", key.track, key.clip)
            }
            SplitInsideTransition { key, at } => write!(
                f,
                "track {}, clip {}: {at} is inside a transition window",
                key.track, key.clip
            ),
            SplitInsideHold { key, at } => write!(f, "track {}, clip {}: {at} is inside a hold", key.track, key.clip),
            TrackLocked { track } => write!(f, "track {track} is locked"),
            SpeedOverlap { key, end, next_start } => write!(
                f,
                "track {}, clip {}: at this speed the clip ends at {end}, past the next clip at {next_start}",
                key.track, key.clip
            ),
            SpeedOfImage { key } => write!(f, "track {}, clip {}: an image has no speed", key.track, key.clip),
            RampedClip { key } => write!(f, "track {}, clip {}: a clip with a speed ramp cannot be split or frozen; remove the ramp first", key.track, key.clip),
            FreezeOfStill { key } => write!(f, "track {}, clip {}: only a moving video clip can be frozen", key.track, key.clip),
            FreezeLength { key, length } => write!(f, "track {}, clip {}: a freeze frame of {length} must last longer than zero", key.track, key.clip),
            ReverseOfStill { key } => write!(f, "track {}, clip {}: a still cannot play backwards", key.track, key.clip),
            KeyframeOutsideClip { key, at } => write!(f, "track {}, clip {}: {at} is outside the clip", key.track, key.clip),
            KeyframeNotFound { key, at } => write!(f, "track {}, clip {}: no keyframe at {at}", key.track, key.clip),
            NoPlacement { key } => write!(f, "track {}, clip {}: the clip has no placement yet", key.track, key.clip),
            NotText { key } => write!(f, "track {}, clip {}: the clip shows no text", key.track, key.clip),
            NotCensor { key } => write!(f, "track {}, clip {}: the clip is no censor region", key.track, key.clip),
            MotionTrackNotFound { id } => write!(f, "motion track {id} does not exist"),
            TrackRunStale { id } => write!(f, "motion track {id} changed while it was being tracked; the run was not written"),
            MarkerNotFound { marker } => write!(f, "marker {marker} does not exist"),
            NotFollowing { key } => write!(f, "track {}, clip {}: the clip follows no motion track", key.track, key.clip),
            BakePerspective { key } => write!(f, "track {}, clip {}: a follow or lock in perspective (corner pin) cannot be baked into keyframes", key.track, key.clip),
            NotLocked { key } => write!(f, "track {}, clip {}: the clip is not locked to a motion track", key.track, key.clip),
            NotImage { key } => write!(f, "track {}, clip {}: the clip is no still image", key.track, key.clip),
            AudioFilterParams { key, problem } => write!(f, "track {}, clip {}: audio filter parameters: {problem}", key.track, key.clip),
            KenBurnsStrength { strength } => write!(f, "the Ken Burns strength {strength} is outside 0 to {MAX_KEN_BURNS_STRENGTH}"),
            Invalid(errors) => {
                write!(f, "the result is not valid:")?;
                for error in errors {
                    write!(f, " {error};")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for EditError {}

pub(crate) fn finish(before: &Project, mut project: Project) -> Result<Project, EditError> {
    // Follows are kept on their reference by the source time of their anchor, whatever the command
    // did to the clip indices (see [`Project::repair_follows`]).
    project.repair_follows(before);
    let errors = validate(&project, &AcceptAll);
    if errors.is_empty() {
        Ok(project)
    } else {
        Err(EditError::Invalid(errors))
    }
}

fn track_of(project: &Project, track: usize) -> Result<&Track, EditError> {
    project.tracks.get(track).ok_or(EditError::TrackNotFound { track })
}

fn track_mut(project: &mut Project, track: usize) -> Result<&mut Track, EditError> {
    project.tracks.get_mut(track).ok_or(EditError::TrackNotFound { track })
}

/// Refuses a command that would change `track` while it is locked.
pub(crate) fn unlocked(project: &Project, track: usize) -> Result<(), EditError> {
    if track_of(project, track)?.locked {
        Err(EditError::TrackLocked { track })
    } else {
        Ok(())
    }
}

pub(crate) fn clip_of(project: &Project, key: ClipKey) -> Result<&Clip, EditError> {
    track_of(project, key.track)?
        .clips
        .get(key.clip)
        .ok_or(EditError::ClipNotFound { key })
}

pub(crate) fn clip_mut(project: &mut Project, key: ClipKey) -> Result<&mut Clip, EditError> {
    track_mut(project, key.track)?
        .clips
        .get_mut(key.clip)
        .ok_or(EditError::ClipNotFound { key })
}

/// Sorts the clips by start and renumbers the transitions. Clips joined by a transition touch, so
/// they stay neighbours and `after_clip + 1` still names the later one.
fn sort_track(track: &mut Track) {
    let mut order: Vec<usize> = (0..track.clips.len()).collect();
    order.sort_by_key(|&i| (track.clips[i].start, i));
    let mut new_index = vec![0; order.len()];
    for (new, &old) in order.iter().enumerate() {
        new_index[old] = new;
    }
    let mut old_clips: Vec<Option<Clip>> = std::mem::take(&mut track.clips).into_iter().map(Some).collect();
    track.clips = order.iter().filter_map(|&old| old_clips[old].take()).collect();
    for transition in &mut track.transitions {
        if let Some(&new) = new_index.get(transition.after_clip) {
            transition.after_clip = new;
        }
    }
    track.transitions.sort_by_key(|transition| transition.after_clip);
}

/// Removes clip `index`, the transitions touching it, and renumbers the rest.
fn remove_clip_at(track: &mut Track, index: usize) -> Clip {
    track
        .transitions
        .retain(|tr| tr.after_clip != index && tr.after_clip.checked_add(1) != Some(index));
    for transition in &mut track.transitions {
        if transition.after_clip > index {
            transition.after_clip -= 1;
        }
    }
    track.clips.remove(index)
}

fn overlaps_other(track: &Track, ignore: Option<usize>, start: Time, end: Time) -> bool {
    track.clips.iter().enumerate().any(|(i, other)| {
        Some(i) != ignore && other.start < end && other.start.saturating_add(other.duration) > start
    })
}

/// The valid start for a clip of `duration` nearest `desired` on `track`, not counting clip
/// `ignore`. The earlier position wins a tie. `None` when the duration is not positive or no
/// position fits.
pub fn nearest_free_start(
    track: &Track,
    ignore: Option<usize>,
    duration: Time,
    desired: Time,
) -> Option<Time> {
    if duration <= Time::ZERO {
        return None;
    }
    let mut others: Vec<(Time, Time)> = track
        .clips
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != ignore)
        .map(|(_, clip)| (clip.start, clip.start.saturating_add(clip.duration)))
        .collect();
    others.sort();

    let mut best: Option<(i128, Time)> = None;
    let mut consider = |gap_start: Time, gap_end: Time| {
        let Some(last) = gap_end.checked_sub(duration) else {
            return;
        };
        if last < gap_start {
            return;
        }
        let candidate = desired.clamp(gap_start, last);
        let distance = (i128::from(candidate.ticks()) - i128::from(desired.ticks())).abs();
        if best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, candidate));
        }
    };
    let mut cursor = Time::ZERO;
    for (start, end) in others {
        consider(cursor, start);
        cursor = cursor.max(end);
    }
    consider(cursor, Time::MAX);
    best.map(|(_, start)| start)
}

/// The clip of `track` that starts exactly at `start`.
pub fn clip_at(project: &Project, track: usize, start: Time) -> Option<ClipKey> {
    let clip = project.tracks.get(track)?.clips.iter().position(|c| c.start == start)?;
    Some(ClipKey { track, clip })
}

/// Appends an empty track above the others.
pub fn add_track(project: &Project, kind: TrackKind) -> Result<Project, EditError> {
    let mut next = project.clone();
    next.tracks.push(Track {
        kind,
        clips: Vec::new(),
        transitions: Vec::new(),
        locked: false,
        hidden: false,
        subtitle: None,
    });
    finish(project, next)
}

/// Removes `track` with its clips and transitions; the tracks above move down one place. Refused
/// while the track is locked.
pub fn remove_track(project: &Project, track: usize) -> Result<Project, EditError> {
    unlocked(project, track)?;
    let mut next = project.clone();
    next.tracks.remove(track);
    // The follows of the tracks above keep their reference; those on the removed track lose it.
    for clip in next.tracks.iter_mut().flat_map(|t| t.clips.iter_mut()) {
        if let Some(follow) = clip.follow.as_mut() {
            if follow.ref_track == track {
                clip.follow = None;
            } else if follow.ref_track > track {
                follow.ref_track -= 1;
            }
        }
    }
    finish(project, next)
}

/// Appends a subtitle track above the others holding `clips`, as one command: an import of a
/// whole subtitle file is one undo step. Refused when two clips overlap, and as invalid like
/// [`add_clip`].
pub fn add_subtitle_track(project: &Project, subtitle: SubtitleTrack, clips: Vec<Clip>) -> Result<Project, EditError> {
    let mut next = project.clone();
    let track = next.tracks.len();
    let mut target = Track { kind: TrackKind::Text, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: Some(subtitle) };
    sort_track(&mut target);
    for pair in target.clips.windows(2) {
        let end = pair[0].start.saturating_add(pair[0].duration);
        if pair[1].start < end {
            return Err(EditError::Overlap { track, start: pair[1].start, end: pair[1].start.saturating_add(pair[1].duration) });
        }
    }
    next.tracks.push(target);
    finish(project, next)
}

/// The new look of one clip of a track, for [`restyle_track`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClipRestyle {
    /// Index of the clip in its track.
    pub clip: usize,
    pub text: TextContent,
    pub animation: ClipAnimation,
    /// The new place; `None` leaves it as it is.
    pub placement: Option<ClipPlacement>,
}

/// Sets what makes `track` a subtitle track and gives the clips `restyled` their new look, as
/// one command. The time of every clip stays. Refused on a locked track, for a clip that is not
/// there or is not a text.
pub fn restyle_track(project: &Project, track: usize, subtitle: Option<SubtitleTrack>, restyled: Vec<ClipRestyle>) -> Result<Project, EditError> {
    unlocked(project, track)?;
    let mut next = project.clone();
    let target = track_mut(&mut next, track)?;
    target.subtitle = subtitle;
    for change in restyled {
        let key = ClipKey { track, clip: change.clip };
        let clip = target.clips.get_mut(change.clip).ok_or(EditError::ClipNotFound { key })?;
        if !clip.is_text() {
            return Err(EditError::NotText { key });
        }
        clip.text = Some(change.text);
        clip.animation = change.animation;
        if let Some(placement) = change.placement {
            clip.placement = Some(placement);
        }
    }
    finish(project, next)
}

/// Sets whether every edit of `track` is refused.
pub fn set_track_locked(project: &Project, track: usize, locked: bool) -> Result<Project, EditError> {
    let mut next = project.clone();
    track_mut(&mut next, track)?.locked = locked;
    finish(project, next)
}

/// Sets whether `track` is left out of the picture and the sound.
pub fn set_track_hidden(project: &Project, track: usize, hidden: bool) -> Result<Project, EditError> {
    let mut next = project.clone();
    track_mut(&mut next, track)?.hidden = hidden;
    finish(project, next)
}

/// Adds a clip to `track` at its own `start`. Refuses a position taken by another clip; use
/// [`nearest_free_start`] to pick a free one.
pub fn add_clip(project: &Project, track: usize, clip: Clip) -> Result<Project, EditError> {
    unlocked(project, track)?;
    let mut next = project.clone();
    let target = track_mut(&mut next, track)?;
    if let Some(end) = clip.end() {
        if overlaps_other(target, None, clip.start, end) {
            return Err(EditError::Overlap {
                track,
                start: clip.start,
                end,
            });
        }
    }
    target.clips.push(clip);
    sort_track(target);
    finish(project, next)
}

/// Adds a text clip showing `text` to `track`, from `start` for `duration`. Refused like
/// [`add_clip`] where another clip is, and as invalid on an audio track or with bad text.
pub fn add_text_clip(project: &Project, track: usize, start: Time, duration: Time, text: TextContent) -> Result<Project, EditError> {
    add_clip(project, track, text_clip(start, duration, text))
}

/// A text clip showing `text` from `start` for `duration`, with nothing else set.
pub fn text_clip(start: Time, duration: Time, text: TextContent) -> Clip {
    Clip {
        source: TEXT_SOURCE.to_owned(),
        start,
        source_in: Time::ZERO,
        duration,
        effects: Vec::new(),
        gain_db: 0.0,
        muted: false,
        fade_in: Time::ZERO,
        fade_out: Time::ZERO,
        speed: 1.0,
        placement: None,
        motion: ClipMotion::default(),
        text: Some(text),
        animation: ClipAnimation::default(),
        denoise: Default::default(),
        voice: Default::default(), audio_filter: None, audio_filter_params: Default::default(),
        reverse: false,
        matte: Default::default(),
        follow: None,
        lock: None,
        censor: None, slot: None, crop: None,
        ramp: None,
        freeze: false,
    }
}

/// Replaces the content and style of a text clip. Its time on the timeline does not change.
pub fn set_text(project: &Project, key: ClipKey, text: TextContent) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    if !clip_of(project, key)?.is_text() {
        return Err(EditError::NotText { key });
    }
    let mut next = project.clone();
    clip_mut(&mut next, key)?.text = Some(text);
    finish(project, next)
}

/// Replaces the preset animations of a clip. Its time on the timeline changes only with its holds
/// (see the module rules); a transition on an edge that gets a hold is removed.
pub fn set_animation(project: &Project, key: ClipKey, animation: ClipAnimation) -> Result<Project, EditError> {
    set_animation_report(project, key, animation).map(|(next, _)| next)
}

/// [`set_animation`], also giving the transitions it removed because an edge got a hold.
pub fn set_animation_report(project: &Project, key: ClipKey, animation: ClipAnimation) -> Result<(Project, Vec<Transition>), EditError> {
    unlocked(project, key.track)?;
    clip_of(project, key)?;
    let mut next = project.clone();
    let track = &mut next.tracks[key.track];
    let mut removed = Vec::new();
    let edges = [(animation.enter.as_ref().is_some_and(|a| a.is_hold()), key.clip.checked_sub(1)), (animation.exit.as_ref().is_some_and(|a| a.is_hold()), Some(key.clip))];
    for (hold, after) in edges {
        let Some(after) = after.filter(|_| hold) else { continue };
        if let Some(index) = track.transitions.iter().position(|tr| tr.after_clip == after) {
            removed.push(track.transitions.remove(index));
        }
    }
    retime_animation(track, key.clip, animation).ok_or(EditError::TimeOverflow { key })?;
    finish(project, next).map(|next| (next, removed))
}

/// Gives clip `clip` of `track` its new animation and ripples the change of its holds: the clip
/// grows or shrinks by it, later clips move by it, and the keyframes follow the start hold.
fn retime_animation(track: &mut Track, clip: usize, animation: ClipAnimation) -> Option<()> {
    let changed = &mut track.clips[clip];
    let (old_start, old_end) = (changed.hold_start(), changed.hold_end());
    let old_clip_end = changed.end()?;
    changed.animation = animation;
    let grow_start = changed.hold_start().checked_sub(old_start)?;
    let grow = grow_start.checked_add(changed.hold_end().checked_sub(old_end)?)?;
    if grow == Time::ZERO && grow_start == Time::ZERO {
        return Some(());
    }
    changed.pin_path_span();
    changed.duration = changed.duration.checked_add(grow)?;
    changed.shift_keyframes(grow_start);
    for other in track.clips.iter_mut().skip(clip + 1).filter(|other| other.start >= old_clip_end) {
        other.start = other.start.checked_add(grow)?;
    }
    Some(())
}

/// An edge of a clip whose hold [`add_transition_report`] turned into a plain animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleasedHold {
    pub key: ClipKey,
    /// Enter (the start edge) or exit (the end edge).
    pub group: crate::clip_animation::AnimationGroup,
}

/// Moves a clip to `target_track`, as close to `desired_start` as the other clips allow. A move
/// that ends where the clip already is returns an equal project and keeps its transitions.
pub fn move_clip(
    project: &Project,
    key: ClipKey,
    target_track: usize,
    desired_start: Time,
) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    unlocked(project, target_track)?;
    let clip = clip_of(project, key)?;
    let from = project.tracks[key.track].kind;
    let target = track_of(project, target_track)?;
    if from != target.kind && (!from.shows_picture() || !target.kind.shows_picture() || !target.kind.accepts_clip(clip)) {
        return Err(EditError::TrackKindMismatch { from, to: target.kind });
    }
    let same_track = target_track == key.track;
    let ignore = same_track.then_some(key.clip);
    let start = nearest_free_start(target, ignore, clip.duration, desired_start)
        .ok_or(EditError::NoRoom { track: target_track })?;
    if same_track && start == clip.start {
        return finish(project, project.clone());
    }
    let mut next = project.clone();
    let mut moved = remove_clip_at(&mut next.tracks[key.track], key.clip);
    moved.start = start;
    let destination = &mut next.tracks[target_track];
    destination.clips.push(moved);
    sort_track(destination);
    sort_track(&mut next.tracks[key.track]);
    finish(project, next)
}

fn has_transition_after(track: &Track, clip: usize) -> bool {
    track.transitions.iter().any(|tr| tr.after_clip == clip)
}

fn has_transition_before(track: &Track, clip: usize) -> bool {
    clip.checked_sub(1).is_some_and(|previous| has_transition_after(track, previous))
}

/// Whether `clip` is a text with karaoke on. Its word times count in its source time, so a cut or
/// a trim keeps its `source_in`, unlike any other still, and first writes down the times the words
/// had, since words shared over the cue would otherwise be shared again over each piece.
fn keeps_karaoke_time(clip: &Clip) -> bool {
    clip.text.as_ref().and_then(|text| text.karaoke.as_ref()).is_some_and(|karaoke| karaoke.is_on())
}

/// Writes the word times `clip` has now into its karaoke, each moved `shift` ticks later.
fn freeze_karaoke_words(clip: &mut Clip, shift: i64) {
    let Some(words) = crate::karaoke::clip_words(clip) else { return };
    let shift = Time::from_ticks(shift);
    let moved = words.into_iter().map(|word| crate::karaoke::KaraokeWord { start: word.start.saturating_add(shift), end: word.end.saturating_add(shift), ..word }).collect();
    if let Some(karaoke) = clip.text.as_mut().and_then(|text| text.karaoke.as_mut()) {
        karaoke.words = moved;
    }
}

/// Moves the start edge of a clip to `new_start`, keeping the source frames under the end edge.
pub fn trim_start(project: &Project, key: ClipKey, new_start: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if new_start == clip.start {
        return finish(project, project.clone());
    }
    let track = &project.tracks[key.track];
    if has_transition_before(track, key.clip) {
        return Err(EditError::TransitionOnEdge { key, edge: "start" });
    }
    let overflow = EditError::TimeOverflow { key };
    let end = clip.end().ok_or(overflow.clone())?;
    let new_start = clip.snapped_start(new_start);
    let delta = new_start.checked_sub(clip.start).ok_or(overflow.clone())?;
    if new_start == clip.start {
        return finish(project, project.clone());
    }
    // A still has the same picture at every time, so its edge can go anywhere and it keeps no offset.
    // A karaoke text keeps one, since its word times count in it (see keeps_karaoke_time).
    let karaoke = keeps_karaoke_time(clip);
    // A reversed clip plays its source range from the top down: its start edge shows the end of
    // the range, so trimming it moves that end and source_in stays.
    let mut source_in = if clip.may_be_animated() {
        // Provisional: an animated picture goes on from the same frame, and its edge can still be
        // pulled out past its first frame, where the loop starts.
        clip.source_in.checked_add(clip.source_offset(delta)).ok_or(overflow.clone())?.max(Time::ZERO)
    } else if clip.is_still() && !karaoke {
        Time::ZERO
    } else if clip.plays_reversed() {
        clip.source_in
    } else {
        clip.source_in.checked_add(clip.source_offset(delta)).ok_or(overflow.clone())?
    };
    // Before source 0 the karaoke words move later instead, so they stay where they were on the timeline.
    let words_shift = if karaoke && source_in < Time::ZERO { std::mem::replace(&mut source_in, Time::ZERO).ticks().checked_neg().ok_or(overflow.clone())? } else { 0 };
    if source_in < Time::ZERO {
        return Err(EditError::BeforeSourceStart { key, source_in });
    }
    if overlaps_other(track, Some(key.clip), new_start, end) {
        return Err(EditError::Overlap {
            track: key.track,
            start: new_start,
            end,
        });
    }
    let duration = end.checked_sub(new_start).ok_or(overflow)?;
    let mut next = project.clone();
    let target = &mut next.tracks[key.track];
    let changed = &mut target.clips[key.clip];
    changed.start = new_start;
    if karaoke {
        freeze_karaoke_words(changed, words_shift);
    }
    changed.source_in = source_in;
    changed.pin_path_span();
    changed.duration = duration;
    changed.shift_keyframes(Time::from_ticks(-delta.ticks()));
    sort_track(target);
    finish(project, next)
}

/// Changes where in the source a clip begins, leaving its position on the timeline and the last
/// source frame it plays: reading from later shortens it, reading from earlier lengthens it. The
/// value lands on the grid of [`Clip::speed_grid`], toward the end of the clip, as a start trim does.
/// Only the first frame of the source is exempt: asking for it gets it, at a cost of less than one
/// grid step to where the last frame falls.
pub fn trim_source_in(project: &Project, key: ClipKey, new_source_in: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    // A still has no position in its source: its source_in stays 0 and the clip keeps its length.
    if clip.is_still() {
        let mut next = project.clone();
        next.tracks[key.track].clips[key.clip].source_in = Time::ZERO;
        return finish(project, next);
    }
    let overflow = EditError::TimeOverflow { key };
    let to_first_frame = new_source_in == Time::ZERO;
    let wanted = if to_first_frame { -clip.timeline_ticks(clip.source_in).ticks() } else { clip.timeline_ticks(new_source_in.checked_sub(clip.source_in).ok_or(overflow.clone())?).ticks() };
    let grid = clip.speed_grid();
    let delta = Time::from_ticks(wanted.div_euclid(grid).saturating_add(i64::from(wanted.rem_euclid(grid) != 0)).saturating_mul(grid));
    if delta == Time::ZERO && (!to_first_frame || clip.source_in == Time::ZERO) {
        return finish(project, project.clone());
    }
    let track = &project.tracks[key.track];
    if has_transition_before(track, key.clip) {
        return Err(EditError::TransitionOnEdge { key, edge: "start" });
    }
    if has_transition_after(track, key.clip) {
        return Err(EditError::TransitionOnEdge { key, edge: "end" });
    }
    let source_in = if to_first_frame { Time::ZERO } else { clip.source_in.checked_add(clip.source_offset(delta)).ok_or(overflow.clone())? };
    if source_in < Time::ZERO {
        return Err(EditError::BeforeSourceStart { key, source_in });
    }
    let duration = clip.duration.checked_sub(delta).ok_or(overflow.clone())?;
    let end = clip.start.checked_add(duration).ok_or(overflow)?;
    if overlaps_other(track, Some(key.clip), clip.start, end) {
        return Err(EditError::Overlap { track: key.track, start: clip.start, end });
    }
    let mut next = project.clone();
    let changed = &mut next.tracks[key.track].clips[key.clip];
    changed.source_in = source_in;
    changed.pin_path_span();
    changed.duration = duration;
    // A reversed clip shows source_in at its end: what moves is the end, and the frames under the
    // start, with their keyframes, stay.
    if !clip.plays_reversed() {
        changed.shift_keyframes(Time::from_ticks(-delta.ticks()));
    }
    finish(project, next)
}

/// Moves the end edge of a clip to `new_end`. Whether the source has that much media is for the
/// caller to know; the project does not record source lengths.
pub fn trim_end(project: &Project, key: ClipKey, new_end: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if clip.end() == Some(new_end) {
        return finish(project, project.clone());
    }
    let track = &project.tracks[key.track];
    if has_transition_after(track, key.clip) {
        return Err(EditError::TransitionOnEdge { key, edge: "end" });
    }
    if overlaps_other(track, Some(key.clip), clip.start, new_end) {
        return Err(EditError::Overlap {
            track: key.track,
            start: clip.start,
            end: new_end,
        });
    }
    let duration = new_end
        .checked_sub(clip.start)
        .ok_or(EditError::TimeOverflow { key })?;
    let mut next = project.clone();
    let changed = &mut next.tracks[key.track].clips[key.clip];
    changed.pin_path_span();
    changed.duration = duration;
    // A reversed clip shows source_in at its end edge: the top of its source range, under the start
    // edge, stays, and source_in moves by the source the trim adds or removes.
    if clip.plays_reversed() {
        let top = clip.source_end();
        let source_in = top.checked_sub(changed.source_span()).ok_or(EditError::TimeOverflow { key })?;
        if source_in < Time::ZERO {
            return Err(EditError::BeforeSourceStart { key, source_in });
        }
        changed.source_in = source_in;
    }
    finish(project, next)
}

/// Whether a cut `offset` ticks into `clip` keeps the second half on the source positions it had.
/// At another speed the source position of the cut must be a whole tick, see [`Clip::speed_grid`].
fn cut_keeps_samples(clip: &Clip, offset: i64) -> bool {
    if clip.has_speed() {
        return offset.rem_euclid(clip.speed_grid()) == 0;
    }
    let offset = Time::from_ticks(offset);
    let in_source = sample_position(clip.source_in.saturating_add(offset)) - sample_position(clip.source_in);
    let on_timeline = sample_position(clip.start.saturating_add(offset)) - sample_position(clip.start);
    in_source == on_timeline
}

/// The offset of the cut nearest `wanted` within `earliest..=latest` that is inside the clip and
/// keeps the source positions, the earlier one on a tie. The sample rounding repeats every 15
/// ticks, so looking 14 away is enough at normal speed; at another speed a grid step is.
fn aligned_cut(clip: &Clip, wanted: i64, earliest: i64, latest: i64) -> Option<i64> {
    let allowed = |offset: i64| {
        offset > 0 && offset < clip.duration.ticks() && offset >= earliest && offset <= latest
    };
    (0..15.max(clip.speed_grid())).find_map(|distance| {
        [wanted.saturating_sub(distance), wanted.saturating_add(distance)]
            .into_iter()
            .find(|&offset| allowed(offset) && cut_keeps_samples(clip, offset))
    })
}

/// Splits a clip into two at `at`, or at the nearest tick that keeps the audio aligned (see the
/// module rules). A transition stays with the half that touches it.
pub fn split_clip(project: &Project, key: ClipKey, at: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    let outside = EditError::SplitOutsideClip { key, at };
    if clip.ramp.is_some() {
        return Err(EditError::RampedClip { key });
    }
    let wanted = at.checked_sub(clip.start).ok_or(outside.clone())?;
    if wanted <= Time::ZERO || wanted >= clip.duration {
        return Err(outside);
    }
    let wanted_rest = clip.duration.saturating_sub(wanted);
    if wanted < clip.fade_in || wanted_rest < clip.fade_out {
        return Err(EditError::SplitInsideFade { key, at });
    }

    // The window gives half (rounded down) to the earlier clip and the rest to the later one.
    let track = &project.tracks[key.track];
    let mut head = Time::ZERO;
    let mut tail = Time::ZERO;
    for tr in &track.transitions {
        let before = tr.duration.half_floor();
        if tr.after_clip == key.clip {
            tail = before;
        } else if tr.after_clip.checked_add(1) == Some(key.clip) {
            head = tr.duration.saturating_sub(before);
        }
    }
    if wanted < head || wanted_rest < tail {
        return Err(EditError::SplitInsideTransition { key, at });
    }
    // The fades count on the moving part, after the start hold and before the end hold.
    let (hold_start, hold_end) = (clip.hold_start(), clip.hold_end());
    if wanted <= hold_start || wanted_rest <= hold_end {
        return Err(EditError::SplitInsideHold { key, at });
    }
    if wanted < hold_start.saturating_add(clip.fade_in) || wanted_rest < hold_end.saturating_add(clip.fade_out) {
        return Err(EditError::SplitInsideFade { key, at });
    }

    let earliest = clip.fade_in.saturating_add(hold_start).max(head).ticks();
    let latest = clip.duration.saturating_sub(clip.fade_out.saturating_add(hold_end).max(tail)).ticks();
    let offset = Time::from_ticks(aligned_cut(clip, wanted.ticks(), earliest, latest).ok_or(outside)?);
    let rest = clip.duration.saturating_sub(offset);

    let karaoke = keeps_karaoke_time(clip);
    let mut whole = clip.clone();
    if karaoke {
        freeze_karaoke_words(&mut whole, 0);
    }
    // Both halves keep the path of the whole: the same span, the second going on from the cut
    // (its origin moves with its keyframes below).
    whole.pin_path_span();
    let mut second = whole.clone();
    second.start = clip.start.saturating_add(offset);
    // A still keeps no offset, as in trim_start, but a karaoke text does.
    let first_span = clip.source_offset(offset.saturating_sub(hold_start));
    second.source_in = if clip.is_still() && !karaoke && !clip.may_be_animated() { Time::ZERO } else { clip.source_in.saturating_add(first_span) };
    second.duration = rest;
    // A reversed clip plays the top of its range first: the first half keeps the top, from
    // `source_end - first_span`, and the second half goes on below it.
    let reversed_first_in = clip.plays_reversed().then(|| clip.source_end().saturating_sub(first_span));
    if let Some(first_in) = reversed_first_in {
        // The second half ends the clip, on the frame at source_in, and reaches up to the first.
        second.source_in = clip.source_in;
        debug_assert_eq!(clip.source_in.saturating_add(clip.source_offset(rest.saturating_sub(hold_end))), first_in, "the halves of a reversed clip cover its source range");
    }
    second.fade_in = Time::ZERO;
    // The start hold stays with the first half and the end hold with the second, each one's other
    // edge keeping its preset as a plain animation of the same length.
    if let Some(enter) = second.animation.enter.as_mut().filter(|enter| enter.is_hold()) {
        enter.duration = enter.length();
    }
    second.shift_keyframes(Time::from_ticks(-offset.ticks()));

    let mut next = project.clone();
    let target = &mut next.tracks[key.track];
    target.clips[key.clip] = whole;
    let first = &mut target.clips[key.clip];
    first.duration = offset;
    if let Some(first_in) = reversed_first_in {
        first.source_in = first_in;
    }
    first.fade_out = Time::ZERO;
    if let Some(exit) = first.animation.exit.as_mut().filter(|exit| exit.is_hold()) {
        exit.duration = exit.length();
    }
    target.clips.insert(key.clip + 1, second);
    // A transition after the clip now follows its second half.
    for transition in &mut target.transitions {
        if transition.after_clip >= key.clip {
            transition.after_clip += 1;
        }
    }
    sort_track(target);
    finish(project, next)
}

/// Deletes a clip and the transitions touching it.
pub fn delete_clip(project: &Project, key: ClipKey) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    clip_of(project, key)?;
    let mut next = project.clone();
    remove_clip_at(&mut next.tracks[key.track], key.clip);
    finish(project, next)
}

/// Appends an effect to a clip.
pub fn add_effect(project: &Project, key: ClipKey, effect: Effect) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.effects.push(effect);
    finish(project, next)
}

/// Removes effect `effect` of a clip.
pub fn remove_effect(project: &Project, key: ClipKey, effect: usize) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    if effect >= clip.effects.len() {
        return Err(EditError::EffectNotFound { key, effect });
    }
    clip.effects.remove(effect);
    finish(project, next)
}

/// Adds a transition. Its clips must touch, and validation decides everything else about it,
/// including [`ValidationError::FadeBesideTransition`]. Holds on its cut become plain animations of
/// the same length, which ripples (see the module rules).
pub fn add_transition(
    project: &Project,
    track: usize,
    transition: Transition,
) -> Result<Project, EditError> {
    add_transition_report(project, track, transition).map(|(next, _)| next)
}

/// [`add_transition`], also giving the holds it turned into plain animations.
pub fn add_transition_report(project: &Project, track: usize, transition: Transition) -> Result<(Project, Vec<ReleasedHold>), EditError> {
    use crate::clip_animation::AnimationGroup;
    unlocked(project, track)?;
    let mut next = project.clone();
    let target = track_mut(&mut next, track)?;
    let mut released = Vec::new();
    let after = transition.after_clip;
    for (clip, group) in [(Some(after), AnimationGroup::Exit), (after.checked_add(1), AnimationGroup::Enter)] {
        let Some(clip) = clip.filter(|&clip| clip < target.clips.len()) else { continue };
        let mut animation = target.clips[clip].animation.clone();
        let slot = if group == AnimationGroup::Enter { &mut animation.enter } else { &mut animation.exit };
        let Some(reference) = slot.as_mut().filter(|reference| reference.is_hold()) else { continue };
        reference.duration = reference.length();
        let key = ClipKey { track, clip };
        retime_animation(target, clip, animation).ok_or(EditError::TimeOverflow { key })?;
        released.push(ReleasedHold { key, group });
    }
    target.transitions.push(transition);
    target.transitions.sort_by_key(|tr| tr.after_clip);
    finish(project, next).map(|next| (next, released))
}

/// Removes the transition after clip `after_clip`.
pub fn remove_transition(
    project: &Project,
    track: usize,
    after_clip: usize,
) -> Result<Project, EditError> {
    unlocked(project, track)?;
    let mut next = project.clone();
    let target = track_mut(&mut next, track)?;
    let index = target
        .transitions
        .iter()
        .position(|tr| tr.after_clip == after_clip)
        .ok_or(EditError::TransitionNotFound { track, after_clip })?;
    target.transitions.remove(index);
    finish(project, next)
}

/// Sets the audio gain of a clip, in decibels.
pub fn set_gain(project: &Project, key: ClipKey, gain_db: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.gain_db = gain_db;
    finish(project, next)
}

/// Sets the noise reduction of a clip. A strength outside 0 to 1 is refused as invalid.
pub fn set_denoise(project: &Project, key: ClipKey, denoise: ClipDenoise) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.denoise = denoise;
    finish(project, next)
}

/// Sets the pitch shift of a clip. A shift beyond an octave is refused as invalid.
pub fn set_voice(project: &Project, key: ClipKey, voice: ClipVoice) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.voice = voice;
    finish(project, next)
}

/// Sets the audio filter of a clip: a built-in id, `"<pack id>/<item id>"`, or none. An id that
/// is not built in or from a pack is refused as invalid.
pub fn set_audio_filter(project: &Project, key: ClipKey, audio_filter: Option<String>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    // The values set belong to the plugins of the filter they were set for.
    if clip.audio_filter != audio_filter {
        clip.audio_filter_params.clear();
    }
    clip.audio_filter = audio_filter;
    finish(project, next)
}

/// Sets the values of the plugin parameters of a clip's audio filter (`id -> value`, replacing the
/// ones set before; empty goes back to the preset's). Every id must be a parameter of a plugin of
/// the clip's audio filter, in `table` (the installed packs, as [`crate::audio_filters`]), and
/// every value a finite number in its range; nothing is clamped or dropped (user chốt 2026-12-11).
pub fn set_audio_filter_params(project: &Project, key: ClipKey, params: std::collections::BTreeMap<String, f64>, table: &crate::audio_filter::AudioFilters) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if !params.is_empty() {
        let problem = |problem: String| EditError::AudioFilterParams { key, problem };
        let id = clip.audio_filter.as_deref().ok_or_else(|| problem("the clip has no audio filter".to_owned()))?;
        let chain = crate::audio_filter::resolve_audio_filter_in(table, id).ok_or_else(|| problem(format!("the audio filter \"{id}\" is not installed, or its pack could not be read")))?;
        chain.check_clip_params(&params).map_err(problem)?;
    }
    let mut next = project.clone();
    clip_mut(&mut next, key)?.audio_filter_params = params;
    finish(project, next)
}

/// Sets the AI background removal of a clip. Values out of range are refused as invalid.
pub fn set_matte(project: &Project, key: ClipKey, matte: ClipMatte) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.matte = matte;
    finish(project, next)
}

/// Sets whether a clip plays its source backwards. The clip keeps its place, length, source range
/// and keyframes (which count in timeline time); only the order of the frames and of the sound
/// flips. Refused on a still, which has nothing to reverse.
pub fn set_reverse(project: &Project, key: ClipKey, reverse: bool) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if clip.is_still() {
        return Err(EditError::ReverseOfStill { key });
    }
    let mut next = project.clone();
    clip_mut(&mut next, key)?.reverse = reverse;
    finish(project, next)
}

/// Sets the crop rectangle of a clip (see [`crate::Clip::crop`]); `None` removes it.
pub fn set_crop(project: &Project, key: ClipKey, crop: Option<crate::ClipCrop>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.crop = crop;
    finish(project, next)
}

/// Sets whether a clip is left out of the mix.
pub fn set_muted(project: &Project, key: ClipKey, muted: bool) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.muted = muted;
    finish(project, next)
}

/// Sets the audio fades of a clip.
pub fn set_fades(
    project: &Project,
    key: ClipKey,
    fade_in: Time,
    fade_out: Time,
) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    clip.fade_in = fade_in;
    clip.fade_out = fade_out;
    finish(project, next)
}

/// Sets the playback speed of a clip, keeping the part of the source it plays: the timeline length
/// becomes `source range / speed`, from the same start. Refused with [`EditError::SpeedOverlap`]
/// when the clip would run into the next one, because nothing else moves; with
/// [`EditError::TransitionOnEdge`] when its end holds a transition, because the end would leave the
/// next clip; and as invalid when the fades or the transition at its start no longer fit.
pub fn set_speed(project: &Project, key: ClipKey, speed: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if clip.is_still() || clip.freeze {
        return Err(EditError::SpeedOfImage { key });
    }
    let mut next = project.clone();
    if !speed_in_range(speed) {
        clip_mut(&mut next, key)?.speed = speed;
        return finish(project, next);
    }
    let milli = speed_milli(speed);
    let track = &project.tracks[key.track];
    // The moving part is rescaled; the holds keep their length.
    let holds = clip.duration.saturating_sub(clip.media_duration());
    let scaled = if clip.ramp.is_some() { i128::from(clip.source_span().ticks()) * i128::from(SPEED_SCALE) } else { i128::from(clip.media_duration().ticks()) * i128::from(clip.speed_milli()) };
    let rounded = (scaled + i128::from(milli) / 2) / i128::from(milli);
    let duration = Time::from_ticks(i64::try_from(rounded.max(1)).map_err(|_| EditError::TimeOverflow { key })?).checked_add(holds).ok_or(EditError::TimeOverflow { key })?;
    if duration != clip.duration && has_transition_after(track, key.clip) {
        return Err(EditError::TransitionOnEdge { key, edge: "end" });
    }
    let end = clip.start.checked_add(duration).ok_or(EditError::TimeOverflow { key })?;
    if overlaps_other(track, Some(key.clip), clip.start, end) {
        let next_start = track.clips.iter().enumerate().filter(|(i, other)| *i != key.clip && other.start >= clip.start).map(|(_, other)| other.start).min().unwrap_or(end);
        return Err(EditError::SpeedOverlap { key, end, next_start });
    }
    let old_milli = clip.speed_milli();
    let changed = clip_mut(&mut next, key)?;
    changed.speed = milli as f64 / SPEED_SCALE as f64;
    changed.duration = duration;
    let old_milli = if changed.ramp.take().is_some() { speed_milli(clip.source_span().ticks() as f64 / clip.media_duration().ticks().max(1) as f64) } else { old_milli };
    // A keyframe of the video stays on its source frame, which now plays at another time of the
    // clip; the start hold does not move, and a keyframe in the end hold moves with the video end.
    let hold_start = changed.hold_start();
    let (old_end, new_end) = (hold_start.saturating_add(clip.media_duration()), hold_start.saturating_add(changed.media_duration()));
    changed.map_keyframe_times(|at| {
        if at <= hold_start {
            at
        } else if at >= old_end {
            new_end.saturating_add(at.saturating_sub(old_end))
        } else {
            hold_start.saturating_add(crate::keyframe::scale_time(at.saturating_sub(hold_start), old_milli, milli))
        }
    });
    sort_track(&mut next.tracks[key.track]);
    finish(project, next)
}

/// Gives a clip a speed ramp, or takes it away with `None` (the clip then plays at its fixed
/// `speed`). Keeps the part of the source the clip plays: the moving part becomes `source range /
/// mean speed` long, from the same start, and the holds keep their length. Refused as
/// [`set_speed`] is when the new length does not fit. The keyframes of the moving part stretch
/// with it.
pub fn set_speed_ramp(project: &Project, key: ClipKey, ramp: Option<SpeedRamp>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if clip.is_still() || clip.freeze {
        return Err(EditError::SpeedOfImage { key });
    }
    let mut next = project.clone();
    if ramp.as_ref().is_some_and(|ramp| ramp.problem().is_some()) {
        clip_mut(&mut next, key)?.ramp = ramp;
        return finish(project, next);
    }
    let span = clip.source_span().ticks().max(1);
    let media = match &ramp {
        Some(ramp) => ramp.duration_for(span),
        None => ((i128::from(span) * i128::from(SPEED_SCALE) + i128::from(clip.speed_milli()) / 2) / i128::from(clip.speed_milli())).max(1) as i64,
    };
    let holds = clip.duration.saturating_sub(clip.media_duration());
    let duration = Time::from_ticks(media).checked_add(holds).ok_or(EditError::TimeOverflow { key })?;
    let track = &project.tracks[key.track];
    if duration != clip.duration && has_transition_after(track, key.clip) {
        return Err(EditError::TransitionOnEdge { key, edge: "end" });
    }
    let end = clip.start.checked_add(duration).ok_or(EditError::TimeOverflow { key })?;
    if overlaps_other(track, Some(key.clip), clip.start, end) {
        let next_start = track.clips.iter().enumerate().filter(|(i, other)| *i != key.clip && other.start >= clip.start).map(|(_, other)| other.start).min().unwrap_or(end);
        return Err(EditError::SpeedOverlap { key, end, next_start });
    }
    let old_media = clip.media_duration().ticks().max(1);
    let changed = clip_mut(&mut next, key)?;
    changed.ramp = ramp;
    changed.duration = duration;
    let hold_start = changed.hold_start();
    let old_end = hold_start.saturating_add(clip.media_duration());
    let new_end = hold_start.saturating_add(Time::from_ticks(media));
    changed.map_keyframe_times(|at| {
        if at <= hold_start {
            at
        } else if at >= old_end {
            new_end.saturating_add(at.saturating_sub(old_end))
        } else {
            hold_start.saturating_add(crate::keyframe::scale_time(at.saturating_sub(hold_start), media, old_media))
        }
    });
    sort_track(&mut next.tracks[key.track]);
    finish(project, next)
}

/// The usual length of a freeze frame.
pub const FREEZE_FRAME_LENGTH: Time = Time::from_ticks(2 * crate::time::TICKS_PER_SECOND);

/// Freezes the frame of a video clip shown at timeline time `at` for `length`: splits the clip
/// there (see [`split_clip`]; at the clip's start nothing is split) and puts a freeze-frame clip
/// of the same source between the halves, showing that source frame, silent. The second half and
/// every later clip of the track move `length` later. Refused on a still, a freeze frame, a clip
/// with a speed ramp, or where a split is refused.
pub fn freeze_frame(project: &Project, key: ClipKey, at: Time, length: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    if clip.is_still() || clip.freeze || project.tracks[key.track].is_audio() {
        return Err(EditError::FreezeOfStill { key });
    }
    if clip.ramp.is_some() {
        return Err(EditError::RampedClip { key });
    }
    if length <= Time::ZERO {
        return Err(EditError::FreezeLength { key, length });
    }
    let (mut next, index) = if at <= clip.start { (project.clone(), key.clip) } else { (split_clip(project, key, at)?, key.clip + 1) };
    let target = &mut next.tracks[key.track];
    let base = &target.clips[index];
    let mut still = base.clone();
    still.source_in = base.source_time_at(Time::ZERO);
    still.duration = length;
    still.freeze = true;
    still.reverse = false;
    still.ramp = None;
    still.speed = 1.0;
    still.fade_in = Time::ZERO;
    still.fade_out = Time::ZERO;
    still.animation = ClipAnimation::default();
    for later in &mut target.clips[index..] {
        later.start = later.start.checked_add(length).ok_or(EditError::TimeOverflow { key })?;
    }
    for transition in &mut target.transitions {
        if transition.after_clip >= index {
            transition.after_clip += 1;
        }
    }
    target.clips.insert(index, still);
    finish(project, next)
}

/// Changes the size of the output frames.
pub fn set_output_size(project: &Project, width: u32, height: u32) -> Result<Project, EditError> {
    let mut next = project.clone();
    next.output.width = width;
    next.output.height = height;
    finish(project, next)
}

/// Sets where a clip sits in the frame; `None` puts it back to fit the frame, and so also drops the
/// keyframes of its place, which would pull it away again.
pub fn set_placement(project: &Project, key: ClipKey, placement: Option<ClipPlacement>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    clip.placement = placement;
    if placement.is_none() {
        clip.motion.keyframes.retain(|property, _| !property.is_placement());
    }
    finish(project, next)
}

/// Sets the static opacity of a clip, from 0 to 1. A clip with opacity keyframes ignores it.
pub fn set_opacity(project: &Project, key: ClipKey, opacity: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.motion.opacity = opacity;
    finish(project, next)
}

/// Sets the static rotation of a clip, in clockwise degrees. A clip with rotation keyframes ignores it.
pub fn set_rotation(project: &Project, key: ClipKey, rotation: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    clip_mut(&mut next, key)?.motion.rotation = rotation;
    finish(project, next)
}

/// Sets the motion path of a clip, or removes it with `None` (see [`crate::motion_path`]). A path
/// whose expressions do not parse is refused.
pub fn set_motion_path(project: &Project, key: ClipKey, path: Option<crate::motion_path::MotionPath>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    // A fresh path, so its cache of parsed expressions is of its texts; its time base stays.
    clip_mut(&mut next, key)?.motion.path = path.map(|path| path.fresh());
    finish(project, next)
}

/// Gives a still image a slow zoom or pan (see [`crate::ken_burns`]): the keyframes of its place
/// at the first frame and at the last one, eased, replace the ones it had; its opacity, rotation
/// and other keyframes stay. `output_aspect` and `source_aspect` are width over height. The clip
/// must last more than a frame.
pub fn set_ken_burns(project: &Project, key: ClipKey, preset: KenBurnsPreset, strength: f64, seed: u64, output_aspect: f64, source_aspect: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    if !(0.0..=MAX_KEN_BURNS_STRENGTH).contains(&strength) {
        return Err(EditError::KenBurnsStrength { strength });
    }
    let frame = project.output.frame_rate.frame_duration();
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    if !clip.is_image() || clip.is_text() || clip.is_censor() {
        return Err(EditError::NotImage { key });
    }
    let last = clip.duration.saturating_sub(frame);
    if last <= Time::ZERO {
        return Err(EditError::KeyframeOutsideClip { key, at: last });
    }
    let plan = ken_burns_plan(preset, strength, seed, output_aspect, source_aspect);
    clip.placement = Some(plan.start);
    for property in [ClipProperty::X, ClipProperty::Y, ClipProperty::Width] {
        let value = |place: ClipPlacement| match property {
            ClipProperty::X => place.x,
            ClipProperty::Y => place.y,
            _ => place.width,
        };
        clip.motion.keyframes.insert(property, vec![Keyframe { at: Time::ZERO, value: value(plan.start), easing: Easing::EaseInOut }, Keyframe { at: last, value: value(plan.end), easing: Easing::Linear }]);
    }
    finish(project, next)
}

/// Whether `at`, in ticks from the start of the clip, is inside it. The end does not count: no
/// frame of the clip is at its end, so a keyframe there would never show.
fn inside_clip(clip: &Clip, at: Time) -> bool {
    at >= Time::ZERO && at < clip.duration
}

/// The tick of the keyframe of `keys` inside the clip that is within `tolerance` of `at`, or `at`
/// itself when there is none. The playhead is a raw tick, and a keyframe is where a frame was.
fn snap_to_keyframe(clip: &Clip, keys: &[Keyframe], at: Time, tolerance: Time) -> Time {
    nearest_keyframe_inside(keys, at, tolerance, clip.duration).unwrap_or(at)
}

/// Sets `value` of `target` at `at` ticks from the start of the clip, replacing a keyframe that is
/// there. `easing` of `None` keeps the easing of the one replaced.
pub fn set_keyframe(project: &Project, key: ClipKey, target: &KeyframeTarget, at: Time, value: f64, easing: Option<Easing>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    if !inside_clip(clip, at) {
        return Err(EditError::KeyframeOutsideClip { key, at });
    }
    let keys = clip.keyframes_mut(target).ok_or(not_an_effect(key, target))?;
    upsert_keyframe(keys, at, value, easing);
    finish(project, next)
}

fn not_an_effect(key: ClipKey, target: &KeyframeTarget) -> EditError {
    let effect = match target {
        KeyframeTarget::EffectParam { effect, .. } => *effect,
        KeyframeTarget::Property(_) => 0,
    };
    EditError::EffectNotFound { key, effect }
}

/// Removes the keyframe of `target` at `at`, one outside the clip too, which an edit can leave
/// there. After the last one the static value applies again, and so it does when the ones left are
/// all outside the clip: they would hold a value that nothing can show or change.
pub fn remove_keyframe(project: &Project, key: ClipKey, target: &KeyframeTarget, at: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    let duration = clip.duration;
    let keys = clip.keyframes_mut(target).ok_or(not_an_effect(key, target))?;
    let index = keys.binary_search_by_key(&at, |keyframe| keyframe.at).map_err(|_| EditError::KeyframeNotFound { key, at })?;
    keys.remove(index);
    if !keys.iter().any(|keyframe| keyframe.at >= Time::ZERO && keyframe.at < duration) {
        keys.clear();
    }
    clip.prune_keyframes();
    finish(project, next)
}

/// Sets `property` of a clip to `value`: a keyframe at `at` when it has keyframes, otherwise its
/// static value, which for a number of the place needs the clip to have a place. A keyframe within
/// half a frame of `at` is the one set, at its own tick. `output_aspect` and `source_aspect`, width
/// over height, give the shape of the picture: a position without keyframes moves with the middle
/// of a picture whose width has them, and `value` is what is shown, so it is stored to match.
pub fn set_motion_value(project: &Project, key: ClipKey, property: ClipProperty, at: Time, value: f64, output_aspect: f64, source_aspect: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let tolerance = keyframe_tolerance(project.output.frame_rate.frame_duration());
    let clip = clip_mut(&mut next, key)?;
    if clip.motion.has_keyframes(property) {
        let at = snap_to_keyframe(clip, clip.keyframes_of(&KeyframeTarget::Property(property)).unwrap_or_default(), at, tolerance);
        if !inside_clip(clip, at) {
            return Err(EditError::KeyframeOutsideClip { key, at });
        }
        upsert_keyframe(clip.keyframes_mut(&KeyframeTarget::Property(property)).expect("a property always has a list"), at, value, None);
        return finish(project, next);
    }
    match property {
        ClipProperty::Opacity => clip.motion.opacity = value,
        ClipProperty::Rotation => clip.motion.rotation = value,
        ClipProperty::X | ClipProperty::Y | ClipProperty::Width => {
            let current = clip.placement.ok_or(EditError::NoPlacement { key })?;
            let grown = grown_width(clip, at, current.width);
            let shape = PlacedRect::of(Some(current), output_aspect, source_aspect);
            let placement = clip.placement.as_mut().expect("checked above");
            match property {
                ClipProperty::X => placement.x = value - grown / 2.0,
                ClipProperty::Y => placement.y = value - grown * shape.height / shape.width / 2.0,
                _ => placement.width = value,
            }
        }
    }
    finish(project, next)
}

/// Puts the clip at `placement` at `at`: each number with keyframes gets a keyframe there, the
/// others change the static place. The drag of the frame on the player. `placement` is the picture
/// as shown, so a position without keyframes beside a width with them is stored to give it back:
/// see [`set_motion_value`] for the aspects. A keyframe within half a frame of `at` is set at its
/// own tick.
pub fn set_placement_at(project: &Project, key: ClipKey, at: Time, placement: ClipPlacement, output_aspect: f64, source_aspect: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let tolerance = keyframe_tolerance(project.output.frame_rate.frame_duration());
    let clip = clip_mut(&mut next, key)?;
    let fit = PlacedRect::of(clip.placement, output_aspect, source_aspect);
    let mut base = clip.placement.unwrap_or(ClipPlacement { x: fit.x, y: fit.y, width: fit.width });
    let grown = if clip.motion.has_keyframes(ClipProperty::Width) { base.width - placement.width } else { 0.0 };
    let shifts = [grown / 2.0, grown * fit.height / fit.width / 2.0, 0.0];
    for ((property, value, stored), shift) in [(ClipProperty::X, placement.x, &mut base.x), (ClipProperty::Y, placement.y, &mut base.y), (ClipProperty::Width, placement.width, &mut base.width)].into_iter().zip(shifts) {
        if clip.motion.has_keyframes(property) {
            let keys = clip.keyframes_of(&KeyframeTarget::Property(property)).unwrap_or_default();
            let near = snap_to_keyframe(clip, keys, at, tolerance);
            // Snapped to a keyframe the picture was not shown at: a value that is what is shown at
            // `at` was not changed by this edit, and must not move that keyframe.
            if near != at && sample_keyframes(keys, at).is_some_and(|shown| (shown - value).abs() <= 1e-9) {
                continue;
            }
            if !inside_clip(clip, near) {
                return Err(EditError::KeyframeOutsideClip { key, at: near });
            }
            upsert_keyframe(clip.motion.keyframes.entry(property).or_default(), near, value, None);
        } else {
            *stored = value - shift;
        }
    }
    clip.placement = Some(base);
    finish(project, next)
}

/// How much narrower than the static width the picture is at `at`, when the width has keyframes, so
/// that a static position is the one that the middle of the picture moves with. At `at` itself and
/// not at a keyframe near it: that is the time the picture is shown at.
fn grown_width(clip: &Clip, at: Time, static_width: f64) -> f64 {
    let keys = clip.keyframes_of(&KeyframeTarget::Property(ClipProperty::Width)).unwrap_or_default();
    sample_keyframes(keys, at).map_or(0.0, |width| static_width - width)
}

/// Sets the parameters of an effect from what is shown at `at`: a numeric parameter with keyframes
/// gets a keyframe there if it changed and keeps its static value, and the others are set as they are.
pub fn set_effect_params_at(project: &Project, key: ClipKey, effect: usize, params: Map<String, Value>, at: Time) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    let tolerance = keyframe_tolerance(project.output.frame_rate.frame_duration());
    let (duration, shown_at) = (clip.duration, at);
    let target = clip.effects.get_mut(effect).ok_or(EditError::EffectNotFound { key, effect })?;
    let mut merged = params;
    for (name, keys) in &mut target.keyframes {
        if let Some(value) = merged.get(name).and_then(Value::as_f64) {
            let at = nearest_keyframe_inside(keys, shown_at, tolerance, duration).unwrap_or(shown_at);
            let inside = at >= Time::ZERO && at < duration;
            // The value shown is that of `shown_at` or, when the playhead is on a keyframe, of its
            // tick. Either one is not a change, and must not move the keyframe.
            let unchanged = [shown_at, at].iter().any(|time| sample_keyframes(keys, *time) == Some(value));
            if !unchanged {
                if !inside {
                    return Err(EditError::KeyframeOutsideClip { key, at });
                }
                upsert_keyframe(keys, at, value, None);
            }
        }
        match target.params.get(name) {
            Some(value) => merged.insert(name.clone(), value.clone()),
            None => merged.remove(name),
        };
    }
    target.params = merged;
    finish(project, next)
}

/// Changes the output frame rate, reduced (60/2 is stored as 30/1). Anything outside 1 to 60 fps
/// is refused.
pub fn set_frame_rate(project: &Project, frame_rate: FrameRate) -> Result<Project, EditError> {
    let mut next = project.clone();
    next.output.frame_rate = FrameRate::new(frame_rate.num, frame_rate.den);
    finish(project, next)
}

/// Replaces the parameters of effect `effect` of a clip.
pub fn set_effect_params(
    project: &Project,
    key: ClipKey,
    effect: usize,
    params: Map<String, Value>,
) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    clip.effects
        .get_mut(effect)
        .ok_or(EditError::EffectNotFound { key, effect })?
        .params = params;
    finish(project, next)
}

/// Replaces the parameters and the duration of the transition after clip `after_clip`.
/// Validation refuses a duration the two clips cannot hold.
pub fn set_transition_params(
    project: &Project,
    track: usize,
    after_clip: usize,
    params: Map<String, Value>,
    duration: Time,
) -> Result<Project, EditError> {
    unlocked(project, track)?;
    let mut next = project.clone();
    let transition = track_mut(&mut next, track)?
        .transitions
        .iter_mut()
        .find(|tr| tr.after_clip == after_clip)
        .ok_or(EditError::TransitionNotFound { track, after_clip })?;
    transition.params = params;
    transition.duration = duration;
    finish(project, next)
}

/// The index a marker at `at` gets among `markers`: after every marker at or before it.
fn marker_slot(markers: &[Marker], at: Time) -> usize {
    markers.partition_point(|marker| marker.at <= at)
}

/// Adds a marker to the ruler and gives the project with the index it got: markers stay sorted
/// by time, and a marker at the time of others comes after them. A negative time or a label that
/// is too long is refused as invalid.
pub fn add_marker_report(project: &Project, marker: Marker) -> Result<(Project, usize), EditError> {
    let mut next = project.clone();
    let index = marker_slot(&next.markers, marker.at);
    next.markers.insert(index, marker);
    finish(project, next).map(|next| (next, index))
}

/// [`add_marker_report`] without the index.
pub fn add_marker(project: &Project, marker: Marker) -> Result<Project, EditError> {
    add_marker_report(project, marker).map(|(next, _)| next)
}

/// Splits clip `key` at each of `times` (timeline times, any order) as one edit, and gives the
/// project with the number of cuts made. A time a single [`split_clip`] refuses (outside the clip,
/// inside a fade, hold or transition) is skipped, so the scene cuts that can be made still are.
/// The cuts go from the last to the first, so `key` stays the first piece.
pub fn split_clip_at_times(project: &Project, key: ClipKey, times: &[Time]) -> Result<(Project, usize), EditError> {
    unlocked(project, key.track)?;
    clip_of(project, key)?;
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut next = project.clone();
    let mut count = 0;
    for &at in sorted.iter().rev() {
        if let Ok(split) = split_clip(&next, key, at) {
            next = split;
            count += 1;
        }
    }
    finish(project, next).map(|next| (next, count))
}

/// Where [`arrange_on_beats`] puts each clip: `(start, duration)` per clip from the first one, in
/// order. Each clip starts on a beat (on the first beat at or after the start of the first clip,
/// then on the beat `every` beats later) and is cut to end on that next beat; a clip shorter than
/// that keeps its length and the next one starts on the first beat at or after its end. Once the
/// beats run out the rest follow one another with no gap. `beats` must be sorted.
pub fn beat_layout(durations: &[Time], first_start: Time, beats: &[Time], every: usize) -> Vec<(Time, Time)> {
    let every = every.max(1);
    let mut index = beats.partition_point(|&beat| beat < first_start);
    let mut cursor = first_start;
    let mut placed = Vec::with_capacity(durations.len());
    for &duration in durations {
        let Some(&start) = beats.get(index) else {
            placed.push((cursor, duration));
            cursor = cursor.saturating_add(duration);
            continue;
        };
        let length = match beats.get(index + every) {
            Some(&next) => duration.min(next.saturating_sub(start)),
            None => duration,
        };
        let end = start.saturating_add(length);
        placed.push((start, length));
        cursor = end;
        index = (index + every).max(beats.partition_point(|&beat| beat < end));
    }
    placed
}

/// Lays the clips of `track` from clip `from` on out one after another on the beats of `beats`
/// (timeline times, sorted), see [`beat_layout`], as one edit. A clip cut shorter loses its end, as
/// [`trim_end`] would. The transitions touching those clips are removed, since the clips no longer
/// meet.
pub fn arrange_on_beats(project: &Project, track: usize, from: usize, beats: &[Time], every: usize) -> Result<Project, EditError> {
    unlocked(project, track)?;
    let clips = &track_of(project, track)?.clips;
    if from >= clips.len() {
        return Err(EditError::ClipNotFound { key: ClipKey { track, clip: from } });
    }
    let durations: Vec<Time> = clips[from..].iter().map(|clip| clip.duration).collect();
    let layout = beat_layout(&durations, clips[from].start, beats, every);
    let mut next = project.clone();
    next.tracks[track].transitions.retain(|tr| tr.after_clip.saturating_add(1) < from);
    for (offset, &(_, length)) in layout.iter().enumerate() {
        let key = ClipKey { track, clip: from + offset };
        let clip = clip_of(&next, key)?;
        if length < clip.duration {
            let end = clip.start.checked_add(length).ok_or(EditError::TimeOverflow { key })?;
            next = trim_end(&next, key, end)?;
        }
    }
    // Starts only grow earlier or stay in order, so setting them in place keeps the track sorted.
    for (offset, &(start, _)) in layout.iter().enumerate() {
        next.tracks[track].clips[from + offset].start = start;
    }
    finish(project, next)
}

/// Removes marker `marker`.
pub fn remove_marker(project: &Project, marker: usize) -> Result<Project, EditError> {
    if marker >= project.markers.len() {
        return Err(EditError::MarkerNotFound { marker });
    }
    let mut next = project.clone();
    next.markers.remove(marker);
    finish(project, next)
}

/// Moves marker `marker` to `at` and gives the project with the index it now has, the markers
/// sorted again as [`add_marker_report`] sorts them.
pub fn move_marker_report(project: &Project, marker: usize, at: Time) -> Result<(Project, usize), EditError> {
    if marker >= project.markers.len() {
        return Err(EditError::MarkerNotFound { marker });
    }
    if project.markers[marker].at == at {
        return finish(project, project.clone()).map(|next| (next, marker));
    }
    let mut next = project.clone();
    let mut moved = next.markers.remove(marker);
    moved.at = at;
    let index = marker_slot(&next.markers, at);
    next.markers.insert(index, moved);
    finish(project, next).map(|next| (next, index))
}

/// [`move_marker_report`] without the index.
pub fn move_marker(project: &Project, marker: usize, at: Time) -> Result<Project, EditError> {
    move_marker_report(project, marker, at).map(|(next, _)| next)
}

/// Changes the label and colour of marker `marker`; its time stays.
pub fn set_marker(project: &Project, marker: usize, label: String, color: Option<crate::project::Rgba>) -> Result<Project, EditError> {
    let mut next = project.clone();
    let target = next.markers.get_mut(marker).ok_or(EditError::MarkerNotFound { marker })?;
    target.label = label;
    target.color = color;
    finish(project, next)
}

/// Replaces the beats of the source of clip `key`, which count in that source's time, so every
/// clip of the source gets them; empty beats clear them. Refused on a locked track, and as invalid
/// on a still or text or with beats out of order.
pub fn set_beats(project: &Project, key: ClipKey, beats: ClipBeats) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let source = clip_of(project, key)?.source.clone();
    set_source_beats(project, &source, beats)
}

/// Replaces the beats kept for `source`, in its time; empty beats remove its entry. Refused as
/// invalid for a still or text source or with beats out of order. Equal beats give an equal
/// project, so [`EditHistory::apply`] records no step.
pub fn set_source_beats(project: &Project, source: &str, beats: ClipBeats) -> Result<Project, EditError> {
    let mut next = project.clone();
    if beats.is_empty() {
        next.beats.remove(source);
    } else if next.beats.get(source).is_none_or(|kept| **kept != beats) {
        next.beats.insert(source.to_owned(), std::sync::Arc::new(beats));
    }
    finish(project, next)
}

/// A censor clip hiding with `censor` from `start` for `duration`, its box at `placement`.
pub fn censor_clip(start: Time, duration: Time, censor: CensorContent, placement: Option<ClipPlacement>) -> Clip {
    Clip { source: CENSOR_SOURCE.to_owned(), placement, text: None, censor: Some(censor), ..text_clip(start, duration, TextContent::new("", 1.0)) }
}

/// A compound clip showing the compound `id` from its start, from `start` for `duration`.
pub fn compound_clip(start: Time, duration: Time, id: &str) -> Clip {
    Clip { source: format!("{COMPOUND_SOURCE_PREFIX}{id}"), text: None, ..text_clip(start, duration, TextContent::new("", 1.0)) }
}

/// Moves the clips `keys` into a new compound (a sub-timeline whose time 0 is the start of the
/// first of them, each keeping its track) and puts in their place one compound clip covering them,
/// on the top-most of their video tracks (on a new video track above them when none is a video
/// track). Returns the project and the key of the compound clip. Refused for clips of audio tracks
/// (a compound has no sound yet), of locked tracks, and when a transition joins a clip of `keys` to
/// one left out.
pub fn make_compound(project: &Project, keys: &[ClipKey]) -> Result<(Project, ClipKey), EditError> {
    let mut keys = keys.to_vec();
    keys.sort_by_key(|key| (key.track, key.clip));
    keys.dedup();
    if keys.is_empty() {
        return Err(EditError::CompoundRefused { reason: "no clip to put into a compound" });
    }
    let mut start = Time::MAX;
    let mut end = Time::ZERO;
    for &key in &keys {
        unlocked(project, key.track)?;
        let clip = clip_of(project, key)?;
        if project.tracks[key.track].is_audio() {
            return Err(EditError::CompoundRefused { reason: "a compound takes no audio clip" });
        }
        start = start.min(clip.start);
        end = end.max(clip.end().ok_or(EditError::TimeOverflow { key })?);
    }
    let mut tracks: Vec<usize> = keys.iter().map(|key| key.track).collect();
    tracks.dedup();
    let mut next = project.clone();
    let mut inner_tracks = Vec::new();
    for &t in &tracks {
        let picked: Vec<usize> = keys.iter().filter(|key| key.track == t).map(|key| key.clip).collect();
        let track = &mut next.tracks[t];
        if track.transitions.iter().any(|tr| picked.contains(&tr.after_clip) != picked.contains(&(tr.after_clip + 1))) {
            return Err(EditError::CompoundRefused { reason: "a transition joins a clip of the compound to one left out" });
        }
        let transitions = track
            .transitions
            .iter()
            .filter(|tr| picked.contains(&tr.after_clip))
            .map(|tr| Transition { after_clip: picked.iter().position(|&c| c == tr.after_clip).expect("picked"), ..tr.clone() })
            .collect();
        let mut clips = Vec::new();
        for &c in picked.iter().rev() {
            let mut clip = remove_clip_at(track, c);
            clip.start = clip.start.saturating_sub(start);
            clips.insert(0, clip);
        }
        inner_tracks.push(Track { kind: track.kind, clips, transitions, locked: false, hidden: false, subtitle: track.subtitle.clone() });
    }
    let id = (1..).map(|n: u32| n.to_string()).find(|id| project.compound(id).is_none()).expect("a free id");
    let target = match tracks.iter().rev().find(|&&t| next.tracks[t].kind == TrackKind::Video) {
        Some(&t) => t,
        None => {
            let at = tracks.last().expect("not empty") + 1;
            next.tracks.insert(at, Track { kind: TrackKind::Video, clips: Vec::new(), transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
            at
        }
    };
    if overlaps_other(&next.tracks[target], None, start, end) {
        return Err(EditError::Overlap { track: target, start, end });
    }
    let duration = end.saturating_sub(start);
    next.tracks[target].clips.push(compound_clip(start, duration, &id));
    sort_track(&mut next.tracks[target]);
    let clip = next.tracks[target].clips.iter().position(|clip| clip.compound_id() == Some(id.as_str())).expect("just added");
    next.compounds.push(Compound { id, tracks: inner_tracks });
    Ok((finish(project, next)?, ClipKey { track: target, clip }))
}

/// Puts back on the timeline the clips the compound clip `key` shows, where it shows them: the
/// part of each inside the clip's trim, moved by the clip's start. Each track of the compound goes
/// to a track of its kind with room for all its clips, the top one closest to the track of `key`
/// and each next one below the previous; a new track is made when none has room. The compound
/// goes away when no other clip shows it. Refused when the clip has effects, a speed, a motion,
/// fades or a transition, which its clips could not keep.
pub fn break_compound(project: &Project, key: ClipKey) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let clip = clip_of(project, key)?;
    let id = clip.compound_id().ok_or(EditError::NotCompound { key })?;
    let compound = project.compound(id).ok_or(EditError::NotCompound { key })?;
    let plain = Clip { start: clip.start, source_in: clip.source_in, duration: clip.duration, ..compound_clip(clip.start, clip.duration, id) };
    if *clip != plain {
        return Err(EditError::CompoundRefused { reason: "remove the effects, speed, motion and fades of the compound clip first" });
    }
    let track = &project.tracks[key.track];
    if track.transitions.iter().any(|tr| tr.after_clip == key.clip || tr.after_clip + 1 == key.clip) {
        return Err(EditError::CompoundRefused { reason: "remove the transitions of the compound clip first" });
    }
    let window_start = clip.source_in;
    let window_end = clip.source_in.saturating_add(clip.duration);
    let shift = clip.start.saturating_sub(clip.source_in);

    // Cut the clips across the edges of the trim, then drop what lies outside it.
    let mut sub = project.compound_project(compound);
    for track in &mut sub.tracks {
        track.locked = false;
    }
    for edge in [window_start, window_end] {
        for t in 0..sub.tracks.len() {
            let across = sub.tracks[t].clips.iter().position(|c| c.start < edge && c.end().is_some_and(|e| e > edge));
            if let Some(c) = across {
                sub = split_clip(&sub, ClipKey { track: t, clip: c }, edge)?;
            }
        }
    }
    for track in &mut sub.tracks {
        for c in (0..track.clips.len()).rev() {
            let inner = &track.clips[c];
            if inner.start >= window_end || inner.end().is_none_or(|e| e <= window_start) {
                remove_clip_at(track, c);
            }
        }
        for inner in &mut track.clips {
            inner.start = inner.start.saturating_add(shift);
        }
    }

    let mut next = project.clone();
    remove_clip_at(&mut next.tracks[key.track], key.clip);
    let mut anchor = key.track;
    let mut upper = next.tracks.len();
    for inner in sub.tracks.into_iter().rev() {
        if inner.clips.is_empty() {
            continue;
        }
        let fits = |track: &Track| track.kind == inner.kind && !track.locked && inner.clips.iter().all(|c| !overlaps_other(track, None, c.start, c.start.saturating_add(c.duration)));
        let found = (0..upper).filter(|&i| fits(&next.tracks[i])).min_by_key(|&i| (i.abs_diff(anchor), i > anchor));
        let target = match found {
            Some(t) => t,
            None => {
                next.tracks.insert(upper, Track { kind: inner.kind, clips: Vec::new(), transitions: Vec::new(), locked: false, hidden: false, subtitle: inner.subtitle.clone() });
                if upper <= anchor {
                    anchor += 1;
                }
                upper
            }
        };
        let base = next.tracks[target].clips.len();
        let track = &mut next.tracks[target];
        track.clips.extend(inner.clips);
        track.transitions.extend(inner.transitions.into_iter().map(|tr| Transition { after_clip: tr.after_clip + base, ..tr }));
        sort_track(track);
        upper = target;
    }
    let id = id.to_owned();
    if !next.all_clips().any(|c| c.compound_id() == Some(id.as_str())) {
        next.compounds.retain(|compound| compound.id != id);
    }
    finish(project, next)
}

/// An adjustment clip from `start` for `duration`, with no effects yet.
pub fn adjustment_clip(start: Time, duration: Time) -> Clip {
    Clip { source: ADJUSTMENT_SOURCE.to_owned(), text: None, ..text_clip(start, duration, TextContent::new("", 1.0)) }
}

/// Adds an adjustment clip to `track` (a video track), refused like [`add_clip`].
pub fn add_adjustment_clip(project: &Project, track: usize, start: Time, duration: Time) -> Result<Project, EditError> {
    add_clip(project, track, adjustment_clip(start, duration))
}

/// Adds a censor clip to `track` (a sticker track), refused like [`add_clip`].
pub fn add_censor_clip(project: &Project, track: usize, start: Time, duration: Time, censor: CensorContent, placement: Option<ClipPlacement>) -> Result<Project, EditError> {
    add_clip(project, track, censor_clip(start, duration, censor, placement))
}

/// Replaces how the censor clip `key` hides.
pub fn set_censor(project: &Project, key: ClipKey, censor: CensorContent) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    if !clip_of(project, key)?.is_censor() {
        return Err(EditError::NotCensor { key });
    }
    let mut next = project.clone();
    clip_mut(&mut next, key)?.censor = Some(censor);
    finish(project, next)
}

/// Makes clip `key` follow a motion track, or stop following with `None`. Refused when the follow
/// does not hold, see [`Project::follow_problem`].
pub fn set_follow(project: &Project, key: ClipKey, follow: Option<Follow>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    clip_of(project, key)?;
    if let Some(follow) = &follow {
        let problem = project.follow_problem(follow, key.track, key.clip).or_else(|| {
            let (track, clip) = project.follower_of(key.track, key.clip)?;
            Some(format!("this clip is the reference of clip {clip} on track {track}, which follows it, and a reference clip cannot follow a track"))
        });
        if let Some(problem) = problem {
            return Err(EditError::Invalid(vec![ValidationError::InvalidFollow { track: key.track, clip: key.clip, problem }]));
        }
    }
    let mut next = project.clone();
    clip_mut(&mut next, key)?.follow = follow;
    finish(project, next)
}

/// Locks the picture of clip `key` to a motion track of its own source, or ends the lock with
/// `None`. Refused when the lock does not hold, see [`Project::lock_problem`].
pub fn set_lock(project: &Project, key: ClipKey, lock: Option<TrackLock>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    clip_of(project, key)?;
    if let Some(problem) = lock.as_ref().and_then(|lock| project.lock_problem(lock, key.track, key.clip)) {
        return Err(EditError::Invalid(vec![ValidationError::InvalidLock { track: key.track, clip: key.clip, problem }]));
    }
    let mut next = project.clone();
    clip_mut(&mut next, key)?.lock = lock;
    finish(project, next)
}

/// Limits effect `effect` of clip `key` to `region`, or gives it the whole picture with `None`.
/// A link to a motion track that does not exist or is of another file is refused here, since
/// [`finish`] would otherwise drop it as a link left behind by an edit.
pub fn set_effect_region(project: &Project, key: ClipKey, effect: usize, region: Option<EffectRegion>) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    if let Some(link) = region.and_then(|region| region.link) {
        let source = &clip_of(project, key)?.source;
        let problem = match project.motion_track(link.track_id) {
            None => Some(format!("no motion track {}", link.track_id)),
            Some(motion) if motion.media_path != *source => Some(format!("motion track {} is of {}, not of the clip's source", link.track_id, motion.media_path)),
            Some(_) => None,
        };
        if let Some(problem) = problem {
            return Err(EditError::Invalid(vec![ValidationError::InvalidEffectRegion { track: key.track, clip: key.clip, effect, problem }]));
        }
    }
    let mut next = project.clone();
    let clip = clip_mut(&mut next, key)?;
    clip.effects.get_mut(effect).ok_or(EditError::EffectNotFound { key, effect })?.region = region;
    finish(project, next)
}

/// Adds `track`, or replaces the motion track with its id.
pub fn set_motion_track(project: &Project, track: MotionTrack) -> Result<Project, EditError> {
    let mut next = project.clone();
    match next.motion_tracks.iter_mut().find(|other| other.id == track.id) {
        Some(slot) => *slot = track,
        None => next.motion_tracks.push(track),
    }
    finish(project, next)
}

/// Removes the motion track `id`; what followed it stays where it was placed.
pub fn remove_motion_track(project: &Project, id: u32) -> Result<Project, EditError> {
    let mut next = project.clone();
    let index = next.motion_tracks.iter().position(|track| track.id == id).ok_or(EditError::MotionTrackNotFound { id })?;
    next.motion_tracks.remove(index);
    finish(project, next)
}

/// Adds `sample` to motion track `id`, or replaces its sample at the same source time.
pub fn set_track_sample(project: &Project, id: u32, sample: TrackSample) -> Result<Project, EditError> {
    let mut next = project.clone();
    next.motion_tracks.iter_mut().find(|track| track.id == id).ok_or(EditError::MotionTrackNotFound { id })?.upsert(sample);
    finish(project, next)
}

/// Sets the smoothing of everything that follows motion track `id`: the clips that follow it and
/// the effect regions linked to it, `smooth` seconds of source time (0 is off).
pub fn set_track_smooth(project: &Project, id: u32, smooth: f64) -> Result<Project, EditError> {
    project.motion_track(id).ok_or(EditError::MotionTrackNotFound { id })?;
    let mut next = project.clone();
    for track in &mut next.tracks {
        for clip in &mut track.clips {
            if let Some(follow) = clip.follow.as_mut().filter(|follow| follow.link.track_id == id) {
                follow.link.smooth = smooth;
            }
            if let Some(lock) = clip.lock.as_mut().filter(|lock| lock.link.track_id == id) {
                lock.link.smooth = smooth;
            }
            for effect in &mut clip.effects {
                if let Some(link) = effect.region.as_mut().and_then(|region| region.link.as_mut()).filter(|link| link.track_id == id) {
                    link.smooth = smooth;
                }
            }
        }
    }
    finish(project, next)
}

/// The most keyframes [`bake_follow`] writes for one property.
pub const MAX_BAKED_KEYFRAMES: usize = crate::keyframe::MAX_KEYFRAMES;

/// Turns the follow of clip `key` (a picture of `source_aspect`) into keyframes: X and Y at every
/// output frame of the clip (every few frames for a clip longer than [`MAX_BAKED_KEYFRAMES`]
/// frames), Width too when it follows the scale and Rotation when it follows the turn, each set
/// to where the clip shows with the follow; then the follow goes. The keyframes it writes replace
/// those of the same properties. A preset animation of a text clip moves on top as before, only
/// now after the motion rather than before it.
///
/// Keyframes start at the clip's start: inside a transition into the clip, where it already shows
/// before its start (a negative offset), the values hold those of its first frame, as keyframes
/// hold their first value before it, rather than following the object there. Each value is
/// clamped to the range a keyframe takes ([`MAX_PLACEMENT_OFFSET`], [`MIN_PLACEMENT_WIDTH`] to
/// [`MAX_PLACEMENT_WIDTH`], [`crate::keyframe::MAX_ROTATION`]), so an object followed far out of
/// the frame bakes to the edge of that range and the clip stops short of where the follow put it.
/// A follow in perspective is refused ([`EditError::BakePerspective`]): its corner pin has no
/// keyframes.
pub fn bake_follow(project: &Project, key: ClipKey, source_aspect: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let follow = clip_of(project, key)?.follow.ok_or(EditError::NotFollowing { key })?;
    if follow.perspective {
        return Err(EditError::BakePerspective { key });
    }
    let link = follow.link;
    bake_motion(project, key, source_aspect, link.follow_scale, link.follow_rotation, |transform, t| crate::schedule::follow_transform(project, &follow, transform, t), |clip| clip.follow = None)
}

/// Turns the lock of clip `key` (a picture of `source_aspect`) into keyframes, as [`bake_follow`]
/// does a follow: X and Y always, Width when the lock keeps the scale or zooms, Rotation when it
/// keeps the angle; then the lock goes. The pose is worked out with the clip's preset animations,
/// which then move on top of the keyframes, so a locked clip with a preset animation bakes close
/// to, not exactly at, where the lock put it.
pub fn bake_lock(project: &Project, key: ClipKey, source_aspect: f64) -> Result<Project, EditError> {
    unlocked(project, key.track)?;
    let lock = clip_of(project, key)?.lock.ok_or(EditError::NotLocked { key })?;
    if lock.perspective {
        return Err(EditError::BakePerspective { key });
    }
    let link = lock.link;
    bake_motion(project, key, source_aspect, link.follow_scale || lock.zoom != 1.0, link.follow_rotation, |transform, t| crate::schedule::lock_transform(project, key.track, key.clip, transform, t), |clip| clip.lock = None)
}

/// Writes X, Y (and Width with `scale`, Rotation with `rotation`) keyframes of clip `key` at its
/// output frames, each where `apply` moves its own transform at that time, then lets `done` take
/// the motion off the clip.
fn bake_motion(project: &Project, key: ClipKey, source_aspect: f64, scale: bool, rotation: bool, apply: impl Fn(&mut crate::keyframe::ClipTransform, Time), done: impl FnOnce(&mut Clip)) -> Result<Project, EditError> {
    let clip = clip_of(project, key)?;
    let output_aspect = f64::from(project.output.width) / f64::from(project.output.height.max(1));
    let rate = project.output.frame_rate;
    let first = rate.frame_at(clip.start).max(0);
    let end = clip.start.saturating_add(clip.duration);
    let count = (rate.frames_before(end) - first).max(1) as usize;
    let step = count.div_ceil(MAX_BAKED_KEYFRAMES - 1).max(1);
    let mut times: Vec<Time> = (0..count).step_by(step).filter_map(|i| rate.frame_start(first + i as i64)).map(|t| t.max(clip.start)).collect();
    let last = rate.frame_start(first + count as i64 - 1).unwrap_or(clip.start).max(clip.start);
    // With frames skipped, the last frame still gets its keyframe.
    if step > 1 && times.last().is_none_or(|at| *at < last) {
        times.push(last);
    }
    times.dedup();
    let mut baked: [Vec<Keyframe>; 4] = Default::default();
    for t in times {
        let offset = t.saturating_sub(clip.start);
        let mut transform = clip.transform_at(offset);
        apply(&mut transform, t);
        let rect = transform.rect(output_aspect, source_aspect);
        let values = [
            rect.x.clamp(-MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_OFFSET),
            rect.y.clamp(-MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_OFFSET),
            rect.width.clamp(MIN_PLACEMENT_WIDTH, MAX_PLACEMENT_WIDTH),
            transform.rotation.clamp(-crate::keyframe::MAX_ROTATION, crate::keyframe::MAX_ROTATION),
        ];
        for (keys, value) in baked.iter_mut().zip(values) {
            keys.push(Keyframe { at: offset, value, easing: Easing::Linear });
        }
    }
    let mut next = project.clone();
    let target = clip_mut(&mut next, key)?;
    let [x, y, width, turn] = baked;
    target.motion.keyframes.insert(ClipProperty::X, x);
    target.motion.keyframes.insert(ClipProperty::Y, y);
    if scale {
        target.motion.keyframes.insert(ClipProperty::Width, width);
    }
    if rotation {
        target.motion.keyframes.insert(ClipProperty::Rotation, turn);
    }
    done(target);

    finish(project, next)
}

/// One tracker run of a motion track: what it started from and what it made, checked against
/// the project when it is written ([`apply_track_run`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackRun {
    pub track_id: u32,
    /// The `media_path` of the track when the run started.
    pub media_path: String,
    /// The sample the run started from, as it was then.
    pub start: TrackSample,
    /// Whether the run went forwards through the file.
    pub forward: bool,
    /// The samples made, in the order made.
    pub samples: Vec<TrackSample>,
    /// Whether the run ended on a lost step (its last sample).
    pub lost: bool,
}

/// Tracker run `run` as it fits its motion track now: [`EditError::TrackRunStale`] when the track
/// shows another file or its start sample changed, and cut before the first sample the user
/// placed by hand inside the run since it started (then no longer lost: its end is not the loss).
pub fn fit_track_run(project: &Project, run: &TrackRun) -> Result<TrackRun, EditError> {
    let id = run.track_id;
    let track = project.motion_track(id).ok_or(EditError::MotionTrackNotFound { id })?;
    if track.media_path != run.media_path || !track.samples.iter().any(|s| *s == run.start) {
        return Err(EditError::TrackRunStale { id });
    }
    let start = run.start.source_time;
    let ahead = |at: Time| if run.forward { at > start } else { at < start };
    let nearer = |a: Time, b: Time| if run.forward { a < b } else { a > b };
    // The first sample placed by hand past the start, the way the run went.
    let manual_ahead = track.samples.iter().filter(|s| s.manual && ahead(s.source_time)).map(|s| s.source_time).reduce(|a, b| if nearer(a, b) { a } else { b });
    let samples: Vec<TrackSample> = run.samples.iter().filter(|s| manual_ahead.is_none_or(|bound| nearer(s.source_time, bound))).copied().collect();
    let lost = run.lost && samples.len() == run.samples.len();
    Ok(TrackRun { samples, lost, ..run.clone() })
}

/// Writes the samples of tracker run `run` to its motion track, as one edit.
///
/// The run must still fit the track: the same file and its start sample unchanged, else
/// [`EditError::TrackRunStale`]. A sample the user placed by hand inside the run since it started
/// cuts the run there. The samples the tracker made before between the run's first and last
/// source time go (the user's own stay, and a run never replaces one), then the run's go in. A run
/// that lost the object also takes away the tracker's older samples past the lost one, up to the
/// next sample placed by hand that way, so the path is not stitched onto stale ones. Nothing
/// changes without samples.
pub fn apply_track_run(project: &Project, run: &TrackRun) -> Result<Project, EditError> {
    let run = fit_track_run(project, run)?;
    let id = run.track_id;
    let mut next = project.clone();
    let track = next.motion_tracks.iter_mut().find(|track| track.id == id).ok_or(EditError::MotionTrackNotFound { id })?;
    let start = run.start.source_time;
    let ahead = |at: Time| if run.forward { at > start } else { at < start };
    let nearer = |a: Time, b: Time| if run.forward { a < b } else { a > b };
    let manual_ahead = track.samples.iter().filter(|s| s.manual && ahead(s.source_time)).map(|s| s.source_time).reduce(|a, b| if nearer(a, b) { a } else { b });
    let samples = &run.samples;
    let (Some(first), Some(last)) = (samples.first().map(|s| s.source_time), samples.last().map(|s| s.source_time)) else {
        return Ok(project.clone());
    };
    let (mut low, mut high) = (first.min(last), first.max(last));
    if run.lost {
        // Up to, not onto, the next sample placed by hand; with none, to the end that way.
        match (run.forward, manual_ahead) {
            (true, Some(bound)) => high = Time::from_ticks(bound.ticks() - 1),
            (true, None) => high = Time::from_ticks(i64::MAX),
            (false, Some(bound)) => low = Time::from_ticks(bound.ticks() + 1),
            (false, None) => low = Time::from_ticks(i64::MIN),
        }
    }
    track.samples.retain(|s| s.manual || s.source_time < low || s.source_time > high);
    for sample in samples {
        let manual_there = track.samples.binary_search_by_key(&sample.source_time, |s| s.source_time).is_ok_and(|i| track.samples[i].manual);
        if !manual_there {
            track.upsert(TrackSample { manual: false, ..*sample });
        }
    }
    finish(project, next)
}

/// Snapshot undo and redo over a project, keeping at most `depth` undo steps.
#[derive(Debug, Clone)]
pub struct EditHistory {
    current: Project,
    undo: VecDeque<Project>,
    redo: Vec<Project>,
    depth: usize,
}

impl EditHistory {
    /// A history starting at `project`. A `depth` of 0 keeps no undo steps.
    pub fn new(project: Project, depth: usize) -> Self {
        Self {
            current: project,
            undo: VecDeque::new(),
            redo: Vec::new(),
            depth,
        }
    }

    /// Applies `change` to the current project and to every undo and redo step alike, as no step
    /// of its own: for a change that must hold whatever is undone, such as files that moved.
    pub fn rewrite_all(&mut self, mut change: impl FnMut(&mut Project)) {
        change(&mut self.current);
        self.undo.iter_mut().for_each(&mut change);
        self.redo.iter_mut().for_each(&mut change);
    }

    /// The project after the edits applied so far.
    pub fn current(&self) -> &Project {
        &self.current
    }

    /// Whether [`EditHistory::undo`] has a step to go back to.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether [`EditHistory::redo`] has a step to go forward to.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Runs `command` on the current project and records the result. A refused command changes
    /// nothing, and neither does one that returns an equal project, so it adds no undo step.
    pub fn apply<F>(&mut self, command: F) -> Result<&Project, EditError>
    where
        F: FnOnce(&Project) -> Result<Project, EditError>,
    {
        let next = command(&self.current)?;
        if next != self.current {
            let previous = std::mem::replace(&mut self.current, next);
            self.push_undo(previous);
            self.redo.clear();
        }
        Ok(&self.current)
    }

    /// Locks or unlocks `track` without an undo step: the redo stack stays, and no later undo or
    /// redo changes the flag. Tracks are only ever appended, so an index names the same track in
    /// every snapshot; one that predates the track simply does not have it. Undo still restores
    /// the content of a locked track, because the lock refuses new edits and says nothing about
    /// the past.
    pub fn set_track_locked(&mut self, track: usize, locked: bool) -> Result<(), EditError> {
        track_mut(&mut self.current, track)?.locked = locked;
        for snapshot in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            if let Some(target) = snapshot.tracks.get_mut(track) {
                target.locked = locked;
            }
        }
        Ok(())
    }

    /// Goes back one step. Returns whether there was a step.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop_back() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.current, previous));
        true
    }

    /// Goes forward one undone step. Returns whether there was a step.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        let previous = std::mem::replace(&mut self.current, next);
        self.push_undo(previous);
        true
    }

    fn push_undo(&mut self, project: Project) {
        if self.depth == 0 {
            return;
        }
        if self.undo.len() == self.depth {
            self.undo.pop_front();
        }
        self.undo.push_back(project);
    }
}
