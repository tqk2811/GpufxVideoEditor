//! The flat view of a layer project (layer model phase 6): an unchanged view gives its layers back
//! whole, and a view edited by hand is refused rather than saved without its groups.

mod common;

use common::clip;
use engine::layer::{LayerId, LayerKind, LayerProject, Track};
use engine::layer_edit::{self as edit, find_layer};
use engine::{Output, SUPPORTED_VERSION};

const S: i64 = engine::TICKS_PER_SECOND;

fn output() -> Output {
    Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }
}

/// Two video layers on track 0 (0-4 s and 5-8 s), a skewed video layer in a group on track 1.
fn project() -> (LayerProject, LayerId, LayerId, LayerId, LayerId) {
    let empty = LayerProject { version: SUPPORTED_VERSION, output: output(), tracks: vec![Track::default(), Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
    let (p, a) = edit::add_clip_layer(&empty, LayerKind::Video, None, 0, clip("a.mp4", 0, 0, 4 * S), None).unwrap();
    let (p, b) = edit::add_clip_layer(&p, LayerKind::Video, None, 0, clip("b.mp4", 5 * S, 0, 3 * S), None).unwrap();
    let (p, c) = edit::add_clip_layer(&p, LayerKind::Video, None, 1, clip("c.mp4", S, 0, 2 * S), None).unwrap();
    let mut motion = find_layer(&p, c).unwrap().motion.clone();
    motion.skew_x = 12.0;
    let p = edit::set_layer_motion(&p, c, motion).unwrap();
    let (p, group) = edit::group_layers(&p, &[c]).unwrap();
    (p, a, b, c, group)
}

#[test]
fn an_unchanged_view_gives_the_project_back_whole() {
    let (p, ..) = project();
    let view = p.view();
    assert_eq!(&*view.layer_project().unwrap(), &p, "the view keeps its layer project");
}

/// A flat project with no layer project behind it is not turned into one by a guess.
#[test]
fn a_flat_project_with_no_layers_behind_it_is_not_saved() {
    let (p, ..) = project();
    let mut flat = p.view();
    flat.layer_origin = Default::default();
    assert!(flat.layer_project().is_err());
    assert!(flat.to_json().is_err());
}

/// A view edited by hand, even in a way the layers could take, is refused: every edit goes onto
/// the layers.
#[test]
fn a_view_edited_by_hand_is_not_saved() {
    let (p, ..) = project();
    let mut view = p.view();
    view.tracks[0].clips[0].gain_db = -6.0;
    assert!(view.layer_project().is_err());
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
