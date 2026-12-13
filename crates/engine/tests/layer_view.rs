//! Edits of the flat view written back onto the layer project (layer model phase 6): ids, groups
//! and what the view leaves out stay.

mod common;

use common::{clip, t};
use engine::layer::{LayerId, LayerKind, LayerProject, Track};
use engine::layer_edit::{self as edit, find_layer};
use engine::{ClipKey, Output, SUPPORTED_VERSION};

const S: i64 = engine::TICKS_PER_SECOND;

fn output() -> Output {
    Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }
}

/// Two video layers on track 0 (0-4 s and 5-8 s), a skewed video layer in a group on track 1.
fn project() -> (LayerProject, LayerId, LayerId, LayerId, LayerId) {
    let empty = LayerProject { version: SUPPORTED_VERSION, output: output(), tracks: vec![Track::default(), Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None };
    let (p, a) = edit::add_clip_layer(&empty, LayerKind::Video, None, 0, clip("a.mp4", 0, 0, 4 * S), None).unwrap();
    let (p, b) = edit::add_clip_layer(&p, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, 3 * S), None).unwrap();
    let (p, c) = edit::add_clip_layer(&p, LayerKind::Video, None, 1, clip("c.mp4", S, 0, 2 * S), None).unwrap();
    let mut motion = find_layer(&p, c).unwrap().motion.clone();
    motion.skew_x = 12.0;
    let p = edit::set_layer_motion(&p, c, motion).unwrap();
    let (p, group) = edit::group_layers(&p, &[c]).unwrap();
    (p, a, b, c, group)
}

fn flat_edit(layers: &LayerProject, command: impl FnOnce(&engine::Project) -> engine::Project) -> LayerProject {
    let before = layers.view();
    let after = command(&before);
    layers.apply_flat(&before, &after).expect("the edit is written onto the layers")
}

fn key_of(view: &engine::Project, id: LayerId) -> ClipKey {
    for (track, flat) in view.tracks.iter().enumerate() {
        if let Some(clip) = flat.clips.iter().position(|clip| clip.origin.0.is_some_and(|(layer, _)| layer == id)) {
            return ClipKey { track, clip };
        }
    }
    panic!("layer {id} is in the view")
}

#[test]
fn an_unchanged_view_gives_the_project_back_whole() {
    let (p, ..) = project();
    let view = p.view();
    assert_eq!(&*view.layer_project().unwrap(), &p, "the view keeps its layer project");
    assert_eq!(p.apply_flat(&view, &view).unwrap(), p);
}

/// A view edited in a way its layers cannot take is an error when saved or rendered, never the
/// lossy flat model that would drop the group, the skew and the ids.
#[test]
fn an_edit_the_layers_cannot_take_fails_to_save_instead_of_losing_the_group() {
    let (p, ..) = project();
    let mut view = p.view();
    view.tracks.retain(|track| track.origin.0 != Some(engine::TrackRef::Picture { parent: None, index: 1 }));
    assert!(view.layer_project().is_err(), "removing the track of the group is refused");
    assert!(view.to_json().is_err(), "and so is saving it");
}

#[test]
fn a_clip_attribute_keeps_the_group_the_skew_and_the_ids() {
    let (p, _, _, c, group) = project();
    let view = p.view();
    let key = key_of(&view, c);
    let next = flat_edit(&p, |view| engine::set_gain(view, key, -6.0).unwrap());
    let layer = find_layer(&next, c).unwrap();
    assert_eq!(layer.clips[0].clip.gain_db, -6.0);
    assert_eq!(layer.motion.skew_x, 12.0, "the skew the view leaves out stays");
    assert!(find_layer(&next, group).is_some_and(|g| g.is_group()), "the group stays");
    let read = LayerProject::from_json(&next.to_json()).unwrap();
    assert_eq!(read, next, "save and load keep ids and the group");
}

#[test]
fn moving_a_clip_moves_its_layer_with_its_id() {
    let (p, a, b, ..) = project();
    let view = p.view();
    let key = key_of(&view, b);
    let next = flat_edit(&p, |view| engine::move_clip(view, key, key.track, t(9 * S)).unwrap());
    assert_eq!(find_layer(&next, b).unwrap().start, t(9 * S));
    assert_eq!(find_layer(&next, a).unwrap().start, t(0));
}

#[test]
fn cutting_a_clip_makes_a_second_layer_with_a_copy_of_the_frame_and_motion() {
    let (p, _, _, c, _) = project();
    let view = p.view();
    let key = key_of(&view, c);
    let next = flat_edit(&p, |view| engine::split_clip(view, key, t(2 * S)).unwrap());
    let left = find_layer(&next, c).unwrap();
    assert_eq!(left.duration, t(S));
    let place = edit::layer_place(&next, c).unwrap();
    let parent = place.parent.unwrap();
    let row = &find_layer(&next, parent).unwrap().tracks[place.track];
    assert_eq!(row.layers.len(), 2, "two layers in the group");
    let right = &row.layers[1];
    assert_ne!(right.id, c);
    assert_eq!(right.motion.skew_x, 12.0);
    assert_eq!((right.start, right.duration), (t(S), t(S)), "times count from the start of the group");
}

#[test]
fn deleting_and_adding_clips_removes_and_makes_layers() {
    let (p, a, b, ..) = project();
    let view = p.view();
    let key = key_of(&view, a);
    let next = flat_edit(&p, |view| engine::delete_clip(view, key).unwrap());
    assert!(find_layer(&next, a).is_none());
    assert!(find_layer(&next, b).is_some());
    let view = next.view();
    let track = key_of(&view, b).track;
    let added = flat_edit(&next, |view| engine::add_clip(view, track, clip("d.mp4", 0, 0, S)).unwrap());
    let new = added.tracks[0].layers.iter().find(|layer| layer.clips[0].clip.source == "d.mp4").expect("a layer wraps the new clip");
    assert!(new.id.0 > p.max_layer_id(), "a new id");
}
