//! Helpers shared by the tests of the tools.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use gpufx_editor::agent::AgentError;
use gpufx_editor::mcp::session::EditorSession;
use gpufx_editor::mcp::tools::all_tools;
use serde_json::{json, Value};

#[path = "../../../gpufx-render/tests/common/mod.rs"]
mod render;

#[allow(unused_imports)]
pub use render::FRAME;

pub fn packages_root() -> PathBuf {
    std::fs::canonicalize(render::packages_root()).expect("the submodule")
}

/// Two H.264 clips with their frame number burnt in.
pub fn clip_paths() -> (String, String) {
    let (a, b) = render::test_clips();
    (a.to_string_lossy().into_owned(), b.to_string_lossy().into_owned())
}

/// The frame number burnt into a clip's RGBA picture.
pub fn read_frame_number(rgba: &[u8], width: u32) -> i64 {
    render::read_frame_number(rgba, width)
}

pub fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mcp-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch directory");
    dir
}

/// One GPU test at a time in this process.
pub fn gpu_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn call(session: &mut dyn EditorSession, tool: &str, arguments: Value) -> Result<Value, AgentError> {
    let tools = all_tools();
    let definition = tools.iter().find(|definition| definition.name == tool).unwrap_or_else(|| panic!("no tool {tool}"));
    session.call(definition.request(arguments)?)
}

/// The layer project of the session, as project_get gives it.
pub fn layers_of(session: &mut dyn EditorSession) -> engine::layer::LayerProject {
    let value = call(session, "project_get", json!({})).expect("project_get");
    engine::layer::LayerProject::from_json(&value["project"].to_string()).expect("a layer project")
}

/// The editor's flat view of the session's project: the tracks of clips the tests written before
/// the layer model (phase 6) count by.
pub fn view_of(session: &mut dyn EditorSession) -> engine::Project {
    layers_of(session).view()
}

/// The tools whose `track` names an existing track.
const TRACK_TOOLS: [&str; 8] = ["clip_add", "clip_move", "track_set_locked", "track_set_hidden", "text_add", "subtitle_add_words", "subtitle_set_style", "subtitle_export_srt"];

/// `{layer, clip}` or `{audio_track, clip}` of clip `clip` of track `track` of the flat view.
pub fn clip_address(view: &engine::Project, track: usize, clip: usize) -> Value {
    let Some(flat) = view.tracks.get(track) else {
        return json!({"layer": u32::MAX, "clip": clip});
    };
    match (flat.origin.0, flat.clips.get(clip).and_then(|shown| shown.origin.0)) {
        (_, Some((layer, index))) => json!({"layer": layer, "clip": index}),
        (Some(engine::TrackRef::Audio(a)), None) => json!({"audio_track": a, "clip": clip}),
        // A clip the view does not have: past the clips of a layer of that track, or a layer id
        // no project has, so the tool says which.
        _ => match flat.clips.last().and_then(|shown| shown.origin.0) {
            Some((layer, index)) => json!({"layer": layer, "clip": index + 1 + clip}),
            None => json!({"layer": u32::MAX, "clip": clip}),
        },
    }
}

/// `{parent, index}` or `{audio_track}` of track `track` of the flat view.
pub fn track_address(view: &engine::Project, track: usize) -> Value {
    match view.tracks.get(track).and_then(|flat| flat.origin.0) {
        Some(engine::TrackRef::Picture { parent, index }) => json!({"parent": parent, "index": index}),
        Some(engine::TrackRef::Audio(a)) => json!({"audio_track": a}),
        None => json!({"parent": null, "index": u32::MAX}),
    }
}

fn flat_clips_to_layers(view: &engine::Project, value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| flat_clips_to_layers(view, item)),
        Value::Object(object) => {
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            if keys == ["clip", "track"] {
                if let (Some(t), Some(c)) = (object["track"].as_u64(), object["clip"].as_u64()) {
                    *value = clip_address(view, t as usize, c as usize);
                    return;
                }
            }
            object.values_mut().for_each(|item| flat_clips_to_layers(view, item));
        }
        _ => {}
    }
}

fn layer_clips_to_flat(view: &engine::Project, value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| layer_clips_to_flat(view, item)),
        Value::Object(object) => {
            let found = match (object.get("layer").and_then(Value::as_u64), object.get("audio_track").and_then(Value::as_u64), object.get("clip").and_then(Value::as_u64)) {
                (Some(layer), None, Some(clip)) => view.tracks.iter().enumerate().find_map(|(t, track)| track.clips.iter().position(|shown| shown.origin.0 == Some((engine::layer::LayerId(layer), clip as usize))).map(|c| (t, c))),
                (None, Some(a), Some(clip)) => view.tracks.iter().position(|track| track.origin.0 == Some(engine::TrackRef::Audio(a as usize))).map(|t| (t, clip as usize)),
                _ => None,
            };
            if let Some((t, c)) = found {
                object.remove("layer");
                object.remove("audio_track");
                object.insert("track".to_owned(), json!(t));
                object.insert("clip".to_owned(), json!(c));
            }
            if let Some(track) = object.get("track").filter(|track| track.is_object()) {
                let flat = view.tracks.iter().position(|shown| match (shown.origin.0, track.get("index").and_then(Value::as_u64), track.get("audio_track").and_then(Value::as_u64)) {
                    (Some(engine::TrackRef::Picture { parent, index }), Some(i), None) => index == i as usize && parent.map(|id| id.0) == track["parent"].as_u64(),
                    (Some(engine::TrackRef::Audio(a)), None, Some(i)) => a == i as usize,
                    _ => false,
                });
                if let Some(flat) = flat {
                    object.insert("track".to_owned(), json!(flat));
                }
            }
            object.values_mut().for_each(|item| layer_clips_to_flat(view, item));
        }
        _ => {}
    }
}

/// [`call`] for tests written before the layer model with flat addresses (`{track, clip}` and
/// track indexes of the editor's flat view): it turns them into the layer addresses the tools take
/// (`{layer, clip}`, `{audio_track, clip}`, `{parent, index}`, `after`), as an agent reading
/// project_get would, and the addresses of the answer back. Tests of the layer tools call [`call`].
pub fn call_flat(session: &mut dyn EditorSession, tool: &str, mut arguments: Value) -> Result<Value, AgentError> {
    // A sound track has a tool of its own.
    let mut tool = tool;
    if tool == "track_add" && arguments["kind"] == json!("audio") {
        tool = "audio_track_add";
        if let Some(object) = arguments.as_object_mut() {
            object.remove("kind");
        }
    }
    let needs_view = arguments.to_string().contains("\"track\"");
    // template_save names its slots by flat place until the template phase of the layer model.
    if needs_view && tool != "project_get" && tool != "template_save" {
        let view = view_of(session);
        if let Some(object) = arguments.as_object_mut() {
            if tool.starts_with("transition_") {
                if let (Some(t), Some(c)) = (object.get("track").and_then(Value::as_u64), object.get("after_clip").and_then(Value::as_u64)) {
                    object.remove("track");
                    object.remove("after_clip");
                    object.insert("after".to_owned(), clip_address(&view, t as usize, c as usize));
                }
            }
            if TRACK_TOOLS.contains(&tool) {
                if let Some(t) = object.get("track").and_then(Value::as_u64) {
                    object.insert("track".to_owned(), track_address(&view, t as usize));
                }
            }
        }
        flat_clips_to_layers(&view, &mut arguments);
    }
    let mut result = call(session, tool, arguments)?;
    let view = view_of(session);
    if tool == "project_get" {
        // The flat view, in the shape these tests read.
        result["project"] = serde_json::to_value(&view).expect("a flat view");
    } else {
        if tool == "audio_track_add" {
            let a = result["audio_track"].as_u64().expect("an audio track") as usize;
            result["track"] = json!(view.tracks.iter().position(|track| track.origin.0 == Some(engine::TrackRef::Audio(a))).expect("in the view"));
        }
        layer_clips_to_flat(&view, &mut result);
    }
    Ok(result)
}

pub fn call_ok(session: &mut dyn EditorSession, tool: &str, arguments: Value) -> Value {
    call_flat(session, tool, arguments.clone()).unwrap_or_else(|error| panic!("{tool} {arguments}: {error:?}"))
}

pub fn call_err(session: &mut dyn EditorSession, tool: &str, arguments: Value) -> AgentError {
    call_flat(session, tool, arguments.clone()).expect_err(&format!("{tool} {arguments} must fail"))
}

pub fn revision(value: &Value) -> u64 {
    value["revision"].as_u64().expect("every result has a revision")
}

/// What an HTTP request got back.
pub struct HttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpReply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn chunked(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let end = body.windows(2).position(|pair| pair == b"\r\n").expect("a chunk size");
        let size = usize::from_str_radix(std::str::from_utf8(&body[..end]).unwrap().split(';').next().unwrap().trim(), 16).expect("hex size");
        body = &body[end + 2..];
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

/// One plain HTTP/1.1 request to `address` (`host:port`), on a connection of its own. `Host` is
/// the address unless `headers` names one.
pub fn http(address: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> HttpReply {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    stream.set_read_timeout(Some(std::time::Duration::from_secs(600))).unwrap();
    let mut request = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    if !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("host")) {
        request.push_str(&format!("Host: {address}\r\n"));
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("an answer");
    let split = raw.windows(4).position(|four| four == b"\r\n\r\n").expect("headers");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> = lines.filter_map(|line| line.split_once(':').map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))).collect();
    let mut reply = HttpReply { status, headers, body: raw[split + 4..].to_vec() };
    if reply.header("transfer-encoding").is_some_and(|value| value.eq_ignore_ascii_case("chunked")) {
        reply.body = chunked(&reply.body);
    }
    reply
}

/// An MCP client over Streamable HTTP, as Claude Code is.
pub struct McpClient {
    pub address: String,
    pub token: Option<String>,
    next_id: u64,
}

impl McpClient {
    /// Connects to `address` and runs the initialize handshake.
    pub fn connect(address: &str, token: Option<&str>) -> Self {
        let mut client = Self { address: address.to_owned(), token: token.map(str::to_owned), next_id: 1 };
        client.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}));
        let reply = client.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        assert!(reply.status < 300, "initialized: {} {}", reply.status, reply.text());
        client
    }

    pub fn post(&self, message: &Value) -> HttpReply {
        let authorization = self.token.as_ref().map(|token| format!("Bearer {token}"));
        let mut headers = vec![("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
        if let Some(value) = &authorization {
            headers.push(("Authorization", value));
        }
        http(&self.address, "POST", "/mcp", &headers, message.to_string().as_bytes())
    }

    pub fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let reply = self.post(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        assert_eq!(reply.status, 200, "{method}: {}", reply.text());
        let text = reply.text();
        // JSON, or server-sent events whose data lines carry the messages.
        let messages: Vec<Value> = if reply.header("content-type").is_some_and(|value| value.starts_with("text/event-stream")) {
            text.lines().filter_map(|line| line.strip_prefix("data:")).filter_map(|data| serde_json::from_str(data.trim()).ok()).collect()
        } else {
            vec![serde_json::from_str(&text).unwrap_or_else(|e| panic!("{method}: {e}: {text}"))]
        };
        let message = messages.into_iter().find(|message| message["id"] == json!(id)).unwrap_or_else(|| panic!("{method}: no answer in {text}"));
        assert!(message.get("error").is_none(), "{method}: {message}");
        message["result"].clone()
    }

    /// Calls a tool and returns its content blocks and whether it reported an error.
    pub fn tool(&mut self, name: &str, arguments: Value) -> (Vec<Value>, bool) {
        let result = self.rpc("tools/call", json!({"name": name, "arguments": arguments}));
        (result["content"].as_array().expect("content").clone(), result["isError"] == json!(true))
    }

    pub fn ok(&mut self, name: &str, arguments: Value) -> (Value, Vec<Value>) {
        let (content, error) = self.tool(name, arguments.clone());
        let body: Value = serde_json::from_str(content[0]["text"].as_str().expect("text first")).expect("JSON text");
        assert!(!error, "{name} {arguments}: {body}");
        (body, content)
    }

    /// The error a tool answered.
    pub fn err(&mut self, name: &str, arguments: Value) -> Value {
        let (content, error) = self.tool(name, arguments.clone());
        let body: Value = serde_json::from_str(content[0]["text"].as_str().expect("text first")).expect("JSON text");
        assert!(error, "{name} {arguments} must fail: {body}");
        body
    }
}
