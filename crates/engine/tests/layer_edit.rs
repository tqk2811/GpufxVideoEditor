//! The edit commands of the layer model (layer model phase 3): layers, groups, keyframes of the
//! layer and of the content, trims and splits with their keyframe offsets, durable ids and undo.

mod common;

use common::{clip, t};
use engine::layer::{ClipContent, ContentFit, ContentProperty, Layer, LayerFrame, LayerId, LayerKind, LayerMotion, LayerProject, LayerProperty, LayerTransition, Track};
use engine::layer_edit::{self as edit, ClipKey, Edge, EditError, LayerAttributes, LayerHistory, LayerPose};
use engine::layer_render::SourceAspects;
use engine::{Keyframe, Output, Time, SUPPORTED_VERSION};

const S: i64 = engine::TICKS_PER_SECOND;

fn output() -> Output {
    Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }
}

fn empty() -> LayerProject {
    LayerProject { version: SUPPORTED_VERSION, output: output(), tracks: vec![Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() }
}

/// A project with one video layer of `a.mp4` from 1 s for 4 s, playing the source from 2 s.
fn one_video() -> (LayerProject, LayerId) {
    edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", S, 2 * S, 4 * S), None).expect("a video layer")
}

fn layer(project: &LayerProject, id: LayerId) -> &Layer {
    edit::find_layer(project, id).expect("the layer is there")
}

fn key(at: i64, value: f64) -> Keyframe {
    Keyframe { at: t(at), value, easing: Default::default() }
}

#[test]
fn a_clip_layer_wraps_the_clip_and_ids_stay_through_save_and_load() {
    let (project, first) = one_video();
    let wrapped = layer(&project, first);
    assert_eq!((wrapped.start, wrapped.duration), (t(S), t(4 * S)));
    assert_eq!(wrapped.clips[0].clip.start, Time::ZERO, "the clip counts from the start of its layer");
    assert_eq!(wrapped.clips[0].content.fit, ContentFit::Contain, "a new video layer shows the whole source");
    let (project, second) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 6 * S, 0, S), None).unwrap();
    // Remove the first: the second keeps its id, and so does a third added after.
    let project = edit::remove_layer(&project, first).unwrap();
    let (project, third) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("c.mp4", 8 * S, 0, S), None).unwrap();
    assert_ne!(third, second);
    let read = LayerProject::from_json(&project.to_json()).expect("reads back");
    assert_eq!(read, project, "save and load keep every layer id");
    assert!(edit::find_layer(&read, second).is_some_and(|l| l.clips[0].clip.source == "b.mp4"));
}

#[test]
fn a_layer_refuses_a_clip_of_another_kind_and_locked_tracks_refuse_edits() {
    let (project, id) = one_video();
    let error = edit::add_clip(&project, id, engine::edit::text_clip(Time::ZERO, t(S), engine::TextContent::new("x", 40.0))).expect_err("a video layer takes no text");
    assert!(matches!(error, EditError::WrongLayerKind { id: e, .. } if e == id));
    let locked = edit::set_track_locked(&project, None, 0, true).unwrap();
    assert_eq!(edit::set_layer_frame(&locked, id, LayerFrame { width: 0.5, ..LayerFrame::default() }), Err(EditError::TrackLocked { parent: None, track: 0 }));
}

#[test]
fn moving_a_layer_in_time_takes_everything_inside_along() {
    let (project, id) = one_video();
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::X, t(S), 0.2, None).unwrap();
    let moved = edit::move_layer_time(&project, id, t(10 * S), None).unwrap();
    let after = layer(&moved, id);
    assert_eq!(after.start, t(10 * S));
    assert_eq!(after.clips, layer(&project, id).clips, "clip times count from the layer");
    assert_eq!(after.motion, layer(&project, id).motion, "keyframes count from the layer");
}

#[test]
fn layer_and_content_keyframes_check_their_time_and_value() {
    let (project, id) = one_video();
    assert_eq!(edit::set_layer_keyframe(&project, id, LayerProperty::Scale, t(4 * S), 2.0, None), Err(EditError::OutsideLayer { id, at: t(4 * S) }));
    assert!(matches!(edit::set_layer_keyframe(&project, id, LayerProperty::Opacity, t(0), 2.0, None), Err(EditError::BadValue { .. })));
    let k = ClipKey { layer: id, clip: 0 };
    let project = edit::set_content_keyframe(&project, k, ContentProperty::Zoom, t(S), 1.5, None).unwrap();
    assert_eq!(layer(&project, id).clips[0].content.keyframes[&ContentProperty::Zoom], vec![key(S, 1.5)]);
    let project = edit::remove_content_keyframe(&project, k, ContentProperty::Zoom, t(S)).unwrap();
    assert!(layer(&project, id).clips[0].content.keyframes.is_empty());
    assert_eq!(edit::remove_layer_keyframe(&project, id, LayerProperty::X, t(0)), Err(EditError::KeyframeNotFound { id, at: t(0) }));
}

#[test]
fn trimming_the_start_keeps_keyframes_at_their_project_time() {
    // Two clips in one layer, so the edge does not drag a single clip.
    let (project, id) = one_video();
    let project = edit::add_clip(&project, id, clip("b.mp4", 4 * S, 0, 2 * S)).unwrap();
    assert_eq!(layer(&project, id).duration, t(6 * S), "a clip past the end grows the layer");
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::X, t(2 * S), 0.3, None).unwrap();
    let project = edit::set_content_keyframe(&project, ClipKey { layer: id, clip: 0 }, ContentProperty::PanX, t(2 * S), 0.4, None).unwrap();
    let trimmed = edit::trim_layer(&project, id, Edge::Start, t(2 * S)).unwrap();
    let after = layer(&trimmed, id);
    assert_eq!((after.start, after.duration), (t(2 * S), t(5 * S)));
    assert_eq!(after.motion.keyframes[&LayerProperty::X], vec![key(S, 0.3)], "the layer keyframe stays at 3 s on the project");
    let first = &after.clips[0];
    assert_eq!((first.clip.start, first.clip.duration, first.clip.source_in), (Time::ZERO, t(3 * S), t(3 * S)), "the clip is cut with the layer");
    assert_eq!(first.content.keyframes[&ContentProperty::PanX], vec![key(S, 0.4)], "the content keyframe stays at 3 s on the project");
    assert_eq!(after.clips[1].clip.start, t(3 * S));
}

#[test]
fn the_edge_of_a_one_clip_layer_drags_the_clip() {
    let (project, id) = one_video();
    // The clip plays the source from 2 s, so the start goes back at most 2 s.
    let out = edit::trim_layer(&project, id, Edge::Start, t(0)).unwrap();
    let after = layer(&out, id);
    assert_eq!((after.start, after.duration), (t(0), t(5 * S)));
    assert_eq!((after.clips[0].clip.start, after.clips[0].clip.duration, after.clips[0].clip.source_in), (Time::ZERO, t(5 * S), t(S)));
    let longer = edit::trim_layer(&project, id, Edge::End, t(7 * S)).unwrap();
    assert_eq!(layer(&longer, id).clips[0].clip.duration, t(6 * S));
    assert_eq!(layer(&longer, id).duration, t(6 * S));
}

#[test]
fn splitting_a_layer_gives_each_part_its_clips_and_keyframes() {
    let (project, id) = one_video();
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::Rotation, t(0), 0.0, None).unwrap();
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::Rotation, t(3 * S), 90.0, None).unwrap();
    let project = edit::set_content_keyframe(&project, ClipKey { layer: id, clip: 0 }, ContentProperty::Zoom, t(3 * S), 2.0, None).unwrap();
    let (split, right) = edit::split_layer(&project, id, t(3 * S)).unwrap();
    let (l, r) = (layer(&split, id), layer(&split, right));
    assert_eq!((l.start, l.duration, r.start, r.duration), (t(S), t(2 * S), t(3 * S), t(2 * S)));
    assert_eq!(r.frame, l.frame);
    assert_eq!(r.motion.keyframes[&LayerProperty::Rotation], vec![key(-2 * S, 0.0), key(S, 90.0)], "the right part's keyframes shift by the cut");
    assert_eq!(l.motion.keyframes[&LayerProperty::Rotation], project_layer_keys(&project, id));
    assert_eq!(r.clips[0].clip.start, Time::ZERO);
    assert_eq!(r.clips[0].clip.source_in, t(4 * S));
    assert_eq!(r.clips[0].content.keyframes[&ContentProperty::Zoom], vec![key(S, 2.0)]);
    assert!(right.0 > id.0, "the right part gets a new id");
}

/// The template slot of a split layer stays on the left part only.
#[test]
fn splitting_a_slot_layer_keeps_the_slot_on_the_left_part() {
    let (mut project, id) = one_video();
    project.tracks[0].layers[0].slot = Some(engine::ClipSlot { index: 1, kind: engine::SlotKind::Media, label_key: None });
    let (split, right) = edit::split_layer(&project, id, t(3 * S)).unwrap();
    assert!(layer(&split, id).slot.is_some());
    assert_eq!(layer(&split, right).slot, None);
}

fn project_layer_keys(project: &LayerProject, id: LayerId) -> Vec<Keyframe> {
    layer(project, id).motion.keyframes[&LayerProperty::Rotation].clone()
}

#[test]
fn splitting_at_several_times_makes_a_layer_per_part() {
    let (project, id) = one_video();
    let (split, parts) = edit::split_layer_at_times(&project, id, &[t(4 * S), t(2 * S)]).unwrap();
    assert_eq!(parts.len(), 3);
    let starts: Vec<Time> = parts.iter().map(|p| layer(&split, *p).start).collect();
    assert_eq!(starts, vec![t(S), t(2 * S), t(4 * S)]);
}

#[test]
fn a_slower_clip_grows_its_layer_and_ripples_the_later_layers() {
    let (project, id) = one_video();
    let (project, later) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, S), None).unwrap();
    let slow = edit::set_clip_speed(&project, ClipKey { layer: id, clip: 0 }, 0.5).unwrap();
    assert_eq!(layer(&slow, id).duration, t(8 * S));
    assert_eq!(layer(&slow, later).start, t(9 * S), "the next layer moves by as much");
}

/// A clip slowed inside a group grows its layer, and the group with it (and the layers after
/// the group move by as much), so the layer stays inside its group.
#[test]
fn a_slower_clip_in_a_group_grows_the_group_too() {
    let (project, id) = one_video();
    let (project, later) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, S), None).unwrap();
    let (grouped, group) = edit::group_layers(&project, &[id]).unwrap();
    let slow = edit::set_clip_speed(&grouped, ClipKey { layer: id, clip: 0 }, 0.5).unwrap();
    assert_eq!(layer(&slow, id).duration, t(8 * S));
    assert_eq!(layer(&slow, group).duration, t(8 * S), "the group holds its layer");
    assert_eq!(layer(&slow, later).start, t(9 * S), "the next layer moves by as much");
    // A layer past the end of its group is refused when read.
    let mut past = grouped.clone();
    let place = edit::layer_place(&past, group).unwrap();
    past.tracks[place.track].layers[place.index].tracks[0].layers[0].start = t(S);
    assert!(LayerProject::from_json(&past.to_json()).is_err(), "a layer must lie inside its group");
}

fn two_layers_on_two_tracks() -> (LayerProject, LayerId, LayerId) {
    let (project, video) = one_video();
    let (project, track) = edit::add_track(&project, None).unwrap();
    let (project, sticker) = edit::add_clip_layer(&project, LayerKind::Sticker, None, track, clip("s.png", 2 * S, 0, S), Some(1.0)).unwrap();
    let motion = LayerMotion { x: 0.3, rotation: 20.0, ..LayerMotion::default() };
    let project = edit::set_layer_motion(&project, sticker, motion).unwrap();
    (project, video, sticker)
}

#[test]
fn grouping_keeps_the_picture() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (grouped, group) = edit::group_layers(&project, &[video, sticker]).unwrap();
    let g = layer(&grouped, group);
    assert!(g.is_group());
    assert_eq!((g.start, g.duration), (t(S), t(4 * S)));
    assert_eq!(g.frame, LayerFrame::default(), "the group is as large as the parent frame");
    assert_eq!(g.motion, LayerMotion::default(), "and does not move");
    assert_eq!(g.tracks.len(), 2, "each track of the layers becomes a track of the group, in order");
    assert_eq!(g.tracks[0].layers[0].id, video);
    assert_eq!(g.tracks[1].layers[0].id, sticker);
    for id in [video, sticker] {
        let (before, after) = (layer(&project, id), layer(&grouped, id));
        assert_eq!((&before.frame, &before.motion, &before.clips), (&after.frame, &after.motion, &after.clips), "the frame and the motion of each layer stay");
        assert_eq!(after.start.saturating_add(g.start), before.start, "times count from the group");
    }
    assert_eq!(edit::layer_place(&grouped, video).unwrap().parent, Some(group));
    // Ungrouping gives the layers back as they were.
    let back = edit::ungroup(&grouped, group).unwrap();
    for id in [video, sticker] {
        assert_eq!(layer(&back, id), layer(&project, id));
    }
}

/// A layer left out of the group on a track between would end up over a higher member it
/// overlaps: refused, since grouping keeps the picture.
#[test]
fn grouping_refuses_to_put_a_member_under_a_layer_between() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (project, top) = edit::add_track(&project, None).unwrap();
    let (project, high) = edit::add_clip_layer(&project, LayerKind::Sticker, None, top, clip("h.png", 2 * S, 0, S), Some(1.0)).unwrap();
    assert_eq!(edit::group_layers(&project, &[video, high]), Err(EditError::GroupRestacks { id: high, under: sticker }));
    assert!(edit::group_layers(&project, &[video, sticker, high]).is_ok(), "with the layer between it is fine");
    // A layer between that does not overlap the higher member in time is no problem.
    let (late, late_id) = edit::add_clip_layer(&project, LayerKind::Sticker, None, top, clip("l.png", 4 * S, 0, S / 2), Some(1.0)).unwrap();
    assert!(edit::group_layers(&late, &[video, late_id]).is_ok());
}

/// The layers of a hidden group stay hidden once ungrouped.
#[test]
fn ungrouping_a_hidden_group_keeps_its_layers_hidden() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (mut grouped, group) = edit::group_layers(&project, &[video, sticker]).unwrap();
    let place = edit::layer_place(&grouped, group).unwrap();
    grouped.tracks[place.track].hidden = true;
    let back = edit::ungroup(&grouped, group).unwrap();
    for id in [video, sticker] {
        let at = edit::layer_place(&back, id).unwrap();
        assert!(back.tracks[at.track].hidden, "layer {id} stays hidden");
    }
}

#[test]
fn ungrouping_folds_the_opacity_and_refuses_what_would_change_the_picture() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (grouped, group) = edit::group_layers(&project, &[video, sticker]).unwrap();
    let faded = edit::set_layer_motion(&grouped, group, LayerMotion { opacity: 0.5, ..LayerMotion::default() }).unwrap();
    let back = edit::ungroup(&faded, group).unwrap();
    assert_eq!(layer(&back, video).motion.opacity, 0.5);
    let turned = edit::set_layer_motion(&grouped, group, LayerMotion { rotation: 10.0, ..LayerMotion::default() }).unwrap();
    assert_eq!(edit::ungroup(&turned, group), Err(EditError::UngroupRefused { id: group, field: "motion" }));
    let small = edit::set_layer_frame(&grouped, group, LayerFrame { width: 0.5, ..LayerFrame::default() }).unwrap();
    assert_eq!(edit::ungroup(&small, group), Err(EditError::UngroupRefused { id: group, field: "frame" }));
    assert_eq!(edit::ungroup(&grouped, video), Err(EditError::NotGroup { id: video }));
}

#[test]
fn a_group_cannot_go_into_itself_and_groups_take_siblings_only() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (grouped, group) = edit::group_layers(&project, &[video]).unwrap();
    assert_eq!(edit::move_layer(&grouped, group, Some(group), 0), Err(EditError::IntoItself { id: group, parent: group }));
    assert_eq!(edit::group_layers(&grouped, &[video, sticker]), Err(EditError::NotSiblings { ids: vec![video, sticker] }));
    // A layer moves into the group onto a new track of it.
    let (grouped, inner) = edit::add_track(&grouped, Some(group)).unwrap();
    let moved = edit::move_layer(&grouped, sticker, Some(group), inner).unwrap();
    assert_eq!(edit::layer_place(&moved, sticker).unwrap().parent, Some(group));
}

#[test]
fn a_transition_in_the_way_is_refused_with_the_layer() {
    let (project, first) = one_video();
    let (mut project, second) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, S), None).unwrap();
    project.tracks[0].transitions.push(LayerTransition { after_layer: first, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    assert_eq!(edit::move_layer_time(&project, second, t(7 * S), None), Err(EditError::TransitionInTheWay { id: second }));
    assert_eq!(edit::group_layers(&project, &[first]), Err(EditError::TransitionInTheWay { id: first }));
    // The transition after a split layer follows its right part.
    let (split, right) = edit::split_layer(&project, first, t(3 * S)).unwrap();
    assert_eq!(split.tracks[0].transitions[0].after_layer, right);
}

#[test]
fn splitting_a_group_splits_the_layers_inside() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (grouped, group) = edit::group_layers(&project, &[video, sticker]).unwrap();
    let (split, right) = edit::split_layer(&grouped, group, t(4 * S)).unwrap();
    let (l, r) = (layer(&split, group), layer(&split, right));
    assert_eq!((l.duration, r.start, r.duration), (t(3 * S), t(4 * S), t(S)));
    assert_eq!(r.tracks[0].layers.len(), 1, "the video goes on in the right group");
    assert_eq!(r.tracks[0].layers[0].start, Time::ZERO);
    assert!(r.tracks[1].layers.is_empty(), "the sticker ended before the cut");
    assert!(LayerProject::from_json(&split.to_json()).is_ok());
}

#[test]
fn trimming_a_group_trims_the_layers_inside() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (grouped, group) = edit::group_layers(&project, &[video, sticker]).unwrap();
    let trimmed = edit::trim_layer(&grouped, group, Edge::Start, t(3 * S)).unwrap();
    let g = layer(&trimmed, group);
    assert_eq!((g.start, g.duration), (t(3 * S), t(2 * S)));
    assert!(edit::find_layer(&trimmed, sticker).is_none(), "the sticker ended at 3 s, so it is trimmed away");
    let v = layer(&trimmed, video);
    assert_eq!((v.start, v.duration, v.clips[0].clip.source_in), (Time::ZERO, t(2 * S), t(4 * S)));
}

/// Trimming a group into a transition between its layers is refused like trimming the layer
/// itself, and a transition must join touching layers.
#[test]
fn trimming_a_group_refuses_a_transition_inside_in_the_way() {
    let (project, first) = one_video();
    let (project, second) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, 2 * S), None).unwrap();
    let (mut grouped, group) = edit::group_layers(&project, &[first, second]).unwrap();
    let place = edit::layer_place(&grouped, group).unwrap();
    grouped.tracks[place.track].layers[place.index].tracks[0].transitions.push(LayerTransition { after_layer: first, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    assert_eq!(edit::trim_layer(&grouped, group, Edge::End, t(4 * S)), Err(EditError::TransitionInTheWay { id: first }));
    assert_eq!(edit::trim_layer(&grouped, group, Edge::Start, t(6 * S)), Err(EditError::TransitionInTheWay { id: second }));
    assert!(edit::trim_layer(&grouped, group, Edge::End, t(7 * S - S / 2)).is_ok(), "a cut past the transition is fine");
    // A transition between layers that do not touch is refused when read.
    let mut apart = grouped.clone();
    apart.tracks[place.track].layers[place.index].tracks[0].layers[1].start = t(5 * S);
    apart.tracks[place.track].layers[place.index].duration = t(7 * S);
    assert!(LayerProject::from_json(&apart.to_json()).is_err());
}

/// A censor or adjustment layer changes what is below it, so no transition joins it.
#[test]
fn a_transition_never_joins_a_censor_or_adjustment_layer() {
    let (project, first) = one_video();
    let (mut project, adjust) = edit::add_clip_layer(&project, LayerKind::Sticker, None, 0, engine::edit::adjustment_clip(t(5 * S), t(S)), None).unwrap();
    project.tracks[0].transitions.push(LayerTransition { after_layer: first, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    assert!(LayerProject::from_json(&project.to_json()).is_err(), "between layers");
    project.tracks[0].transitions.clear();
    let place = edit::layer_place(&project, adjust).unwrap();
    let mut second = engine::edit::adjustment_clip(t(S), t(S));
    second.start = t(S);
    let layer = &mut project.tracks[0].layers[place.index];
    layer.duration = t(2 * S);
    layer.clips.push(engine::layer::LayerClip::new(second));
    layer.transitions.push(engine::Transition { after_clip: 0, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    assert!(LayerProject::from_json(&project.to_json()).is_err(), "between clips of the layer");
}

#[test]
fn face_censors_come_in_a_group_with_their_video() {
    let (project, video) = one_video();
    let mut censor = clip(engine::CENSOR_SOURCE, 0, 0, 2 * S);
    censor.censor = Some(engine::CensorContent::default());
    let frame = LayerFrame { width: 0.2, aspect: Some(1.0), ..LayerFrame::default() };
    let (with, group, censors) = edit::add_censor_group(&project, video, vec![edit::CensorLayer { clip: censor, frame: frame.clone(), motion: LayerMotion::default() }]).unwrap();
    assert_eq!(edit::layer_place(&with, video).unwrap().parent, Some(group));
    assert_eq!(censors.len(), 1);
    let c = layer(&with, censors[0]);
    assert_eq!((c.kind, &c.frame), (LayerKind::Sticker, &frame));
    assert_eq!(edit::layer_place(&with, censors[0]).unwrap().track, 1, "the censor is above the video");
}

#[test]
fn flat_censors_are_refused_off_the_top_level_or_past_the_video_and_reuse_an_equal_motion_track() {
    // The video layer runs from 1 s to 5 s of the project.
    let (project, video) = one_video();
    let censor = |start: i64, duration: i64| {
        let mut censor = clip(engine::CENSOR_SOURCE, start, 0, duration);
        censor.censor = Some(engine::CensorContent::default());
        censor
    };
    let track = engine::tracking::MotionTrack { kind: Default::default(), id: 7, media_path: "a.mp4".into(), aspect: 1.0, samples: Vec::new() };
    let mut with_track = project.clone();
    with_track.motion_tracks.push(track.clone());
    // The same motion track again is kept, one with other content refused.
    assert!(edit::add_flat_censor_group(&with_track, video, 0, vec![track.clone()], vec![censor(S, S)]).is_ok());
    let other = engine::tracking::MotionTrack { aspect: 2.0, ..track.clone() };
    assert!(matches!(edit::add_flat_censor_group(&with_track, video, 0, vec![other], vec![censor(S, S)]), Err(EditError::ViewEdit { .. })));
    // A censor ending after the video layer.
    assert_eq!(edit::add_flat_censor_group(&project, video, 0, Vec::new(), vec![censor(4 * S, 2 * S)]).map(|_| ()), Err(EditError::OutsideLayer { id: video, at: t(6 * S) }));
    // A video layer inside a group: the placements on the output would not hold.
    let (nested, _) = edit::group_layers(&project, &[video]).unwrap();
    assert!(matches!(edit::add_flat_censor_group(&nested, video, 0, Vec::new(), vec![censor(S, S)]), Err(EditError::ViewEdit { .. })));
}

#[test]
fn subtitle_cues_make_their_layer_as_a_subtitle_track_does_and_refuse_overlaps() {
    let cue = |start: i64, duration: i64| engine::edit::text_clip(t(start), t(duration), engine::TextContent::new("hi", 40.0));
    let subtitle = engine::SubtitleTrack { style: None };
    let (project, track, first) = edit::add_subtitle_layer(&empty(), subtitle, vec![cue(0, S)], 1, 0.7).unwrap();
    assert_eq!(layer(&project, first).motion.y, 0.7);
    // A cue over another cue of the layer is refused.
    assert!(edit::add_subtitle_cues(&project, None, track, vec![cue(S / 2, S)], 0.7).is_err(), "over the cue at 0 s");
    // With the layer gone, the row still shows the style: a new layer sits where the new subtitle
    // track would put it.
    let emptied = edit::remove_layer(&project, first).unwrap();
    let (again, second) = edit::add_subtitle_cues(&emptied, None, track, vec![cue(2 * S, S)], 0.6).unwrap();
    let made = layer(&again, second);
    assert_eq!((made.motion.y, made.frame.auto_size, made.start), (0.6, true, t(2 * S)));
    // A layer of the row in the way of the new subtitle layer is refused.
    let mut blocked = emptied.clone();
    let (with_text, text) = edit::add_layer(&blocked, LayerKind::Text, None, track, t(2 * S), t(S)).unwrap();
    blocked = with_text;
    assert!(edit::find_layer(&blocked, text).is_some());
    assert!(edit::add_subtitle_cues(&blocked, None, track, vec![cue(2 * S, S)], 0.6).is_err(), "over the text layer of the row");
}

/// A video of a.mp4 with motion track 1 and a sticker in a group following it.
fn followed_sticker() -> (LayerProject, LayerId) {
    let (project, video) = one_video();
    let mut project = project;
    project.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 1, media_path: "a.mp4".into(), aspect: 1.0, samples: Vec::new() });
    let (project, track) = edit::add_track(&project, None).unwrap();
    let (project, sticker) = edit::add_clip_layer(&project, LayerKind::Sticker, None, track, clip("s.png", S, 0, 2 * S), Some(1.0)).unwrap();
    let (project, _) = edit::group_layers(&project, &[sticker]).unwrap();
    // The video plays a.mp4 from 2 s.
    let link = engine::TrackLink { track_id: 1, anchor_source_time: t(2 * S), follow_scale: false, follow_rotation: false, smooth: 0.0 };
    let follow = engine::layer::LayerFollow { link, ref_layer: video, ref_clip: 0, offset: [0.0, 0.0], follow_distance_scale: false, perspective: false };
    (edit::set_layer_follow(&project, sticker, Some(follow)).unwrap(), sticker)
}

#[test]
fn an_extras_edit_sees_the_clips_so_a_followed_motion_track_stays() {
    let (project, sticker) = followed_sticker();
    // A flat removal of a motion track a layer follows would drop the follow of its clip in the
    // view: refused, the layer command does it.
    let error = edit::change_extras_flat(&project, |flat| engine::remove_motion_track(flat, 1)).expect_err("the sticker still follows motion track 1");
    assert!(matches!(&error, EditError::ViewEdit { problem } if problem.contains("follow")), "{error:?}");
    let removed = edit::remove_motion_track(&project, 1).unwrap();
    assert!(removed.motion_tracks.is_empty() && layer(&removed, sticker).motion.follow.is_none(), "what followed it stays where it was placed");
    assert_eq!(edit::remove_motion_track(&removed, 1), Err(EditError::MotionTrackNotFound { id: 1 }));
    // A motion track nothing follows goes.
    let mut spare = project.clone();
    spare.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 2, media_path: "a.mp4".into(), aspect: 1.0, samples: Vec::new() });
    let removed = edit::change_extras_flat(&spare, |flat| engine::remove_motion_track(flat, 2)).unwrap();
    assert_eq!(removed.motion_tracks.len(), 1);
    assert_eq!(removed.tracks, spare.tracks, "the layers are not touched");
}

#[test]
fn track_smoothing_reaches_a_follow_inside_a_group() {
    let (project, sticker) = followed_sticker();
    let smoothed = edit::set_track_smooth(&project, 1, 0.5).unwrap();
    assert_eq!(layer(&smoothed, sticker).motion.follow.map(|follow| follow.link.smooth), Some(0.5));
    assert_eq!(edit::set_track_smooth(&project, 9, 0.5), Err(EditError::MotionTrackNotFound { id: 9 }));
    assert!(edit::set_track_smooth(&project, 1, 99.0).is_err(), "out of its limits");
}

#[test]
fn changing_the_layers_behind_a_view_refuses_a_change_that_does_not_validate() {
    let (project, id) = one_video();
    let view = project.view();
    let moved = view.with_layers_changed(|layers| {
        edit::walk_mut(&mut layers.tracks, id).unwrap().clips[0].clip.source = "b.mp4".into();
        Ok(())
    });
    assert_eq!(moved.unwrap().tracks[0].clips[0].source, "b.mp4");
    let broken = view.with_layers_changed(|layers| {
        edit::walk_mut(&mut layers.tracks, id).unwrap().motion.opacity = 7.0;
        Ok(())
    });
    assert!(broken.is_err(), "an opacity of 7 does not validate");
    let refused = view.with_layers_changed(|_| Err(engine::EditError::TrackNotFound { track: 3 }));
    assert_eq!(refused.unwrap_err(), engine::EditError::TrackNotFound { track: 3 });
}

#[test]
fn ken_burns_becomes_content_keyframes() {
    let (project, id) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("photo.jpg", 0, 0, 3 * S), None).unwrap();
    let k = ClipKey { layer: id, clip: 0 };
    let out = edit::set_content_ken_burns(&project, k, engine::KenBurnsPreset::ZoomIn, 0.2, 1, 1.0).unwrap();
    let content = &layer(&out, id).clips[0].content;
    assert_eq!(content.fit, ContentFit::Cover);
    let zoom = &content.keyframes[&ContentProperty::Zoom];
    assert!((zoom[0].value - 1.0).abs() < 1e-9 && (zoom[1].value - 1.2).abs() < 1e-9, "{zoom:?}");
    assert!(content.keyframes[&ContentProperty::PanX].iter().all(|k| (k.value - 0.5).abs() < 1e-9), "a zoom in stays centred");
    assert!(layer(&out, id).motion.keyframes.is_empty(), "the layer does not move");
    let (video, vid) = one_video();
    assert_eq!(edit::set_content_ken_burns(&video, ClipKey { layer: vid, clip: 0 }, engine::KenBurnsPreset::ZoomIn, 0.2, 1, 1.0), Err(EditError::NotImage { key: ClipKey { layer: vid, clip: 0 } }));
}

#[test]
fn baking_a_follow_writes_layer_keyframes() {
    let (project, id) = one_video();
    let link = engine::TrackLink { track_id: 1, anchor_source_time: Time::ZERO, follow_scale: false, follow_rotation: true, smooth: 0.0 };
    let follow = engine::layer::LayerFollow { link, ref_layer: id, ref_clip: 0, offset: [0.0, 0.0], follow_distance_scale: false, perspective: false };
    let project = edit::set_layer_follow(&project, id, Some(follow)).unwrap();
    let baked = edit::bake_layer_follow(&project, id, |at| Ok(LayerPose { x: 0.5 + at.ticks() as f64 / (100.0 * S as f64), y: 0.4, scale: 1.0, rotation: 5.0 })).unwrap();
    let motion = &layer(&baked, id).motion;
    assert!(motion.follow.is_none());
    assert_eq!(motion.keyframes[&LayerProperty::X].len(), 120, "a keyframe per output frame of the 4 s layer");
    assert!(motion.keyframes.contains_key(&LayerProperty::Rotation) && !motion.keyframes.contains_key(&LayerProperty::Scale));
    assert_eq!(edit::bake_layer_follow(&baked, id, |at| Err(EditError::NoPose { id, at })), Err(EditError::NotFollowing { id }));
}

#[test]
fn pasting_layer_attributes_reports_what_it_leaves_out() {
    let (project, video, sticker) = two_layers_on_two_tracks();
    let (project, text) = edit::add_layer(&project, LayerKind::Text, None, 1, t(4 * S), t(S)).unwrap();
    let parts = LayerAttributes { motion: true, frame: true, effects: true };
    let (pasted, skipped) = edit::paste_layer_attributes(&project, text, &[video, text], parts).unwrap();
    assert!(layer(&pasted, video).frame.auto_size, "a video layer takes a frame pushed out by its content (user chốt 2026-12-19)");
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!((skipped[0].id, skipped[0].part), (text, "all"));
    let (with_group, group) = edit::group_layers(&project, &[sticker]).unwrap();
    let (pasted, skipped) = edit::paste_layer_attributes(&with_group, text, &[group], LayerAttributes { frame: true, ..Default::default() }).unwrap();
    assert!(!layer(&pasted, group).frame.auto_size);
    assert_eq!((skipped[0].id, skipped[0].part), (group, "frame.auto_size"));
    let (pasted, _) = edit::paste_layer_attributes(&project, sticker, &[video], LayerAttributes { motion: true, ..Default::default() }).unwrap();
    assert_eq!(layer(&pasted, video).motion, layer(&project, sticker).motion);
    let content = ClipContent { zoom: 2.0, ..ClipContent::default() };
    let project = edit::set_clip_content(&project, ClipKey { layer: sticker, clip: 0 }, content.clone()).unwrap();
    let pasted = edit::paste_clip_content(&project, ClipKey { layer: sticker, clip: 0 }, &[ClipKey { layer: video, clip: 0 }]).unwrap();
    assert_eq!(layer(&pasted, video).clips[0].content, content);
}

#[test]
fn every_command_is_one_undo_step() {
    let (project, id) = one_video();
    let mut history = LayerHistory::new(project.clone(), 10);
    history.apply(|p| edit::set_layer_keyframe(p, id, LayerProperty::X, t(0), 0.1, None)).unwrap();
    history.apply(|p| edit::split_layer(p, id, t(3 * S)).map(|(p, _)| p)).unwrap();
    assert!(history.apply(|p| edit::trim_layer(p, id, Edge::End, t(0))).is_err(), "a refused command adds no step");
    assert!(history.undo());
    assert_eq!(layer(history.current(), id).duration, t(4 * S));
    assert!(history.undo());
    assert_eq!(history.current(), &project);
    assert!(!history.undo());
    assert!(history.redo());
    assert!(layer(history.current(), id).motion.keyframes.contains_key(&LayerProperty::X));
}

#[test]
fn audio_tracks_take_clips_apart_from_layers() {
    let (project, track) = edit::add_audio_track(&empty()).unwrap();
    let project = edit::add_audio_clip(&project, track, clip("music.mp3", 0, 0, 5 * S)).unwrap();
    assert_eq!(project.audio_tracks[track].clips.len(), 1);
    let project = edit::remove_audio_clip(&project, edit::AudioClipKey { track, clip: 0 }).unwrap();
    assert!(project.audio_tracks[track].clips.is_empty());
}

/// A layer whose end overflows is refused the same way whether it sits in a group (growing the
/// group) or is checked by the validation: it is named, not skipped.
#[test]
fn a_layer_whose_end_overflows_in_a_group_is_refused_by_name() {
    let (project, id) = one_video();
    let (mut broken, group) = edit::group_layers(&project, &[id]).unwrap();
    let place = edit::layer_place(&broken, group).unwrap();
    let child = &mut broken.tracks[place.track].layers[place.index].tracks[0].layers[0];
    (child.start, child.duration) = (t(S), Time::MAX);
    match edit::add_track(&broken, None) {
        Err(EditError::BadValue { id: bad, field, .. }) => assert_eq!((bad, field.as_str()), (id, "duration")),
        other => panic!("expected the overflowing layer to be named, got {other:?}"),
    }
}

#[test]
fn moving_the_anchor_keeps_the_frame_where_it_is() {
    let (project, id) = one_video();
    let mut frame = layer(&project, id).frame.clone();
    frame.width = 0.5;
    frame.aspect = Some(2.0);
    let project = edit::set_layer_frame(&project, id, frame).unwrap();
    let mut motion = layer(&project, id).motion.clone();
    (motion.x, motion.y, motion.scale, motion.rotation, motion.skew_x) = (0.4, 0.3, 1.5, 30.0, 10.0);
    motion.keyframes.insert(LayerProperty::X, vec![key(0, 0.4), key(S, 0.6)]);
    let project = edit::set_layer_motion(&project, id, motion).unwrap();
    let none = SourceAspects::default();
    let corners = |project: &LayerProject, at: i64| engine::layer_render::layer_place(layer(project, id), t(at), [1080.0, 1920.0], &SourceAspects::default()).unwrap().corners;
    let moved = edit::set_layer_anchor(&project, id, [0.0, 1.0], &none).unwrap();
    assert_eq!(layer(&moved, id).motion.anchor, [0.0, 1.0]);
    for at in [0, S] {
        for (a, b) in corners(&project, at).iter().zip(corners(&moved, at)) {
            assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9, "the frame stays at {at}: {a:?} {b:?}");
        }
    }
    // The anchor is now the bottom-left corner of the frame, at x, y (at the start).
    let bottom_left = corners(&moved, 0)[3];
    let m = &layer(&moved, id).motion;
    assert!((bottom_left[0] - m.keyframes[&LayerProperty::X][0].value).abs() < 1e-9 && (bottom_left[1] - m.y).abs() < 1e-9, "{bottom_left:?} {m:?}");
    // A bad anchor is refused by the checks, never kept.
    assert!(edit::set_layer_anchor(&project, id, [f64::NAN, 0.5], &none).is_err());
}

#[test]
fn moving_the_anchor_keeps_a_frame_with_keyframed_turn_and_scale_at_every_keyframe() {
    let (project, id) = one_video();
    let mut frame = layer(&project, id).frame.clone();
    frame.width = 0.5;
    frame.aspect = Some(2.0);
    let project = edit::set_layer_frame(&project, id, frame).unwrap();
    let mut motion = layer(&project, id).motion.clone();
    (motion.x, motion.y) = (0.4, 0.3);
    // Turn and scale move at times X has no keyframe at; Y has none at all.
    motion.keyframes.insert(LayerProperty::X, vec![key(0, 0.4), key(2 * S, 0.6)]);
    motion.keyframes.insert(LayerProperty::Rotation, vec![key(0, 0.0), key(S, 90.0)]);
    motion.keyframes.insert(LayerProperty::Scale, vec![key(S / 2, 1.0), key(3 * S / 2, 2.0)]);
    let project = edit::set_layer_motion(&project, id, motion).unwrap();
    let none = SourceAspects::default();
    let corners = |project: &LayerProject, at: i64| engine::layer_render::layer_place(layer(project, id), t(at), [1080.0, 1920.0], &SourceAspects::default()).unwrap().corners;
    let moved = edit::set_layer_anchor(&project, id, [1.0, 0.0], &none).unwrap();
    for at in [0, S / 2, S, 3 * S / 2, 2 * S] {
        for (a, b) in corners(&project, at).iter().zip(corners(&moved, at)) {
            assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9, "the frame stays at {at}: {a:?} {b:?}");
        }
    }
    let keys = &layer(&moved, id).motion.keyframes;
    let times = |property| keys[&property].iter().map(|key: &Keyframe| key.at).collect::<Vec<_>>();
    let all = vec![t(0), t(S / 2), t(S), t(3 * S / 2), t(2 * S)];
    assert_eq!((times(LayerProperty::X), times(LayerProperty::Y)), (all.clone(), all), "X and Y got a keyframe where the turn and the scale have one");
    // Undo is one step: the first project is untouched.
    assert_eq!(layer(&project, id).motion.anchor, [0.5, 0.5]);
}

#[test]
fn moving_the_anchor_of_a_frame_a_path_turns_is_refused() {
    let (project, id) = one_video();
    let mut motion = layer(&project, id).motion.clone();
    motion.path = Some(serde_json::from_str(r#"{"x":"0","y":"0","rotation":"t*90"}"#).unwrap());
    let project = edit::set_layer_motion(&project, id, motion).unwrap();
    let error = edit::set_layer_anchor(&project, id, [0.0, 0.0], &SourceAspects::default()).unwrap_err().to_string();
    assert!(error.contains("rotation"), "{error}");
    // A path that only moves the frame is fine.
    let mut motion = layer(&project, id).motion.clone();
    motion.path = Some(serde_json::from_str(r#"{"x":"t","y":"0"}"#).unwrap());
    let project = edit::set_layer_motion(&project, id, motion).unwrap();
    assert!(edit::set_layer_anchor(&project, id, [0.0, 0.0], &SourceAspects::default()).is_ok());
}

#[test]
fn content_pushes_the_frame_by_default_on_text_and_subtitle_layers_only() {
    let (project, video) = one_video();
    assert!(!layer(&project, video).frame.auto_size);
    let (project, text) = edit::add_layer(&project, LayerKind::Text, None, 0, t(6 * S), t(S)).unwrap();
    let (project, sticker) = edit::add_layer(&project, LayerKind::Sticker, None, 0, t(10 * S), t(S)).unwrap();
    assert!(layer(&project, text).frame.auto_size && !layer(&project, sticker).frame.auto_size);
    // A group cannot have it.
    let (grouped, group) = edit::group_layers(&project, &[sticker]).unwrap();
    let pushed = LayerFrame { auto_size: true, ..LayerFrame::default() };
    assert!(matches!(edit::set_layer_frame(&grouped, group, pushed.clone()), Err(EditError::Invalid(_))), "a group refuses it");
    assert!(edit::set_layer_frame(&project, video, pushed).is_ok(), "a video layer takes it");
}

/// A lock set on a layer is checked as a lock on a clip was (the editor and MCP now set it on the
/// layer): an existing motion track of the layer's source, a zoom in range, a planar track for a
/// lock in perspective; a lock takes the place of a follow, and clearing it leaves none.
#[test]
fn a_layer_lock_is_checked_against_the_motion_tracks() {
    let (mut project, id) = one_video();
    let lock = engine::TrackLock::new(7, Time::ZERO);
    let refused = |result: Result<LayerProject, EditError>| matches!(result, Err(EditError::Invalid(errors)) if errors.iter().any(|e| matches!(e, engine::layer::LayerError::Layer { field, .. } if field == "motion.lock")));
    assert!(refused(edit::set_layer_lock(&project, id, Some(lock))), "no motion track 7 yet");
    project.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 7, media_path: "b.mp4".into(), aspect: 1.0, samples: Vec::new() });
    assert!(refused(edit::set_layer_lock(&project, id, Some(lock))), "the track is of another file");
    project.motion_tracks[0].media_path = "a.mp4".into();
    assert!(refused(edit::set_layer_lock(&project, id, Some(engine::TrackLock { zoom: 50.0, ..lock }))), "zoom out of range");
    assert!(refused(edit::set_layer_lock(&project, id, Some(engine::TrackLock { perspective: true, ..lock }))), "not a planar track");
    let locked = edit::set_layer_lock(&project, id, Some(lock)).expect("a valid lock");
    assert_eq!(layer(&locked, id).motion.lock, Some(lock));
    let cleared = edit::set_layer_lock(&locked, id, None).unwrap();
    assert_eq!(layer(&cleared, id).motion.lock, None);
}

/// Laying layers out on beats moves and trims each, and drops the transitions between them as the
/// flat arrangement dropped those between its clips.
#[test]
fn arranging_layers_on_beats_drops_their_transitions() {
    let (project, first) = one_video();
    let (mut project, second) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, 3 * S), None).unwrap();
    project.tracks[0].transitions.push(LayerTransition { after_layer: first, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    let beats: Vec<Time> = (0..10).map(|i| t(i * 2 * S)).collect();
    let arranged = edit::arrange_layers_on_beats(&project, &[first, second], &beats, 1).expect("arranged");
    assert!(arranged.tracks[0].transitions.is_empty());
    assert_eq!((layer(&arranged, first).start, layer(&arranged, first).duration), (t(2 * S), t(2 * S)));
    assert_eq!((layer(&arranged, second).start, layer(&arranged, second).duration), (t(4 * S), t(2 * S)));
}

/// The timeline edits of a clip run on its layer (phase 9): a layer of one clip that fills it
/// follows its clip. A move keeps its keyframes on the layer, a start trim shifts them so they keep
/// their place on the project, a cut makes a second layer that takes the transition after the
/// first, and deleting the clip deletes the layer with its transitions.
#[test]
fn a_layer_of_one_clip_follows_the_timeline_edits_of_its_clip() {
    let (project, first) = one_video();
    let (project, second) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, 3 * S), None).unwrap();
    let mut project = edit::set_layer_keyframe(&project, first, LayerProperty::X, t(2 * S), 0.25, None).unwrap();
    project.tracks[0].transitions.push(LayerTransition { after_layer: first, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    let target = ClipKey { layer: first, clip: 0 };

    let trimmed = edit::change_clip_flat(&project, target, |p, k| engine::trim_start(p, k, t(2 * S))).expect("a start trim");
    let trimmed_layer = layer(&trimmed, first);
    assert_eq!((trimmed_layer.start, trimmed_layer.duration), (t(2 * S), t(3 * S)), "the layer follows its clip");
    assert_eq!(trimmed_layer.motion.keyframes[&LayerProperty::X][0].at, t(S), "the keyframe keeps its place on the project");
    assert_eq!(trimmed_layer.clips[0].clip.source_in, t(3 * S));
    assert_eq!(trimmed.tracks[0].transitions.len(), 1, "the transition after it stays");

    let cut = edit::change_clip_flat(&project, target, |p, k| engine::split_clip(p, k, t(3 * S))).expect("a cut");
    assert_eq!(cut.tracks[0].layers.len(), 3, "the cut makes a layer");
    let right = cut.tracks[0].layers[1].clone();
    assert_ne!(right.id, first);
    assert_eq!((right.start, right.duration, right.clips[0].clip.start), (t(3 * S), t(2 * S), Time::ZERO));
    assert_eq!(right.motion.keyframes[&LayerProperty::X][0].at, Time::ZERO, "the right part's keyframe keeps its place");
    assert_eq!(cut.tracks[0].transitions.iter().map(|tr| tr.after_layer).collect::<Vec<_>>(), vec![right.id], "the right part takes the transition after the layer");

    let deleted = edit::change_clip_flat(&project, ClipKey { layer: second, clip: 0 }, engine::delete_clip).expect("a delete");
    assert!(edit::find_layer(&deleted, second).is_none(), "deleting its clip deletes the layer");
    assert!(deleted.tracks[0].transitions.is_empty(), "with its transitions");
}

/// A clip of a layer of several clips moved on its row stays in its layer, which grows to hold it
/// (at the start, what is inside keeps its place on the project); the next layer on the row gives
/// the room the flat timeline gave; a cut keeps both pieces in the layer with the content.
#[test]
fn a_clip_of_a_layer_of_several_clips_moves_and_cuts_within_its_layer() {
    let (project, id) = one_video();
    let project = edit::add_clip(&project, id, clip("a.mp4", 4 * S, 0, S)).unwrap();
    let (project, _next) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 7 * S, 0, S), None).unwrap();
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::X, t(S), 0.25, None).unwrap();
    let mut content = layer(&project, id).clips[1].content.clone();
    content.zoom = 2.0;
    let project = edit::set_clip_content(&project, ClipKey { layer: id, clip: 1 }, content).unwrap();
    let second = ClipKey { layer: id, clip: 1 };

    // The second clip (project 5 s..6 s) to 0 s: before the layer, which now starts there.
    let moved = edit::change_clip_flat(&project, second, |p, k| engine::move_clip(p, k, k.track, Time::ZERO)).expect("a move");
    let grown = layer(&moved, id);
    assert_eq!((grown.start, grown.duration), (Time::ZERO, t(6 * S)));
    assert_eq!(grown.clips.iter().map(|held| (held.clip.start, held.content.zoom)).collect::<Vec<_>>(), vec![(Time::ZERO, 2.0), (t(S), 1.0)], "the clips in order, each with its content");
    assert_eq!(grown.motion.keyframes[&LayerProperty::X][0].at, t(2 * S), "the keyframe keeps its place on the project");

    // Past the next layer (7 s..8 s): the flat timeline puts the clip after it, but its layer
    // would then hold the next layer's time, so the move is refused.
    let past = edit::change_clip_flat(&project, second, |p, k| engine::move_clip(p, k, k.track, t(7 * S + 2 * S / 5)));
    assert!(matches!(past, Err(EditError::Overlap { .. })), "{past:?}");

    let cut = edit::change_clip_flat(&project, second, |p, k| engine::split_clip(p, k, t(11 * S / 2))).expect("a cut");
    let pieces = &layer(&cut, id).clips;
    assert_eq!(pieces.len(), 3);
    assert_eq!((pieces[2].clip.start, pieces[2].content.zoom), (t(9 * S / 2), 2.0), "the right piece keeps the content");
}

/// A flat edit of the place of a clip (placement, a keyframe of x) run on its layer writes onto
/// the motion of the layer, as the flat view's write-back did, and keeps what the view leaves out
/// (a skew); the subtitle style of a track goes on its subtitle layers.
#[test]
fn the_place_of_a_clip_set_on_its_layer_goes_to_the_layer_motion() {
    let (project, id) = one_video();
    let mut motion = layer(&project, id).motion.clone();
    motion.skew_x = 12.0;
    let project = edit::set_layer_motion(&project, id, motion).unwrap();
    let target = ClipKey { layer: id, clip: 0 };
    let placement = engine::ClipPlacement { x: 0.1, y: 0.2, width: 0.5 };
    let placed = edit::change_clip_flat(&project, target, |p, k| engine::set_placement(p, k, Some(placement))).expect("a placement");
    let moved = &layer(&placed, id).motion;
    assert_eq!((moved.x, moved.y, moved.scale, moved.skew_x), (0.35, 0.45, 0.5, 12.0), "the anchor (the middle) lands where the placement puts it");
    assert!(layer(&placed, id).clips[0].clip.placement.is_none(), "the clip keeps no place of its own");
    let keyed = edit::change_clip_flat(&placed, target, |p, k| engine::set_keyframe(p, k, &engine::KeyframeTarget::Property(engine::ClipProperty::X), t(S), 0.3, None)).expect("a keyframe");
    assert_eq!(layer(&keyed, id).motion.keyframes[&LayerProperty::X][0].value, 0.3 + 0.5 * 0.5, "a keyframe of the left edge is one of the anchor");

    let (mut text, cue) = edit::add_clip_layer(&empty(), LayerKind::Text, None, 0, engine::edit::text_clip(Time::ZERO, t(S), engine::TextContent::new("a", 40.0)), None).unwrap();
    let made = edit::walk_mut(&mut text.tracks, cue).unwrap();
    (made.kind, made.subtitle) = (LayerKind::Subtitle, Some(engine::SubtitleTrack { style: None }));
    let styled = edit::set_track_subtitle(&text, None, 0, Some(engine::SubtitleTrack { style: Some("bold".into()) })).unwrap();
    assert_eq!(layer(&styled, cue).subtitle.as_ref().and_then(|s| s.style.as_deref()), Some("bold"));
}

// ---------------------------------------------------------------------------------------------
// Review of the clip edits run on a layer (`change_clip_flat`).

/// Three layers P, L, X side by side on one track, each one clip that fills it: P 0..2 s, L 2..4 s,
/// X 4..6 s, all of `a.mp4`.
fn three_in_a_row() -> (LayerProject, LayerId, LayerId, LayerId) {
    let (project, p) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, 0, 2 * S), None).unwrap();
    let (project, l) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("a.mp4", 2 * S, 0, 2 * S), None).unwrap();
    let (project, x) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("a.mp4", 4 * S, 0, 2 * S), None).unwrap();
    (project, p, l, x)
}

#[test]
fn a_layer_moved_past_its_neighbour_takes_the_transition_before_it_away() {
    let (mut project, p, l, x) = three_in_a_row();
    project.tracks[0].transitions.push(LayerTransition { after_layer: p, package: "fade".into(), duration: t(S / 2), params: Default::default() });
    let moved = edit::change_clip_flat(&project, ClipKey { layer: l, clip: 0 }, |pr, k| engine::move_clip(pr, k, k.track, t(6 * S))).expect("a move");
    assert_eq!(moved.tracks[0].layers.iter().map(|layer| layer.id).collect::<Vec<_>>(), vec![p, x, l]);
    assert!(moved.tracks[0].transitions.is_empty(), "the transition P->L does not become P->X: {:?}", moved.tracks[0].transitions);
}

#[test]
fn a_clip_edit_that_removes_the_layer_still_moves_its_neighbours() {
    let (project, _p, l, x) = three_in_a_row();
    // A flat edit that deletes the clip and moves the clip after it 1 s later.
    let removed = edit::change_clip_flat(&project, ClipKey { layer: l, clip: 0 }, |pr, k| {
        let mut next = engine::delete_clip(pr, k)?;
        let later = next.tracks[0].clips.iter_mut().find(|c| c.start == t(4 * S)).unwrap();
        later.start = t(5 * S);
        Ok(next)
    })
    .expect("a delete");
    assert!(edit::find_layer(&removed, l).is_none());
    assert_eq!(layer(&removed, x).start, t(5 * S), "the ripple of the edit is kept");
}

#[test]
fn a_one_clip_layer_lengthened_inside_a_group_grows_the_group() {
    let (project, id) = one_video();
    let (project, group) = edit::group_layers(&project, &[id]).unwrap();
    let longer = edit::change_clip_flat(&project, ClipKey { layer: id, clip: 0 }, |pr, k| engine::trim_end(pr, k, t(7 * S))).expect("a longer clip");
    assert_eq!(layer(&longer, id).duration, t(6 * S));
    assert_eq!((layer(&longer, group).start, layer(&longer, group).duration), (t(S), t(6 * S)), "the group grows to hold it");
}

#[test]
fn a_layer_of_several_clips_grown_past_its_end_pushes_the_next_layer() {
    // Layer 1..7 s with clips 1..5 s and 5..7 s; the next layer 8..9 s.
    let (project, id) = one_video();
    let project = edit::add_clip(&project, id, clip("b.mp4", 4 * S, 0, 2 * S)).unwrap();
    let (project, next) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("c.mp4", 8 * S, 0, S), None).unwrap();
    let longer = edit::change_clip_flat(&project, ClipKey { layer: id, clip: 1 }, |pr, k| engine::trim_end(pr, k, t(15 * S / 2))).expect("a longer clip");
    assert_eq!(layer(&longer, id).duration, t(13 * S / 2), "the layer grows to hold its clip");
    assert_eq!(layer(&longer, next).start, t(17 * S / 2), "the next layer moves by as much (decision 12)");
}

#[test]
fn cutting_a_one_clip_layer_with_a_slot_keeps_the_slot_on_the_layer_only() {
    // The clip (1..3 s) does not fill its layer (1..5 s).
    let (project, id) = one_video();
    let mut project = edit::trim_layer(&project, id, Edge::End, t(3 * S)).unwrap();
    let wide = edit::walk_mut(&mut project.tracks, id).unwrap();
    wide.duration = t(4 * S);
    wide.slot = Some(engine::ClipSlot { index: 1, kind: engine::SlotKind::Video, label_key: None });
    let cut = edit::change_clip_flat(&project, ClipKey { layer: id, clip: 0 }, |pr, k| engine::split_clip(pr, k, t(2 * S))).expect("a cut");
    let after = layer(&cut, id);
    assert_eq!(after.clips.len(), 2);
    assert!(after.slot.is_some(), "the slot stays on the layer");
    assert!(after.clips.iter().all(|held| held.clip.slot.is_none()), "and is not copied onto its clips");
}

#[test]
fn the_empty_tail_of_a_layer_of_several_clips_is_no_room_for_a_clip_moved_there() {
    // Layer 0..6 s whose clips end at 4 s; a one-clip layer at 8..9 s moved to 4.5 s.
    let (project, wide) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, 0, 2 * S), None).unwrap();
    let project = edit::add_clip(&project, wide, clip("b.mp4", 2 * S, 0, 2 * S)).unwrap();
    let mut project = project;
    edit::walk_mut(&mut project.tracks, wide).unwrap().duration = t(6 * S);
    let (project, small) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("c.mp4", 8 * S, 0, S), None).unwrap();
    let moved = edit::change_clip_flat(&project, ClipKey { layer: small, clip: 0 }, |pr, k| engine::move_clip(pr, k, k.track, t(9 * S / 2))).expect("the flat move finds room");
    assert!(layer(&moved, small).start >= t(6 * S), "the clip lands past the whole layer, not in its tail");
}

#[test]
fn cutting_the_one_cue_of_a_subtitle_layer_keeps_both_cues_in_it() {
    let (mut project, id) = edit::add_clip_layer(&empty(), LayerKind::Text, None, 0, engine::edit::text_clip(Time::ZERO, t(2 * S), engine::TextContent::new("a", 40.0)), None).unwrap();
    let made = edit::walk_mut(&mut project.tracks, id).unwrap();
    (made.kind, made.subtitle) = (LayerKind::Subtitle, Some(engine::SubtitleTrack { style: None }));
    let cut = edit::change_clip_flat(&project, ClipKey { layer: id, clip: 0 }, |pr, k| engine::split_clip(pr, k, t(S))).expect("a cut");
    assert_eq!(cut.tracks[0].layers.len(), 1, "no second subtitle layer");
    assert_eq!(layer(&cut, id).clips.len(), 2);
}

#[test]
fn a_sound_clip_edit_that_adds_a_track_is_refused() {
    let (project, track) = edit::add_audio_track(&empty()).unwrap();
    let project = edit::add_audio_clip(&project, track, clip("a.wav", 0, 0, S)).unwrap();
    let result = edit::change_audio_clip_flat(&project, edit::AudioClipKey { track, clip: 0 }, |pr, _| {
        let mut next = pr.clone();
        next.tracks.push(next.tracks[0].clone());
        Ok(next)
    });
    assert!(matches!(result, Err(EditError::ViewEdit { .. })), "{result:?}");
}

#[test]
fn a_start_trim_leaves_no_keyframe_before_the_layer() {
    // Layer 1..5 s, keyframes of x at 0 s (0.0) and 2 s (1.0); the start moves to 2 s.
    let (project, id) = one_video();
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::X, t(0), 0.0, None).unwrap();
    let project = edit::set_layer_keyframe(&project, id, LayerProperty::X, t(2 * S), 1.0, None).unwrap();
    let trimmed = edit::change_clip_flat(&project, ClipKey { layer: id, clip: 0 }, |pr, k| engine::trim_start(pr, k, t(2 * S))).expect("a start trim");
    let keys = &layer(&trimmed, id).motion.keyframes[&LayerProperty::X];
    assert_eq!(keys.iter().map(|k| (k.at, k.value)).collect::<Vec<_>>(), vec![(Time::ZERO, 0.5), (t(S), 1.0)], "the key before the start becomes the value at the start");
}

/// Every flat command the timeline and the inspector run through `change_clip_flat` leaves no clip
/// without a place (each output clip comes from a clip of the row).
#[test]
fn every_clip_command_run_on_a_layer_leaves_no_stray_clip() {
    let (project, l) = one_video();
    let (project, _next) = edit::add_clip_layer(&project, LayerKind::Video, None, 0, clip("b.mp4", 8 * S, 0, S), None).unwrap();
    let key = ClipKey { layer: l, clip: 0 };
    type Command = Box<dyn Fn(&engine::Project, engine::ClipKey) -> Result<engine::Project, engine::EditError>>;
    let commands: Vec<(&str, Command)> = vec![
        ("move", Box::new(|p, k| engine::move_clip(p, k, k.track, t(3 * S / 2)))),
        ("trim start", Box::new(|p, k| engine::trim_start(p, k, t(2 * S)))),
        ("trim end", Box::new(|p, k| engine::trim_end(p, k, t(6 * S)))),
        ("split", Box::new(|p, k| engine::split_clip(p, k, t(3 * S)))),
        ("freeze", Box::new(|p, k| engine::freeze_frame(p, k, t(3 * S), t(S / 2)))),
        ("delete", Box::new(engine::delete_clip)),
        ("speed", Box::new(|p, k| engine::set_speed(p, k, 2.0))),
        ("placement", Box::new(|p, k| engine::set_placement(p, k, Some(engine::ClipPlacement { x: 0.1, y: 0.1, width: 0.5 })))),
    ];
    for (name, command) in commands {
        match edit::change_clip_flat(&project, key, command) {
            Ok(_) => {}
            Err(EditError::ViewEdit { problem }) => panic!("{name}: {problem}"),
            Err(error) => panic!("{name} refused: {error:?}"),
        }
    }
}

/// The corners on the output of layer `id`, at the top of the project or in a group that is its
/// parent's frame, with its follow, `at` ticks from the start of the layer.
fn followed_corners(project: &LayerProject, id: LayerId, at: Time) -> [[f64; 2]; 4] {
    let scene = engine::layer_render::LayerScene::new(project.clone(), SourceAspects::default());
    let target = layer(project, id);
    let parent = [f64::from(project.output.width), f64::from(project.output.height)];
    let place = scene.layer_place(target, at, parent).unwrap();
    let map = engine::layer_render::frame_map(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]).unwrap();
    let group_start = edit::layer_place(project, id).and_then(|place| place.parent).map_or(Time::ZERO, |group| layer(project, group).start);
    scene.tracked_corners(target, Some(0), place.corners, &map, group_start.saturating_add(target.start).saturating_add(at)).unwrap()
}

#[test]
fn baking_a_follow_that_stretches_the_frame_is_refused() {
    // The object turns; a sticker follows it inside a skewed group, so on the frame of the group
    // the turn of the output is a turn and a skew of the sticker.
    const A: f64 = 9.0 / 16.0;
    let quad = |x: f64, y: f64, w: f64, h: f64| [[x, y], [x + w, y], [x + w, y + h / A], [x, y + h / A]];
    let (project, video) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, 0, 2 * S), None).unwrap();
    let samples = vec![engine::TrackSample::from_quad(Time::ZERO, quad(0.3, 0.3, 0.2, 0.2), A, 1.0, false), engine::TrackSample::from_quad(t(2 * S), quad(0.3, 0.3, 0.2, 0.2), A, 1.0, false)];
    let mut samples = samples;
    samples[1].angle = 45.0;
    let mut project = project;
    project.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 1, media_path: "a.mp4".into(), aspect: A, samples });
    let (project, track) = edit::add_track(&project, None).unwrap();
    let (project, sticker) = edit::add_clip_layer(&project, LayerKind::Sticker, None, track, clip("s.png", 0, 0, 2 * S), Some(1.0)).unwrap();
    let (project, group) = edit::group_layers(&project, &[sticker]).unwrap();
    let mut motion = layer(&project, group).motion.clone();
    motion.skew_x = 30.0;
    let project = edit::set_layer_motion(&project, group, motion).unwrap();
    let link = engine::TrackLink { track_id: 1, anchor_source_time: Time::ZERO, follow_scale: true, follow_rotation: true, smooth: 0.0 };
    let follow = engine::layer::LayerFollow { link, ref_layer: video, ref_clip: 0, offset: [0.0, 0.0], follow_distance_scale: false, perspective: false };
    let project = edit::set_layer_follow(&project, sticker, Some(follow)).unwrap();
    let scene = engine::layer_render::LayerScene::new(project.clone(), SourceAspects::default());
    assert!(engine::layer_render::follow_pose(&scene, sticker, Time::ZERO).is_ok(), "nothing moves yet");
    let error = edit::bake_layer_follow(&project, sticker, |at| engine::layer_render::follow_pose(&scene, sticker, at)).expect_err("a turn inside a skewed group skews the sticker");
    assert!(matches!(error, EditError::BakeDistorts { id, .. } if id == sticker), "{error:?}");
}

#[test]
fn baking_a_follow_keeps_the_frame_where_the_follow_put_it() {
    // A video of a.mp4 whose object moves right and grows; a sticker in a group follows it, with
    // its anchor off the middle, a skew and an effect of its own.
    const A: f64 = 9.0 / 16.0;
    let square = |x: f64, y: f64, size: f64| [[x, y], [x + size, y], [x + size, y + size / A], [x, y + size / A]];
    let (project, video) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, 0, 2 * S), None).unwrap();
    let samples = vec![engine::TrackSample::from_quad(Time::ZERO, square(0.3, 0.3, 0.2), A, 1.0, false), engine::TrackSample::from_quad(t(2 * S), square(0.5, 0.4, 0.3), A, 1.0, false)];
    let mut project = project;
    project.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 1, media_path: "a.mp4".into(), aspect: A, samples });
    let (project, track) = edit::add_track(&project, None).unwrap();
    let (project, sticker) = edit::add_clip_layer(&project, LayerKind::Sticker, None, track, clip("s.png", 0, 0, 2 * S), Some(1.0)).unwrap();
    let mut motion = layer(&project, sticker).motion.clone();
    (motion.x, motion.y, motion.anchor, motion.skew_x) = (0.3, 0.35, [0.0, 0.25], 10.0);
    let project = edit::set_layer_motion(&project, sticker, motion).unwrap();
    let effect: engine::Effect = serde_json::from_value(serde_json::json!({ "package": "blur" })).unwrap();
    let project = edit::set_layer_effects(&project, sticker, vec![effect]).unwrap();
    let (project, group) = edit::group_layers(&project, &[sticker]).unwrap();
    let link = engine::TrackLink { track_id: 1, anchor_source_time: Time::ZERO, follow_scale: true, follow_rotation: false, smooth: 0.0 };
    let follow = engine::layer::LayerFollow { link, ref_layer: video, ref_clip: 0, offset: [0.0, 0.0], follow_distance_scale: false, perspective: false };
    let project = edit::set_layer_follow(&project, sticker, Some(follow)).unwrap();
    let scene = engine::layer_render::LayerScene::new(project.clone(), SourceAspects::default());
    let baked = edit::bake_layer_follow(&project, sticker, |at| engine::layer_render::follow_pose(&scene, sticker, at)).unwrap();
    let (before, after) = (layer(&project, sticker), layer(&baked, sticker));
    assert!(after.motion.follow.is_none() && after.motion.keyframes.contains_key(&LayerProperty::Scale));
    assert_eq!((after.motion.anchor, after.motion.skew_x, &after.effects, &after.frame), (before.motion.anchor, before.motion.skew_x, &before.effects, &before.frame));
    assert_ne!(followed_corners(&project, sticker, Time::ZERO), followed_corners(&project, sticker, t(59 * S / 30)), "the follow moves the sticker");
    assert!(edit::layer_place(&baked, sticker).is_some_and(|place| place.parent == Some(group)));
    for frame in [0, 15, 30, 59] {
        let at = t(frame * S / 30);
        let (want, got) = (followed_corners(&project, sticker, at), followed_corners(&baked, sticker, at));
        for (w, g) in want.iter().zip(&got) {
            assert!((w[0] - g[0]).abs() < 1e-6 && (w[1] - g[1]).abs() < 1e-6, "frame {frame}: {got:?} != {want:?}");
        }
    }
}
