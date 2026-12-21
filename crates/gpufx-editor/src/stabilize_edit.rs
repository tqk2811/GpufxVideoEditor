//! What the editor does for the video stabilization of a clip (see
//! `docs/plans/plan-stabilization-vi.md`): the camera motion of the clip's file is a motion track,
//! made once per file and kept in the project; the analysis is a run of the camera tracker on it,
//! started through the window like any tracker run; the settings are the clip's own.

use crate::editor::EditorState;
use crate::track_edit::TrackRunAsk;
use crate::tracking::{Direction, TrackMode};
use engine::{ClipKey, ClipStabilize, MotionTrack, Time, TrackSample};

/// The start sample of a camera track: the whole picture, upright, at the start of the file.
pub fn camera_start() -> TrackSample {
    TrackSample { source_time: Time::ZERO, cx: 0.5, cy: 0.5, w: 1.0, h: 1.0, angle: 0.0, confidence: 1.0, manual: true, quad: None }
}

impl EditorState {
    /// The camera track of the file of clip `key`: the one its stabilization names, else one that
    /// another clip of the same file stabilizes on, else a track of the file that starts with
    /// [`camera_start`] (one left after the stabilization was turned off).
    pub fn camera_track_for(&self, key: ClipKey) -> Option<u32> {
        let project = self.project();
        let clip = project.tracks.get(key.track)?.clips.get(key.clip)?;
        let usable = |id: u32| project.motion_track(id).is_some_and(|track| track.media_path == clip.source);
        if let Some(stabilize) = clip.stabilize.filter(|stabilize| usable(stabilize.track_id)) {
            return Some(stabilize.track_id);
        }
        let lent = project.tracks.iter().flat_map(|track| &track.clips).filter(|other| other.source == clip.source).find_map(|other| other.stabilize.map(|s| s.track_id).filter(|id| usable(*id)));
        lent.or_else(|| project.motion_tracks.iter().find(|track| track.media_path == clip.source && track.samples.first() == Some(&camera_start())).map(|track| track.id))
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
    /// track when there is none, turns the stabilization on and asks the window for the run, from
    /// the start of the file to its end. A refusal goes to the status line.
    pub fn analyze_stabilize(&mut self, key: ClipKey) {
        let Some(clip) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).cloned() else { return };
        let id = match self.camera_track_for(key) {
            Some(id) => id,
            None => {
                let id = self.project().next_motion_track_id();
                let track = MotionTrack { id, media_path: clip.source.clone(), aspect: self.clip_aspect(&clip), samples: vec![camera_start()] };
                if !self.run_extras(|project| engine::set_motion_track(project, track)) {
                    return;
                }
                id
            }
        };
        if clip.stabilize.is_none_or(|stabilize| stabilize.track_id != id) {
            let settings = clip.stabilize.map_or(ClipStabilize::new(id), |stabilize| ClipStabilize { track_id: id, ..stabilize });
            if !self.run_clip(key, |project, key| engine::set_stabilize(project, key, Some(settings))) {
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
}
