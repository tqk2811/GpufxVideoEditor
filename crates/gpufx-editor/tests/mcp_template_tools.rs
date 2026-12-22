//! `template_list` and `template_apply` on a [`FileSession`], with a template installed in a
//! package root of the test.

#[path = "mcp_common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};

use common::*;
use engine::Project;
use gpufx_editor::mcp::session::FileSession;
use serde_json::{json, Value};

const MANIFEST: &str = r#"{"format":1,"type":"template","id":"t-mcp","name":"Vlog","description":"Three shots","version":"1","aspect":"9:16","duration_ms":6000,"tags":["vlog"],"labels":{"opening":"Opening shot"}}"#;

/// The project of the template `t-mcp`: one picture track of three layers, each a clip with a slot
/// (the first and the last show slot 1), and a sound track with the music in slot 3.
fn template_project_json() -> String {
    let clip = |value: Value| serde_json::from_value::<engine::Clip>(value).expect("a test clip");
    let output = serde_json::from_value(json!({"width": 1080, "height": 1920, "frame_rate": {"num": 30, "den": 1}})).expect("an output");
    let pictures = vec![
        clip(json!({"source": "", "start": 0, "source_in": 0, "duration": 180000, "slot": {"index": 1, "kind": "video", "label_key": "opening"}})),
        clip(json!({"source": "", "start": 180000, "source_in": 0, "duration": 180000, "slot": {"index": 2, "kind": "image"}})),
        clip(json!({"source": "", "start": 360000, "source_in": 0, "duration": 90000, "slot": {"index": 1, "kind": "video"}})),
    ];
    let music = vec![clip(json!({"source": "media/song.mp3", "start": 0, "source_in": 0, "duration": 540000, "slot": {"index": 3, "kind": "audio"}}))];
    layer_project_json(output, pictures, music)
}

/// A package root holding the template `t-mcp`.
fn root_with_template(name: &str) -> PathBuf {
    let root = scratch(name);
    let folder = root.join("packages/template/t-mcp");
    std::fs::create_dir_all(folder.join("media")).unwrap();
    std::fs::write(folder.join("manifest.json"), MANIFEST).unwrap();
    std::fs::write(folder.join("project.json"), template_project_json()).unwrap();
    root
}

fn project_of(session: &mut FileSession) -> Project {
    // The editor's flat view of the layer project, which these tests count clips by.
    view_of(session)
}

#[test]
fn template_list_gives_each_slot_with_where_it_shows() {
    let root = root_with_template("template-list");
    let mut session = FileSession::with_roots(vec![root]);
    let list = call_ok(&mut session, "template_list", json!({}));
    let templates = list["templates"].as_array().unwrap();
    assert_eq!(templates.len(), 1, "{list}");
    let template = &templates[0];
    assert_eq!((template["id"].as_str(), template["name"].as_str(), template["aspect"].as_str(), template["duration_ms"].as_u64()), (Some("t-mcp"), Some("Vlog"), Some("9:16"), Some(6000)));
    assert_eq!((template["enabled"].as_bool(), template["description"].as_str()), (Some(true), Some("Three shots")));
    assert_eq!(template["tags"], json!(["vlog"]));
    let slots = template["slots"].as_array().unwrap();
    assert_eq!(slots.iter().map(|slot| slot["index"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!((slots[0]["kind"].as_str(), slots[0]["label"].as_str()), (Some("video"), Some("Opening shot")));
    assert_eq!(slots[0]["duration"], json!(180000));
    assert_eq!(slots[0]["spans"], json!([{"start": 0, "end": 180000}, {"start": 360000, "end": 450000}]));
    assert!(slots[0].get("default_media").is_none());
    assert!(slots[2]["default_media"].as_str().unwrap().ends_with("song.mp3"), "{}", slots[2]);
}

#[test]
fn template_apply_fills_every_slot_and_leaves_an_unsaved_project() {
    let root = root_with_template("template-apply-full");
    let (video, _) = clip_paths();
    let picture = write_png(&root.join("still.png"));
    let mut session = FileSession::with_roots(vec![root]);
    let answer = call_ok(&mut session, "template_apply", json!({"id": "T-MCP", "expected_revision": 0, "slots": [{"index": 1, "path": video}, {"index": 2, "path": picture}]}));
    assert_eq!(answer["errors"], json!([]), "{answer}");
    assert_eq!(answer["empty_slots"], json!([]));
    let project = project_of(&mut session);
    assert_eq!(project.template.as_deref(), Some("t-mcp"));
    let clips = &project.tracks[0].clips;
    assert_eq!((Path::new(&clips[0].source), Path::new(&clips[2].source)), (Path::new(&video), Path::new(&video)));
    assert_eq!(Path::new(&clips[1].source), picture.as_path());
    let layer = clips[1].origin.0.expect("a clip of a layer").0;
    let layers = layers_of(&mut session);
    let filled = engine::layer_edit::find_layer(&layers, layer).unwrap();
    assert_eq!(filled.clips[0].content.fit, engine::layer::ContentFit::Cover, "the picture fills the frame of the slot's layer");
    assert!(project.tracks[1].clips[0].source.ends_with("song.mp3"), "the music of the template stays");
    let status = call_ok(&mut session, "session_status", json!({}));
    assert_eq!(status["dirty"], json!(true), "{status}");
    assert_eq!(call_err(&mut session, "project_new", json!({})).code, "unsaved_changes");
}

#[test]
fn template_save_installs_a_template_that_lists_and_applies() {
    let root = root_with_template("template-save");
    with_song(&root);
    let user = scratch("template-save-user");
    let (video, _) = clip_paths();
    let picture = write_png(&root.join("still.png"));
    // The preview is rendered (on the CPU at worst), and it needs the effect packages.
    let _gpu = gpu_lock();
    let mut session = FileSession::with_roots_and_user(vec![root.clone(), packages_root(), user.clone()], Some(user.clone()));
    call_ok(&mut session, "template_apply", json!({"id": "t-mcp", "slots": [{"index": 1, "path": video}, {"index": 2, "path": picture}]}));
    let revision = call_ok(&mut session, "session_status", json!({}))["revision"].as_u64().unwrap();
    let out = root.join("saved/made");
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Made", "expected_revision": revision + 1})).code, "stale_revision");
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Made", "slots": []})).code, "no_slots");
    let layers: Vec<u64> = project_of(&mut session).tracks[0].clips.iter().map(|clip| clip.origin.0.expect("a clip of a layer").0 .0).collect();
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Made", "slots": [{"layer": layers[0], "audio_track": 0}]})).code, "invalid_params");
    let saved = call_ok(&mut session, "template_save", json!({"name": "Made Here", "description": "From MCP", "tags": ["mcp", "test"], "out": out, "expected_revision": revision, "slots": [{"layer": layers[0], "label": "First"}, {"layer": layers[1]}, {"layer": layers[2]}, {"layer": 9999}]}));
    assert_eq!((saved["id"].as_str(), saved["slots"].as_u64(), saved["installed"].as_bool()), (Some("made-here"), Some(2), Some(true)), "{saved}");
    assert!(saved["path"].as_str().unwrap().ends_with("made.zip.gpufxpack") && Path::new(saved["path"].as_str().unwrap()).is_file(), "{saved}");
    let codes: Vec<&str> = saved["errors"].as_array().unwrap().iter().map(|error| error["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["not_slottable"], "{saved}");
    assert!(saved["warnings"].as_array().unwrap().iter().all(|warning| warning["code"] == "cpu_preview"), "{saved}");
    assert!(user.join("packages/template/made-here/manifest.json").is_file(), "installed in the user's root");

    let list = call_ok(&mut session, "template_list", json!({}));
    let made = list["templates"].as_array().unwrap().iter().find(|template| template["id"] == "made-here").unwrap_or_else(|| panic!("{list}"));
    assert_eq!((made["name"].as_str(), made["description"].as_str()), (Some("Made Here"), Some("From MCP")));
    assert_eq!(made["tags"], json!(["mcp", "test"]));
    let slots = made["slots"].as_array().unwrap();
    assert_eq!(slots.iter().map(|slot| slot["index"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2], "{made}");
    assert_eq!(slots[0]["label"].as_str(), Some("First"));

    let applied = call_ok(&mut session, "template_apply", json!({"id": "made-here", "discard_changes": true, "slots": [{"index": 1, "path": video}, {"index": 2, "path": picture}]}));
    assert_eq!(applied["errors"], json!([]), "{applied}");
    assert_eq!(applied["empty_slots"], json!([]));
    let project = project_of(&mut session);
    assert_eq!(project.template.as_deref(), Some("made-here"));
    let clips = &project.tracks[0].clips;
    assert_eq!((Path::new(&clips[0].source), Path::new(&clips[1].source), Path::new(&clips[2].source)), (Path::new(&video), picture.as_path(), Path::new(&video)));
}

#[test]
fn template_save_without_install_only_writes_the_pack() {
    let root = root_with_template("template-save-no-install");
    with_song(&root);
    let (video, _) = clip_paths();
    let _gpu = gpu_lock();
    let mut session = FileSession::with_roots_and_user(vec![root.clone(), packages_root()], None);
    call_ok(&mut session, "template_apply", json!({"id": "t-mcp", "slots": [{"index": 1, "path": video}]}));
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Kept"})).code, "no_user_folder");
    // No window, so no Save dialog to ask where: never a silent temporary file.
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Kept", "install": false})).code, "out_required");
    let kept = root.join("kept.zip.gpufxpack");
    let _ = std::fs::remove_file(&kept);
    let saved = call_ok(&mut session, "template_save", json!({"name": "Kept", "install": false, "out": root.join("kept")}));
    assert_eq!((saved["id"].as_str(), saved["installed"].as_bool()), (Some("kept"), Some(false)), "{saved}");
    assert!(kept.is_file());
    // An existing file is kept unless overwrite is given, with or without the extension.
    std::fs::write(&kept, b"old").unwrap();
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Kept", "install": false, "out": kept})).code, "exists");
    assert_eq!(call_err(&mut session, "template_save", json!({"name": "Kept", "install": false, "out": root.join("kept"), "overwrite": false})).code, "exists");
    assert_eq!(std::fs::read(&kept).unwrap(), b"old", "a refused save leaves the file");
    call_ok(&mut session, "template_save", json!({"name": "Kept", "install": false, "out": kept, "overwrite": true}));
    assert_ne!(std::fs::read(&kept).unwrap(), b"old", "overwrite replaces it");
    let list = call_ok(&mut session, "template_list", json!({}));
    assert!(list["templates"].as_array().unwrap().iter().all(|template| template["id"] != "kept"), "{list}");
}

/// The music file of `t-mcp`, which a save copies into the new pack: any file will do.
fn with_song(root: &Path) {
    std::fs::copy(clip_paths().1, root.join("packages/template/t-mcp/media/song.mp3")).unwrap();
}

/// A 16 by 9 grey picture at `path`.
fn write_png(path: &Path) -> PathBuf {
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), 16, 9);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(&[128; 16 * 9 * 4]).unwrap();
    std::fs::canonicalize(path).unwrap()
}

#[test]
fn template_apply_reports_empty_slots_and_slots_given_the_wrong_kind() {
    let root = root_with_template("template-apply-wrong");
    let (video, _) = clip_paths();
    let mut session = FileSession::with_roots(vec![root]);
    let answer = call_ok(&mut session, "template_apply", json!({"id": "t-mcp", "slots": [{"index": 2, "path": video}, {"index": 1, "text": "hi"}, {"index": 9, "path": video}]}));
    let codes: Vec<(u64, &str)> = answer["errors"].as_array().unwrap().iter().map(|error| (error["index"].as_u64().unwrap(), error["code"].as_str().unwrap())).collect();
    assert_eq!(codes, [(2, "wrong_kind"), (1, "wrong_kind"), (9, "no_slot")], "{answer}");
    assert_eq!(answer["empty_slots"], json!([1, 2]));
    let project = project_of(&mut session);
    assert!(project.tracks[0].clips.iter().all(|clip| clip.source.is_empty()));
}

#[test]
fn template_apply_refuses_an_unknown_id_a_stale_revision_and_unsaved_work() {
    let root = root_with_template("template-apply-refused");
    let mut session = FileSession::with_roots(vec![root]);
    assert_eq!(call_err(&mut session, "template_apply", json!({"id": "nope"})).code, "not_found");
    assert_eq!(call_err(&mut session, "template_apply", json!({"id": "t-mcp", "expected_revision": 7})).code, "stale_revision");
    let made: Value = call_ok(&mut session, "template_apply", json!({"id": "t-mcp"}));
    assert_eq!(made["empty_slots"], json!([1, 2]));
    assert_eq!(call_err(&mut session, "template_apply", json!({"id": "t-mcp"})).code, "unsaved_changes");
    call_ok(&mut session, "template_apply", json!({"id": "t-mcp", "discard_changes": true}));
}
