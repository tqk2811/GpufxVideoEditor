//! The HTTP server in this process, on a free port: its token, its Host and Origin checks, and the
//! package tools with uploads.

#[path = "mcp_common/mod.rs"]
mod common;

use std::io::{Cursor, Write};
use std::path::PathBuf;

use common::*;
use gpufx_editor::mcp::{spawn_session, EditorSession, FileSession, HttpOptions, McpHttpServer};
use serde_json::{json, Value};

/// A server on a free port of 127.0.0.1 over a [`FileSession`] reading `roots` and installing in
/// `user_root`.
fn serve(token: &str, roots: Vec<PathBuf>, user_root: Option<PathBuf>) -> McpHttpServer {
    let jobs = spawn_session(move || Ok(Box::new(FileSession::with_roots_and_user(roots, user_root)) as Box<dyn EditorSession>)).unwrap();
    McpHttpServer::start(HttpOptions::parse("127.0.0.1", 0, token).unwrap(), jobs).unwrap()
}

fn address(server: &McpHttpServer) -> String {
    server.address().to_string()
}

const LIST: &[u8] = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
const JSON: (&str, &str) = ("Content-Type", "application/json");
const ACCEPT: (&str, &str) = ("Accept", "application/json, text/event-stream");

#[test]
fn a_token_is_required_on_both_paths_and_the_right_one_is_accepted() {
    let server = serve("s3cret", Vec::new(), None);
    let at = address(&server);
    let missing = http(&at, "POST", "/mcp", &[JSON, ACCEPT], LIST);
    assert_eq!(missing.status, 401);
    assert_eq!(missing.header("www-authenticate"), Some("Bearer"));
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Authorization", "Bearer wrong")], LIST).status, 401);
    assert_eq!(http(&at, "POST", "/packages", &[], b"PK").status, 401);
    let mut client = McpClient::connect(&at, Some("s3cret"));
    client.ok("session_status", json!({}));
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Authorization", "Bearer s3cret")], LIST).status, 200);
}

#[test]
fn with_no_token_a_loopback_server_needs_no_header() {
    let server = serve("", Vec::new(), None);
    let mut client = McpClient::connect(&address(&server), None);
    client.ok("session_status", json!({}));
}

#[test]
fn a_loopback_server_refuses_other_origins_and_hosts() {
    let server = serve("", Vec::new(), None);
    let at = address(&server);
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Origin", "http://evil.example")], LIST).status, 403);
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Origin", "null")], LIST).status, 403);
    assert_eq!(http(&at, "POST", "/packages", &[("Origin", "https://evil.example")], b"PK").status, 403);
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Host", "evil.example")], LIST).status, 403, "DNS rebinding");
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Origin", "http://localhost:3000")], LIST).status, 200);
    assert_eq!(http(&at, "POST", "/mcp", &[JSON, ACCEPT, ("Host", &format!("localhost:{}", server.address().port()))], LIST).status, 200);
}

#[test]
fn a_port_in_use_is_an_error_not_a_crash() {
    let first = serve("", Vec::new(), None);
    let jobs = spawn_session(|| Ok(Box::new(FileSession::with_roots(Vec::new())) as Box<dyn EditorSession>)).unwrap();
    let error = McpHttpServer::start(HttpOptions::parse("127.0.0.1", first.address().port(), "").unwrap(), jobs).err().expect("the port is taken");
    assert!(error.contains("in use"), "{error}");
}

const STICKER_MANIFEST: &str = r#"{"format":1,"type":"sticker","id":"Mcp-Emoji","name":"Emoji","version":"1.0.0","license":{"spdx":"MIT","files":["LICENSE.txt"]},"items":[{"id":"smile","file":"images/smile.png","name":"Smile","tags":["face"],"category":"people"}]}"#;

fn sticker_pack() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in [("manifest.json", STICKER_MANIFEST.as_bytes()), ("LICENSE.txt", b"license".as_slice()), ("images/smile.png", b"png".as_slice())] {
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn upload(at: &str, bytes: &[u8]) -> String {
    let reply = http(at, "POST", "/packages", &[("Content-Type", "application/zip")], bytes);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let answer: Value = serde_json::from_slice(&reply.body).unwrap();
    answer["upload_id"].as_str().expect("an upload id").to_owned()
}

fn keys(client: &mut McpClient) -> Vec<(String, String, bool)> {
    let (list, _) = client.ok("package_list", json!({}));
    list["packs"].as_array().unwrap().iter().map(|pack| (pack["key"].as_str().unwrap().to_owned(), pack["source"].as_str().unwrap().to_owned(), pack["enabled"].as_bool().unwrap())).collect()
}

#[test]
fn an_uploaded_package_installs_by_its_id_then_is_turned_off_and_removed() {
    let dir = scratch("http-install");
    let user = dir.join("user");
    let server = serve("", vec![user.clone()], Some(user.clone()));
    let at = address(&server);
    let mut client = McpClient::connect(&at, None);
    let id = upload(&at, &sticker_pack());
    let (installed, _) = client.ok("package_install", json!({"upload_id": id}));
    assert_eq!((installed["type"].as_str(), installed["id"].as_str()), (Some("sticker"), Some("mcp-emoji")));
    assert!(user.join("packages/sticker/mcp-emoji/manifest.json").is_file());
    assert_eq!(client.err("package_install", json!({"upload_id": id}))["code"], "upload_not_found", "an upload installs once");
    assert_eq!(keys(&mut client), [("sticker/mcp-emoji".to_owned(), "user".to_owned(), true)]);
    // The library of the session was read again: the sticker is offered.
    let (assets, _) = client.ok("asset_list", json!({"type": "sticker"}));
    assert!(assets.to_string().contains("mcp-emoji"), "{assets}");

    let again = upload(&at, &sticker_pack());
    assert_eq!(client.err("package_install", json!({"upload_id": again}))["code"], "package_exists");
    client.ok("package_set_enabled", json!({"key": "sticker/mcp-emoji", "enabled": false}));
    assert_eq!(keys(&mut client), [("sticker/mcp-emoji".to_owned(), "user".to_owned(), false)]);
    client.ok("package_set_enabled", json!({"key": "sticker/mcp-emoji", "enabled": true}));
    client.ok("package_remove", json!({"key": "sticker/mcp-emoji"}));
    assert!(!user.join("packages/sticker/mcp-emoji").exists());
    assert_eq!(client.err("package_remove", json!({"key": "sticker/mcp-emoji"}))["code"], "not_found");

    let inline = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sticker_pack());
    client.ok("package_install", json!({"data_base64": inline}));
    assert_eq!(client.err("package_install", json!({"data_base64": "x", "url": "http://127.0.0.1/"}))["code"], "invalid_params", "exactly one source");
}

#[test]
fn a_broken_package_is_refused_with_the_reason_and_its_upload_is_deleted() {
    let dir = scratch("http-broken");
    let user = dir.join("user");
    let server = serve("", vec![user.clone()], Some(user.clone()));
    let at = address(&server);
    let mut client = McpClient::connect(&at, None);
    for bytes in [b"PK\x03\x04 not really a zip".to_vec(), b"plain text".to_vec()] {
        let id = upload(&at, &bytes);
        let error = client.err("package_install", json!({"upload_id": id}));
        assert_eq!(error["code"], "package_invalid", "{error}");
        assert!(error["message"].as_str().unwrap().contains("not installed"), "{error}");
    }
    let path = dir.join("broken.zip");
    std::fs::write(&path, b"PK\x05\x06").unwrap();
    assert_eq!(client.err("package_install", json!({"path": path}))["code"], "package_invalid");
    assert!(path.is_file(), "a file of the user's is not deleted");
    assert!(!user.join("packages").join("sticker").exists());
    assert_eq!(http(&at, "POST", "/packages", &[], b"").status, 400, "an empty body");
}

#[test]
fn a_shipped_pack_cannot_be_removed_or_turned_off() {
    let dir = scratch("http-shipped");
    let (shipped, user) = (dir.join("shipped"), dir.join("user"));
    let zip = dir.join("pack.zip");
    std::fs::write(&zip, sticker_pack()).unwrap();
    gpufx_editor::package_import::install_package(&zip, &shipped, false).expect("a shipped pack");
    let server = serve("", vec![shipped.clone(), user.clone()], Some(user));
    let mut client = McpClient::connect(&address(&server), None);
    assert_eq!(keys(&mut client), [("sticker/mcp-emoji".to_owned(), "shipped".to_owned(), true)]);
    assert_eq!(client.err("package_remove", json!({"key": "sticker/mcp-emoji"}))["code"], "read_only");
    assert_eq!(client.err("package_set_enabled", json!({"key": "sticker/mcp-emoji", "enabled": false}))["code"], "read_only");
    assert!(shipped.join("packages/sticker/mcp-emoji/manifest.json").is_file());
}
