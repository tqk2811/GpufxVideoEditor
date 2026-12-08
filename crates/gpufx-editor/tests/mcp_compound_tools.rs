//! The compound tools on a [`FileSession`]: compound_make and compound_break.

#[path = "mcp_common/mod.rs"]
mod common;

use common::*;
use engine::Project;
use gpufx_editor::mcp::session::FileSession;
use serde_json::json;

fn project_of(session: &mut FileSession) -> Project {
    serde_json::from_value(call_ok(session, "project_get", json!({}))["project"].clone()).expect("a project")
}

#[test]
fn compound_make_then_compound_break_gives_the_project_back() {
    let mut session = FileSession::with_roots(vec![packages_root()]);
    let first = call_ok(&mut session, "adjustment_add", json!({"expected_revision": 0, "start": 0, "duration": 90_000}));
    let track = call_ok(&mut session, "track_add", json!({"expected_revision": revision(&first), "kind": "video"}));
    let second = call_ok(&mut session, "adjustment_add", json!({"expected_revision": revision(&track), "track": 1, "start": 45_000, "duration": 90_000}));
    let before = project_of(&mut session);
    let made = call_ok(&mut session, "compound_make", json!({"expected_revision": revision(&second), "clips": [{"track": 0, "clip": 0}, {"track": 1, "clip": 0}]}));
    assert_eq!(made["clip"], json!({"track": 1, "clip": 0}));
    let project = project_of(&mut session);
    assert_eq!(project.compounds.len(), 1);
    assert!(project.tracks[0].clips.is_empty());
    let clip = &project.tracks[1].clips[0];
    assert_eq!((clip.source.as_str(), clip.duration), ("compound:1", engine::Time::from_ticks(135_000)));
    assert_eq!(call_err(&mut session, "compound_break", json!({"expected_revision": revision(&made), "clip": {"track": 1, "clip": 5}})).code, "clip_not_found");
    let broken = call_ok(&mut session, "compound_break", json!({"expected_revision": revision(&made), "clip": {"track": 1, "clip": 0}}));
    assert!(revision(&broken) > revision(&made));
    assert_eq!(project_of(&mut session), before);
}
