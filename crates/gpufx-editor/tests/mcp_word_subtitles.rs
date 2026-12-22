//! The tool of subtitles timed by word on a [`FileSession`]: the word times land in each clip's
//! karaoke, the segments are cut into clips, the whole call is one undo step, and times that do
//! not hold are refused with a message naming them and change nothing.

#[path = "mcp_common/mod.rs"]
mod common;

use common::*;
use engine::{KaraokeMode, Project};
use gpufx_editor::mcp::session::FileSession;
use serde_json::{json, Value};

const SECOND: i64 = 90_000;

fn project_of(session: &mut FileSession) -> Project {
    // The editor's flat view of the layer project, which these tests count clips by.
    view_of(session)
}

/// A root with a subtitle style `karaoke` that colours the spoken word, and a text style `plain`.
fn style_root() -> std::path::PathBuf {
    static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let root = scratch("word-subtitles");
        let write = |kind: &str, id: &str, items: &str| {
            let folder = root.join("packages").join(kind).join(id);
            std::fs::create_dir_all(&folder).unwrap();
            let manifest = format!(r#"{{"format":1,"type":"{kind}","id":"{id}","name":"{id}","version":"1.0.0","license":{{"spdx":"MIT","files":["LICENSE.txt"]}},"items":[{items}]}}"#);
            std::fs::write(folder.join("manifest.json"), manifest).unwrap();
        };
        write("subtitle-style", "subs", r#"{"id":"karaoke","name":"Karaoke","style":{"size":0.05},"layout":{"anchor_y":0.85,"max_width":0.9,"max_lines":2},"karaoke":{"mode":"color","active":{"color":[255,220,0,255]}}}"#);
        write("text-style", "styles", r#"{"id":"plain","name":"Plain","style":{"size":0.1}}"#);
        root
    })
    .clone()
}

/// A session holding a text of ten seconds, so there is a timeline for subtitles to sit on, and
/// its revision.
fn with_timeline() -> (FileSession, u64) {
    let mut session = FileSession::with_roots(vec![style_root()]);
    let added = call_ok(&mut session, "text_add", json!({"expected_revision": 0, "start": 0, "duration": 10 * SECOND, "content": "Base"}));
    let revision = revision(&added);
    (session, revision)
}

fn word(text: &str, start: i64, end: i64) -> Value {
    json!({"text": text, "start": start, "end": end})
}

fn speech() -> Value {
    json!([
        {"start": SECOND, "end": 4 * SECOND, "words": [word("Hello", SECOND, SECOND + 30_000), word("big", SECOND + 40_000, 2 * SECOND), word("wide", 2 * SECOND, 3 * SECOND), word("world", 3 * SECOND, 4 * SECOND)]},
        {"start": 5 * SECOND, "end": 6 * SECOND, "words": [word("Bye", 5 * SECOND, 6 * SECOND)]}
    ])
}

#[test]
fn words_become_clips_with_their_real_times_in_the_karaoke_of_the_style() {
    let (mut session, revision) = with_timeline();
    let added = call_ok(&mut session, "subtitle_add_words", json!({"expected_revision": revision, "style_id": "subs/karaoke", "segments": speech(), "max_words_per_clip": 3}));
    assert_eq!((added["cues"].as_u64(), added["adjusted"].as_u64()), (Some(3), Some(0)), "{added}");
    assert_eq!(added["track"], picture_track(1), "under the track of the text");
    assert_eq!(added["clips"], json!([clip_at(2, 0), clip_at(2, 1), clip_at(2, 2)]), "the cues are the clips of the one subtitle layer");
    let project = project_of(&mut session);
    let track = &project.tracks[1];
    assert!(track.is_subtitle());
    assert_eq!(track.subtitle.as_ref().unwrap().style.as_deref(), Some("subs/karaoke"));
    let contents: Vec<&str> = track.clips.iter().map(|clip| clip.text.as_ref().unwrap().content.as_str()).collect();
    assert_eq!(contents, vec!["Hello big wide", "world", "Bye"]);
    let first = &track.clips[0];
    assert_eq!((first.start.ticks(), first.duration.ticks()), (SECOND, 2 * SECOND));
    let karaoke = first.text.as_ref().unwrap().karaoke.as_ref().expect("the style's karaoke");
    assert_eq!(karaoke.mode, KaraokeMode::Color);
    let times: Vec<(i64, i64)> = karaoke.words.iter().map(|word| (word.start.ticks(), word.end.ticks())).collect();
    assert_eq!(times, vec![(0, 30_000), (40_000, SECOND), (SECOND, 2 * SECOND)], "uneven, as said, not shared by characters");
    // The subtitle layer is placed by the style's layout (decision 24), the cues not; the largest
    // cue pushes its frame out (user chốt 2026-12-19).
    let layers = layers_of(&mut session);
    let layer = layers.tracks.iter().flat_map(|track| &track.layers).find(|layer| layer.kind == engine::layer::LayerKind::Subtitle).expect("a subtitle layer");
    assert!(layer.motion.y > 0.7 && layer.frame.auto_size && layer.motion.anchor == [0.5, 0.5], "{:?} {:?}", layer.motion, layer.frame);
    // The second clip starts where its word does, not where the first clip ends.
    assert_eq!(track.clips[1].start.ticks(), 3 * SECOND);
}

#[test]
fn it_is_one_undo_step_and_clips_join_a_subtitle_track_with_its_style() {
    let (mut session, revision) = with_timeline();
    let first = call_ok(&mut session, "subtitle_add_words", json!({"expected_revision": revision, "style_id": "subs/karaoke", "segments": speech()}));
    assert_eq!(project_of(&mut session).tracks[1].clips.len(), 2);
    let second = call_ok(&mut session, "subtitle_add_words", json!({"expected_revision": self::revision(&first), "track": picture_track(1), "segments": [{"start": 7 * SECOND, "end": 8 * SECOND, "words": [word("More", 7 * SECOND, 8 * SECOND)]}]}));
    assert_eq!(second["clips"], json!([clip_at(2, 2)]));
    let project = project_of(&mut session);
    let added = project.tracks[1].clips[2].text.as_ref().unwrap();
    assert_eq!(added.karaoke.as_ref().map(|karaoke| karaoke.mode), Some(KaraokeMode::Color), "the track's style");
    // Running into a clip already there is refused and changes nothing.
    let overlap = call_err(&mut session, "subtitle_add_words", json!({"expected_revision": self::revision(&second), "track": picture_track(1), "segments": [{"start": 7 * SECOND + 1, "end": 7 * SECOND + 9, "words": [word("x", 7 * SECOND + 1, 7 * SECOND + 9)]}]}));
    assert_eq!(overlap.code, "overlap", "{overlap:?}");
    let undone = call_ok(&mut session, "undo", json!({"expected_revision": self::revision(&second)}));
    assert_eq!(project_of(&mut session).tracks[1].clips.len(), 2, "the second call was one step");
    call_ok(&mut session, "undo", json!({"expected_revision": self::revision(&undone)}));
    assert_eq!(project_of(&mut session).tracks.len(), 1, "and the first call another: the track is gone");
}

#[test]
fn without_a_style_the_times_are_kept_and_text_only_segments_and_line_breaks_work() {
    let (mut session, revision) = with_timeline();
    let segments = json!([
        {"start": SECOND, "end": 3 * SECOND, "words": [word("aa", SECOND, 1_500_00), word("bb", 150_000, 2 * SECOND), word("cc", 2 * SECOND, 3 * SECOND)]},
        {"start": 4 * SECOND, "end": 5 * SECOND, "text": "No words here"}
    ]);
    let added = call_ok(&mut session, "subtitle_add_words", json!({"expected_revision": revision, "segments": segments, "max_chars_per_line": 5}));
    assert_eq!(added["cues"], json!(2), "{added}");
    let project = project_of(&mut session);
    let clips = &project.tracks[1].clips;
    assert_eq!(clips[0].text.as_ref().unwrap().content, "aa bb\ncc", "lines broken at 5 characters, in one clip");
    let karaoke = clips[0].text.as_ref().unwrap().karaoke.as_ref().expect("the times are kept");
    assert_eq!((karaoke.mode, karaoke.words.len()), (KaraokeMode::None, 3));
    assert_eq!(clips[1].text.as_ref().unwrap().content, "No words here");
    assert!(clips[1].text.as_ref().unwrap().karaoke.is_none());
}

#[test]
fn times_and_params_that_do_not_hold_are_refused_naming_them() {
    let (mut session, revision) = with_timeline();
    let mut refuse = |arguments: Value| {
        let mut arguments = arguments;
        arguments["expected_revision"] = json!(revision);
        let error = call_err(&mut session, "subtitle_add_words", arguments);
        (error.code, error.message)
    };
    let seg = |start: i64, end: i64, words: Vec<Value>| json!({"start": start, "end": end, "words": words});
    let (code, message) = refuse(json!({"segments": [seg(SECOND, 2 * SECOND, vec![word("a", SECOND, 2 * SECOND + 1)])]}));
    assert_eq!(code, "invalid_params");
    assert!(message.contains("segments[0].words[0]") && message.contains("not inside"), "{message}");
    let (_, message) = refuse(json!({"segments": [seg(SECOND, 2 * SECOND, vec![word("a", SECOND, 1_000_00), word("b", 1_000_00, 1_100_00), word("c", 95_000, 120_000)])]}));
    assert!(message.contains("words[2] starts"), "{message}");
    let (_, message) = refuse(json!({"segments": [seg(SECOND, 11 * SECOND, vec![word("a", SECOND, 2 * SECOND)])]}));
    assert!(message.contains("after the end of the project"), "{message}");
    let (_, message) = refuse(json!({"segments": [seg(SECOND, 3 * SECOND, vec![word("a", SECOND, 2 * SECOND)]), seg(2 * SECOND, 4 * SECOND, vec![word("b", 2 * SECOND, 3 * SECOND)])]}));
    assert!(message.contains("segments[1] starts"), "{message}");
    let (_, message) = refuse(json!({"segments": [seg(SECOND, 2 * SECOND, vec![word("a b", SECOND, 2 * SECOND)])]}));
    assert!(message.contains("holds a space"), "{message}");
    assert_eq!(refuse(json!({"segments": []})).0, "invalid_params");
    assert_eq!(refuse(json!({"track": picture_track(0), "segments": [seg(SECOND, 2 * SECOND, vec![word("a", SECOND, 2 * SECOND)])]})).0, "invalid_params", "track 0 is not a subtitle track");
    assert_eq!(refuse(json!({"track": picture_track(9), "segments": [seg(SECOND, 2 * SECOND, vec![word("a", SECOND, 2 * SECOND)])]})).0, "track_not_found");
    assert_eq!(refuse(json!({"style_id": "styles/plain", "segments": [seg(SECOND, 2 * SECOND, vec![word("a", SECOND, 2 * SECOND)])]})).0, "invalid_params", "a text style is not a subtitle style");
    assert_eq!(project_of(&mut session).tracks.len(), 1, "nothing was added");
}
