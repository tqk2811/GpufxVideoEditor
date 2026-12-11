//! Using a template: the picker of installed templates (File > New from template) and the dialog
//! that fills a template's slots (see [`crate::template_apply`]). Slots on the left; on the right
//! the preview of the template as filled, with a time bar under it that marks where the selected
//! slot shows. The launcher can open the same dialog with [`EditorState::open_template`].

use std::path::PathBuf;

use super::{theme, UiRequest};
use crate::editor::EditorState;
use crate::i18n::{Language, Message};
use crate::package_manager::PackTab;
use crate::presenter::PreviewTexture;
use crate::template_apply::{SlotFill, SlotInfo, TemplateSession};
use crate::timecode::format_duration;
use egui::{Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use engine::{Project, SlotKind, Time};

const DIALOG_SIZE: [f32; 2] = [980.0, 600.0];
const LIST_WIDTH: f32 = 400.0;
const THUMB_SIZE: [f32; 2] = [64.0, 36.0];
const BAR_HEIGHT: f32 = 26.0;
const PICKER_WIDTH: f32 = 420.0;

/// What the template picker and dialog remember between frames.
#[derive(Debug, Clone, Default)]
pub struct TemplateApplyUi {
    /// The list of installed templates is up.
    pub picker_open: bool,
    /// The dialog is up, on this template.
    pub session: Option<TemplateSession>,
    /// The project the dialog made and its template's name, until the window puts it in place;
    /// see [`EditorState::open_template_project`].
    pub made: Option<(Project, String)>,
    /// Files dropped on the window while the dialog is up, with where (in pixels of the window).
    pub dropped: Vec<(PathBuf, Option<Pos2>)>,
}

/// Takes the files dropped on the main window for the dialog, before the timeline sees them.
pub fn take_drops(state: &mut EditorState) {
    if state.ui.template_apply.session.is_some() && state.ui.files_dropped_viewport == egui::ViewportId::ROOT {
        let files = std::mem::take(&mut state.ui.files_dropped);
        state.ui.template_apply.dropped.extend(files);
    }
}

pub fn show(ctx: &egui::Context, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>) {
    if state.ui.template_apply.session.is_some() {
        dialog(ctx, state, requests, preview);
    } else if state.ui.template_apply.picker_open {
        picker(ctx, state, requests);
    }
}

/// The installed templates, each with a button that opens the dialog on it.
fn picker(ctx: &egui::Context, state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    let language = state.language();
    let mut chosen = None;
    let mut open = true;
    egui::Window::new(language.t(Message::TemplatePickerTitle)).id(egui::Id::unique("template-picker")).open(&mut open).collapsible(false).default_width(PICKER_WIDTH).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        chosen = template_list(ui, state, language, 420.0, requests);
    });
    if !open {
        state.ui.template_apply.picker_open = false;
    }
    if let Some(folder) = chosen {
        state.open_template(&folder);
    }
}

/// The list of installed templates the picker and the launcher's Templates tab share: each with
/// Use, its name, description and tags, then Refresh. Returns the folder of the template chosen.
pub fn template_list(ui: &mut egui::Ui, state: &EditorState, language: Language, max_height: f32, requests: &mut Vec<UiRequest>) -> Option<PathBuf> {
    let code = language.code();
    let mut chosen = None;
    let packages = &state.ui.packages;
    let templates: Vec<_> = packages.packs.iter().filter(|pack| pack.tab == PackTab::Template && pack.enabled && pack.problem.is_none() && !pack.shadowed).collect();
    if packages.reading {
        ui.spinner();
    } else if templates.is_empty() {
        ui.colored_label(theme::text_dim(), language.t(Message::TemplatePickerEmpty));
    }
    egui::ScrollArea::vertical().max_height(max_height).show(ui, |ui| {
        for pack in templates {
            ui.horizontal(|ui| {
                if ui.button(language.t(Message::PackUseTemplate)).clicked() {
                    chosen = Some(pack.path.clone());
                }
                let description = pack.i18n.get(code).and_then(|texts| texts.description.clone()).unwrap_or_default();
                ui.label(pack.display_name(code)).on_hover_text(description);
                if !pack.tags.is_empty() {
                    ui.label(egui::RichText::new(pack.tags.join(", ")).small().color(theme::text_dim()));
                }
            });
        }
    });
    if ui.button(language.t(Message::PackRefresh)).clicked() {
        requests.push(UiRequest::RefreshPacks);
    }
    chosen
}

/// What the dialog was asked for in a frame.
enum Ask {
    Select(u32),
    Clear(u32),
    Pick(Option<u32>),
    Text(u32, String),
}

fn dialog(ctx: &egui::Context, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>) {
    let language = state.language();
    let code = language.code();
    let points = ctx.pixels_per_point();
    let dropped = std::mem::take(&mut state.ui.template_apply.dropped);
    let Some(session) = state.ui.template_apply.session.as_mut() else { return };
    if session.take_picked() {
        ctx.request_repaint();
    }
    let mut asks = Vec::new();
    let mut close = false;
    let mut create = false;
    let mut row_rects: Vec<(u32, Rect)> = Vec::new();
    let title = language.t(Message::TemplateDialogTitle(session.template.name(code)));
    let visuals = &state.visuals;
    egui::Modal::new(egui::Id::unique("template-apply")).show(ctx, |ui| {
        ui.set_width(DIALOG_SIZE[0]);
        ui.set_height(DIALOG_SIZE[1]);
        ui.heading(title);
        ui.label(egui::RichText::new(language.t(Message::TemplateDropHint)).small().color(theme::text_dim()));
        ui.separator();
        let body_height = DIALOG_SIZE[1] - 110.0;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(LIST_WIDTH);
                ui.horizontal(|ui| {
                    if ui.button(language.t(Message::TemplateChooseFiles)).clicked() {
                        asks.push(Ask::Pick(None));
                    }
                    if session.reading > 0 {
                        ui.spinner();
                        ui.label(language.t(Message::TemplateReading));
                    }
                });
                egui::ScrollArea::vertical().id_salt("template-slots").max_height(body_height - 30.0).auto_shrink([false, false]).show(ui, |ui| {
                    for slot in &session.slots {
                        let rect = slot_row(ui, language, session, slot, &mut visuals.borrow_mut(), &mut asks);
                        row_rects.push((slot.slot.index, rect));
                    }
                });
            });
            ui.separator();
            ui.vertical(|ui| {
                let width = ui.available_width();
                let (area, _) = ui.allocate_exact_size(Vec2::new(width, body_height - BAR_HEIGHT - 28.0), Sense::hover());
                picture(ui, area, session.project(), session.time, preview, language);
                time_bar(ui, session);
            });
        });
        ui.separator();
        if !session.refused.is_empty() {
            ui.colored_label(theme::refused(), language.t(Message::TemplateRefused(session.refused.join(", "))));
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(session.reading == 0, egui::Button::new(language.t(Message::TemplateCreate))).clicked() {
                create = true;
            }
            if ui.button(language.t(Message::Cancel)).clicked() {
                close = true;
            }
        });
    });
    // A file dropped on a slot goes to that slot; files dropped elsewhere fill the empty slots in turn.
    if !dropped.is_empty() {
        let place = dropped[0].1.map(|at| Pos2::new(at.x / points, at.y / points)).or_else(|| ctx.pointer_latest_pos());
        let target = place.and_then(|place| row_rects.iter().find(|(_, rect)| rect.contains(place)).map(|(index, _)| *index));
        let paths: Vec<PathBuf> = dropped.into_iter().map(|(path, _)| path).collect();
        let repaint = ctx.clone();
        match target {
            Some(index) if paths.len() == 1 => session.read_files(Some(index), paths, move || repaint.request_repaint()),
            _ => session.read_files(None, paths, move || repaint.request_repaint()),
        }
    }
    for ask in asks {
        match ask {
            Ask::Select(index) => session.select(index),
            Ask::Clear(index) => session.set_fill(index, None),
            Ask::Text(index, text) => session.set_fill(index, Some(SlotFill::Text(text))),
            Ask::Pick(slot) => {
                let repaint = ctx.clone();
                let title = language.t(Message::TemplateChooseFile);
                let audio = slot.and_then(|index| session.slot(index)).is_some_and(|info| info.slot.kind == SlotKind::Audio);
                session.choose_and_read(
                    slot,
                    move || {
                        let extensions: &[&str] = if audio { &crate::window::AUDIO_EXTENSIONS } else { &crate::window::MEDIA_EXTENSIONS };
                        let dialog = rfd::FileDialog::new().set_title(title).add_filter("Media", extensions).add_filter("*", &["*"]);
                        match slot {
                            Some(_) => dialog.pick_file().into_iter().collect(),
                            None => dialog.pick_files().unwrap_or_default(),
                        }
                    },
                    move || repaint.request_repaint(),
                );
            }
        }
    }
    if create {
        let made = (session.make(), session.template.name(code));
        state.ui.template_apply.made = Some(made);
        requests.push(UiRequest::NewFromTemplate);
    } else if close || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        state.ui.template_apply.session = None;
        state.ui.template_apply.dropped.clear();
    }
}

/// One slot: its thumbnail, number, label, kind and length, what it holds and the buttons to
/// change that. Returns the rect of the row, where a dropped file goes to this slot.
fn slot_row(ui: &mut egui::Ui, language: Language, session: &TemplateSession, slot: &SlotInfo, visuals: &mut crate::visuals::ClipVisuals, asks: &mut Vec<Ask>) -> Rect {
    let index = slot.slot.index;
    let selected = session.selected == Some(index);
    let frame = egui::Frame::group(ui.style()).fill(if selected { theme::accent().gamma_multiply(0.18) } else { Color32::TRANSPARENT });
    let response = frame
        .show(ui, |ui| {
            ui.set_width(LIST_WIDTH - 16.0);
            ui.horizontal(|ui| {
                let (thumb, _) = ui.allocate_exact_size(Vec2::from(THUMB_SIZE), Sense::hover());
                ui.painter().rect_filled(thumb, CornerRadius::same(2), Color32::BLACK);
                let fill = session.fills.get(&index);
                if let Some(SlotFill::Media(choice)) = fill {
                    if let Some((texture, _)) = visuals.poster(&choice.path.to_string_lossy(), None) {
                        ui.painter().image(texture, thumb, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    }
                } else {
                    ui.painter().text(thumb.center(), egui::Align2::CENTER_CENTER, index.to_string(), egui::FontId::proportional(16.0), Color32::WHITE);
                }
                ui.vertical(|ui| {
                    let label = session.template.label(&slot.slot, language.code()).map_or_else(|| language.t(Message::SlotPlaceholder(index)), |label| format!("{index}. {label}"));
                    ui.strong(label);
                    ui.label(egui::RichText::new(format!("{} \u{b7} {}", language.t(Message::TemplateSlotKind(slot.slot.kind)), format_duration(slot.duration))).small().color(theme::text_dim()));
                    match (slot.slot.kind, fill) {
                        (SlotKind::Text, fill) => {
                            let mut text = match fill {
                                Some(SlotFill::Text(text)) => text.clone(),
                                _ => String::new(),
                            };
                            if ui.add(egui::TextEdit::singleline(&mut text).desired_width(LIST_WIDTH - 110.0)).changed() {
                                asks.push(Ask::Text(index, text));
                            }
                        }
                        (_, Some(SlotFill::Media(choice))) => {
                            let name = choice.path.file_name().map_or_else(|| choice.path.display().to_string(), |name| name.to_string_lossy().into_owned());
                            ui.add(egui::Label::new(name).truncate()).on_hover_text(choice.path.display().to_string());
                        }
                        _ => {
                            ui.colored_label(theme::text_dim(), language.t(Message::TemplateSlotEmpty));
                        }
                    }
                    if slot.slot.kind != SlotKind::Text {
                        ui.horizontal(|ui| {
                            if ui.small_button(language.t(Message::TemplateChooseFile)).clicked() {
                                asks.push(Ask::Pick(Some(index)));
                            }
                            if fill.is_some() && ui.small_button(language.t(Message::TemplateClearSlot)).clicked() {
                                asks.push(Ask::Clear(index));
                            }
                        });
                    }
                });
            });
        })
        .response;
    if ui.interact(response.rect, ui.scope_id().with(("template-slot", index)), Sense::click()).clicked() {
        asks.push(Ask::Select(index));
    }
    response.rect
}

/// The template as filled at `t`, with the placeholders of its empty slots.
fn picture(ui: &egui::Ui, area: Rect, project: &Project, t: Time, preview: Option<PreviewTexture>, language: Language) {
    let painter = ui.painter_at(area);
    painter.rect_filled(area, CornerRadius::ZERO, Color32::BLACK);
    let output = (project.output.width, project.output.height);
    let (width, height) = crate::preview::plan::fit_size(output, (area.width(), area.height()));
    let frame = Rect::from_center_size(area.center(), Vec2::new(width, height));
    if let Some(texture) = preview {
        painter.image(texture.id, frame, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    }
    super::slot_overlay::paint(ui, project, t, frame, language);
}

/// The ranges where slot `index` shows, as parts of `length`.
pub fn marked_ranges(slot: &SlotInfo, length: Time) -> Vec<(f32, f32)> {
    let total = length.ticks().max(1) as f64;
    slot.spans.iter().map(|(start, end)| ((start.ticks() as f64 / total).clamp(0.0, 1.0) as f32, (end.ticks() as f64 / total).clamp(0.0, 1.0) as f32)).collect()
}

/// The bar under the preview: dragging or clicking it moves the preview; the ranges where the
/// selected slot shows are coloured.
fn time_bar(ui: &mut egui::Ui, session: &mut TemplateSession) {
    let length = session.length();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), BAR_HEIGHT), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(3), theme::border());
    if let Some(slot) = session.selected.and_then(|index| session.slot(index)) {
        for (from, to) in marked_ranges(slot, length) {
            let span = Rect::from_min_max(Pos2::new(rect.left() + rect.width() * from, rect.top()), Pos2::new(rect.left() + rect.width() * to, rect.bottom()));
            painter.rect_filled(span, CornerRadius::same(2), theme::accent().gamma_multiply(0.7));
        }
    }
    if let Some(pointer) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
        let part = ((pointer.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let ticks = (f64::from(part) * length.ticks() as f64) as i64;
        // The last frame starts before the end.
        session.time = Time::from_ticks(ticks.min(length.ticks() - 1).max(0));
    }
    let part = session.time.ticks() as f32 / length.ticks().max(1) as f32;
    let x = rect.left() + rect.width() * part.clamp(0.0, 1.0);
    painter.vline(x, rect.y_range(), Stroke::new(2.0, Color32::WHITE));
    ui.label(format!("{} / {}", format_duration(session.time), format_duration(length)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_marks_every_range_of_the_slot() {
        let project: Project = serde_json::from_str(r#"{"version":1,"output":{"width":1080,"height":1920,"frame_rate":{"num":30,"den":1}},"tracks":[{"clips":[
            {"source":"","start":180000,"source_in":0,"duration":180000,"slot":{"index":1,"kind":"video"}},
            {"source":"a.mp4","start":360000,"source_in":0,"duration":180000},
            {"source":"","start":540000,"source_in":0,"duration":360000,"slot":{"index":1,"kind":"video"}}]}]}"#)
        .unwrap();
        let slots = crate::template_apply::slots_of(&project);
        let ranges = marked_ranges(&slots[0], Time::from_ticks(900_000));
        assert_eq!(ranges, [(0.2, 0.4), (0.6, 1.0)], "2 s to 4 s and 6 s to 10 s of 10 s");
        assert_eq!(slots[0].first_shown(), Time::from_ticks(180_000), "a click goes to 2 s");
    }
}
