//! Video stabilization of a clip: its settings, how they are checked and kept, and the warp the
//! renderer draws the picture with.

mod common;

use common::*;
use engine::{apply_track_run, remove_motion_track, set_lock, set_stabilize, ClipKey, ClipStabilize, EditError, MotionTrack, Project, TrackLink, TrackLock, TrackRun, TrackSample, ValidationError, MAX_STABILIZE_ZOOM};

const SECOND: i64 = 90_000;
const FRAME: i64 = 3_000;
const ASPECT: f64 = 16.0 / 9.0;
const KEY: ClipKey = ClipKey { track: 0, clip: 0 };

fn sample(frame: i64, cx: f64, cy: f64, scale: f64, angle: f64) -> TrackSample {
    TrackSample { source_time: t(frame * FRAME), cx, cy, w: scale, h: scale, angle, confidence: 1.0, manual: frame == 0, quad: None }
}

/// A shaky camera: two seconds of `a.mp4`, the picture jumping back and forth.
fn shaky(frames: i64) -> Vec<TrackSample> {
    (0..frames).map(|k| {
        let shake = if k % 2 == 0 { 0.0 } else { 0.02 };
        sample(k, 0.5 + shake, 0.5 - shake / 2.0, 1.0, if k % 2 == 0 { 0.0 } else { 0.5 })
    }).collect()
}

fn camera(samples: Vec<TrackSample>) -> MotionTrack {
    MotionTrack { id: 3, media_path: "a.mp4".into(), aspect: ASPECT, samples }
}

fn rig(samples: Vec<TrackSample>) -> Project {
    let mut p = project(FRAME, vec![track(vec![clip("a.mp4", 0, 0, 2 * SECOND)], Vec::new())]);
    p.motion_tracks.push(camera(samples));
    p
}

fn invalid(result: Result<Project, EditError>) -> String {
    match result {
        Err(EditError::Invalid(errors)) => errors.iter().find_map(|e| if let ValidationError::InvalidStabilize { problem, .. } = e { Some(problem.clone()) } else { None }).unwrap_or_else(|| panic!("{errors:?}")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn stabilizing_works_out_the_zoom_that_hides_the_edges() {
    let p = rig(shaky(60));
    let set = set_stabilize(&p, KEY, Some(ClipStabilize::new(3))).unwrap();
    let stabilize = set.tracks[0].clips[0].stabilize.unwrap();
    assert!(stabilize.auto_zoom);
    assert!(stabilize.zoom > 1.01 && stabilize.zoom < MAX_STABILIZE_ZOOM, "{stabilize:?}");
    // A zoom by hand stays as it is.
    let by_hand = set_stabilize(&p, KEY, Some(ClipStabilize { zoom: 1.5, auto_zoom: false, ..ClipStabilize::new(3) })).unwrap();
    assert_eq!(by_hand.tracks[0].clips[0].stabilize.unwrap().zoom, 1.5);
    // Off again.
    assert_eq!(set_stabilize(&set, KEY, None).unwrap().tracks[0].clips[0].stabilize, None);
}

#[test]
fn stabilizing_is_refused_with_the_reason() {
    let p = rig(shaky(10));
    assert!(invalid(set_stabilize(&p, KEY, Some(ClipStabilize::new(9)))).contains("no motion track 9"));
    assert!(invalid(set_stabilize(&p, KEY, Some(ClipStabilize { smooth: 9.0, ..ClipStabilize::new(3) }))).contains("smooth"));
    assert!(invalid(set_stabilize(&p, KEY, Some(ClipStabilize { zoom: 0.5, auto_zoom: false, ..ClipStabilize::new(3) }))).contains("zoom"));
    let mut other = p.clone();
    other.motion_tracks[0].media_path = "b.mp4".into();
    assert!(invalid(set_stabilize(&other, KEY, Some(ClipStabilize::new(3)))).contains("not of the clip's source"));
    let mut image = p.clone();
    image.tracks[0].clips[0].source = "a.png".into();
    image.motion_tracks[0].media_path = "a.png".into();
    assert!(invalid(set_stabilize(&image, KEY, Some(ClipStabilize::new(3)))).contains("only a video clip"));
    // A clip locked to a track cannot stabilize as well, nor the other way round.
    let lock = TrackLock { link: TrackLink { track_id: 3, anchor_source_time: t(0), follow_scale: false, follow_rotation: false, smooth: 0.0 }, zoom: 1.0, perspective: false };
    let locked = set_lock(&p, KEY, Some(lock)).unwrap();
    assert!(invalid(set_stabilize(&locked, KEY, Some(ClipStabilize::new(3)))).contains("both stabilize"));
    let stable = set_stabilize(&p, KEY, Some(ClipStabilize::new(3))).unwrap();
    assert!(set_lock(&stable, KEY, Some(lock)).is_err());
}

#[test]
fn removing_the_camera_track_ends_the_stabilization() {
    let p = set_stabilize(&rig(shaky(10)), KEY, Some(ClipStabilize::new(3))).unwrap();
    let gone = remove_motion_track(&p, 3).unwrap();
    assert_eq!(gone.tracks[0].clips[0].stabilize, None);
}

#[test]
fn a_finished_analysis_updates_the_automatic_zoom() {
    // Stabilized before the analysis: only the start sample, so no zoom is needed yet.
    let p = set_stabilize(&rig(shaky(1)), KEY, Some(ClipStabilize::new(3))).unwrap();
    assert!(p.tracks[0].clips[0].stabilize.unwrap().zoom < 1.001);
    let start = p.motion_tracks[0].samples[0];
    let run = TrackRun { track_id: 3, media_path: "a.mp4".into(), start, forward: true, samples: shaky(60)[1..].to_vec(), lost: false };
    let analysed = apply_track_run(&p, &run).unwrap();
    assert!(analysed.tracks[0].clips[0].stabilize.unwrap().zoom > 1.01);
}

#[test]
fn a_tripod_holds_the_first_frame_of_the_clip() {
    let mut p = set_stabilize(&rig(shaky(60)), KEY, Some(ClipStabilize { tripod: true, ..ClipStabilize::new(3) })).unwrap();
    // No zoom here, to read the correction alone.
    p.tracks[0].clips[0].stabilize.as_mut().unwrap().zoom = 1.0;
    let clip = &p.tracks[0].clips[0];
    let track = &p.motion_tracks[0];
    for frame in [1, 2, 7] {
        let at = t(frame * FRAME);
        let warp = p.stabilize_warp(clip, at).unwrap();
        let now = track.point_at(at, 0.0).unwrap();
        // The middle of the reference picture shows at the track's middle now; the warp takes it
        // back to where it stood at frame 0, the middle of the picture.
        let back = warp.apply([now.cx, now.cy]);
        assert!((back[0] - 0.5).abs() < 1e-9 && (back[1] - 0.5).abs() < 1e-9, "frame {frame}: {back:?}");
    }
    // A clip of another file is not moved by the track.
    let mut other = clip.clone();
    other.source = "b.mp4".into();
    assert_eq!(p.stabilize_warp(&other, t(FRAME)), None);
}
