//! The layer commands of the timeline: selecting a layer by its block, grouping and ungrouping,
//! folding a group, and the time commands of a block (move, trim, split, delete). They run on the
//! layer project ([`engine::layer_edit`]) as one undo step each. See
//! `docs/designs/TimelineRules-vi.md`.

use super::{EditorState, Status};
use crate::i18n::Message;
use crate::timeline::layers::{apply_layer_command, layer_blocks, layer_drag_command, layer_snap_points, rows, LayerBlock, LayerCommand, LayerDrag, LayerZone};
use crate::timeline::snap::snap_tolerance;
use crate::timeline::view::Row;
use engine::layer::{LayerId, LayerProject};
use engine::layer_edit;
use engine::Time;

impl EditorState {
    /// The selected layers (selected by their blocks), in the order they were picked.
    pub fn selected_layers(&self) -> &[LayerId] {
        &self.layer_selection
    }

    pub fn is_layer_selected(&self, id: LayerId) -> bool {
        self.layer_selection.contains(&id)
    }

    /// Adds layer `id` to the layer selection or takes it out, as Ctrl + click on a block does.
    pub fn toggle_layer_in_selection(&mut self, id: LayerId) {
        let layers = std::mem::take(&mut self.layer_selection);
        self.select(None);
        self.layer_selection = layers;
        match self.layer_selection.iter().position(|selected| *selected == id) {
            Some(index) => {
                self.layer_selection.remove(index);
            }
            None => self.layer_selection.push(id),
        }
    }

    /// The layers a layer command acts on: the selected layers, else the layers of the selected
    /// clips. Without repeats.
    fn layers_to_act_on(&self) -> Vec<LayerId> {
        let mut ids = self.layer_selection.clone();
        if ids.is_empty() {
            for key in self.selected_clips() {
                let origin = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).and_then(|clip| clip.origin.0);
                if let Some((id, _)) = origin.filter(|(id, _)| !ids.contains(id)) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    /// Adds `item`, dropped at `at` on picture row `row`, into the layer whose block body is there:
    /// the clip starts at `start` (the nearest free place of the row) and the layer grows to take
    /// it. `None` when no such layer is under the drop (a group, empty space, a sound row), so the
    /// drop makes a layer of its own; `Some(None)` when the layer refused it, with a status.
    pub(super) fn drop_into_layer(&mut self, item: &crate::media::MediaItem, row: usize, at: Time, start: Time, duration: Time) -> Option<Option<engine::ClipKey>> {
        let block = layer_blocks(self.history.layers(), self.project()).into_iter().filter(|block| block.row == row && block.contains(at) && !block.is_group()).max_by_key(|block| block.depth)?;
        let clip = self.new_library_clip(item, start.saturating_sub(block.start), duration);
        if !self.run_layers(|layers| layer_edit::add_clip(layers, block.id, clip)) {
            return Some(None);
        }
        let key = self.project().tracks.iter().enumerate().find_map(|(t, track)| {
            let c = track.clips.iter().position(|clip| clip.origin.0.is_some_and(|(id, _)| id == block.id) && clip.start == start && clip.source == item.source)?;
            Some(engine::ClipKey { track: t, clip: c })
        });
        if let Some(key) = key {
            self.select(Some(key));
        }
        Some(key)
    }

    /// A clip dragged from a layer of several clips onto another picture row leaves its layer for
    /// a layer of its own there, at `landing`, through the layer commands: the flat bridge refuses
    /// the clips of one layer on two tracks. The new layer takes the frame and the still motion of
    /// the old one (its keyframes, path, follow and lock stay behind) and the clip keeps its
    /// content. One undo step. False when the command is not such a move, so the flat one runs.
    pub(super) fn move_clip_out_of_its_layer(&mut self, command: crate::timeline::drag::EditCommand, landing: Option<crate::timeline::drag::ClipSpan>) -> bool {
        let crate::timeline::drag::EditCommand::Move { key, track, .. } = command else { return false };
        if track == key.track {
            return false;
        }
        let Some((id, index)) = self.layer_of(key) else { return false };
        let Some(old) = layer_edit::find_layer(self.history.layers(), id).cloned() else { return false };
        if old.clips.len() < 2 {
            return false;
        }
        let Some(engine::TrackRef::Picture { parent, index: target }) = self.project().tracks.get(track).and_then(|row| row.origin.0) else { return false };
        let Some(span) = landing else {
            // The flat command says why it cannot land.
            return false;
        };
        let start = span.start.saturating_sub(crate::timeline::layers::parent_start(self.history.layers(), parent));
        let mut moved = None;
        let done = self.run_layers(|layers| {
            let (next, new_id) = clip_to_own_layer(layers, id, index, parent, target, start)?;
            moved = Some(new_id);
            Ok(next)
        });
        // The view is rebuilt after the edit, so its track indexes may have moved: select the
        // clip by its new layer.
        if let Some(new_id) = moved.filter(|_| done) {
            self.select_first_clip_of(new_id);
        }
        true
    }

    /// Selects the first clip of layer `id` in the view.
    pub(super) fn select_first_clip_of(&mut self, id: LayerId) {
        self.selection = self.project().tracks.iter().enumerate().find_map(|(track, row)| row.clips.iter().position(|clip| clip.origin.0 == Some((id, 0))).map(|clip| engine::ClipKey { track, clip }));
    }

    /// Drops the selected layers the project no longer has.
    pub(super) fn keep_existing_layers(&mut self) {
        let layers = self.history.layers();
        let kept: Vec<LayerId> = self.layer_selection.iter().copied().filter(|id| layer_edit::find_layer(layers, *id).is_some()).collect();
        self.layer_selection = kept;
    }

    /// Groups the selected layers (or the layers of the selected clips) and selects the group. The
    /// picture stays as it is (see [`layer_edit::group_layers`]).
    pub fn group_selected(&mut self) {
        let ids = self.layers_to_act_on();
        if ids.is_empty() {
            self.status = Status::Info(Message::SelectLayersToGroup);
            return;
        }
        self.group_layers(&ids);
    }

    /// Groups `ids` and selects the group.
    pub fn group_layers(&mut self, ids: &[LayerId]) {
        let mut group = None;
        if self.run_layers(|layers| {
            let (next, id) = layer_edit::group_layers(layers, ids)?;
            group = Some(id);
            Ok(next)
        }) {
            self.select_layer(group);
        }
    }

    /// Ungroups the selected group, selecting what it held.
    pub fn ungroup_selected(&mut self) {
        let groups: Vec<LayerId> = self.layers_to_act_on().into_iter().filter(|id| layer_edit::find_layer(self.history.layers(), *id).is_some_and(|layer| layer.is_group())).collect();
        let [group] = groups[..] else {
            self.status = Status::Info(Message::SelectGroupToUngroup);
            return;
        };
        self.ungroup(group);
    }

    /// Folds or opens group `id` on the timeline. Kept in the project (so it opens the same way),
    /// but no undo step, like the lock of a track.
    pub fn set_group_collapsed(&mut self, id: LayerId, collapsed: bool) {
        if self.history.set_group_collapsed(id, collapsed) {
            self.revision += 1;
        }
    }

    /// The blocks of every layer on the timeline.
    pub fn layer_blocks(&self) -> Vec<LayerBlock> {
        layer_blocks(self.history.layers(), self.project())
    }

    /// The rows of the timeline, bottom first, with the tracks of collapsed groups folded.
    pub fn timeline_rows(&self) -> Vec<Row> {
        rows(self.history.layers(), self.project())
    }

    /// Starts dragging `block` by `zone` with the press at `press`, and selects it.
    pub fn begin_layer_drag(&mut self, block: &LayerBlock, zone: LayerZone, press: Time) {
        if !self.is_layer_selected(block.id) {
            self.select_layer(Some(block.id));
        }
        self.layer_drag = Some(LayerDrag::new(block, zone, press));
    }

    /// What the layer drag does with the pointer at `pointer` over row `row`.
    pub fn layer_drag_command(&self, pointer: Time, row: Option<usize>, free: bool) -> Option<LayerCommand> {
        let drag = self.layer_drag?;
        let layers = self.history.layers();
        let points = layer_snap_points(layers, self.project(), drag.id, self.playhead);
        layer_drag_command(layers, self.project(), &drag, pointer, row, &points, snap_tolerance(self.view.pixels_per_second()), free)
    }

    /// Ends the layer drag with the pointer at `pointer` over row `row`: one undo step.
    pub fn finish_layer_drag(&mut self, pointer: Time, row: Option<usize>, free: bool) {
        let command = self.layer_drag_command(pointer, row, free);
        self.layer_drag = None;
        if let Some(command) = command {
            self.run_layer_command(command);
        }
    }

    /// Runs a time command of a block, as one undo step.
    pub fn run_layer_command(&mut self, command: LayerCommand) -> bool {
        self.run_layers(|layers| apply_layer_command(layers, command))
    }

    /// Splits the selected layer at the playhead, selecting the right part. False when no layer is
    /// selected, so the clip command can run instead.
    pub(super) fn split_selected_layer(&mut self) -> bool {
        let [id] = self.layer_selection[..] else { return false };
        let place = layer_edit::layer_place(self.history.layers(), id);
        let at = self.playhead.saturating_sub(crate::timeline::layers::parent_start(self.history.layers(), place.and_then(|place| place.parent)));
        let mut right = None;
        if self.run_layers(|layers| {
            let (next, id) = layer_edit::split_layer(layers, id, at)?;
            right = Some(id);
            Ok(next)
        }) {
            self.select_layer(right);
        }
        true
    }

    /// Deletes the selected layers. False when no layer is selected.
    pub(super) fn delete_selected_layers(&mut self) -> bool {
        let ids = self.layer_selection.clone();
        if ids.is_empty() {
            return false;
        }
        // A layer selected with its group went with the group already.
        let gone_with_group = |project: &engine::layer::LayerProject, id: LayerId| layer_edit::find_layer(project, id).is_none();
        if self.run_layers(|layers| ids.iter().try_fold(layers.clone(), |project, id| if gone_with_group(&project, *id) && !gone_with_group(layers, *id) { Ok(project) } else { layer_edit::remove_layer(&project, *id) })) {
            self.layer_selection.clear();
        }
        true
    }
}

/// Takes clip `index` out of layer `id` (of several clips) into a layer of its own on track
/// `target` of `parent` at `start` (a time of that parent): the new layer takes the frame and the
/// still motion of the old one (its keyframes, path, follow and lock stay behind) and the clip
/// keeps its content. Returns the project and the new layer.
pub(crate) fn clip_to_own_layer(layers: &LayerProject, id: LayerId, index: usize, parent: Option<LayerId>, target: usize, start: Time) -> Result<(LayerProject, LayerId), layer_edit::EditError> {
    let old = layer_edit::find_layer(layers, id).ok_or(layer_edit::EditError::LayerNotFound { id })?;
    let held = old.clips.get(index).ok_or(layer_edit::EditError::ClipNotFound { key: layer_edit::ClipKey { layer: id, clip: index } })?.clone();
    let mut clip = held.clip.clone();
    clip.start = start;
    let mut motion = old.motion.clone();
    motion.keyframes.clear();
    (motion.path, motion.follow, motion.lock) = (None, None, None);
    let (kind, frame) = (old.kind, old.frame.clone());
    let next = layer_edit::remove_clip(layers, layer_edit::ClipKey { layer: id, clip: index })?;
    let (next, new_id) = layer_edit::add_clip_layer(&next, kind, parent, target, clip, None)?;
    let next = layer_edit::set_layer_frame(&next, new_id, frame)?;
    let next = layer_edit::set_layer_motion(&next, new_id, motion)?;
    let next = layer_edit::set_clip_content(&next, layer_edit::ClipKey { layer: new_id, clip: 0 }, held.content)?;
    Ok((next, new_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::layers::LayerCommand;
    use engine::layer::{LayerKind, LayerProject, Track};
    use engine::layer_edit::Edge;
    use engine::{Output, Project, SUPPORTED_VERSION};

    const SECOND: i64 = 90_000;

    fn seconds(s: i64) -> Time {
        Time::from_ticks(s * SECOND)
    }

    fn clip(source: &str, start: i64, duration: i64) -> engine::Clip {
        crate::editor::new_clip(source, seconds(start), seconds(duration))
    }

    /// Video `a` (0-10 s) on track 0 and `b` (2-6 s) on track 1, in an editor.
    fn state_with_two_layers() -> (EditorState, LayerId, LayerId) {
        let empty = LayerProject { version: SUPPORTED_VERSION, output: Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![Track::default(), Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
        let (p, a) = layer_edit::add_clip_layer(&empty, LayerKind::Video, None, 0, clip("a.mp4", 0, 10), None).unwrap();
        let (p, b) = layer_edit::add_clip_layer(&p, LayerKind::Video, None, 1, clip("b.mp4", 2, 4), None).unwrap();
        (EditorState::new(p.view()), a, b)
    }

    /// What the picture is made of, as the flat view shows it: every clip with where it sits and
    /// how it is placed, in project time, sorted by source.
    fn picture(project: &Project) -> Vec<String> {
        let mut clips: Vec<String> = project.tracks.iter().flat_map(|track| &track.clips).map(|clip| format!("{} {:?} {:?} {:?} {:?}", clip.source, clip.start, clip.duration, clip.placement, clip.motion)).collect();
        clips.sort();
        clips
    }

    fn picture_order(project: &Project) -> Vec<String> {
        project.tracks.iter().flat_map(|track| &track.clips).map(|clip| clip.source.clone()).collect()
    }

    #[test]
    fn grouping_and_ungrouping_the_selection_keep_the_picture_and_are_one_undo_step_each() {
        let (mut state, a, b) = state_with_two_layers();
        let before = picture(state.project());
        let order = picture_order(state.project());
        state.select_layer(Some(a));
        state.toggle_layer_in_selection(b);
        state.group_selected();
        let group = state.selected_layers()[0];
        assert!(layer_edit::find_layer(state.layers(), group).is_some_and(|layer| layer.is_group()), "the new group is selected");
        assert_eq!(layer_edit::layer_place(state.layers(), a).unwrap().parent, Some(group));
        assert_eq!(picture(state.project()), before, "grouping keeps the picture");
        assert_eq!(picture_order(state.project()), order, "and the stacking order");
        state.ungroup_selected();
        assert!(layer_edit::find_layer(state.layers(), group).is_none());
        let mut selected = state.selected_layers().to_vec();
        selected.sort();
        assert_eq!(selected, { let mut ids = vec![a, b]; ids.sort(); ids }, "what the group held is selected");
        assert_eq!(picture(state.project()), before, "ungrouping keeps the picture");
        state.undo();
        assert!(layer_edit::find_layer(state.layers(), group).is_some(), "one undo brings the group back");
        state.undo();
        assert_eq!(layer_edit::layer_place(state.layers(), a).unwrap().parent, None, "a second undo takes it away");
    }

    #[test]
    fn grouping_the_layers_of_the_selected_clips_works_without_a_layer_selection() {
        let (mut state, a, _) = state_with_two_layers();
        let key = state.project().tracks.iter().enumerate().find_map(|(track, flat)| flat.clips.iter().position(|clip| clip.source == "a.mp4").map(|clip| engine::ClipKey { track, clip })).unwrap();
        state.select(Some(key));
        state.group_selected();
        assert!(layer_edit::layer_place(state.layers(), a).unwrap().parent.is_some());
    }

    /// Deleting a group selected with one of its layers deletes both, not "no such layer".
    #[test]
    fn deleting_a_group_selected_with_its_layer_deletes_both() {
        let (mut state, a, b) = state_with_two_layers();
        state.select_layer(Some(b));
        state.group_selected();
        let group = state.selected_layers()[0];
        state.select_layer(Some(group));
        state.toggle_layer_in_selection(b);
        assert!(state.delete_selected_layers());
        assert!(layer_edit::find_layer(state.layers(), group).is_none() && layer_edit::find_layer(state.layers(), b).is_none(), "{:?}", state.status());
        assert!(layer_edit::find_layer(state.layers(), a).is_some());
    }

    #[test]
    fn nothing_selected_asks_for_a_selection() {
        let (mut state, _, _) = state_with_two_layers();
        state.group_selected();
        assert_eq!(state.status(), &Status::Info(Message::SelectLayersToGroup));
        state.ungroup_selected();
        assert_eq!(state.status(), &Status::Info(Message::SelectGroupToUngroup));
        assert!(!state.can_undo());
    }

    #[test]
    fn folding_a_group_is_saved_in_the_project_folds_its_rows_and_is_no_undo_step() {
        let (mut state, _, b) = state_with_two_layers();
        state.select_layer(Some(b));
        state.group_selected();
        let group = state.selected_layers()[0];
        let steps_before = state.can_undo();
        let revision = state.revision();
        state.set_group_collapsed(group, true);
        assert!(state.revision() > revision, "a fold is a change to save");
        assert!(state.timeline_rows().iter().any(|row| row.folded));
        let saved = state.project().to_json().unwrap();
        let read = LayerProject::from_json(&saved).unwrap();
        assert!(layer_edit::find_layer(&read, group).unwrap().collapsed, "the file keeps the fold");
        assert_eq!(state.can_undo(), steps_before);
        state.undo();
        state.redo();
        assert!(layer_edit::find_layer(state.layers(), group).unwrap().collapsed, "undo and redo keep the fold");
        state.set_group_collapsed(group, false);
        assert!(!state.timeline_rows().iter().any(|row| row.folded));
    }

    #[test]
    fn a_top_level_adjustment_layer_is_flagged_until_its_group_button_groups_it() {
        let (mut state, _, _) = state_with_two_layers();
        let adjustment = engine::edit::adjustment_clip(Time::ZERO, seconds(2));
        assert!(state.run_layers(|p| layer_edit::add_clip_layer(p, LayerKind::Sticker, None, 1, adjustment, None).map(|(p, _)| p)));
        let flagged: Vec<LayerId> = state.layer_blocks().iter().filter(|block| block.no_effect).map(|block| block.id).collect();
        assert_eq!(flagged.len(), 1);
        state.group_layers(&flagged);
        assert!(state.layer_blocks().iter().all(|block| !block.no_effect));
    }

    #[test]
    fn the_time_commands_of_a_block_run_on_the_layer_as_one_undo_step_each() {
        let (mut state, a, b) = state_with_two_layers();
        // Move a block later on its own track.
        assert!(state.run_layer_command(LayerCommand::Move { id: b, parent: None, track: 1, start: seconds(12) }));
        assert_eq!(layer_edit::find_layer(state.layers(), b).unwrap().start, seconds(12));
        // Drag the end edge of `a` in to 7 s: the one clip trims with it.
        let block = state.layer_blocks().into_iter().find(|block| block.id == a).unwrap();
        state.begin_layer_drag(&block, crate::timeline::layers::LayerZone::End, seconds(10));
        assert!(state.is_holding());
        state.finish_layer_drag(seconds(7), Some(block.row), true);
        assert!(state.layer_drag.is_none());
        let layer = layer_edit::find_layer(state.layers(), a).unwrap();
        assert_eq!((layer.duration, layer.clips[0].clip.duration), (seconds(7), seconds(7)));
        // Split the selected layer at the playhead with S, as the clip command does.
        state.select_layer(Some(a));
        state.set_playhead(seconds(3));
        state.split_selected();
        let right = state.selected_layers()[0];
        assert_ne!(right, a, "the right part is selected");
        assert_eq!(layer_edit::find_layer(state.layers(), right).unwrap().start, seconds(3));
        // Delete it.
        state.delete_selected();
        assert!(layer_edit::find_layer(state.layers(), right).is_none());
        assert!(state.selected_layers().is_empty());
        for _ in 0..4 {
            state.undo();
        }
        let layer = layer_edit::find_layer(state.layers(), a).unwrap();
        assert_eq!((layer.duration, layer_edit::find_layer(state.layers(), b).unwrap().start), (seconds(10), seconds(2)), "four steps undo all four commands");
        assert!(!state.can_undo());
    }

    #[test]
    fn media_dropped_on_a_block_body_joins_that_layer_and_on_empty_space_makes_one() {
        let (mut state, a, b) = state_with_two_layers();
        let item = |name: &str| crate::media::MediaItem { source: name.to_owned(), name: name.to_owned(), kind: crate::media::MediaKind::Video, duration: Some(seconds(3)), estimated: false };
        let row = state.layer_blocks().into_iter().find(|block| block.id == b).unwrap().row;
        let layers_before = state.layer_blocks().len();
        let key = state.drop_media(&item("c.mp4"), Some(row), seconds(3)).unwrap();
        let layer = layer_edit::find_layer(state.layers(), b).unwrap();
        assert_eq!(layer.clips.len(), 2, "the clip joins the layer under the drop");
        assert_eq!((layer.start, layer.duration), (seconds(2), seconds(7)), "the layer grows to take it, after its own clip");
        assert_eq!(state.layer_blocks().len(), layers_before);
        assert_eq!(state.project().tracks[key.track].clips[key.clip].source, "c.mp4");
        assert_eq!(state.selection(), Some(key));
        state.undo();
        assert_eq!(layer_edit::find_layer(state.layers(), b).unwrap().clips.len(), 1, "one undo step");
        // Empty space of the same row: a layer of its own.
        state.drop_media(&item("d.mp4"), Some(row), seconds(30)).unwrap();
        assert_eq!(state.layer_blocks().len(), layers_before + 1);
        assert_eq!(layer_edit::find_layer(state.layers(), a).unwrap().clips.len(), 1);
    }

    #[test]
    fn a_clip_dragged_out_of_a_layer_of_several_clips_gets_a_layer_of_its_own() {
        let (mut state, a, b) = state_with_two_layers();
        // `a` holds two clips: 0-10 s and 12-14 s.
        assert!(state.run_layers(|p| layer_edit::add_clip(p, a, clip("c.mp4", 12, 2))));
        let row_a = state.layer_blocks().into_iter().find(|block| block.id == a).unwrap().row;
        let row_b = state.layer_blocks().into_iter().find(|block| block.id == b).unwrap().row;
        let key = state.project().tracks[row_a].clips.iter().position(|clip| clip.source == "c.mp4").map(|clip| engine::ClipKey { track: row_a, clip }).unwrap();
        state.finish_drag(crate::timeline::drag::EditCommand::Move { key, track: row_b, desired_start: seconds(20) });
        assert!(!matches!(state.status(), Status::Refused(_)), "{:?}", state.status());
        assert_eq!(layer_edit::find_layer(state.layers(), a).unwrap().clips.len(), 1, "the clip left its layer");
        let moved = state.layer_blocks().into_iter().find(|block| block.row == row_b && block.id != b).expect("a layer of its own on the other row");
        assert_eq!((moved.start, moved.clips), (seconds(20), 1));
        let selected = state.selection().unwrap();
        assert_eq!(state.project().tracks[selected.track].clips[selected.clip].source, "c.mp4");
        state.undo();
        assert_eq!(layer_edit::find_layer(state.layers(), a).unwrap().clips.len(), 2, "one undo step");
    }

    #[test]
    fn a_trim_on_a_locked_track_is_refused_with_a_reason() {
        let (mut state, a, _) = state_with_two_layers();
        let row = state.layer_blocks().into_iter().find(|block| block.id == a).unwrap().row;
        state.toggle_track_locked(row);
        assert!(!state.run_layer_command(LayerCommand::Trim { id: a, edge: Edge::End, at: seconds(5) }));
        assert!(matches!(state.status(), Status::Refused(_)));
    }
}
