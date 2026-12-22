//! What the editor does for the video stabilization of a clip (see
//! `docs/plans/plan-stabilization-vi.md`): the camera motion of the clip's file is a motion track,
//! made once per file and kept in the project; the analysis is a run of the camera tracker on it,
//! started through the window like any tracker run; the settings are the clip's own.

use crate::editor::EditorState;
use crate::track_edit::TrackRunAsk;
use crate::tracking::{Direction, TrackMode};
use engine::layer::LayerProject;
use engine::layer_edit::EditError as LayerError;
use engine::{ClipKey, ClipStabilize, MotionTrack, MotionTrackKind, Time, TrackSample};

/// The start sample of a camera track: the whole picture, upright, at the start of the file.
pub fn camera_start() -> TrackSample {
    TrackSample { source_time: Time::ZERO, cx: 0.5, cy: 0.5, w: 1.0, h: 1.0, angle: 0.0, confidence: 1.0, manual: true, quad: None }
}

impl EditorState {
    /// The camera track of the file of clip `key`: the one its stabilization names, else one that
    /// another clip of the same file stabilizes on, else a camera track of the file (one left after
    /// the stabilization was turned off).
    pub fn camera_track_for(&self, key: ClipKey) -> Option<u32> {
        let project = self.project();
        let clip = project.tracks.get(key.track)?.clips.get(key.clip)?;
        let usable = |id: u32| project.motion_track(id).is_some_and(|track| track.media_path == clip.source && track.kind == MotionTrackKind::Camera);
        if let Some(stabilize) = clip.stabilize.filter(|stabilize| usable(stabilize.track_id)) {
            return Some(stabilize.track_id);
        }
        let lent = project.tracks.iter().flat_map(|track| &track.clips).filter(|other| other.source == clip.source).find_map(|other| other.stabilize.map(|s| s.track_id).filter(|id| usable(*id)));
        lent.or_else(|| project.motion_tracks.iter().find(|track| track.media_path == clip.source && track.kind == MotionTrackKind::Camera).map(|track| track.id))
    }

    /// The camera track of the file of clip `key` ([`Self::camera_track_for`]), and, when the file
    /// has none, the new one (with its [`camera_start`]) to add under that id. `None` without the
    /// clip.
    pub fn camera_track_or_new(&self, key: ClipKey) -> Option<(u32, Option<MotionTrack>)> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        Some(match self.camera_track_for(key) {
            Some(id) => (id, None),
            None => {
                let id = self.project().next_motion_track_id();
                (id, Some(MotionTrack { kind: MotionTrackKind::Camera, id, media_path: clip.source.clone(), aspect: self.clip_aspect(clip), samples: vec![camera_start()] }))
            }
        })
    }

    /// The command, one undo step, that adds the camera track `new` when there is one and runs
    /// `change`, a flat edit of clip `key` (its stabilization), so a refused change leaves no track
    /// behind. `None` without the clip.
    pub fn stabilize_command<F>(&self, key: ClipKey, new: Option<MotionTrack>, change: F) -> Option<impl FnOnce(&LayerProject) -> Result<LayerProject, LayerError>>
    where
        F: FnOnce(&engine::Project, ClipKey) -> Result<engine::Project, engine::EditError>,
    {
        let command = self.clip_command(key, change)?;
        Some(move |layers: &LayerProject| match new {
            Some(track) => command(&engine::layer_edit::change_extras_flat(layers, |project| engine::set_motion_track(project, track))?),
            None => command(layers),
        })
    }

    /// Whether the camera track `id` holds more than its start sample, so the analysis ran.
    pub fn camera_analysed(&self, id: u32) -> bool {
        self.project().motion_track(id).is_some_and(|track| track.samples.len() > 1)
    }

    /// Turns the stabilization of clip `key` on with the default settings, on the camera track of
    /// its file; starts the analysis when the file has none yet. One undo step each.
    pub fn enable_stabilize(&mut self, key: ClipKey) {
        match self.camera_track_for(key) {
            Some(id) => {
                self.run_clip(key, |project, key| engine::set_stabilize(project, key, Some(ClipStabilize::new(id))));
            }
            None => self.analyze_stabilize(key),
        }
    }

    /// Analyses the camera motion of the file of clip `key` (again, when it was): makes the camera
    /// track when there is none and turns the stabilization on, one undo step, and asks the window
    /// for the run, from the start of the file to its end. A refusal goes to the status line.
    pub fn analyze_stabilize(&mut self, key: ClipKey) {
        let Some(clip) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).cloned() else { return };
        let Some((id, new)) = self.camera_track_or_new(key) else { return };
        if clip.stabilize.is_none_or(|stabilize| stabilize.track_id != id) {
            let settings = clip.stabilize.map_or(ClipStabilize::new(id), |stabilize| ClipStabilize { track_id: id, ..stabilize });
            if let Some(error) = self.locked_row(key) {
                self.refuse(&error);
                return;
            }
            let Some(command) = self.stabilize_command(key, new, move |project, key| engine::set_stabilize(project, key, Some(settings))) else { return };
            if !self.run_layers(command) {
                return;
            }
        }
        self.ui.track_run_request = Some(TrackRunAsk { track_id: id, from: Some(Time::ZERO), direction: Direction::Forward, limit: None, mode: Some(TrackMode::Camera) });
    }

    /// Sets or ends the stabilization of clip `key`: one undo step.
    pub fn set_stabilize(&mut self, key: ClipKey, stabilize: Option<ClipStabilize>) {
        self.run_clip(key, |project, key| engine::set_stabilize(project, key, stabilize));
    }

    /// Moves a slider of the stabilization of clip `key`, merged like the other sliders.
    pub fn live_stabilize(&mut self, key: ClipKey, stabilize: ClipStabilize) {
        self.live_clip(key, |project, key| engine::set_stabilize(project, key, Some(stabilize)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::TrackKind;

    fn state_with_video() -> EditorState {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, std::path::Path::new("a.mp4"));
        state
    }

    #[test]
    fn analysing_makes_one_camera_track_per_file_and_asks_for_a_camera_run() {
        let mut state = state_with_video();
        let key = ClipKey { track: 0, clip: 0 };
        state.analyze_stabilize(key);
        let ask = state.ui.track_run_request.take().expect("a run is asked for");
        assert_eq!(ask.mode, Some(TrackMode::Camera));
        assert_eq!(ask.from, Some(Time::ZERO));
        let id = ask.track_id;
        assert_eq!(state.project().tracks[0].clips[0].stabilize.map(|s| s.track_id), Some(id));
        assert_eq!(state.project().motion_track(id).map(|track| track.samples.clone()), Some(vec![camera_start()]));
        assert_eq!(state.project().motion_track(id).map(|track| track.kind), Some(MotionTrackKind::Camera));
        assert!(!state.camera_analysed(id));
        // Again: the same track, no second one.
        state.analyze_stabilize(key);
        assert_eq!(state.ui.track_run_request.take().map(|ask| ask.track_id), Some(id));
        assert_eq!(state.project().motion_tracks.len(), 1);
        // Off, then on again: the file's camera track is found again, with no new analysis.
        state.set_stabilize(key, None);
        assert_eq!(state.project().tracks[0].clips[0].stabilize, None);
        state.enable_stabilize(key);
        assert!(state.ui.track_run_request.is_none());
        assert_eq!(state.project().tracks[0].clips[0].stabilize.map(|s| s.track_id), Some(id));
        assert_eq!(state.project().motion_tracks.len(), 1);
    }

    #[test]
    fn analysing_makes_the_track_and_turns_stabilization_on_in_one_undo_step() {
        let mut state = state_with_video();
        let key = ClipKey { track: 0, clip: 0 };
        state.analyze_stabilize(key);
        assert_eq!(state.project().motion_tracks.len(), 1);
        state.undo();
        assert!(state.project().motion_tracks.is_empty(), "one undo takes the track away with the setting");
        assert_eq!(state.project().tracks[0].clips[0].stabilize, None);
    }

    #[test]
    fn a_refused_stabilization_leaves_no_camera_track_behind() {
        let mut state = state_with_video();
        let key = ClipKey { track: 0, clip: 0 };
        // A setting the engine refuses: the track it would have needed is not added either.
        let (id, new) = state.camera_track_or_new(key).unwrap();
        let command = state.stabilize_command(key, new, move |project, key| engine::set_stabilize(project, key, Some(ClipStabilize { smooth: 99.0, ..ClipStabilize::new(id) }))).unwrap();
        assert!(state.apply_agent_layers(command).is_err());
        assert!(state.project().motion_tracks.is_empty());
    }

    #[test]
    fn an_object_track_of_the_file_is_not_taken_for_the_camera() {
        let mut state = state_with_video();
        let key = ClipKey { track: 0, clip: 0 };
        let object = MotionTrack { kind: MotionTrackKind::Object, id: 1, media_path: state.project().tracks[0].clips[0].source.clone(), aspect: 16.0 / 9.0, samples: vec![camera_start()] };
        assert!(state.run_extras(|project| engine::set_motion_track(project, object)));
        assert_eq!(state.camera_track_for(key), None);
    }
}
