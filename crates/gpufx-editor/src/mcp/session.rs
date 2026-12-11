//! Where the tools act: a project held in this process, or (see [`WindowSession`]) an open window.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use std::sync::Arc;

use d3d12_backend::{D3d12Compositor, EncoderChoice, ExportJob, Gpu, ProjectPaths};
use engine::render::{Compositor, FrameRenderer, RenderError};
use engine::{frame_count, Project};
use crate::agent::previews::PreviewService;
use crate::agent::{check_export, execute, prepare, AgentError, AgentHost, AgentRequest, AgentResult, Prepared, Step};
use crate::clip_animation_library::scan_clip_animation_packs;
use crate::text_style_library::scan_text_style_packs;
use crate::font_library::scan_font_packs;
use crate::audio_library::scan_audio_packs;
use crate::sticker_library::scan_sticker_packs;
use crate::editor::{EditorState, Status};
use crate::export::{sibling_render_exe, ExportWorker};
use crate::package_manager::InstalledPack;
use crate::project_file::{package_roots, user_package_root};

use super::packages::{self, PackageHost, PackageOp};

/// What every tool calls. The tools do not know which session they are on.
pub trait EditorSession {
    fn call(&mut self, request: AgentRequest) -> AgentResult;

    /// Installs, removes, turns on or off a pack, and reads the libraries again after it.
    fn package(&mut self, op: PackageOp) -> AgentResult;
}

/// Answers a preview request in this process, whatever the mode, or gives the request back. A
/// preview never goes to the window, so its UI thread is never held up by a render.
fn answer_preview(previews: &mut PreviewService, request: AgentRequest) -> Result<AgentResult, AgentRequest> {
    match request {
        AgentRequest::TransitionPreview { id, format, frames, size } => Ok(previews.transition(&id, format, frames, size)),
        AgentRequest::AssetPreview { source, format, frames, size } => Ok(previews.asset(&source, format, frames, size)),
        other => Err(other),
    }
}

/// A project held in this process, with no window. Runs the requests on an [`EditorState`] of its
/// own, so a project built here equals one built in the window.
pub struct FileSession {
    host: FileHost,
    roots: Vec<PathBuf>,
    /// Where packs are installed and removed; `None` when `LOCALAPPDATA` is not set.
    user_root: Option<PathBuf>,
    previews: PreviewService,
}

struct FileHost {
    state: EditorState,
    roots: Vec<PathBuf>,
    /// Opened by the first tool that needs it.
    gpu: Option<Arc<Gpu>>,
    rig: Option<CaptureRig>,
    export: Option<ExportWorker>,
    /// Where `template_save` installs; the session's own.
    user_root: Option<PathBuf>,
}

/// What captures reuse while the project file and output size stay the same.
struct CaptureRig {
    file: Option<PathBuf>,
    size: (u32, u32),
    template: Option<String>,
    compositor: D3d12Compositor,
    renderer: FrameRenderer<D3d12Compositor>,
}

fn gpu_error(message: impl Into<String>) -> AgentError {
    AgentError::new("gpu_unavailable", message)
}

impl FileHost {
    /// Follows the running export, with the same effect on the state as in the window.
    fn poll_export(&mut self) {
        let Some(export) = &mut self.export else { return };
        self.state.set_export_progress(export.progress());
        let Some(outcome) = export.poll() else { return };
        self.export = None;
        self.state.finish_agent_export(&outcome);
        self.state.end_export(Status::Idle);
    }

    fn gpu(&mut self) -> Result<Arc<Gpu>, AgentError> {
        if self.gpu.is_none() {
            self.gpu = Some(Arc::new(Gpu::create().map_err(gpu_error)?));
        }
        let gpu = self.gpu.clone().expect("just opened");
        match gpu.device_lost() {
            Some(message) => Err(gpu_error(format!("the GPU device was lost, restart the session: {message}"))),
            None => Ok(gpu),
        }
    }

    fn render(&mut self, project: &Project, frame: i64) -> Result<Vec<u8>, AgentError> {
        let gpu = self.gpu()?;
        let file = self.state.project_file().map(PathBuf::from);
        let size = (project.output.width, project.output.height);
        if !self.rig.as_ref().is_some_and(|rig| rig.file == file && rig.size == size && rig.template == project.template) {
            self.rig = None;
            let anchor = file.clone().unwrap_or_else(|| PathBuf::from("unsaved.json"));
            let paths = Arc::new(ProjectPaths::roots_only(&anchor, self.roots.clone()).with_template(project.template.as_deref()));
            let compositor = D3d12Compositor::new(gpu.clone(), paths, size.0, size.1).map_err(gpu_error)?;
            self.rig = Some(CaptureRig { file, size, template: project.template.clone(), compositor, renderer: FrameRenderer::default() });
        }
        let rig = self.rig.as_mut().expect("just built");
        let mut rgba = Vec::new();
        let rendered = rig.renderer.render_frame(project, &mut rig.compositor, frame, |compositor, image| -> Result<(), RenderError> { compositor.read(image, &mut rgba) });
        // A failed frame must not be blamed on the next one.
        gpu.take_error();
        rendered.map_err(|error| AgentError::new("capture_failed", error.0))?;
        Ok(rgba)
    }
}

impl AgentHost for FileHost {
    fn mode(&self) -> &'static str {
        "file"
    }

    fn state(&mut self) -> &mut EditorState {
        &mut self.state
    }

    fn capture(&mut self, project: Arc<Project>, frame: i64) -> Receiver<Result<Vec<u8>, AgentError>> {
        let (sender, receiver) = channel();
        let _ = sender.send(self.render(&project, frame));
        receiver
    }

    fn paths(&self) -> Arc<ProjectPaths> {
        let anchor = self.state.project_file().map_or_else(|| PathBuf::from("unsaved.json"), PathBuf::from);
        Arc::new(ProjectPaths::roots_only(&anchor, self.roots.clone()).with_template(self.state.project().template.as_deref()))
    }

    fn export_out(&self) -> Option<PathBuf> {
        self.export.as_ref()?;
        self.state.agent_export().map(|record| record.out.clone())
    }

    fn start_export(&mut self, out: PathBuf, encoder: EncoderChoice, overwrite: bool) -> Result<(), AgentError> {
        let file = self.state.project_file().map(PathBuf::from);
        let paths = AgentHost::paths(self);
        let project = self.state.project().clone();
        let total = frame_count(&project);
        let job = ExportJob { project, project_file: file, paths, out, encoder, hashes: None, keyframe_interval: None, overwrite };
        check_export(&job)?;
        // The child needs the GPU memory and decoders the captures hold.
        self.rig = None;
        let (released, gate) = channel();
        let _ = released.send(());
        let worker = ExportWorker::start_headless(job, self.roots.clone(), sibling_render_exe(), gate, || {}).map_err(|message| AgentError::new("export_failed", message))?;
        self.state.begin_export(total);
        self.export = Some(worker);
        Ok(())
    }

    fn cancel_export(&mut self) {
        if let Some(export) = &self.export {
            export.cancel();
        }
    }

    fn user_root(&self) -> Option<PathBuf> {
        self.user_root.clone()
    }
}

impl FileSession {
    pub fn new() -> Self {
        Self::with_roots_and_user(package_roots(), user_package_root())
    }

    /// A session reading the packs of `roots` that installs none.
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self::with_roots_and_user(roots, None)
    }

    /// A session reading the packs of `roots` and installing them under `user_root`, which should
    /// be one of `roots` so an installed pack is found.
    pub fn with_roots_and_user(roots: Vec<PathBuf>, user_root: Option<PathBuf>) -> Self {
        let mut state = EditorState::default();
        scan_libraries(&mut state, &roots);
        Self { host: FileHost { state, roots: roots.clone(), gpu: None, rig: None, export: None, user_root: user_root.clone() }, previews: PreviewService::new(roots.clone()), roots, user_root }
    }
}

/// There is no window to scan the packs, so they are read here: a preset of a pack is checked
/// against the library.
fn scan_libraries(state: &mut EditorState, roots: &[PathBuf]) {
    state.clip_animation_library = scan_clip_animation_packs(roots);
    state.text_style_library = scan_text_style_packs(roots);
    state.font_library = scan_font_packs(roots);
    state.font_paths = ProjectPaths::roots_only(std::path::Path::new(crate::editor::FONT_PATHS_FILE), roots.to_vec());
    state.audio_library = scan_audio_packs(roots);
    state.sticker_library = scan_sticker_packs(roots);
    state.audio_filter_library = crate::audio_filter_library::load_audio_filters(roots);
}

impl PackageHost for FileSession {
    fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn user_root(&self) -> Option<PathBuf> {
        self.user_root.clone()
    }

    fn reload(&mut self) {
        scan_libraries(&mut self.host.state, &self.roots);
        // Captures and previews hold graphs built from the old files.
        self.host.rig = None;
        self.previews = PreviewService::new(self.roots.clone());
    }

    fn uninstall(&mut self, pack: &InstalledPack) -> Result<(), String> {
        let user_root = self.user_root.clone().ok_or("LOCALAPPDATA is not set")?;
        self.host.rig = None;
        crate::package_manager::uninstall(&self.roots, &user_root, pack)
    }
}

impl Default for FileSession {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorSession for FileSession {
    fn call(&mut self, request: AgentRequest) -> AgentResult {
        self.host.poll_export();
        let request = match answer_preview(&mut self.previews, request) {
            Ok(result) => return result,
            Err(request) => request,
        };
        match execute(&mut self.host, prepare(request, &self.roots)) {
            Step::Done(result) => result,
            Step::Frame(frame) => frame.finish(),
        }
    }

    fn package(&mut self, op: PackageOp) -> AgentResult {
        self.host.poll_export();
        if self.host.export.is_some() {
            return Err(AgentError::new("busy", "an export is running; packages change after it"));
        }
        packages::run(self, op)
    }
}

/// What the server hands the UI thread of an open window, which alone touches the editor state.
pub enum Inbound {
    /// A request of a tool; the step goes back to [`WindowSession`], which finishes a capture.
    Agent { prepared: Prepared, reply: Sender<Step> },
    /// Packs were installed or turned on or off: every library must be read again.
    PacksChanged { done: Sender<()> },
    /// Removes a pack the user installed, once nothing of the window holds its files.
    RemovePack { pack: InstalledPack, done: Sender<Result<(), String>> },
    /// Asks whether an export is running, so a package tool can refuse before it touches the disk.
    ExportRunning { reply: Sender<bool> },
}

/// An open editor window. Previews are answered here, every other request goes to the UI thread
/// through `inbound`, and `wake` tells that thread to look.
pub struct WindowSession {
    inbound: Sender<Inbound>,
    wake: Box<dyn Fn() + Send>,
    roots: Vec<PathBuf>,
    user_root: Option<PathBuf>,
    previews: PreviewService,
    /// How long [`WindowSession::ask`] waits for the UI thread.
    deadline: Duration,
}

/// The longest the UI thread may take to answer one request.
pub const ASK_DEADLINE: Duration = Duration::from_secs(10 * 60);

fn window_closed() -> AgentError {
    AgentError::new("no_app", "the editor window is closing, or its MCP server was turned off")
}

impl WindowSession {
    pub fn new(inbound: Sender<Inbound>, roots: Vec<PathBuf>, user_root: Option<PathBuf>, wake: impl Fn() + Send + 'static) -> Self {
        Self { inbound, wake: Box::new(wake), previews: PreviewService::new(roots.clone()), roots, user_root, deadline: ASK_DEADLINE }
    }

    /// Replaces the wait limit of a request.
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Sends `message` to the UI thread and waits for what comes back on `answer`.
    fn ask<T>(&self, message: Inbound, answer: Receiver<T>) -> Result<T, AgentError> {
        self.inbound.send(message).map_err(|_| window_closed())?;
        (self.wake)();
        let started = Instant::now();
        loop {
            if started.elapsed() >= self.deadline {
                return Err(AgentError::new("timeout", "the editor window did not answer in time; it may be busy or hung"));
            }
            match answer.recv_timeout(Duration::from_millis(100).min(self.deadline)) {
                Ok(value) => return Ok(value),
                Err(RecvTimeoutError::Disconnected) => return Err(window_closed()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl EditorSession for WindowSession {
    fn call(&mut self, request: AgentRequest) -> AgentResult {
        let request = match answer_preview(&mut self.previews, request) {
            Ok(result) => return result,
            Err(request) => request,
        };
        let prepared = prepare(request, &self.roots);
        let (reply, step) = channel();
        // A capture is finished here, off the UI thread.
        match self.ask(Inbound::Agent { prepared, reply }, step)? {
            Step::Done(result) => result,
            Step::Frame(frame) => frame.finish(),
        }
    }

    fn package(&mut self, op: PackageOp) -> AgentResult {
        let (reply, answer) = channel();
        if self.ask(Inbound::ExportRunning { reply }, answer)? {
            return Err(AgentError::new("busy", "an export is running; packages change after it"));
        }
        packages::run(self, op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window that answers `ExportRunning` with `exporting` and nothing else.
    fn window(exporting: bool, deadline: Duration) -> (WindowSession, std::thread::JoinHandle<()>) {
        let (inbound, receiver) = channel();
        let ui = std::thread::spawn(move || {
            while let Ok(message) = receiver.recv() {
                if let Inbound::ExportRunning { reply } = message {
                    let _ = reply.send(exporting);
                }
            }
        });
        (WindowSession::new(inbound, Vec::new(), None, || {}).with_deadline(deadline), ui)
    }

    #[test]
    fn a_package_tool_is_busy_while_the_window_exports() {
        let (mut session, _ui) = window(true, ASK_DEADLINE);
        let error = session.package(PackageOp::SetEnabled { key: "x".into(), enabled: false }).unwrap_err();
        assert_eq!(error.code, "busy");
    }

    #[test]
    fn a_silent_window_ends_in_a_timeout() {
        let (inbound, _receiver) = channel();
        let mut session = WindowSession::new(inbound, Vec::new(), None, || {}).with_deadline(Duration::from_millis(250));
        let error = session.package(PackageOp::List).unwrap_err();
        assert_eq!(error.code, "timeout");
    }
}

impl PackageHost for WindowSession {
    fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn user_root(&self) -> Option<PathBuf> {
        self.user_root.clone()
    }

    fn reload(&mut self) {
        let (done, answer) = channel();
        let _ = self.ask(Inbound::PacksChanged { done }, answer);
        self.previews = PreviewService::new(self.roots.clone());
    }

    fn uninstall(&mut self, pack: &InstalledPack) -> Result<(), String> {
        let (done, answer) = channel();
        self.ask(Inbound::RemovePack { pack: pack.clone(), done }, answer).map_err(|error| error.message)?
    }
}
