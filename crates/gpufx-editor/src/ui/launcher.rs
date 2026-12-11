//! The launcher: what the editor window shows when no project is open (see
//! `docs/plans/spec-launcher-vi.md`). A column of actions on the left; on the right the projects
//! opened lately, as a grid of cards or a list of rows, or the installed templates. It only draws
//! and asks; the window session does the work.

use std::collections::HashMap;
use std::path::PathBuf;

use super::{theme, UiRequest};
use crate::editor::EditorState;
use crate::i18n::{Language, Message};
use crate::launcher::{custom_frame, FRAME_CHOICES};
use crate::recent::{key, ProjectInfo, RecentEntry};
use egui::{Align, CornerRadius, Layout, Rect, Sense, Stroke, StrokeKind, Vec2};

const LEFT_WIDTH: f32 = 210.0;
const CARD_WIDTH: f32 = 220.0;
const CARD_PICTURE_HEIGHT: f32 = 124.0;
const CARD_SIZE: Vec2 = Vec2::new(CARD_WIDTH, CARD_PICTURE_HEIGHT + 70.0);
const CARD_GAP: f32 = 12.0;
const ROW_HEIGHT: f32 = 62.0;
const ROW_PICTURE: Vec2 = Vec2::new(96.0, 54.0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LauncherTab {
    #[default]
    Projects,
    Templates,
}

/// What the launcher remembers between frames.
#[derive(Debug, Clone, Default)]
pub struct LauncherUi {
    pub tab: LauncherTab,
    pub search: String,
    /// The New project dialog, while it is up.
    pub new_project: Option<NewProjectDialog>,
    /// The projects picked with Ctrl or Shift, by path.
    pub selected: Vec<PathBuf>,
    /// The project a Shift click picks from.
    anchor: Option<PathBuf>,
    /// The Rename dialog, while it is up.
    pub rename: Option<RenameDialog>,
    /// The projects the Delete dialog asks about, while it is up.
    pub confirm_delete: Option<Vec<PathBuf>>,
    /// The projects the user agreed to delete, for the window to take ([`UiRequest::TrashConfirmed`]).
    pub trash: Vec<PathBuf>,
    thumbnails: Thumbnails,
}

/// The thumbnails read so far, by the key of the project's path; `None` when there is none.
#[derive(Clone, Default)]
struct Thumbnails(HashMap<String, Option<egui::TextureHandle>>);

impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thumbnails({})", self.0.len())
    }
}

impl LauncherUi {
    /// Forgets what is kept for the projects of `keys` (see [`crate::recent::key`]): they left the
    /// history or moved.
    pub fn forget(&mut self, keys: &[String]) {
        self.selected.retain(|path| !keys.contains(&key(path)));
        if self.anchor.as_ref().is_some_and(|anchor| keys.contains(&key(anchor))) {
            self.anchor = None;
        }
        for gone in keys {
            self.thumbnails.0.remove(gone);
        }
    }

    fn is_selected(&self, entry: &RecentEntry) -> bool {
        let wanted = key(&entry.path);
        self.selected.iter().any(|path| key(path) == wanted)
    }

    /// A click on `clicked` with Ctrl toggles it, with Shift picks everything from the anchor to
    /// it in the order shown (`shown`). Returns false for a plain click, which opens.
    fn pick(&mut self, shown: &[&RecentEntry], clicked: usize, ctrl: bool, shift: bool) -> bool {
        let path = shown[clicked].path.clone();
        if shift {
            let from = self.anchor.as_ref().and_then(|anchor| shown.iter().position(|entry| key(&entry.path) == key(anchor))).unwrap_or(clicked);
            let (low, high) = (from.min(clicked), from.max(clicked));
            self.selected = shown[low..=high].iter().map(|entry| entry.path.clone()).collect();
            return true;
        }
        if ctrl {
            if self.is_selected(shown[clicked]) {
                self.selected.retain(|known| key(known) != key(&path));
            } else {
                self.selected.push(path.clone());
            }
            self.anchor = Some(path);
            return true;
        }
        self.selected.clear();
        self.anchor = Some(path);
        false
    }
}

/// The Rename dialog: the project, by its index in the history, and the name typed.
#[derive(Debug, Clone)]
pub struct RenameDialog {
    pub index: usize,
    pub name: String,
}

/// The choices of the New project dialog.
#[derive(Debug, Clone)]
pub struct NewProjectDialog {
    /// An index of [`FRAME_CHOICES`], or `None` for a custom size.
    pub choice: Option<usize>,
    pub width: u32,
    pub height: u32,
}

impl Default for NewProjectDialog {
    fn default() -> Self {
        Self { choice: Some(0), width: 1920, height: 1080 }
    }
}

impl NewProjectDialog {
    /// The frame the project gets.
    pub fn frame(&self) -> (u32, u32) {
        match self.choice.and_then(|index| FRAME_CHOICES.get(index)) {
            Some(&(_, width, height)) => (width, height),
            None => custom_frame(self.width, self.height),
        }
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The frame as a ratio (`9:16`) when it reduces to a short one, else as a size (`1000×999`).
pub fn frame_text(width: u32, height: u32) -> String {
    let divisor = gcd(width, height).max(1);
    let (w, h) = (width / divisor, height / divisor);
    if w <= 32 && h <= 32 { format!("{w}:{h}") } else { format!("{width}×{height}") }
}

/// `512 B`, `4.0 KB`, `12.3 MB`, `1.50 GB`.
pub fn size_text(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.1} KB", value / KB)
    } else if value < KB * KB * KB {
        format!("{:.1} MB", value / KB / KB)
    } else {
        format!("{:.2} GB", value / KB / KB / KB)
    }
}

/// The line of a card under the name: frame, length and size on disk.
pub fn details_text(info: &ProjectInfo) -> String {
    let length = crate::timecode::format_duration(engine::Time::from_ticks((info.duration_ms as i64).saturating_mul(engine::TICKS_PER_SECOND) / 1000));
    format!("{} · {length} · {}", frame_text(info.width, info.height), size_text(info.size_bytes))
}

pub fn show(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, CornerRadius::ZERO, theme::background());
    let left = Rect::from_min_max(rect.min, egui::pos2(rect.left() + LEFT_WIDTH, rect.bottom()));
    let main = Rect::from_min_max(egui::pos2(left.right(), rect.top()), rect.max);
    ui.painter().rect_filled(left, CornerRadius::ZERO, theme::panel());
    let language = state.language();
    let busy = state.is_exporting();
    ui.scope_builder(egui::UiBuilder::new().max_rect(left.shrink(12.0)), |ui| left_column(ui, state, language, busy, requests));
    ui.scope_builder(egui::UiBuilder::new().max_rect(main.shrink(16.0)), |ui| main_area(ui, state, language, requests));
    let ctx = ui.ctx().clone();
    if state.ui.launcher.as_ref().is_some_and(|launcher| launcher.new_project.is_some()) {
        new_project_dialog(&ctx, state, language, requests);
    }
    rename_dialog(&ctx, state, language, requests);
    delete_dialog(&ctx, state, language, requests);
}

/// Shows the Templates tab, reading the installed packs when nothing was read yet.
fn to_templates(state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    if let Some(launcher) = state.ui.launcher.as_mut() {
        launcher.tab = LauncherTab::Templates;
    }
    if state.ui.packages.packs.is_empty() && !state.ui.packages.reading {
        requests.push(UiRequest::RefreshPacks);
    }
}

fn left_column(ui: &mut egui::Ui, state: &mut EditorState, language: Language, busy: bool, requests: &mut Vec<UiRequest>) {
    let width = ui.available_width();
    let wide = |text: String| egui::Button::new(text).min_size(Vec2::new(width, 34.0));
    ui.add_enabled_ui(!busy, |ui| {
        if ui.add(wide(language.t(Message::LauncherNewProject))).clicked() {
            if let Some(launcher) = state.ui.launcher.as_mut() {
                launcher.new_project = Some(NewProjectDialog::default());
            }
        }
        if ui.add(wide(language.t(Message::LauncherOpenProject))).clicked() {
            requests.push(UiRequest::OpenProject);
        }
    });
    ui.add_space(8.0);
    if ui.add(wide(language.t(Message::LauncherTemplates))).clicked() {
        to_templates(state, requests);
    }
    if ui.add_enabled(!busy, wide(language.t(Message::LauncherPackages))).clicked() {
        requests.push(UiRequest::OpenPackageManager);
    }
    ui.add_enabled(false, wide(language.t(Message::LauncherSettings))).on_disabled_hover_text(language.t(Message::LauncherComingSoon));
}

fn main_area(ui: &mut egui::Ui, state: &mut EditorState, language: Language, requests: &mut Vec<UiRequest>) {
    let list = state.ui.launcher_list;
    let mut to_template_tab = false;
    {
        let Some(launcher) = state.ui.launcher.as_mut() else { return };
        ui.horizontal(|ui| {
            for (tab, label) in [(LauncherTab::Projects, Message::LauncherTabProjects), (LauncherTab::Templates, Message::LauncherTabTemplates)] {
                if ui.selectable_label(launcher.tab == tab, language.t(label)).clicked() {
                    launcher.tab = tab;
                    to_template_tab = tab == LauncherTab::Templates;
                }
            }
            if launcher.tab == LauncherTab::Projects {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (as_list, label) in [(true, Message::LauncherListView), (false, Message::LauncherGridView)] {
                        if ui.selectable_label(list == as_list, language.t(label)).clicked() && list != as_list {
                            requests.push(UiRequest::SetLauncherList(as_list));
                        }
                    }
                    ui.add(egui::TextEdit::singleline(&mut launcher.search).hint_text(language.t(Message::LauncherSearch)).desired_width(220.0));
                });
            }
        });
    }
    if to_template_tab {
        to_templates(state, requests);
    }
    ui.separator();
    let tab = state.ui.launcher.as_ref().map_or(LauncherTab::Projects, |launcher| launcher.tab);
    match tab {
        LauncherTab::Templates => {
            let height = ui.available_height() - 40.0;
            if let Some(folder) = super::template_apply::template_list(ui, state, language, height.max(100.0), requests) {
                state.open_template(&folder);
            }
        }
        LauncherTab::Projects => {
            selection_bar(ui, state, language, requests);
            project_grid(ui, state, language, list, requests);
        }
    }
}

/// What is picked and what can be done to all of it at once.
fn selection_bar(ui: &mut egui::Ui, state: &mut EditorState, language: Language, requests: &mut Vec<UiRequest>) {
    let busy = state.is_exporting();
    let Some(launcher) = state.ui.launcher.as_mut() else { return };
    if launcher.selected.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        ui.label(language.t(Message::LauncherSelected(launcher.selected.len())));
        if ui.button(language.t(Message::LauncherRemoveFromList)).clicked() {
            requests.push(UiRequest::ForgetSelected);
        }
        if ui.add_enabled(!busy, egui::Button::new(language.t(Message::LauncherDeleteProject))).clicked() {
            launcher.confirm_delete = Some(launcher.selected.iter().filter(|path| path.exists()).cloned().collect());
        }
        if ui.button(language.t(Message::LauncherClearSelection)).clicked() {
            launcher.selected.clear();
        }
    });
    ui.add_space(4.0);
}

fn project_grid(ui: &mut egui::Ui, state: &mut EditorState, language: Language, list: bool, requests: &mut Vec<UiRequest>) {
    let search = state.ui.launcher.as_ref().map(|launcher| launcher.search.trim().to_lowercase()).unwrap_or_default();
    let shown: Vec<usize> = (0..state.ui.recent.len()).filter(|&index| search.is_empty() || state.ui.recent[index].name().to_lowercase().contains(&search)).collect();
    if shown.is_empty() {
        let message = if state.ui.recent.is_empty() { Message::LauncherNoProjects } else { Message::LauncherNoMatch };
        ui.colored_label(theme::text_dim(), language.t(message));
        return;
    }
    let now = crate::recovery::unix_now();
    let busy = state.is_exporting();
    let ctx = ui.ctx().clone();
    let crate::editor::UiState { launcher, recent, .. } = &mut state.ui;
    let Some(launcher) = launcher.as_mut() else { return };
    let entries: Vec<&RecentEntry> = shown.iter().map(|&index| &recent[index]).collect();
    let mut clicked = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(if list { 4.0 } else { CARD_GAP });
        let mut draw = |ui: &mut egui::Ui, position: usize| {
            let entry = entries[position];
            let card = Card { entry, index: shown[position], now, language, busy, selected: launcher.is_selected(entry), list };
            let texture = thumbnail(&ctx, launcher, entry);
            if card.show(ui, texture, launcher, requests) {
                clicked = Some(position);
            }
        };
        if list {
            for position in 0..entries.len() {
                draw(ui, position);
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                for position in 0..entries.len() {
                    draw(ui, position);
                }
            });
        }
    });
    if let Some(position) = clicked {
        let (ctrl, shift) = ui.input(|input| (input.modifiers.command, input.modifiers.shift));
        if !launcher.pick(&entries, position, ctrl, shift) && entries[position].exists() && !busy {
            requests.push(UiRequest::OpenRecent(shown[position]));
        }
    }
}

/// The thumbnail of `entry`, read once and kept.
fn thumbnail(ctx: &egui::Context, launcher: &mut LauncherUi, entry: &RecentEntry) -> Option<egui::TextureHandle> {
    launcher
        .thumbnails
        .0
        .entry(key(&entry.path))
        .or_insert_with(|| {
            let bytes = std::fs::read(entry.thumbnail.as_ref()?).ok()?;
            let (width, height, rgba) = crate::thumbnails::decode(&bytes).ok()?;
            let image = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
            Some(ctx.load_texture(format!("launcher-thumbnail-{}", key(&entry.path)), image, egui::TextureOptions::LINEAR))
        })
        .clone()
}

/// One project of the history, as a card of the grid or a row of the list.
struct Card<'a> {
    entry: &'a RecentEntry,
    /// Its index in the history.
    index: usize,
    now: u64,
    language: Language,
    busy: bool,
    selected: bool,
    list: bool,
}

impl Card<'_> {
    /// Draws it and returns whether it was clicked. A project whose file is gone is dimmed, says
    /// so, and offers Find again and Remove from list.
    fn show(&self, ui: &mut egui::Ui, texture: Option<egui::TextureHandle>, launcher: &mut LauncherUi, requests: &mut Vec<UiRequest>) -> bool {
        let (entry, language) = (self.entry, self.language);
        let exists = entry.exists();
        let size = if self.list { Vec2::new(ui.available_width(), ROW_HEIGHT) } else { CARD_SIZE };
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect);
        let hovered = response.hovered() && exists;
        let stroke = if self.selected { Stroke::new(2.0, theme::accent()) } else { Stroke::new(1.0, if hovered { theme::accent() } else { theme::border() }) };
        painter.rect(rect, CornerRadius::same(8), if self.selected { theme::accent_soft() } else { theme::panel_raised() }, stroke, StrokeKind::Inside);
        let picture = if self.list {
            Rect::from_min_size(rect.min + Vec2::new(4.0, (ROW_HEIGHT - ROW_PICTURE.y) / 2.0), ROW_PICTURE)
        } else {
            Rect::from_min_size(rect.min + Vec2::splat(4.0), Vec2::new(CARD_WIDTH - 8.0, CARD_PICTURE_HEIGHT - 4.0))
        };
        painter.rect_filled(picture, CornerRadius::same(6), theme::thumb_bg());
        if let Some(texture) = &texture {
            let [w, h] = texture.size().map(|side| side.max(1) as f32);
            let scale = (picture.width() / w).min(picture.height() / h);
            let fitted = Rect::from_center_size(picture.center(), Vec2::new(w, h) * scale);
            painter.image(texture.id(), fitted, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), if exists { egui::Color32::WHITE } else { egui::Color32::from_white_alpha(110) });
        }
        let text_rect = if self.list { Rect::from_min_max(egui::pos2(picture.right() + 10.0, rect.top() + 6.0), rect.max - Vec2::new(8.0, 4.0)) } else { Rect::from_min_max(egui::pos2(rect.left() + 10.0, picture.bottom() + 6.0), rect.max - Vec2::new(8.0, 4.0)) };
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
        let dim = theme::text_dim();
        if !exists {
            inner.set_opacity(0.55);
        }
        inner.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("⋯", |ui| self.menu(ui, exists, launcher, requests)).response.on_hover_text(language.t(Message::LauncherMore));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(entry.name()).strong().color(theme::text())).truncate().selectable(false));
                });
            });
        });
        let mut details = language.t(Message::LauncherOpenedAgo(self.now.saturating_sub(entry.last_opened)));
        if let Some(info) = &entry.info {
            details = format!("{} · {details}", details_text(info));
        }
        inner.add(egui::Label::new(egui::RichText::new(details).small().color(dim)).truncate().selectable(false));
        if exists {
            if self.list {
                inner.add(egui::Label::new(egui::RichText::new(entry.path.display().to_string()).small().color(dim)).truncate().selectable(false));
            }
        } else {
            inner.set_opacity(1.0);
            inner.horizontal(|ui| {
                ui.colored_label(theme::refused(), language.t(Message::LauncherNotFound));
                if ui.add_enabled(!self.busy, egui::Button::new(language.t(Message::LauncherFindAgain)).small()).clicked() {
                    requests.push(UiRequest::LocateRecent(self.index));
                }
                if ui.small_button(language.t(Message::LauncherRemoveFromList)).clicked() {
                    requests.push(UiRequest::ForgetRecent(self.index));
                }
            });
        }
        let response = response.on_hover_text(entry.path.display().to_string());
        response.context_menu(|ui| self.menu(ui, exists, launcher, requests));
        response.clicked()
    }

    /// The actions on one project, for the card's ⋯ button and its right click menu.
    fn menu(&self, ui: &mut egui::Ui, exists: bool, launcher: &mut LauncherUi, requests: &mut Vec<UiRequest>) {
        let (language, index) = (self.language, self.index);
        let item = |ui: &mut egui::Ui, enabled: bool, label: Message| {
            let clicked = ui.add_enabled(enabled, egui::Button::new(language.t(label))).clicked();
            if clicked {
                ui.close();
            }
            clicked
        };
        if exists {
            if item(ui, !self.busy, Message::LauncherRename) {
                launcher.rename = Some(RenameDialog { index, name: self.entry.name() });
            }
            if item(ui, !self.busy, Message::LauncherDuplicate) {
                requests.push(UiRequest::DuplicateRecent(index));
            }
            if item(ui, true, Message::LauncherReveal) {
                requests.push(UiRequest::RevealRecent(index));
            }
        } else if item(ui, !self.busy, Message::LauncherFindAgain) {
            requests.push(UiRequest::LocateRecent(index));
        }
        if item(ui, true, Message::LauncherRemoveFromList) {
            requests.push(UiRequest::ForgetRecent(index));
        }
        if exists && item(ui, !self.busy, Message::LauncherDeleteProject) {
            launcher.confirm_delete = Some(vec![self.entry.path.clone()]);
        }
    }
}

fn rename_dialog(ctx: &egui::Context, state: &mut EditorState, language: Language, requests: &mut Vec<UiRequest>) {
    let Some(launcher) = state.ui.launcher.as_mut() else { return };
    let Some(dialog) = launcher.rename.as_mut() else { return };
    let (mut open, mut apply, mut cancel) = (true, false, false);
    egui::Window::new(language.t(Message::LauncherRenameTitle)).id(egui::Id::unique("launcher-rename")).open(&mut open).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        let field = ui.add(egui::TextEdit::singleline(&mut dialog.name).desired_width(320.0));
        if !field.has_focus() && !field.lost_focus() {
            field.request_focus();
        }
        let valid = crate::project_files::check_name(&dialog.name).is_ok();
        apply = valid && field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            apply |= ui.add_enabled(valid, egui::Button::new(language.t(Message::LauncherRenameApply))).clicked();
            cancel = ui.button(language.t(Message::Cancel)).clicked();
        });
    });
    if apply {
        // The window takes the name from the dialog.
        requests.push(UiRequest::RenameRecent(dialog.index));
    } else if !open || cancel {
        launcher.rename = None;
    }
}

fn delete_dialog(ctx: &egui::Context, state: &mut EditorState, language: Language, requests: &mut Vec<UiRequest>) {
    let Some(launcher) = state.ui.launcher.as_mut() else { return };
    let Some(paths) = launcher.confirm_delete.as_ref() else { return };
    if paths.is_empty() {
        launcher.confirm_delete = None;
        return;
    }
    let (mut open, mut confirmed, mut cancel) = (true, false, false);
    egui::Window::new(language.t(Message::LauncherDeleteTitle)).id(egui::Id::unique("launcher-delete")).open(&mut open).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        ui.set_max_width(420.0);
        ui.label(language.t(Message::LauncherDeleteConfirm(paths.len())));
        for path in paths.iter().take(8) {
            ui.colored_label(theme::text_dim(), crate::recent::project_name(path));
        }
        ui.horizontal(|ui| {
            confirmed = ui.button(language.t(Message::LauncherDelete)).clicked();
            cancel = ui.button(language.t(Message::Cancel)).clicked();
        });
    });
    if confirmed {
        launcher.trash = launcher.confirm_delete.take().unwrap_or_default();
        launcher.selected.clear();
        requests.push(UiRequest::TrashConfirmed);
    } else if !open || cancel {
        launcher.confirm_delete = None;
    }
}

fn new_project_dialog(ctx: &egui::Context, state: &mut EditorState, language: Language, requests: &mut Vec<UiRequest>) {
    let Some(launcher) = state.ui.launcher.as_mut() else { return };
    let Some(dialog) = launcher.new_project.as_mut() else { return };
    let mut open = true;
    let mut close = false;
    egui::Window::new(language.t(Message::NewProjectTitle)).id(egui::Id::unique("launcher-new-project")).open(&mut open).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        ui.label(language.t(Message::NewProjectFrame));
        ui.horizontal_wrapped(|ui| {
            for (index, (label, _, _)) in FRAME_CHOICES.iter().enumerate() {
                if ui.selectable_label(dialog.choice == Some(index), *label).clicked() {
                    dialog.choice = Some(index);
                }
            }
            if ui.selectable_label(dialog.choice.is_none(), language.t(Message::NewProjectCustom)).clicked() {
                dialog.choice = None;
            }
        });
        if dialog.choice.is_none() {
            ui.horizontal(|ui| {
                ui.label(language.t(Message::NewProjectWidth));
                ui.add(egui::DragValue::new(&mut dialog.width).range(16..=8192));
                ui.label(language.t(Message::NewProjectHeight));
                ui.add(egui::DragValue::new(&mut dialog.height).range(16..=8192));
            });
        }
        let (width, height) = dialog.frame();
        ui.colored_label(theme::text_dim(), format!("{width} × {height}"));
        ui.horizontal(|ui| {
            if ui.button(language.t(Message::NewProjectCreate)).clicked() {
                requests.push(UiRequest::NewProjectFramed { width, height });
                close = true;
            }
            if ui.button(language.t(Message::Cancel)).clicked() {
                close = true;
            }
        });
    });
    if !open || close {
        launcher.new_project = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, info: Option<ProjectInfo>) -> RecentEntry {
        RecentEntry { path: path.into(), last_opened: 0, thumbnail: None, info }
    }

    #[test]
    fn the_new_project_dialog_gives_the_chosen_frame() {
        let mut dialog = NewProjectDialog::default();
        assert_eq!(dialog.frame(), (1080, 1920), "9:16 first");
        dialog.choice = Some(1);
        assert_eq!(dialog.frame(), (1920, 1080));
        dialog.choice = None;
        (dialog.width, dialog.height) = (721, 480);
        assert_eq!(dialog.frame(), (720, 480), "a custom size is made even");
    }

    #[test]
    fn a_card_tells_the_frame_the_length_and_the_size() {
        assert_eq!(frame_text(1080, 1920), "9:16");
        assert_eq!(frame_text(1920, 1080), "16:9");
        assert_eq!(frame_text(1080, 1350), "4:5");
        assert_eq!(frame_text(1000, 998), "1000×998");
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(4096), "4.0 KB");
        assert_eq!(size_text(12_900_000), "12.3 MB");
        assert_eq!(size_text(3 * 1024 * 1024 * 1024 / 2), "1.50 GB");
        assert_eq!(details_text(&ProjectInfo { width: 1080, height: 1920, duration_ms: 75_400, size_bytes: 2048 }), "9:16 · 01:15 · 2.0 KB");
    }

    #[test]
    fn ctrl_toggles_shift_picks_a_range_and_a_plain_click_opens() {
        let entries = [entry(r"D:\a.json.gpufxproj", None), entry(r"D:\b.json.gpufxproj", None), entry(r"D:\c.json.gpufxproj", None), entry(r"D:\d.json.gpufxproj", None)];
        let shown: Vec<&RecentEntry> = entries.iter().collect();
        let mut launcher = LauncherUi::default();
        assert!(launcher.pick(&shown, 1, true, false));
        assert!(launcher.pick(&shown, 3, false, true), "shift picks from the last ctrl click");
        assert_eq!(launcher.selected, vec![PathBuf::from(r"D:\b.json.gpufxproj"), PathBuf::from(r"D:\c.json.gpufxproj"), PathBuf::from(r"D:\d.json.gpufxproj")]);
        assert!(launcher.pick(&shown, 2, true, false));
        assert_eq!(launcher.selected.len(), 2, "ctrl takes a picked one out");
        launcher.forget(&[key(std::path::Path::new(r"d:\B.json.gpufxproj"))]);
        assert_eq!(launcher.selected, vec![PathBuf::from(r"D:\d.json.gpufxproj")]);
        assert!(!launcher.pick(&shown, 0, false, false), "a plain click opens");
        assert!(launcher.selected.is_empty());
    }

    #[test]
    fn the_launcher_draws_both_views_with_a_missing_project_and_a_selection() {
        for list in [false, true] {
            let mut state = EditorState::default();
            let missing = r"Z:\surely\not\here.json.gpufxproj";
            let mut launcher = LauncherUi::default();
            launcher.selected.push(missing.into());
            state.ui.launcher = Some(launcher);
            state.ui.launcher_list = list;
            state.ui.recent = vec![entry(missing, Some(ProjectInfo { width: 1920, height: 1080, duration_ms: 1000, size_bytes: 10 }))];
            let ctx = egui::Context::default();
            let mut requests = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(ui, &mut state, &mut requests));
            output.textures_delta.clear();
            assert!(requests.is_empty());
            state.ui.launcher.as_mut().unwrap().tab = LauncherTab::Templates;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(ui, &mut state, &mut requests));
            output.textures_delta.clear();
        }
    }
}
