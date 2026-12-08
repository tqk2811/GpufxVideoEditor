mod common;

use common::*;
use engine::{break_compound, compound_clip, make_compound, validate, AcceptAll, ClipKey, Compound, EditError, EditHistory, Project, ValidationError, MAX_COMPOUND_DEPTH};

const FRAME: i64 = 3000;

fn key(track: usize, clip: usize) -> ClipKey {
    ClipKey { track, clip }
}

/// V0: a (0..3000) and b (3000..6000) joined by a transition, then x (9000..12000);
/// V1: c (1500..7500).
fn sample() -> Project {
    project(
        FRAME,
        vec![
            track(vec![clip("a.mp4", 0, 0, 3000), clip("b.mp4", 3000, 0, 3000), clip("x.mp4", 9000, 0, 3000)], vec![transition(0, 1000)]),
            track(vec![clip("c.mp4", 1500, 600, 6000)], Vec::new()),
        ],
    )
}

fn compound_errors(project: &Project) -> Vec<ValidationError> {
    validate(project, &AcceptAll).into_iter().filter(|error| matches!(error, ValidationError::InvalidCompound { .. })).collect()
}

#[test]
fn make_then_break_apart_gives_the_project_back() {
    let before = sample();
    let (made, at) = make_compound(&before, &[key(0, 0), key(0, 1), key(1, 0)]).unwrap();
    assert_eq!(at, key(1, 0), "on the top-most video track");
    let compound_clip = &made.tracks[1].clips[0];
    assert_eq!((compound_clip.start, compound_clip.duration, compound_clip.source.as_str()), (t(0), t(7500), "compound:1"));
    assert_eq!(made.tracks[0].clips.len(), 1, "only x stays");
    assert!(made.tracks[0].transitions.is_empty());
    let inner = made.compound("1").unwrap();
    assert_eq!(inner.tracks.len(), 2);
    assert_eq!(inner.tracks[0].transitions.len(), 1, "the transition goes inside");
    assert_eq!(inner.duration(), t(7500));
    let back = break_compound(&made, at).unwrap();
    assert_eq!(back, before);
}

#[test]
fn a_compound_starts_at_its_first_clip_and_survives_the_project_file() {
    let before = project(FRAME, vec![track(vec![clip("a.mp4", 6000, 0, 3000)], Vec::new()), track(vec![clip("b.mp4", 7500, 0, 3000)], Vec::new())]);
    let (made, at) = make_compound(&before, &[key(0, 0), key(1, 0)]).unwrap();
    assert_eq!(made.tracks[at.track].clips[at.clip].start, t(6000));
    let inner = made.compound("1").unwrap();
    assert_eq!(inner.tracks[0].clips[0].start, t(0));
    assert_eq!(inner.tracks[1].clips[0].start, t(1500));
    let json = serde_json::to_string(&made).unwrap();
    assert_eq!(Project::from_json(&json).unwrap(), made);
    assert_eq!(break_compound(&made, at).unwrap(), before);
}

#[test]
fn breaking_apart_a_trimmed_compound_keeps_what_it_shows() {
    let before = project(FRAME, vec![track(vec![clip("a.mp4", 0, 0, 6000), clip("b.mp4", 6000, 0, 6000)], Vec::new())]);
    let (mut made, at) = make_compound(&before, &[key(0, 0), key(0, 1)]).unwrap();
    // Show 3000..9000 of the compound from 30000 on the timeline.
    let clip = &mut made.tracks[0].clips[0];
    clip.source_in = t(3000);
    clip.duration = t(6000);
    clip.start = t(30000);
    let back = break_compound(&made, at).unwrap();
    let clips = &back.tracks[0].clips;
    let got: Vec<(i64, i64, i64)> = clips.iter().map(|c| (c.start.ticks(), c.source_in.ticks(), c.duration.ticks())).collect();
    assert_eq!(got, vec![(30000, 3000, 3000), (33000, 0, 3000)]);
    assert!(back.compounds.is_empty());
}

#[test]
fn make_is_refused_for_audio_and_for_a_transition_left_half_out() {
    let mut p = sample();
    p.tracks.push(audio_track(vec![clip("s.wav", 0, 0, 3000)]));
    assert!(matches!(make_compound(&p, &[key(2, 0)]), Err(EditError::CompoundRefused { .. })));
    assert!(matches!(make_compound(&p, &[key(0, 0)]), Err(EditError::CompoundRefused { .. })));
    assert!(matches!(make_compound(&p, &[]), Err(EditError::CompoundRefused { .. })));
}

#[test]
fn break_apart_is_refused_for_a_clip_with_effects_or_not_compound() {
    let (mut made, at) = make_compound(&sample(), &[key(1, 0)]).unwrap();
    assert!(matches!(break_compound(&made, key(0, 0)), Err(EditError::NotCompound { .. })));
    made.tracks[at.track].clips[at.clip].effects.push(effect("invert"));
    assert!(matches!(break_compound(&made, at), Err(EditError::CompoundRefused { .. })));
}

#[test]
fn make_and_break_apart_are_one_undo_step_each() {
    let before = sample();
    let mut history = EditHistory::new(before.clone(), 10);
    history.apply(|p| make_compound(p, &[key(0, 2)]).map(|(p, _)| p)).unwrap();
    let made = history.current().clone();
    assert_eq!(made.compounds.len(), 1);
    let at = (0..made.tracks[0].clips.len()).map(|c| key(0, c)).find(|k| made.tracks[0].clips[k.clip].is_compound()).unwrap();
    history.apply(|p| break_compound(p, at)).unwrap();
    assert_eq!(history.current(), &before);
    assert!(history.undo());
    assert_eq!(history.current(), &made);
    assert!(history.undo());
    assert_eq!(history.current(), &before);
}

#[test]
fn validation_finds_a_missing_compound_a_cycle_and_too_deep_nesting() {
    // A clip naming no compound.
    let mut p = project(FRAME, vec![track(vec![compound_clip(t(0), t(3000), "9")], Vec::new())]);
    assert_eq!(compound_errors(&p).len(), 1, "{:?}", compound_errors(&p));
    // A compound showing itself.
    p.compounds.push(Compound { id: "9".to_owned(), tracks: vec![track(vec![compound_clip(t(0), t(3000), "9")], Vec::new())] });
    assert!(compound_errors(&p).iter().any(|e| e.to_string().contains("shows itself")), "{:?}", compound_errors(&p));

    // A chain: the project shows 1, 1 shows 2, ... `levels` deep.
    let chain = |levels: usize| {
        let mut p = project(FRAME, vec![track(vec![compound_clip(t(0), t(3000), "1")], Vec::new())]);
        for level in 1..=levels {
            let inner = if level == levels { clip("a.mp4", 0, 0, 3000) } else { compound_clip(t(0), t(3000), &(level + 1).to_string()) };
            p.compounds.push(Compound { id: level.to_string(), tracks: vec![track(vec![inner], Vec::new())] });
        }
        p
    };
    assert!(validate(&chain(MAX_COMPOUND_DEPTH), &AcceptAll).is_empty(), "{:?}", validate(&chain(MAX_COMPOUND_DEPTH), &AcceptAll));
    let deep = chain(MAX_COMPOUND_DEPTH + 1);
    assert!(compound_errors(&deep).iter().any(|e| e.to_string().contains("deep")), "{:?}", compound_errors(&deep));
}

#[test]
fn a_problem_inside_a_compound_is_reported_with_its_id() {
    let mut p = project(FRAME, vec![track(vec![compound_clip(t(0), t(3000), "1")], Vec::new())]);
    // Two clips overlapping inside.
    p.compounds.push(Compound { id: "1".to_owned(), tracks: vec![track(vec![clip("a.mp4", 0, 0, 3000), clip("b.mp4", 1000, 0, 3000)], Vec::new())] });
    let errors = compound_errors(&p);
    assert!(errors.iter().any(|e| matches!(e, ValidationError::InvalidCompound { id, .. } if id == "1")), "{errors:?}");
    // A compound clip goes on a video track only.
    assert!(!engine::TrackKind::Audio.accepts_source("compound:1"));
    assert!(!engine::TrackKind::Sticker.accepts_source("compound:1"));
    assert!(engine::TrackKind::Video.accepts_source("compound:1"));
}
