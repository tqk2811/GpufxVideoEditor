//! The MCP handler: the tool table, and the session thread every call runs on.
//!
//! Tools run one at a time on a thread of their own, because a session may hold GPU objects that
//! stay on the thread that made them. In a window that thread hands each request to the UI thread
//! (see [`super::session::WindowSession`]); with no window it holds a [`super::FileSession`].

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;

use base64::Engine as _;
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject, ListToolsResult, PaginatedRequestParams, Resource, ServerCapabilities, ServerConfig, Tool};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::oneshot;

use crate::agent::{AgentError, AgentRequest, AgentResult};

use super::http::Uploads;
use super::packages::{invalid, one_source, PackageOp};
use super::session::EditorSession;
use super::tools::{all_tools, ToolDef};

/// The most a `data_base64` argument may decode to; larger packages go through `POST /packages`.
pub const MAX_INLINE_PACKAGE_BYTES: usize = 32 * 1024 * 1024;

/// What the session thread runs.
pub enum Job {
    Agent(AgentRequest),
    Package(PackageOp),
}

/// Where calls are sent to the session thread. The thread ends when every sender is gone.
pub type JobSender = mpsc::Sender<(Job, oneshot::Sender<AgentResult>)>;

/// Starts the session thread with the session `make` builds there, and waits until it is built.
pub fn spawn_session(make: impl FnOnce() -> Result<Box<dyn EditorSession>, String> + Send + 'static) -> Result<JobSender, String> {
    let (jobs, incoming) = mpsc::channel::<(Job, oneshot::Sender<AgentResult>)>();
    let (ready_sender, ready) = mpsc::channel();
    std::thread::Builder::new()
        .name("mcp-session".to_owned())
        .spawn(move || {
            // Made here: a session holds things that cannot move to another thread.
            let mut session = match make() {
                Ok(session) => {
                    let _ = ready_sender.send(Ok(()));
                    session
                }
                Err(message) => {
                    let _ = ready_sender.send(Err(message));
                    return;
                }
            };
            for (job, reply) in incoming {
                let result = catch_unwind(AssertUnwindSafe(|| match job {
                    Job::Agent(request) => session.call(request),
                    Job::Package(op) => session.package(op),
                }))
                .unwrap_or_else(|_| Err(AgentError::new("internal", "the session hit an internal error")));
                let _ = reply.send(result);
            }
        })
        .map_err(|e| e.to_string())?;
    ready.recv().map_err(|_| "the session thread stopped".to_owned())??;
    Ok(jobs)
}

/// The MCP server handler; one per HTTP request, all sharing the session thread.
#[derive(Clone)]
pub struct Server {
    tools: Arc<Vec<ToolDef>>,
    jobs: JobSender,
    uploads: Arc<Uploads>,
}

/// The answer of a tool: the JSON, with a captured image (`png`) or several (`pngs`) as image
/// blocks next to it, and a file (`resource_link`: `uri`, `name`, `mime_type`) as a resource link.
fn tool_output(result: AgentResult) -> CallToolResult {
    match result {
        Ok(mut value) => {
            let (png, pngs, link) = match value.as_object_mut() {
                Some(object) => (object.remove("png"), object.remove("pngs"), object.remove("resource_link")),
                None => (None, None, None),
            };
            let mut content = vec![ContentBlock::text(value.to_string())];
            if let Some(Value::String(data)) = png {
                content.push(ContentBlock::image(data, "image/png"));
            }
            if let Some(Value::Array(images)) = pngs {
                content.extend(images.into_iter().filter_map(|image| match image {
                    Value::String(data) => Some(ContentBlock::image(data, "image/png")),
                    _ => None,
                }));
            }
            if let Some(link) = link {
                let text = |field: &str| link.get(field).and_then(Value::as_str).map(str::to_owned);
                if let (Some(uri), Some(name)) = (text("uri"), text("name")) {
                    let mut resource = Resource::new(uri, name);
                    resource.mime_type = text("mime_type");
                    content.push(ContentBlock::resource_link(resource));
                }
            }
            CallToolResult::success(content)
        }
        Err(error) => CallToolResult::error(vec![ContentBlock::text(serde_json::to_string(&error).unwrap_or_else(|_| error.message.clone()))]),
    }
}

/// `package_install`: exactly one source.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct PackageInstallParams {
    /// What `POST /packages` (the zip as the raw body) answered; uploads expire after an hour.
    upload_id: Option<String>,
    /// An http or https address the editor downloads the zip from.
    url: Option<String>,
    /// A zip, or a wrapper folder, on the machine the editor runs on.
    path: Option<String>,
    /// The zip itself in base64, for small packages (at most 32 MiB once decoded).
    data_base64: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PackageKeyParams {
    /// The pack's key as package_list gives it, such as audio/<id> or gpufx/<group>/<name>.zip.
    key: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PackageEnabledParams {
    /// The pack's key as package_list gives it.
    key: String,
    enabled: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoParams {}

fn schema_of<P: JsonSchema>() -> Arc<JsonObject> {
    match serde_json::to_value(schemars::schema_for!(P)) {
        Ok(Value::Object(schema)) => Arc::new(schema),
        _ => Arc::new(JsonObject::new()),
    }
}

/// The package tools, which act on the packs and not on the project.
fn package_tools() -> Vec<Tool> {
    vec![
        Tool::new("package_list", "Every installed pack (effects, transitions, audio, stickers, fonts, styles): key, name, version, tab, source (shipped packs come with the app and are read only; user packs were installed), enabled, shadowed (a pack of the same key in an earlier root is the one used) and problem.", schema_of::<NoParams>()),
        Tool::new("package_install", "Installs a package zip with the checks of File > Import package (.zip), then reads every library again. Give exactly one of upload_id (from POST /packages on this server, the zip as the raw body, with the same Authorization header; best from another machine), url (the editor downloads it), path (a file on the editor's machine) or data_base64 (small packages only). A package already installed under that id answers package_exists (remove it first); a broken or unsafe one answers package_invalid with the reason.", schema_of::<PackageInstallParams>()),
        Tool::new("package_remove", "Removes a pack the user installed, as the package manager does; a shipped pack answers read_only. The open project keeps its references, which show as missing.", schema_of::<PackageKeyParams>()),
        Tool::new("package_set_enabled", "Turns a pack the user installed on or off for the editor, the agent and exports; a shipped pack answers read_only.", schema_of::<PackageEnabledParams>()),
    ]
}

fn parsed<P: serde::de::DeserializeOwned>(arguments: Value) -> Result<P, AgentError> {
    serde_json::from_value(arguments).map_err(|e| invalid(e.to_string()))
}

/// Downloads `url` to `out` with the system's curl.
fn download(url: &str, out: &Path, limit: u64) -> Result<(), AgentError> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(invalid("url must be http or https"));
    }
    let mut command = std::process::Command::new("curl.exe");
    command.args(["-fsSL", "--proto", "=http,https", "--proto-redir", "=http,https", "--max-redirs", "5", "--max-time", "900", "--max-filesize"]).arg(limit.to_string()).arg("-o").arg(out).arg(url);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command.output().map_err(|e| AgentError::new("download_failed", format!("curl.exe could not start: {e}")))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(out);
        return Err(AgentError::new("download_failed", format!("the download failed: {}", String::from_utf8_lossy(&output.stderr).trim())));
    }
    Ok(())
}

impl Server {
    pub fn new(jobs: JobSender, uploads: Arc<Uploads>) -> Self {
        Self { tools: Arc::new(all_tools()), jobs, uploads }
    }

    async fn run(&self, job: Job) -> AgentResult {
        let stopped = || AgentError::new("internal", "the session has stopped");
        let (reply, answer) = oneshot::channel();
        self.jobs.send((job, reply)).map_err(|_| stopped())?;
        answer.await.unwrap_or_else(|_| Err(stopped()))
    }

    /// The file `package_install` installs, and whether it is a copy to delete afterwards.
    async fn package_source(&self, arguments: &Value) -> Result<(PathBuf, bool), AgentError> {
        let (field, value) = one_source(arguments)?;
        match field {
            "upload_id" => self.uploads.take(&value).map(|file| (file, true)).ok_or_else(|| AgentError::new("upload_not_found", "no upload has this id, or it expired (uploads are kept an hour)")),
            "path" => {
                check_local_package_path(&value)?;
                Ok((PathBuf::from(value), false))
            }
            "data_base64" => {
                if value.len() > MAX_INLINE_PACKAGE_BYTES / 3 * 4 + 4 {
                    return Err(invalid("data_base64 is over 32 MiB; upload the zip with POST /packages instead"));
                }
                let bytes = base64::engine::general_purpose::STANDARD.decode(value.trim()).map_err(|e| invalid(format!("data_base64 is not base64: {e}")))?;
                let file = self.uploads.new_file().map_err(|e| AgentError::new("write_failed", e))?;
                tokio::fs::write(&file, bytes).await.map_err(|e| AgentError::new("write_failed", e.to_string()))?;
                Ok((file, true))
            }
            _ => {
                let file = self.uploads.new_file().map_err(|e| AgentError::new("write_failed", e))?;
                let out = file.clone();
                let limit = super::http::MAX_UPLOAD_BYTES;
                tokio::task::spawn_blocking(move || download(&value, &out, limit)).await.map_err(|e| AgentError::new("internal", e.to_string()))??;
                Ok((file, true))
            }
        }
    }

    async fn package_call(&self, name: &str, arguments: Value) -> Option<AgentResult> {
        let op = match name {
            "package_list" => parsed::<NoParams>(arguments).map(|_| PackageOp::List),
            "package_remove" => parsed::<PackageKeyParams>(arguments).map(|p| PackageOp::Remove { key: p.key }),
            "package_set_enabled" => parsed::<PackageEnabledParams>(arguments).map(|p| PackageOp::SetEnabled { key: p.key, enabled: p.enabled }),
            "package_install" => match parsed::<PackageInstallParams>(arguments.clone()) {
                Ok(_) => self.package_source(&arguments).await.map(|(file, remove_after)| PackageOp::Install { file, remove_after }),
                Err(error) => Err(error),
            },
            _ => return None,
        };
        Some(match op {
            Ok(op) => self.run(Job::Package(op)).await,
            Err(error) => Err(error),
        })
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions("Build a video with the gpufx editor. Every edit takes expected_revision from the last result. Clips are named by {track, clip} indexes, which change after edits; times are ticks of 1/90000 s.")
    }

    async fn list_tools(&self, _request: Option<PaginatedRequestParams>, _context: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        let mut tools: Vec<Tool> = self.tools.iter().map(ToolDef::tool).collect();
        tools.extend(package_tools());
        Ok(ListToolsResult { tools, ..Default::default() })
    }

    async fn call_tool(&self, request: CallToolRequestParams, _context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        if let Some(result) = self.package_call(&request.name, arguments.clone()).await {
            return Ok(tool_output(result).into());
        }
        let Some(tool) = self.tools.iter().find(|tool| tool.name == request.name) else {
            return Err(ErrorData::invalid_params(format!("no tool {}", request.name), None));
        };
        let result = match tool.request(arguments) {
            Ok(call) => self.run(Job::Agent(call)).await,
            Err(error) => Err(error),
        };
        Ok(tool_output(result).into())
    }
}

/// A package file given by `path` must be on a local disk: a network share (`\\server\share`, `//`)
/// or a device path (`\\?\`, `\\.\`) is refused, as the font and image tools refuse them.
fn check_local_package_path(path: &str) -> Result<(), AgentError> {
    let device = [r"\\?\", r"\\.\", "//"].iter().any(|prefix| path.starts_with(prefix));
    if device || gpufx_text::is_network_or_device_path(path) {
        return Err(invalid(format!("package path {path} is on a network share or a device; give a file on a local disk")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_path_may_not_be_a_share_or_a_device() {
        for path in [r"\\server\share\a.zip", r"\\?\C:\a.zip", r"\\.\PhysicalDrive0", "//server/share/a.zip"] {
            let error = check_local_package_path(path).unwrap_err();
            assert!(error.code == "invalid_params" && error.message.contains("network share"), "{path}: {}", error.message);
        }
        assert!(check_local_package_path(r"C:\packs\a.zip").is_ok());
    }
}
