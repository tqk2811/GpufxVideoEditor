//! The MCP server of the editor, over MCP Streamable HTTP (`/mcp`). An open window serves it when
//! the user turns it on (File > MCP server), and `gpufx-editor --mcp-headless` serves it with no
//! window, on a project file. See `docs/plans/spec-mcp-server-vi.md`.

pub mod headless;
pub mod http;
pub mod packages;
pub mod server;
pub mod session;
pub mod tools;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

pub use http::{HttpOptions, McpHttpServer, DEFAULT_PORT};
pub use packages::PackageOp;
pub use server::{spawn_session, Job, JobSender};
pub use session::{EditorSession, FileSession, Inbound, WindowSession};

/// The server of an open window: the requests it hands the UI thread come out of `inbound`.
pub struct WindowServer {
    pub http: McpHttpServer,
    pub inbound: Receiver<Inbound>,
}

impl WindowServer {
    /// Starts the server for a window. `wake` tells the UI thread to look at `inbound`.
    pub fn start(options: HttpOptions, roots: Vec<PathBuf>, user_root: Option<PathBuf>, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let (sender, inbound) = channel();
        let jobs = spawn_session(move || Ok(Box::new(WindowSession::new(sender, roots, user_root, wake)) as Box<dyn EditorSession>))?;
        let http = McpHttpServer::start(options, jobs)?;
        Ok(Self { http, inbound })
    }
}
