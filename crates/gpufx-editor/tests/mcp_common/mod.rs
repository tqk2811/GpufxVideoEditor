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

/// `{layer, clip}`: clip `clip` of the layer with id `layer`. A layer made in a fresh session
/// takes the next id from 1, so the first clip added is `clip_at(1, 0)`.
pub fn clip_at(layer: u64, clip: usize) -> Value {
    json!({"layer": layer, "clip": clip})
}

/// `{audio_track, clip}`: clip `clip` of sound track `audio_track`.
pub fn audio_clip(audio_track: usize, clip: usize) -> Value {
    json!({"audio_track": audio_track, "clip": clip})
}

/// `{parent: null, index}`: picture track `index` of the project.
pub fn picture_track(index: usize) -> Value {
    json!({"parent": null, "index": index})
}

/// `{audio_track}`: sound track `audio_track`.
pub fn audio_track(audio_track: usize) -> Value {
    json!({"audio_track": audio_track})
}

/// The text of a layer project with `clips` as the layers of its one track, each wrapping one clip
/// (the clips of the flat model, as a project file of a test is written): what the tests write to
/// the project files they open. `audio` are the clips of one sound track after them, when given.
pub fn layer_project_json(output: engine::Output, clips: Vec<engine::Clip>, audio: Vec<engine::Clip>) -> String {
    let mut project = engine::layer::LayerProject::empty(output, 1);
    for clip in clips {
        project = engine::layer_edit::add_flat_clip(&project, None, 0, clip, engine::TrackKind::Video, None).expect("a clip of a test project").0;
    }
    if !audio.is_empty() {
        project.audio_tracks.push(engine::layer::AudioTrack { clips: audio, ..Default::default() });
    }
    project.to_json()
}

pub fn call_ok(session: &mut dyn EditorSession, tool: &str, arguments: Value) -> Value {
    call(session, tool, arguments.clone()).unwrap_or_else(|error| panic!("{tool} {arguments}: {error:?}"))
}

pub fn call_err(session: &mut dyn EditorSession, tool: &str, arguments: Value) -> AgentError {
    call(session, tool, arguments.clone()).expect_err(&format!("{tool} {arguments} must fail"))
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
