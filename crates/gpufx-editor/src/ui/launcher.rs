//! The launcher: what the editor window shows when no project is open (see
//! `docs/plans/spec-launcher-vi.md`). A column of actions on the left, and the projects opened
//! lately as a grid of cards. It only draws and asks; the window session does the work.

use super::{theme, UiRequest};
use crate::editor::EditorState;
use crate::i18n::{Language, Message};
use crate::launcher::{custom_frame, FRAME_CHOICES};
use egui::{Align, CornerRadius, Layout, Rect, Sense, Stroke, StrokeKind, Vec2};

const LEFT_WIDTH: f32 = 210.0;
const CARD_SIZE: Vec2 = Vec2::new(220.0, 92.0);
const CARD_GAP: f32 = 12.0;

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
    if state.ui.launcher.as_ref().is_some_and(|launcher| launcher.new_project.is_some()) {
        new_project_dialog(ui.ctx(), state, language, requests);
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
        if let Some(launcher) = state.ui.launcher.as_mut() {
            launcher.tab = LauncherTab::Templates;
        }
    }
    if ui.add_enabled(!busy, wide(language.t(Message::LauncherPackages))).clicked() {
        requests.push(UiRequest::OpenPackageManager);
    }
    ui.add_enabled(false, wide(language.t(Message::LauncherSettings))).on_disabled_hover_text(language.t(Message::LauncherComingSoon));
}

fn main_area(ui: &mut egui::Ui, state: &mut EditorState, language: Language, requests: &mut Vec<UiRequest>) {
    let Some(launcher) = state.ui.launcher.as_mut() else { return };
    ui.horizontal(|ui| {
        for (tab, label) in [(LauncherTab::Projects, Message::LauncherTabProjects), (LauncherTab::Templates, Message::LauncherTabTemplates)] {
            if ui.selectable_label(launcher.tab == tab, language.t(label)).clicked() {
                launcher.tab = tab;
            }
        }
        if launcher.tab == LauncherTab::Projects {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::TextEdit::singleline(&mut launcher.search).hint_text(language.t(Message::LauncherSearch)).desired_width(220.0));
            });
        }
    });
    ui.separator();
    match launcher.tab {
        LauncherTab::Templates => {
            ui.colored_label(theme::text_dim(), language.t(Message::LauncherComingSoon));
        }
        LauncherTab::Projects => {
            let search = launcher.search.trim().to_lowercase();
            project_grid(ui, state, language, &search, requests);
        }
    }
}

fn project_grid(ui: &mut egui::Ui, state: &EditorState, language: Language, search: &str, requests: &mut Vec<UiRequest>) {
    let shown: Vec<usize> = (0..state.ui.recent.len()).filter(|&index| search.is_empty() || state.ui.recent[index].name().to_lowercase().contains(search)).collect();
    if shown.is_empty() {
        let message = if state.ui.recent.is_empty() { Message::LauncherNoProjects } else { Message::LauncherNoMatch };
        ui.colored_label(theme::text_dim(), language.t(message));
        return;
    }
    let now = crate::recovery::unix_now();
    let busy = state.is_exporting();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(CARD_GAP);
        ui.horizontal_wrapped(|ui| {
            for index in shown {
                card(ui, &state.ui.recent[index], index, now, language, busy, requests);
            }
        });
    });
}

/// One project of the history. A project whose file is gone is dimmed, says so, and offers only
/// to be taken off the list.
fn card(ui: &mut egui::Ui, entry: &crate::recent::RecentEntry, index: usize, now: u64, language: Language, busy: bool, requests: &mut Vec<UiRequest>) {
    let exists = entry.exists();
    let (rect, response) = ui.allocate_exact_size(CARD_SIZE, if exists && !busy { Sense::click() } else { Sense::hover() });
    let painter = ui.painter_at(rect);
    let hovered = response.hovered() && exists;
    painter.rect(rect, CornerRadius::same(8), theme::panel_raised(), Stroke::new(1.0, if hovered { theme::accent() } else { theme::border() }), StrokeKind::Inside);
    let dim = theme::text_dim();
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(10.0)).layout(Layout::top_down(Align::Min)));
    if !exists {
        inner.set_opacity(0.55);
    }
    inner.add(egui::Label::new(egui::RichText::new(entry.name()).strong().color(theme::text())).truncate().selectable(false));
    inner.add(egui::Label::new(egui::RichText::new(language.t(Message::LauncherOpenedAgo(now.saturating_sub(entry.last_opened)))).small().color(dim)).truncate().selectable(false));
    if exists {
        inner.add(egui::Label::new(egui::RichText::new(entry.path.display().to_string()).small().color(dim)).truncate().selectable(false));
    } else {
        inner.set_opacity(1.0);
        inner.horizontal(|ui| {
            ui.colored_label(theme::refused(), language.t(Message::LauncherNotFound));
            if ui.small_button(language.t(Message::LauncherRemoveFromList)).clicked() {
                requests.push(UiRequest::ForgetRecent(index));
            }
        });
    }
    let response = response.on_hover_text(entry.path.display().to_string());
    if exists && response.clicked() {
        requests.push(UiRequest::OpenRecent(index));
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
    fn the_launcher_draws_its_cards_with_a_missing_project() {
        let mut state = EditorState::default();
        state.ui.launcher = Some(LauncherUi::default());
        state.ui.recent = vec![crate::recent::RecentEntry { path: r"Z:\surely\not\here.json.gpufxproj".into(), last_opened: 0, thumbnail: None }];
        let ctx = egui::Context::default();
        let mut requests = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(ui, &mut state, &mut requests));
        output.textures_delta.clear();
        assert!(requests.is_empty());
    }
}
