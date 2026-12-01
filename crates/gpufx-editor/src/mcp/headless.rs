//! `gpufx-editor --mcp-headless [--bind ADDR] [--port N] [--token T] [project]`: the MCP server
//! with no window, on a project held in this process (a [`FileSession`]).

use std::ffi::OsString;
use std::path::PathBuf;

use crate::agent::AgentRequest;

use super::{spawn_session, EditorSession, FileSession, HttpOptions, McpHttpServer, DEFAULT_PORT};

/// The switch that picks this mode; it must come first.
pub const SWITCH: &str = "--mcp-headless";

const USAGE: &str = "usage: gpufx-editor --mcp-headless [--bind ADDR] [--port N] [--token T] [project.json]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessOptions {
    pub http: HttpOptions,
    pub project: Option<PathBuf>,
}

/// Reads the arguments after [`SWITCH`].
pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<HeadlessOptions, String> {
    let (mut bind, mut port, mut token, mut project) = ("127.0.0.1".to_owned(), DEFAULT_PORT, String::new(), None);
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let mut value = |name: &str| arguments.next().map(|value| value.to_string_lossy().into_owned()).ok_or_else(|| format!("{name} needs a value\n{USAGE}"));
        match argument.to_string_lossy().as_ref() {
            "--bind" => bind = value("--bind")?,
            "--port" => port = value("--port")?.parse().map_err(|_| format!("--port takes a number from 0 to 65535\n{USAGE}"))?,
            "--token" => token = value("--token")?,
            other if other.starts_with("--") => return Err(format!("unknown argument {other}\n{USAGE}")),
            _ if project.is_none() => project = Some(PathBuf::from(argument)),
            other => return Err(format!("only one project can be given ({other})\n{USAGE}")),
        }
    }
    Ok(HeadlessOptions { http: HttpOptions::parse(&bind, port, &token)?, project })
}

/// A release build is a window app: print through the console of whoever started it, if any.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE};
    // SAFETY: plain calls; a handle the parent redirected is kept.
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        if handle.is_null() || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_console() {}

/// Runs the server until the process is ended.
pub fn run(arguments: impl IntoIterator<Item = OsString>) -> Result<(), String> {
    attach_console();
    let options = parse(arguments)?;
    let project = options.project.clone();
    let jobs = spawn_session(move || {
        let mut session = FileSession::new();
        if let Some(path) = project {
            session.call(AgentRequest::ProjectOpen { path, discard_changes: true }).map_err(|error| error.message)?;
        }
        Ok(Box::new(session) as Box<dyn EditorSession>)
    })?;
    if options.http.open_to_network() {
        eprintln!("gpufx-editor: warning: {} is reachable from the network and no --token is set, so anyone there can control the editor and install or remove packages", options.http.bind);
    }
    let server = McpHttpServer::start(options.http, jobs)?;
    // The tests and scripts read this line for the port.
    println!("gpufx-editor: MCP server on {}", server.url());
    server.wait();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &[&str]) -> Vec<OsString> {
        text.iter().map(OsString::from).collect()
    }

    #[test]
    fn defaults_and_every_option_are_read() {
        let plain = parse(args(&[])).unwrap();
        assert_eq!((plain.http.bind.to_string().as_str(), plain.http.port, plain.http.token.as_str(), plain.project), ("127.0.0.1", DEFAULT_PORT, "", None));
        let full = parse(args(&["--bind", "0.0.0.0", "--port", "0", "--token", "t", "p.json"])).unwrap();
        assert_eq!((full.http.bind.to_string().as_str(), full.http.port, full.http.token.as_str(), full.project), ("0.0.0.0", 0, "t", Some(PathBuf::from("p.json"))));
        assert!(parse(args(&["--port", "x"])).is_err());
        assert!(parse(args(&["--live"])).is_err());
        assert!(parse(args(&["a.json", "b.json"])).is_err());
    }
}
