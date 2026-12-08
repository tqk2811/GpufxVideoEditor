//! Speed ramps and freeze frames: the clip mapping, the edits and their undo.

mod common;

use common::*;
use engine::render::ClipKey;
use engine::schedule::LayerContent;
use engine::{
    audio_segments, freeze_frame, layers_at_frame, set_speed, set_speed_ramp, split_clip, validate, AcceptAll, EditError, EditHistory, Output, Project, RampPoint, RampPreset, SpeedRamp, Track, TrackKind, ValidationError, Ease,
    SUPPORTED_VERSION,
};

const FRAME: i64 = 3000;
const SECOND: i64 = 90_000;

fn project_of(clips: Vec<engine::Clip>) -> Project {
    Project {
        version: SUPPORTED_VERSION,
        output: Output { width: 16, height: 16, frame_rate: engine::FrameRate::from_frame_duration(t(FRAME)).unwrap(), audio: None },
        tracks: vec![Track { kind: TrackKind::Video, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: None }],
        markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(),
    }
}

fn key(clip: usize) -> ClipKey {
    ClipKey { track: 0, clip }
}

fn source_times(project: &Project) -> Vec<i64> {
    (0..engine::frame_count(project))
        .map(|frame| match layers_at_frame(project, frame).first().map(|layer| &layer.content) {
            Some(LayerContent::Clip(sample)) => sample.source_time.ticks(),
            _ => -1,
        })
        .collect()
}

#[test]
fn a_ramp_keeps_the_source_range_and_sets_the_length_by_the_mean_speed() {
    let project = project_of(vec![clip("a", 0, 0, 4 * SECOND)]);
    let ramp = RampPreset::RampUp.ramp();
    let mean = ramp.mean_speed();
    let next = set_speed_ramp(&project, key(0), Some(ramp)).unwrap();
    let clip = &next.tracks[0].clips[0];
    assert_eq!(clip.duration.ticks(), (4.0 * SECOND as f64 / mean).round() as i64);
    assert!((clip.source_span().ticks() - 4 * SECOND).abs() <= 2, "{}", clip.source_span().ticks());
    assert!(clip.has_speed());
    // Taking it away goes back to the fixed speed, with the same source range.
    let back = set_speed_ramp(&next, key(0), None).unwrap();
    assert!((back.tracks[0].clips[0].duration.ticks() - 4 * SECOND).abs() <= 2, "the floor of the curve may lose a tick");
    assert_eq!(back.tracks[0].clips[0].ramp, None);
}

#[test]
fn ramped_frames_follow_the_integral_and_never_go_back() {
    let mut project = project_of(vec![clip("a", 0, 900, 4 * SECOND)]);
    project = set_speed_ramp(&project, key(0), Some(RampPreset::SlowMiddle.ramp())).unwrap();
    let clip = project.tracks[0].clips[0].clone();
    let times = source_times(&project);
    assert!(times.windows(2).all(|pair| pair[0] < pair[1]), "monotonic: {times:?}");
    let ramp = clip.ramp.as_ref().unwrap();
    for (frame, &time) in times.iter().enumerate() {
        let offset = frame as i64 * FRAME;
        assert_eq!(time, 900 + ramp.source_offset(offset, clip.duration.ticks()));
        // The inverse maps the source time back onto the frame.
        assert!(clip.timeline_time_of(engine::Time::from_ticks(time)).ticks() >= offset);
    }
    // The middle frames step less than the edge frames.
    let step = |frame: usize| times[frame + 1] - times[frame];
    assert!(step(times.len() / 2) < step(1));
}

#[test]
fn a_ramp_is_saved_and_checked() {
    let mut project = project_of(vec![clip("a", 0, 0, 4 * SECOND)]);
    project = set_speed_ramp(&project, key(0), Some(RampPreset::FastMiddle.ramp())).unwrap();
    let text = serde_json::to_string(&project).unwrap();
    assert!(text.contains("\"ramp\""));
    assert_eq!(Project::from_json(&text).unwrap(), project);
    let bad = SpeedRamp::new(vec![RampPoint { at: 0.0, speed: 1.0, ease: Ease::Linear }, RampPoint { at: 0.5, speed: 20.0, ease: Ease::Linear }]);
    assert!(set_speed_ramp(&project, key(0), Some(bad.clone())).is_err());
    let mut broken = project.clone();
    broken.tracks[0].clips[0].ramp = Some(bad);
    assert!(validate(&broken, &AcceptAll).iter().any(|e| matches!(e, ValidationError::InvalidRamp { .. })));
}

#[test]
fn a_ramped_clip_is_silent_and_cannot_be_split() {
    let mut project = project_of(vec![clip("a", 0, 0, 4 * SECOND)]);
    project.output.audio = Some(engine::AudioOutput { sample_rate: 48_000, channels: 2, bitrate: 128_000 });
    assert_eq!(audio_segments(&project, 0, 48_000).len(), 1);
    project = set_speed_ramp(&project, key(0), Some(RampPreset::RampDown.ramp())).unwrap();
    assert!(audio_segments(&project, 0, 48_000).is_empty());
    assert!(matches!(split_clip(&project, key(0), t(SECOND)), Err(EditError::RampedClip { .. })));
    // A fixed speed replaces the curve.
    let fixed = set_speed(&project, key(0), 2.0).unwrap();
    assert_eq!(fixed.tracks[0].clips[0].ramp, None);
    assert!((fixed.tracks[0].clips[0].source_span().ticks() - 4 * SECOND).abs() < 200);
}

#[test]
fn a_freeze_frame_splits_holds_the_frame_and_ripples() {
    let project = project_of(vec![clip("a", 0, 900, 4 * SECOND), clip("b", 5 * SECOND, 0, SECOND)]);
    let at = t(SECOND);
    let next = freeze_frame(&project, key(0), at, t(2 * SECOND)).unwrap();
    let clips = &next.tracks[0].clips;
    assert_eq!(clips.len(), 4);
    assert_eq!((clips[0].start, clips[0].duration), (t(0), t(SECOND)));
    let still = &clips[1];
    assert!(still.freeze);
    assert_eq!((still.start, still.duration, still.source_in), (t(SECOND), t(2 * SECOND), t(900 + SECOND)));
    assert_eq!(still.source_time_at(t(0)), still.source_time_at(t(SECOND)));
    assert_eq!((clips[2].start, clips[2].source_in, clips[2].duration), (t(3 * SECOND), t(900 + SECOND), t(3 * SECOND)));
    assert_eq!(clips[3].start, t(7 * SECOND), "the next clip moves too");
    // Every frame of the freeze shows the source frame at the cut.
    let times = source_times(&next);
    let frames = (SECOND / FRAME) as usize;
    assert!(times[frames..3 * frames].iter().all(|&time| time == 900 + SECOND));
    assert_eq!(times[3 * frames], 900 + SECOND, "the clip goes on from the frozen frame");
    assert!(validate(&next, &AcceptAll).is_empty());
    // The freeze frame is silent and cannot be frozen, sped or ramped again.
    assert!(matches!(freeze_frame(&next, key(1), t(2 * SECOND), t(SECOND)), Err(EditError::FreezeOfStill { .. })));
    assert!(set_speed(&next, key(1), 2.0).is_err());
    assert!(set_speed_ramp(&next, key(1), Some(RampPreset::RampUp.ramp())).is_err());
    assert!(matches!(freeze_frame(&project, key(0), at, t(0)), Err(EditError::FreezeLength { .. })));
}

#[test]
fn a_freeze_frame_at_the_clip_start_inserts_before_it() {
    let project = project_of(vec![clip("a", SECOND, 900, 2 * SECOND)]);
    let next = freeze_frame(&project, key(0), t(SECOND), t(SECOND)).unwrap();
    let clips = &next.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    assert!(clips[0].freeze && clips[0].source_in == t(900) && clips[0].start == t(SECOND));
    assert_eq!(clips[1].start, t(2 * SECOND));
}

#[test]
fn a_freeze_frame_is_one_undo_step() {
    let project = project_of(vec![clip("a", 0, 0, 4 * SECOND)]);
    let mut history = EditHistory::new(project.clone(), 10);
    history.apply(|p| freeze_frame(p, key(0), t(SECOND), engine::FREEZE_FRAME_LENGTH)).unwrap();
    assert_eq!(history.current().tracks[0].clips.len(), 3);
    history.undo();
    assert_eq!(history.current(), &project);
}

#[test]
fn a_freeze_frame_of_a_reversed_clip_holds_the_frame_shown() {
    let mut whole = clip("a", 0, 0, 4 * SECOND);
    whole.reverse = true;
    let shown = whole.source_time_at(t(SECOND));
    let next = freeze_frame(&project_of(vec![whole]), key(0), t(SECOND), t(SECOND)).unwrap();
    let still = &next.tracks[0].clips[1];
    assert_eq!(still.source_time_at(t(0)), shown);
    assert!(!still.reverse);
}
