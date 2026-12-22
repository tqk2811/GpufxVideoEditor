//! The layer model file (format version 2): reading and writing, the refusal of version 1, the
//! checks of `validate_layers`, and the temporary mapping to the flat model (layer model phase 1).

mod common;

use common::{clip, t};
use engine::layer::{validate_layers, AudioTrack, ClipContent, ContentFit, Layer, LayerClip, LayerError, LayerFrame, LayerId, LayerKind, LayerProject, LayerProperty, LayerTransition, Track, MAX_GROUP_DEPTH};
use engine::{Keyframe, LoadError, MotionPath, Output, Project, Time, SUPPORTED_VERSION};

fn output() -> Output {
    Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }
}

fn project(tracks: Vec<Track>) -> LayerProject {
    LayerProject { version: SUPPORTED_VERSION, output: output(), tracks, audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() }
}

fn video_layer(id: u64, start: i64, duration: i64) -> Layer {
    let mut layer = Layer::new(LayerId(id), LayerKind::Video, t(start), t(duration));
    layer.clips.push(LayerClip::new(clip("a.mp4", 0, 0, duration)));
    layer
}

fn track(layers: Vec<Layer>) -> Track {
    Track { layers, ..Track::default() }
}

/// A group `depth` deep: groups inside groups, a video layer in the innermost.
fn nested(depth: usize) -> Layer {
    let mut inner = video_layer(1000, 0, 90_000);
    for level in 0..depth {
        let mut group = Layer::new(LayerId(level as u64 + 1), LayerKind::Group, t(0), t(90_000));
        group.tracks.push(track(vec![inner]));
        inner = group;
    }
    inner
}

/// The sketch of the file in `docs/plans/spec-layer-model-vi.md`, with the frame rate and the
/// censor aspect written as the code reads them.
const SPEC_SKETCH: &str = r#"{
  "version": 2,
  "output": { "width": 1080, "height": 1920, "frame_rate": { "num": 30, "den": 1 } },
  "tracks": [
    { "layers": [
      { "id": 1, "kind": "video", "start": 0, "duration": 90000, "frame": { "width": 1 }, "motion": {},
        "clips": [ { "source": "a.mp4", "start": 0, "source_in": 0, "duration": 90000,
                     "content": { "fit": "cover", "zoom": 1.2, "pan": [0.55, 0.5] } } ],
        "transitions": [] }
    ] },
    { "layers": [
      { "id": 2, "kind": "group", "name": "Che mặt", "collapsed": true, "start": 30000, "duration": 60000,
        "frame": { "width": 0.6, "aspect": 1.0 },
        "motion": { "x": 0.5, "y": 0.4, "keyframes": { "rotation": [ { "at": 0, "value": 0 }, { "at": 30000, "value": 15 } ] } },
        "tracks": [
          { "layers": [ { "id": 3, "kind": "video", "start": 0, "duration": 60000, "frame": { "width": 1 }, "clips": [ { "source": "b.mp4", "start": 0, "source_in": 0, "duration": 60000 } ] } ] },
          { "layers": [ { "id": 4, "kind": "sticker", "start": 0, "duration": 60000, "frame": { "width": 1 }, "clips": [ { "source": "censor:", "start": 0, "source_in": 0, "duration": 60000, "censor": { "shape": "rect", "aspect": 1.0 } } ] } ] }
        ] }
    ] },
    { "layers": [
      { "id": 5, "kind": "text", "start": 0, "duration": 30000, "frame": { "auto_size": true, "padding": 0.02 },
        "motion": { "x": 0.5, "y": 0.85, "follow": null },
        "clips": [ { "source": "text:", "start": 0, "source_in": 0, "duration": 30000, "text": { "content": "Xin chào", "size": 0.05 } } ] },
      { "id": 6, "kind": "text", "start": 30000, "duration": 30000, "frame": { "auto_size": true, "padding": 0.02 },
        "motion": { "x": 0.5, "y": 0.15 },
        "clips": [ { "source": "text:", "start": 0, "source_in": 0, "duration": 30000, "text": { "content": "Câu thứ hai", "size": 0.05 } } ] }
    ] }
  ],
  "audio_tracks": [ { "clips": [ { "source": "music.mp3", "start": 0, "source_in": 0, "duration": 150000 } ] } ]
}"#;

#[test]
fn the_sketch_of_the_spec_reads_and_holds_its_layers() {
    let project = LayerProject::from_json(SPEC_SKETCH).expect("the sketch is a valid version 2 project");
    assert_eq!(project.tracks.len(), 3);
    assert_eq!(project.audio_tracks.len(), 1);
    let first = &project.tracks[0].layers[0];
    assert_eq!(first.clips[0].content.fit, ContentFit::Cover);
    assert_eq!(first.clips[0].content.zoom, 1.2);
    let group = &project.tracks[1].layers[0];
    assert!(group.is_group() && group.collapsed);
    assert_eq!(group.frame.aspect, Some(1.0));
    assert_eq!(group.tracks.len(), 2);
    assert_eq!(group.motion.keyframes[&LayerProperty::Rotation].len(), 2);
    assert!(project.tracks[2].layers[0].frame.auto_size);
    assert_eq!(project.max_layer_id(), 6);
}

#[test]
fn a_version_2_project_round_trips_through_its_text() {
    let mut group = Layer::new(LayerId(2), LayerKind::Group, t(1000), t(5000));
    group.collapsed = true;
    group.frame = LayerFrame { width: 0.5, aspect: Some(1.5), ..LayerFrame::default() };
    group.motion.x = 0.25;
    group.motion.skew_x = 10.0;
    group.motion.anchor = [0.1, 0.9];
    group.motion.opacity = 0.5;
    group.motion.keyframes.insert(LayerProperty::Scale, vec![Keyframe { at: t(0), value: 1.0, easing: Default::default() }, Keyframe { at: t(100), value: 2.0, easing: Default::default() }]);
    let mut path = MotionPath::new("0.1*sin(t)", "", None);
    path.anchor_x = Some("0.5 + 0.3*sin(2*pi*p)".to_owned());
    path.scale_y = Some("1 + p".to_owned());
    group.motion.path = Some(path);
    group.effects.push(common::effect("invert"));
    let mut inner = video_layer(3, 0, 5000);
    inner.clips[0].content = ClipContent { fit: ContentFit::Stretch, pan: [0.4, 0.6], zoom: 2.0, rotation: 30.0, ..ClipContent::default() };
    group.tracks.push(track(vec![inner]));
    let mut first = track(vec![video_layer(1, 0, 1000), video_layer(4, 1000, 2000)]);
    first.transitions.push(LayerTransition { after_layer: LayerId(1), package: "fade".to_owned(), duration: t(200), params: Default::default() });
    first.name = Some("Nền".to_owned());
    let mut project = project(vec![first, track(vec![group])]);
    project.audio_tracks.push(AudioTrack { clips: vec![clip("music.mp3", 0, 0, 9000)], muted: true, ..AudioTrack::default() });

    let text = project.to_json();
    let read = LayerProject::from_json(&text).expect("what was written reads back");
    assert_eq!(read, project);
    assert!(text.contains("\"version\": 2"), "{text}");
}

#[test]
fn a_version_1_project_is_refused_with_a_clear_message() {
    let old = r#"{"version":1,"output":{"width":16,"height":16,"frame_rate":{"num":30,"den":1}},"tracks":[{"clips":[]}]}"#;
    for error in [LayerProject::from_json(old).expect_err("version 1 is refused"), Project::from_json(old).expect_err("version 1 is refused")] {
        assert!(matches!(error, LoadError::UnsupportedVersion(1)), "{error:?}");
        let message = error.to_string();
        assert!(message.contains("version 1") && message.contains("no conversion") && message.contains("version 2"), "{message}");
    }
}

#[test]
fn layer_ids_must_be_unique_and_not_zero() {
    let errors = validate_layers(&project(vec![track(vec![video_layer(1, 0, 100), video_layer(1, 100, 100)]), track(vec![video_layer(0, 0, 100)])]));
    assert!(errors.contains(&LayerError::BadId { id: LayerId(1), problem: "two layers have this id" }), "{errors:?}");
    assert!(errors.contains(&LayerError::BadId { id: LayerId(0), problem: "a layer id must not be 0" }), "{errors:?}");
}

#[test]
fn layers_of_a_track_must_not_overlap() {
    let errors = validate_layers(&project(vec![track(vec![video_layer(1, 0, 100), video_layer(2, 50, 100)])]));
    assert!(matches!(errors.as_slice(), [LayerError::Track { parent: None, track: 0, .. }]), "{errors:?}");
    assert!(errors[0].to_string().contains("layer 2 starts before layer 1 ends"), "{}", errors[0]);
}

#[test]
fn groups_nest_at_most_eight_deep_and_the_error_names_the_path() {
    assert!(validate_layers(&project(vec![track(vec![nested(MAX_GROUP_DEPTH)])])).is_empty());
    let errors = validate_layers(&project(vec![track(vec![nested(MAX_GROUP_DEPTH + 1)])]));
    let expected: Vec<LayerId> = (1..=MAX_GROUP_DEPTH as u64 + 1).rev().map(LayerId).collect();
    assert_eq!(errors, vec![LayerError::GroupTooDeep { path: expected }]);
    assert!(errors[0].to_string().starts_with("layer 9 > 8 > 7"), "{}", errors[0]);
}

#[test]
fn a_path_expression_that_does_not_parse_names_the_layer_and_the_field() {
    let mut layer = video_layer(7, 0, 100);
    let mut path = MotionPath::new("sin(", "", None);
    path.skew_y = Some("2 *".to_owned());
    layer.motion.path = Some(path);
    let errors = validate_layers(&project(vec![track(vec![layer])]));
    let fields: Vec<String> = errors.iter().map(|error| match error {
        LayerError::Layer { id: LayerId(7), field, .. } => field.clone(),
        other => panic!("{other:?}"),
    }).collect();
    assert_eq!(fields, vec!["motion.path.x", "motion.path.skew_y"]);
    assert!(errors[1].to_string().starts_with("layer 7, motion.path.skew_y:"), "{}", errors[1]);
}

#[test]
fn what_a_layer_holds_depends_on_its_kind() {
    let mut group = video_layer(1, 0, 100);
    group.kind = LayerKind::Group;
    // A group's frame is not pushed out by what it holds (tạm, chờ user duyệt).
    group.frame.auto_size = true;
    let mut plain = video_layer(2, 0, 100);
    plain.tracks.push(track(Vec::new()));
    plain.collapsed = true;
    // A video layer may have its frame pushed out by its picture (user chốt 2026-12-19).
    plain.frame.auto_size = true;
    let mut subtitle = video_layer(3, 0, 100);
    subtitle.kind = LayerKind::Subtitle;
    let errors = validate_layers(&project(vec![track(vec![group]), track(vec![plain]), track(vec![subtitle])]));
    let fields: Vec<(u64, String)> = errors.iter().filter_map(|error| match error {
        LayerError::Layer { id, field, .. } => Some((id.0, field.clone())),
        _ => None,
    }).collect();
    for expected in [(1, "clips"), (1, "frame.auto_size"), (2, "tracks"), (2, "collapsed"), (3, "subtitle")] {
        assert!(fields.contains(&(expected.0, expected.1.to_owned())), "{expected:?} in {fields:?}");
    }
    assert!(!fields.contains(&(2, "frame.auto_size".to_owned())), "{fields:?}");
}

#[test]
fn a_clip_lies_inside_its_layer_and_leaves_its_place_to_the_layer() {
    let mut layer = video_layer(1, 0, 100);
    layer.clips[0].clip.duration = t(200);
    layer.clips[0].clip.placement = Some(engine::ClipPlacement { x: 0.0, y: 0.0, width: 0.5 });
    layer.clips[0].content.zoom = 0.0;
    let errors = validate_layers(&project(vec![track(vec![layer])]));
    let fields: Vec<String> = errors.iter().map(|error| match error {
        LayerError::Layer { field, .. } => field.clone(),
        other => panic!("{other:?}"),
    }).collect();
    assert_eq!(fields, vec!["clips[0].placement", "clips[0].start", "clips[0].content.zoom"]);
}

#[test]
fn a_track_transition_names_a_layer_with_one_after_it() {
    let mut first = track(vec![video_layer(1, 0, 100), video_layer(2, 100, 100)]);
    first.transitions.push(LayerTransition { after_layer: LayerId(2), package: "fade".to_owned(), duration: t(10), params: Default::default() });
    first.transitions.push(LayerTransition { after_layer: LayerId(9), package: "fade".to_owned(), duration: t(10), params: Default::default() });
    let errors = validate_layers(&project(vec![first]));
    assert_eq!(errors.len(), 2, "{errors:?}");
}

#[test]
fn a_sound_track_takes_no_text_and_no_overlap() {
    let mut project = project(Vec::new());
    let mut text = clip(engine::TEXT_SOURCE, 0, 0, 100);
    text.text = Some(engine::TextContent::new("x", 0.05));
    project.audio_tracks.push(AudioTrack { clips: vec![clip("a.mp3", 0, 0, 100), clip("b.mp3", 50, 0, 100), text], ..AudioTrack::default() });
    let errors = validate_layers(&project);
    assert!(errors.iter().any(|error| matches!(error, LayerError::AudioTrack { track: 0, clip: Some(2), .. })), "{errors:?}");
    assert!(errors.iter().any(|error| matches!(error, LayerError::AudioTrack { track: 0, clip: None, .. })), "{errors:?}");
}

#[test]
fn a_project_with_problems_is_refused_when_read() {
    let text = project(vec![track(vec![video_layer(1, 0, 100), video_layer(1, 100, 100)])]).to_json();
    let error = LayerProject::from_json(&text).expect_err("two layers share an id");
    assert!(matches!(&error, LoadError::Layers(errors) if errors.len() == 1), "{error:?}");
    assert!(error.to_string().contains("layer 1: two layers have this id"), "{error}");
}

/// Layer model phase 1: the flat model the engine still works on goes to the file and back
/// unchanged.
#[test]
fn the_flat_model_goes_through_the_file_unchanged() {
    let mut placed = clip("b.png", 100, 0, 200);
    placed.placement = Some(engine::ClipPlacement { x: 0.125, y: 0.25, width: 0.5 });
    placed.motion.rotation = 15.0;
    placed.motion.opacity = 0.5;
    placed.motion.keyframes.insert(engine::ClipProperty::Width, vec![Keyframe { at: t(0), value: 0.5, easing: Default::default() }, Keyframe { at: t(50), value: 0.75, easing: Default::default() }]);
    placed.crop = Some(engine::ClipCrop { x: 0.25, y: 0.0, width: 0.5, height: 1.0 });
    let flat = Project {
        version: SUPPORTED_VERSION,
        output: output(),
        tracks: vec![
            engine::Track { origin: Default::default(), kind: engine::TrackKind::Video, clips: vec![clip("a.mp4", 0, 0, 100), clip("a.mp4", 100, 100, 100)], transitions: vec![common::transition(0, 20)], locked: true, hidden: false, subtitle: None },
            engine::Track { origin: Default::default(), kind: engine::TrackKind::Audio, clips: vec![clip("m.mp3", 0, 0, 300)], transitions: Vec::new(), locked: false, hidden: true, subtitle: None },
            engine::Track { origin: Default::default(), kind: engine::TrackKind::Sticker, clips: vec![placed], transitions: Vec::new(), locked: false, hidden: false, subtitle: None },
        ],
        markers: Vec::new(),
        beats: Default::default(),
        motion_tracks: Vec::new(),
        template: None,
        layer_origin: Default::default(),
    };
    let text = LayerProject::from_flat(&flat).unwrap().to_json();
    let layers = LayerProject::from_json(&text).expect("a valid version 2 file");
    assert_eq!(layers.tracks.len(), 2, "the sound track is apart");
    assert_eq!(layers.audio_tracks.len(), 1);
    assert!(layers.audio_tracks[0].muted);
    let sticker = &layers.tracks[1].layers[0];
    assert_eq!((sticker.kind, sticker.start, sticker.clips[0].clip.start), (LayerKind::Sticker, t(100), Time::ZERO));
    assert_eq!(sticker.frame.width, 0.5);
    assert_eq!(sticker.clips[0].content.opacity, 0.5);
    let back = Project::from_json(&text).expect("the flat model of the file");
    // The sound track comes after the picture tracks.
    let mut expected = flat.clone();
    let audio = expected.tracks.remove(1);
    expected.tracks.push(audio);
    assert_eq!(back, expected);
}

/// Layer model phase 2: a file with a group opens (the picture is drawn from the layer project),
/// and saved again unchanged it keeps the group, which its flat view leaves out.
#[test]
fn a_group_opens_and_an_unchanged_view_saves_it_back_whole() {
    let layers = project(vec![track(vec![nested(1)])]);
    let text = layers.to_json();
    let view = Project::from_json(&text).expect("a group opens");
    assert_eq!(view.layer_project().unwrap().into_owned(), layers);
    assert_eq!(LayerProject::from_json(&view.to_json().unwrap()).unwrap(), layers);
}

/// A follow naming a clip that is no picture clip is an error, not dropped without a word.
#[test]
fn a_follow_of_a_missing_clip_is_an_error_in_from_flat() {
    let mut flat = engine::Project::from_flat_json(r#"{"version":1,"output":{"width":1920,"height":1080,"frame_rate":{"num":30,"den":1}},"tracks":[{"kind":"sticker","clips":[]}]}"#).expect("a project");
    let mut sticker = common::clip("s.png", 0, 0, 90_000);
    sticker.follow = Some(engine::tracking::Follow { link: engine::tracking::TrackLink { track_id: 7, anchor_source_time: engine::Time::ZERO, follow_scale: false, follow_rotation: false, smooth: 0.0 }, ref_track: 5, ref_clip: 0, offset: [0.0, 0.0], perspective: false, follow_distance_scale: false });
    flat.tracks[0].clips.push(sticker.clone());
    assert!(engine::layer::LayerProject::from_flat(&flat).is_err());
    // On the layers: a follow of a layer that is not there is refused, so the project never
    // holds a follow it cannot draw.
    flat.tracks[0].clips[0].follow = None;
    let layers = flat.layered().layer_project().unwrap().into_owned();
    let id = layers.tracks[0].layers[0].id;
    let link = sticker.follow.as_ref().unwrap().link.clone();
    let follow = engine::layer::LayerFollow { link, ref_layer: engine::layer::LayerId(999), ref_clip: 0, offset: [0.0, 0.0], follow_distance_scale: false, perspective: false };
    assert!(engine::layer_edit::set_layer_follow(&layers, id, Some(follow)).is_err(), "and the layers refuse a follow of a layer that is not there");
}

#[test]
fn a_censor_keeps_its_shape_in_the_frame_of_its_layer_not_in_the_file() {
    let censor = engine::CensorContent { aspect: 0.5, ..engine::CensorContent::default() };
    let mut flat = engine::Project::from_flat_json(r#"{"version":1,"output":{"width":1920,"height":1080,"frame_rate":{"num":30,"den":1}},"tracks":[{"kind":"sticker","clips":[]}]}"#).expect("a project");
    flat.tracks[0].clips.push(engine::censor_clip(engine::Time::ZERO, engine::Time::from_ticks(90_000), censor, None));
    let layers = engine::layer::LayerProject::from_flat(&flat).unwrap();
    // from_flat puts the track of the censor in a group of the output frame.
    let layer = &layers.tracks[0].layers[0].tracks[0].layers[0];
    assert_eq!(layer.frame.aspect, Some(0.5), "the region is the frame (decision 5)");
    let json = serde_json::to_string(&layers).unwrap();
    assert!(!json.split("\"censor\":").nth(1).unwrap().split('}').next().unwrap().contains("aspect"), "no aspect in the censor: {json}");
    assert_eq!(layers.to_flat().tracks.iter().flat_map(|track| &track.clips).find_map(|clip| clip.censor.as_ref()).unwrap().aspect, 0.5, "the view shows the frame's shape");
}
