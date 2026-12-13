//! The project the editor holds: a layer project ([`LayerProject`]) with its undo history, and the
//! flat view of it ([`LayerProject::view`]) that most screens and commands still read and edit.
//!
//! Every edit ends on the layer project: an edit of the view is written back by
//! [`LayerProject::apply_flat`], which keeps ids, groups and everything the view leaves out; an
//! edit of the layers ([`DocHistory::apply_layers`]) runs a command of [`engine::layer_edit`]
//! directly. Saving, rendering and exporting read the layer project through the view's origin
//! ([`Project::layer_project`]), so nothing goes through the lossy
//! [`LayerProject::from_flat`]. See `docs/designs/LayerRules-vi.md`, "Khung nhìn phẳng của editor".

use engine::layer::LayerProject;
use engine::{EditError, Project, TrackRef};
use std::collections::VecDeque;

/// Snapshot undo and redo over a layer project, with the flat view of the current one.
#[derive(Debug, Clone)]
pub struct DocHistory {
    current: LayerProject,
    view: Project,
    undo: VecDeque<LayerProject>,
    redo: Vec<LayerProject>,
    depth: usize,
}

impl DocHistory {
    /// A history starting at the layer project behind `project` (the one it was read from, or
    /// [`LayerProject::from_flat`] of a project made in memory). A `depth` of 0 keeps no undo steps.
    /// A view edited in a way its layers cannot take (which no caller hands over: they pass views
    /// fresh from [`LayerProject::view`] or a file) starts from [`LayerProject::from_flat`] and says
    /// so on stderr.
    pub fn new(project: Project, depth: usize) -> Self {
        let layers = match project.layer_project() {
            Ok(layers) => layers.into_owned(),
            Err(error) => {
                eprintln!("the layers behind the project are lost, it starts from its flat view: {error}");
                LayerProject::from_flat(&project).unwrap_or_else(|error| {
                    eprintln!("and the flat view has no layers either, it starts empty: {error}");
                    LayerProject::from_flat(&Project { tracks: Vec::new(), ..project.clone() }).expect("a project without tracks has layers")
                })
            }
        };
        Self::from_layers(layers, depth)
    }

    /// A history starting at `layers`.
    pub fn from_layers(layers: LayerProject, depth: usize) -> Self {
        let view = layers.view();
        Self { current: layers, view, undo: VecDeque::new(), redo: Vec::new(), depth }
    }

    /// The flat view of the current project.
    pub fn current(&self) -> &Project {
        &self.view
    }

    /// The current layer project.
    pub fn layers(&self) -> &LayerProject {
        &self.current
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The view after `command` (an edit of the view), written onto the layers, without recording
    /// it: for a drag shown live. Commit it with [`DocHistory::commit_view`].
    pub fn preview(&self, command: impl FnOnce(&Project) -> Result<Project, EditError>) -> Result<Project, EditError> {
        let after = command(&self.view)?;
        if after == self.view {
            return Ok(self.view.clone());
        }
        Ok(self.current.apply_flat(&self.view, &after)?.view())
    }

    /// Runs `command` on the view and records the result, written onto the layers, as one step.
    /// A refused command changes nothing, and neither does one that changes nothing.
    pub fn apply(&mut self, command: impl FnOnce(&Project) -> Result<Project, EditError>) -> Result<&Project, EditError> {
        let after = command(&self.view)?;
        if after == self.view {
            return Ok(&self.view);
        }
        let next = self.current.apply_flat(&self.view, &after)?;
        self.push(next);
        Ok(&self.view)
    }

    /// [`Self::apply`], then `then` on the layer project the flat edit made, recorded as one step
    /// (the frame of a new subtitle layer, which the flat view has no place for).
    pub fn apply_then(&mut self, command: impl FnOnce(&Project) -> Result<Project, EditError>, then: impl FnOnce(&LayerProject) -> Result<LayerProject, engine::layer_edit::EditError>) -> Result<&Project, EditError> {
        let after = command(&self.view)?;
        if after == self.view {
            return Ok(&self.view);
        }
        let next = self.current.apply_flat(&self.view, &after)?;
        let next = then(&next)?;
        self.push(next);
        Ok(&self.view)
    }

    /// Runs `command`, an edit of the layer project, and records the result as one step.
    pub fn apply_layers(&mut self, command: impl FnOnce(&LayerProject) -> Result<LayerProject, engine::layer_edit::EditError>) -> Result<&Project, EditError> {
        let next = command(&self.current)?;
        self.push(next);
        Ok(&self.view)
    }

    /// Records a view made by [`DocHistory::preview`] as one step: the layer project the preview
    /// computed (the view's origin), or, for a view changed since, that change written onto it. A
    /// change the layers cannot take is refused and records nothing.
    pub fn commit_view(&mut self, shown: &Project) -> Result<(), EditError> {
        let next = shown.layer_project()?.into_owned();
        self.push(next);
        Ok(())
    }

    fn push(&mut self, next: LayerProject) {
        if next == self.current {
            return;
        }
        let previous = std::mem::replace(&mut self.current, next);
        self.view = self.current.view();
        if self.depth > 0 {
            if self.undo.len() == self.depth {
                self.undo.pop_front();
            }
            self.undo.push_back(previous);
        }
        self.redo.clear();
    }

    /// Applies `change` to the view of the current project and of every undo and redo step alike,
    /// as no step of its own: for a change that must hold whatever is undone, such as files that
    /// moved. A step the change cannot be written onto is left as it was, and the first such
    /// refusal is returned (the others are still rewritten).
    pub fn rewrite_all(&mut self, mut change: impl FnMut(&mut Project)) -> Result<(), EditError> {
        let mut refused = None;
        let mut rewrite = |layers: &mut LayerProject| {
            let before = layers.view();
            let mut after = before.clone();
            change(&mut after);
            match layers.apply_flat(&before, &after) {
                Ok(next) => *layers = next,
                Err(error) => {
                    refused.get_or_insert(error);
                }
            }
        };
        rewrite(&mut self.current);
        self.undo.iter_mut().for_each(&mut rewrite);
        self.redo.iter_mut().for_each(&mut rewrite);
        self.view = self.current.view();
        refused.map_or(Ok(()), |error| Err(error.into()))
    }

    /// Locks or unlocks track `track` of the view without an undo step, in every snapshot that has
    /// the same layer track (see [`engine::EditHistory::set_track_locked`]). Tracks have no id, so
    /// a picture track of another snapshot counts as the same when it sits at the same place and
    /// holds one of the same layers (or both are empty under a parent with as many tracks); a
    /// sound track when it sits at the same place among as many sound tracks.
    pub fn set_track_locked(&mut self, track: usize, locked: bool) -> Result<(), EditError> {
        let origin = self.view.tracks.get(track).ok_or(EditError::TrackNotFound { track })?.origin.0;
        let shape = |layers: &mut LayerProject| -> Option<(Vec<engine::layer::LayerId>, usize)> {
            match origin {
                Some(TrackRef::Audio(_)) => Some((Vec::new(), layers.audio_tracks.len())),
                Some(TrackRef::Picture { parent, index }) => {
                    let count = match parent {
                        None => layers.tracks.len(),
                        Some(id) => engine::layer_edit::walk_mut(&mut layers.tracks, id)?.tracks.len(),
                    };
                    Some((picture_track(layers, parent, index)?.layers.iter().map(|layer| layer.id).collect(), count))
                }
                None => None,
            }
        };
        let Some((ids, count)) = shape(&mut self.current) else { return Ok(()) };
        let same = |layers: &mut LayerProject| {
            shape(layers).is_some_and(|(other, other_count)| if ids.is_empty() || other.is_empty() { ids.is_empty() && other.is_empty() && count == other_count } else { other.iter().any(|id| ids.contains(id)) })
        };
        let set = |layers: &mut LayerProject| match origin {
            Some(TrackRef::Audio(a)) => {
                if let Some(target) = layers.audio_tracks.get_mut(a) {
                    target.locked = locked;
                }
            }
            Some(TrackRef::Picture { parent, index }) => {
                if let Some(target) = picture_track(layers, parent, index) {
                    target.locked = locked;
                }
            }
            None => {}
        };
        set(&mut self.current);
        let mut others = |layers: &mut LayerProject| {
            if same(layers) {
                set(layers);
            }
        };
        self.undo.iter_mut().for_each(&mut others);
        self.redo.iter_mut().for_each(&mut others);
        self.view = self.current.view();
        Ok(())
    }

    /// Folds or opens group `id` on the timeline without an undo step, in every snapshot that has
    /// the group, like [`DocHistory::set_track_locked`]. False when the current project has no
    /// such group or it already is so.
    pub fn set_group_collapsed(&mut self, id: engine::layer::LayerId, collapsed: bool) -> bool {
        let changed = engine::layer_edit::find_layer(&self.current, id).is_some_and(|layer| layer.is_group() && layer.collapsed != collapsed);
        if !changed {
            return false;
        }
        let set = |layers: &mut LayerProject| {
            if let Some(group) = engine::layer_edit::walk_mut(&mut layers.tracks, id).filter(|layer| layer.is_group()) {
                group.collapsed = collapsed;
            }
        };
        set(&mut self.current);
        self.undo.iter_mut().for_each(set);
        self.redo.iter_mut().for_each(set);
        self.view = self.current.view();
        true
    }

    /// Goes back one step. Returns whether there was a step.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop_back() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.current, previous));
        self.view = self.current.view();
        true
    }

    /// Goes forward one undone step. Returns whether there was a step.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        let previous = std::mem::replace(&mut self.current, next);
        self.undo.push_back(previous);
        self.view = self.current.view();
        true
    }
}

/// Picture track `index` of `parent` (the project, or a group).
fn picture_track(layers: &mut LayerProject, parent: Option<engine::layer::LayerId>, index: usize) -> Option<&mut engine::layer::Track> {
    match parent {
        None => layers.tracks.get_mut(index),
        Some(id) => engine::layer_edit::walk_mut(&mut layers.tracks, id)?.tracks.get_mut(index),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::layer::{LayerKind, Track};
    use engine::layer_edit as edit;
    use engine::{Output, Time, SUPPORTED_VERSION};

    fn clip(source: &str, start: i64, duration: i64) -> engine::Clip {
        crate::editor::new_clip(source, Time::from_ticks(start), Time::from_ticks(duration))
    }

    /// A video layer at the bottom and a skewed video layer in a group above it.
    fn grouped() -> (LayerProject, engine::layer::LayerId, engine::layer::LayerId) {
        let empty = LayerProject { version: SUPPORTED_VERSION, output: Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![Track::default(), Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None };
        let (p, _) = edit::add_clip_layer(&empty, LayerKind::Video, None, 0, clip("a.mp4", 0, 360_000), None).unwrap();
        let (p, b) = edit::add_clip_layer(&p, LayerKind::Video, None, 1, clip("b.mp4", 90_000, 180_000), None).unwrap();
        let mut motion = edit::find_layer(&p, b).unwrap().motion.clone();
        motion.skew_y = -7.0;
        let p = edit::set_layer_motion(&p, b, motion).unwrap();
        let (p, group) = edit::group_layers(&p, &[b]).unwrap();
        (p, b, group)
    }

    #[test]
    fn a_flat_edit_saves_and_loads_with_its_ids_group_and_skew() {
        let (layers, b, group) = grouped();
        let mut history = DocHistory::from_layers(layers.clone(), 10);
        let key = history.current().tracks.iter().enumerate().find_map(|(track, flat)| flat.clips.iter().position(|clip| clip.source == "b.mp4").map(|clip| engine::ClipKey { track, clip })).unwrap();
        history.apply(|view| engine::set_gain(view, key, -3.0)).unwrap();
        let saved = history.current().to_json().unwrap();
        let read = LayerProject::from_json(&saved).unwrap();
        assert_eq!(&read, history.layers(), "save and load give the same layers");
        let layer = edit::find_layer(&read, b).expect("the layer keeps its id");
        assert_eq!((layer.motion.skew_y, layer.clips[0].clip.gain_db), (-7.0, -3.0));
        assert!(edit::find_layer(&read, group).is_some_and(|g| g.is_group()));
        assert!(history.undo());
        assert_eq!(history.layers(), &layers, "one undo step");
    }

    /// Drops the track that holds the group from a view: an edit the layers cannot take.
    fn drop_group_track(view: &mut Project) {
        view.tracks.retain(|track| track.origin.0 != Some(TrackRef::Picture { parent: None, index: 1 }));
    }

    #[test]
    fn committing_a_preview_the_layers_cannot_take_is_refused_and_keeps_the_group() {
        let (layers, _, group) = grouped();
        let mut history = DocHistory::from_layers(layers.clone(), 10);
        let mut shown = history.preview(|view| Ok(view.clone())).unwrap();
        drop_group_track(&mut shown);
        assert!(history.commit_view(&shown).is_err(), "refused");
        assert_eq!(history.layers(), &layers, "nothing recorded");
        assert!(edit::find_layer(history.layers(), group).is_some());
        assert!(!history.can_undo());
    }

    #[test]
    fn a_rewrite_the_layers_cannot_take_is_reported() {
        let (layers, ..) = grouped();
        let mut history = DocHistory::from_layers(layers.clone(), 10);
        assert!(history.rewrite_all(drop_group_track).is_err(), "the refusal is reported");
        assert_eq!(history.layers(), &layers, "the step is left as it was");
    }

    /// A lock goes to another snapshot only onto the same track, not onto whatever track sits at
    /// that index there.
    #[test]
    fn a_lock_does_not_land_on_another_track_of_an_undo_step() {
        let (mut layers, ..) = grouped();
        layers.tracks.insert(0, Track::default());
        let mut history = DocHistory::from_layers(layers, 10);
        history.apply_layers(|p| edit::remove_track(p, None, 0)).unwrap();
        let track = history.current().tracks.iter().position(|t| t.origin.0 == Some(TrackRef::Picture { parent: None, index: 0 })).unwrap();
        history.set_track_locked(track, true).unwrap();
        assert!(history.layers().tracks[0].locked);
        assert!(history.undo());
        assert!(!history.layers().tracks[0].locked, "the empty track of the step before is not locked");
    }

    #[test]
    fn a_layer_edit_is_one_step_and_shows_in_the_view() {
        let (layers, b, group) = grouped();
        let mut history = DocHistory::from_layers(layers, 10);
        history.apply_layers(|p| edit::ungroup(p, group)).unwrap();
        assert!(edit::find_layer(history.layers(), group).is_none());
        assert!(history.current().tracks.iter().flat_map(|t| &t.clips).any(|clip| clip.origin.0.is_some_and(|(id, _)| id == b)));
        assert!(history.undo());
        assert!(edit::find_layer(history.layers(), group).is_some());
    }
}
