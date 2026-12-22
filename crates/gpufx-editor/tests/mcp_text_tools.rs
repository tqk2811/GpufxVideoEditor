//! The tools of text clips on a [`FileSession`]: a text added is read back as it was asked for,
//! changing its size or colour is one undo step that carries its place along, and what no text can
//! be is refused with a clear code and changes nothing.

#[path = "mcp_common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use common::*;
use engine::{AnimationGroup, ClipPlacement, FontRef, Project, TextContent};
use gpufx_editor::mcp::session::FileSession;
use serde_json::{json, Value};

const SECOND: i64 = 90_000;

fn project_of(session: &mut FileSession) -> Project {
    // The editor's flat view of the layer project, which these tests count clips by.
    view_of(session)
}

fn text_of(session: &mut FileSession, track: usize, clip: usize) -> TextContent {
    project_of(session).tracks[track].clips[clip].text.clone().expect("a text clip")
}

fn animation_of(session: &mut FileSession, track: usize, clip: usize) -> engine::ClipAnimation {
    project_of(session).tracks[track].clips[clip].animation.clone()
}

fn placement_of(session: &mut FileSession, track: usize, clip: usize) -> ClipPlacement {
    project_of(session).tracks[track].clips[clip].placement.expect("a placed clip")
}

/// The text of clip `clip` ({layer, clip}) of the layer project.
fn text_in(session: &mut FileSession, clip: &Value) -> TextContent {
    layer_clip(session, clip).clip.text.clone().expect("a text clip")
}

fn animation_in(session: &mut FileSession, clip: &Value) -> engine::ClipAnimation {
    layer_clip(session, clip).clip.animation.clone()
}

fn layer_clip(session: &mut FileSession, clip: &Value) -> engine::layer::LayerClip {
    let layers = layers_of(session);
    let layer = engine::layer_edit::find_layer(&layers, engine::layer::LayerId(clip["layer"].as_u64().expect("a layer id"))).expect("the layer");
    layer.clips[clip["clip"].as_u64().expect("a clip index") as usize].clone()
}

/// A session with one text "Hello" of two seconds on a new track, and its revision.
fn with_text(session: &mut FileSession) -> u64 {
    revision(&call_ok(session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": 2 * SECOND, "content": "Hello"})))
}

#[test]
fn a_text_added_is_read_back_with_the_defaults_of_the_text_tab_and_its_natural_place() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let added = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": SECOND, "duration": 3 * SECOND, "content": "Hello\nworld"}));
    assert_eq!(added["clip"], clip_at(1, 0), "a new text layer took it");
    let project = project_of(&mut session);
    assert_eq!(project.tracks.len(), 1);
    assert_eq!(project.tracks[0].kind, engine::TrackKind::Text);
    let clip = &project.tracks[0].clips[0];
    assert!(clip.is_text());
    assert_eq!((clip.start.ticks(), clip.duration.ticks()), (SECOND, 3 * SECOND));
    let text = clip.text.clone().unwrap();
    assert_eq!(text, gpufx_editor::text_clip::default_text("Hello\nworld"));
    // The natural size, in the middle of the frame.
    let placement = clip.placement.expect("a place");
    assert!(placement.width > 0.0 && placement.width <= 1.0, "{placement:?}");
    assert!((placement.x + placement.width / 2.0 - 0.5).abs() < 1e-6, "{placement:?}");
    // The project JSON an agent reads shows the text.
    let value = call_ok(&mut session, "project_get", json!({}));
    assert_eq!(value["project"]["tracks"][0]["layers"][0]["clips"][0]["text"]["content"], "Hello\nworld");
}

#[test]
fn a_text_added_with_a_style_keeps_every_field_and_a_second_one_shares_a_free_track() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let style = json!({
        "size": 0.12, "color": [255, 0, 0, 255], "align": "left", "line_spacing": 1.5,
        "weight": 700, "italic": true, "transform": "uppercase", "letter_spacing": 0.1,
        "outline": {"color": [0, 0, 0, 255], "width": 0.05},
        "shadow": {"color": [0, 0, 0, 128], "offset": [0.05, 0.05], "blur": 0.1},
        "glow": {"color": [0, 255, 255, 255], "outer_color": [0, 0, 255, 0], "radius": 0.4},
        "animation": {"in": {"preset": "fade", "duration": 45_000}, "loop": {"preset": "pulse", "duration": SECOND}}
    });
    let first = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": SECOND, "content": "Title", "style": style}));
    let second = call_ok(&mut session, "text_add", json!({"expected_revision": revision(&first), "start": SECOND, "duration": SECOND, "content": "After"}));
    assert_eq!(second["clip"], clip_at(2, 0), "track absent: a layer of its own");
    assert_eq!(project_of(&mut session).tracks.len(), 1, "on the first track with room");
    let text = text_of(&mut session, 0, 0);
    assert_eq!(text.size, 0.12);
    assert_eq!(text.fill.main_color(), [255, 0, 0, 255]);
    assert_eq!(text.align, engine::TextAlign::Left);
    assert_eq!(text.line_spacing, 1.5);
    assert_eq!((text.weight, text.italic, text.transform, text.letter_spacing), (700, true, engine::TextTransform::Uppercase, 0.1));
    assert_eq!(text.outlines.first().map(|outline| outline.width), Some(0.05));
    assert_eq!(text.shadows.first().map(|shadow| shadow.blur), Some(0.1));
    assert_eq!(text.glow, Some(engine::TextGlow { color: [0, 255, 255, 255], outer_color: Some([0, 0, 255, 0]), radius: 0.4, intensity: 1.0, falloff: 2.0 }));
    assert_eq!(text.background, None);
    let animation = animation_of(&mut session, 0, 0);
    assert_eq!(animation.enter.map(|animation| (animation.preset, animation.duration.ticks())), Some(("fade".to_owned(), 45_000)));
    assert_eq!(animation.repeat.map(|animation| animation.preset), Some("pulse".to_owned()));
    assert!(animation.exit.is_none());
    // An overlap on the same track goes to a new one.
    let third = call_ok(&mut session, "text_add", json!({"expected_revision": revision(&second), "start": 0, "duration": SECOND, "content": "Over"}));
    assert_eq!(third["clip"], clip_at(3, 0));
    assert_eq!(project_of(&mut session).tracks.len(), 2, "an overlap makes a track");
}

#[test]
fn text_set_recolours_and_a_bigger_size_scales_the_place_around_its_centre_and_undo_restores_both() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let added = with_text(&mut session);
    let before_project = project_of(&mut session);
    let before = placement_of(&mut session, 0, 0);
    let output = &before_project.output;
    let aspect = f64::from(output.width) / f64::from(output.height);

    let recoloured = call_ok(&mut session, "text_set", json!({"expected_revision": added, "clip": clip_at(1, 0), "color": [0, 255, 0, 255]}));
    assert_eq!(recoloured["clip"], clip_at(1, 0));
    assert_eq!(text_of(&mut session, 0, 0).fill.main_color(), [0, 255, 0, 255]);
    assert_eq!(text_of(&mut session, 0, 0).content, "Hello", "what is absent stays");
    let same = placement_of(&mut session, 0, 0);
    assert!((same.width - before.width).abs() < 1e-9 && (same.x - before.x).abs() < 1e-9 && (same.y - before.y).abs() < 1e-9, "a colour does not move the text");

    let text_before = text_of(&mut session, 0, 0);
    let doubled = call_ok(&mut session, "text_set", json!({"expected_revision": revision(&recoloured), "clip": clip_at(1, 0), "size": 0.16}));
    let after = placement_of(&mut session, 0, 0);
    let text_after = text_of(&mut session, 0, 0);
    assert!((after.width / before.width - 2.0).abs() < 0.05, "twice the size, twice the width: {before:?} {after:?}");
    // The height follows the shape of the picture; the centre stays.
    let rect = |placement: ClipPlacement, text: &TextContent| {
        let pixels = gpufx_editor::text_shapes::TextShapes::default().shape(text, output.height).pixels;
        engine::PlacedRect::of(Some(placement), aspect, f64::from(pixels.0) / f64::from(pixels.1))
    };
    let (old, new) = (rect(before, &text_before), rect(after, &text_after));
    assert!((old.x + old.width / 2.0 - new.x - new.width / 2.0).abs() < 1e-6 && (old.y + old.height / 2.0 - new.y - new.height / 2.0).abs() < 1e-6, "{old:?} {new:?}");

    let undone = call_ok(&mut session, "undo", json!({"expected_revision": revision(&doubled)}));
    assert_eq!(placement_of(&mut session, 0, 0), same);
    assert_eq!(text_of(&mut session, 0, 0).size, 0.08, "the size and the place went back in one step");
    call_ok(&mut session, "undo", json!({"expected_revision": revision(&undone)}));
    assert_eq!(text_of(&mut session, 0, 0).fill.main_color(), [255, 255, 255, 255]);
}

#[test]
fn text_set_changes_the_content_and_takes_an_outline_and_an_animation_off_with_null() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let style = json!({"outline": {"color": [0, 0, 0, 255], "width": 0.1}, "animation": {"out": {"preset": "fade", "duration": 9000}}});
    let added = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": SECOND, "content": "Hi", "style": style}));
    let longer = call_ok(&mut session, "text_set", json!({"expected_revision": revision(&added), "clip": clip_at(1, 0), "content": "A much longer line"}));
    let width = |session: &mut FileSession| placement_of(session, 0, 0).width;
    assert_eq!(text_of(&mut session, 0, 0).content, "A much longer line");
    assert!(text_of(&mut session, 0, 0).outlines.first().is_some(), "the style stays");
    let wide = width(&mut session);
    assert!(wide > 0.2, "longer content draws wider: {wide}");
    call_ok(&mut session, "text_set", json!({"expected_revision": revision(&longer), "clip": clip_at(1, 0), "outline": null, "animation": {"out": null}}));
    let text = text_of(&mut session, 0, 0);
    assert!(text.outlines.first().is_none() && animation_of(&mut session, 0, 0).is_empty(), "{text:?}");
}

#[test]
fn text_set_turns_karaoke_on_with_word_times_and_refuses_times_that_do_not_fit() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let added = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": SECOND, "content": "one two"}));
    let karaoke = json!({"mode": "box", "active": {"color": [255, 0, 0, 255]}, "words": [{"start": 0, "end": 30000}, {"start": 30000, "end": 90000, "emphasis": true}]});
    let set = call_ok(&mut session, "text_set", json!({"expected_revision": revision(&added), "clip": clip_at(1, 0), "karaoke": karaoke}));
    let text = text_of(&mut session, 0, 0);
    let on = text.karaoke.expect("karaoke on");
    assert_eq!((on.mode, on.words.len(), on.words[1].emphasis), (engine::KaraokeMode::Box, 2, true));
    assert_eq!(on.active.and_then(|look| look.color), Some([255, 0, 0, 255]));
    let error = call_err(&mut session, "text_set", json!({"expected_revision": revision(&set), "clip": clip_at(1, 0), "karaoke": {"words": [{"start": 0, "end": 10}]}}));
    assert_eq!(error.code, "invalid_params", "{error:?}");
    call_ok(&mut session, "text_set", json!({"expected_revision": revision(&set), "clip": clip_at(1, 0), "karaoke": null}));
    assert_eq!(text_of(&mut session, 0, 0).karaoke, None);
}

#[test]
fn a_text_no_text_can_be_is_refused_with_a_clear_code_and_changes_nothing() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let current = with_text(&mut session);
    let known = project_of(&mut session);
    let clip = clip_at(1, 0);
    let add = |arguments: Value| {
        let mut call = json!({"expected_revision": current, "start": 5 * SECOND, "duration": SECOND, "content": "x"});
        for (name, value) in arguments.as_object().unwrap() {
            call[name] = value.clone();
        }
        call
    };
    let set = |arguments: Value| {
        let mut call = json!({"expected_revision": current, "clip": clip.clone()});
        for (name, value) in arguments.as_object().unwrap() {
            call[name] = value.clone();
        }
        call
    };

    for (tool, arguments, why) in [
        ("text_add", add(json!({"content": ""})), "empty content"),
        ("text_add", add(json!({"duration": 0})), "no duration"),
        ("text_add", add(json!({"style": {"size": 0}})), "size 0"),
        ("text_add", add(json!({"style": {"size": -0.1}})), "negative size"),
        ("text_add", add(json!({"style": {"line_spacing": 0}})), "line spacing 0"),
        ("text_add", add(json!({"style": {"color": [1, 2, 3]}})), "a colour of three numbers"),
        ("text_add", add(json!({"style": {"colour": [1, 2, 3, 4]}})), "a misnamed field"),
        ("text_add", add(json!({"style": {"animation": {"in": {"preset": "bounce", "duration": 9000}}}})), "a loop preset in the in group"),
        ("text_add", add(json!({"style": {"animation": {"loop": {"preset": "nope", "duration": 9000}}}})), "an unknown preset"),
        ("text_add", add(json!({"style": {"animation": {"out": {"preset": "fade", "duration": 0}}}})), "an animation of no length"),
        ("text_set", set(json!({"content": ""})), "empty content"),
        ("text_set", set(json!({"size": 0})), "size 0"),
        ("text_set", set(json!({"animation": {"loop": {"preset": "fade", "duration": 9000}}})), "an in preset in the loop group"),
        ("text_set", set(json!({})), "nothing to change"),
        ("text_set", set(json!({"font": {"kind": "file", "path": r"C:\no\such\font-123.ttf"}})), "a font file that is not there"),
        ("text_set", set(json!({"font": {"kind": "file", "path": "fonts/a.ttf"}})), "a relative font file"),
        ("text_set", set(json!({"font": {"kind": "file", "path": "//server/share/a.ttf"}})), "a font file on a network share"),
        ("text_add", add(json!({"style": {"font": {"kind": "file", "path": concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")}}})), "a file that is not a font"),
    ] {
        assert_eq!(call_err(&mut session, tool, arguments).code, "invalid_params", "{tool}: {why}");
    }
    let error = call_err(&mut session, "text_add", add(json!({"style": {"animation": {"in": {"preset": "bounce", "duration": 9000}}}})));
    assert!(error.message.contains("bounce") && error.message.contains("'in'") && error.message.contains("fade"), "names the preset, the group and the choices: {}", error.message);

    assert_eq!(call_err(&mut session, "text_set", set(json!({"clip": clip_at(1, 7), "size": 0.1}))).code, "clip_not_found");
    // A clip is named by its layer: a layer that is not there.
    assert_eq!(call_err(&mut session, "text_set", set(json!({"clip": clip_at(9, 0), "size": 0.1}))).code, "layer_not_found");
    assert_eq!(call_err(&mut session, "text_set", set(json!({"expected_revision": current - 1, "size": 0.1}))).code, "stale_revision");
    assert_eq!(call_err(&mut session, "text_add", add(json!({"track": picture_track(0), "start": 0}))).code, "overlap");
    assert_eq!(project_of(&mut session), known, "a refusal changes nothing");
}

#[test]
fn text_set_takes_a_font_file_that_reads() {
    let Some(arial) = std::env::var_os("WINDIR").map(|dir| std::path::Path::new(&dir).join("Fonts").join("arial.ttf")).filter(|path| path.is_file()) else {
        eprintln!("skipped: no arial.ttf");
        return;
    };
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let current = with_text(&mut session);
    let path = arial.to_string_lossy().into_owned();
    call_ok(&mut session, "text_set", json!({"expected_revision": current, "clip": clip_at(1, 0), "font": {"kind": "file", "path": path}}));
    assert_eq!(text_of(&mut session, 0, 0).font, FontRef::File { path });
}

#[test]
fn text_set_refuses_a_clip_that_is_not_text_and_text_add_an_audio_track() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let (video, _) = clip_paths();
    call_ok(&mut session, "track_add", json!({"expected_revision": 0, "kind": "video"}));
    call_ok(&mut session, "audio_track_add", json!({"expected_revision": 1}));
    let added = call_ok(&mut session, "clip_add", json!({"expected_revision": 2, "track": picture_track(0), "source": video, "start": 0, "duration": SECOND}));
    let error = call_err(&mut session, "text_set", json!({"expected_revision": revision(&added), "clip": clip_at(1, 0), "size": 0.1}));
    assert_eq!(error.code, "not_text");
    assert_ne!(call_err(&mut session, "text_add", json!({"expected_revision": revision(&added), "track": audio_track(0), "start": 0, "duration": SECOND, "content": "x"})).code, "invalid_params", "an audio track is the engine's refusal");
}

#[test]
fn font_list_puts_the_default_font_first_and_says_while_the_fonts_are_still_being_read() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let deadline = Instant::now() + Duration::from_secs(60);
    let list = loop {
        let list = call_ok(&mut session, "font_list", json!({}));
        assert_eq!(list["fonts"][0], json!({"kind": "default"}), "{list}");
        match list["state"].as_str() {
            Some("ready") => break list,
            Some("loading") => assert!(Instant::now() < deadline, "the font scan never ended"),
            other => panic!("unknown state {other:?}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let fonts = list["fonts"].as_array().unwrap();
    assert!(fonts[1..].iter().all(|font| (font["kind"] == "system" && font["family"].is_string()) || (font["kind"] == "pack" && font["file"].is_string())), "{list}");
    if let Some(font) = fonts.get(1) {
        // What the list names is what a text can use.
        let family = font["family"].as_str().unwrap();
        let used = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": SECOND, "content": "x", "style": {"font": font}}));
        assert_eq!(text_of(&mut session, 0, 0).font, FontRef::System { family: family.to_owned() });
        assert_eq!(revision(&used), 1);
    }
    let missing = call_err(&mut session, "text_add", json!({"expected_revision": if fonts.len() > 1 { 1 } else { 0 }, "start": 5 * SECOND, "duration": SECOND, "content": "x", "style": {"font": {"kind": "system", "family": "No Such Family 0xBEEF"}}}));
    assert_eq!(missing.code, "invalid_params", "the scan is over, so a family it did not find is refused");
}

#[test]
fn clip_animation_list_names_every_preset_with_its_group_and_default_duration() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let list = call_ok(&mut session, "clip_animation_list", json!({}));
    let presets = list["presets"].as_array().unwrap_or_else(|| panic!("no presets: {list}"));
    assert_eq!(presets.len(), engine::ANIMATION_PRESETS.len());
    for group in [AnimationGroup::Enter, AnimationGroup::Exit, AnimationGroup::Repeat] {
        let ids: Vec<&str> = presets.iter().filter(|preset| preset["group"] == group.name()).map(|preset| preset["id"].as_str().unwrap()).collect();
        assert_eq!(ids, gpufx_editor::text_clip::presets_of(group), "{}", group.name());
        assert!(!ids.is_empty());
    }
    for preset in presets {
        let known = engine::ANIMATION_PRESETS.iter().find(|known| known.id == preset["id"] && known.group.name() == preset["group"]).unwrap();
        assert_eq!(preset["default_duration"], known.default_duration.ticks(), "{preset}");
    }
    assert!(presets.iter().any(|preset| preset["id"] == "fade" && preset["group"] == "in"));
    assert!(presets.iter().any(|preset| preset["id"] == "bounce" && preset["group"] == "loop"));
    assert!(!presets.iter().any(|preset| preset["id"] == "bounce" && preset["group"] == "in"));
}

/// One second of 16-bit mono silence at 8 kHz, written as a WAV file.
fn silent_wav() -> String {
    const RATE: u32 = 8000;
    let data = RATE * 2;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    bytes.resize(bytes.len() + data as usize, 0);
    let path = scratch("animation-audio").join("silence.wav");
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn clip_animation_set_animates_a_video_clip_and_a_text_and_refuses_an_audio_clip() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let (video, _) = clip_paths();
    let audio = silent_wav();
    call_ok(&mut session, "track_add", json!({"expected_revision": 0, "kind": "video"}));
    call_ok(&mut session, "audio_track_add", json!({"expected_revision": 1}));
    call_ok(&mut session, "clip_add", json!({"expected_revision": 2, "track": picture_track(0), "source": video, "start": 0, "duration": SECOND}));
    let added = call_ok(&mut session, "clip_add", json!({"expected_revision": 3, "track": audio_track(0), "source": audio, "start": 0, "duration": SECOND}));
    let current = revision(&added);

    let set = call_ok(&mut session, "clip_animation_set", json!({"expected_revision": current, "clip": clip_at(1, 0), "in": {"preset": "fade", "duration": SECOND / 4}, "loop": {"preset": "bounce", "duration": SECOND / 2}}));
    let animation = animation_of(&mut session, 0, 0);
    assert_eq!(animation.enter, Some(engine::AnimationRef { preset: "fade".into(), duration: engine::Time::from_ticks(SECOND / 4) }));
    assert_eq!(animation.repeat.as_ref().map(|value| value.preset.as_str()), Some("bounce"));
    assert_eq!(animation.exit, None);

    let set = call_ok(&mut session, "clip_animation_set", json!({"expected_revision": revision(&set), "clip": clip_at(1, 0), "loop": null}));
    let animation = animation_of(&mut session, 0, 0);
    assert!(animation.enter.is_some() && animation.repeat.is_none(), "an absent group stays, null takes one off: {animation:?}");
    let current = revision(&set);

    let audio_error = call_err(&mut session, "clip_animation_set", json!({"expected_revision": current, "clip": audio_clip(0, 0), "in": {"preset": "fade", "duration": SECOND / 4}}));
    assert_eq!(audio_error.code, "invalid_params");
    assert!(audio_error.message.contains("audio"), "{}", audio_error.message);
    let wrong_group = call_err(&mut session, "clip_animation_set", json!({"expected_revision": current, "clip": clip_at(1, 0), "in": {"preset": "bounce", "duration": SECOND}}));
    assert_eq!(wrong_group.code, "invalid_params");
    assert!(wrong_group.message.contains("clip_animation_list"), "{}", wrong_group.message);
    assert_eq!(call_err(&mut session, "clip_animation_set", json!({"expected_revision": current, "clip": clip_at(1, 0)})).code, "invalid_params");
    assert!(animation_of(&mut session, 1, 0).is_empty());

    let text = call_ok(&mut session, "text_add", json!({"expected_revision": current, "start": 2 * SECOND, "duration": SECOND, "content": "Hi"}));
    let clip = text["clip"].clone();
    call_ok(&mut session, "clip_animation_set", json!({"expected_revision": revision(&text), "clip": clip, "out": {"preset": "fade", "duration": SECOND / 4}}));
    assert_eq!(animation_in(&mut session, &clip).exit.map(|value| value.preset), Some("fade".to_owned()));
}

#[test]
fn clip_animation_set_takes_a_negative_in_as_a_hold_and_refuses_a_negative_loop() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let (video, _) = clip_paths();
    call_ok(&mut session, "track_add", json!({"expected_revision": 0, "kind": "video"}));
    call_ok(&mut session, "clip_add", json!({"expected_revision": 1, "track": picture_track(0), "source": video, "start": 0, "duration": SECOND}));
    let added = call_ok(&mut session, "clip_add", json!({"expected_revision": 2, "track": picture_track(0), "source": video, "start": SECOND, "duration": SECOND}));
    let set = call_ok(&mut session, "clip_animation_set", json!({"expected_revision": revision(&added), "clip": clip_at(1, 0), "in": {"preset": "fade", "duration": -SECOND / 2}}));
    let project = project_of(&mut session);
    let clips = &project.tracks[0].clips;
    assert_eq!((clips[0].duration, clips[0].hold_start()), (engine::Time::from_ticks(SECOND + SECOND / 2), engine::Time::from_ticks(SECOND / 2)));
    assert_eq!(clips[1].start, engine::Time::from_ticks(SECOND + SECOND / 2), "the next clip moved by the hold");
    let refused = call_err(&mut session, "clip_animation_set", json!({"expected_revision": revision(&set), "clip": clip_at(1, 0), "loop": {"preset": "bounce", "duration": -SECOND}}));
    assert_eq!(refused.code, "invalid_params");
    assert!(refused.message.contains("negative"), "{}", refused.message);
}

#[test]
fn a_hold_and_a_transition_on_one_cut_say_what_they_took_away() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let (video, _) = clip_paths();
    call_ok(&mut session, "track_add", json!({"expected_revision": 0, "kind": "video"}));
    call_ok(&mut session, "clip_add", json!({"expected_revision": 1, "track": picture_track(0), "source": video, "start": 0, "duration": SECOND}));
    let added = call_ok(&mut session, "clip_add", json!({"expected_revision": 2, "track": picture_track(0), "source": video, "start": SECOND, "duration": SECOND}));
    let package = "xfade";
    let transition = call_ok(&mut session, "transition_add", json!({"expected_revision": revision(&added), "after_layer": 1, "package": package}));
    assert_eq!(transition["released_holds"], json!([]));
    let held = call_ok(&mut session, "clip_animation_set", json!({"expected_revision": revision(&transition), "clip": clip_at(1, 0), "out": {"preset": "fade", "duration": -SECOND / 4}}));
    assert_eq!(held["removed_transitions"], json!([{"after": clip_at(1, 0), "package": package}]));
    let again = call_ok(&mut session, "transition_add", json!({"expected_revision": revision(&held), "after_layer": 1, "package": package}));
    assert_eq!(again["released_holds"], json!([{"clip": clip_at(1, 0), "group": "out"}]));
}

#[test]
fn clip_animation_set_refuses_a_pack_preset_that_is_not_for_the_kind_of_clip() {
    let root = scratch("animation-applies-to");
    let folder = root.join("packages/clip-animation/kinds");
    let item = |id: &str, applies_to: &str| format!(r#"{{"id":"{id}","name":"{id}","kind":"in","default_duration":0.5,"applies_to":{applies_to},"curve":{{"tracks":{{"opacity":[{{"t":0,"value":0}},{{"t":1,"value":1}}]}}}}}}"#);
    let manifest = format!(
        r#"{{"format":1,"type":"clip-animation","id":"kinds","name":"Kinds","version":"1.0.0","license":{{"spdx":"MIT","files":["LICENSE.txt"]}},"items":[{},{}]}}"#,
        item("sticker-only", r#"["sticker"]"#),
        item("video-ok", r#"["video","text"]"#)
    );
    d3d12_backend::write_clip_animation_pack(&folder, &manifest);
    let mut session = FileSession::with_roots(vec![root]);
    let (video, _) = clip_paths();
    call_ok(&mut session, "track_add", json!({"expected_revision": 0, "kind": "video"}));
    let added = call_ok(&mut session, "clip_add", json!({"expected_revision": 1, "track": picture_track(0), "source": video, "start": 0, "duration": SECOND}));
    let current = revision(&added);

    let refused = call_err(&mut session, "clip_animation_set", json!({"expected_revision": current, "clip": clip_at(1, 0), "in": {"preset": "kinds/sticker-only", "duration": SECOND / 4}}));
    assert_eq!(refused.code, "invalid_params");
    assert!(refused.message.contains("not offered for video"), "{}", refused.message);
    assert!(animation_of(&mut session, 0, 0).is_empty());

    call_ok(&mut session, "clip_animation_set", json!({"expected_revision": current, "clip": clip_at(1, 0), "in": {"preset": "kinds/video-ok", "duration": SECOND / 4}}));
    assert_eq!(animation_of(&mut session, 0, 0).enter.map(|value| value.preset), Some("kinds/video-ok".to_owned()));
}

/// A root with a text style pack `styles` (item `bold`) and a subtitle style pack `subs` (item
/// `low`, anchored at 0.85 of the frame height). Built once: the tests that share it run at the
/// same time, and building it again would delete it under the others.
fn style_root() -> std::path::PathBuf {
    static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(build_style_root).clone()
}

fn build_style_root() -> std::path::PathBuf {
    let root = scratch("text-styles");
    let write = |kind: &str, id: &str, items: &str| {
        let folder = root.join("packages").join(kind).join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let manifest = format!(r#"{{"format":1,"type":"{kind}","id":"{id}","name":"{id}","version":"1.0.0","license":{{"spdx":"MIT","files":["LICENSE.txt"]}},"items":[{items}]}}"#);
        std::fs::write(folder.join("manifest.json"), manifest).unwrap();
    };
    write("text-style", "styles", r#"{"id":"bold","name":"Bold","preview_text":"Bold!","style":{"size":0.1,"color":[255,0,0,255],"weight":800,"outline":{"color":[0,0,0,255],"width":0.1}},"animation":{"in":{"preset":"pop","duration":0.5}}}"#);
    write("subtitle-style", "subs", r#"{"id":"low","name":"Low","style":{"size":0.05,"background":{"color":[0,0,0,160],"padding":0.2,"radius":0.1}},"layout":{"anchor_y":0.85,"max_width":0.9,"max_lines":2}}"#);
    root
}

#[test]
fn text_style_list_names_the_installed_styles_by_type() {
    let mut session = FileSession::with_roots(vec![style_root()]);
    let all = call_ok(&mut session, "text_style_list", json!({}));
    assert_eq!(all["state"], "ready");
    let ids: Vec<&str> = all["styles"].as_array().unwrap().iter().map(|style| style["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["styles/bold", "subs/low"]);
    let bold = &all["styles"][0];
    assert_eq!((bold["type"].as_str(), bold["preview_text"].as_str(), bold["style"]["weight"].as_u64()), (Some("text"), Some("Bold!"), Some(800)));
    assert_eq!(bold["animation"]["in"]["preset"], "pop");
    assert_eq!(bold["animation"]["in"]["duration"], json!(SECOND / 2), "in ticks");
    let subtitles = call_ok(&mut session, "text_style_list", json!({"type": "subtitle"}));
    assert_eq!(subtitles["styles"].as_array().unwrap().len(), 1);
    assert_eq!(subtitles["styles"][0]["layout"]["anchor_y"], json!(0.85));
    assert_eq!(call_err(&mut session, "text_style_list", json!({"type": "poster"})).code, "invalid_params");
}

#[test]
fn a_style_id_copies_the_style_and_the_other_fields_override_it() {
    let mut session = FileSession::with_roots(vec![style_root()]);
    let added = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": 2 * SECOND, "content": "Hi", "style": {"style_id": "styles/bold", "size": 0.2}}));
    let text = text_of(&mut session, 0, 0);
    assert_eq!((text.content.as_str(), text.size, text.weight, text.fill.main_color()), ("Hi", 0.2, 800, [255, 0, 0, 255]), "size given overrides the style's");
    assert!(text.outlines.first().is_some());
    assert_eq!(animation_of(&mut session, 0, 0).enter.map(|value| value.preset), Some("pop".to_owned()));

    let set = call_ok(&mut session, "text_set", json!({"expected_revision": revision(&added), "clip": clip_at(1, 0), "style_id": "subs/low"}));
    let text = text_of(&mut session, 0, 0);
    assert_eq!((text.content.as_str(), text.size, text.weight), ("Hi", 0.05, 400), "the whole style is copied");
    assert!(text.outlines.first().is_none() && text.background.is_some());
    assert_eq!(animation_of(&mut session, 0, 0).enter.map(|value| value.preset), Some("pop".to_owned()), "a style without animations keeps the clip's");
    let placement = placement_of(&mut session, 0, 0);
    // Its middle is at the anchor: it starts a little above it, centred across.
    assert!(placement.y > 0.7 && placement.y < 0.85, "a subtitle style moves the text to its anchor: {placement:?}");
    assert!((placement.x + placement.width / 2.0 - 0.5).abs() < 1e-6, "{placement:?}");

    let refused = call_err(&mut session, "text_set", json!({"expected_revision": revision(&set), "clip": clip_at(1, 0), "style_id": "styles/gone"}));
    assert_eq!(refused.code, "invalid_params");
    assert!(refused.message.contains("text_style_list"), "{}", refused.message);
    assert_eq!(text_of(&mut session, 0, 0), text, "a refused call changes nothing");
}

#[test]
fn the_schemas_of_the_text_tools_name_every_field_an_agent_may_give() {
    let tools = gpufx_editor::mcp::tools::all_tools();
    let schema = |name: &str| Value::Object(tools.iter().find(|tool| tool.name == name).unwrap().tool().input_schema.as_ref().clone());
    let set = schema("text_set");
    for field in ["expected_revision", "clip", "content", "font", "size", "color", "outline", "background", "shadow", "glow", "align", "line_spacing", "weight", "italic", "transform", "letter_spacing", "animation", "style_id", "fill", "outlines", "shadows", "inner_shadows", "bloom"] {
        assert!(set["properties"][field].is_object(), "text_set has no {field}: {set}");
    }
    let add = schema("text_add");
    assert!(add["required"].as_array().unwrap().iter().all(|name| ["expected_revision", "start", "duration", "content"].contains(&name.as_str().unwrap())), "track and style are optional: {add}");
    let animation = add.to_string();
    assert!(animation.contains("\"in\"") && animation.contains("\"out\"") && animation.contains("\"loop\""), "{add}");
}

const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\n<i>One</i>\n\n2\n00:00:03,000 --> 00:00:04,000\nTwo\n\n3\nbroken\n";

#[test]
fn subtitles_are_imported_restyled_and_exported() {
    let mut session = FileSession::with_roots(vec![style_root()]);
    let imported = call_ok(&mut session, "subtitle_import_srt", json!({"expected_revision": 0, "content": SRT}));
    assert_eq!((imported["track"].clone(), imported["cues"].as_u64()), (picture_track(0), Some(2)));
    assert_eq!(imported["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(imported["warnings"][0]["skipped"], true);
    assert!(imported["warnings"][0]["message"].as_str().unwrap().contains("line 9"), "{imported}");
    let project = project_of(&mut session);
    assert!(project.tracks[0].is_subtitle());
    assert_eq!(project.tracks[0].clips[0].text.as_ref().unwrap().content, "One");

    // A cue given a style of its own keeps it when the track gets one.
    let own = call_ok(&mut session, "text_set", json!({"expected_revision": revision(&imported), "clip": clip_at(1, 0), "style_id": "styles/bold"}));
    assert!(text_of(&mut session, 0, 0).own_style);
    let set = call_ok(&mut session, "subtitle_set_style", json!({"expected_revision": revision(&own), "track": picture_track(0), "style_id": "subs/low"}));
    assert_eq!(set["restyled"], 1);
    assert_eq!(text_of(&mut session, 0, 0).weight, 800);
    assert!(text_of(&mut session, 0, 1).background.is_some());
    assert_eq!(project_of(&mut session).tracks[0].subtitle.as_ref().unwrap().style.as_deref(), Some("subs/low"));
    let all = call_ok(&mut session, "subtitle_set_style", json!({"expected_revision": revision(&set), "track": picture_track(0), "style_id": "subs/low", "all": true}));
    assert_eq!(all["restyled"], 2);
    assert!(!text_of(&mut session, 0, 0).own_style);

    let out = scratch("subtitle-export").join("out.srt");
    let _ = std::fs::remove_file(&out);
    let exported = call_ok(&mut session, "subtitle_export_srt", json!({"track": picture_track(0), "path": out}));
    let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\nOne\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nTwo\r\n\r\n";
    assert_eq!(exported["srt"], srt);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), srt);
    assert_eq!(call_err(&mut session, "subtitle_export_srt", json!({"track": picture_track(0), "path": out})).code, "file_exists");

    // From a file, in a style.
    let file = scratch("subtitle-import").join("in.srt");
    std::fs::write(&file, format!("\u{feff}{}", SRT.replace('\n', "\r\n"))).unwrap();
    let from_file = call_ok(&mut session, "subtitle_import_srt", json!({"expected_revision": revision(&all), "path": file, "style_id": "subs/low"}));
    assert_eq!((from_file["track"].clone(), from_file["cues"].as_u64()), (picture_track(1), Some(2)));
    assert!(text_of(&mut session, 1, 0).background.is_some());
}

#[test]
fn bad_subtitle_calls_are_refused() {
    let mut session = FileSession::with_roots(vec![style_root()]);
    assert_eq!(call_err(&mut session, "subtitle_import_srt", json!({"expected_revision": 0})).code, "invalid_params");
    assert_eq!(call_err(&mut session, "subtitle_import_srt", json!({"expected_revision": 0, "content": "nothing"})).code, "invalid_params");
    assert_eq!(call_err(&mut session, "subtitle_import_srt", json!({"expected_revision": 0, "content": SRT, "style_id": "styles/bold"})).code, "invalid_params", "a text style is not a subtitle style");
    let added = with_text(&mut session);
    assert_eq!(call_err(&mut session, "subtitle_set_style", json!({"expected_revision": added, "track": picture_track(0), "style_id": "subs/low"})).code, "invalid_params", "not a subtitle track");
    assert_eq!(call_err(&mut session, "subtitle_export_srt", json!({"track": picture_track(0)})).code, "invalid_params");
    assert_eq!(call_err(&mut session, "subtitle_export_srt", json!({"track": picture_track(4)})).code, "track_not_found");
}

#[test]
fn text_set_sets_every_layer_of_the_look_and_the_old_fields_still_change_the_first() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let current = with_text(&mut session);
    let clip = clip_at(1, 0);
    let gold = json!({"kind": "gradient", "stops": [{"position": 0.0, "color": [255, 220, 0, 255]}, {"position": 1.0, "color": [160, 80, 0, 255]}], "angle": 90});
    let set = call_ok(&mut session, "text_set", json!({
        "expected_revision": current, "clip": clip,
        "fill": gold,
        "outlines": [{"width": 0.05, "paint": {"kind": "solid", "color": [0, 0, 0, 255]}}, {"width": 0.1, "paint": {"kind": "texture", "image": {"kind": "pack", "pack": "neon", "file": "glow.png", "pack_type": "subtitle-style"}, "fit": "tile", "scale": 0.5}}],
        "shadows": [{"offset": [0.03, 0.04], "blur": 0.1, "paint": {"kind": "solid", "color": [0, 0, 0, 128]}, "outlines": [{"width": 0.02, "paint": {"kind": "solid", "color": [255, 0, 0, 255]}}]}, {"distance": 0.2, "angle": -45, "paint": {"kind": "solid", "color": [0, 0, 0, 64]}}],
        "inner_shadows": [{"distance": 0.02, "angle": 90, "blur": 0.01, "paint": {"kind": "solid", "color": [0, 0, 0, 200]}}],
        "bloom": {"color": [255, 0, 255, 255], "strength": 0.8}
    }));
    let text = text_of(&mut session, 0, 0);
    let engine::TextPaint::Gradient { stops, angle, per_glyph } = &text.fill else { panic!("{:?}", text.fill) };
    assert_eq!((stops.len(), *angle, *per_glyph), (2, 90.0, false), "a gradient runs across the whole text by default");
    assert_eq!(text.outlines.len(), 2);
    let engine::TextPaint::Texture(texture) = &text.outlines[1].paint else { panic!("{:?}", text.outlines[1].paint) };
    assert_eq!((texture.fit, texture.scale, texture.opacity), (engine::TextureFit::Tile, 0.5, 1.0));
    assert_eq!(texture.image, engine::TextImageRef::Pack { pack: "neon".to_owned(), file: "glow.png".to_owned(), pack_type: engine::TexturePackType::SubtitleStyle });
    assert!((text.shadows[0].distance - 0.05).abs() < 1e-6, "an offset of 3 by 4 hundredths lies 5 away: {:?}", text.shadows[0]);
    assert_eq!((text.shadows[0].outlines.len(), text.shadows[1].angle), (1, -45.0));
    assert_eq!(text.inner_shadows[0].angle, 90.0);
    let bloom = text.bloom.expect("a bloom");
    assert_eq!((bloom.strength, bloom.range), (0.8, 0.4), "an absent range is the default");
    // The old outline field changes only the first outline; null takes the bloom off.
    let next = call_ok(&mut session, "text_set", json!({"expected_revision": revision(&set), "clip": clip, "outline": {"color": [9, 9, 9, 255], "width": 0.03}, "bloom": null}));
    let text = text_of(&mut session, 0, 0);
    assert_eq!((text.outlines.len(), text.outlines[0].width, text.bloom), (2, 0.03, None));
    call_ok(&mut session, "text_set", json!({"expected_revision": revision(&next), "clip": clip, "shadows": [], "inner_shadows": []}));
    let text = text_of(&mut session, 0, 0);
    assert!(text.shadows.is_empty() && text.inner_shadows.is_empty());
    let value = call_ok(&mut session, "project_get", json!({}));
    assert_eq!(value["project"]["tracks"][0]["layers"][0]["clips"][0]["text"]["fill"]["kind"], "gradient", "project_get shows the layers");
}

#[test]
fn text_set_cuts_a_texture_per_glyph_flips_it_and_puts_a_base_under_it() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let current = with_text(&mut session);
    let stops = json!([{"position": 0.0, "color": [255, 0, 0, 255]}, {"position": 1.0, "color": [0, 0, 255, 255]}]);
    call_ok(&mut session, "text_set", json!({
        "expected_revision": current, "clip": clip_at(1, 0),
        "fill": {"kind": "texture", "image": {"kind": "pack", "pack": "neon", "file": "glow.png"}, "fit": "glyph", "cells": 4, "flip_x": true, "flip_y": true,
                 "base": {"kind": "gradient", "stops": stops, "angle": 90, "per_glyph": true}},
        "outlines": [{"width": 0.05, "paint": {"kind": "gradient", "stops": stops, "per_glyph": true}}]
    }));
    let text = text_of(&mut session, 0, 0);
    let engine::TextPaint::Texture(texture) = &text.fill else { panic!("{:?}", text.fill) };
    assert_eq!((texture.fit, texture.cells, texture.flip_x, texture.flip_y), (engine::TextureFit::Glyph, 4, true, true));
    let Some(engine::TextPaint::Gradient { angle, per_glyph, .. }) = texture.base.as_deref() else { panic!("{:?}", texture.base) };
    assert_eq!((*angle, *per_glyph), (90.0, true));
    assert!(matches!(text.outlines[0].paint, engine::TextPaint::Gradient { per_glyph: true, .. }), "{:?}", text.outlines[0].paint);
}

#[test]
fn layers_no_text_can_have_are_refused_and_change_nothing() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let current = with_text(&mut session);
    let known = project_of(&mut session);
    let solid = json!({"kind": "solid", "color": [0, 0, 0, 255]});
    let outline = json!({"width": 0.05, "paint": solid});
    for (arguments, why) in [
        (json!({"fill": solid, "color": [1, 2, 3, 255]}), "color with fill"),
        (json!({"outlines": [outline], "outline": {"color": [0, 0, 0, 255], "width": 0.1}}), "outline with outlines"),
        (json!({"outlines": [outline, outline, outline, outline, outline]}), "five outlines"),
        (json!({"outlines": [{"width": 0.6, "paint": solid}]}), "an outline too wide"),
        (json!({"fill": {"kind": "gradient", "stops": [{"position": 0.0, "color": [0, 0, 0, 255]}]}}), "a gradient of one stop"),
        (json!({"fill": {"kind": "gradient", "stops": [{"position": 0.8, "color": [0, 0, 0, 255]}, {"position": 0.2, "color": [0, 0, 0, 255]}]}}), "stops going back"),
        (json!({"fill": {"kind": "texture", "image": {"kind": "file", "path": "pictures/a.png"}}}), "a relative texture file"),
        (json!({"fill": {"kind": "texture", "image": {"kind": "file", "path": "//server/share/a.png"}}}), "a texture file on a network share"),
        (json!({"fill": {"kind": "texture", "image": {"kind": "pack", "pack": "p", "file": "a.png"}, "scale": 0}}), "a texture of scale 0"),
        (json!({"fill": {"kind": "texture", "image": {"kind": "pack", "pack": "p", "file": "a.png"}, "fit": "glyph", "cells": 0}}), "a texture of no cells"),
        (json!({"fill": {"kind": "texture", "image": {"kind": "pack", "pack": "p", "file": "a.png"}, "base": {"kind": "texture", "image": {"kind": "pack", "pack": "p", "file": "a.png"}}}}), "a texture as base"),
        (json!({"shadows": [{"offset": [0.1, 0.1], "distance": 0.1, "paint": solid}]}), "offset with distance"),
        (json!({"shadows": [{"distance": 5.0, "paint": solid}]}), "a shadow too far"),
        (json!({"inner_shadows": [{"blur": -1.0, "paint": solid}]}), "a negative blur"),
        (json!({"bloom": {"color": [0, 0, 0, 255], "strength": 2.0}}), "a bloom too strong"),
        (json!({"fill": {"kind": "plaid"}}), "an unknown paint"),
    ] {
        let mut call = json!({"expected_revision": current, "clip": clip_at(1, 0)});
        for (name, value) in arguments.as_object().unwrap() {
            call[name] = value.clone();
        }
        assert_eq!(call_err(&mut session, "text_set", call).code, "invalid_params", "{why}");
    }
    let error = call_err(&mut session, "text_set", json!({"expected_revision": current, "clip": clip_at(1, 0), "outlines": [{"width": 0.6, "paint": solid}]}));
    assert!(error.message.contains("outlines[0].width"), "names the field: {}", error.message);
    assert_eq!(project_of(&mut session), known, "a refusal changes nothing");
    // text_add takes the layers in its style.
    let added = call_ok(&mut session, "text_add", json!({"expected_revision": current, "start": 5 * SECOND, "duration": SECOND, "content": "x", "style": {"fill": {"kind": "gradient", "stops": [{"position": 0.0, "color": [255, 0, 0, 255]}, {"position": 1.0, "color": [0, 0, 255, 255]}]}, "bloom": {"color": [255, 255, 255, 255]}}}));
    let text = text_in(&mut session, &added["clip"]);
    assert!(matches!(text.fill, engine::TextPaint::Gradient { .. }) && text.bloom.is_some(), "{text:?}");
}

#[test]
fn text_style_list_keeps_the_styles_matching_the_filter() {
    let mut session = FileSession::with_roots(vec![style_root()]);
    let ids = |session: &mut FileSession, params: Value| -> Vec<String> {
        let list = call_ok(session, "text_style_list", params);
        list["styles"].as_array().unwrap().iter().map(|style| style["id"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(ids(&mut session, json!({"filter": "LÔW"})), ["subs/low"], "case and accents are ignored");
    assert_eq!(ids(&mut session, json!({"filter": "styles"})), ["styles/bold"], "the pack is searched");
    assert_eq!(ids(&mut session, json!({"filter": "bold", "type": "subtitle"})), Vec::<String>::new());
    assert_eq!(ids(&mut session, json!({"filter": ""})), ["styles/bold", "subs/low"]);
}

#[test]
fn clip_animation_list_keeps_the_presets_matching_the_filter_best_first() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let list = call_ok(&mut session, "clip_animation_list", json!({"filter": "FADE"}));
    let presets = list["presets"].as_array().unwrap();
    assert!(!presets.is_empty(), "{list}");
    assert_eq!(presets[0]["id"], "fade", "the exact name comes first: {list}");
    let loops = call_ok(&mut session, "clip_animation_list", json!({"filter": "bounce loop"}));
    let loops = loops["presets"].as_array().unwrap();
    assert!(loops.iter().any(|preset| preset["id"] == "bounce"));
    assert!(loops.iter().all(|preset| preset["group"] == "loop"), "every word must match");
    // limit cuts after ranking: the best match is kept, not the first preset in list order.
    let best = call_ok(&mut session, "clip_animation_list", json!({"filter": "fade", "limit": 1}));
    assert_eq!(best["presets"], json!([presets[0]]), "{best}");
}

#[test]
fn font_list_keeps_the_fonts_matching_the_filter() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let deadline = Instant::now() + Duration::from_secs(60);
    let list = loop {
        let list = call_ok(&mut session, "font_list", json!({}));
        if list["state"] == "ready" {
            break list;
        }
        assert!(Instant::now() < deadline, "the font scan never ended");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(call_ok(&mut session, "font_list", json!({"filter": "default"}))["fonts"], json!([{"kind": "default"}]));
    assert_eq!(call_ok(&mut session, "font_list", json!({"filter": "no such font 0xbeef"}))["fonts"], json!([]));
    if let Some(family) = list["fonts"].as_array().unwrap().iter().find(|font| font["kind"] == "system").and_then(|font| font["family"].as_str()) {
        let found = call_ok(&mut session, "font_list", json!({"filter": family.to_uppercase()}));
        assert_eq!(found["fonts"][0], json!({"kind": "system", "family": family}), "{found}");
    }
}

#[test]
fn a_list_tool_keeps_the_first_limit_items_after_ranking() {
    let mut session = FileSession::with_roots(vec![style_root()]);
    let styles = call_ok(&mut session, "text_style_list", json!({"limit": 1}));
    assert_eq!(styles["styles"].as_array().unwrap().len(), 1);
    assert_eq!(styles["styles"][0]["id"], "styles/bold");
    let low = call_ok(&mut session, "text_style_list", json!({"filter": "low", "limit": 5}));
    assert_eq!(low["styles"].as_array().unwrap().len(), 1);
    let presets = call_ok(&mut session, "clip_animation_list", json!({"limit": 2}));
    assert_eq!(presets["presets"].as_array().unwrap().len(), 2);
    let fonts = call_ok(&mut session, "font_list", json!({"limit": 1}));
    assert_eq!(fonts["fonts"], json!([{"kind": "default"}]));
    for tool in ["text_style_list", "clip_animation_list", "font_list", "asset_list", "packages_list"] {
        assert_eq!(call_err(&mut session, tool, json!({"limit": 0})).code, "invalid_params", "{tool}");
    }
}
