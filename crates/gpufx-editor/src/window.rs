//! The window and its event loop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Fullscreen, Window, WindowId};

use d3d12_backend::{encoder_available, encoder_exists, probe_media, read_package_info, EncoderChoice, ExportJob, Gpu, ProjectPaths};
use engine::Project;
#[cfg(debug_assertions)]
use engine::{Time, TrackKind};

use crate::agent::{check_export, execute, AgentError, AgentHost};
use crate::audio_library::{scan_audio_packs, AudioLibrary};
use crate::sticker_library::{scan_sticker_packs, StickerLibrary};
use crate::font_library::{scan_font_packs, FontLibrary};
use crate::clip_animation_library::{scan_clip_animation_packs, ClipAnimationLibrary};
use crate::text_style_library::{scan_text_style_packs, TextStyleLibrary};
use crate::asset_install::recover_interrupted_install;
use crate::editor::{EditorState, LeftTab, RecoveryChoice, RecoveryOffer, SoundPreviewWish, Status};
use crate::export::{encoder_options, export_blocker, reselect, EncoderOption, EncoderStatus, finished_message, sibling_render_exe, ExportOutcome, ExportWorker};
use crate::i18n::{Language, Message};
use crate::package_manager::InstalledPack;
use crate::packages::{scan, Catalog};
use crate::playback::device::Playback;
use crate::playback::plan::{frames_to_ms, TransportCommand};
use crate::playback::preview::AudioPreview;
use crate::presenter::Presenter;
use crate::preview::backend::{D3d12Producer, PreviewImage, PreviewRequest};
use crate::preview::plan::{frame_index, is_current, PlaybackFrames, PlaybackRun, RequestId, RequestTracker};
use crate::preview::worker::{Outcome, PreviewWorker};
use crate::package_import::{install_package, ImportProblem};
use crate::launcher::Startup;
use crate::ui::launcher::LauncherUi;
use crate::project_file::{load_project_file, package_roots, parse_project, project_paths, user_package_root};
use crate::proxy::{proxy_folder, ChildProxyMaker, ProxyManager, ProxyMode};
use crate::recovery::{current_process, ClaimError, unix_now, Autosave, RecoveryStore, SystemProbe};
use crate::project_lock::held_elsewhere;
use crate::tasks::{run_guarded, Action, Arrival, FileDialog, Prompt, Request, SaveChoice, TaskId, Tasks};
use crate::ui::{self, UiRequest};

/// How often the playhead moves while playing.
const PLAYING_REPAINT: Duration = Duration::from_millis(16);
/// How long a floating window must rest after a move or resize before its place is saved.
const DOCK_GEOMETRY_SAVE_DELAY: Duration = Duration::from_millis(500);
/// The smallest client size of a floating window, in logical pixels (points at 100 % zoom).
const FLOATING_MIN_SIZE: [f64; 2] = [320.0, 240.0];
/// How long after a frame a redraw in the same turn of the event loop draws again.
const MIN_FRAME_GAP: Duration = Duration::from_millis(8);
/// How often the export bar moves.
const EXPORT_REPAINT: Duration = Duration::from_millis(100);

pub(crate) const MEDIA_EXTENSIONS: [&str; 15] = ["mp4", "mov", "mkv", "webm", "avi", "m4v", "mp3", "wav", "m4a", "flac", "png", "jpg", "jpeg", "webp", "gif"];
pub(crate) const AUDIO_EXTENSIONS: [&str; 6] = ["mp3", "wav", "m4a", "flac", "aac", "ogg"];

/// Hidden check of the frame path: names a media file to open at one second, and the app reports
/// the first frame it shows on stdout and exits a few seconds later. Debug builds only.
#[cfg(debug_assertions)]
const SMOKE_VARIABLE: &str = "GPUFX_EDITOR_SMOKE";
#[cfg(debug_assertions)]
const SMOKE_LINGER: Duration = Duration::from_secs(4);
/// Stays open this many seconds instead, for looking at the window. Debug builds only.
#[cfg(debug_assertions)]
const SMOKE_LINGER_VARIABLE: &str = "GPUFX_EDITOR_SMOKE_LINGER_SECONDS";
/// With the smoke check, also play and seek once, and report the audio figures.
#[cfg(debug_assertions)]
const SMOKE_PLAY_VARIABLE: &str = "GPUFX_EDITOR_SMOKE_PLAY";
/// With the smoke check, starts in this language without touching the settings file.
#[cfg(debug_assertions)]
const SMOKE_LANGUAGE_VARIABLE: &str = "GPUFX_EDITOR_SMOKE_LANGUAGE";
#[cfg(debug_assertions)]
const SMOKE_SEEK_AFTER: Duration = Duration::from_millis(1500);
#[cfg(debug_assertions)]
const SMOKE_UI_FRAMES_IGNORED: u64 = 3;

#[cfg(debug_assertions)]
#[derive(Default)]
struct Smoke {
    enabled: bool,
    reported: bool,
    exit_at: Option<Instant>,
    play: bool,
    /// When the one seek of the check is due.
    seek_due: Option<Instant>,
    underrun_before_seek: u64,
    /// UI pass times while pictures were being made, and after.
    ui_frames: u64,
    ui_generating: UiTimes,
    ui_idle: UiTimes,
}

/// How long the UI passes of the smoke check took.
#[cfg(debug_assertions)]
#[derive(Default)]
struct UiTimes {
    frames: u64,
    total: Duration,
    longest: Duration,
}

#[cfg(debug_assertions)]
impl UiTimes {
    fn add(&mut self, time: Duration) {
        self.frames += 1;
        self.total += time;
        self.longest = self.longest.max(time);
    }

    fn report(&self, label: &str) {
        if self.frames > 0 {
            println!("smoke ui {label}: {} frames, mean {:?}, longest {:?}", self.frames, self.total / self.frames as u32, self.longest);
        }
    }
}

/// Sent to the event loop when the agent pipe has something, so a request is served at once and
/// does not wait for the next frame.
#[derive(Debug, Clone, Copy)]
struct AgentWake;

/// Field order matters: the export, then the worker, stop before the presenter and device are dropped.
struct Session {
    /// The pipe agents reach this window through, while the user allows it.
    /// The MCP server, while the user has it on.
    mcp: Option<crate::mcp::WindowServer>,
    proxy: EventLoopProxy<AgentWake>,
    export: Option<ExportWorker>,
    /// The file the running export writes to.
    export_out: Option<PathBuf>,
    window: Arc<Window>,
    playback: Option<Playback>,
    /// Hears one sound of the library, outside the timeline.
    audio_preview: AudioPreview,
    preview: PreviewWorker<D3d12Producer>,
    gpu: Arc<Gpu>,
    presenter: Presenter,
    state: EditorState,
    next_repaint: Option<Instant>,
    tracker: RequestTracker,
    /// Whether the last preview wish was made while playing.
    preview_playing: bool,
    playback_frames: PlaybackFrames,
    /// The request behind the frame on screen.
    shown: Option<RequestId>,
    snapshot: Option<(u64, Arc<Project>, Option<Arc<Project>>)>,
    /// The last "before" error shown, so the same one is not shown again at every revision.
    compare_error: Option<String>,
    /// A surface or resize failure that still applies; a following preview frame must not clear it.
    surface_error: Option<String>,
    /// Whether playback ran at the last redraw, to trim the preview once it stops.
    was_playing: bool,
    /// The revision the audio thread has.
    audio_revision: u64,
    package_roots: Vec<PathBuf>,
    /// How files of the open project resolve, always to the original files: playback, export,
    /// thumbnails, probes, the agent and the audio playback (which decodes no video) use these.
    paths: Arc<ProjectPaths>,
    /// `paths` plus the ready proxies, for the preview worker alone (the same `Arc` while there is
    /// no proxy). Nothing else may read a proxy; see [`session_paths`].
    preview_paths: Arc<ProjectPaths>,
    /// The project file the paths were built for.
    paths_file: Option<PathBuf>,
    /// `recent.json`, the history of projects opened (see [`crate::recent`]).
    recent_file: Option<PathBuf>,
    /// Where the thumbnails of the history go (see [`crate::thumbnails`]).
    thumbnail_folder: Option<PathBuf>,
    /// The frame being rendered for a thumbnail: the project file, the frame size and the frame.
    thumbnail_capture: Option<(PathBuf, u32, u32, Receiver<Result<Vec<u8>, String>>)>,
    /// The thumbnail being written, for the project file it names.
    thumbnail_write: Option<Receiver<(PathBuf, Result<PathBuf, String>)>>,
    /// The template the project the paths were built for was made from.
    paths_template: Option<String>,
    /// The paths of the template dialog's preview, by the template they were made for.
    template_paths: Option<(Option<String>, Arc<ProjectPaths>)>,
    /// The title now on the window.
    title: String,
    catalog: Option<Receiver<Catalog>>,
    audio_library: Option<Receiver<AudioLibrary>>,
    sticker_library: Option<Receiver<StickerLibrary>>,
    font_library: Option<Receiver<FontLibrary>>,
    /// The encoder list once each encoder has been tried, until it is taken.
    encoder_probe: Option<Receiver<Vec<EncoderOption>>>,
    clip_animation_library: Option<Receiver<(ClipAnimationLibrary, engine::PackPresets)>>,
    text_style_library: Option<Receiver<TextStyleLibrary>>,
    /// The installed packs for the package manager, once their read has finished.
    pack_list: Option<Receiver<Vec<InstalledPack>>>,
    /// The sizes of the packs of the list last read, measured after it (by path).
    pack_sizes: Option<Receiver<Vec<(PathBuf, u64)>>>,
    tasks: Tasks,
    arrivals: Receiver<Arrival>,
    arrival_sender: Sender<Arrival>,
    /// Set when a finished prompt decided the app should close.
    exit_accepted: bool,
    /// The project given on the command line (a double-clicked file), until the first project
    /// opens: the window then knows whether it started on that file.
    startup_file: Option<PathBuf>,
    /// Closing the project closes the app instead of going back to the launcher: the window
    /// started on a project file, not on the launcher.
    close_exits: bool,
    /// Copies of the unsaved project for recovery after a crash.
    autosave: Autosave,
    /// Smaller copies of large videos that the preview decodes instead of the originals.
    proxies: ProxyManager,
    /// The revision of the proxies the paths were built with.
    proxy_revision: u64,
    /// When the originals are next checked for a change, while the window redraws.
    next_proxy_recheck: Instant,
    /// The video sources of the project as (clip source, absolute path), and the project revision
    /// and paths they were found for: found again only when either changes.
    proxy_sources: (Option<(u64, usize)>, Vec<(String, PathBuf)>),
    /// The status revision of the proxies the badges were built from.
    proxy_statuses: Option<u64>,
    /// A save with its bundle whose files are being copied; the project is written once done.
    bundle_copy: Option<PendingBundle>,
    /// A save as template running on its thread.
    template_save: Option<crate::template_save::SaveJob>,
    /// An agent's `template_save`: waiting for the user to pick where in the Save dialog, then
    /// saving on its thread.
    agent_template: Option<AgentTemplate>,
    /// When a floating window last moved or was resized; its place is saved once it rests.
    dock_geometry_changed_at: Option<Instant>,
    /// The titles now on the floating windows, by id.
    floating_titles: HashMap<u64, String>,
    /// Set once this turn of the event loop drew a frame: every window draws in one frame, so the
    /// redraw events of the other windows in the same turn draw nothing more.
    drew_this_turn: bool,
    /// When the last frame was drawn. The Windows move and resize loop may not end the turn, so a
    /// frame older than [`MIN_FRAME_GAP`] lets a redraw draw again in the same turn.
    last_draw: Option<Instant>,
    /// The windows the last frame drew besides the one whose redraw event drew it. The next redraw
    /// event of each is the one the frame already answered, and draws nothing.
    answered: Vec<WindowId>,
    /// When the frame that filled `answered` finished. The OS move loop never ends the turn, so
    /// the list expires after [`MIN_FRAME_GAP`] instead: a later redraw is a new one.
    answered_at: Option<Instant>,
    /// Another frame is due once this turn ends: a redraw that came too soon after a frame, or a
    /// request of the frame itself. `about_to_wait` asks every window then.
    redraw_again: bool,
    #[cfg(debug_assertions)]
    smoke: Smoke,
}

impl Session {
    fn open(event_loop: &ActiveEventLoop, proxy: EventLoopProxy<AgentWake>, startup: Startup) -> Result<Self, String> {
        let gpu = Arc::new(Gpu::create()?);
        let attributes = undecorated(Window::default_attributes()).with_title("gpufx editor").with_inner_size(winit::dpi::LogicalSize::new(1280, 720)).with_min_inner_size(winit::dpi::LogicalSize::new(800, 500));
        let window = Arc::new(event_loop.create_window(attributes).map_err(|e| format!("creating the window failed: {e}"))?);
        crate::dpi_window::install(&window);
        crate::frame_hit::install(&window);
        let presenter = Presenter::new(&gpu, window.clone())?;
        let producer_gpu = gpu.clone();
        let window_for_scan = window.clone();
        let session_window = window.clone();
        let download_window = window.clone();
        let tracking_download_window = window.clone();
        crate::matting_models::downloads().set_waker(move || download_window.request_redraw());
        crate::tracking_models::downloads().set_waker(move || tracking_download_window.request_redraw());
        // What a killed editor left in the models folders.
        std::thread::spawn(|| {
            for folder in [crate::matting_models::install_dir(), crate::tracking_models::install_dir()].into_iter().flatten() {
                crate::model_download::clean_stale_files(&folder, crate::model_download::STALE_AFTER);
            }
        });
        let preview = PreviewWorker::spawn(move || D3d12Producer::new(producer_gpu), move || window.request_redraw());
        crate::text_shapes::warm_up_shared();
        let mut state = EditorState::default();
        state.set_language(crate::settings::startup_language());
        state.ui.dock = crate::settings::startup_dock_layout();
        // A saved floating window goes onto a monitor there is now; one that cannot docks back.
        state.ui.dock.fit_onto(&monitor_rects(event_loop));
        if let Some(height) = crate::settings::startup_track_height() {
            state.view.set_track_height(height);
        }
        state.ui.theme = crate::settings::startup_theme();
        state.ui.launcher_list = crate::settings::startup_launcher_list();
        state.ui.autosave_seconds = crate::settings::startup_autosave_seconds();
        #[cfg(debug_assertions)]
        let smoke = {
            let mut smoke = Smoke::default();
            if let Some(path) = std::env::var_os(SMOKE_VARIABLE) {
                smoke.enabled = true;
                smoke.play = std::env::var_os(SMOKE_PLAY_VARIABLE).is_some();
                if let Some(language) = std::env::var(SMOKE_LANGUAGE_VARIABLE).ok().as_deref().and_then(Language::from_code) {
                    state.set_language(language);
                }
                state.add_track(TrackKind::Video);
                state.add_clip_from_file(0, std::path::Path::new(&path));
                state.set_playhead(Time::from_ticks(engine::TICKS_PER_SECOND));
            }
            smoke
        };
        let package_roots = package_roots();
        // A smoke check makes no proxies.
        #[cfg(debug_assertions)]
        let proxy_mode = if smoke.enabled { ProxyMode::Off } else { crate::settings::startup_proxy_mode() };
        #[cfg(not(debug_assertions))]
        let proxy_mode = crate::settings::startup_proxy_mode();
        state.ui.proxy_mode = proxy_mode;
        let proxies_window = session_window.clone();
        let proxies = ProxyManager::start(ChildProxyMaker { tool: sibling_render_exe(), package_roots: package_roots.clone() }, proxy_folder(), proxy_mode, Some(Arc::new(move || proxies_window.request_redraw())));
        let paths = Arc::new(project_paths(None, None, &package_roots));
        state.visuals.get_mut().set_paths(paths.clone());
        state.font_paths = ProjectPaths::roots_only(Path::new(crate::editor::FONT_PATHS_FILE), package_roots.clone());
        let visuals_window = session_window.clone();
        state.visuals.get_mut().set_waker(Arc::new(move || visuals_window.request_redraw()));
        let tracking_window = session_window.clone();
        state.tracking.set_waker(Arc::new(move || tracking_window.request_redraw()));
        let faces_window = session_window.clone();
        state.faces.set_waker(Arc::new(move || faces_window.request_redraw()));
        let scenes_window = session_window.clone();
        state.scenes.set_waker(Arc::new(move || scenes_window.request_redraw()));
        let previews_window = session_window.clone();
        state.previews.get_mut().start_for_editor(package_roots.clone(), Arc::new(move || previews_window.request_redraw()));
        let audio_library = spawn_audio_scan(package_roots.clone(), window_for_scan.clone());
        let sticker_library = spawn_sticker_scan(package_roots.clone(), window_for_scan.clone());
        let font_library = spawn_font_scan(package_roots.clone(), window_for_scan.clone());
        let clip_animation_library = spawn_clip_animation_scan(package_roots.clone(), window_for_scan.clone());
        let text_style_library = spawn_text_style_scan(package_roots.clone(), window_for_scan.clone());
        state.audio_filter_library = crate::audio_filter_library::load_audio_filters(&package_roots);
        let encoder_probe = spawn_encoder_probe(window_for_scan.clone());
        let catalog = spawn_catalog_scan(package_roots.clone(), window_for_scan);
        state.encoders = encoder_options(|name| if encoder_exists(name) { EncoderStatus::Probing } else { EncoderStatus::Missing }, cfg!(feature = "ffmpeg-gpl"));
        // A smoke check never offers or leaves autosaves.
        #[cfg(debug_assertions)]
        let store = RecoveryStore::default_location().filter(|_| !smoke.enabled);
        #[cfg(not(debug_assertions))]
        let store = RecoveryStore::default_location();
        let orphans = store.as_ref().map(|store| store.prune_and_list_orphans(&SystemProbe, unix_now())).unwrap_or_default();
        let autosave = Autosave::start(store, current_process(), state.ui.autosave_seconds, Instant::now());
        state.ui.recovery_offers = orphans.into_iter().map(|orphan| RecoveryOffer { id: orphan.id, original: orphan.meta.original, saved_at: orphan.meta.saved_at, original_newer: orphan.original_newer }).collect();
        let (arrival_sender, arrivals) = channel();
        let mut session = Self {
            mcp: None,
            proxy,
            export: None,
            export_out: None,
            window: session_window,
            playback: None,
            audio_preview: AudioPreview::spawn(),
            preview,
            gpu,
            presenter,
            state,
            next_repaint: None,
            tracker: RequestTracker::default(),
            preview_playing: false,
            playback_frames: PlaybackFrames::default(),
            shown: None,
            snapshot: None,
            compare_error: None,
            surface_error: None,
            was_playing: false,
            audio_revision: 0,
            package_roots,
            preview_paths: paths.clone(),
            paths,
            paths_file: None,
            recent_file: crate::recent::default_file(),
            thumbnail_folder: crate::thumbnails::default_folder(),
            thumbnail_capture: None,
            thumbnail_write: None,
            paths_template: None,
            template_paths: None,
            title: String::new(),
            catalog: Some(catalog),
            audio_library: Some(audio_library),
            sticker_library: Some(sticker_library),
            font_library: Some(font_library),
            encoder_probe: Some(encoder_probe),
            clip_animation_library: Some(clip_animation_library),
            text_style_library: Some(text_style_library),
            pack_list: None,
            pack_sizes: None,
            tasks: Tasks::default(),
            arrivals,
            arrival_sender,
            exit_accepted: false,
            startup_file: None,
            close_exits: false,
            autosave,
            proxies,
            proxy_revision: 0,
            next_proxy_recheck: Instant::now() + crate::proxy::RECHECK_INTERVAL,
            proxy_sources: (None, Vec::new()),
            proxy_statuses: None,
            bundle_copy: None,
            template_save: None,
            agent_template: None,
            dock_geometry_changed_at: None,
            floating_titles: HashMap::new(),
            drew_this_turn: false,
            last_draw: None,
            answered: Vec::new(),
            answered_at: None,
            redraw_again: false,
            #[cfg(debug_assertions)]
            smoke,
        };
        session.sync_floating_windows(event_loop);
        let mcp = crate::settings::startup_mcp();
        session.state.ui.mcp.load(&mcp);
        session.apply_mcp(&mcp);
        session.reload_recent();
        // A project file double-clicked in Explorer opens in this editor.
        if let Err(message) = crate::file_association::register() {
            session.state.report_error(Message::Technical(message));
        }
        // A smoke check goes straight to its project.
        #[cfg(debug_assertions)]
        let startup = if session.smoke.enabled { Startup::Launcher } else { startup };
        #[cfg(debug_assertions)]
        let launcher = !session.smoke.enabled;
        #[cfg(not(debug_assertions))]
        let launcher = true;
        if launcher {
            // A project given to open still loads behind the launcher, which stays if it fails.
            session.state.ui.launcher = Some(LauncherUi::default());
        }
        match startup {
            Startup::Open(file) => {
                session.startup_file = Some(file.clone());
                let action = session.tasks.open_file(&mut session.state, file);
                session.perform(action);
            }
            Startup::Launcher => {}
        }
        Ok(session)
    }

    /// Reads the history of projects again for the launcher and File > Open recent.
    fn reload_recent(&mut self) {
        self.state.ui.recent = self.recent_file.as_deref().map(crate::recent::RecentList::load).map(|list| list.entries().to_vec()).unwrap_or_default();
    }

    /// Puts the project file open now first in the history, when it has one, with what its card
    /// shows, and makes its thumbnail when it has none.
    fn record_recent(&mut self) {
        let (Some(history), Some(project)) = (self.recent_file.clone(), self.state.project_file().map(Path::to_path_buf)) else { return };
        let info = crate::recent::ProjectInfo::of(self.state.project(), &project);
        match crate::recent::record(&history, &project, crate::recovery::unix_now(), Some(info)) {
            Ok(list) => self.state.ui.recent = list.entries().to_vec(),
            Err(message) => self.state.report_error(Message::RecentSaveFailed(message)),
        }
        self.refresh_thumbnail(false);
    }

    /// Lets `change` edit the history on disk and shows the result.
    fn change_recent(&mut self, change: impl FnOnce(&mut crate::recent::RecentList) -> bool) {
        let Some(history) = self.recent_file.clone() else { return };
        match crate::recent::update(&history, change) {
            Ok(list) => self.state.ui.recent = list.entries().to_vec(),
            Err(message) => self.state.report_error(Message::RecentSaveFailed(message)),
        }
    }

    /// Renders the frame under the playhead for the thumbnail of the open project; `force` makes
    /// one even when there is one (a save). The picture is written on its own thread.
    fn refresh_thumbnail(&mut self, force: bool) {
        let (Some(_), Some(file)) = (self.thumbnail_folder.as_ref(), self.state.project_file().map(Path::to_path_buf)) else { return };
        if self.thumbnail_capture.is_some() || self.thumbnail_write.is_some() {
            return;
        }
        let key = crate::recent::key(&file);
        if !force && self.state.ui.recent.iter().any(|entry| crate::recent::key(&entry.path) == key && entry.thumbnail.as_ref().is_some_and(|thumbnail| thumbnail.is_file())) {
            return;
        }
        let project = Arc::new(self.state.project().clone());
        let frames = engine::frame_count(&project);
        if frames <= 0 {
            return;
        }
        let frame = frame_index(&project, self.state.playhead()).clamp(0, frames - 1);
        let (width, height) = (project.output.width, project.output.height);
        let (sender, receiver) = channel();
        let (paths, window) = (self.paths.clone(), self.window.clone());
        self.preview.run_on_thread(Box::new(move |producer: &mut D3d12Producer| {
            let _ = sender.send(producer.capture(&project, &paths, frame));
            window.request_redraw();
        }));
        self.thumbnail_capture = Some((file, width, height, receiver));
    }

    /// Takes the frame rendered for a thumbnail to a thread that writes it, and once written
    /// records it in the history.
    fn poll_thumbnail(&mut self) {
        use std::sync::mpsc::TryRecvError;
        if let Some((_, _, _, receiver)) = &self.thumbnail_capture {
            let rendered = match receiver.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => None,
                Ok(rendered) => Some(rendered),
            };
            let Some((file, width, height, _)) = self.thumbnail_capture.take() else { return };
            match (rendered, self.thumbnail_folder.clone()) {
                (Some(Ok(rgba)), Some(folder)) => {
                    let (sender, receiver) = channel();
                    let window = self.window.clone();
                    std::thread::spawn(move || {
                        let written = crate::thumbnails::write(&folder, &file, &rgba, width, height);
                        let _ = sender.send((file, written));
                        window.request_redraw();
                    });
                    self.thumbnail_write = Some(receiver);
                }
                (Some(Err(message)), _) => eprintln!("gpufx-editor: rendering the thumbnail of {} failed: {message}", file.display()),
                _ => {}
            }
        }
        if let Some(receiver) = &self.thumbnail_write {
            let written = match receiver.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => None,
                Ok(written) => Some(written),
            };
            self.thumbnail_write = None;
            match written {
                Some((file, Ok(thumbnail))) => self.change_recent(|list| list.set_thumbnail(&file, Some(thumbnail))),
                Some((file, Err(message))) => eprintln!("gpufx-editor: writing the thumbnail of {} failed: {message}", file.display()),
                None => {}
            }
        }
    }

    /// Takes `paths` off the history and deletes their thumbnails; the project files stay.
    fn forget_paths(&mut self, paths: &[PathBuf]) {
        let keys: Vec<String> = paths.iter().map(|path| crate::recent::key(path)).collect();
        let thumbnails: Vec<PathBuf> = self.state.ui.recent.iter().filter(|entry| keys.contains(&crate::recent::key(&entry.path))).filter_map(|entry| entry.thumbnail.clone()).collect();
        self.change_recent(|list| paths.iter().fold(false, |changed, path| list.remove(path) | changed));
        if let Some(folder) = &self.thumbnail_folder {
            for thumbnail in &thumbnails {
                crate::thumbnails::remove(folder, thumbnail);
            }
        }
        if let Some(launcher) = self.state.ui.launcher.as_mut() {
            launcher.forget(&keys);
        }
    }

    /// Takes project `index` of the history shown off it; the file stays.
    fn forget_recent(&mut self, index: usize) {
        if let Some(path) = self.state.ui.recent.get(index).map(|entry| entry.path.clone()) {
            self.forget_paths(&[path]);
        }
    }

    /// The projects picked in the launcher, taken off the history.
    fn forget_selected(&mut self) {
        let selected = self.state.ui.launcher.as_ref().map(|launcher| launcher.selected.clone()).unwrap_or_default();
        self.forget_paths(&selected);
    }

    /// Sends the projects the launcher's Delete confirmed to the Recycle Bin with their bundle and
    /// packed copy, and takes them off the history. One another editor has open is left alone.
    fn trash_confirmed(&mut self) {
        let paths = self.state.ui.launcher.as_mut().map(|launcher| std::mem::take(&mut launcher.trash)).unwrap_or_default();
        let mut gone = Vec::new();
        for path in paths {
            if held_elsewhere(&path) {
                self.state.report_refused(Message::ProjectInUse(path.display().to_string()));
                continue;
            }
            match crate::project_files::delete_project(&path, crate::project_files::to_recycle_bin) {
                Ok(_) => gone.push(path),
                Err(message) => self.state.report_error(Message::LauncherDeleteFailed(message)),
            }
        }
        if !gone.is_empty() {
            self.forget_paths(&gone);
            self.state.report_info(Message::LauncherDeleted(gone.len()));
        }
    }

    /// Renames project `index` of the history to the name typed in the launcher's Rename.
    fn rename_recent(&mut self, index: usize) {
        let Some(name) = self.state.ui.launcher.as_mut().and_then(|launcher| launcher.rename.take()).map(|rename| rename.name) else { return };
        let Some(entry) = self.state.ui.recent.get(index).cloned() else { return };
        if held_elsewhere(&entry.path) {
            self.state.report_refused(Message::ProjectInUse(entry.path.display().to_string()));
            return;
        }
        match crate::project_files::rename(&entry.path, &name) {
            Ok(renamed) => {
                let thumbnail = self.thumbnail_folder.as_deref().and_then(|folder| crate::thumbnails::follow(folder, entry.thumbnail.as_deref(), &renamed));
                self.change_recent(|list| list.relocate(&entry.path, &renamed, thumbnail));
            }
            Err(message) => self.state.report_error(Message::LauncherRenameFailed(message)),
        }
    }

    /// Copies project `index` of the history with its bundle, and lists the copy first.
    fn duplicate_recent(&mut self, index: usize) {
        let Some(entry) = self.state.ui.recent.get(index).cloned() else { return };
        match crate::project_files::duplicate(&entry.path) {
            Ok(copy) => {
                let thumbnail = self.thumbnail_folder.as_deref().and_then(|folder| crate::thumbnails::copy_for(folder, entry.thumbnail.as_deref(), &copy));
                self.change_recent(|list| {
                    list.touch_with(&copy, crate::recovery::unix_now(), entry.info);
                    list.set_thumbnail(&copy, thumbnail);
                    true
                });
            }
            Err(message) => self.state.report_error(Message::LauncherDuplicateFailed(message)),
        }
    }

    /// Opens Explorer on the folder of project `index` of the history.
    fn reveal_recent(&mut self, index: usize) {
        let Some(path) = self.state.ui.recent.get(index).map(|entry| entry.path.clone()) else { return };
        if let Err(message) = crate::project_files::reveal(&path) {
            self.state.report_error(Message::LauncherRevealFailed(message));
        }
    }

    /// Points project `index` of the history at `path`, picked by Find again; its thumbnail follows.
    fn relocate_recent(&mut self, index: usize, path: PathBuf) {
        let Some(entry) = self.state.ui.recent.get(index).cloned() else { return };
        let thumbnail = self.thumbnail_folder.as_deref().and_then(|folder| crate::thumbnails::follow(folder, entry.thumbnail.as_deref(), &path));
        self.change_recent(|list| list.relocate(&entry.path, &path, thumbnail));
        if let Some(launcher) = self.state.ui.launcher.as_mut() {
            launcher.forget(&[crate::recent::key(&entry.path)]);
        }
    }

    /// Stops the MCP server, then starts it again with `settings` when they turn it on. A server
    /// that cannot start (a port in use, an address not of this machine) stays off and says why in
    /// its window.
    fn apply_mcp(&mut self, settings: &crate::settings::McpSettings) {
        // The old server lets go of its port before the new one takes it.
        self.mcp = None;
        let panel = &mut self.state.ui.mcp;
        panel.running = None;
        panel.error = None;
        if !settings.enabled {
            return;
        }
        let proxy = self.proxy.clone();
        let wake = move || {
            let _ = proxy.send_event(AgentWake);
        };
        let started = crate::mcp::HttpOptions::parse(&settings.bind, settings.port, &settings.token).and_then(|options| crate::mcp::WindowServer::start(options, self.package_roots.clone(), user_package_root(), wake));
        match started {
            Ok(server) => {
                self.state.ui.mcp.running = Some(server.http.url());
                self.mcp = Some(server);
            }
            Err(message) => {
                eprintln!("gpufx-editor: the MCP server did not start: {message}");
                self.state.ui.mcp.error = Some(message);
            }
        }
    }

    /// Runs what the agent asked, on this thread like any other edit, and applies what follows from it.
    fn serve_agent(&mut self) {
        let Some(server) = self.mcp.take() else { return };
        while let Ok(inbound) = server.inbound.try_recv() {
            match inbound {
                crate::mcp::Inbound::Agent { prepared, reply } => {
                    let _ = reply.send(execute(self, prepared));
                    // Before the next request: a capture right after an open needs the paths of the new file.
                    self.sync_project_paths();
                    self.sync_audio_project();
                    self.apply_transport();
                }
                crate::mcp::Inbound::PacksChanged { done } => {
                    self.packs_changed();
                    let _ = done.send(());
                }
                crate::mcp::Inbound::RemovePack { pack, done } => {
                    let answer = if self.state.is_exporting() { Err("an export is running; packages change after it".to_owned()) } else { self.remove_pack_for_agent(&pack) };
                    let _ = done.send(answer);
                }
                crate::mcp::Inbound::ExportRunning { reply } => {
                    let _ = reply.send(self.state.is_exporting());
                }
            }
        }
        self.mcp = Some(server);
        self.window.request_redraw();
    }

    /// Removes a pack as the package manager does, for the MCP tool `package_remove`.
    fn remove_pack_for_agent(&mut self, pack: &InstalledPack) -> Result<(), String> {
        let user_root = user_package_root().ok_or("LOCALAPPDATA is not set")?;
        // A sound being played, or a running playback, holds files of the pack open.
        self.audio_preview.stop();
        self.playback = None;
        self.state.reopen_playback();
        crate::package_manager::uninstall(&self.package_roots, &user_root, pack)?;
        if crate::package_manager::is_shader_key(&pack.key) {
            self.state.previews.get_mut().forget(&format!("packages/{}", pack.key));
        }
        Ok(())
    }

    fn apply_outcome(&mut self, Outcome { id, result }: Outcome<PreviewImage>) {
        if !is_current(self.tracker.wanted(), self.shown, id) {
            // Not shown, and it says nothing about what is wanted now.
            if let Ok(Some(frame)) = result {
                self.preview.give_back(frame);
            }
            return;
        }
        match result {
            Ok(frame) => {
                self.shown = Some(id);
                self.state.set_preview_error(self.surface_error.clone());
                if let Some(old) = self.presenter.set_frame(&self.gpu, frame) {
                    self.preview.give_back(old);
                }
                #[cfg(debug_assertions)]
                self.report_smoke_frame();
            }
            Err(message) => {
                #[cfg(debug_assertions)]
                if self.smoke.enabled {
                    println!("smoke error: {message}");
                }
                self.state.set_preview_error(Some(message));
            }
        }
    }

    /// Takes the package list once its scan has finished.
    fn collect_catalog(&mut self) {
        if let Some(Ok(catalog)) = self.catalog.as_ref().map(Receiver::try_recv) {
            self.state.catalog = catalog;
            self.catalog = None;
        }
    }

    /// Takes the installed text and subtitle style packs once their scan has finished.
    fn collect_text_style_library(&mut self) {
        if let Some(Ok(library)) = self.text_style_library.as_ref().map(Receiver::try_recv) {
            self.state.text_style_library = library;
            self.text_style_library = None;
        }
    }

    /// Takes the installed clip animation packs once their scan has finished.
    fn collect_clip_animation_library(&mut self) {
        if let Some(Ok((library, table))) = self.clip_animation_library.as_ref().map(Receiver::try_recv) {
            // The engine never reads a pack: it plays the curves the editor hands it. The table was
            // built on the scan thread, where the curves were measured.
            engine::set_pack_presets(table);
            self.state.clip_animation_library = library;
            self.clip_animation_library = None;
            // Frames drawn without the new curves must be drawn again.
            self.tracker = RequestTracker::default();
            self.shown = None;
        }
    }

    /// Takes the installed font packs once their scan has finished.
    fn collect_font_library(&mut self) {
        if let Some(Ok(library)) = self.font_library.as_ref().map(Receiver::try_recv) {
            self.state.font_library = library;
            self.font_library = None;
            // Frames drawn before the packs were known are drawn again; a text's shape is keyed by
            // the stamp of its font file, so it follows the file on its own.
            self.tracker = RequestTracker::default();
            self.shown = None;
        }
    }

    /// Takes the installed sticker packs once their scan has finished.
    fn collect_sticker_library(&mut self) {
        if let Some(Ok(library)) = self.sticker_library.as_ref().map(Receiver::try_recv) {
            self.state.sticker_library = library;
            self.sticker_library = None;
        }
    }

    /// Takes the encoder list once each encoder has been tried, keeping the selection.
    fn collect_encoder_probe(&mut self) {
        if let Some(Ok(options)) = self.encoder_probe.as_ref().map(Receiver::try_recv) {
            self.state.encoder = reselect(&options, &self.state.encoders, self.state.encoder);
            self.state.encoders = options;
            self.encoder_probe = None;
        }
    }

    fn collect_audio_library(&mut self) {
        if let Some(Ok(library)) = self.audio_library.as_ref().map(Receiver::try_recv) {
            self.state.audio_library = library;
            self.audio_library = None;
        }
    }

    /// Follows the preview of a library sound and carries out what the Audio tab asked.
    fn sync_audio_preview(&mut self) {
        self.state.ui.previewing = self.audio_preview.playing();
        // Leaving the Audio tab leaves the sound with no button to stop it.
        if self.state.ui.left_tab != LeftTab::Audio && self.state.ui.previewing.is_some() {
            self.audio_preview.stop();
        }
        if let Some(message) = self.audio_preview.take_error() {
            self.state.report_refused(Message::SoundPreviewFailed(message));
        }
        match self.state.ui.preview_wish.take() {
            Some(SoundPreviewWish::Play { source, duration }) if !self.state.is_exporting() => {
                if self.state.is_playing() {
                    self.state.toggle_playback();
                }
                self.audio_preview.play(source, duration, self.paths.clone());
            }
            Some(SoundPreviewWish::Stop) => self.audio_preview.stop(),
            _ => {}
        }
    }

    /// A library sound waiting to become a clip is measured off this thread.
    fn start_library_add(&mut self) {
        let Some((item, target)) = self.state.ui.library_add.take() else { return };
        let action = self.tasks.begin_library_add(&mut self.state, item, target);
        self.perform(action);
    }

    fn collect_preview(&mut self) {
        if let Some(outcome) = self.preview.poll() {
            self.apply_outcome(outcome);
        }
        if let Some(message) = self.preview.spawn_error() {
            let message = message.to_owned();
            self.state.set_preview_error(Some(message));
        }
        // An error of this thread, the presenter's: the worker has its own, and the export is a process.
        if let Some(message) = self.gpu.take_error() {
            self.state.set_preview_error(Some(format!("wgpu error: {message}")));
        }
        if let Some(message) = self.gpu.device_lost() {
            self.state.set_preview_error(Some(format!("the GPU device was lost: {message}")));
        }
    }

    #[cfg(debug_assertions)]
    fn report_smoke_frame(&mut self) {
        if !self.smoke.enabled || self.smoke.reported {
            return;
        }
        let Some(frame) = self.presenter.frame() else { return };
        self.smoke.reported = true;
        match frame.image.read_rgba(&self.gpu) {
            Ok(rgba) => {
                let pixels = rgba.len() / 4;
                let mean = |channel: usize| rgba.iter().skip(channel).step_by(4).map(|&b| u64::from(b)).sum::<u64>() / pixels.max(1) as u64;
                println!("smoke frame {}x{} mean rgba {} {} {} {} first pixel {:?}", frame.image.width(), frame.image.height(), mean(0), mean(1), mean(2), mean(3), &rgba[..4]);
            }
            Err(message) => println!("smoke read-back failed: {message}"),
        }
        let linger = std::env::var(SMOKE_LINGER_VARIABLE).ok().and_then(|text| text.parse().ok()).map_or(SMOKE_LINGER, Duration::from_secs);
        self.smoke.exit_at = Instant::now().checked_add(linger);
        if self.smoke.play {
            self.state.toggle_playback();
            self.smoke.seek_due = Instant::now().checked_add(SMOKE_SEEK_AFTER);
        }
    }

    /// Seeks once, part way through the check, and remembers the gaps so far.
    #[cfg(debug_assertions)]
    fn drive_smoke(&mut self) {
        if self.smoke.seek_due.is_some_and(|at| at <= Instant::now()) {
            self.smoke.seek_due = None;
            self.smoke.underrun_before_seek = self.playback.as_ref().map_or(0, |playback| playback.thread().shared().stats().underrun);
            self.state.scrub_to(Time::from_ticks(engine::TICKS_PER_SECOND));
            self.state.end_scrub();
        }
    }

    #[cfg(debug_assertions)]
    fn report_smoke_audio(&self) {
        if let (true, Some(playback)) = (self.smoke.play, &self.playback) {
            let stats = playback.thread().shared().stats();
            let after_seek = stats.underrun - self.smoke.underrun_before_seek;
            println!("smoke audio played {} underrun {} (before the seek {}, after it {}) delay {} frames, {} ms", stats.played, stats.underrun, self.smoke.underrun_before_seek, after_seek, stats.delay, frames_to_ms(stats.delay));
        }
    }

    /// Lets the preview free what it kept for the next frames once playback stopped.
    fn trim_after_playback(&mut self) {
        let playing = self.state.is_playing();
        if self.was_playing && !playing {
            self.preview.run_on_thread(Box::new(|producer: &mut D3d12Producer| producer.trim()));
        }
        self.was_playing = playing;
    }

    /// Follows the clock, and notices the end of the timeline or a failure.
    fn poll_playback(&mut self) {
        let Some(playback) = &self.playback else { return };
        if let Some(message) = playback.thread().take_error() {
            self.state.playback_ended(Some(message));
            self.playback = None;
            return;
        }
        self.state.set_silence_ms(frames_to_ms(playback.thread().shared().stats().gaps));
        if !self.state.is_playing() {
            return;
        }
        let reading = playback.thread().reading();
        self.state.follow_clock(reading.playhead());
        if reading.finished() {
            playback.thread().stop();
            self.state.playback_ended(None);
        }
    }

    fn sync_audio_project(&mut self) {
        let revision = self.state.audio_revision();
        if revision == self.audio_revision {
            return;
        }
        self.audio_revision = revision;
        if let Some(playback) = &self.playback {
            playback.thread().set_project(Arc::new(self.state.project().clone()));
        }
    }

    fn apply_transport(&mut self) {
        for command in self.state.take_transport() {
            match command {
                TransportCommand::Play { from } => {
                    self.audio_preview.stop();
                    if self.playback.is_none() {
                        match Playback::open(self.state.project(), self.paths.clone()) {
                            Ok(playback) => {
                                self.audio_revision = self.state.audio_revision();
                                self.state.set_no_sound(playback.no_sound().map(str::to_owned));
                                self.playback = Some(playback);
                            }
                            Err(message) => {
                                self.state.playback_ended(Some(message));
                                continue;
                            }
                        }
                    }
                    if let Some(playback) = &self.playback {
                        playback.thread().play(from);
                    }
                }
                TransportCommand::Stop => {
                    if let Some(playback) = &self.playback {
                        playback.thread().stop();
                    }
                }
                TransportCommand::Seek(time) => {
                    if let Some(playback) = &self.playback {
                        playback.thread().seek(time);
                    }
                }
            }
        }
    }

    /// Starts an export of the current project to `out` in a child process. Playback and the
    /// preview stop first, so the child has the GPU memory and decoders; it starts once the preview
    /// has let go.
    fn start_export(&mut self, out: PathBuf, encoder: Option<EncoderChoice>, overwrite: bool) {
        if self.state.is_exporting() {
            self.state.report_refused(Message::ExportAlreadyRunning);
            return;
        }
        if let Some(reason) = export_blocker(self.state.project()) {
            self.state.report_error(reason);
            return;
        }
        let Some(choice) = encoder.or_else(|| self.state.encoders.get(self.state.encoder).map(|option| option.choice.clone())) else { return };
        let total = engine::frame_count(self.state.project());
        self.state.begin_export(total);
        self.playback = None;
        self.audio_preview.stop();
        let preview_released = self.preview.suspend();
        let job = ExportJob { project: self.state.project().clone(), project_file: self.state.project_file().map(Path::to_path_buf), paths: self.paths.clone(), out: out.clone(), encoder: choice, hashes: None, keyframe_interval: None, overwrite };
        let window = self.window.clone();
        match ExportWorker::start(job, self.package_roots.clone(), sibling_render_exe(), preview_released, move || window.request_redraw()) {
            Ok(worker) => {
                self.export = Some(worker);
                self.export_out = Some(out);
            }
            Err(message) => {
                self.state.end_export(Status::Error(Message::ExportFailed(message)));
                self.resume_preview();
            }
        }
    }

    /// Follows the running export. When it ends, the preview comes back.
    fn poll_export(&mut self) {
        let Some(export) = &mut self.export else { return };
        self.state.set_export_progress(export.progress());
        let Some(outcome) = export.poll() else { return };
        self.export = None;
        self.state.finish_agent_export(&outcome);
        let out = self.export_out.take().unwrap_or_default();
        let status = match outcome {
            ExportOutcome::Finished(report) => crate::export::finished_status(finished_message(&report, &out, self.state.project().output.audio.is_some()), &out, self.state.project()),
            ExportOutcome::Cancelled => Status::Info(Message::ExportCancelled),
            ExportOutcome::Failed(message) => Status::Error(message),
        };
        self.state.end_export(status);
        self.resume_preview();
    }

    /// Brings the preview back after an export. The last wish was dropped with the suspension, so
    /// it is sent again.
    fn resume_preview(&mut self) {
        self.preview.resume();
        self.tracker = RequestTracker::default();
        self.shown = None;
    }

    /// Asks for the frame under the playhead when the wish changed since the last request.
    fn request_preview(&mut self) {
        if self.state.is_exporting() {
            return;
        }
        // While the template dialog is up, the preview shows the template as filled, at the
        // dialog's time; it has revisions of its own (see `TemplateSession::preview_revision`).
        let template = self.state.ui.template_apply.session.as_ref().map(|session| (session.preview_revision(), session.project().clone(), session.time));
        let compare = if template.is_some() { crate::preview::CompareMode::Off } else { self.state.ui.compare };
        // Each comparison mode is a project state of its own for the requests.
        let revision = match &template {
            Some((revision, _, _)) => *revision,
            None => crate::preview::compare_revision(self.state.revision(), compare),
        };
        let due = match &template {
            Some((_, project, time)) => frame_index(project, *time),
            None => frame_index(self.state.project(), self.state.playhead()),
        };
        let run = self.playback.as_ref().filter(|_| self.state.is_playing() && template.is_none()).map(|playback| PlaybackRun { started: playback.thread().shared().run(), revision });
        let frame = self.playback_frames.pick(run, due);
        // While playing, a fast clip may show only keyframes; when playback stops the frame under
        // the playhead is asked for again, so the exact frame replaces the approximate one.
        if std::mem::replace(&mut self.preview_playing, run.is_some()) && run.is_none() {
            self.tracker = RequestTracker::default();
        }
        if !self.tracker.should_send(revision, frame) {
            return;
        }
        // The template's own packs come before the installed ones, as in the project it makes.
        let paths = match &template {
            Some((_, project, _)) => self.template_preview_paths(project.template.as_deref()),
            None => self.preview_paths.clone(),
        };
        let stale = self.snapshot.as_ref().is_none_or(|(known, _, _)| *known != revision);
        if let (true, Some((_, project, _))) = (stale, &template) {
            self.snapshot = Some((revision, project.clone(), None));
        } else if stale {
            let project = self.state.project().clone();
            // Preview only: the export takes the project from the state, never from here. A
            // "before" that cannot be made is reported, and the project is shown as it is.
            let bare = |state: &mut crate::editor::EditorState, last: &mut Option<String>| match crate::preview::without_clip_effects(&project) {
                Ok(bare) => {
                    *last = None;
                    Some(bare)
                }
                Err(error) => {
                    let text = error.to_string();
                    if last.as_ref() != Some(&text) {
                        state.report_error(Message::CompareBeforeFailed(text.clone()));
                        *last = Some(text);
                    }
                    None
                }
            };
            let (shown, original) = match compare {
                crate::preview::CompareMode::Off => (project.clone(), None),
                crate::preview::CompareMode::Bypass => (bare(&mut self.state, &mut self.compare_error).unwrap_or_else(|| project.clone()), None),
                crate::preview::CompareMode::Split => (project.clone(), bare(&mut self.state, &mut self.compare_error).map(Arc::new)),
            };
            self.snapshot = Some((revision, Arc::new(shown), original));
        }
        if let Some((_, project, original)) = &self.snapshot {
            self.preview.request(PreviewRequest { revision, project: project.clone(), paths, frame, playing: run.is_some(), original: original.clone() });
        }
    }

    /// The paths the template dialog previews with: an unsaved project made from `template`, kept
    /// while the template stays the same.
    fn template_preview_paths(&mut self, template: Option<&str>) -> Arc<ProjectPaths> {
        if let Some((known, paths)) = &self.template_paths {
            if known.as_deref() == template {
                return paths.clone();
            }
        }
        let paths = Arc::new(project_paths(None, template, &self.package_roots));
        self.template_paths = Some((template.map(str::to_owned), paths.clone()));
        paths
    }

    /// Records the outcome of a resize. A failure is shown; once it is gone, so is its message.
    fn set_surface_error(&mut self, error: Option<String>) {
        let shown = self.state.preview_error().map(str::to_owned);
        if error.is_none() && shown == self.surface_error {
            self.state.set_preview_error(None);
        }
        if let Some(message) = &error {
            self.state.set_preview_error(Some(message.clone()));
        }
        self.surface_error = error;
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        self.collect_catalog();
        self.collect_audio_library();
        self.collect_sticker_library();
        self.collect_font_library();
        self.collect_encoder_probe();
        self.collect_clip_animation_library();
        self.collect_text_style_library();
        self.collect_pack_list();
        self.collect_arrivals();
        self.poll_bundle_copy();
        self.poll_template_save();
        self.poll_thumbnail();
        self.poll_agent_template();
        self.poll_export();
        self.collect_preview();
        self.poll_playback();
        self.trim_after_playback();
        #[cfg(debug_assertions)]
        self.drive_smoke();
        if let Some(retried) = self.presenter.retry_resize(&self.gpu) {
            self.set_surface_error(retried.err());
        }
        self.state.ui.fullscreen = self.presenter.window().fullscreen().is_some();
        self.finish_window_drags();
        let mut requests = Vec::new();
        let state = &mut self.state;
        let mut ui_time = Duration::ZERO;
        let mut caption_hits = Vec::new();
        let delay = self.presenter.render(&self.gpu, |root, preview, pass| {
            let started = Instant::now();
            ui::show_pass(root, state, &mut requests, preview, pass);
            caption_hits.push((pass.window, ui::window_frame::take_hits(root.ctx()), root.ctx().pixels_per_point()));
            ui_time += started.elapsed();
        })?;
        for (window, hits, scale) in caption_hits {
            if let Some(window) = self.any_window(window) {
                crate::frame_hit::set_hits(window, hits, scale);
            }
        }
        self.adopt_tear_offs(event_loop);
        let open_before: Vec<u64> = self.presenter.floating_windows().map(|(id, _)| id).collect();
        self.sync_floating_windows(event_loop);
        let opened: Vec<u64> = self.presenter.floating_windows().map(|(id, _)| id).filter(|id| !open_before.contains(id)).collect();
        self.start_native_moves(&opened);
        let next_drop = self.tasks.next_file_drop(&mut self.state);
        self.perform(next_drop);
        if let Some(clip) = self.state.ui.font_file_request.take() {
            self.begin_task(Request::PickFont { clip });
        }
        if let Some((clip, slot)) = self.state.ui.texture_file_request.take() {
            self.begin_task(Request::PickTexture { clip, slot });
        }
        if let Some(model) = self.state.ui.matte_import_request.take() {
            self.begin_task(Request::ImportMatteModel { model });
        }
        if let Some(model) = self.state.ui.matte_fetch_request.take() {
            // Runs on its own thread, outside the load slot; a second click while it runs does nothing.
            crate::matting_models::start_download(model);
        }
        self.matte_downloads_finished();
        if std::mem::take(&mut self.state.ui.tracking_model_import_request) {
            self.begin_task(Request::ImportTrackingModel);
        }
        if let Some(model) = self.state.ui.tracking_model_fetch_request.take() {
            crate::tracking_models::start_download(model);
        }
        self.tracking_downloads_finished();
        if let Some(ask) = self.state.ui.track_run_request.take() {
            // The preview's paths: a tracker run reads the proxy when there is one.
            let media = self.state.project().motion_track(ask.track_id).map(|track| track.media_path.clone());
            if let Some(media) = media {
                let path = self.preview_paths.video_decode_path(&media);
                self.state.run_track_ask(path, ask);
            }
        }
        if let Some(key) = self.state.ui.face_censor_request.take() {
            // The preview's paths: the faces are found on the proxy when there is one.
            let started = self.state.face_request(key, crate::face_censor::FaceCensorStyle::default()).and_then(|request| {
                let path = self.preview_paths.video_decode_path(&request.media_path);
                self.state.start_face_censor(path, request)
            });
            if let Err(message) = started {
                self.state.report_error(Message::FaceCensorFailed(message));
            }
        }
        if let Some((key, markers_only)) = self.state.ui.scene_request.take() {
            // The preview's paths: the cuts are found on the proxy when there is one.
            let source = self.state.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).map(|clip| clip.source.clone());
            if let Some(source) = source {
                let path = self.preview_paths.video_decode_path(&source);
                self.state.detect_scenes(path, key, markers_only);
            }
        }
        if let Some(track) = self.state.ui.subtitle_export_request.take() {
            self.begin_task(Request::ExportSubtitles { track });
        }
        #[cfg(debug_assertions)]
        self.record_smoke_ui(ui_time);
        #[cfg(not(debug_assertions))]
        let _ = ui_time;
        let delay = if self.state.is_exporting() {
            delay.min(EXPORT_REPAINT)
        } else if self.state.is_playing() || self.tasks.has_waiting_load() || !self.state.ui.drop_batches.is_empty() || self.presenter.resize_pending() {
            delay.min(PLAYING_REPAINT)
        } else {
            delay
        };
        self.next_repaint = self.smoke_exit_at().filter(|_| !self.state.is_playing()).or_else(|| Instant::now().checked_add(delay));
        // A request can change the status line, which only the next frame shows. Asked once the
        // turn ends: a redraw asked now could be taken for one this frame already answered.
        if !requests.is_empty() {
            self.redraw_again = true;
        }
        for request in requests {
            self.handle(request);
        }
        self.start_library_add();
        self.sync_audio_preview();
        self.sync_project_paths();
        self.sync_proxies();
        self.sync_title();
        self.tick_autosave();
        self.sync_audio_project();
        self.apply_transport();
        self.request_preview();
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn record_smoke_ui(&mut self, time: Duration) {
        // The first frames measure font and panel setup, not the visuals.
        self.smoke.ui_frames += 1;
        if self.smoke.enabled && self.smoke.ui_frames > SMOKE_UI_FRAMES_IGNORED {
            let times = if self.state.visuals.get_mut().generating() { &mut self.smoke.ui_generating } else { &mut self.smoke.ui_idle };
            times.add(time);
        }
    }

    /// When a running smoke check will end the app.
    #[cfg(debug_assertions)]
    fn smoke_exit_at(&self) -> Option<Instant> {
        self.smoke.exit_at
    }

    #[cfg(not(debug_assertions))]
    fn smoke_exit_at(&self) -> Option<Instant> {
        None
    }

    fn smoke_finished(&self) -> bool {
        self.smoke_exit_at().is_some_and(|at| at <= Instant::now())
    }

    /// Keeps the shared paths with the file the project now belongs to. Audio threads hold the old
    /// paths, so playback is closed here and, if it was running, reopened from the playhead.
    fn sync_project_paths(&mut self) {
        let same_file = self.paths_file.as_deref() == self.state.project_file();
        if same_file && self.paths_template.as_deref() == self.state.project().template.as_deref() {
            return;
        }
        if !same_file {
            match self.state.project_file().map(Path::to_path_buf) {
                Some(file) => {
                    if !self.state.claim_project_lock(&file) {
                        self.state.report_refused(Message::ProjectInUse(file.display().to_string()));
                    }
                }
                None => self.state.release_project_lock(),
            }
        }
        self.paths_file = self.state.project_file().map(Path::to_path_buf);
        self.paths_template = self.state.project().template.clone();
        let bundled_before = self.paths.bundled_roots().to_vec();
        self.build_paths();
        if self.paths.bundled_roots() != bundled_before {
            // The packs the project brings join the libraries, so its animations and audio
            // filters play from them as well.
            self.packs_changed();
        }
        self.state.visuals.get_mut().set_paths(self.paths.clone());
        self.offer_pack_restore();
        // The audio played on since this frame polled it, so catch up first.
        self.poll_playback();
        self.playback = None;
        self.state.reopen_playback();
    }

    /// Writes the dock layout to the settings, and remembers it as the one saved.
    fn save_dock_layout(&mut self) {
        self.dock_geometry_changed_at = None;
        self.state.ui.dock_saved = Some(self.state.ui.dock.shape());
        if let Err(message) = crate::settings::save_dock_layout(&self.state.ui.dock) {
            self.state.report_error(Message::PanelSizesSaveFailed(message));
        }
    }

    /// Saves where the floating windows are if one moved and has rested since, or at once with
    /// `now`. Returns when to check again while one still moves.
    fn save_dock_geometry(&mut self, now: bool) -> Option<Instant> {
        let changed_at = self.dock_geometry_changed_at?;
        let due = changed_at + DOCK_GEOMETRY_SAVE_DELAY;
        if now || Instant::now() >= due {
            self.save_dock_layout();
            return None;
        }
        Some(due)
    }

    /// The main window (`None`) or floating window `id`.
    fn any_window(&self, window: Option<u64>) -> Option<&Window> {
        match window {
            None => Some(self.presenter.window()),
            Some(id) => self.presenter.floating_windows().find(|(other, _)| *other == id).map(|(_, window)| window),
        }
    }

    /// Gives the tabs dragged out of a dock area this frame windows of their own, where they were
    /// dropped.
    fn adopt_tear_offs(&mut self, event_loop: &ActiveEventLoop) {
        let tear_offs = std::mem::take(&mut self.state.ui.dock.tear_offs);
        if tear_offs.is_empty() {
            return;
        }
        let monitors = monitor_rects(event_loop);
        for tear_off in tear_offs {
            let source = self.any_window(tear_off.from);
            // The outer corner, as the layout saves and restores: the windows have the same style,
            // so their client areas lie the same way inside them.
            let origin = source.and_then(|window| window.outer_position().ok()).map_or([0, 0], |position| [position.x, position.y]);
            let source_scale = tear_off.pixels_per_point as f64;
            let zoom = source.map_or(1.0, |window| source_scale / window.scale_factor());
            let tabs = [origin[0] + (tear_off.at.x as f64 * source_scale) as i32, origin[1] + (tear_off.at.y as f64 * source_scale) as i32];
            // The new window takes the scale of the monitor the tabs were dropped on.
            let scale = monitor_scale_at(event_loop, tabs).map_or(source_scale, |scale| scale * zoom);
            let (position, size) = tear_off_geometry(tabs, tear_off.size, scale);
            let (position, size) = crate::dock::fit_window(position, size, &monitors).unwrap_or((position, size));
            // Torn off mid-drag: the window opens with its tab under the pointer, which the OS
            // then moves it with. Not fitted onto a monitor, or it would leave the pointer.
            let live = tear_off.live.and_then(|grab| crate::frame_hit::cursor_position().map(|cursor| (cursor, grab)));
            let position = live.map_or(position, |(cursor, grab)| grabbed_window_position(cursor, grab, scale));
            let id = self.state.ui.dock.add_window(tear_off.state, position, size);
            if let Some((_, grab)) = live {
                self.state.ui.dock.native_moves.push(crate::dock::NativeMove { window: id, from: tear_off.from, grab });
            }
        }
        self.save_dock_layout();
    }

    /// Hands each floating window a tab drag asked to move to the OS, which moves it with the
    /// pointer while the button stays down. The window is first put with the grabbed point under
    /// the pointer. The window the drag began in forgets the press, which the OS now has.
    ///
    /// A window `opened` in this frame waits for the next one: it has not drawn yet, and the move
    /// loop the OS enters right away would leave it white until the button is released.
    fn start_native_moves(&mut self, opened: &[u64]) {
        let (moves, waiting) = split_native_moves(std::mem::take(&mut self.state.ui.dock.native_moves), opened);
        self.state.ui.dock.native_moves = waiting;
        for crate::dock::NativeMove { window: id, from, grab } in moves {
            self.presenter.focus_lost(from, &mut self.state);
            // A release that came before the window did would leave it stuck to the pointer.
            if !crate::frame_hit::primary_button_down() {
                continue;
            }
            let Some((_, window)) = self.presenter.floating_windows().find(|(other, _)| *other == id) else { continue };
            // The editor's zoom on top of the scale of the monitor the window is on.
            let zoom = self.state.ui.dock.area(Some(id)).map_or(1.0, |area| area.pixels_per_point as f64 / window.scale_factor());
            // The pointer kept moving while the window was opened and drew its first frame, and
            // the OS keeps the offset it finds when the move starts: put the grabbed point back
            // under the pointer first, for a window just torn off as for one moving its only tab.
            if let Some(cursor) = crate::frame_hit::cursor_position() {
                // A fast drag may have taken the pointer onto a monitor of another scale. Moving
                // the window there changes its scale on the way, so it is placed a second time
                // with the scale it then has.
                for _ in 0..2 {
                    let [x, y] = grabbed_window_position(cursor, grab, window.scale_factor() * zoom);
                    window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
                }
            }
            // The OS keeps its own offset from where the pointer is when its move starts, later.
            crate::frame_hit::hold(window, Some(window_grab(grab, zoom)));
            if let Err(error) = window.drag_window() {
                crate::frame_hit::hold(window, None);
                eprintln!("moving the floating window failed: {error}");
            } else if !crate::frame_hit::primary_button_down() {
                // Released already: the move will not start, and its hold must not wait for one.
                crate::frame_hit::hold(window, None);
            }
        }
    }

    /// Floating window `id` moved: while the OS moves it, finds the dock area under the pointer,
    /// whose window then draws the guides.
    fn track_window_drag(&mut self, id: u64) {
        let Some((_, window)) = self.presenter.floating_windows().find(|(other, _)| *other == id) else { return };
        if !crate::frame_hit::is_moving(window) {
            return;
        }
        let over = crate::frame_hit::cursor_position().and_then(|cursor| self.dock_area_under(cursor, id));
        let drag = Some(crate::dock::WindowDrag { window: id, over });
        if self.state.ui.dock.window_drag != drag {
            self.state.ui.dock.window_drag = drag;
            self.presenter.request_redraw_all();
        }
    }

    /// The dock area at `cursor` (physical screen pixels) of the top window there other than
    /// floating window `except`, the windows taken in the order the OS stacks them.
    fn dock_area_under(&self, cursor: [i32; 2], except: u64) -> Option<crate::dock::DragOver> {
        let floating = self.presenter.floating_windows().filter(|(id, _)| *id != except).map(|(id, window)| (Some(id), window));
        let mut candidates: Vec<(Option<u64>, &Window)> = floating.collect();
        // Without a known order the floating windows lie above the main window, the newest on top.
        candidates.reverse();
        candidates.push((None, self.presenter.window()));
        let numbered = candidates.into_iter().map(|candidate| (candidate, crate::frame_hit::window_number(candidate.1))).collect();
        let candidates = crate::frame_hit::order_by_z(numbered, &crate::frame_hit::z_order());
        let (target, window) = candidates.into_iter().find(|(_, window)| {
            let (Ok(inner), size) = (window.inner_position(), window.inner_size()) else { return false };
            window.is_minimized() != Some(true) && (inner.x..inner.x + size.width as i32).contains(&cursor[0]) && (inner.y..inner.y + size.height as i32).contains(&cursor[1])
        })?;
        let area = self.state.ui.dock.area(target)?;
        let inner = window.inner_position().ok()?;
        let scale = area.pixels_per_point.max(0.01);
        let pointer = egui::pos2((cursor[0] - inner.x) as f32 / scale, (cursor[1] - inner.y) as f32 / scale);
        area.rect.contains(pointer).then_some(crate::dock::DragOver { window: target, pointer })
    }

    /// A floating window the OS moved was let go: over a guide, its tabs dock there and the
    /// window closes; elsewhere it stays where it was left.
    fn finish_window_drags(&mut self) {
        let ended: Vec<u64> = self.presenter.floating_windows().filter(|(_, window)| crate::frame_hit::take_move_end(window)).map(|(id, _)| id).collect();
        if ended.is_empty() {
            return;
        }
        for id in ended {
            let over = crate::frame_hit::cursor_position().and_then(|cursor| self.dock_area_under(cursor, id));
            if self.state.ui.dock.window_drag.is_some_and(|drag| drag.window == id) {
                self.state.ui.dock.window_drag = None;
            }
            let target = over.and_then(|over| Some((over.window, self.state.ui.dock.drop_target(over)?)));
            if let Some((into, target)) = target {
                if self.state.ui.dock.dock_window_into(id, into, target) {
                    self.close_gone_windows();
                    self.save_dock_layout();
                    if let Some(window) = self.any_window(into) {
                        window.focus_window();
                    }
                }
            }
        }
        self.presenter.request_redraw_all();
    }

    /// Opens a real window for each floating window of the layout without one, and closes those
    /// whose floating window left the layout. A window that cannot open docks its tabs back.
    fn sync_floating_windows(&mut self, event_loop: &ActiveEventLoop) {
        self.close_gone_windows();
        let wanted: Vec<u64> = self.state.ui.dock.windows.iter().map(|window| window.id).collect();
        let mut failed = false;
        for id in wanted {
            if self.presenter.floating_windows().any(|(other, _)| other == id) {
                continue;
            }
            let Some(layout) = self.state.ui.dock.window(id) else { continue };
            let attributes = undecorated(Window::default_attributes())
                .with_title("gpufx editor")
                .with_position(winit::dpi::PhysicalPosition::new(layout.position[0], layout.position[1]))
                .with_inner_size(winit::dpi::PhysicalSize::new(layout.size[0], layout.size[1]))
                .with_min_inner_size(winit::dpi::LogicalSize::new(FLOATING_MIN_SIZE[0], FLOATING_MIN_SIZE[1]));
            let opened = event_loop.create_window(attributes).map_err(|e| format!("creating the window failed: {e}")).and_then(|window| {
                let window = Arc::new(window);
                crate::dpi_window::install(&window);
                crate::frame_hit::install(&window);
                self.presenter.add_window(&self.gpu, id, window.clone())?;
                window.request_redraw();
                Ok(())
            });
            if let Err(message) = opened {
                self.state.ui.dock.dock_back(id);
                self.state.report_error(Message::FloatingWindowFailed(message));
                failed = true;
            }
        }
        if failed {
            self.save_dock_layout();
        }
        let language = self.state.language();
        let titles: Vec<(u64, String)> = self
            .state
            .ui
            .dock
            .windows
            .iter()
            .map(|window| {
                let tabs: Vec<String> = window.state.iter_all_tabs().map(|(_, tab)| language.t(ui::tab_title(*tab))).collect();
                (window.id, format!("{} - gpufx editor", tabs.join(", ")))
            })
            .collect();
        for (id, title) in titles {
            if self.floating_titles.get(&id) != Some(&title) {
                if let Some((_, window)) = self.presenter.floating_windows().find(|(other, _)| *other == id) {
                    window.set_title(&title);
                }
                self.floating_titles.insert(id, title);
            }
        }
    }

    /// Closes the real windows whose floating window left the layout.
    fn close_gone_windows(&mut self) {
        let gone: Vec<u64> = self.presenter.floating_windows().map(|(id, _)| id).filter(|id| self.state.ui.dock.window(*id).is_none()).collect();
        for id in gone {
            self.presenter.remove_window(id);
            self.floating_titles.remove(&id);
            if self.state.ui.dock.window_drag.is_some_and(|drag| drag.window == id) {
                self.state.ui.dock.window_drag = None;
            }
        }
    }

    /// The user closed floating window `id`, with its close button or through the OS: its panels
    /// close, the player goes back.
    fn close_floating(&mut self, id: u64) {
        self.state.ui.dock.close_window(id);
        self.close_gone_windows();
        self.save_dock_layout();
        self.presenter.request_redraw_all();
    }

    /// Floating window `id` moved or was resized.
    fn floating_geometry_changed(&mut self, id: u64) {
        let Some((_, window)) = self.presenter.floating_windows().find(|(other, _)| *other == id) else { return };
        if window.is_minimized() == Some(true) {
            return;
        }
        let position = window.outer_position().ok().map(|position| [position.x, position.y]);
        let size = window.inner_size();
        if let Some(layout) = self.state.ui.dock.window_mut(id) {
            if let Some(position) = position {
                layout.position = position;
            }
            if size.width > 0 && size.height > 0 {
                layout.size = [size.width, size.height];
            }
            self.dock_geometry_changed_at = Some(Instant::now());
        }
    }

    fn sync_title(&mut self) {
        let name = self.state.project_file().and_then(Path::file_name).map_or_else(|| self.state.language().t(Message::Untitled), |name| name.to_string_lossy().into_owned());
        let title = format!("{name}{} - gpufx editor", if self.state.is_dirty() { " *" } else { "" });
        if title != self.title {
            self.presenter.window().set_title(&title);
            self.title = title;
        }
    }

    /// Writes the recovery copy when due, and wakes the loop for the next one.
    fn tick_autosave(&mut self) {
        // Offers still open do not block: this window only ever writes entries named for itself.
        let blocked = self.state.is_holding() || !self.tasks.is_idle();
        if let Some(at) = self.autosave.tick(&self.state, blocked, Instant::now()) {
            self.next_repaint = Some(self.next_repaint.map_or(at, |next| next.min(at)));
        }
        if let Some(message) = self.autosave.take_failure() {
            self.state.report_error(Message::AutosaveFailed(message));
        }
    }

    /// Restores, discards or puts off autosave `index` of the recovery dialog.
    fn answer_recovery(&mut self, index: usize, choice: RecoveryChoice) {
        let Some(offer) = self.state.ui.recovery_offers.get(index).cloned() else { return };
        match choice {
            RecoveryChoice::Later => {}
            RecoveryChoice::Discard => {
                match self.autosave.discard(&offer.id) {
                    Ok(()) | Err(ClaimError::Off) => {}
                    // Another editor took it first: it is no longer this one's to offer.
                    Err(ClaimError::Taken(message)) => self.state.report_refused(Message::RecoveryTaken(message)),
                    // Still there but held open: kept on offer to try again.
                    Err(ClaimError::Locked(message)) => {
                        self.state.report_error(Message::RecoveryFailed(message));
                        return;
                    }
                }
            }
            RecoveryChoice::Restore => {
                if !self.restore(&offer) {
                    return;
                }
            }
        }
        self.state.ui.recovery_offers.remove(index);
    }

    /// Opens the autosave of `offer` as an unsaved project; false, with the reason shown, when not.
    fn restore(&mut self, offer: &RecoveryOffer) -> bool {
        if self.state.is_dirty() || !self.tasks.is_idle() || self.state.is_exporting() || self.state.is_holding() {
            self.state.report_refused(Message::RecoveryBusy);
            return false;
        }
        let Some(store) = self.autosave.store().cloned() else { return false };
        if let Some(file) = &offer.original {
            if held_elsewhere(file) {
                self.state.report_refused(Message::ProjectInUse(file.display().to_string()));
                return false;
            }
        }
        // Taken over on disk first, so no other editor restores or discards it meanwhile.
        let claimed = match self.autosave.claim(&offer.id) {
            Ok(claimed) => claimed,
            Err(ClaimError::Taken(message)) => {
                self.state.report_refused(Message::RecoveryTaken(message));
                // Dropped from the offers: another editor has it now.
                return true;
            }
            // Still there but held open: kept on offer to try again.
            Err(ClaimError::Locked(message)) => {
                self.state.report_error(Message::RecoveryFailed(message));
                return false;
            }
            Err(ClaimError::Off) => return false,
        };
        // The copy holds absolute sources; missing ones are refused as when opening a project.
        let loaded = store.project_text(&claimed).and_then(|text| {
            let file = offer.original.clone().unwrap_or_else(|| store.project_file(&claimed));
            parse_project(&text, &file, &project_paths(offer.original.as_deref(), crate::project_file::template_of(&text).as_deref(), &self.package_roots))
        });
        let project = match loaded {
            Ok(project) => project,
            Err(message) => {
                self.autosave.unclaim(&claimed, &offer.id);
                self.state.report_error(Message::RecoveryFailed(message));
                return false;
            }
        };
        // Locked as opening a project locks it; the check above may have raced another process.
        if let Some(file) = &offer.original {
            if !self.state.claim_project_lock(file) {
                self.autosave.unclaim(&claimed, &offer.id);
                self.state.report_refused(Message::ProjectInUse(file.display().to_string()));
                return false;
            }
        }
        self.state.restore_project(project, offer.original.clone());
        self.perform(Action::ProjectReplaced);
        self.autosave.adopt(&claimed, offer.original.as_deref(), &self.state, Instant::now());
        true
    }

    /// A project saved with its packs (a bundle beside it, see [`crate::project_bundle`]) keeps its
    /// packs and media there up to date on every later save to that file. The copying runs on a
    /// thread of its own ([`crate::project_bundle::BundleJob`]), with its progress in the top bar;
    /// the project is pointed at the copies and written once it is done ([`Self::poll_bundle_copy`]).
    fn save_project(&mut self, file: PathBuf, choice: SaveChoice) {
        if self.bundle_copy.is_some() {
            self.state.report_info(Message::BundleCopyRunning);
            return;
        }
        if self.held_by_another(&file) {
            self.state.report_refused(Message::ProjectInUse(file.display().to_string()));
            return;
        }
        let bundling = choice.bundles() || crate::package_manager::backup_folder(&file).is_dir();
        if !bundling {
            let _ = self.write_project(file, choice, Vec::new());
            return;
        }
        let paths = project_paths(Some(&file), self.state.project().template.as_deref(), &self.package_roots);
        let window = self.window.clone();
        match crate::project_bundle::BundleJob::start(self.state.project().clone(), paths, file.clone(), move || window.request_redraw()) {
            Ok(job) => {
                self.state.ui.bundle_progress = Some(job.progress());
                self.bundle_copy = Some(PendingBundle { job, file, choice, generation: self.state.project_generation() });
            }
            Err(message) => self.state.report_error(Message::SaveFailed(message)),
        }
    }

    /// Whether another editor holds `file`, which is not the file of the open project.
    fn held_by_another(&self, file: &Path) -> bool {
        !self.state.project_file().is_some_and(|current| d3d12_backend::same_file(current, file)) && held_elsewhere(file)
    }

    /// Shows how far the copying of a save with its bundle got, and once it is done points the
    /// project at the copies and writes it. Edits made meanwhile are written too. Nothing is
    /// written when the copy was cancelled or another project was opened meanwhile.
    fn poll_template_save(&mut self) {
        let Some(job) = &self.template_save else { return };
        let Some(outcome) = job.poll() else { return };
        self.template_save = None;
        self.state.ui.template_save.saving = false;
        match outcome {
            Ok(outcome) => {
                self.state.ui.template_save.open = false;
                let path = outcome.out.display().to_string();
                match outcome.cpu_preview {
                    Some(reason) => self.state.report_warning(Message::TemplateSavedCpuPreview(format!("{path}: {reason}"))),
                    None => self.state.report_info(Message::TemplateSaved(path)),
                }
                self.packs_changed();
            }
            Err(reason) => {
                self.state.ui.template_save.problem = Some(Message::TemplateSaveFailed(reason.clone()));
                self.state.report_error(Message::TemplateSaveFailed(reason));
            }
        }
    }

    /// Follows an agent's `template_save`: the Save dialog that ended without a pick (it failed)
    /// and the save that finished both answer the agent.
    fn poll_agent_template(&mut self) {
        let Some(pending) = &self.agent_template else { return };
        let outcome = match &pending.stage {
            AgentTemplateStage::Asking(_) if !self.tasks.has_modal() => Err(AgentError::new("dialog_failed", "the Save dialog closed without an answer")),
            AgentTemplateStage::Asking(_) => return,
            AgentTemplateStage::Saving(job) => match job.poll() {
                None => return,
                Some(outcome) => outcome.map_err(|message| AgentError::new("save_failed", message)),
            },
        };
        let pending = self.agent_template.take().expect("checked above");
        match &outcome {
            Ok(outcome) => {
                let path = outcome.out.display().to_string();
                match &outcome.cpu_preview {
                    Some(reason) => self.state.report_warning(Message::TemplateSavedCpuPreview(format!("{path}: {reason}"))),
                    None => self.state.report_info(Message::TemplateSaved(path)),
                }
                if outcome.installed.is_some() {
                    self.packs_changed();
                }
            }
            Err(error) => self.state.report_error(Message::TemplateSaveFailed(error.message.clone())),
        }
        let _ = pending.reply.send(outcome);
    }

    /// The user answered the Save dialog of an agent's `template_save`.
    fn agent_template_picked(&mut self, path: Option<PathBuf>) {
        let Some(pending) = self.agent_template.take() else { return };
        let AgentTemplateStage::Asking(mut request) = pending.stage else {
            self.agent_template = Some(pending);
            return;
        };
        let Some(path) = path else {
            let _ = pending.reply.send(Err(AgentError::new("cancelled", "the user closed the Save dialog without picking a file")));
            return;
        };
        // The Save dialog itself asks before it replaces a file.
        request.out = crate::template_save::with_template_extension(path);
        let window = self.window.clone();
        match crate::template_save::SaveJob::start(*request, move || window.request_redraw()) {
            Ok(job) => self.agent_template = Some(AgentTemplate { stage: AgentTemplateStage::Saving(job), reply: pending.reply }),
            Err(message) => {
                let _ = pending.reply.send(Err(AgentError::new("save_failed", message)));
            }
        }
    }

    /// Saves the open project as the template the Save as template dialog describes, to `out`
    /// (made to end with `.zip.gpufxpack`), on a thread; see [`Self::poll_template_save`].
    fn start_template_save(&mut self, out: PathBuf) {
        if self.template_save.is_some() {
            return;
        }
        let Some(user_root) = user_package_root() else { return self.state.report_error(Message::NoUserPackageFolder) };
        let out = crate::template_save::with_template_extension(out);
        let project = self.state.project().clone();
        let dialog = &self.state.ui.template_save;
        let request = crate::template_save::SaveRequest {
            paths: Arc::new(project_paths(self.state.project_file(), project.template.as_deref(), &self.package_roots)),
            project: project.clone(),
            info: crate::template_save::TemplateInfo { name: dialog.name.trim().to_owned(), description: dialog.description.clone(), tags: crate::template_save::parse_tags(&dialog.tags) },
            choices: dialog.choices.clone(),
            out,
            work: std::env::temp_dir().join("gpufx-template-save"),
            user_root: Some(user_root),
            preview: true,
        };
        let window = self.window.clone();
        match crate::template_save::SaveJob::start(request, move || window.request_redraw()) {
            Ok(job) => {
                self.template_save = Some(job);
                self.state.ui.template_save.saving = true;
                self.state.ui.template_save.problem = None;
            }
            Err(reason) => self.state.report_error(Message::TemplateSaveFailed(reason)),
        }
    }

    fn poll_bundle_copy(&mut self) {
        let Some(pending) = &self.bundle_copy else { return };
        let Some(outcome) = pending.job.poll() else {
            self.state.ui.bundle_progress = Some(pending.job.progress());
            return;
        };
        let Some(pending) = self.bundle_copy.take() else { return };
        self.state.ui.bundle_progress = None;
        let Some(outcome) = outcome else {
            self.state.report_info(Message::BundleCopyCancelled);
            return;
        };
        if pending.generation != self.state.project_generation() {
            self.state.report_info(Message::BundleCopyDropped);
            return;
        }
        // Another editor may have opened the file while it was copied for.
        if self.held_by_another(&pending.file) {
            self.state.report_refused(Message::ProjectInUse(pending.file.display().to_string()));
            return;
        }
        let report = outcome.report;
        self.state.relocate_files(&report.relocated);
        let mut problems = report.failed;
        if !report.missing.is_empty() {
            problems.push(format!("missing: {}", report.missing.join(", ")));
        }
        if let Err(message) = outcome.packs {
            problems.push(message);
        }
        // Files added while the copy ran are not in the bundle: written, but said so and kept unsaved.
        let outside = crate::project_bundle::files_outside_bundle(self.state.project(), &pending.file);
        if self.write_project(pending.file, pending.choice, problems) && !outside.is_empty() {
            self.state.report_error(Message::BundleFailed(format!("added while copying, not in the bundle yet (save again): {}", outside.join(", "))));
            self.state.mark_unsaved();
        }
    }

    /// Writes the project to `file`, then the packed copy when `choice` asks for it. `problems` are
    /// those of the bundle copy before it.
    fn write_project(&mut self, file: PathBuf, choice: SaveChoice, problems: Vec<String>) -> bool {
        let (pack_versions, pack_problems) = match crate::package_manager::used_pack_versions(self.state.project(), &self.paths) {
            Ok(found) => found,
            Err(message) => {
                self.state.report_error(Message::SaveFailed(format!("the pack versions to record: {message}")));
                return false;
            }
        };
        match crate::project_file::save_project_file_with_versions(self.state.project(), &file, pack_versions.clone()) {
            Ok(()) => {
                // Held too, so an autosave or a later plain save keeps what this save recorded.
                self.state.record_pack_versions(pack_versions);
                if !problems.is_empty() {
                    self.state.report_error(Message::BundleFailed(problems.join("; ")));
                }
                // The save went through without the version of a pack that cannot be read.
                if !pack_problems.is_empty() {
                    self.state.report_warning(Message::PackVersionsUnreadable(pack_problems.join(", ")));
                }
                // Packed after the bundle, so the archive holds what the project now points at.
                if choice.zip {
                    if let Err(message) = crate::project_zip::write_packed(&file) {
                        self.state.report_error(Message::ZipFailed(message));
                    }
                }
                self.state.mark_saved(file);
                self.record_recent();
                self.refresh_thumbnail(true);
                true
            }
            Err(message) => {
                self.state.report_error(Message::SaveFailed(message));
                false
            }
        }
    }

    /// Runs `work` on its own thread and wakes the loop when its result is in. The threads are
    /// never joined, so a dialog still up or a file still being read cannot hold up the exit. A
    /// panic in `work` is delivered as a failure of `task`, so its slot does not stay taken.
    fn spawn_task(&mut self, name: &'static str, task: TaskId, work: impl FnOnce() -> Arrival + Send + 'static) {
        let sender = self.arrival_sender.clone();
        let window = self.window.clone();
        let spawned = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            let _ = sender.send(run_guarded(name, task, work));
            window.request_redraw();
        });
        if let Err(e) = spawned {
            self.tasks.start_failed(&mut self.state, format!("starting the {name} thread failed: {e}"));
        }
    }

    fn show_file_dialog(&mut self, dialog: FileDialog) {
        let parent = self.window.clone();
        let base = || rfd::FileDialog::new().set_parent(parent.as_ref());
        let language = self.state.language();
        let picker = match dialog {
            FileDialog::PickClip { .. } | FileDialog::ImportMedia { audio_only: false } => base().add_filter(language.t(Message::FilterMedia), &MEDIA_EXTENSIONS).add_filter(language.t(Message::FilterAllFiles), &["*"]),
            FileDialog::ImportMedia { audio_only: true } => base().add_filter(language.t(Message::FilterAudio), &AUDIO_EXTENSIONS).add_filter(language.t(Message::FilterAllFiles), &["*"]),
            FileDialog::ImportPackage => base().add_filter(language.t(Message::FilterPackage), &["gpufxpack", "zip"]),
            FileDialog::ImportPackageFolder => base(),
            FileDialog::ImportMatteModel { .. } => base().add_filter(language.t(Message::FilterMatteModel), &["zip"]),
            FileDialog::ImportTrackingModel => base().add_filter(language.t(Message::FilterTrackingModel), &["zip"]),
            FileDialog::SaveTemplate { agent: true, .. } => {
                let name = match self.agent_template.as_ref().map(|pending| &pending.stage) {
                    Some(AgentTemplateStage::Asking(request)) => request.info.name.clone(),
                    _ => String::new(),
                };
                base().set_title(language.t(Message::TemplateSaveAgentTitle)).add_filter(language.t(Message::FilterPackage), &["gpufxpack"]).set_file_name(format!("{}{}", crate::template_save::template_id(&name), crate::template_save::TEMPLATE_EXTENSION))
            }
            FileDialog::SaveTemplate { agent: false, .. } => base().add_filter(language.t(Message::FilterPackage), &["gpufxpack"]).set_file_name(format!("{}{}", crate::template_save::template_id(&self.state.ui.template_save.name), crate::template_save::TEMPLATE_EXTENSION)),
            FileDialog::PickFont { .. } => base().add_filter(language.t(Message::FilterFont), &["ttf", "otf", "ttc"]),
            FileDialog::PickTexture { .. } => base().add_filter(language.t(Message::FilterPicture), &["png", "jpg", "jpeg"]),
            FileDialog::OpenProject | FileDialog::LocateRecent { .. } => base().add_filter(language.t(Message::FilterProject), &[crate::project_zip::FILTER_EXTENSION, "json", "zip"]),
            FileDialog::SaveProject(_) => return self.show_save_dialog(),
            FileDialog::Export => base().add_filter("MP4", &["mp4"]).set_file_name("export.mp4"),
            FileDialog::ImportSubtitles => base().add_filter(language.t(Message::FilterSubtitles), &["srt"]).add_filter(language.t(Message::FilterAllFiles), &["*"]),
            FileDialog::ExportSubtitles { .. } => base().add_filter(language.t(Message::FilterSubtitles), &["srt"]).set_file_name("subtitles.srt"),
        };
        self.spawn_task("file-dialog", TaskId::Modal, move || {
            let path = match dialog {
                FileDialog::PickClip { .. } | FileDialog::PickFont { .. } | FileDialog::PickTexture { .. } | FileDialog::ImportMedia { .. } | FileDialog::ImportPackage | FileDialog::ImportMatteModel { .. } | FileDialog::ImportTrackingModel | FileDialog::OpenProject | FileDialog::LocateRecent { .. } | FileDialog::ImportSubtitles => picker.pick_file(),
                FileDialog::ImportPackageFolder => picker.pick_folder(),
                FileDialog::SaveProject(_) | FileDialog::Export | FileDialog::ExportSubtitles { .. } | FileDialog::SaveTemplate { .. } => picker.save_file(),
            };
            Arrival::FilePicked { dialog, path }
        });
    }

    /// The Save dialog of the project, with its check buttons (see [`crate::save_dialog`]). The
    /// bundle starts ticked when the open project already has one.
    fn show_save_dialog(&mut self) {
        use crate::project_zip::{project_stem, with_project_extension, PROJECT_EXTENSION};
        let language = self.state.language();
        let current = self.state.project_file();
        let initial = SaveChoice { bundle: current.is_some_and(|file| crate::package_manager::backup_folder(file).is_dir()), zip: false };
        let stem = current.map_or_else(|| "project".to_owned(), project_stem);
        let spec = crate::save_dialog::SaveDialogSpec {
            parent: parent_hwnd(&self.window),
            filter_name: language.t(Message::FilterProject),
            filter_extension: PROJECT_EXTENSION.trim_start_matches('.').to_owned(),
            default_name: format!("{stem}{PROJECT_EXTENSION}"),
            bundle_label: language.t(Message::SaveOptionBundle),
            zip_label: language.t(Message::SaveOptionZip),
            initial,
        };
        self.spawn_task("file-dialog", TaskId::Modal, move || match crate::save_dialog::show(&spec) {
            Ok(Some((path, choice))) => Arrival::FilePicked { dialog: FileDialog::SaveProject(choice), path: Some(with_project_extension(path)) },
            Ok(None) => Arrival::FilePicked { dialog: FileDialog::SaveProject(initial), path: None },
            Err(message) => Arrival::TaskFailed { task: TaskId::Modal, message },
        });
    }

    fn show_prompt(&mut self, prompt: Prompt) {
        let dialog = rfd::MessageDialog::new()
            .set_parent(self.window.as_ref())
            .set_title("gpufx editor")
            .set_description(self.state.language().t(prompt.question(self.tasks.package_to_overwrite())))
            .set_buttons(rfd::MessageButtons::YesNo);
        self.spawn_task("prompt", TaskId::Modal, move || Arrival::PromptAnswered { prompt, accepted: dialog.show() == rfd::MessageDialogResult::Yes });
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::Nothing => {}
            Action::ShowFileDialog(dialog) => self.show_file_dialog(dialog),
            Action::ShowPrompt(prompt) => self.show_prompt(prompt),
            Action::ProbeClip { load, track, path } => self.spawn_task("clip-probe", TaskId::Load(load), move || {
                let result = probe_media(&path);
                Arrival::ClipProbed { load, track, path, result }
            }),
            Action::ProbeDrop { load, path } => self.spawn_task("drop-probe", TaskId::Load(load), move || {
                let result = probe_media(&path);
                Arrival::DropProbed { load, path, result }
            }),
            Action::ProbeMedia { load, path } => self.spawn_task("media-probe", TaskId::Load(load), move || {
                let result = probe_media(&path);
                Arrival::MediaProbed { load, path, result }
            }),
            Action::ReadProject { load, file } => {
                let roots = self.package_roots.clone();
                let own = self.state.project_file().is_some_and(|current| d3d12_backend::same_file(current, &file));
                let in_use = self.state.language().t(Message::ProjectInUse(file.display().to_string()));
                self.spawn_task("project-read", TaskId::Load(load), move || {
                    let result = if !own && held_elsewhere(&file) { Err(in_use) } else { read_project_or_packed(&file, &roots) };
                    let (file, result) = match result {
                        Ok((file, project)) => (file, Ok(project)),
                        Err(message) => (file, Err(message)),
                    };
                    Arrival::ProjectRead { load, file, result }
                });
            }
            Action::ImportPackage { load, path, overwrite } => {
                // A sound being played holds its file open, and a pack in use cannot be replaced.
                if overwrite {
                    self.audio_preview.stop();
                    self.playback = None;
                    self.state.reopen_playback();
                }
                self.spawn_task("package-import", TaskId::Load(load), move || {
                    let result = user_package_root().ok_or(ImportProblem::NoUserFolder).and_then(|root| install_package(&path, &root, overwrite));
                    Arrival::PackageImported { load, path, result }
                });
            }
            Action::ProbeLibraryItem { load, item, target } => {
                let paths = self.paths.clone();
                self.spawn_task("library-probe", TaskId::Load(load), move || {
                    let result = match paths.asset_problem(&item.source) {
                        Some(problem) => Err(problem.to_string()),
                        None => probe_media(&paths.source_path(&item.source)),
                    };
                    Arrival::LibraryItemProbed { load, item, target, result }
                });
            }
            Action::InstallMatteModel { load, model, path } => {
                self.spawn_task("matte-model-install", TaskId::Load(load), move || {
                    let result = crate::matting_models::install(model, path.as_deref());
                    Arrival::MatteModelInstalled { load, result }
                });
            }
            Action::InstallTrackingModel { load, path } => {
                self.spawn_task("tracking-model-install", TaskId::Load(load), move || {
                    let result = crate::tracking_models::install_dir().ok_or_else(|| "LOCALAPPDATA is not set".to_owned()).and_then(|folder| crate::tracking_models::import_zip(&path, &folder));
                    Arrival::TrackingModelInstalled { load, result }
                });
            }
            Action::MatteModelInstalled => {
                // The compositors remember a missing model: new paths make new ones.
                self.build_paths();
                self.state.visuals.get_mut().set_paths(self.paths.clone());
                self.tracker = RequestTracker::default();
                self.shown = None;
            }
            Action::PackageInstalled { package } => {
                self.package_installed(&package);
                self.refresh_pack_list_if_open();
            }
            Action::AudioPackInstalled => {
                self.audio_pack_installed();
                self.refresh_pack_list_if_open();
            }
            Action::StickerPackInstalled => {
                self.sticker_pack_installed();
                self.refresh_pack_list_if_open();
            }
            Action::FontPackInstalled => {
                self.font_pack_installed();
                self.refresh_pack_list_if_open();
            }
            Action::TemplateInstalled => self.packs_changed(),
            Action::ClipAnimationPackInstalled => {
                self.clip_animation_library = Some(spawn_clip_animation_scan(self.library_roots(), self.window.clone()));
                self.refresh_pack_list_if_open();
            }
            Action::TextStylePackInstalled => {
                self.text_style_library = Some(spawn_text_style_scan(self.library_roots(), self.window.clone()));
                self.refresh_pack_list_if_open();
            }
            Action::AudioFilterPackInstalled => {
                self.state.audio_filter_library = crate::audio_filter_library::load_audio_filters(&self.library_roots());
                self.refresh_pack_list_if_open();
            }
            Action::SaveTo(path, choice) => self.save_project(path, choice),
            Action::StartExport(path) => self.start_export(path, None, true),
            Action::SaveTemplate(path) => self.start_template_save(path),
            Action::AgentTemplatePicked(path) => self.agent_template_picked(path),
            Action::ProjectReplaced => {
                self.playback = None;
                self.audio_preview.stop();
                self.state.ui.launcher = None;
                // The first project opened decides: the file given on the command line closes the
                // app with it; if that file failed, the user went on from the launcher.
                if let Some(file) = self.startup_file.take() {
                    self.close_exits = self.state.project_file().is_some_and(|open| same_file(open, &file));
                }
                self.record_recent();
            }
            Action::RelocateRecent { index, path } => self.relocate_recent(index, path),
            Action::ProjectClosed if self.close_exits => self.perform(Action::Exit),
            Action::ProjectClosed => {
                self.playback = None;
                self.audio_preview.stop();
                self.reload_recent();
                self.state.ui.launcher = Some(LauncherUi::default());
            }
            Action::Exit => {
                // A save with its bundle still copying was agreed to stop (see `Tasks::close_requested`).
                if let Some(pending) = self.bundle_copy.take() {
                    pending.job.cancel();
                }
                self.exit_accepted = true;
                self.autosave.finish_clean();
            }
        }
    }

    /// Handles the model downloads that ended: an installed model is used at once, a failure stays
    /// shown in the inspector with a retry.
    fn matte_downloads_finished(&mut self) {
        for (_, outcome) in crate::matting_models::downloads().take_finished() {
            match outcome {
                crate::matting_models::DownloadOutcome::Installed(_) => {
                    self.state.report_info(Message::MatteImported);
                    self.perform(Action::MatteModelInstalled);
                }
                crate::matting_models::DownloadOutcome::Failed(problem) => self.state.report_error(Message::MatteImportFailed(problem)),
                crate::matting_models::DownloadOutcome::Cancelled => {}
            }
            self.window.request_redraw();
        }
    }

    /// Handles a download of the robust tracker's model that ended.
    fn tracking_downloads_finished(&mut self) {
        for (model, outcome) in crate::tracking_models::downloads().take_finished() {
            match outcome {
                crate::model_download::DownloadOutcome::Installed(_) => self.state.report_info(match model {
                    crate::tracking_models::TrackingModel::NanoTrack => Message::TrackModelInstalled,
                    crate::tracking_models::TrackingModel::FaceDetector => Message::FaceModelInstalled,
                }),
                crate::model_download::DownloadOutcome::Failed(problem) => self.state.report_error(Message::MatteImportFailed(problem)),
                crate::model_download::DownloadOutcome::Cancelled => {}
            }
            self.window.request_redraw();
        }
    }

    /// Builds the paths of the open project again: the originals for everyone, and the preview's
    /// copy with the proxies ready now.
    fn build_paths(&mut self) {
        (self.paths, self.preview_paths) = session_paths(project_paths(self.paths_file.as_deref(), self.paths_template.as_deref(), &self.package_roots), self.proxies.proxies());
    }

    /// The roots the libraries read: the packs the open project brings (its bundle, its template)
    /// first, then the installed ones.
    fn library_roots(&self) -> Vec<PathBuf> {
        self.paths.package_roots().to_vec()
    }

    /// Asks for the proxies of the project's videos, shows where they stand, and once the set of
    /// ready proxies changes, gives the preview new paths: new paths make its worker drop the
    /// decoders that read the old files. Playback is audio only, so it keeps reading the originals; the picture of a running playback comes from the preview worker and switches at once.
    fn sync_proxies(&mut self) {
        let now = Instant::now();
        if now >= self.next_proxy_recheck {
            self.next_proxy_recheck = now + crate::proxy::RECHECK_INTERVAL;
            self.proxies.recheck();
        }
        // Per frame this costs two lookups; the clips are walked only when the project changed and
        // the badges rebuilt only when a status did.
        let key = (self.state.revision(), Arc::as_ptr(&self.paths) as usize);
        if self.proxy_sources.0 != Some(key) {
            self.proxy_sources = (Some(key), proxy_sources(self.state.project(), &self.paths));
            self.proxies.request(self.proxy_sources.1.iter().map(|(_, path)| path.as_path()));
            self.proxy_statuses = None;
        }
        let statuses = self.proxies.status_revision();
        if self.proxy_statuses != Some(statuses) {
            self.proxy_statuses = Some(statuses);
            let wanted = &self.proxy_sources.1;
            let (found, pending, retryable) = self.proxies.snapshot(wanted.iter().map(|(_, path)| path.as_path()));
            self.state.ui.proxy_badges = wanted.iter().zip(found).filter_map(|((source, _), status)| status.map(|status| (source.clone(), status))).collect();
            self.state.ui.proxy_pending = pending;
            self.state.ui.proxy_retryable = retryable;
        }
        let revision = self.proxies.revision();
        if revision != self.proxy_revision {
            self.proxy_revision = revision;
            self.preview_paths = preview_paths(&self.paths, self.proxies.proxies());
            self.tracker = RequestTracker::default();
            self.shown = None;
        }
    }

    /// Reads the package list again and lets go of everything built from the old files. New paths
    /// make the preview worker drop its compositor, whose graphs are cached by package name.
    fn package_installed(&mut self, package: &str) {
        self.catalog = Some(spawn_catalog_scan(self.library_roots(), self.window.clone()));
        // The effects of clip animation items are found among the gpufx packages.
        self.clip_animation_library = Some(spawn_clip_animation_scan(self.library_roots(), self.window.clone()));
        self.state.previews.get_mut().forget(package);
        self.build_paths();
        self.state.visuals.get_mut().set_paths(self.paths.clone());
        self.tracker = RequestTracker::default();
        self.shown = None;
    }

    /// Reads the installed packs again and drops what still points at files of the old one.
    fn audio_pack_installed(&mut self) {
        self.audio_library = Some(spawn_audio_scan(self.library_roots(), self.window.clone()));
        self.build_paths();
        self.state.visuals.get_mut().set_paths(self.paths.clone());
        self.tracker = RequestTracker::default();
        self.shown = None;
    }

    /// Reads the installed font packs again, and draws again the texts that waited for one.
    fn font_pack_installed(&mut self) {
        self.font_library = Some(spawn_font_scan(self.library_roots(), self.window.clone()));
        self.build_paths();
        self.tracker = RequestTracker::default();
        self.shown = None;
    }

    /// Reads the installed sticker packs again, for the new pack and any replaced files.
    fn sticker_pack_installed(&mut self) {
        self.sticker_library = Some(spawn_sticker_scan(self.library_roots(), self.window.clone()));
        self.build_paths();
        self.state.visuals.get_mut().set_paths(self.paths.clone());
        self.tracker = RequestTracker::default();
        self.shown = None;
    }

    /// Reads the installed packs for the package manager away from the UI thread: a shader package
    /// is opened to read its manifest.
    fn refresh_pack_list(&mut self) {
        self.state.ui.packages.reading = true;
        let (sender, receiver) = channel();
        let (size_sender, size_receiver) = channel();
        let (roots, window) = (self.package_roots.clone(), self.window.clone());
        // The list shows first; the sizes, which walk every file of hundreds of packs, follow.
        let reader = std::thread::Builder::new().name("pack-list".to_owned()).spawn(move || {
            let packs = crate::package_manager::list_installed(&roots, user_package_root().as_deref());
            let paths: Vec<PathBuf> = packs.iter().map(|pack| pack.path.clone()).collect();
            if sender.send(packs).is_err() {
                return;
            }
            window.request_redraw();
            let sizes = crate::package_manager::pack_sizes(&paths);
            let _ = size_sender.send(paths.into_iter().zip(sizes).collect());
            window.request_redraw();
        });
        match reader {
            Ok(_) => {
                self.pack_list = Some(receiver);
                self.pack_sizes = Some(size_receiver);
            }
            Err(e) => {
                self.state.ui.packages.reading = false;
                eprintln!("gpufx-editor: the pack list could not start: {e}");
            }
        }
    }

    fn refresh_pack_list_if_open(&mut self) {
        if self.state.ui.packages.open {
            self.refresh_pack_list();
        }
    }

    fn collect_pack_list(&mut self) {
        if let Some(Ok(packs)) = self.pack_list.as_ref().map(Receiver::try_recv) {
            let packages = &mut self.state.ui.packages;
            packages.packs = packs;
            packages.reading = false;
            self.pack_list = None;
        }
        if self.pack_list.is_none() {
            if let Some(Ok(sizes)) = self.pack_sizes.as_ref().map(Receiver::try_recv) {
                let sizes: std::collections::HashMap<PathBuf, u64> = sizes.into_iter().collect();
                for pack in &mut self.state.ui.packages.packs {
                    pack.bytes = sizes.get(&pack.path).copied().or(pack.bytes);
                }
                self.pack_sizes = None;
            }
        }
    }

    /// The pack `index` of the list the package manager shows, while no new list is being read.
    fn listed_pack(&self, index: usize) -> Option<InstalledPack> {
        (!self.state.ui.packages.reading).then(|| self.state.ui.packages.packs.get(index).cloned()).flatten()
    }

    /// Reads every library again after packs were turned on or off, removed or restored, and lets
    /// go of what was built from the old files, then reads the pack list again.
    fn packs_changed(&mut self) {
        self.build_paths();
        let roots = self.library_roots();
        self.catalog = Some(spawn_catalog_scan(roots.clone(), self.window.clone()));
        self.audio_library = Some(spawn_audio_scan(roots.clone(), self.window.clone()));
        self.sticker_library = Some(spawn_sticker_scan(roots.clone(), self.window.clone()));
        self.font_library = Some(spawn_font_scan(roots.clone(), self.window.clone()));
        self.clip_animation_library = Some(spawn_clip_animation_scan(roots.clone(), self.window.clone()));
        self.text_style_library = Some(spawn_text_style_scan(roots.clone(), self.window.clone()));
        self.state.audio_filter_library = crate::audio_filter_library::load_audio_filters(&roots);
        // The font paths read the packs turned off when they were made.
        self.state.font_paths = ProjectPaths::roots_only(Path::new(crate::editor::FONT_PATHS_FILE), roots);
        self.build_paths();
        self.state.visuals.get_mut().set_paths(self.paths.clone());
        self.tracker = RequestTracker::default();
        self.shown = None;
        self.refresh_pack_list();
    }

    /// Pack `index` of the list, or with `collection` the packs listed under its collection's header
    /// (matching the filter, not shadowed), the ones the header counts.
    fn listed_packs(&self, index: usize, collection: bool) -> Vec<InstalledPack> {
        let Some(pack) = self.listed_pack(index) else { return Vec::new() };
        if !collection {
            return vec![pack];
        }
        crate::ui::package_manager::collection_members(&self.state.ui.packages, index).into_iter().cloned().collect()
    }

    fn set_pack_enabled(&mut self, packs: &[InstalledPack], enabled: bool) {
        if packs.is_empty() {
            return;
        }
        let Some(user_root) = user_package_root() else { return self.state.report_error(Message::NoUserPackageFolder) };
        let keys: Vec<&str> = packs.iter().map(|pack| pack.key.as_str()).collect();
        match crate::package_manager::set_enabled_many(&user_root, &keys, enabled) {
            Ok(()) => self.packs_changed(),
            Err(message) => self.state.report_error(Message::PackToggleFailed(message)),
        }
    }

    /// Finds where the open project uses the pack, for the package manager to show before it goes.
    fn ask_pack_removal(&mut self, packs: Vec<InstalledPack>) {
        if packs.is_empty() {
            return;
        }
        let mut uses: Vec<_> = packs.iter().flat_map(|pack| crate::package_manager::uses_of(self.state.project(), &self.paths, &pack.key)).collect();
        uses.sort();
        uses.dedup();
        self.state.ui.packages.confirm_remove = Some((packs.into_iter().map(|pack| (pack.key, pack.path)).collect(), uses));
    }

    /// Removes the packs of `targets` (keys and paths), then reads every library once.
    fn remove_packs(&mut self, targets: &[(String, PathBuf)]) {
        let packages = &self.state.ui.packages;
        let packs: Vec<InstalledPack> = if packages.reading { Vec::new() } else { targets.iter().filter_map(|(key, path)| crate::package_manager::find_pack(&packages.packs, key, path).cloned()).collect() };
        if packs.is_empty() {
            return;
        }
        let Some(user_root) = user_package_root() else { return self.state.report_error(Message::NoUserPackageFolder) };
        // A sound being played, or a running playback, holds files of the pack open.
        self.audio_preview.stop();
        self.playback = None;
        self.state.reopen_playback();
        let mut removed = Vec::new();
        for pack in &packs {
            match crate::package_manager::uninstall(&self.package_roots, &user_root, pack) {
                Ok(()) => {
                    if crate::package_manager::is_shader_key(&pack.key) {
                        self.state.previews.get_mut().forget(&format!("packages/{}", pack.key));
                    }
                    removed.push(pack);
                }
                Err(message) => self.state.report_error(Message::PackRemoveFailed(message)),
            }
        }
        match removed.as_slice() {
            [] => return,
            [pack] => self.state.report_info(Message::PackRemoved(pack.name.clone())),
            [pack, ..] => self.state.report_info(Message::PackRemoved(format!("{} ({})", pack.collection.name, removed.len()))),
        }
        self.packs_changed();
    }

    fn open_pack_folder(&mut self, index: usize) {
        let Some(pack) = self.listed_pack(index) else { return };
        // A zipped shader package is shown selected in its folder.
        let mut explorer = std::process::Command::new("explorer");
        if pack.path.is_dir() {
            explorer.arg(&pack.path);
        } else {
            explorer.arg(format!("/select,{}", pack.path.display()));
        }
        if let Err(e) = explorer.spawn() {
            self.state.report_error(Message::PackOpenFolderFailed(e.to_string()));
        }
    }

    /// Offers the packs the project just opened needs that the copy beside it can install.
    fn offer_pack_restore(&mut self) {
        let offer = match self.paths_file.as_deref().map(|file| crate::package_manager::packs_to_restore(self.state.project(), &self.paths, file)) {
            Some(Ok(keys)) => keys,
            Some(Err(message)) => {
                self.state.report_error(Message::PackRestoreFailed(message));
                Vec::new()
            }
            None => Vec::new(),
        };
        if !offer.is_empty() {
            self.state.ui.packages.open = true;
            self.refresh_pack_list();
        }
        self.state.ui.packages.restore_offer = offer;
        self.warn_pack_versions();
    }

    /// Warns when packs the project just opened recorded at its last save are installed in another
    /// version now. The project still opens: only how it looks may differ.
    fn warn_pack_versions(&mut self) {
        let Some(file) = self.paths_file.as_deref() else { return };
        let report = crate::project_file::pack_version_changes_of(file, self.paths.package_roots());
        if !report.unreadable.is_empty() {
            self.state.report_warning(Message::PackVersionsUnreadable(report.unreadable.join(", ")));
        }
        let changes = report.changes;
        if !changes.is_empty() {
            let none = self.state.language().t(Message::PackNoVersion);
            let detail = changes.iter().map(|change| format!("{} ({} → {})", change.key, change.saved, if change.installed.is_empty() { none.as_str() } else { change.installed.as_str() })).collect::<Vec<_>>().join(", ");
            self.state.report_warning(Message::PackVersionsChanged(detail));
        }
    }

    fn restore_packs(&mut self) {
        let keys = std::mem::take(&mut self.state.ui.packages.restore_offer);
        let (Some(file), Some(user_root)) = (self.paths_file.clone(), user_package_root()) else { return self.state.report_error(Message::NoUserPackageFolder) };
        match crate::package_manager::restore_packs(&file, &keys, &user_root) {
            Ok(count) => {
                self.state.report_info(Message::PackRestored(count));
                self.packs_changed();
            }
            Err(message) => self.state.report_error(Message::PackRestoreFailed(message)),
        }
    }

    /// Takes the results of finished dialogs and loads, and applies a load that had to wait.
    fn collect_arrivals(&mut self) {
        while let Ok(arrival) = self.arrivals.try_recv() {
            let action = self.tasks.on_arrival(&mut self.state, arrival);
            self.perform(action);
        }
        let action = self.tasks.poll(&mut self.state);
        self.perform(action);
    }

    fn begin_task(&mut self, request: Request) {
        let action = self.tasks.begin(&mut self.state, request);
        self.perform(action);
    }

    fn close_requested(&mut self) {
        // The window's X on a project opened from the launcher closes the project, back to the
        // launcher; on the launcher, or on a project the app was started with, it closes the app.
        let action = if self.state.ui.launcher.is_none() && !self.close_exits {
            self.tasks.close_project(&mut self.state)
        } else {
            self.tasks.close_requested(&mut self.state)
        };
        self.perform(action);
    }

    fn set_language(&mut self, language: Language) {
        self.state.set_language(language);
        if let Err(message) = crate::settings::save_language(language) {
            self.state.report_error(Message::LanguageSaveFailed(message));
        }
    }

    fn set_theme(&mut self, choice: crate::ui::theme::ThemeChoice) {
        self.state.ui.theme = choice;
        if let Err(message) = crate::settings::save_theme(choice) {
            self.state.report_error(Message::ThemeSaveFailed(message));
        }
    }

    /// Does what the buttons of the title bar the windows lack did: see `ui::window_frame`. Moving
    /// and resizing are Windows' own (`crate::frame_hit`).
    fn window_command(&mut self, id: Option<u64>, command: ui::WindowCommand) {
        if command == ui::WindowCommand::Close {
            match id {
                // As the close button of the title bar did: the unsaved changes are asked about.
                None => {
                    self.close_requested();
                    self.presenter.window().request_redraw();
                }
                Some(id) => self.close_floating(id),
            }
            return;
        }
        let window = match id {
            None => self.presenter.window(),
            Some(id) => match self.presenter.floating_windows().find(|(other, _)| *other == id) {
                Some((_, window)) => window,
                None => return,
            },
        };
        match command {
            ui::WindowCommand::Minimize => window.set_minimized(true),
            ui::WindowCommand::ToggleMaximize => window.set_maximized(!window.is_maximized()),
            ui::WindowCommand::Close => {}
        }
    }

    /// Runs outside the frame, so what it starts cannot disturb the UI pass.
    fn handle(&mut self, request: UiRequest) {
        if self.state.is_exporting() && !matches!(request, UiRequest::CancelExport | UiRequest::ToggleFullscreen | UiRequest::SaveDockLayout | UiRequest::SaveTrackHeight | UiRequest::OpenMcpSettings | UiRequest::ApplyMcpSettings | UiRequest::Window { .. }) {
            return;
        }
        match request {
            UiRequest::Export => {
                if let Some(reason) = export_blocker(self.state.project()) {
                    self.state.report_error(reason);
                    return;
                }
                self.begin_task(Request::Export);
            }
            UiRequest::CancelExport => {
                if let Some(export) = &self.export {
                    export.cancel();
                }
            }
            // On the launcher a new project asks for its frame first.
            UiRequest::NewProject if self.state.ui.launcher.is_some() => {
                if let Some(launcher) = self.state.ui.launcher.as_mut() {
                    launcher.new_project = Some(crate::ui::launcher::NewProjectDialog::default());
                }
            }
            UiRequest::NewProject => self.begin_task(Request::NewProject),
            UiRequest::NewProjectFramed { width, height } => {
                if self.state.is_dirty() || !self.tasks.is_idle() || self.state.is_exporting() {
                    self.state.report_info(Message::DialogOpen);
                } else {
                    self.state.new_project_framed(width, height);
                    self.state.ui.launcher = None;
                    self.perform(Action::ProjectReplaced);
                }
            }
            UiRequest::OpenProject => self.begin_task(Request::OpenProject),
            UiRequest::OpenRecent(index) => {
                if let Some(file) = self.state.ui.recent.get(index).map(|entry| entry.path.clone()) {
                    let action = self.tasks.open_file(&mut self.state, file);
                    self.perform(action);
                }
            }
            UiRequest::ForgetRecent(index) => self.forget_recent(index),
            UiRequest::ForgetSelected => self.forget_selected(),
            UiRequest::TrashConfirmed => self.trash_confirmed(),
            UiRequest::RenameRecent(index) => self.rename_recent(index),
            UiRequest::DuplicateRecent(index) => self.duplicate_recent(index),
            UiRequest::RevealRecent(index) => self.reveal_recent(index),
            UiRequest::LocateRecent(index) => self.begin_task(Request::LocateRecent { index }),
            UiRequest::SetLauncherList(list) => {
                self.state.ui.launcher_list = list;
                if let Err(message) = crate::settings::save_launcher_list(list) {
                    eprintln!("gpufx-editor: saving the launcher view failed: {message}");
                }
            }
            UiRequest::CloseProject => {
                let action = self.tasks.close_project(&mut self.state);
                self.perform(action);
            }
            UiRequest::SaveProject => self.begin_task(Request::SaveProject),
            UiRequest::SaveProjectAs => self.begin_task(Request::SaveProjectAs),
            UiRequest::PickClipFile { track } => self.begin_task(Request::PickClip { track }),
            UiRequest::ImportMedia { audio_only } => self.begin_task(Request::ImportMedia { audio_only }),
            UiRequest::ImportPackage => self.begin_task(Request::ImportPackage),
            UiRequest::ImportPackageFolder => self.begin_task(Request::ImportPackageFolder),
            UiRequest::ImportSubtitles => self.begin_task(Request::ImportSubtitles),
            UiRequest::SetLanguage(language) => self.set_language(language),
            UiRequest::SetTheme(choice) => self.set_theme(choice),
            UiRequest::OpenMcpSettings => {
                let saved = crate::settings::startup_mcp();
                if !self.state.ui.mcp.open {
                    self.state.ui.mcp.load(&saved);
                }
                self.state.ui.mcp.open = true;
            }
            UiRequest::ApplyMcpSettings => {
                let Some(settings) = self.state.ui.mcp.draft() else { return };
                if let Err(message) = crate::settings::save_mcp(&settings) {
                    self.state.report_error(Message::McpSettingFailed(message));
                }
                self.apply_mcp(&settings);
            }
            UiRequest::SaveTrackHeight => {
                if let Err(message) = crate::settings::save_track_height(self.state.view.track_height()) {
                    self.state.report_error(Message::PanelSizesSaveFailed(message));
                }
            }
            UiRequest::SaveDockLayout => self.save_dock_layout(),
            UiRequest::SetProxyMode(mode) => {
                self.state.ui.proxy_mode = mode;
                self.proxies.set_mode(mode);
                // The new mode asks for the sources again.
                self.proxy_sources.0 = None;
                if let Err(message) = crate::settings::save_proxy_mode(mode) {
                    self.state.report_error(Message::ProxySettingFailed(message));
                }
            }
            UiRequest::CancelProxies => self.proxies.cancel_all(),
            UiRequest::CancelBundleCopy => {
                if let Some(pending) = &self.bundle_copy {
                    pending.job.cancel();
                }
            }
            UiRequest::RetryProxies => self.proxies.retry_failed(),
            UiRequest::SetAutosave(seconds) => {
                self.state.ui.autosave_seconds = seconds;
                self.autosave.set_interval(seconds);
                if let Err(message) = crate::settings::save_autosave_seconds(seconds) {
                    self.state.report_error(Message::AutosaveSettingFailed(message));
                }
            }
            UiRequest::Recovery { index, choice } => self.answer_recovery(index, choice),
            UiRequest::OpenPackageManager => {
                self.state.ui.packages.open = true;
                self.refresh_pack_list();
            }
            UiRequest::RefreshPacks => self.refresh_pack_list(),
            UiRequest::OpenTemplateSave => self.state.open_template_save(),
            UiRequest::SaveTemplate => self.begin_task(Request::SaveTemplate),
            UiRequest::OpenTemplatePicker => {
                self.state.ui.template_apply.picker_open = true;
                self.refresh_pack_list();
            }
            UiRequest::UseTemplate { index } => {
                if let Some(folder) = self.state.ui.packages.packs.get(index).map(|pack| pack.path.clone()) {
                    self.state.open_template(&folder);
                }
            }
            UiRequest::NewFromTemplate => self.begin_task(Request::NewFromTemplate),
            UiRequest::SetPackEnabled { index, enabled, collection } => self.set_pack_enabled(&self.listed_packs(index, collection), enabled),
            UiRequest::RemovePack { index, collection } => {
                let packs: Vec<InstalledPack> = self.listed_packs(index, collection).into_iter().filter(|pack| !collection || pack.removable()).collect();
                self.ask_pack_removal(packs);
            }
            UiRequest::RemovePackConfirmed => {
                if let Some((targets, _)) = self.state.ui.packages.confirm_remove.take() {
                    self.remove_packs(&targets);
                }
            }
            UiRequest::OpenPackFolder { index } => self.open_pack_folder(index),
            UiRequest::RestorePacks => self.restore_packs(),
            UiRequest::Window { window, command } => self.window_command(window, command),
            // winit restores the placement it saved on entry, maximised or not, on leaving.
            UiRequest::ToggleFullscreen => {
                let leaving = self.presenter.window().fullscreen().is_some();
                // The export bar and its Cancel are not in the fullscreen player.
                if !leaving && self.state.is_exporting() {
                    self.state.report_refused(Message::ExportRunning);
                    return;
                }
                self.presenter.window().set_fullscreen(if leaving { None } else { Some(Fullscreen::Borderless(None)) });
            }
        }
    }
}

/// An agent's `template_save` the window works on; `reply` takes the outcome.
struct AgentTemplate {
    stage: AgentTemplateStage,
    reply: Sender<Result<crate::template_save::SaveOutcome, AgentError>>,
}

enum AgentTemplateStage {
    /// The Save dialog is up; the request waits for the file.
    Asking(Box<crate::template_save::SaveRequest>),
    Saving(crate::template_save::SaveJob),
}

impl AgentHost for Session {
    fn mode(&self) -> &'static str {
        "live"
    }

    fn state(&mut self) -> &mut EditorState {
        &mut self.state
    }

    fn capture(&mut self, project: Arc<Project>, frame: i64) -> Receiver<Result<Vec<u8>, AgentError>> {
        let (sender, receiver) = channel();
        let paths = self.paths.clone();
        self.preview.run_on_thread(Box::new(move |producer: &mut D3d12Producer| {
            let _ = sender.send(producer.capture(&project, &paths, frame).map_err(|message| AgentError::new("capture_failed", message)));
        }));
        receiver
    }

    fn start_export(&mut self, out: PathBuf, encoder: EncoderChoice, overwrite: bool) -> Result<(), AgentError> {
        let job = ExportJob { project: self.state.project().clone(), project_file: self.state.project_file().map(Path::to_path_buf), paths: self.paths.clone(), out: out.clone(), encoder: encoder.clone(), hashes: None, keyframe_interval: None, overwrite };
        check_export(&job)?;
        Session::start_export(self, out, Some(encoder), overwrite);
        if self.state.is_exporting() {
            Ok(())
        } else {
            Err(AgentError::new("export_failed", "the export could not start"))
        }
    }

    fn cancel_export(&mut self) {
        if let Some(export) = &self.export {
            export.cancel();
        }
    }

    fn tasks_busy(&self) -> bool {
        !self.tasks.is_idle()
    }

    fn paths(&self) -> Arc<ProjectPaths> {
        self.paths.clone()
    }

    fn decode_paths(&self) -> Arc<ProjectPaths> {
        self.preview_paths.clone()
    }

    fn export_out(&self) -> Option<PathBuf> {
        self.export_out.clone()
    }

    fn project_replaced(&mut self) {
        self.playback = None;
        self.state.ui.launcher = None;
        self.record_recent();
    }

    /// Saves on a thread, like the Save as template dialog; with no `out`, after the user picked
    /// where in the Save dialog (see [`Self::poll_agent_template`]).
    fn save_template(&mut self, mut request: crate::template_save::SaveRequest, out: Option<PathBuf>) -> Result<Receiver<Result<crate::template_save::SaveOutcome, AgentError>>, AgentError> {
        if self.agent_template.is_some() || self.template_save.is_some() {
            return Err(AgentError::new("busy", "a template is being saved; try again once it is done"));
        }
        let (reply, receiver) = channel();
        match out {
            Some(out) => {
                request.out = out;
                let window = self.window.clone();
                let job = crate::template_save::SaveJob::start(request, move || window.request_redraw()).map_err(|message| AgentError::new("save_failed", message))?;
                self.agent_template = Some(AgentTemplate { stage: AgentTemplateStage::Saving(job), reply });
            }
            None => {
                let dialog = self.tasks.begin_agent_template(&self.state).ok_or_else(|| AgentError::new("busy", "a dialog or prompt of the window is up; the Save dialog cannot open now"))?;
                self.agent_template = Some(AgentTemplate { stage: AgentTemplateStage::Asking(Box::new(request)), reply });
                self.show_file_dialog(dialog);
            }
        }
        Ok(receiver)
    }
}

/// Reads the package manifests away from the UI thread: some packages hold large textures.
/// Reads the project in `file`, first extracting it when it is a packed project (see
/// [`crate::project_zip`]): the project file read, and the project.
fn read_project_or_packed(file: &Path, roots: &[PathBuf]) -> Result<(PathBuf, engine::Project), String> {
    let file = if crate::project_zip::is_packed(file) { crate::project_zip::extract_packed(file)? } else { file.to_path_buf() };
    let project = load_project_file(&file, roots)?;
    Ok((file, project))
}

/// The `HWND` of `window` as a number a thread can carry, 0 when it has none.
fn parent_hwnd(window: &Window) -> isize {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

fn spawn_catalog_scan(roots: Vec<PathBuf>, window: Arc<Window>) -> Receiver<Catalog> {
    let (sender, receiver) = channel();
    let scanner = std::thread::Builder::new().name("packages".to_owned()).spawn(move || {
        let _ = sender.send(scan(&roots, read_package_info));
        window.request_redraw();
    });
    if let Err(e) = scanner {
        eprintln!("gpufx-editor: the package scan could not start: {e}");
    }
    receiver
}

/// Reads the manifests of the installed audio packs away from the UI thread.
fn spawn_audio_scan(roots: Vec<PathBuf>, window: Arc<Window>) -> Receiver<AudioLibrary> {
    let (sender, receiver) = channel();
    let scanner = std::thread::Builder::new().name("audio-packs".to_owned()).spawn(move || {
        // Before the first read, so a pack an install that was cut off left in its backup is listed.
        if let Some(user_root) = user_package_root() {
            recover_interrupted_install(&user_root);
        }
        let _ = sender.send(scan_audio_packs(&roots));
        window.request_redraw();
    });
    if let Err(e) = scanner {
        eprintln!("gpufx-editor: the audio pack scan could not start: {e}");
    }
    receiver
}

/// Reads the manifests of the installed clip animation packs away from the UI thread.
fn spawn_clip_animation_scan(roots: Vec<PathBuf>, window: Arc<Window>) -> Receiver<(ClipAnimationLibrary, engine::PackPresets)> {
    let (sender, receiver) = channel();
    let scanner = std::thread::Builder::new().name("clip-animation-packs".to_owned()).spawn(move || {
        if let Some(user_root) = user_package_root() {
            recover_interrupted_install(&user_root);
        }
        let library = scan_clip_animation_packs(&roots);
        let table = library.preset_table();
        let _ = sender.send((library, table));
        window.request_redraw();
    });
    if let Err(e) = scanner {
        eprintln!("gpufx-editor: the clip animation pack scan could not start: {e}");
    }
    receiver
}

/// Reads the manifests of the installed text and subtitle style packs away from the UI thread.
fn spawn_text_style_scan(roots: Vec<PathBuf>, window: Arc<Window>) -> Receiver<TextStyleLibrary> {
    let (sender, receiver) = channel();
    let scanner = std::thread::Builder::new().name("text-style-packs".to_owned()).spawn(move || {
        if let Some(user_root) = user_package_root() {
            recover_interrupted_install(&user_root);
        }
        let _ = sender.send(scan_text_style_packs(&roots));
        window.request_redraw();
    });
    if let Err(e) = scanner {
        eprintln!("gpufx-editor: the text style pack scan could not start: {e}");
    }
    receiver
}

/// Reads the manifests and fonts of the installed font packs away from the UI thread.
fn spawn_font_scan(roots: Vec<PathBuf>, window: Arc<Window>) -> Receiver<FontLibrary> {
    let (sender, receiver) = channel();
    let scanner = std::thread::Builder::new().name("font-packs".to_owned()).spawn(move || {
        let _ = sender.send(scan_font_packs(&roots));
        window.request_redraw();
    });
    if let Err(e) = scanner {
        eprintln!("gpufx-editor: the font pack scan could not start: {e}");
    }
    receiver
}

/// Reads the manifests of the installed sticker packs away from the UI thread.
fn spawn_sticker_scan(roots: Vec<PathBuf>, window: Arc<Window>) -> Receiver<StickerLibrary> {
    let (sender, receiver) = channel();
    let scanner = std::thread::Builder::new().name("sticker-packs".to_owned()).spawn(move || {
        if let Some(user_root) = user_package_root() {
            recover_interrupted_install(&user_root);
        }
        let _ = sender.send(scan_sticker_packs(&roots));
        window.request_redraw();
    });
    if let Err(e) = scanner {
        eprintln!("gpufx-editor: the sticker pack scan could not start: {e}");
    }
    receiver
}

/// Tries each encoder on a thread: a hardware encoder can take most of a second to open.
fn spawn_encoder_probe(window: Arc<Window>) -> Receiver<Vec<EncoderOption>> {
    let (sender, receiver) = channel();
    let prober = std::thread::Builder::new().name("encoder-probe".to_owned()).spawn(move || {
        let status = |name: &str| match (encoder_exists(name), encoder_available(name)) {
            (false, _) => EncoderStatus::Missing,
            (true, true) => EncoderStatus::Available,
            (true, false) => EncoderStatus::Unavailable,
        };
        let _ = sender.send(encoder_options(status, cfg!(feature = "ffmpeg-gpl")));
        window.request_redraw();
    });
    if let Err(e) = prober {
        eprintln!("gpufx-editor: the encoder probe could not start: {e}");
    }
    receiver
}

struct EditorApp {
    proxy: EventLoopProxy<AgentWake>,
    session: Option<Session>,
    error: Option<String>,
    /// How the window starts, taken by the first [`Session::open`].
    startup: Option<Startup>,
}

impl EditorApp {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        self.error = Some(message);
        event_loop.exit();
    }
}

impl ApplicationHandler<AgentWake> for EditorApp {
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: AgentWake) {
        if let Some(session) = self.session.as_mut() {
            session.serve_agent();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.session.is_some() {
            return;
        }
        let startup = self.startup.take().unwrap_or(Startup::Launcher);
        match Session::open(event_loop, self.proxy.clone(), startup) {
            Ok(session) => {
                session.presenter.request_redraw_all();
                self.session = Some(session);
            }
            Err(message) => self.fail(event_loop, message),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
        let Some(session) = self.session.as_mut() else { return };
        if window != session.presenter.window().id() {
            if let Some(id) = session.presenter.floating_id(window) {
                let failed = session.floating_event(event_loop, id, event).err();
                if let Some(message) = failed {
                    self.fail(event_loop, message);
                }
            }
            return;
        }
        let repaint = session.presenter.on_window_event(&event);
        if should_request_redraw(&event, repaint) {
            session.presenter.window().request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => {
                session.close_requested();
                session.presenter.window().request_redraw();
                if session.exit_accepted {
                    session.save_dock_geometry(true);
                    event_loop.exit();
                }
            }
            WindowEvent::DroppedFile(path) => {
                // The fullscreen player has no timeline to resolve a drop against.
                if !session.state.ui.fullscreen {
                    let at = cursor_in_window(session.presenter.window());
                    session.state.ui.files_dropped.push((path, at));
                    session.state.ui.files_dropped_viewport = egui::ViewportId::ROOT;
                    session.presenter.window().request_redraw();
                }
            }
            WindowEvent::Focused(true) => session.focus_gained(),
            WindowEvent::Focused(false) => {
                session.presenter.focus_lost(None, &mut session.state);
                session.presenter.window().request_redraw();
            }
            WindowEvent::Resized(size) => {
                // Nothing is said when nothing was tried (minimised, or the gate busy): an earlier
                // failure stays until a resize really applied.
                if let Some(resized) = session.presenter.resize(&session.gpu, size.width, size.height) {
                    session.set_surface_error(resized.err());
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(message) = session.draw(event_loop, window).err() {
                    self.fail(event_loop, message);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(session) = self.session.as_mut() else { return };
        session.drew_this_turn = false;
        session.answered.clear();
        if std::mem::take(&mut session.redraw_again) {
            session.presenter.request_redraw_all();
        }
        session.finish_window_drags();
        let geometry_due = session.save_dock_geometry(false);
        let repaint = match session.next_repaint {
            Some(at) if at <= Instant::now() => {
                session.next_repaint = None;
                session.presenter.request_redraw_all();
                None
            }
            other => other,
        };
        match [repaint, geometry_due].into_iter().flatten().min() {
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

impl Session {
    /// Draws a frame of every window, once per turn of the event loop, and ends the app when the
    /// frame decided so. `window` is the window whose redraw event this is. A redraw that comes too
    /// soon after a frame is asked again at the end of the turn.
    fn draw(&mut self, event_loop: &ActiveEventLoop, window: WindowId) -> Result<(), String> {
        let mut now = Instant::now();
        if answered_expired(self.answered_at, now) {
            self.answered.clear();
        }
        if let Some(index) = self.answered.iter().position(|other| *other == window) {
            self.answered.swap_remove(index);
            return Ok(());
        }
        if !may_draw(self.drew_this_turn, self.last_draw, now) {
            // The OS move loop never ends the turn, so the redraw asked at its end would wait for
            // the button to be released: the frame waits out the rest of the gap and draws now.
            // Otherwise a window opened by a tab torn off stays white while it moves, and the
            // guides of the window under it do not follow the pointer. Asking the window again
            // instead would spin a core on the paints the loop keeps sending.
            if !self.any_window_moving() {
                self.redraw_again = true;
                return Ok(());
            }
            if let Some(last) = self.last_draw {
                std::thread::sleep(MIN_FRAME_GAP.saturating_sub(now.saturating_duration_since(last)));
            }
            now = Instant::now();
        }
        self.drew_this_turn = true;
        self.last_draw = Some(now);
        self.answered = std::iter::once(self.presenter.window().id()).chain(self.presenter.floating_windows().map(|(_, other)| other.id())).filter(|other| *other != window).collect();
        self.redraw(event_loop)?;
        self.answered_at = Some(Instant::now());
        if self.exit_accepted {
            self.save_dock_geometry(true);
            event_loop.exit();
        } else if self.smoke_finished() {
            self.autosave.finish_clean();
            #[cfg(debug_assertions)]
            {
                self.smoke.ui_generating.report("while generating");
                self.smoke.ui_idle.report("idle");
                self.report_smoke_audio();
            }
            event_loop.exit();
        }
        Ok(())
    }

    /// Whether the OS is moving a window of the app now, in its move loop.
    fn any_window_moving(&self) -> bool {
        std::iter::once(self.presenter.window()).chain(self.presenter.floating_windows().map(|(_, window)| window)).any(crate::frame_hit::is_moving)
    }

    fn focus_gained(&mut self) {
        // A file may have been replaced while another program had the focus.
        self.proxies.recheck();
        self.next_proxy_recheck = Instant::now() + crate::proxy::RECHECK_INTERVAL;
    }

    /// An event of floating window `id`.
    fn floating_event(&mut self, event_loop: &ActiveEventLoop, id: u64, event: WindowEvent) -> Result<(), String> {
        let repaint = self.presenter.on_floating_event(id, &event);
        let window_redraw = |session: &Self| {
            if let Some((_, window)) = session.presenter.floating_windows().find(|(other, _)| *other == id) {
                window.request_redraw();
            }
        };
        if should_request_redraw(&event, repaint) {
            window_redraw(self);
        }
        match event {
            WindowEvent::CloseRequested => self.close_floating(id),
            WindowEvent::DroppedFile(path) => {
                let at = self.presenter.floating_windows().find(|(other, _)| *other == id).and_then(|(_, window)| cursor_in_window(window));
                self.state.ui.files_dropped.push((path, at));
                self.state.ui.files_dropped_viewport = crate::presenter::floating_viewport(id);
                window_redraw(self);
            }
            WindowEvent::Focused(true) => self.focus_gained(),
            WindowEvent::Focused(false) => {
                self.presenter.focus_lost(Some(id), &mut self.state);
                window_redraw(self);
            }
            WindowEvent::Resized(size) => {
                // A failure is tried again on the next redraw; the main window's message is not
                // about this window.
                let _ = self.presenter.resize_floating(&self.gpu, id, size.width, size.height);
                self.floating_geometry_changed(id);
            }
            WindowEvent::Moved(_) => {
                self.floating_geometry_changed(id);
                self.track_window_drag(id);
            }
            WindowEvent::RedrawRequested => {
                let window = self.presenter.floating_windows().find(|(other, _)| *other == id).map(|(_, window)| window.id());
                if let Some(window) = window {
                    return self.draw(event_loop, window);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The monitors as (position, size) in physical pixels.
fn monitor_rects(event_loop: &ActiveEventLoop) -> Vec<crate::dock::MonitorRect> {
    event_loop
        .available_monitors()
        .map(|monitor| {
            let (position, size) = (monitor.position(), monitor.size());
            ([position.x, position.y], [size.width, size.height])
        })
        .collect()
}

/// The scale factor of the monitor that holds `point`, in physical screen pixels.
fn monitor_scale_at(event_loop: &ActiveEventLoop, point: [i32; 2]) -> Option<f64> {
    event_loop
        .available_monitors()
        .find(|monitor| {
            let (position, size) = (monitor.position(), monitor.size());
            (position.x..position.x + size.width as i32).contains(&point[0]) && (position.y..position.y + size.height as i32).contains(&point[1])
        })
        .map(|monitor| monitor.scale_factor())
}

/// The outer position and client size, in physical pixels, of a window for tabs torn off to
/// `tabs` (the top left corner of their area) with `size` in points, at `scale` pixels per point.
/// The window's bar goes above the tabs, so they stay where they were dropped; the size is at
/// least [`FLOATING_MIN_SIZE`], in points as well.
fn tear_off_geometry(tabs: [i32; 2], size: egui::Vec2, scale: f64) -> ([i32; 2], [u32; 2]) {
    let bar = ui::FLOATING_BAR_HEIGHT as f64;
    let logical = [(size.x as f64).max(FLOATING_MIN_SIZE[0]), (size.y as f64 + bar).max(FLOATING_MIN_SIZE[1])];
    ([tabs[0], tabs[1] - (bar * scale).round() as i32], [(logical[0] * scale).round() as u32, (logical[1] * scale).round() as u32])
}

/// The outer position, in physical pixels, of a floating window held at `cursor` by the point
/// `grab` of its dock area (in points from its corner, below the window's own bar), at `scale`
/// pixels per point: the point of the tab that was pressed stays under the pointer.
fn grabbed_window_position(cursor: [i32; 2], grab: egui::Vec2, scale: f64) -> [i32; 2] {
    crate::frame_hit::held_window_origin(cursor, window_grab(grab, 1.0), scale)
}

/// The point `grab` of a dock area (in points from its corner, below the window's own bar) in
/// pixels from the window's outer corner at a scale of 1, with the editor's `zoom`.
fn window_grab(grab: egui::Vec2, zoom: f64) -> [f64; 2] {
    [grab.x as f64 * zoom, (ui::FLOATING_BAR_HEIGHT + grab.y) as f64 * zoom]
}

/// Where the pointer is in the window, in physical pixels. During a file drag the window gets no pointer
/// moves, so the last position egui knows is from before the drag.
#[cfg(windows)]
fn cursor_in_window(window: &winit::window::Window) -> Option<egui::Pos2> {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: `cursor` is a valid place for the call to write to.
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return None;
    }
    let inner = window.inner_position().ok()?;
    Some(egui::pos2((cursor.x - inner.x) as f32, (cursor.y - inner.y) as f32))
}

#[cfg(not(windows))]
fn cursor_in_window(_window: &winit::window::Window) -> Option<egui::Pos2> {
    None
}

/// Whether a redraw event at `now` draws a frame: the first in a turn of the event loop does, and
/// so does a later one once the last frame is [`MIN_FRAME_GAP`] old. The Windows move and resize
/// loop dispatches the events of every window without ending the turn, and the windows must still
/// draw while it runs.
/// Splits the native moves asked into those to start now and those whose window was `opened` in
/// this frame, which wait for the next one.
fn split_native_moves(moves: Vec<crate::dock::NativeMove>, opened: &[u64]) -> (Vec<crate::dock::NativeMove>, Vec<crate::dock::NativeMove>) {
    moves.into_iter().partition(|native| !opened.contains(&native.window))
}

/// Whether the windows a frame finished at `answered_at` answered may draw again at `now`.
fn answered_expired(answered_at: Option<Instant>, now: Instant) -> bool {
    answered_at.is_some_and(|at| now.saturating_duration_since(at) >= MIN_FRAME_GAP)
}

fn may_draw(drew_this_turn: bool, last_draw: Option<Instant>, now: Instant) -> bool {
    !drew_this_turn || last_draw.is_none_or(|last| now.saturating_duration_since(last) >= MIN_FRAME_GAP)
}

/// Whether an event asks for another frame. egui-winit reports a repaint for the redraw event
/// itself, and answering that with another redraw request would keep the loop busy forever.
fn should_request_redraw(event: &WindowEvent, repaint: bool) -> bool {
    repaint && !matches!(event, WindowEvent::RedrawRequested)
}

/// Runs the editor window; `arguments` (those after the program) may name a project to open,
/// otherwise it starts on the launcher (see [`crate::launcher::startup`]).
pub fn run(arguments: Vec<std::ffi::OsString>) -> Result<(), String> {
    let startup = crate::launcher::startup(&arguments);
    let event_loop = EventLoop::<AgentWake>::with_user_event().build().map_err(|e| format!("creating the event loop failed: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = EditorApp { proxy: event_loop.create_proxy(), session: None, error: None, startup: Some(startup) };
    event_loop.run_app(&mut app).map_err(|e| format!("the event loop failed: {e}"))?;
    app.error.map_or(Ok(()), Err)
}

/// The paths of a session from `originals`: (shared, preview). Only the preview worker gets the
/// proxies; capture, agent, thumbnails, probes and export read the shared paths, which never hold
/// any, so none of them has to remember [`ProjectPaths::without_proxies`].
fn session_paths(originals: ProjectPaths, proxies: HashMap<PathBuf, d3d12_backend::ProxyFile>) -> (Arc<ProjectPaths>, Arc<ProjectPaths>) {
    let shared = Arc::new(originals);
    let preview = preview_paths(&shared, proxies);
    (shared, preview)
}

/// `shared` plus `proxies`, for the preview worker: `shared` itself when there is none.
fn preview_paths(shared: &Arc<ProjectPaths>, proxies: HashMap<PathBuf, d3d12_backend::ProxyFile>) -> Arc<ProjectPaths> {
    if proxies.is_empty() {
        shared.clone()
    } else {
        Arc::new(shared.without_proxies().with_proxies(Arc::new(proxies)))
    }
}

/// The video files of `project` that may get a proxy, as (clip source, absolute path): not text,
/// pictures or pack files, and each file once.
fn proxy_sources(project: &Project, paths: &ProjectPaths) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for track in project.tracks.iter().filter(|track| !track.is_audio()) {
        for clip in &track.clips {
            if !clip.names_file() || clip.is_image() || d3d12_backend::is_asset_source(&clip.source) || !seen.insert(clip.source.as_str()) {
                continue;
            }
            let path = paths.source_path(&clip.source);
            found.push((clip.source.clone(), std::path::absolute(&path).unwrap_or(path)));
        }
    }
    found
}

/// A save with its bundle while its files are copied.
struct PendingBundle {
    job: crate::project_bundle::BundleJob,
    file: PathBuf,
    choice: SaveChoice,
    /// The project the save is for; another one opened meanwhile drops it.
    generation: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_redraw_event_never_asks_for_another_redraw() {
        assert!(!should_request_redraw(&WindowEvent::RedrawRequested, true));
    }

    #[test]
    fn other_events_ask_only_when_egui_wants_a_repaint() {
        assert!(should_request_redraw(&WindowEvent::Focused(true), true));
        assert!(!should_request_redraw(&WindowEvent::Focused(true), false));
    }

    #[test]
    fn a_redraw_draws_once_per_turn_until_the_last_frame_is_old() {
        let now = Instant::now();
        assert!(may_draw(false, Some(now), now), "the first redraw of a turn draws");
        assert!(!answered_expired(None, now));
        assert!(!answered_expired(Some(now), now + MIN_FRAME_GAP / 2), "the other windows' redraws of the same frame");
        assert!(answered_expired(Some(now), now + MIN_FRAME_GAP), "a later redraw inside the move loop is a new one");
        assert!(!may_draw(true, Some(now), now + MIN_FRAME_GAP / 2), "another window's redraw right after it does not");
        assert!(may_draw(true, Some(now), now + MIN_FRAME_GAP), "a turn that never ends, as in a live resize, still draws");
    }

    /// A window opened by a live tear-off draws once before the OS move loop takes over.
    #[test]
    fn the_move_of_a_window_opened_this_frame_waits_for_the_next_one() {
        use crate::dock::NativeMove;
        let fresh = NativeMove { window: 9, from: None, grab: egui::Vec2::ZERO };
        let lonely = NativeMove { window: 4, from: Some(4), grab: egui::Vec2::ZERO };
        let (now, waiting) = split_native_moves(vec![fresh, lonely], &[9]);
        assert_eq!(now, vec![lonely]);
        assert_eq!(waiting, vec![fresh]);
        let (now, waiting) = split_native_moves(waiting, &[]);
        assert_eq!((now, waiting), (vec![fresh], vec![]));
    }

    #[test]
    fn a_torn_off_window_puts_its_bar_above_the_tabs_and_keeps_the_minimum_in_points() {
        let bar = ui::FLOATING_BAR_HEIGHT as f64;
        let (position, size) = tear_off_geometry([1000, 500], egui::vec2(600.0, 400.0), 1.5);
        assert_eq!(position, [1000, 500 - (bar * 1.5).round() as i32], "the tabs land where they were dropped");
        assert_eq!(size, [900, ((400.0 + bar) * 1.5).round() as u32]);
        let (_, size) = tear_off_geometry([0, 0], egui::vec2(100.0, 50.0), 2.0);
        assert_eq!(size, [640, 480], "the minimum is in points, as the window's own minimum");
    }

    #[test]
    fn a_window_torn_off_mid_drag_has_its_first_tab_under_the_pointer() {
        let bar = ui::FLOATING_BAR_HEIGHT;
        let grab = crate::dock::TEAR_OFF_GRAB;
        assert_eq!(grabbed_window_position([1000, 500], grab, 1.0), [1000 - grab.x as i32, 500 - (bar + grab.y) as i32]);
        assert_eq!(grabbed_window_position([1000, 500], grab, 2.0), [1000 - 2 * grab.x as i32, 500 - 2 * (bar + grab.y) as i32]);
    }

    /// The point of the tab that was pressed, not a fixed one, stays under the pointer.
    #[test]
    fn a_window_torn_off_mid_drag_keeps_the_pressed_point_under_the_pointer() {
        let bar = ui::FLOATING_BAR_HEIGHT;
        let grab = egui::vec2(91.0, 7.0);
        assert_eq!(grabbed_window_position([1000, 500], grab, 1.0), [909, 500 - (bar + 7.0) as i32]);
        assert_eq!(grabbed_window_position([1000, 500], grab, 1.5), [1000 - 137, 500 - ((bar + 7.0) * 1.5).round() as i32]);
    }

    #[test]
    fn only_the_preview_paths_hold_the_proxies() {

        let original = PathBuf::from(r"D:\work\a.mp4");
        // A file that is there: a proxy that vanished reads the original.
        let folder = std::env::temp_dir().join(format!("gpufx-window-proxy-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let proxy = folder.join("a-proxy.mp4");
        std::fs::write(&proxy, b"proxy").unwrap();
        let (shared, preview) = session_paths(ProjectPaths::new(std::path::Path::new(r"D:\work\p.json"), Vec::new()), HashMap::from([(original.clone(), d3d12_backend::ProxyFile::plain(proxy.clone()))]));
        assert!(!shared.has_proxies(), "capture, agent paths, thumbnails and export read the originals");
        assert_eq!(shared.video_decode_path("a.mp4"), original);
        assert_eq!(preview.video_decode_path("a.mp4"), proxy, "the preview decodes the proxy");
        let (shared, preview) = session_paths(ProjectPaths::new(std::path::Path::new(r"D:\work\p.json"), Vec::new()), HashMap::new());
        assert!(Arc::ptr_eq(&shared, &preview), "no proxy: one set of paths, so the preview keeps its compositor across captures");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn proxies_are_asked_for_the_video_files_only_once_each() {
        use crate::editor::new_clip;
        use engine::{Output, Track, SUPPORTED_VERSION};
        let second = Time::from_ticks(engine::TICKS_PER_SECOND);
        let clip = |source: &str| new_clip(source, Time::ZERO, second);
        let track = |kind, clips| Track { origin: Default::default(), kind, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: None };
        let project = Project {
            version: SUPPORTED_VERSION,
            output: Output { width: 1920, height: 1080, frame_rate: engine::FrameRate::whole(30), audio: None },
            tracks: vec![
                track(TrackKind::Video, vec![clip("a.mp4"), clip("b.png"), clip("a.mp4"), clip("asset:sticker/p/x.png")]),
                track(TrackKind::Audio, vec![clip("music.mp4")]),
                track(TrackKind::Video, vec![clip(r"E:\b.mov")]),
            ],
            markers: Vec::new(),
            beats: Default::default(),
            motion_tracks: Vec::new(),
            template: None,
            layer_origin: Default::default(),
        };
        let paths = ProjectPaths::new(std::path::Path::new(r"D:\work\p.json"), Vec::new());
        let found = proxy_sources(&project, &paths);
        assert_eq!(found, vec![("a.mp4".to_owned(), PathBuf::from(r"D:\work\a.mp4")), (r"E:\b.mov".to_owned(), PathBuf::from(r"E:\b.mov"))]);
    }
}

/// Attributes for a window without the OS title bar and borders: the editor draws its own bar and
/// buttons (`ui::window_frame`), and tells Windows where they are (`crate::frame_hit`), which moves
/// and resizes the window as with its own frame. On Windows winit keeps the caption and thick frame

/// styles, so Aero snap, the minimise and maximise animations and the rounded corners stay, and it
/// fits a maximised window to the work area, above the taskbar; the shadow is asked for.
fn undecorated(attributes: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    let attributes = attributes.with_decorations(false);
    #[cfg(windows)]
    let attributes = winit::platform::windows::WindowAttributesExtWindows::with_undecorated_shadow(attributes, true);
    attributes
}

/// Whether `a` and `b` name the same file, as written or once resolved.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}
