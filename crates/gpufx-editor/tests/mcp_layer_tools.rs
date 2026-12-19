//! The layer tools (layer model phase 6): each changes the layer project as the layer command
//! does, layers are named by durable ids, clips by `{layer, clip}`, tracks by `{parent, index}`,
//! and the refusals carry the codes of the spec.

#[path = "mcp_common/mod.rs"]
mod common;

use common::*;
use engine::layer::{LayerId, LayerKind, LayerProject, LayerProperty};
use engine::layer_edit::find_layer;
use gpufx_editor::mcp::session::FileSession;
use serde_json::{json, Value};

const SECOND: i64 = 90_000;

fn ok(session: &mut FileSession, tool: &str, mut arguments: Value) -> Value {
    arguments["expected_revision"] = json!(revision_of(session));
    call(session, tool, arguments.clone()).unwrap_or_else(|error| panic!("{tool} {arguments}: {error:?}"))
}

fn refused(session: &mut FileSession, tool: &str, mut arguments: Value) -> String {
    arguments["expected_revision"] = json!(revision_of(session));
    call(session, tool, arguments.clone()).expect_err(&format!("{tool} {arguments} must fail")).code
}

/// One second of 16-bit mono silence at 48 kHz.
fn write_silence(path: &std::path::Path) {
    let samples = 48_000u32;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + samples * 2).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&96_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(samples * 2).to_le_bytes());
    wav.resize(wav.len() + samples as usize * 2, 0);
    std::fs::write(path, wav).unwrap();
}

fn revision_of(session: &mut FileSession) -> u64 {
    revision(&call(session, "session_status", json!({})).unwrap())
}

fn layer(project: &LayerProject, id: u64) -> engine::layer::Layer {
    find_layer(project, LayerId(id)).unwrap_or_else(|| panic!("layer {id}")).clone()
}

/// A video layer of clip a from 0 to 4 s on a new track; answers its id.
fn video_layer(session: &mut FileSession) -> u64 {
    let (a, _) = clip_paths();
    let track = ok(session, "track_add", json!({"kind": "video"}));
    let added = ok(session, "clip_add", json!({"track": track["track"], "source": a, "start": 0, "duration": 4 * SECOND}));
    assert_eq!(added["clip"]["clip"], json!(0), "{added}");
    added["clip"]["layer"].as_u64().expect("a layer id")
}

#[test]
fn project_get_gives_the_layer_tree_and_ids_last_through_save_and_open() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    let group = ok(&mut session, "layer_group", json!({"layers": [video]}))["layer"].as_u64().unwrap();
    let got = call(&mut session, "project_get", json!({})).unwrap();
    assert_eq!(got["project"]["version"], json!(2));
    assert_eq!(got["project"]["tracks"][0]["layers"][0]["id"], json!(group));
    assert_eq!(got["project"]["tracks"][0]["layers"][0]["tracks"][0]["layers"][0]["id"], json!(video));
    let dir = scratch("layer-ids");
    let file = dir.join("p.json");
    call(&mut session, "project_save", json!({"path": file})).unwrap();
    let before = layers_of(&mut session);
    drop(session);
    let mut reopened = FileSession::with_roots(vec![packages_root()]);
    call(&mut reopened, "project_open", json!({"path": file})).unwrap();
    assert_eq!(layers_of(&mut reopened), before, "ids and groups come back");
}

#[test]
fn layer_add_remove_and_move_name_layers_and_tracks() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let added = ok(&mut session, "layer_add", json!({"kind": "group", "start": 0, "duration": 6 * SECOND, "name": "Box"}));
    let group = added["layer"].as_u64().unwrap();
    assert_eq!(added["track"], json!({"parent": null, "index": 0}));
    let inner = ok(&mut session, "layer_add", json!({"kind": "sticker", "parent": group, "start": SECOND, "duration": SECOND}));
    assert_eq!(inner["track"], json!({"parent": group, "index": 0}));
    let inner = inner["layer"].as_u64().unwrap();
    let layers = layers_of(&mut session);
    assert_eq!(layer(&layers, group).name.as_deref(), Some("Box"));
    assert_eq!(engine::layer_edit::layer_place(&layers, LayerId(inner)).unwrap().parent, Some(LayerId(group)));
    // Out of the group onto a new top track, then later in time.
    ok(&mut session, "track_add", json!({"kind": "sticker"}));
    ok(&mut session, "layer_move", json!({"layer": inner, "track": 1, "start": 2 * SECOND}));
    let layers = layers_of(&mut session);
    let place = engine::layer_edit::layer_place(&layers, LayerId(inner)).unwrap();
    assert_eq!((place.parent, place.track), (None, 1));
    assert_eq!(layer(&layers, inner).start.ticks(), 2 * SECOND);
    assert_eq!(refused(&mut session, "layer_move", json!({"layer": group, "parent": group, "track": 0})), "group_refused", "a group into itself");
    ok(&mut session, "layer_remove", json!({"layer": inner}));
    assert!(find_layer(&layers_of(&mut session), LayerId(inner)).is_none());
    assert_eq!(refused(&mut session, "layer_remove", json!({"layer": inner})), "layer_not_found");
    assert_eq!(refused(&mut session, "layer_add", json!({"kind": "video", "parent": 999, "start": 0, "duration": SECOND})), "layer_not_found");
}

#[test]
fn a_clip_goes_only_into_a_layer_of_its_kind_and_groups_nest_at_most_eight_deep() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    // A video layer holds clips, not tracks.
    assert_eq!(refused(&mut session, "layer_add", json!({"kind": "sticker", "parent": video, "start": 0, "duration": SECOND})), "wrong_layer_kind");
    let mut innermost = video;
    for _ in 0..engine::layer::MAX_GROUP_DEPTH {
        innermost = ok(&mut session, "layer_group", json!({"layers": [innermost]}))["layer"].as_u64().unwrap();
    }
    assert_eq!(refused(&mut session, "layer_group", json!({"layers": [innermost]})), "group_too_deep");
}

#[test]
fn group_and_ungroup_keep_the_layers() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    let group = ok(&mut session, "layer_group", json!({"layers": [video]}))["layer"].as_u64().unwrap();
    assert!(layer(&layers_of(&mut session), group).kind == LayerKind::Group);
    ok(&mut session, "layer_set_transform", json!({"layer": group, "opacity": 0.5}));
    ok(&mut session, "layer_ungroup", json!({"layer": group}));
    let layers = layers_of(&mut session);
    assert!(find_layer(&layers, LayerId(group)).is_none());
    assert_eq!(layer(&layers, video).motion.opacity, 0.5, "the group's opacity goes into its layers");
    let again = ok(&mut session, "layer_group", json!({"layers": [video]}))["layer"].as_u64().unwrap();
    ok(&mut session, "layer_set_transform", json!({"layer": again, "skew_x": 10.0}));
    assert_eq!(refused(&mut session, "layer_ungroup", json!({"layer": again})), "group_refused", "a skewed group cannot fold into its layers");
}

#[test]
fn frame_transform_and_keyframes_of_a_layer() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    ok(&mut session, "layer_set_frame", json!({"layer": video, "width": 0.5, "aspect": 1.0}));
    ok(&mut session, "layer_set_transform", json!({"layer": video, "x": 0.25, "y": 0.75, "scale": 1.5, "rotation": 30.0, "skew_y": -5.0, "anchor": [0.0, 0.0]}));
    let held = layer(&layers_of(&mut session), video);
    assert_eq!((held.frame.width, held.frame.aspect), (0.5, Some(1.0)));
    assert_eq!((held.motion.x, held.motion.y, held.motion.scale, held.motion.rotation, held.motion.skew_y, held.motion.anchor), (0.25, 0.75, 1.5, 30.0, -5.0, [0.0, 0.0]));
    ok(&mut session, "layer_set_frame", json!({"layer": video, "aspect": null}));
    assert_eq!(layer(&layers_of(&mut session), video).frame.aspect, None, "null takes the shape of the parent");
    ok(&mut session, "layer_keyframe_set", json!({"layer": video, "property": "skew_x", "at": SECOND, "value": 12.0, "easing": "ease_in"}));
    assert_eq!(layer(&layers_of(&mut session), video).motion.keyframes[&LayerProperty::SkewX][0].value, 12.0);
    assert_eq!(refused(&mut session, "layer_keyframe_set", json!({"layer": video, "property": "x", "at": 40 * SECOND, "value": 0.5})), "outside_layer");
    ok(&mut session, "layer_keyframe_remove", json!({"layer": video, "property": "skew_x", "at": SECOND}));
    assert!(!layer(&layers_of(&mut session), video).motion.keyframes.contains_key(&LayerProperty::SkewX));
    assert_eq!(refused(&mut session, "layer_keyframe_remove", json!({"layer": video, "property": "skew_x", "at": SECOND})), "keyframe_not_found");
}

#[test]
fn a_new_anchor_keeps_the_frame_on_screen_and_content_may_push_the_frame() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    ok(&mut session, "layer_set_frame", json!({"layer": video, "width": 0.5}));
    // The bottom-right corner as anchor: x, y move to it, the frame stays.
    ok(&mut session, "layer_set_transform", json!({"layer": video, "anchor": [1.0, 1.0]}));
    let held = layer(&layers_of(&mut session), video);
    assert_eq!(held.motion.anchor, [1.0, 1.0]);
    assert!((held.motion.x - 0.75).abs() < 1e-9 && (held.motion.y - 0.75).abs() < 1e-9, "{:?}", held.motion);
    // Content pushes the frame of a video layer; a group refuses it.
    ok(&mut session, "layer_set_frame", json!({"layer": video, "auto_size": true}));
    assert!(layer(&layers_of(&mut session), video).frame.auto_size);
    let group = ok(&mut session, "layer_group", json!({"layers": [video]}))["layer"].as_u64().unwrap();
    assert_eq!(refused(&mut session, "layer_set_frame", json!({"layer": group, "auto_size": true})), "invalid_project");
}

#[test]
fn layer_set_path_takes_the_frame_equations_and_refuses_a_bad_one() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    ok(&mut session, "layer_set_path", json!({"layer": video, "x": "0.1*sin(tau*p)", "anchor_x": "p", "scale_y": "1+0.5*p", "skew_x": "10*p"}));
    let path = layer(&layers_of(&mut session), video).motion.path.expect("a path");
    assert_eq!((path.anchor_x.as_deref(), path.scale_y.as_deref(), path.skew_x.as_deref()), (Some("p"), Some("1+0.5*p"), Some("10*p")));
    assert_eq!(refused(&mut session, "layer_set_path", json!({"layer": video, "scale_x": "1+"})), "invalid_expression");
    assert_eq!(refused(&mut session, "layer_set_path", json!({"layer": video, "remove": true, "x": "t"})), "invalid_params");
    ok(&mut session, "layer_set_path", json!({"layer": video, "remove": true}));
    assert!(layer(&layers_of(&mut session), video).motion.path.is_none());
}

#[test]
fn a_layer_follows_a_motion_track_through_a_clip_of_another_layer() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    let sticker = ok(&mut session, "layer_add", json!({"kind": "sticker", "start": 0, "duration": 4 * SECOND}))["layer"].as_u64().unwrap();
    let started = ok(&mut session, "track_set_sample", json!({"clip": {"layer": video, "clip": 0}, "source_time": 0, "cx": 0.25, "cy": 0.5, "w": 0.1, "h": 0.1}));
    let id = started["track_id"].as_u64().unwrap();
    ok(&mut session, "layer_follow_set", json!({"layer": sticker, "track_id": id, "ref_layer": video}));
    let follow = layer(&layers_of(&mut session), sticker).motion.follow.expect("follows");
    assert_eq!((follow.link.track_id, follow.ref_layer, follow.ref_clip), (id as u32, LayerId(video), 0));
    ok(&mut session, "layer_follow_clear", json!({"layer": sticker}));
    assert!(layer(&layers_of(&mut session), sticker).motion.follow.is_none());
}

#[test]
fn clip_set_content_and_content_keyframes_change_the_clip_in_its_frame() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    let clip = json!({"layer": video, "clip": 0});
    ok(&mut session, "clip_set_content", json!({"clip": clip, "fit": "cover", "pan": [0.4, 0.6], "zoom": 1.5, "rotation": 10.0, "crop": {"left": 0.1, "top": 0.0, "right": 0.9, "bottom": 1.0}}));
    let content = layer(&layers_of(&mut session), video).clips[0].content.clone();
    assert_eq!((content.fit, content.pan, content.zoom, content.rotation), (engine::layer::ContentFit::Cover, [0.4, 0.6], 1.5, 10.0));
    assert_eq!((content.crop.left, content.crop.right), (0.1, 0.9));
    ok(&mut session, "clip_set_transform", json!({"clip": clip, "zoom": 2.0}));
    assert_eq!(layer(&layers_of(&mut session), video).clips[0].content.zoom, 2.0);
    ok(&mut session, "keyframe_set", json!({"clip": clip, "property": "pan_x", "at": SECOND, "value": 0.3}));
    assert_eq!(layer(&layers_of(&mut session), video).clips[0].content.keyframes[&engine::layer::ContentProperty::PanX][0].value, 0.3);
    ok(&mut session, "keyframe_remove", json!({"clip": clip, "property": "pan_x", "at": SECOND}));
    assert!(layer(&layers_of(&mut session), video).clips[0].content.keyframes.is_empty());
    assert_eq!(refused(&mut session, "clip_set_content", json!({"clip": {"layer": video, "clip": 3}, "zoom": 1.0})), "clip_not_found");
    assert_eq!(refused(&mut session, "clip_set_content", json!({"clip": {"layer": 999, "clip": 0}, "zoom": 1.0})), "layer_not_found");
}

#[test]
fn sound_tracks_and_transitions_between_layers_use_their_own_addresses() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let (a, b) = clip_paths();
    let added = ok(&mut session, "audio_track_add", json!({}));
    assert_eq!(added["audio_track"], json!(0));
    let wav = scratch("layer-sound").join("tone.wav");
    write_silence(&wav);
    let sound = ok(&mut session, "clip_add", json!({"track": {"audio_track": 0}, "source": wav, "start": 0, "duration": SECOND / 2}));
    assert_eq!(sound["clip"], json!({"audio_track": 0, "clip": 0}));
    ok(&mut session, "clip_set_gain", json!({"clip": {"audio_track": 0, "clip": 0}, "gain_db": -6.0}));
    assert_eq!(layers_of(&mut session).audio_tracks[0].clips[0].gain_db, -6.0);
    let track = ok(&mut session, "track_add", json!({"kind": "video"}))["track"].clone();
    let first = ok(&mut session, "clip_add", json!({"track": track, "source": a, "start": 0, "duration": 2 * SECOND}))["clip"]["layer"].as_u64().unwrap();
    ok(&mut session, "clip_add", json!({"track": track, "source": b, "start": 2 * SECOND, "duration": 2 * SECOND}));
    ok(&mut session, "transition_add", json!({"after_layer": first, "package": "xfade", "duration": 18_000}));
    let layers = layers_of(&mut session);
    assert_eq!(layers.tracks[0].transitions.len(), 1, "a transition between two layers of the track");
    assert_eq!(layers.tracks[0].transitions[0].after_layer, LayerId(first));
    assert_eq!(refused(&mut session, "transition_add", json!({"package": "xfade"})), "invalid_params", "neither after nor after_layer");
    ok(&mut session, "transition_remove", json!({"after_layer": first}));
    assert!(layers_of(&mut session).tracks[0].transitions.is_empty());
    assert_eq!(refused(&mut session, "clip_add", json!({"track": {"parent": null, "index": 5}, "source": a, "start": 0})), "track_not_found");
}

const PIXELATE: &str = "packages/gpufx/ffmpeg/pixelate";

#[test]
fn layer_effects_are_added_moved_set_keyframed_and_removed() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let video = video_layer(&mut session);
    let block = |session: &mut FileSession| -> Vec<Value> { layer(&layers_of(session), video).effects.iter().map(|effect| effect.params["block"].clone()).collect() };
    assert_eq!(ok(&mut session, "layer_effect_add", json!({"layer": video, "package": PIXELATE, "params": {"block": 4}}))["effect"], json!(0));
    assert_eq!(ok(&mut session, "layer_effect_add", json!({"layer": video, "package": PIXELATE, "params": {"block": 8}, "index": 0}))["effect"], json!(0));
    assert_eq!(block(&mut session), vec![json!(8), json!(4)]);
    ok(&mut session, "layer_effect_move", json!({"layer": video, "effect": 0, "to": 1}));
    assert_eq!(block(&mut session), vec![json!(4), json!(8)]);
    ok(&mut session, "layer_effect_set_params", json!({"layer": video, "effect": 1, "params": {"block": 12}}));
    assert_eq!(block(&mut session), vec![json!(4), json!(12)]);
    // Keyframe times count from the start of the layer (decision 25).
    ok(&mut session, "layer_effect_keyframe_set", json!({"layer": video, "effect": 0, "param": "block", "at": SECOND, "value": 6.0, "easing": "ease_out"}));
    let keys = layer(&layers_of(&mut session), video).effects[0].keyframes["block"].clone();
    assert_eq!((keys.len(), keys[0].at.ticks(), keys[0].value), (1, SECOND, 6.0));
    assert_eq!(refused(&mut session, "layer_effect_keyframe_set", json!({"layer": video, "effect": 0, "param": "block", "at": 4 * SECOND, "value": 6.0})), "outside_layer");
    assert_eq!(refused(&mut session, "layer_effect_set_params", json!({"layer": video, "effect": 5, "params": {}})), "effect_not_found");
    assert_eq!(refused(&mut session, "layer_effect_add", json!({"layer": video, "package": "packages/gpufx/ffmpeg/no-such-effect"})), "package_not_found");
    ok(&mut session, "layer_effect_keyframe_remove", json!({"layer": video, "effect": 0, "param": "block", "at": SECOND}));
    assert!(layer(&layers_of(&mut session), video).effects[0].keyframes.is_empty());
    assert_eq!(refused(&mut session, "layer_effect_keyframe_remove", json!({"layer": video, "effect": 0, "param": "block", "at": SECOND})), "keyframe_not_found");
    ok(&mut session, "layer_effect_remove", json!({"layer": video, "effect": 0}));
    assert_eq!(block(&mut session), vec![json!(12)]);
}

#[test]
fn clip_paste_attributes_pastes_the_layer_motion_and_reports_what_it_left_out() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let source = video_layer(&mut session);
    let target = video_layer(&mut session);
    ok(&mut session, "layer_set_transform", json!({"layer": source, "x": 0.3, "rotation": 15.0}));
    ok(&mut session, "layer_effect_add", json!({"layer": source, "package": PIXELATE, "params": {"block": 4}}));
    let pasted = ok(&mut session, "clip_paste_attributes", json!({"source": {"layer": source, "clip": 0}, "targets": [{"layer": target, "clip": 0}, {"layer": source, "clip": 0}], "groups": ["layer_motion"]}));
    let moved = layer(&layers_of(&mut session), target);
    assert_eq!((moved.motion.x, moved.motion.rotation, moved.effects.len()), (0.3, 15.0, 1), "{pasted}");
    assert_eq!(pasted["changed"], json!(1), "{pasted}");
    let skipped = pasted["skipped"].to_string();
    assert!(skipped.contains("layer_motion (its layer is the one copied from)"), "said, not dropped: {skipped}");
}

/// The origins of the rows of the view, in order.
fn rows_of(session: &mut FileSession) -> Vec<Option<engine::TrackRef>> {
    view_of(session).tracks.iter().map(|track| track.origin.0).collect()
}

#[test]
fn layers_and_tracks_added_by_layer_address_keep_the_rows_in_place() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let group = ok(&mut session, "layer_add", json!({"kind": "group", "start": 0, "duration": 6 * SECOND}))["layer"].as_u64().unwrap();
    ok(&mut session, "layer_add", json!({"kind": "sticker", "parent": group, "start": 0, "duration": SECOND}));
    ok(&mut session, "audio_track_add", json!({}));
    ok(&mut session, "track_add", json!({"kind": "sticker"}));
    let steps: Vec<(&str, Value)> = vec![
        ("layer_add", json!({"kind": "sticker", "start": 0, "duration": SECOND})),
        ("layer_add", json!({"kind": "sticker", "parent": group, "start": 0, "duration": SECOND})),
        ("track_add", json!({"kind": "sticker", "parent": group})),
        ("layer_add", json!({"kind": "sticker", "start": SECOND, "duration": SECOND})),
    ];
    for (tool, arguments) in steps {
        let before = rows_of(&mut session);
        let answer = ok(&mut session, tool, arguments.clone());
        let after = rows_of(&mut session);
        assert_eq!(after.len(), before.len() + 1, "{tool} {arguments} adds one row");
        let parent = answer["track"]["parent"].as_u64().map(LayerId);
        let index = answer["track"]["index"].as_u64().unwrap() as usize;
        let new = Some(engine::TrackRef::Picture { parent, index });
        let new_row = after.iter().position(|row| *row == new).expect("the new row is shown");
        let mut kept = after.clone();
        kept.remove(new_row);
        assert_eq!(kept, before, "{tool} {arguments}: the other rows keep their order");
        // The new track is on top of its parent, so its row comes right after the rows of the
        // track below it (with the tracks of the groups on it).
        if index > 0 {
            let below = Some(engine::TrackRef::Picture { parent, index: index - 1 });
            let below_row = after.iter().position(|row| *row == below).unwrap();
            assert!(new_row > below_row, "{tool} {arguments}: the new row is above the track below it");
            assert!(after[below_row + 1..new_row].iter().all(|row| matches!(row, Some(engine::TrackRef::Picture { parent: Some(_), .. }))), "{tool} {arguments}: only rows of groups sit between: {after:?}");
        }
    }
}
