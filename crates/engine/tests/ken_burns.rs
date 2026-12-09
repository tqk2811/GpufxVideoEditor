//! Ken Burns: the keyframes each preset writes, that the frame stays covered, and undo.

mod common;

use common::*;
use engine::{set_ken_burns, set_opacity, ClipKey, ClipProperty, EditError, EditHistory, Keyframe, KenBurnsPreset, Project, Time};

const KEY: ClipKey = ClipKey { track: 0, clip: 0 };
const OUTPUT: f64 = 16.0 / 9.0;

/// One image of 2 seconds at 30 frames per second (3 000 ticks a frame).
fn one_image() -> Project {
    project(3_000, vec![track(vec![clip("a.png", 0, 0, 180_000)], vec![])])
}

fn close(a: f64, b: f64, what: &str) {
    assert!((a - b).abs() < 1e-9, "{what}: {a} != {b}");
}

fn keys(project: &Project, property: ClipProperty) -> Vec<Keyframe> {
    project.tracks[0].clips[0].motion.keyframes[&property].clone()
}

/// The rectangle of the picture at every frame covers the whole output frame.
fn assert_covered(project: &Project, source_aspect: f64) {
    let clip = &project.tracks[0].clips[0];
    for frame in 0..60 {
        let rect = clip.transform_at(t(frame * 3_000)).rect(OUTPUT, source_aspect);
        let what = format!("frame {frame}: {rect:?}");
        assert!(rect.x <= 1e-9 && rect.y <= 1e-9, "{what}");
        assert!(rect.x + rect.width >= 1.0 - 1e-9 && rect.y + rect.height >= 1.0 - 1e-9, "{what}");
    }
}

#[test]
fn zoom_in_scales_from_the_cover_size_around_the_middle() {
    let next = set_ken_burns(&one_image(), KEY, KenBurnsPreset::ZoomIn, 0.2, 0, OUTPUT, OUTPUT).unwrap();
    let width = keys(&next, ClipProperty::Width);
    assert_eq!(width.len(), 2);
    assert_eq!(width[0].at, Time::ZERO);
    assert_eq!(width[1].at, t(177_000), "the last frame of the clip");
    close(width[0].value, 1.0, "start width");
    close(width[1].value, 1.2, "end width");
    assert_eq!(width[0].easing, engine::Easing::EaseInOut);
    close(keys(&next, ClipProperty::X)[1].value, -0.1, "end x");
    close(keys(&next, ClipProperty::Y)[1].value, -0.1, "end y");
    assert_covered(&next, OUTPUT);
}

#[test]
fn zoom_out_is_zoom_in_backwards() {
    let next = set_ken_burns(&one_image(), KEY, KenBurnsPreset::ZoomOut, 0.2, 0, OUTPUT, OUTPUT).unwrap();
    let width = keys(&next, ClipProperty::Width);
    close(width[0].value, 1.2, "start width");
    close(width[1].value, 1.0, "end width");
    assert_covered(&next, OUTPUT);
}

#[test]
fn pans_travel_across_the_room_the_zoom_leaves() {
    let still = one_image();
    let cases = [
        (KenBurnsPreset::PanLeft, ClipProperty::X, 0.0, -0.15),
        (KenBurnsPreset::PanRight, ClipProperty::X, -0.15, 0.0),
        (KenBurnsPreset::PanUp, ClipProperty::Y, 0.0, -0.15),
        (KenBurnsPreset::PanDown, ClipProperty::Y, -0.15, 0.0),
    ];
    for (preset, property, from, to) in cases {
        let next = set_ken_burns(&still, KEY, preset, 0.15, 0, OUTPUT, OUTPUT).unwrap();
        let moving = keys(&next, property);
        close(moving[0].value, from, &format!("{preset:?} start"));
        close(moving[1].value, to, &format!("{preset:?} end"));
        // The other direction stays centred, and the width does not change.
        let (other, centred) = if property == ClipProperty::X { (ClipProperty::Y, -0.075) } else { (ClipProperty::X, -0.075) };
        close(keys(&next, other)[0].value, centred, "centred");
        close(keys(&next, other)[1].value, centred, "centred");
        close(keys(&next, ClipProperty::Width)[0].value, 1.15, "width");
        close(keys(&next, ClipProperty::Width)[1].value, 1.15, "width");
        assert_covered(&next, OUTPUT);
    }
}

#[test]
fn every_preset_covers_the_frame_for_sources_of_any_shape() {
    for source in [OUTPUT, 1.0, 9.0 / 16.0, 3.0, 0.5] {
        for preset in KenBurnsPreset::ALL {
            for seed in [0, 1, 7, 12345] {
                let next = set_ken_burns(&one_image(), KEY, preset, 0.3, seed, OUTPUT, source).unwrap();
                assert_covered(&next, source);
            }
        }
    }
}

#[test]
fn a_source_taller_than_the_frame_starts_from_the_size_that_covers_it() {
    // 9:16 in 16:9: the fit size leaves bars at the sides, the cover size fills the width.
    let next = set_ken_burns(&one_image(), KEY, KenBurnsPreset::ZoomIn, 0.1, 0, OUTPUT, 9.0 / 16.0).unwrap();
    close(keys(&next, ClipProperty::Width)[0].value, 1.0, "starts at the frame width");
    // A wide source in a narrower frame: the picture is wider than the frame.
    let next = set_ken_burns(&one_image(), KEY, KenBurnsPreset::ZoomIn, 0.1, 0, OUTPUT, 2.0 * OUTPUT).unwrap();
    close(keys(&next, ClipProperty::Width)[0].value, 2.0, "starts at twice the frame width");
}

#[test]
fn random_follows_the_seed() {
    let first = set_ken_burns(&one_image(), KEY, KenBurnsPreset::Random, 0.2, 42, OUTPUT, OUTPUT).unwrap();
    let again = set_ken_burns(&one_image(), KEY, KenBurnsPreset::Random, 0.2, 42, OUTPUT, OUTPUT).unwrap();
    assert_eq!(first, again);
    let other = (0..8).map(|seed| set_ken_burns(&one_image(), KEY, KenBurnsPreset::Random, 0.2, seed, OUTPUT, OUTPUT).unwrap()).any(|next| next != first);
    assert!(other, "another seed gives another move");
}

#[test]
fn it_replaces_the_keyframes_of_the_place_and_keeps_the_rest() {
    let mut base = set_opacity(&one_image(), KEY, 0.5).unwrap();
    base.tracks[0].clips[0].motion.keyframes.insert(ClipProperty::X, vec![Keyframe { at: t(30_000), value: 0.3, easing: Default::default() }]);
    let next = set_ken_burns(&base, KEY, KenBurnsPreset::ZoomIn, 0.1, 0, OUTPUT, OUTPUT).unwrap();
    assert_eq!(keys(&next, ClipProperty::X).len(), 2);
    assert_eq!(next.tracks[0].clips[0].motion.opacity, 0.5);
    assert!(next.tracks[0].clips[0].placement.is_some());
}

#[test]
fn only_a_still_image_longer_than_a_frame_with_a_sane_strength() {
    let video = project(3_000, vec![track(vec![clip("a.mp4", 0, 0, 180_000)], vec![])]);
    assert_eq!(set_ken_burns(&video, KEY, KenBurnsPreset::ZoomIn, 0.1, 0, OUTPUT, OUTPUT), Err(EditError::NotImage { key: KEY }));
    let blink = project(3_000, vec![track(vec![clip("a.png", 0, 0, 3_000)], vec![])]);
    assert!(matches!(set_ken_burns(&blink, KEY, KenBurnsPreset::ZoomIn, 0.1, 0, OUTPUT, OUTPUT), Err(EditError::KeyframeOutsideClip { .. })));
    for strength in [-0.1, 1.5, f64::NAN] {
        assert!(matches!(set_ken_burns(&one_image(), KEY, KenBurnsPreset::ZoomIn, strength, 0, OUTPUT, OUTPUT), Err(EditError::KenBurnsStrength { .. })));
    }
    let mut locked = one_image();
    locked.tracks[0].locked = true;
    assert_eq!(set_ken_burns(&locked, KEY, KenBurnsPreset::ZoomIn, 0.1, 0, OUTPUT, OUTPUT), Err(EditError::TrackLocked { track: 0 }));
}

#[test]
fn it_is_one_undo_step() {
    let mut history = EditHistory::new(one_image(), 10);
    history.apply(|p| set_ken_burns(p, KEY, KenBurnsPreset::PanLeft, 0.15, 0, OUTPUT, OUTPUT)).unwrap();
    assert!(history.current().tracks[0].clips[0].motion.has_keyframes(ClipProperty::X));
    assert!(history.undo());
    assert_eq!(history.current(), &one_image());
    assert!(history.redo());
    assert!(history.current().tracks[0].clips[0].motion.has_keyframes(ClipProperty::Width));
}
