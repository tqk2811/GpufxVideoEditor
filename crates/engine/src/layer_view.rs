//! The flat view of a [`LayerProject`] and how an edit of that view is written back onto the
//! layers without losing what the view leaves out (layer model phase 6).
//!
//! The editor holds the layer project ([`LayerProject`]) as its state, saves it, renders it and
//! keeps it in its undo history. Most of its screens and many of its commands still read and edit
//! the flat view ([`LayerProject::view`]: tracks of clips, see [`LayerProject::flat_view`]). Each
//! clip and track of the view remembers which layer clip and layer track it shows
//! ([`ClipOrigin`], [`crate::project::TrackOrigin`]), so [`LayerProject::apply_flat`] writes the
//! change of an edited view onto the very layers it came from: ids, groups, skew, layer effects
//! and opacity, frames and content stay. What the view cannot carry faithfully is refused
//! ([`EditError::ViewEdit`]), never dropped.
//!
//! This is the one boundary between the two models (see `docs/designs/LayerRules-vi.md`, section
//! "Khung nhìn phẳng của editor").

use crate::keyframe::{ClipProperty, Keyframe};
use crate::layer::{layer_of_flat_clip, ContentCrop, ContentProperty, Layer, LayerClip, LayerFollow, LayerId, LayerKind, LayerProject, LayerProperty, LayerTransition, Track};
use crate::layer_edit::{find_layer, layer_place, shift_effects, shift_motion, tracks_mut, walk_mut, EditError};
use crate::project::{Clip, ClipOrigin, LayerOrigin, Project, TrackKind, TrackRef};
use crate::time::Time;
use std::collections::{BTreeMap, HashMap};

/// A layer clip of the result, by flat track and clip of the edited view.
type FinalKeys = HashMap<(usize, usize), (LayerId, usize)>;

impl LayerProject {
    /// The flat view of the project for the editor: [`LayerProject::to_flat`] whose clips and
    /// tracks name what they show, and which keeps this project as its origin, so
    /// [`Project::layer_project`] gives this project back (whole) while the view is unchanged.
    pub fn view(&self) -> Project {
        let mut view = self.to_flat();
        view.layer_origin = LayerOrigin::new(&view, self.clone());
        view
    }

    /// Writes the change from `before` (a view of this project, [`LayerProject::view`]) to `after`
    /// (that view after flat edits) onto this project. Clips keep their layer, so ids, groups,
    /// frames, layer motion and effects stay; a clip the edit made gets a layer of its own; a
    /// layer whose clips are all gone goes; a clip cut in two in a layer of one clip makes two
    /// layers, the right one a copy with a new id; moving a clip to another track moves its layer.
    /// A change of the place of a clip (placement, rotation, its keyframes, path, follow, lock)
    /// moves its layer; crop and opacity go to its content.
    ///
    /// Refused ([`EditError::ViewEdit`]) when the change has no faithful place: the clips of one
    /// layer spread over two tracks, a removed track holding a group. The result is validated.
    pub fn apply_flat(&self, before: &Project, after: &Project) -> Result<LayerProject, EditError> {
        if before == after {
            return Ok(self.clone());
        }
        let mut out = self.clone();
        out.output = after.output.clone();
        out.markers = after.markers.clone();
        out.beats = after.beats.clone();
        out.motion_tracks = after.motion_tracks.clone();
        out.template = after.template.clone();

        // Sound tracks are the same in both models: take them as they are.
        out.audio_tracks = after
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.kind == TrackKind::Audio)
            .map(|(position, track)| {
                let name = match track.origin.0 {
                    Some(TrackRef::Audio(a)) => self.audio_tracks.get(a).and_then(|old| old.name.clone()),
                    _ => None,
                };
                crate::layer::AudioTrack { clips: track.clips.iter().map(|clip| Clip { origin: ClipOrigin::default(), ..clip.clone() }).collect(), transitions: track.transitions.clone(), locked: track.locked, muted: track.hidden, name, view_hint: crate::layer::ViewHint { position: Some(position), ..Default::default() } }
            })
            .collect();

        // The layer track each picture track of `after` lands on; new tracks go on top.
        let mut target: Vec<Option<(Option<LayerId>, usize)>> = vec![None; after.tracks.len()];
        for (t, track) in after.tracks.iter().enumerate() {
            if track.kind == TrackKind::Audio {
                continue;
            }
            target[t] = Some(match track.origin.0 {
                Some(TrackRef::Picture { parent, index }) => (parent, index),
                _ => {
                    out.tracks.push(Track { locked: track.locked, hidden: track.hidden, ..Track::default() });
                    (None, out.tracks.len() - 1)
                }
            });
        }
        let kept: Vec<(Option<LayerId>, usize)> = target.iter().flatten().copied().collect();
        let removed: Vec<(Option<LayerId>, usize)> = before
            .tracks
            .iter()
            .filter_map(|track| match track.origin.0 {
                Some(TrackRef::Picture { parent, index }) if !kept.contains(&(parent, index)) => Some((parent, index)),
                _ => None,
            })
            .collect();
        for &(parent, index) in &removed {
            let holds_group = tracks_of(self, parent).and_then(|tracks| tracks.get(index)).is_some_and(|track| track.layers.iter().any(Layer::is_group));
            if holds_group {
                return Err(view_error("a removed track holds a group"));
            }
        }

        // Where each layer's clips went, and the clips of the view before, by origin.
        let mut entries: BTreeMap<LayerId, Vec<(usize, usize)>> = BTreeMap::new();
        let mut fresh: Vec<(usize, usize)> = Vec::new();
        for (t, track) in after.tracks.iter().enumerate() {
            if track.kind == TrackKind::Audio {
                continue;
            }
            for (c, clip) in track.clips.iter().enumerate() {
                match clip.origin.0 {
                    Some((id, _)) if find_layer(self, id).is_some() => entries.entry(id).or_default().push((t, c)),
                    _ => fresh.push((t, c)),
                }
            }
        }
        let mut old_clips: HashMap<(LayerId, usize), &Clip> = HashMap::new();
        for clip in before.tracks.iter().flat_map(|track| &track.clips) {
            if let Some(origin) = clip.origin.0 {
                old_clips.entry(origin).or_insert(clip);
            }
        }

        let mut keys: FinalKeys = HashMap::new();
        let mut follows: Vec<(LayerId, Option<crate::tracking::Follow>)> = Vec::new();
        let mut next_id = self.max_layer_id() + 1;
        let mut layer_ids = Vec::new();
        collect_ids(&self.tracks, &mut layer_ids);
        for id in layer_ids {
            let Some(old) = find_layer(self, id).cloned() else { continue };
            // A layer with no clip never shows in the view: nothing of it was edited there.
            if old.clips.is_empty() {
                continue;
            }
            let place = layer_place(&out, id).ok_or(EditError::LayerNotFound { id })?;
            let list = entries.remove(&id).unwrap_or_default();
            // Take the layer out; it goes back below, where its clips now are.
            tracks_mut(&mut out, place.parent)?[place.track].layers.retain(|layer| layer.id != id);
            if list.is_empty() {
                continue;
            }
            let t = list[0].0;
            if list.iter().any(|&(other, _)| other != t) {
                return Err(view_error(&format!("the clips of layer {id} would sit on two tracks")));
            }
            let (parent, track) = target[t].ok_or_else(|| view_error("a picture clip moved to a sound track"))?;
            let offset = parent_offset(self, parent);
            let clips: Vec<&Clip> = list.iter().map(|&(t, c)| &after.tracks[t].clips[c]).collect();
            // A layer of one clip filling it whose clip was cut: one layer per piece.
            let single = old.clips.len() == 1 && old.clips[0].clip.start == Time::ZERO && old.clips[0].clip.duration == old.duration;
            let groups: Vec<Vec<usize>> = if single { (0..clips.len()).map(|i| vec![i]).collect() } else { vec![(0..clips.len()).collect()] };
            for (n, group) in groups.into_iter().enumerate() {
                let mut layer = old.clone();
                if n > 0 {
                    layer.id = LayerId(next_id);
                    next_id += 1;
                    layer.slot = None;
                }
                let first = clips[group[0]];
                if single {
                    let (origin_clip, _) = first.origin.0.expect("an entry has an origin");
                    let before_clip = old_clips.get(&(origin_clip, 0)).copied();
                    let new_start = first.start.saturating_sub(offset);
                    let moved_source = before_clip.is_some_and(|b| b.source_in != first.source_in);
                    let delta = layer.start.saturating_sub(new_start);
                    if moved_source || n > 0 {
                        // A trim or a cut: what is inside keeps its place on the project.
                        shift_motion(&mut layer.motion, delta, first.duration);
                        shift_effects(&mut layer.effects, delta);
                        if let Some(held) = layer.clips.first_mut() {
                            shift_content(&mut held.content, delta);
                        }
                    }
                    layer.start = new_start;
                    layer.duration = first.duration;
                } else {
                    let low = group.iter().map(|&i| clips[i].start.saturating_sub(offset)).min().unwrap_or(layer.start);
                    if low < layer.start {
                        let delta = layer.start.saturating_sub(low);
                        shift_motion(&mut layer.motion, delta, layer.duration);
                        shift_effects(&mut layer.effects, delta);
                        layer.duration = layer.duration.saturating_add(delta);
                        layer.start = low;
                    }
                    let high = group.iter().filter_map(|&i| clips[i].end()).map(|end| end.saturating_sub(offset)).max().unwrap_or(layer.start);
                    let end = layer.end().unwrap_or(Time::MAX);
                    if high > end {
                        layer.duration = high.saturating_sub(layer.start);
                    }
                }
                let mut held_clips = Vec::new();
                for &i in &group {
                    let clip = clips[i];
                    let origin = clip.origin.0.expect("an entry has an origin");
                    let mut content = old.clips.get(origin.1).map(|held| held.content.clone()).unwrap_or_default();
                    // A subtitle cue has no place of its own: the subtitle layer places every cue.
                    if let Some(before_clip) = old_clips.get(&origin).copied().filter(|_| layer.kind != LayerKind::Subtitle) {
                        write_place(&mut layer, &mut content, before_clip, clip, &mut follows);
                    }
                    let mut inner = clip.clone();
                    inner.start = clip.start.saturating_sub(offset).saturating_sub(layer.start);
                    (inner.placement, inner.crop, inner.follow, inner.lock) = (None, None, None, None);
                    inner.motion = Default::default();
                    inner.origin = ClipOrigin::default();
                    held_clips.push((list[i], LayerClip { clip: inner, content }));
                }
                if single || held_clips.len() == 1 && layer.kind != LayerKind::Subtitle {
                    let held = &mut held_clips[0].1;
                    if n == 0 {
                        layer.slot = held.clip.slot.take();
                    } else {
                        held.clip.slot = None;
                    }
                }
                for (index, (key, _)) in held_clips.iter().enumerate() {
                    keys.insert(*key, (layer.id, index));
                }
                layer.clips = held_clips.into_iter().map(|(_, held)| held).collect();
                layer.transitions.clear();
                tracks_mut(&mut out, parent)?.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?.layers.push(layer);
            }
        }

        // Clips the edit made: a layer each, or a cue of the subtitle layer of their track.
        for &(t, c) in &fresh {
            let (parent, track) = target[t].ok_or_else(|| view_error("a picture clip on a sound track"))?;
            let clip = &after.tracks[t].clips[c];
            let offset = parent_offset(self, parent);
            let start = clip.start.saturating_sub(offset);
            let flat = &after.tracks[t];
            let tracks = tracks_mut(&mut out, parent)?;
            let row = tracks.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?;
            if flat.subtitle.is_some() && clip.is_text() {
                if let Some(layer) = row.layers.iter_mut().find(|layer| layer.kind == LayerKind::Subtitle) {
                    let mut inner = Clip { origin: ClipOrigin::default(), ..clip.clone() };
                    (inner.placement, inner.crop, inner.follow, inner.lock) = (None, None, None, None);
                    inner.motion = Default::default();
                    if start < layer.start {
                        let delta = layer.start.saturating_sub(start);
                        for held in &mut layer.clips {
                            held.clip.start = held.clip.start.saturating_add(delta);
                        }
                        layer.duration = layer.duration.saturating_add(delta);
                        layer.start = start;
                    }
                    inner.start = start.saturating_sub(layer.start);
                    if let Some(end) = inner.end() {
                        layer.duration = layer.duration.max(end);
                    }
                    layer.clips.push(LayerClip::new(inner));
                    layer.clips.sort_by_key(|held| held.clip.start);
                    continue;
                }
                let mut layer = Layer::new(LayerId(next_id), LayerKind::Subtitle, start, clip.duration);
                next_id += 1;
                layer.subtitle = flat.subtitle.clone();
                // The largest sentence pushes the frame out (user chốt 2026-12-19).
                layer.frame.auto_size = true;
                let mut inner = Clip { origin: ClipOrigin::default(), start: Time::ZERO, ..clip.clone() };
                (inner.placement, inner.crop, inner.follow, inner.lock) = (None, None, None, None);
                inner.motion = Default::default();
                layer.clips.push(LayerClip::new(inner));
                row.layers.push(layer);
                continue;
            }
            let kind = match flat.kind {
                _ if clip.is_censor() || clip.is_adjustment() => LayerKind::Sticker,
                _ if clip.is_text() => LayerKind::Text,
                TrackKind::Sticker => LayerKind::Sticker,
                TrackKind::Text => LayerKind::Text,
                TrackKind::Video | TrackKind::Audio => LayerKind::Video,
            };
            let mut flat_clip = Clip { origin: ClipOrigin::default(), start, ..clip.clone() };
            let follow = flat_clip.follow.take();
            let id = LayerId(next_id);
            next_id += 1;
            let layer = layer_of_flat_clip(id, kind, &flat_clip, |_| None).map_err(|error| EditError::Invalid(vec![error]))?;
            follows.push((id, follow));
            keys.insert((t, c), (id, 0));
            row.layers.push(layer);
        }
        // Subtitle cues: index them now that their layer holds them all, in order.
        for &(t, c) in &fresh {
            if keys.contains_key(&(t, c)) {
                continue;
            }
            let (parent, track) = target[t].expect("checked above");
            let clip = &after.tracks[t].clips[c];
            let offset = parent_offset(self, parent);
            if let Some(layer) = tracks_of(&out, parent).and_then(|tracks| tracks.get(track)).and_then(|row| row.layers.iter().find(|layer| layer.kind == LayerKind::Subtitle)) {
                let at = clip.start.saturating_sub(offset).saturating_sub(layer.start);
                if let Some(index) = layer.clips.iter().position(|held| held.clip.start == at) {
                    keys.insert((t, c), (layer.id, index));
                }
            }
        }

        // Track flags, subtitle styles and transitions, track by track of the view.
        for (t, flat) in after.tracks.iter().enumerate() {
            let Some((parent, track)) = target[t] else { continue };
            let old_flat = before.tracks.iter().find(|old| old.origin.0 == flat.origin.0 && flat.origin.0.is_some());
            let row = tracks_mut(&mut out, parent)?.get_mut(track).ok_or(EditError::TrackNotFound { parent, track })?;
            row.layers.sort_by_key(|layer| layer.start);
            if old_flat.is_none_or(|old| old.locked != flat.locked) {
                row.locked = flat.locked;
            }
            if old_flat.is_none_or(|old| old.hidden != flat.hidden) {
                row.hidden = flat.hidden;
            }
            row.view_hint = crate::layer::ViewHint { position: Some(t), kind: Some(flat.kind), subtitle: flat.subtitle.clone() };
            if old_flat.is_some_and(|old| old.subtitle != flat.subtitle) {
                for layer in row.layers.iter_mut().filter(|layer| layer.kind == LayerKind::Subtitle) {
                    layer.subtitle = flat.subtitle.clone();
                }
            }
            // Transitions next to a group never show in the view: keep those whose layers stay.
            let ids: Vec<LayerId> = row.layers.iter().map(|layer| layer.id).collect();
            let groups: Vec<LayerId> = row.layers.iter().filter(|layer| layer.is_group()).map(|layer| layer.id).collect();
            row.transitions.retain(|tr| {
                let Some(at) = ids.iter().position(|id| *id == tr.after_layer) else { return false };
                groups.contains(&tr.after_layer) || ids.get(at + 1).is_some_and(|next| groups.contains(next))
            });
            for tr in &flat.transitions {
                let (Some(&(a, ca)), Some(&(b, _))) = (keys.get(&(t, tr.after_clip)), keys.get(&(t, tr.after_clip + 1))) else {
                    return Err(view_error(&format!("a transition after clip {} of track {t} has no clip on one side", tr.after_clip)));
                };
                if a == b {
                    let layer = row.layers.iter_mut().find(|layer| layer.id == a).expect("the layer is on its track");
                    layer.transitions.push(crate::project::Transition { after_clip: ca, ..tr.clone() });
                } else {
                    row.transitions.push(LayerTransition { after_layer: a, package: tr.package.clone(), duration: tr.duration, params: tr.params.clone() });
                }
            }
            let order: Vec<LayerId> = row.layers.iter().map(|layer| layer.id).collect();
            row.transitions.sort_by_key(|tr| order.iter().position(|id| *id == tr.after_layer));
        }

        // Follows name their reference by flat track and clip: find its layer clip.
        for (id, follow) in follows {
            let layer_follow = match follow {
                None => None,
                Some(follow) => match keys.get(&(follow.ref_track, follow.ref_clip)) {
                    Some(&(ref_layer, ref_clip)) => Some(LayerFollow { link: follow.link, ref_layer, ref_clip, offset: follow.offset, follow_distance_scale: follow.follow_distance_scale, perspective: follow.perspective }),
                    None => return Err(view_error(&format!("layer {id} follows a clip that is not on a picture track"))),
                },
            };
            if let Some(layer) = walk_mut(&mut out.tracks, id) {
                layer.motion.follow = layer_follow;
            }
        }

        // Tracks the edit removed, last first so the indices hold.
        let mut removed = removed;
        removed.sort_by(|a, b| b.1.cmp(&a.1));
        for (parent, index) in removed {
            let tracks = tracks_mut(&mut out, parent)?;
            if index < tracks.len() {
                if !tracks[index].layers.is_empty() {
                    return Err(view_error(&format!("removed track {index} still holds layers")));
                }
                tracks.remove(index);
            }
        }
        let errors = crate::layer::validate_layers(&out);
        if errors.is_empty() {
            Ok(out)
        } else {
            Err(EditError::Invalid(errors))
        }
    }
}

fn view_error(problem: &str) -> EditError {
    EditError::ViewEdit { problem: problem.to_owned() }
}

fn collect_ids(tracks: &[Track], ids: &mut Vec<LayerId>) {
    for layer in tracks.iter().flat_map(|track| &track.layers) {
        if layer.is_group() {
            collect_ids(&layer.tracks, ids);
        } else {
            ids.push(layer.id);
        }
    }
}

fn tracks_of(project: &LayerProject, parent: Option<LayerId>) -> Option<&Vec<Track>> {
    match parent {
        None => Some(&project.tracks),
        Some(id) => find_layer(project, id).map(|layer| &layer.tracks),
    }
}

/// Where the timeline of `parent` starts on the project: the starts of the groups around it.
fn parent_offset(project: &LayerProject, parent: Option<LayerId>) -> Time {
    let mut offset = Time::ZERO;
    let mut at = parent;
    while let Some(id) = at {
        let Some(layer) = find_layer(project, id) else { break };
        offset = offset.saturating_add(layer.start);
        at = layer_place(project, id).and_then(|place| place.parent);
    }
    offset
}

fn shift_content(content: &mut crate::layer::ClipContent, delta: Time) {
    for keys in content.keyframes.values_mut() {
        for key in keys {
            key.at = key.at.saturating_add(delta);
        }
    }
}

/// Writes the change of the place of a clip in the view (`before` to `after`) onto its layer and
/// content: only what changed, so what the view leaves out (skew, anchor, the frame equations of
/// a path, frame aspect...) stays. The inverse of how [`LayerProject::flat_view`] shows them.
pub(crate) fn write_place(layer: &mut Layer, content: &mut crate::layer::ClipContent, before: &Clip, after: &Clip, follows: &mut Vec<(LayerId, Option<crate::tracking::Follow>)>) {
    let motion = &mut layer.motion;
    let frame_width = layer.frame.width.max(f64::MIN_POSITIVE);
    let width = after.placement.map_or(frame_width * motion.scale, |placement| placement.width);
    // x, y are where the anchor is (user chốt 2026-12-19), the placement the top left corner.
    let [ax, ay] = motion.anchor;
    if before.placement != after.placement {
        match after.placement {
            Some(placement) => {
                motion.x = placement.x + placement.width * ax;
                motion.y = placement.y + placement.width * ay;
                motion.scale = placement.width / frame_width;
            }
            None => {
                (motion.x, motion.y) = (ax, ay);
                motion.scale = 1.0 / frame_width;
            }
        }
    }
    if before.motion.rotation != after.motion.rotation {
        motion.rotation = after.motion.rotation;
    }
    let shifted = |keys: &[Keyframe], offset: f64, factor: f64| keys.iter().map(|key| Keyframe { value: key.value * factor + offset, ..key.clone() }).collect::<Vec<_>>();
    for (flat, property) in [(ClipProperty::X, LayerProperty::X), (ClipProperty::Y, LayerProperty::Y), (ClipProperty::Width, LayerProperty::Scale), (ClipProperty::Rotation, LayerProperty::Rotation)] {
        let (old, new) = (before.motion.keyframes.get(&flat), after.motion.keyframes.get(&flat));
        if old == new {
            continue;
        }
        match new {
            None => {
                motion.keyframes.remove(&property);
            }
            Some(keys) => {
                let keys = match flat {
                    ClipProperty::X => shifted(keys, width * ax, 1.0),
                    ClipProperty::Y => shifted(keys, width * ay, 1.0),
                    ClipProperty::Width => shifted(keys, 0.0, 1.0 / frame_width),
                    _ => keys.clone(),
                };
                motion.keyframes.insert(property, keys);
            }
        }
    }
    if before.motion.path != after.motion.path {
        motion.path = after.motion.path.as_ref().map(|path| {
            let mut path = path.clone();
            if let Some(old) = &motion.path {
                (path.anchor_x, path.anchor_y, path.scale_x, path.scale_y, path.skew_x, path.skew_y) = (old.anchor_x.clone(), old.anchor_y.clone(), old.scale_x.clone(), old.scale_y.clone(), old.skew_x.clone(), old.skew_y.clone());
            }
            path
        });
    }
    if before.lock != after.lock {
        motion.lock = after.lock;
        if after.lock.is_some() {
            motion.follow = None;
        }
    }
    if before.follow != after.follow {
        follows.push((layer.id, after.follow));
    }
    if before.motion.opacity != after.motion.opacity {
        content.opacity = after.motion.opacity;
    }
    let (old, new) = (before.motion.keyframes.get(&ClipProperty::Opacity), after.motion.keyframes.get(&ClipProperty::Opacity));
    if old != new {
        match new {
            None => {
                content.keyframes.remove(&ContentProperty::Opacity);
            }
            Some(keys) => {
                content.keyframes.insert(ContentProperty::Opacity, keys.clone());
            }
        }
    }
    if before.crop != after.crop {
        content.crop = after.crop.map_or(ContentCrop::default(), |crop| ContentCrop { left: crop.x, top: crop.y, right: crop.x + crop.width, bottom: crop.y + crop.height });
    }
}
