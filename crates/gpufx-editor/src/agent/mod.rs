//! Letting an agent drive the editor. A request runs against an [`crate::editor::EditorState`], the
//! same state and commands the window uses, so undo and the preview follow by themselves. Requests
//! come from the MCP server of [`crate::mcp`], in a window or with no window. See
//! `docs/plans/spec-mcp-server-vi.md`.

pub mod image;
pub mod previews;
pub mod protocol;
pub mod run;
pub mod template;
pub mod text;
pub mod audio_filter;

pub use protocol::{AgentEdit, AgentError, AgentRequest, AgentResult, CaptureTarget};
pub use run::{check_export, execute, prepare, AgentHost, PendingFrame, Prepared, Step};
