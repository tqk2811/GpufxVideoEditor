//! Draws the editor and forwards input. Decisions live in `editor`, `params`, `media`, `layout` and
//! `timeline`.

mod icons;
mod inspector;
mod layer_inspector;
pub mod launcher;
mod left_panel;
pub mod mcp_settings;
mod numeric;
pub mod package_manager;
mod param_widgets;
mod paste_attributes;
mod placement;
mod animation_inspector;
mod animation_panel;
mod censor_overlay;
mod dock_area;
mod text_inspector;
mod text_layers;
mod player;
mod recovery_dialog;
pub mod slot_overlay;
pub mod template_apply;
pub mod template_save;
pub mod theme;
mod timeline_panel;
mod top_bar;
mod tracking_inspector;
mod tracking_overlay;
pub mod window_frame;

use crate::editor::{EditorState, Status};
use crate::i18n::{Language, Message};
use crate::layout::{bands, Bands};
use crate::presenter::PreviewTexture;
pub use dock_area::tab_title;
pub use window_frame::WindowCommand;
use egui::{CornerRadius, Event, Key, Modifiers, Rect, UiBuilder};

/// Seconds Alt + wheel must rest before the track height is saved.
const TRACK_HEIGHT_SAVE_DELAY: f64 = 0.5;
/// The height of the bar atop a floating window.
pub const FLOATING_BAR_HEIGHT: f32 = 30.0;

/// Work the window does after the frame, outside the UI pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiRequest {
    PickClipFile { track: usize },
    ImportMedia { audio_only: bool },
    ImportPackage,
    /// A wrapper folder of an effect package, through a folder picker.
    ImportPackageFolder,
    ImportSubtitles,
    NewProject,
    /// An empty project with a frame of (width, height), from the launcher.
    NewProjectFramed { width: u32, height: u32 },
    OpenProject,
    /// Opens project `index` of [`crate::editor::UiState::recent`].
    OpenRecent(usize),
    /// Takes project `index` of [`crate::editor::UiState::recent`] off the history.
    ForgetRecent(usize),
    /// Takes the projects picked in the launcher off the history.
    ForgetSelected,
    /// Sends the projects the launcher's Delete confirmed (`LauncherUi::trash`) to the Recycle Bin.
    TrashConfirmed,
    /// Renames project `index` of the history to the name typed in the launcher's Rename.
    RenameRecent(usize),
    DuplicateRecent(usize),
    /// Opens Explorer on the folder of project `index` of the history.
    RevealRecent(usize),
    /// Find again: picks where project `index` of the history went.
    LocateRecent(usize),
    /// The launcher lists its projects in rows (`true`) or as a grid.
    SetLauncherList(bool),
    /// File > Close project: back to the launcher.
    CloseProject,
    SaveProject,
    SaveProjectAs,
    Export,
    CancelExport,
    ToggleFullscreen,
    SetLanguage(Language),
    SetTheme(theme::ThemeChoice),
    SaveDockLayout,
    SaveTrackHeight,
    OpenMcpSettings,
    /// Saves the settings of the MCP server window and starts, restarts or stops the server.
    ApplyMcpSettings,
    /// How often to autosave, in seconds; zero is off.
    SetAutosave(u64),
    SetProxyMode(crate::proxy::ProxyMode),
    CancelProxies,
    /// Stops the copying of a save with its bundle; the project file is then not written.
    CancelBundleCopy,
    /// Makes again the proxies that failed or were stopped.
    RetryProxies,
    /// The choice for autosave `index` of the recovery dialog.
    Recovery { index: usize, choice: crate::editor::RecoveryChoice },
    OpenPackageManager,
    /// Reads the installed packs again for the package manager.
    RefreshPacks,
    /// Turns pack `index` of the package manager's list on or off, or, with `collection`, every
    /// pack of its tab in its collection.
    SetPackEnabled { index: usize, enabled: bool, collection: bool },
    /// Asks to remove pack `index`, or with `collection` every pack of its collection the user
    /// installed: the window finds where the open project uses them first.
    RemovePack { index: usize, collection: bool },
    /// Removes the packs `PackageManagerUi::confirm_remove` names (by key and path, found again in
    /// the list read last: the list may have been read anew since the removal was asked).
    RemovePackConfirmed,
    OpenPackFolder { index: usize },
    /// Installs the packs the open project needs from the copy saved beside it.
    RestorePacks,
    /// Opens the list of installed templates (File > New from template).
    OpenTemplatePicker,
    /// Opens the template dialog on pack `index` of the package manager's list.
    UseTemplate { index: usize },
    /// Puts the project the template dialog made in place of the open one, asking first when that
    /// one has unsaved changes.
    NewFromTemplate,
    /// Opens the Save as template dialog on the open project.
    OpenTemplateSave,
    /// Asks where the template the Save as template dialog describes goes, then saves it.
    SaveTemplate,
    /// Moves, resizes, minimises, maximises or closes the main window (`None`) or floating window
    /// `window`, as the title bar it does not have would.
    Window { window: Option<u64>, command: WindowCommand },
}

/// Which window a pass of the UI draws. A frame runs one pass for each window, the main one first;
/// what belongs to the whole frame happens in its first and last pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pass {
    /// The floating window drawn, or `None` for the main window.
    pub window: Option<u64>,
    pub first: bool,
    pub last: bool,
    /// The window is maximised: it shows Restore.
    pub maximized: bool,
    /// The pointer is over the Maximize button, which Windows owns (see `crate::frame_hit`).
    pub maximize_hovered: bool,
}

impl Pass {
    /// The main window alone.
    pub const MAIN: Self = Self { window: None, first: true, last: true, maximized: false, maximize_hovered: false };
}

/// Draws the main window as the whole frame.
pub fn show(root: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>) {
    show_pass(root, state, requests, preview, Pass::MAIN);
}

pub fn show_pass(root: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, pass: Pass) {
    theme::apply(root.ctx(), state.ui.theme);
    window_frame::set_maximize_hovered(root.ctx(), pass.maximize_hovered);
    if pass.first {
        begin_frame(root.ctx(), state);
    }
    // The template dialog takes the files dropped while it is up.
    template_apply::take_drops(state);
    handle_shortcuts(root.ctx(), state, requests);
    match pass.window {
        None if state.ui.fullscreen => {
            let screen = root.max_rect();
            in_rect(root, "fullscreen-player", screen, |ui| player::show_fullscreen(ui, state, requests, preview));
        }
        None => editing_panels(root, state, requests, preview, pass.maximized),
        Some(window) => floating_panels(root, state, requests, preview, window, pass.maximized),
    }
    if pass.window.is_none() {
        if state.ui.packages.open {
            package_manager::show(root.ctx(), state, requests);
        }
        if state.ui.mcp.open {
            mcp_settings::show(root.ctx(), state, requests);
        }
        template_apply::show(root.ctx(), state, requests, preview);
        template_save::show(root.ctx(), state, requests);
        if !state.ui.recovery_offers.is_empty() {
            recovery_dialog::show(root.ctx(), state, requests);
        }
        if state.ui.paste_attributes.is_some() {
            paste_attributes::show(root.ctx(), state);
        }
        // The track height is saved once Alt + wheel has rested, not on every notch.
        if let Some(changed_at) = state.ui.track_height_changed_at {
            let now = root.ctx().input(|input| input.time);
            if now - changed_at >= TRACK_HEIGHT_SAVE_DELAY {
                state.ui.track_height_changed_at = None;
                requests.push(UiRequest::SaveTrackHeight);
            } else {
                root.ctx().request_repaint_after(std::time::Duration::from_secs_f64(TRACK_HEIGHT_SAVE_DELAY - (now - changed_at)));
            }
        }
    }
    let (down, released) = root.ctx().input(|input| (input.pointer.any_down(), input.pointer.any_released()));
    state.ui.frame_pointer_down |= down;
    state.ui.frame_pointer_released |= released;
    if pass.last {
        end_frame(state, requests);
    }
}

fn begin_frame(ctx: &egui::Context, state: &mut EditorState) {
    state.ui.dock_rects = [None; 4];
    state.ui.frame_pointer_down = false;
    state.ui.frame_pointer_released = false;
    state.visuals.borrow_mut().begin_frame(ctx);
    state.previews.borrow_mut().begin_frame(ctx);
    state.sticker_motion.borrow_mut().begin_frame(ctx);
    state.visuals.borrow_mut().sync_project(state.revision(), state.project());
    // A WASM audio filter plugin that failed (the engine reports each module once).
    if let Some(error) = engine::take_audio_plugin_errors().pop() {
        state.report_error(Message::AudioPluginFailed(error));
    }
    // Finished detections write their beats; running ones need the progress drawn.
    if state.poll_beats() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    // A finished scene detection splits its clip; a running one needs its progress drawn.
    if state.poll_scenes() {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    // Finished tracker runs write their samples.
    if state.poll_tracking() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    // Finished face censor jobs write their regions.
    if state.poll_face_censor() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    track_fullscreen_activity(ctx, state);
}

fn end_frame(state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    // A release ends a held control wherever the pointer went, and a click or key press is
    // finished in the frame that made it. A button down in any window keeps the hold.
    if !state.ui.frame_pointer_down {
        state.pointer_released();
    }
    // A drag, a resize or a closed tab ends with a release; the layout is saved then, not while
    // it moves.
    if state.ui.frame_pointer_released {
        dock_area::save_if_changed(state, requests);
    }
    // After the panels and the shortcuts: Stop in this frame must release the pool in this frame,
    // because nothing may ask for another one.
    let mut visuals = state.visuals.borrow_mut();
    visuals.set_paused(state.is_playing() || state.is_exporting());
    visuals.end_frame();
    let mut previews = state.previews.borrow_mut();
    previews.set_paused(state.is_playing() || state.is_exporting());
    previews.end_frame();
    // A decode no tile asked for this frame is cancelled: the pointer left its sticker.
    state.sticker_motion.borrow_mut().end_frame();
}

/// A floating window: a bar to dock its panels back, and their tree.
fn floating_panels(root: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, window: u64, maximized: bool) {
    let screen = root.max_rect();
    root.painter().rect_filled(screen, CornerRadius::ZERO, theme::background());
    let bar = Rect::from_min_size(screen.min, egui::vec2(screen.width(), FLOATING_BAR_HEIGHT));
    let body = Rect::from_min_max(egui::pos2(screen.min.x, bar.max.y), screen.max);
    let language = state.language();
    in_rect(root, "floating-bar", bar, |ui| {
        window_frame::caption_area(ui, bar);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            window_frame::caption_buttons(ui, language, maximized, Some(window), requests);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                if ui.button(language.t(Message::DockBack)).on_hover_text(language.t(Message::DockBackHint)).clicked() {
                    state.ui.dock.dock_back(window);
                    dock_area::save_if_changed(state, requests);
                }
                let tabs: Vec<String> = state.ui.dock.window(window).map(|layout| layout.state.iter_all_tabs().map(|(_, tab)| language.t(tab_title(*tab))).collect()).unwrap_or_default();
                // Not selectable, so a press on the names moves the window.
                ui.add(egui::Label::new(egui::RichText::new(tabs.join(", ")).color(theme::text_dim())).selectable(false).truncate());
            });
        });
    });
    in_rect(root, "dock-area", body, |ui| dock_area::show(ui, state, requests, preview, Some(window)));
}

/// Starts or restarts the time the fullscreen controls stay up. Before the shortcuts, which consume
/// the keys.
fn track_fullscreen_activity(ctx: &egui::Context, state: &mut EditorState) {
    if !state.ui.fullscreen {
        state.ui.fullscreen_activity = None;
        return;
    }
    let (now, active) = ctx.input(|input| (input.time, input.pointer.delta() != egui::Vec2::ZERO || input.pointer.any_pressed() || input.events.iter().any(|event| matches!(event, Event::Key { pressed: true, .. }))));
    if active || state.ui.fullscreen_activity.is_none() {
        state.ui.fullscreen_activity = Some(now);
    }
}

fn editing_panels(root: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, maximized: bool) {
    let screen = root.max_rect();
    let Bands { top_bar, body, status } = bands(screen.size());
    root.painter().rect_filled(screen, CornerRadius::ZERO, theme::background());
    in_rect(root, "top-bar", top_bar, |ui| top_bar::show(ui, state, requests, maximized));
    if state.ui.launcher.is_some() {
        in_rect(root, "launcher", body, |ui| launcher::show(ui, state, requests));
        in_rect(root, "status-line", status, |ui| status_line(ui, state));
        return;
    }
    in_rect(root, "dock-area", body, |ui| dock_area::show(ui, state, requests, preview, None));
    in_rect(root, "status-line", status, |ui| status_line(ui, state));
}

/// The window lost the focus: a hold is cancelled, as Escape cancels it, because switching windows
/// is not a drop. The release may never reach this window, so egui is told to forget the buttons
/// that are down. Without a release event nothing can turn into a click, and the next real press
/// starts from a clean state; a release that does arrive later finds no button to end.
pub(crate) fn focus_lost(ctx: &egui::Context, state: &mut EditorState) {
    state.cancel_drag();
    if ctx.input(|input| input.pointer.any_down()) {
        ctx.input_mut(|input| input.pointer = egui::PointerState::default());
        ctx.stop_dragging();
    }
}

fn in_rect(root: &mut egui::Ui, id: &str, rect: Rect, add_contents: impl FnOnce(&mut egui::Ui)) {
    root.scope_builder(UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
        ui.set_clip_rect(rect);
        add_contents(ui);
    });
}

/// Consumes `key` only when exactly the `wanted` modifiers are down. egui's own matching ignores
/// an extra Shift or Alt, which would make Shift+S or Alt+Delete fire the plain shortcut.
fn consume_exact(input: &mut egui::InputState, wanted: Modifiers, key: Key) -> bool {
    input.modifiers.matches_exact(wanted) && input.consume_key(wanted, key)
}

/// Whether this frame's press of `key` is the auto-repeat of a key held down.
fn is_repeat(input: &egui::InputState, wanted: Key) -> bool {
    input.events.iter().any(|event| matches!(event, Event::Key { key, repeat: true, .. } if *key == wanted))
}

fn handle_shortcuts(ctx: &egui::Context, state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    // Only a text edit needs the keys. A focused button or slider must not turn them off.
    if ctx.text_edit_focused() {
        return;
    }
    // Read before `input_mut`: it holds the context's lock.
    let popup_open = egui::Popup::is_any_open(ctx);
    ctx.input_mut(|input| {
        let repeat = is_repeat(input, Key::Escape);
        if consume_exact(input, Modifiers::NONE, Key::Escape) && !repeat {
            if state.is_holding() {
                state.cancel_drag();
            } else if state.censor_draw().is_some() {
                // Ends drawing a censor region and drops what was drawn.
                state.cancel_censor_draw();
            } else if state.track_pick().is_some() {
                // Ends "Pick object" and drops the box being drawn.
                state.cancel_track_pick();
            } else if state.ui.dock.auto_hide_open.is_some() && !popup_open {
                // Hides the auto-hidden panel shown.
                state.ui.dock.auto_hide_open = None;
            } else if state.ui.fullscreen {
                requests.push(UiRequest::ToggleFullscreen);
            }
        }
        let repeat = is_repeat(input, Key::F11);
        if consume_exact(input, Modifiers::NONE, Key::F11) && !repeat && !state.is_holding() {
            requests.push(UiRequest::ToggleFullscreen);
        }
        // Holding the key must not toggle again on each repeat.
        let repeat = is_repeat(input, Key::Space);
        if consume_exact(input, Modifiers::NONE, Key::Space) && !repeat {
            state.toggle_playback();
        }
        // Fullscreen is only for watching: nothing below may edit the project out of sight.
        if state.ui.fullscreen {
            return;
        }
        if consume_exact(input, Modifiers::COMMAND, Key::Z) {
            state.undo();
        }
        if consume_exact(input, Modifiers::COMMAND, Key::Y) || consume_exact(input, Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) {
            state.redo();
        }
        if consume_exact(input, Modifiers::COMMAND, Key::S) {
            requests.push(UiRequest::SaveProject);
        }
        if consume_exact(input, Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            requests.push(UiRequest::SaveProjectAs);
        }
        if consume_exact(input, Modifiers::COMMAND, Key::O) {
            requests.push(UiRequest::OpenProject);
        }
        if consume_exact(input, Modifiers::NONE, Key::S) {
            state.split_selected();
        }
        if consume_exact(input, Modifiers::NONE, Key::Delete) {
            state.delete_selected();
        }
        if consume_exact(input, Modifiers::NONE, Key::M) {
            state.add_marker_at_playhead();
        }
        if consume_exact(input, Modifiers::COMMAND | Modifiers::ALT, Key::C) {
            state.copy_attributes();
        }
        if consume_exact(input, Modifiers::COMMAND | Modifiers::ALT, Key::V) {
            state.open_paste_attributes();
        }
        if consume_exact(input, Modifiers::COMMAND, Key::G) {
            state.group_selected();
        }
        if consume_exact(input, Modifiers::COMMAND | Modifiers::SHIFT, Key::G) {
            state.ungroup_selected();
        }
    });
}

/// Everything the status line says, one item a line, for its tooltip.
fn status_summary(state: &EditorState) -> String {
    let language = state.language();
    let mut lines: Vec<String> = Vec::new();
    lines.extend(state.loading().map(|name| language.t(Message::Loading(name.to_owned()))));
    match state.status() {
        Status::Idle => {}
        Status::Info(message) | Status::Warning(message) | Status::Error(message) => lines.push(language.text(message)),
        Status::Refused(message) => lines.push(language.t(Message::RefusedLine(language.text(message)))),
    }
    lines.extend(state.preview_error().map(|message| language.t(Message::PreviewLine(message.to_owned()))));
    lines.extend(state.layers_fault().map(|message| language.t(Message::EditLayerRefused(message))));
    lines.extend(state.playback_message().map(|message| language.t(Message::AudioLine(message.to_owned()))));
    lines.extend(state.no_sound().map(|reason| language.t(Message::NoSoundLine(reason.to_owned()))));
    if state.silence_ms() > 0 {
        lines.push(language.t(Message::AudioGapLine(state.silence_ms())));
    }
    lines.join("\n")
}

fn status_line(ui: &mut egui::Ui, state: &EditorState) {
    let language = state.language();
    let summary = status_summary(state);
    if !summary.is_empty() {
        ui.interact(ui.max_rect(), ui.scope_id().with("status-tooltip"), egui::Sense::hover()).on_hover_text(summary);
    }
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        // The load is shown beside the status, which may say why a request meanwhile was not taken.
        let loading = state.loading();
        if let Some(name) = loading {
            ui.label(language.t(Message::Loading(name.to_owned())));
            if !matches!(state.status(), Status::Idle) {
                ui.separator();
            }
        }
        match state.status() {
            Status::Idle if loading.is_some() => {}
            Status::Idle => {
                ui.colored_label(theme::text_dim(), language.t(Message::Ready));
            }
            Status::Info(message) => {
                ui.colored_label(theme::text_dim(), language.text(message));
            }
            Status::Warning(message) => {
                ui.label(egui::RichText::new(language.text(message)).color(theme::accent_text()).strong());
            }
            Status::Refused(message) => {
                ui.colored_label(theme::refused(), language.t(Message::RefusedLine(language.text(message))));
            }
            Status::Error(message) => {
                ui.colored_label(theme::refused(), language.text(message));
            }
        }
        if let Some(message) = state.preview_error() {
            ui.separator();
            ui.colored_label(theme::refused(), language.t(Message::PreviewLine(message.to_owned())));
        }
        if let Some(message) = state.layers_fault() {
            ui.separator();
            ui.colored_label(theme::refused(), language.t(Message::EditLayerRefused(message)));
        }
        if let Some(message) = state.playback_message() {
            ui.separator();
            ui.colored_label(theme::refused(), language.t(Message::AudioLine(message.to_owned())));
        }
        if let Some(reason) = state.no_sound() {
            ui.separator();
            ui.colored_label(theme::refused(), language.t(Message::NoSoundLine(reason.to_owned())));
        }
        if state.silence_ms() > 0 {
            ui.separator();
            ui.colored_label(theme::text_dim(), language.t(Message::AudioGapLine(state.silence_ms())));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::drag::{ClipDrag, DragKind};
    use engine::{ClipKey, Time, TrackKind};
    use std::path::Path;
    use egui::CursorIcon;

    /// Where the docked panels are drawn, as the cards they were drawn as before.
    #[derive(Debug, Clone, Copy)]
    struct TabRects {
        left: Rect,
        center: Rect,
        right: Rect,
        timeline: Rect,
    }

    fn drawn_rects(state: &EditorState) -> TabRects {
        let rect = |tab: crate::dock::Tab| state.ui.dock_rects[crate::dock::Tab::ALL.iter().position(|other| *other == tab).unwrap()].unwrap_or(Rect::NOTHING);
        use crate::dock::Tab;
        TabRects { left: rect(Tab::Library), center: rect(Tab::Player), right: rect(Tab::Inspector), timeline: rect(Tab::Timeline) }
    }

    /// The default layout in a window of `size`, as one frame draws it.
    fn panels(size: egui::Vec2) -> TabRects {
        let mut state = EditorState::default();
        let ctx = egui::Context::default();
        run_frame(&ctx, window_input(size.x, size.y), |ui| show(ui, &mut state, &mut Vec::new(), None));
        drawn_rects(&state)
    }

    fn seconds(value: i64) -> Time {
        Time::from_seconds(value).unwrap()
    }

    /// Two clips on one video track with the first selected and the playhead inside it.
    fn state() -> EditorState {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("a.mp4"));
        state.set_playhead(seconds(5));
        state.select(Some(ClipKey { track: 0, clip: 0 }));
        state
    }

    /// One headless frame. The texture changes are dropped, because egui panics on unapplied ones.
    fn run_frame(ctx: &egui::Context, raw: egui::RawInput, add_contents: impl FnMut(&mut egui::Ui)) {
        let mut output = ctx.run_ui(raw, add_contents);
        output.textures_delta.clear();
    }

    fn press_in(ctx: &egui::Context, state: &mut EditorState, key: Key, modifiers: Modifiers, mut extra: impl FnMut(&egui::Context)) -> Vec<UiRequest> {
        let mut requests = Vec::new();
        let event = Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers };
        let raw = egui::RawInput { events: vec![Event::ModifiersChanged(modifiers), event], ..Default::default() };
        run_frame(ctx, raw, |ui| {
            handle_shortcuts(ui.ctx(), state, &mut requests);
            extra(ui.ctx());
        });
        requests
    }

    fn press(state: &mut EditorState, key: Key, modifiers: Modifiers) -> Vec<UiRequest> {
        press_in(&egui::Context::default(), state, key, modifiers, |_| {})
    }

    #[test]
    fn copy_and_paste_attributes_reach_every_selected_clip_as_one_undo_step() {
        let mut state = state();
        state.add_clip_from_file(0, Path::new("b.mp4"));
        state.add_clip_from_file(0, Path::new("c.mp4"));
        assert_eq!(state.project().tracks[0].clips.len(), 3);
        let effect = engine::Effect { package: "io.github.tqk2811.gaussian-blur".to_owned(), params: Default::default(), keyframes: Default::default(), region: None };
        assert!(state.run(|project| engine::add_effect(project, ClipKey { track: 0, clip: 0 }, effect)));
        assert!(state.run(|project| engine::set_rotation(project, ClipKey { track: 0, clip: 0 }, 45.0)));
        let before = state.project().clone();

        press(&mut state, Key::V, Modifiers::COMMAND | Modifiers::ALT);
        assert_eq!(state.ui.paste_attributes, None, "nothing copied yet");
        state.select(Some(ClipKey { track: 0, clip: 0 }));
        press(&mut state, Key::C, Modifiers::COMMAND | Modifiers::ALT);
        assert!(state.has_copied_attributes());

        state.select(Some(ClipKey { track: 0, clip: 1 }));
        state.toggle_in_selection(ClipKey { track: 0, clip: 2 });
        assert_eq!(state.selected_clips().len(), 2);
        press(&mut state, Key::V, Modifiers::COMMAND | Modifiers::ALT);
        let mut groups = state.ui.paste_attributes.expect("the dialog opened");
        groups.transform = false;
        // The turn of the clip is the motion of its layer (user decision 22 of 2026-12-13).
        groups.layer_motion = false;
        state.paste_attributes(groups);
        for clip in &state.project().tracks[0].clips[1..] {
            assert_eq!(clip.effects.len(), 1, "{:?}", state.status());
            assert_eq!(clip.motion.rotation, 0.0, "neither transform nor layer motion was ticked");
        }
        assert_eq!(state.selected_clips().len(), 2, "the selection stays after the paste");
        state.undo();
        assert_eq!(state.project(), &before, "one undo takes back the whole paste");
    }

    fn window_input(width: f32, height: f32) -> egui::RawInput {
        egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))), ..Default::default() }
    }

    #[test]
    fn the_whole_ui_draws_at_every_window_size_with_and_without_a_selection() {
        let mut selected = state();
        let mut empty = EditorState::default();
        for (width, height) in [(1280.0, 720.0), (800.0, 500.0), (500.0, 300.0), (100.0, 60.0), (2560.0, 1440.0)] {
            for current in [&mut selected, &mut empty] {
                let ctx = egui::Context::default();
                let mut requests = Vec::new();
                run_frame(&ctx, window_input(width, height), |ui| show(ui, current, &mut requests, None));
                run_frame(&ctx, window_input(width, height), |ui| show(ui, current, &mut requests, None));
                assert!(requests.is_empty(), "drawing asks for nothing by itself");
            }
        }
    }

    /// Hovers, presses and releases at `at` in three frames, as a real click reaches egui.
    fn click(ctx: &egui::Context, state: &mut EditorState, at: egui::Pos2) -> Vec<UiRequest> {
        let mut requests = Vec::new();
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for events in [vec![], vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            let raw = egui::RawInput { events, ..window_input(1280.0, 720.0) };
            run_frame(ctx, raw, |ui| show(ui, state, &mut requests, None));
        }
        requests
    }

    fn window() -> egui::Vec2 {
        egui::vec2(1280.0, 720.0)
    }

    fn show_frame(ctx: &egui::Context, state: &mut EditorState, events: Vec<Event>) -> Vec<UiRequest> {
        let mut requests = Vec::new();
        run_frame(ctx, egui::RawInput { events, ..window_input(1280.0, 720.0) }, |ui| show(ui, state, &mut requests, None));
        requests
    }

    /// The bar between the player and the inspector, half way down.
    fn separator_center(state: &EditorState) -> egui::Pos2 {
        let rects = drawn_rects(state);
        egui::pos2((rects.center.right() + rects.right.left()) / 2.0, rects.center.center().y)
    }

    /// Presses on the bar between the player and the inspector and moves by `by`, leaving the
    /// button down.
    fn start_separator_drag(ctx: &egui::Context, state: &mut EditorState, by: egui::Vec2) -> egui::Pos2 {
        show_frame(ctx, state, vec![]);
        let at = separator_center(state);
        show_frame(ctx, state, vec![Event::PointerMoved(at)]);
        show_frame(ctx, state, pointer_press(at));
        show_frame(ctx, state, vec![Event::PointerMoved(at + egui::vec2(by.x / 2.0, by.y / 2.0))]);
        show_frame(ctx, state, vec![Event::PointerMoved(at + by)]);
        at + by
    }

    #[test]
    fn the_default_layout_matches_the_old_arrangement() {
        let p = panels(window());
        assert!(p.left.right() <= p.center.left() && p.center.right() <= p.right.left(), "{p:?}");
        assert!(p.center.bottom() <= p.timeline.top() && p.left.bottom() <= p.timeline.top(), "{p:?}");
        assert!(p.left.width() >= 240.0 && p.right.width() >= 200.0 && p.center.width() >= 500.0, "{p:?}");
        assert!(p.timeline.height() >= 180.0 && p.timeline.width() >= 1200.0, "{p:?}");
    }

    #[test]
    fn dragging_a_separator_resizes_the_panels_and_saves_once_on_release() {
        let mut state = state();
        let ctx = egui::Context::default();
        show_frame(&ctx, &mut state, vec![]);
        let before = drawn_rects(&state);
        let end = start_separator_drag(&ctx, &mut state, egui::vec2(-30.0, 0.0));
        assert!(!state.is_holding(), "a resize is no hold");
        let mut requests = show_frame(&ctx, &mut state, pointer_release(end));
        requests.extend(show_frame(&ctx, &mut state, vec![]));
        assert_eq!(requests, vec![UiRequest::SaveDockLayout]);
        let after = drawn_rects(&state);
        assert!((after.right.width() - before.right.width() - 30.0).abs() < 2.0, "{before:?} {after:?}");
        press(&mut state, Key::S, Modifiers::NONE);
        assert_eq!(state.project().tracks[0].clips.len(), 2, "edits go on after the release");
    }

    #[test]
    fn a_window_resize_alone_saves_nothing() {
        let mut state = state();
        let ctx = egui::Context::default();
        let mut requests = Vec::new();
        for (width, height) in [(1280.0, 720.0), (1600.0, 900.0)] {
            let at = egui::pos2(5.0, 5.0);
            let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            run_frame(&ctx, egui::RawInput { events: vec![button(true)], ..window_input(width, height) }, |ui| show(ui, &mut state, &mut requests, None));
            run_frame(&ctx, egui::RawInput { events: vec![button(false)], ..window_input(width, height) }, |ui| show(ui, &mut state, &mut requests, None));
        }
        // The two clicks land on the empty top bar: a double click there maximises, as it should.
        requests.retain(|request| !matches!(request, UiRequest::Window { .. }));
        assert!(requests.is_empty(), "{requests:?}");
    }

    /// The state with `tab` torn off into a floating window, and that window's id.
    fn torn_off(tab: crate::dock::Tab) -> (EditorState, u64) {
        let mut state = state();
        state.ui.dock.toggle(tab);
        let id = state.ui.dock.add_window(egui_dock::DockState::new(vec![tab]), [0, 0], [640, 420]);
        (state, id)
    }

    fn floating_frame(ctx: &egui::Context, state: &mut EditorState, window: u64, events: Vec<Event>) -> Vec<UiRequest> {
        let mut requests = Vec::new();
        let viewport_id = egui::ViewportId::from_hash_of(window);
        let mut raw = egui::RawInput { events, viewport_id, ..window_input(640.0, 420.0) };
        raw.viewports.insert(viewport_id, egui::ViewportInfo::default());
        run_frame(ctx, raw, |ui| show_pass(ui, state, &mut requests, None, Pass { window: Some(window), ..Pass::MAIN }));

        requests
    }

    #[test]
    fn a_floating_window_draws_its_panel_and_docks_it_back() {
        use crate::dock::Tab;
        let (mut state, id) = torn_off(Tab::Inspector);
        let ctx = egui::Context::default();
        floating_frame(&ctx, &mut state, id, vec![]);
        let drawn = state.ui.dock_rects[2].expect("the inspector is drawn in its window");
        assert!(drawn.min.y >= FLOATING_BAR_HEIGHT, "below the bar");
        let at = egui::pos2(30.0, FLOATING_BAR_HEIGHT / 2.0);
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let mut requests = Vec::new();
        for events in [vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            requests.extend(floating_frame(&ctx, &mut state, id, events));
        }
        assert!(state.ui.dock.windows.is_empty(), "the window is gone");
        assert!(state.ui.dock.state.find_tab(&Tab::Inspector).is_some(), "the inspector is back in the main window");
        assert!(requests.contains(&UiRequest::SaveDockLayout));
    }

    #[test]
    fn closing_a_floating_window_unchecks_its_panels_in_the_layout_menu_and_they_reopen() {
        use crate::dock::Tab;
        let (mut state, id) = torn_off(Tab::Timeline);
        let ctx = egui::Context::default();
        floating_frame(&ctx, &mut state, id, vec![]);
        // What the app does when the user closes the window.
        state.ui.dock.close_window(id);
        show_frame(&ctx, &mut state, vec![]);
        assert!(!state.ui.dock.is_open(Tab::Timeline), "the layout menu shows it unchecked");
        let mut requests = Vec::new();
        dock_area::toggle(&mut state, &mut requests, Tab::Timeline);
        assert!(state.ui.dock.state.find_tab(&Tab::Timeline).is_some(), "reopened in the main window");
        assert_eq!(requests, vec![UiRequest::SaveDockLayout]);
        show_frame(&ctx, &mut state, vec![]);
        assert!(state.ui.dock_rects[3].is_some(), "and drawn there");
    }

    #[test]
    fn the_layout_menu_closes_and_reopens_a_panel_and_never_the_player() {
        use crate::dock::Tab;
        let mut state = state();
        let mut requests = Vec::new();
        show_frame(&egui::Context::default(), &mut state, vec![]);
        dock_area::toggle(&mut state, &mut requests, Tab::Inspector);
        assert_eq!(requests, vec![UiRequest::SaveDockLayout]);
        show_frame(&egui::Context::default(), &mut state, vec![]);
        assert!(drawn_rects(&state).right == Rect::NOTHING, "the inspector is not drawn");
        dock_area::toggle(&mut state, &mut requests, Tab::Player);
        assert_eq!(requests.len(), 1, "the player does not close");
        dock_area::toggle(&mut state, &mut requests, Tab::Inspector);
        show_frame(&egui::Context::default(), &mut state, vec![]);
        assert!(drawn_rects(&state).right.width() > 100.0);
        dock_area::reset(&mut state, &mut requests);
        assert_eq!(requests.len(), 2, "a reopened panel goes where the default has it, so the reset changes nothing: {requests:?}");
    }

    fn screen() -> Rect {
        Rect::from_min_size(egui::Pos2::ZERO, window())
    }

    fn show_frame_at(ctx: &egui::Context, state: &mut EditorState, time: f64, events: Vec<Event>) -> (Vec<UiRequest>, CursorIcon) {
        let mut requests = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput { events, time: Some(time), ..window_input(1280.0, 720.0) }, |ui| show(ui, state, &mut requests, None));
        output.textures_delta.clear();
        (requests, output.platform_output.cursor_icon)
    }

    fn fullscreen_state() -> EditorState {
        let mut state = state();
        state.ui.fullscreen = true;
        state
    }

    #[test]
    fn fullscreen_draws_only_the_player_so_clicks_do_not_reach_the_panels() {
        let mut state = fullscreen_state();
        let left = panels(window()).left;
        click(&egui::Context::default(), &mut state, left_panel::rail_cell_center(left, 2));
        assert_eq!(state.ui.left_tab, crate::editor::LeftTab::Media, "the tab is not there");
    }

    #[test]
    fn the_fullscreen_bar_plays_and_exits() {
        let mut state = fullscreen_state();
        let bar = player::fullscreen_bar(screen());
        let ctx = egui::Context::default();
        assert!(click(&ctx, &mut state, bar.center()).is_empty());
        assert!(state.is_playing());
        let exit = click(&ctx, &mut state, egui::pos2(bar.right() - 25.0, bar.center().y));
        assert_eq!(exit, vec![UiRequest::ToggleFullscreen]);
    }

    #[test]
    fn fullscreen_keeps_space_escape_and_f11_and_refuses_edits() {
        let mut state = fullscreen_state();
        let before = state.project().clone();
        press(&mut state, Key::S, Modifiers::NONE);
        press(&mut state, Key::Delete, Modifiers::NONE);
        press(&mut state, Key::Z, Modifiers::COMMAND);
        assert_eq!(state.project(), &before, "no edit out of sight");
        assert!(press(&mut state, Key::S, Modifiers::COMMAND).is_empty(), "no dialogs either");
        press(&mut state, Key::Space, Modifiers::NONE);
        assert!(state.is_playing());
        assert_eq!(press(&mut state, Key::Escape, Modifiers::NONE), vec![UiRequest::ToggleFullscreen]);
        assert_eq!(press(&mut state, Key::F11, Modifiers::NONE), vec![UiRequest::ToggleFullscreen]);
    }

    #[test]
    fn the_fullscreen_controls_hide_when_idle_and_come_back_on_movement() {
        let mut state = fullscreen_state();
        let bar = player::fullscreen_bar(screen());
        let ctx = egui::Context::default();
        let picture = egui::pos2(100.0, 100.0);
        show_frame_at(&ctx, &mut state, 0.0, vec![Event::PointerMoved(picture)]);
        let (_, cursor) = show_frame_at(&ctx, &mut state, 1.0, vec![]);
        assert_ne!(cursor, CursorIcon::None);
        let (_, cursor) = show_frame_at(&ctx, &mut state, 5.0, vec![]);
        assert_eq!(cursor, CursorIcon::None, "the pointer goes with the controls");
        // A move brings them back.
        let (_, cursor) = show_frame_at(&ctx, &mut state, 5.1, vec![Event::PointerMoved(picture + egui::vec2(3.0, 0.0))]);
        assert_ne!(cursor, CursorIcon::None);
        show_frame_at(&ctx, &mut state, 5.2, vec![Event::PointerMoved(bar.center())]);
        let (_, cursor) = show_frame_at(&ctx, &mut state, 20.0, vec![]);
        assert_ne!(cursor, CursorIcon::None, "the pointer rests on the controls");
    }

    fn drawn_text(output: &egui::FullOutput) -> String {
        output.shapes.iter().filter_map(|clipped| if let egui::Shape::Text(text) = &clipped.shape { Some(text.galley.job.text.clone()) } else { None }).collect::<Vec<_>>().join("\n")
    }

    fn fullscreen_output(ctx: &egui::Context, state: &mut EditorState, time: f64, events: Vec<Event>) -> egui::FullOutput {
        let mut requests = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput { events, time: Some(time), ..window_input(1280.0, 720.0) }, |ui| show(ui, state, &mut requests, None));
        output.textures_delta.clear();
        output
    }

    #[test]
    fn a_failure_stays_on_the_fullscreen_player_with_the_controls() {
        let mut state = fullscreen_state();
        let ctx = egui::Context::default();
        let picture = egui::pos2(100.0, 100.0);
        show_frame_at(&ctx, &mut state, 0.0, vec![Event::PointerMoved(picture)]);
        state.set_preview_error(Some("preview broke".to_owned()));
        state.report_error(Message::Technical("the file is gone".to_owned()));
        let output = fullscreen_output(&ctx, &mut state, 20.0, vec![]);
        assert_ne!(output.platform_output.cursor_icon, CursorIcon::None, "the controls stay");
        let text = drawn_text(&output);
        assert!(text.contains("Preview: preview broke") && text.contains("the file is gone"), "{text}");
        state.set_preview_error(None);
        state.end_export(Status::Idle);
        let (_, cursor) = show_frame_at(&ctx, &mut state, 21.0, vec![]);
        assert_eq!(cursor, CursorIcon::None, "they go once no failure stands");
    }

    #[test]
    fn a_pointer_resting_on_the_fullscreen_bar_asks_for_no_more_frames() {
        let mut state = fullscreen_state();
        let bar = player::fullscreen_bar(screen());
        let ctx = egui::Context::default();
        show_frame_at(&ctx, &mut state, 0.0, vec![Event::PointerMoved(bar.left_center() + egui::vec2(120.0, 0.0))]);
        // egui asks for a frame or two after a change of its own; what counts is that it stops.
        for time in [20.0, 20.1, 20.2, 20.3] {
            fullscreen_output(&ctx, &mut state, time, vec![]);
        }
        let output = fullscreen_output(&ctx, &mut state, 20.4, vec![]);
        let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(delay > std::time::Duration::from_secs(60), "another frame is due in {delay:?}");
    }

    #[test]
    fn a_click_on_the_picture_in_fullscreen_does_nothing() {
        let mut state = fullscreen_state();
        let ctx = egui::Context::default();
        let away = egui::pos2(100.0, 100.0);
        show_frame_at(&ctx, &mut state, 0.0, vec![Event::PointerMoved(away)]);
        show_frame_at(&ctx, &mut state, 5.0, vec![]);
        assert!(!state.is_playing());
        let button = |pressed| Event::PointerButton { pos: away, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        show_frame_at(&ctx, &mut state, 5.1, vec![button(true)]);
        show_frame_at(&ctx, &mut state, 5.2, vec![button(false)]);
        assert!(!state.is_playing());
    }

    #[test]
    fn the_fullscreen_activity_is_forgotten_after_leaving() {
        let mut state = fullscreen_state();
        let ctx = egui::Context::default();
        show_frame_at(&ctx, &mut state, 0.0, vec![]);
        assert!(state.ui.fullscreen_activity.is_some());
        state.ui.fullscreen = false;
        show_frame_at(&ctx, &mut state, 1.0, vec![]);
        assert_eq!(state.ui.fullscreen_activity, None);
    }

    #[test]
    fn the_fullscreen_ui_does_not_panic_or_ask_for_anything_at_any_size() {
        for (width, height) in [(1920.0, 1080.0), (800.0, 500.0), (100.0, 60.0)] {
            let mut state = fullscreen_state();
            let ctx = egui::Context::default();
            let mut requests = Vec::new();
            run_frame(&ctx, window_input(width, height), |ui| show(ui, &mut state, &mut requests, None));
            run_frame(&ctx, window_input(width, height), |ui| show(ui, &mut state, &mut requests, None));
            assert!(requests.is_empty());
        }
    }

    #[test]
    fn clicking_a_tab_switches_the_left_panel() {
        let mut state = state();
        let left = panels(egui::vec2(1280.0, 720.0)).left;
        let ctx = egui::Context::default();
        click(&ctx, &mut state, left_panel::rail_cell_center(left, 2));
        assert_eq!(state.ui.left_tab, crate::editor::LeftTab::Transitions);
        assert_eq!(state.picker.kind, crate::packages::PackageKind::Transition);
        click(&ctx, &mut state, left_panel::rail_cell_center(left, 3));
        assert_eq!(state.ui.left_tab, crate::editor::LeftTab::Effects);
        assert_eq!(state.effect_picker.kind, crate::packages::PackageKind::Effect);
        click(&ctx, &mut state, left_panel::rail_cell_center(left, 4));
        assert_eq!(state.ui.left_tab, crate::editor::LeftTab::Animations);
        click(&ctx, &mut state, left_panel::rail_cell_center(left, 5));
        assert_eq!(state.ui.left_tab, crate::editor::LeftTab::Stickers);
    }

    #[test]
    fn clicking_play_does_what_space_does() {
        let mut state = state();
        let center = panels(egui::vec2(1280.0, 720.0)).center;
        let at = egui::pos2(center.center().x, center.bottom() - 21.0);
        let ctx = egui::Context::default();
        click(&ctx, &mut state, at);
        assert!(state.is_playing());
        click(&ctx, &mut state, at);
        assert!(!state.is_playing());
    }

    #[test]
    fn stopping_in_a_frame_releases_the_visuals_in_that_same_frame() {
        let mut state = state();
        let ctx = egui::Context::default();
        let space = |pressed| vec![Event::Key { key: Key::Space, physical_key: Some(Key::Space), pressed, repeat: false, modifiers: Modifiers::NONE }];
        input_frame(&ctx, &mut state, space(true));
        input_frame(&ctx, &mut state, space(false));
        assert!(state.is_playing());
        assert!(state.visuals.borrow().is_paused(), "playing holds the visuals back");
        input_frame(&ctx, &mut state, space(true));
        assert!(!state.is_playing());
        assert!(!state.visuals.borrow().is_paused(), "no later frame may be needed to let them go");
    }

    fn timeline_panel_rect() -> egui::Rect {
        panels(egui::vec2(1280.0, 720.0)).timeline
    }

    #[test]
    fn the_header_buttons_toggle_the_lock_and_the_visibility_of_their_track() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![]);
        let lock = timeline_panel::header_button_center(timeline_panel_rect(), &state, 0, 2);
        click(&ctx, &mut state, lock);
        assert!(state.project().tracks[0].locked, "{:?}", state.status());
        let eye = timeline_panel::header_button_center(timeline_panel_rect(), &state, 0, 1);
        click(&ctx, &mut state, eye);
        assert!(state.project().tracks[0].hidden, "{:?}", state.status());
        click(&ctx, &mut state, lock);
        assert!(!state.project().tracks[0].locked);
    }

    #[test]
    fn a_right_click_on_a_track_header_opens_a_menu_that_deletes_the_track() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![]);
        let lock = timeline_panel::header_button_center(timeline_panel_rect(), &state, 0, 2);
        let at = egui::pos2(timeline_panel_rect().left() + 6.0, lock.y);
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
        for events in [vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![]] {
            input_frame(&ctx, &mut state, events);
        }
        assert!(egui::Popup::is_any_open(&ctx), "the menu opened");
        click(&ctx, &mut state, at + egui::vec2(30.0, 12.0));
        assert!(state.project().tracks.is_empty(), "{:?}", state.status());
    }

    fn right_click(ctx: &egui::Context, state: &mut EditorState, at: egui::Pos2) {
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
        for events in [vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![]] {
            input_frame(ctx, state, events);
        }
    }

    #[test]
    fn a_right_click_on_a_clip_selects_it_and_its_menu_deletes_it() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![]);
        state.select(None);
        let at = on_track(&state, state.project().tracks[0].clips[0].start.saturating_add(seconds(1)));
        right_click(&ctx, &mut state, at);
        assert_eq!(state.selection(), Some(ClipKey { track: 0, clip: 0 }));
        assert!(egui::Popup::is_any_open(&ctx), "the menu opened");
        // The menu is moved up to fit above the bottom of the window; Delete is its first item.
        let menu = ctx.memory(|memory| memory.areas().visible_layer_ids().into_iter().filter(|layer| layer.order == egui::Order::Foreground).find_map(|layer| memory.area_rect(layer.id))).expect("the menu area");
        click(&ctx, &mut state, egui::pos2(menu.left() + 30.0, menu.top() + 12.0));
        assert!(state.project().tracks[0].clips.is_empty(), "{:?}", state.status());
    }

    #[test]
    fn a_right_click_beside_the_clips_opens_no_menu() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![]);
        let end = state.project().tracks[0].clips.last().and_then(|clip| clip.end()).unwrap();
        let beside = on_track(&state, end.saturating_add(seconds(3)));
        right_click(&ctx, &mut state, beside);
        assert!(!egui::Popup::is_any_open(&ctx));
    }

    #[test]
    fn the_add_button_of_a_locked_track_does_nothing() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![]);
        state.toggle_track_locked(0);
        let plus = timeline_panel::header_button_center(timeline_panel_rect(), &state, 0, 0);
        assert!(click(&ctx, &mut state, plus).is_empty());
    }

    #[test]
    fn a_drag_on_a_locked_track_moves_nothing() {
        let mut state = state();
        let ctx = egui::Context::default();
        state.toggle_track_locked(0);
        let before = state.project().clone();
        let from = on_track(&state, seconds(2));
        input_frame(&ctx, &mut state, vec![]);
        input_frame(&ctx, &mut state, vec![Event::PointerMoved(from)]);
        input_frame(&ctx, &mut state, pointer_press(from));
        input_frame(&ctx, &mut state, vec![Event::PointerMoved(from + egui::vec2(120.0, 0.0))]);
        assert_eq!(state.drag, None, "no drag starts");
        assert_eq!(state.status(), &Status::Refused(Message::EditTrackLocked(crate::i18n::TrackLabel::Video(1))));
        input_frame(&ctx, &mut state, pointer_release(from + egui::vec2(120.0, 0.0)));
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn locking_the_selected_clips_track_makes_selection_locked_true() {
        let mut state = state();
        assert!(!state.selection_locked());
        state.toggle_track_locked(0);
        assert!(state.selection_locked());
    }

    #[test]
    fn clicking_the_fullscreen_button_asks_the_window() {
        let mut state = state();
        let center = panels(egui::vec2(1280.0, 720.0)).center;
        let requests = click(&egui::Context::default(), &mut state, egui::pos2(center.right() - 25.0, center.bottom() - 21.0));
        assert_eq!(requests, vec![UiRequest::ToggleFullscreen]);
    }

    #[test]
    fn a_release_commits_a_held_control() {
        let mut state = state();
        let ctx = egui::Context::default();
        state.live_gain(-6.0);
        let mut requests = Vec::new();
        run_frame(&ctx, window_input(1280.0, 720.0), |ui| show(ui, &mut state, &mut requests, None));
        assert!(!state.is_live(), "no button is down, so the edit is finished");
        assert_eq!(state.project().tracks[0].clips[0].gain_db, -6.0);
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0].gain_db, 0.0);
    }

    #[test]
    fn m_adds_a_marker_at_the_playhead_as_one_undo_step() {
        let mut state = state();
        state.set_playhead(Time::from_ticks(45_000));
        press(&mut state, Key::M, Modifiers::NONE);
        assert_eq!(state.project().markers, vec![engine::Marker::at(Time::from_ticks(45_000))]);
        press(&mut state, Key::M, Modifiers::SHIFT);
        assert_eq!(state.project().markers.len(), 1, "Shift+M is not M");
        press(&mut state, Key::Z, Modifiers::COMMAND);
        assert!(state.project().markers.is_empty());
    }

    #[test]
    fn file_shortcuts_become_requests_and_do_not_split() {
        let mut state = state();
        assert_eq!(press(&mut state, Key::S, Modifiers::COMMAND), vec![UiRequest::SaveProject]);
        assert_eq!(press(&mut state, Key::S, Modifiers::COMMAND | Modifiers::SHIFT), vec![UiRequest::SaveProjectAs]);
        assert_eq!(press(&mut state, Key::O, Modifiers::COMMAND), vec![UiRequest::OpenProject]);
        assert_eq!(state.project().tracks[0].clips.len(), 1, "Ctrl+S does not split");
    }

    #[test]
    fn the_plain_shortcuts_work() {
        let mut state = state();
        press(&mut state, Key::S, Modifiers::NONE);
        assert_eq!(state.project().tracks[0].clips.len(), 2, "S splits");
        press(&mut state, Key::Delete, Modifiers::NONE);
        assert_eq!(state.project().tracks[0].clips.len(), 1, "Delete deletes the selected half");
        press(&mut state, Key::Z, Modifiers::COMMAND);
        assert_eq!(state.project().tracks[0].clips.len(), 2, "Ctrl+Z undoes");
        press(&mut state, Key::Y, Modifiers::COMMAND);
        assert_eq!(state.project().tracks[0].clips.len(), 1, "Ctrl+Y redoes");
        press(&mut state, Key::Z, Modifiers::COMMAND);
        press(&mut state, Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(state.project().tracks[0].clips.len(), 1, "Ctrl+Shift+Z redoes");
    }

    #[test]
    fn a_shortcut_with_an_extra_modifier_does_nothing() {
        for modifiers in [Modifiers::SHIFT, Modifiers::ALT, Modifiers::COMMAND] {
            let mut state = state();
            let before = state.project().clone();
            press(&mut state, Key::S, modifiers);
            assert_eq!(state.project(), &before, "S with {modifiers:?}");
        }
        for modifiers in [Modifiers::SHIFT, Modifiers::ALT, Modifiers::COMMAND] {
            let mut state = state();
            let before = state.project().clone();
            press(&mut state, Key::Delete, modifiers);
            assert_eq!(state.project(), &before, "Delete with {modifiers:?}");
        }
    }

    #[test]
    fn undo_and_redo_need_exactly_their_modifiers() {
        let mut state = state();
        let with_clip = state.project().clone();
        press(&mut state, Key::Z, Modifiers::COMMAND | Modifiers::ALT);
        press(&mut state, Key::Y, Modifiers::COMMAND | Modifiers::SHIFT);
        press(&mut state, Key::Z, Modifiers::NONE);
        assert_eq!(state.project(), &with_clip, "nothing fired");
        press(&mut state, Key::Z, Modifiers::COMMAND);
        assert!(state.project().tracks[0].clips.is_empty());
        press(&mut state, Key::Y, Modifiers::COMMAND | Modifiers::ALT);
        assert!(state.project().tracks[0].clips.is_empty(), "Ctrl+Alt+Y does not redo");
    }

    #[test]
    fn space_toggles_and_a_held_key_does_not_toggle_again() {
        let mut state = state();
        let ctx = egui::Context::default();
        press_in(&ctx, &mut state, Key::Space, Modifiers::NONE, |_| {});
        assert!(state.is_playing());
        // Still down, so egui marks the second press as a repeat.
        press_in(&ctx, &mut state, Key::Space, Modifiers::NONE, |_| {});
        assert!(state.is_playing(), "a repeat is not a press");
        press(&mut state, Key::Space, Modifiers::NONE);
        assert!(!state.is_playing());
        press(&mut state, Key::Space, Modifiers::SHIFT);
        assert!(!state.is_playing(), "Shift+Space does nothing");
    }

    #[test]
    fn escape_cancels_a_drag_without_an_edit() {
        let mut state = state();
        let before = state.project().clone();
        state.drag = Some(ClipDrag { key: ClipKey { track: 0, clip: 0 }, kind: DragKind::Move, grab_offset: Time::ZERO });
        press(&mut state, Key::Escape, Modifiers::NONE);
        assert_eq!(state.drag, None);
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn selecting_a_clip_with_an_out_of_range_gain_makes_no_edit() {
        let mut project = EditorState::default().project().clone();
        project.tracks.push(engine::Track { origin: Default::default(), kind: TrackKind::Video, clips: vec![crate::editor::new_clip("a.mp4", Time::ZERO, seconds(5))], transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
        project.tracks[0].clips[0].gain_db = -80.0;
        let mut state = EditorState::new(project);
        state.select(Some(ClipKey { track: 0, clip: 0 }));
        let ctx = egui::Context::default();
        let mut requests = Vec::new();
        for _ in 0..3 {
            run_frame(&ctx, window_input(1280.0, 720.0), |ui| show(ui, &mut state, &mut requests, None));
        }
        assert!(!state.is_dirty());
        assert!(!state.can_undo());
        assert_eq!(state.project().tracks[0].clips[0].gain_db, -80.0);
    }

    #[test]
    fn the_status_tooltip_holds_every_message_in_full() {
        let mut state = state();
        state.set_language(Language::from_code("vi").unwrap());
        state.report_refused(Message::Technical("too long to fit".to_owned()));
        state.set_preview_error(Some("preview broke".to_owned()));
        state.set_no_sound(Some("no device".to_owned()));
        let summary = status_summary(&state);
        for part in ["Từ chối: too long to fit", "Xem trước: preview broke", "Không có tiếng: no device"] {
            assert!(summary.contains(part), "{summary}");
        }
        assert!(status_summary(&EditorState::default()).is_empty());
    }

    #[test]
    fn what_is_on_the_status_line_follows_a_language_change() {
        let mut state = state();
        state.report_refused(Message::Technical("too long".to_owned()));
        assert!(status_summary(&state).contains("Refused: too long"), "the default language");
        state.set_language(Language::from_code("vi").unwrap());
        assert!(status_summary(&state).contains("Từ chối: too long"));
        state.set_language(Language::ENGLISH);
        assert!(status_summary(&state).contains("Refused: too long"));
    }

    #[test]
    fn the_whole_ui_draws_in_every_language_at_the_narrow_size() {
        for language in Language::all() {
            let mut state = state();
            state.set_language(language);
            let ctx = egui::Context::default();
            let mut requests = Vec::new();
            run_frame(&ctx, window_input(800.0, 500.0), |ui| show(ui, &mut state, &mut requests, None));
            run_frame(&ctx, window_input(800.0, 500.0), |ui| show(ui, &mut state, &mut requests, None));
            assert!(requests.is_empty());
        }
    }

    #[test]
    fn a_media_tile_adds_one_clip_on_a_double_click_only() {
        let mut state = state();
        state.library.add(crate::media::MediaItem { source: "b.mp4".to_owned(), name: "b.mp4".to_owned(), kind: crate::media::MediaKind::Video, duration: Some(seconds(2)), estimated: false });
        let left = panels(egui::vec2(1280.0, 720.0)).left;
        let at = egui::pos2(left.left() + 40.0 + 68.0, left.top() + 200.0);
        let clips = |state: &EditorState| state.project().tracks.iter().map(|track| track.clips.len()).sum::<usize>();
        let ctx = egui::Context::default();
        click(&ctx, &mut state, at);
        assert_eq!(clips(&state), 1, "a single click adds nothing");
        click(&ctx, &mut state, at);
        assert_eq!(clips(&state), 2, "the double click adds the file");
        let tracks = state.project().tracks.len();
        click(&ctx, &mut state, at);
        assert_eq!(clips(&state), 2, "the third click of a triple click adds nothing more");
        assert_eq!(state.project().tracks.len(), tracks, "and no spare track");
    }

    #[test]
    fn escape_leaves_fullscreen_only_when_nothing_is_held() {
        let mut state = state();
        assert!(press(&mut state, Key::Escape, Modifiers::NONE).is_empty(), "not fullscreen");
        state.ui.fullscreen = true;
        assert_eq!(press(&mut state, Key::Escape, Modifiers::NONE), vec![UiRequest::ToggleFullscreen]);
        state.drag = Some(ClipDrag { key: ClipKey { track: 0, clip: 0 }, kind: DragKind::Move, grab_offset: Time::ZERO });
        assert!(press(&mut state, Key::Escape, Modifiers::NONE).is_empty(), "Escape cancels the drag first");
        assert_eq!(state.drag, None);
    }

    #[test]
    fn escape_ends_picking_an_object_before_it_leaves_fullscreen() {
        let mut state = state();
        let key = ClipKey { track: 0, clip: 0 };
        state.toggle_track_pick(key);
        state.ui.fullscreen = true;
        assert!(press(&mut state, Key::Escape, Modifiers::NONE).is_empty(), "Escape ends the pick first");
        assert_eq!(state.track_pick(), None);
        assert_eq!(press(&mut state, Key::Escape, Modifiers::NONE), vec![UiRequest::ToggleFullscreen]);
    }

    #[test]
    fn f11_toggles_fullscreen_unless_something_is_held() {
        let mut state = state();
        assert_eq!(press(&mut state, Key::F11, Modifiers::NONE), vec![UiRequest::ToggleFullscreen]);
        state.live_gain(-6.0);
        assert!(press(&mut state, Key::F11, Modifiers::NONE).is_empty());
    }

    /// A press held for two frames, so egui marks the second as a repeat.
    fn press_twice(state: &mut EditorState, key: Key) -> (Vec<UiRequest>, Vec<UiRequest>) {
        let ctx = egui::Context::default();
        let first = press_in(&ctx, state, key, Modifiers::NONE, |_| {});
        let second = press_in(&ctx, state, key, Modifiers::NONE, |_| {});
        (first, second)
    }

    #[test]
    fn holding_f11_toggles_fullscreen_once() {
        let mut state = state();
        let (first, second) = press_twice(&mut state, Key::F11);
        assert_eq!(first, vec![UiRequest::ToggleFullscreen]);
        assert!(second.is_empty(), "a repeat is not a press");
    }

    #[test]
    fn holding_escape_cancels_the_hold_and_stays_fullscreen() {
        let mut state = state();
        state.ui.fullscreen = true;
        state.live_gain(-6.0);
        let (first, second) = press_twice(&mut state, Key::Escape);
        assert!(state.hold_cancelled());
        assert!(first.is_empty() && second.is_empty(), "the repeat must not go on to leave fullscreen");
    }

    #[test]
    fn holding_escape_in_fullscreen_asks_to_leave_once() {
        let mut state = state();
        state.ui.fullscreen = true;
        let (first, second) = press_twice(&mut state, Key::Escape);
        assert_eq!(first, vec![UiRequest::ToggleFullscreen]);
        assert!(second.is_empty());
    }

    /// egui takes the focus from a text edit on Escape before the frame runs, so the shortcut is
    /// not hidden by the text edit that had it.
    #[test]
    fn escape_cancels_a_hold_while_a_text_edit_has_the_focus() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let edit_id = egui::Id::unique("hold-edit");
        for _ in 0..2 {
            run_frame(&ctx, egui::RawInput::default(), |ui| {
                ui.add(egui::TextEdit::singleline(&mut text).id(edit_id)).request_focus();
            });
        }
        assert!(ctx.text_edit_focused(), "the test must really focus a text edit");
        let mut state = state();
        state.live_gain(-6.0);
        let escape = Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let mut requests = Vec::new();
        run_frame(&ctx, egui::RawInput { events: vec![escape], ..Default::default() }, |ui| {
            handle_shortcuts(ui.ctx(), &mut state, &mut requests);
            ui.add(egui::TextEdit::singleline(&mut text).id(edit_id));
        });
        assert!(!state.is_live(), "Escape cancels the hold");
        assert!(state.hold_cancelled());
        assert_eq!(state.project().tracks[0].clips[0].gain_db, 0.0);
    }

    fn pointer_press(at: egui::Pos2) -> Vec<Event> {
        vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]
    }

    /// One whole-UI frame with `events`.
    fn input_frame(ctx: &egui::Context, state: &mut EditorState, events: Vec<Event>) {
        let mut requests = Vec::new();
        run_frame(ctx, egui::RawInput { events, ..window_input(1280.0, 720.0) }, |ui| show(ui, state, &mut requests, None));
    }

    fn pointer_release(at: egui::Pos2) -> Vec<Event> {
        vec![Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]
    }

    /// The screen position of `time` inside the only track.
    fn on_track(state: &EditorState, time: Time) -> egui::Pos2 {
        let origin = timeline_panel::tracks_origin(panels(egui::vec2(1280.0, 720.0)).timeline);
        origin + egui::vec2(state.view.time_to_x(time) as f32, state.view.track_top(0, &[engine::TrackKind::Video]) as f32 + 30.0)
    }

    /// The screen position of `time` on the ruler.
    fn on_ruler(state: &EditorState, time: Time) -> egui::Pos2 {
        egui::pos2(on_track(state, time).x, timeline_panel::tracks_origin(timeline_panel_rect()).y - 8.0)
    }

    #[test]
    fn a_marker_on_the_ruler_moves_by_drag_in_one_step_and_a_click_goes_to_it() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![]);
        state.set_playhead(seconds(1));
        state.add_marker_at_playhead();
        state.set_playhead(Time::ZERO);
        let (from, to) = (on_ruler(&state, seconds(1)), on_ruler(&state, seconds(3)));
        for events in [vec![Event::PointerMoved(from)], pointer_press(from), vec![Event::PointerMoved(from + egui::vec2(20.0, 0.0))], vec![Event::PointerMoved(to)], vec![Event::PointerMoved(to)], pointer_release(to), vec![]] {
            input_frame(&ctx, &mut state, events);
        }
        let moved = state.project().markers[0].at;
        assert!(moved.ticks().abs_diff(seconds(3).ticks()) < 9000, "{moved}");
        assert_eq!(state.playhead(), Time::ZERO, "a held marker does not move the playhead");
        state.undo();
        assert_eq!(state.project().markers[0].at, seconds(1), "one step");
        let marker = on_ruler(&state, seconds(1));
        click(&ctx, &mut state, marker);
        assert_eq!(state.playhead(), seconds(1), "a click goes to the marker");
    }

    /// Presses on the clip at 2 s and moves away, leaving a timeline drag in progress.
    fn start_clip_drag(ctx: &egui::Context, state: &mut EditorState) {
        let from = on_track(state, seconds(2));
        input_frame(ctx, state, vec![]);
        input_frame(ctx, state, vec![Event::PointerMoved(from)]);
        input_frame(ctx, state, pointer_press(from));
        input_frame(ctx, state, vec![Event::PointerMoved(from + egui::vec2(120.0, 0.0))]);
        input_frame(ctx, state, vec![Event::PointerMoved(from + egui::vec2(240.0, 0.0))]);
        assert!(state.drag.is_some(), "the test must really start a drag");
    }

    #[test]
    fn losing_the_focus_during_a_drag_moves_nothing_and_adds_no_undo_step() {
        let mut state = state();
        let ctx = egui::Context::default();
        let before = state.project().clone();
        start_clip_drag(&ctx, &mut state);
        focus_lost(&ctx, &mut state);
        input_frame(&ctx, &mut state, vec![]);
        assert_eq!(state.drag, None);
        assert_eq!(state.project(), &before, "the clip stays where it was");
        // The release can still arrive after the window lost the focus.
        let late = on_track(&state, seconds(4));
        input_frame(&ctx, &mut state, pointer_release(late));
        assert_eq!(state.project(), &before, "a late release drops nothing");
        state.undo();
        assert!(state.project().tracks[0].clips.is_empty(), "the next undo step is still adding the clip");
    }

    #[test]
    fn losing_the_focus_during_a_live_edit_restores_the_value() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, pointer_press(egui::pos2(5.0, 5.0)));
        state.live_gain(-6.0);
        input_frame(&ctx, &mut state, vec![]);
        assert!(state.is_live(), "the button is still down");
        focus_lost(&ctx, &mut state);
        input_frame(&ctx, &mut state, vec![]);
        assert!(!state.is_live());
        assert_eq!(state.project().tracks[0].clips[0].gain_db, 0.0);
        assert!(!state.hold_cancelled(), "egui no longer has a button down, so nothing stays cancelled");
    }

    #[test]
    fn a_press_without_a_move_and_a_lost_focus_fires_no_click() {
        let mut state = state();
        let ctx = egui::Context::default();
        let center = panels(egui::vec2(1280.0, 720.0)).center;
        let at = egui::pos2(center.center().x, center.bottom() - 21.0);
        input_frame(&ctx, &mut state, vec![]);
        input_frame(&ctx, &mut state, vec![Event::PointerMoved(at)]);
        input_frame(&ctx, &mut state, pointer_press(at));
        focus_lost(&ctx, &mut state);
        input_frame(&ctx, &mut state, vec![]);
        assert!(!state.is_playing(), "the play button was not clicked");
        input_frame(&ctx, &mut state, pointer_release(at));
        assert!(!state.is_playing(), "a release after the focus came back is no click either");
    }

    #[test]
    fn after_the_focus_returns_the_next_drag_works_and_edits_are_not_blocked() {
        let mut state = state();
        let ctx = egui::Context::default();
        start_clip_drag(&ctx, &mut state);
        focus_lost(&ctx, &mut state);
        input_frame(&ctx, &mut state, vec![]);
        assert!(!state.is_holding());
        press(&mut state, Key::S, Modifiers::NONE);
        assert_ne!(state.status(), &Status::Info(Message::FinishDragFirst), "edits are not blocked by the lost drag");
        state.undo();
        input_frame(&ctx, &mut state, vec![]);

        start_clip_drag(&ctx, &mut state);
        let to = on_track(&state, seconds(2)) + egui::vec2(240.0, 0.0);
        input_frame(&ctx, &mut state, pointer_release(to));
        assert_eq!(state.drag, None);
        assert!(state.project().tracks[0].clips[0].start > Time::ZERO, "the next drag moved the clip");
    }

    #[test]
    fn losing_the_focus_with_no_button_down_keeps_the_pointer_position() {
        let mut state = state();
        let ctx = egui::Context::default();
        input_frame(&ctx, &mut state, vec![Event::PointerMoved(egui::pos2(5.0, 5.0))]);
        focus_lost(&ctx, &mut state);
        assert_eq!(ctx.input(|input| input.pointer.latest_pos()), Some(egui::pos2(5.0, 5.0)));
    }

    #[test]
    fn a_release_ends_a_cancelled_hold() {
        let mut state = state();
        state.live_gain(-6.0);
        press(&mut state, Key::Escape, Modifiers::NONE);
        assert!(state.hold_cancelled());
        let mut requests = Vec::new();
        run_frame(&egui::Context::default(), window_input(1280.0, 720.0), |ui| show(ui, &mut state, &mut requests, None));
        assert!(!state.hold_cancelled());
    }

    #[test]
    fn a_focused_button_does_not_block_shortcuts_but_a_text_edit_does() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let edit_id = egui::Id::unique("edit");
        let mut state = state();

        // Frame 1 focuses a button, frame 2 presses S.
        run_frame(&ctx, egui::RawInput::default(), |ui| {
            ui.button("Focus me").request_focus();
        });
        run_frame(&ctx, egui::RawInput::default(), |ui| {
            let _ = ui.button("Focus me");
        });
        assert!(ctx.egui_wants_keyboard_input() && !ctx.text_edit_focused(), "the test must really focus a button");
        press_in(&ctx, &mut state, Key::S, Modifiers::NONE, |_| {});
        assert_eq!(state.project().tracks[0].clips.len(), 2, "S still splits with a button focused");

        let mut state = self::state();
        run_frame(&ctx, egui::RawInput::default(), |ui| {
            let response = ui.add(egui::TextEdit::singleline(&mut text).id(edit_id));
            response.request_focus();
        });
        run_frame(&ctx, egui::RawInput::default(), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(edit_id));
        });
        assert!(ctx.text_edit_focused(), "the test must really focus a text edit");
        press_in(&ctx, &mut state, Key::S, Modifiers::NONE, |_| {});
        assert_eq!(state.project().tracks[0].clips.len(), 1, "S types into the text edit instead of splitting");
    }

    fn window_commands(requests: &[UiRequest]) -> Vec<(Option<u64>, WindowCommand)> {
        requests.iter().filter_map(|request| if let UiRequest::Window { window, command } = request { Some((*window, *command)) } else { None }).collect()
    }

    /// The bar a pass of `pass` marks for Windows, after a frame to lay it out.
    fn caption_hits(state: &mut EditorState, pass: Pass, raw: impl Fn() -> egui::RawInput) -> Option<crate::frame_hit::CaptionHits> {
        let ctx = egui::Context::default();
        let mut requests = Vec::new();
        let mut hits = None;
        for _ in 0..2 {
            run_frame(&ctx, raw(), |ui| {
                show_pass(ui, state, &mut requests, None, pass);
                hits = window_frame::take_hits(ui.ctx());
            });
        }
        hits
    }

    /// What Windows makes of `at` on a maximised window, which has no resize edges in the way.
    fn hit_at(hits: &crate::frame_hit::CaptionHits, size: egui::Vec2, at: egui::Pos2) -> crate::frame_hit::Hit {
        crate::frame_hit::hit_test(at, size, true, 5.0, 16.0, Some(hits))
    }

    #[test]
    fn the_empty_top_bar_moves_the_window_and_its_controls_keep_their_presses() {
        use crate::frame_hit::Hit;
        let hits = caption_hits(&mut state(), Pass::MAIN, || window_input(1280.0, 720.0)).expect("the top bar is marked");
        let top = bands(window()).top_bar;
        let y = top.center().y;
        assert_eq!(hit_at(&hits, window(), top.center()), Hit::Caption, "over the project name too");
        assert_eq!(hit_at(&hits, window(), egui::pos2(30.0, y)), Hit::Client, "the file menu");
        assert_eq!(hit_at(&hits, window(), egui::pos2(top.right() - 22.0, y)), Hit::Client, "the close button");
        assert_eq!(hit_at(&hits, window(), egui::pos2(top.right() - 110.0, y)), Hit::Client, "the minimise button");
        assert_eq!(hit_at(&hits, window(), egui::pos2(top.right() - 66.0, y)), Hit::MaximizeButton, "Windows shows its snap layouts there");
        assert_eq!(hit_at(&hits, window(), egui::pos2(640.0, 400.0)), Hit::Client, "the panels");
    }

    #[test]
    fn the_fullscreen_player_marks_no_bar() {
        assert_eq!(caption_hits(&mut fullscreen_state(), Pass::MAIN, || window_input(1280.0, 720.0)), None);
    }

    #[test]
    fn the_bar_is_marked_in_physical_pixels() {
        let raw = || {
            let mut raw = window_input(640.0, 360.0);
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(2.0);
            raw
        };
        let hits = caption_hits(&mut state(), Pass::MAIN, raw).unwrap();
        assert_eq!(hits.caption.width(), 1280.0, "640 points at two pixels each");
    }

    #[test]
    fn the_caption_buttons_minimise_maximise_and_close_the_main_window() {
        let top = bands(window()).top_bar;
        let y = top.center().y;
        let right = top.right();
        for (x, command) in [(right - 22.0, WindowCommand::Close), (right - 66.0, WindowCommand::ToggleMaximize), (right - 110.0, WindowCommand::Minimize)] {
            let requests = click(&egui::Context::default(), &mut state(), egui::pos2(x, y));
            assert_eq!(window_commands(&requests), vec![(None, command)]);
        }
    }

    #[test]
    fn the_floating_bar_moves_its_window_and_closes_it() {
        use crate::dock::Tab;
        let (mut state, id) = torn_off(Tab::Inspector);
        let ctx = egui::Context::default();
        let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let viewport_id = egui::ViewportId::from_hash_of(id);
        let raw = || {
            let mut raw = egui::RawInput { viewport_id, ..window_input(640.0, 420.0) };
            raw.viewports.insert(viewport_id, egui::ViewportInfo::default());
            raw
        };
        let hits = caption_hits(&mut state, Pass { window: Some(id), ..Pass::MAIN }, raw).expect("the floating bar is marked");
        let size = egui::vec2(640.0, 420.0);
        let y = FLOATING_BAR_HEIGHT / 2.0;
        assert_eq!(hit_at(&hits, size, egui::pos2(400.0, y)), crate::frame_hit::Hit::Caption, "the bar moves its window");
        assert_eq!(hit_at(&hits, size, egui::pos2(640.0 - 22.0, y)), crate::frame_hit::Hit::Client, "the close button");
        assert_eq!(hit_at(&hits, size, egui::pos2(640.0 - 66.0, y)), crate::frame_hit::Hit::MaximizeButton);
        let close = egui::pos2(640.0 - 22.0, FLOATING_BAR_HEIGHT / 2.0);
        let mut requests = Vec::new();
        for events in [vec![Event::PointerMoved(close)], vec![button(close, true)], vec![button(close, false)]] {
            requests.extend(floating_frame(&ctx, &mut state, id, events));
        }
        assert_eq!(window_commands(&requests), vec![(Some(id), WindowCommand::Close)]);
    }

    /// The button `button` of the header of the stack whose active tab is `tab`, as drawn.
    fn header_button(state: &EditorState, tab: crate::dock::Tab, button: dock_area::HeaderButton) -> Option<Rect> {
        let bar = crate::dock::tab_bar_rect(&state.ui.dock.state, tab)?;
        dock_area::header_buttons(bar, tab.closable()).into_iter().find(|(kind, _)| *kind == button).map(|(_, rect)| rect)
    }

    #[test]
    fn the_header_buttons_unpin_and_close_their_panel() {
        use crate::dock::{Tab, TabPlace};
        use dock_area::HeaderButton;
        let mut state = state();
        let ctx = egui::Context::default();
        show_frame(&ctx, &mut state, vec![]);
        assert!(header_button(&state, Tab::Player, HeaderButton::Close).is_none(), "the player has no close button");
        let pin = header_button(&state, Tab::Inspector, HeaderButton::Pin).expect("drawn");
        let requests = click(&ctx, &mut state, pin.center());
        assert_eq!(state.ui.dock.place_of(Tab::Inspector), Some(TabPlace::AutoHidden));
        assert!(requests.contains(&UiRequest::SaveDockLayout), "{requests:?}");
        show_frame(&ctx, &mut state, vec![]);
        let close = header_button(&state, Tab::Timeline, HeaderButton::Close).expect("drawn");
        click(&ctx, &mut state, close.center());
        assert!(!state.ui.dock.is_open(Tab::Timeline));
        show_frame(&ctx, &mut state, vec![]);
        let pin = header_button(&state, Tab::Player, HeaderButton::Pin).expect("drawn");
        click(&ctx, &mut state, pin.center());
        assert_eq!(state.ui.dock.place_of(Tab::Player), Some(TabPlace::AutoHidden), "the player auto-hides");
        assert!(state.ui.dock.is_open(Tab::Player));
    }

    /// Opens the menu of `tab`'s header and clicks its last item.
    fn header_menu_last_item(ctx: &egui::Context, state: &mut EditorState, tab: crate::dock::Tab) {
        show_frame(ctx, state, vec![]);
        let menu = header_button(state, tab, dock_area::HeaderButton::Menu).expect("drawn");
        click(ctx, state, menu.center());
        show_frame(ctx, state, vec![]);
        assert!(egui::Popup::is_id_open(ctx, dock_area::header_menu_id(tab)), "the menu opened");
        let area = ctx.memory(|memory| memory.area_rect(dock_area::header_menu_id(tab))).expect("the menu is drawn");
        click(ctx, state, egui::pos2(area.center().x, area.bottom() - 10.0));
    }

    #[test]
    fn the_header_menu_closes_a_panel_but_never_the_player() {
        use crate::dock::{Tab, TabPlace};
        let mut state = state();
        let ctx = egui::Context::default();
        header_menu_last_item(&ctx, &mut state, Tab::Library);
        assert!(!state.ui.dock.is_open(Tab::Library), "Close is the last item");
        // The player's menu ends with Auto Hide: it has no Close.
        header_menu_last_item(&ctx, &mut state, Tab::Player);
        assert_eq!(state.ui.dock.place_of(Tab::Player), Some(TabPlace::AutoHidden));
        assert!(!state.ui.dock.close(Tab::Player) && state.ui.dock.is_open(Tab::Player));
    }

    #[test]
    fn escape_hides_the_auto_hidden_panel_shown() {
        use crate::dock::Tab;
        let mut state = state();
        let ctx = egui::Context::default();
        state.ui.dock.auto_hide(Tab::Library);
        show_frame(&ctx, &mut state, vec![]);
        let tab = ctx.read_response(dock_area::strip_tab_id(Tab::Library)).expect("drawn").rect;
        click(&ctx, &mut state, tab.center());
        assert!(state.ui.dock.auto_hide_open.is_some());
        show_frame(&ctx, &mut state, vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(state.ui.dock.auto_hide_open.is_none(), "Esc hides it");
    }

    #[test]
    fn hovering_a_strip_tab_does_not_slide_its_panel_out() {
        use crate::dock::Tab;
        let mut state = state();
        let ctx = egui::Context::default();
        state.ui.dock.auto_hide(Tab::Library);
        show_frame(&ctx, &mut state, vec![]);
        assert!(drawn_rects(&state).left == Rect::NOTHING, "hidden");
        let tab = ctx.read_response(dock_area::strip_tab_id(Tab::Library)).expect("the strip tab is drawn").rect;
        assert!(tab.left() < 12.0 && tab.width() <= dock_area::STRIP, "on the left edge: {tab:?}");
        show_frame(&ctx, &mut state, vec![Event::PointerMoved(tab.center())]);
        show_frame(&ctx, &mut state, vec![]);
        assert!(state.ui.dock.auto_hide_open.is_none(), "only a click opens it");
        assert!(drawn_rects(&state).left == Rect::NOTHING, "still hidden");
    }

    #[test]
    fn a_clicked_strip_tab_stays_out_until_a_press_outside_and_pins_back() {
        use crate::dock::Tab;
        let mut state = state();
        let ctx = egui::Context::default();
        state.ui.dock.auto_hide(Tab::Inspector);
        show_frame(&ctx, &mut state, vec![]);
        let tab = ctx.read_response(dock_area::strip_tab_id(Tab::Inspector)).expect("drawn").rect;
        click(&ctx, &mut state, tab.center());
        assert_eq!(state.ui.dock.auto_hide_open.map(|open| open.focused), Some(true));
        show_frame(&ctx, &mut state, vec![Event::PointerMoved(egui::pos2(300.0, 300.0))]);
        assert!(state.ui.dock.auto_hide_open.is_some(), "clicked: it stays while the pointer is away");
        click(&ctx, &mut state, egui::pos2(300.0, 300.0));
        assert!(state.ui.dock.auto_hide_open.is_none(), "a press outside hides it");
        // A second click on its strip tab hides it too.
        click(&ctx, &mut state, tab.center());
        assert!(state.ui.dock.auto_hide_open.is_some());
        click(&ctx, &mut state, tab.center());
        assert!(state.ui.dock.auto_hide_open.is_none(), "a second click hides it");
        // Out again, its pin docks it where it was.
        click(&ctx, &mut state, tab.center());
        // Until it slid all the way out.
        for _ in 0..30 {
            show_frame(&ctx, &mut state, vec![]);
        }
        let out = state.ui.dock.auto_hide_open.and_then(|open| open.rect).expect("out");
        let bar = Rect::from_min_size(out.min, egui::vec2(out.width(), 24.0));
        let pin = dock_area::header_buttons(bar, true).into_iter().find(|(kind, _)| *kind == dock_area::HeaderButton::Pin).unwrap().1;
        click(&ctx, &mut state, pin.center());
        assert!(state.ui.dock.state.find_tab(&Tab::Inspector).is_some(), "pinned back");
        show_frame(&ctx, &mut state, vec![]);
        let start = crate::dock::DockLayout::default().shape();
        assert_eq!(state.ui.dock.shape()["main"], start["main"], "where it was");
    }

    #[test]
    fn the_layout_menu_counts_auto_hidden_panels_and_reset_clears_them() {
        use crate::dock::Tab;
        let mut state = state();
        let mut requests = Vec::new();
        state.ui.dock.auto_hide(Tab::Timeline);
        assert!(state.ui.dock.is_open(Tab::Timeline), "checked in the layout menu");
        dock_area::toggle(&mut state, &mut requests, Tab::Timeline);
        assert!(!state.ui.dock.is_open(Tab::Timeline));
        state.ui.dock.auto_hide(Tab::Library);
        dock_area::reset(&mut state, &mut requests);
        assert!(state.ui.dock.auto_hidden.is_empty());
    }
}
