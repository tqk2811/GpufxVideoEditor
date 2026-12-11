mod common;

use common::*;
use engine::{audio_segments, empty_slots, layers_at_frame, validate, ClipKey, ClipSlot, LayerContent, SlotKind, ValidationError};

fn slot(index: u32, kind: SlotKind) -> ClipSlot {
    ClipSlot { index, kind, label_key: Some("opening".to_owned()), aspect: Some(16.0 / 9.0) }
}

/// A clip of slot `index` with no media.
fn empty(index: u32, kind: SlotKind, start: i64, duration: i64) -> engine::Clip {
    engine::Clip { slot: Some(slot(index, kind)), ..clip("", start, 0, duration) }
}

#[test]
fn a_slot_is_saved_and_read_back_and_left_out_when_absent() {
    let with_slot = empty(2, SlotKind::Media, 0, 90_000);
    let json = serde_json::to_value(&with_slot).unwrap();
    assert_eq!(json["slot"], serde_json::json!({"index": 2, "kind": "media", "label_key": "opening", "aspect": 16.0 / 9.0}));
    assert_eq!(serde_json::from_value::<engine::Clip>(json).unwrap(), with_slot);
    let plain = serde_json::to_value(clip("a.mp4", 0, 0, 90_000)).unwrap();
    assert!(plain.get("slot").is_none());
    for kind in ["video", "image", "media", "audio", "text"] {
        let text = format!(r#"{{"index":1,"kind":"{kind}"}}"#);
        assert!(serde_json::from_str::<ClipSlot>(&text).is_ok(), "{kind}");
    }
    assert!(serde_json::from_str::<ClipSlot>(r#"{"index":1,"kind":"video","extra":1}"#).is_err(), "strict");
    assert!(serde_json::from_str::<ClipSlot>(r#"{"index":1,"kind":"sticker"}"#).is_err(), "no such kind");
}

#[test]
fn an_empty_slot_draws_nothing_and_a_transition_beside_it_shows_the_other_clip() {
    let tracks = vec![track(vec![clip("a.mp4", 0, 0, 90_000), empty(1, SlotKind::Video, 90_000, 90_000)], vec![transition(0, 30_000)])];
    let project = project(3_000, tracks);
    // Inside the first clip, before the transition.
    let layers = layers_at_frame(&project, 5);
    assert!(matches!(layers.as_slice(), [layer] if matches!(layer.content, LayerContent::Clip(sample) if sample.clip == 0)));
    // In the transition: only the clip with media.
    let layers = layers_at_frame(&project, 30);
    assert!(matches!(layers.as_slice(), [layer] if matches!(layer.content, LayerContent::Clip(sample) if sample.clip == 0)), "{layers:?}");
    // On the slot alone: nothing.
    assert!(layers_at_frame(&project, 50).is_empty());
    assert_eq!(empty_slots(&project), vec![ClipKey { track: 0, clip: 1 }]);

    // Filled, the slot draws as any clip.
    let mut filled = project.clone();
    filled.tracks[0].clips[1].source = "b.mp4".to_owned();
    assert!(matches!(layers_at_frame(&filled, 30).as_slice(), [layer] if matches!(layer.content, LayerContent::Transition { .. })));
    assert!(matches!(layers_at_frame(&filled, 50).as_slice(), [layer] if matches!(layer.content, LayerContent::Clip(sample) if sample.clip == 1)));
    assert!(empty_slots(&filled).is_empty());
}

#[test]
fn an_empty_slot_plays_no_sound() {
    let mut project = project(3_000, vec![audio_track(vec![empty(3, SlotKind::Audio, 0, 90_000), clip("a.mp4", 90_000, 0, 90_000)])]);
    project.output.audio = Some(engine::AudioOutput { sample_rate: 48_000, channels: 2, bitrate: 128_000 });
    let segments = audio_segments(&project, 0, 96_000);
    assert_eq!(segments.len(), 1, "only the clip with media sounds");
    assert_eq!(segments[0].key, ClipKey { track: 0, clip: 1 });
}

#[test]
fn an_empty_slot_needs_no_file_but_a_slot_must_fit_its_track() {
    let resolver = SetResolver::default();
    let good = project(3_000, vec![track(vec![clip("a.mp4", 0, 0, 90_000), empty(1, SlotKind::Media, 90_000, 90_000)], Vec::new()), audio_track(vec![empty(2, SlotKind::Audio, 0, 90_000)])]);
    assert_eq!(validate(&good, &resolver), Vec::<ValidationError>::new());

    let slot_problems = |project: &engine::Project| validate(project, &resolver).into_iter().filter(|error| matches!(error, ValidationError::InvalidSlot { .. })).count();
    for (what, bad) in [
        ("index 0", empty(0, SlotKind::Video, 0, 90_000)),
        ("an empty label", engine::Clip { slot: Some(ClipSlot { label_key: Some(" ".to_owned()), ..slot(1, SlotKind::Video) }), ..clip("", 0, 0, 90_000) }),
        ("a bad aspect", engine::Clip { slot: Some(ClipSlot { aspect: Some(f64::NAN), ..slot(1, SlotKind::Video) }), ..clip("", 0, 0, 90_000) }),
        ("an audio slot on a video track", empty(1, SlotKind::Audio, 0, 90_000)),
        ("a text slot on a media clip", engine::Clip { slot: Some(slot(1, SlotKind::Text)), ..clip("a.mp4", 0, 0, 90_000) }),
    ] {
        let project = project(3_000, vec![track(vec![bad], Vec::new())]);
        assert_eq!(slot_problems(&project), 1, "{what}: {:?}", validate(&project, &resolver));
    }
    // A slot that has media is checked as any clip: its file must exist.
    let missing = project(3_000, vec![track(vec![engine::Clip { slot: Some(slot(1, SlotKind::Video)), ..clip("gone.mp4", 0, 0, 90_000) }], Vec::new())]);
    assert!(validate(&missing, &resolver).iter().any(|error| matches!(error, ValidationError::SourceNotFound { .. })));
    // An empty source that is no slot is still a missing file.
    let no_slot = project(3_000, vec![track(vec![clip("", 0, 0, 90_000)], Vec::new())]);
    assert!(validate(&no_slot, &resolver).iter().any(|error| matches!(error, ValidationError::SourceNotFound { .. })));
}
