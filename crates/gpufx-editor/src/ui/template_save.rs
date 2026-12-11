//! The Save as template dialog (File > Save as template...): name, description, tags and the clips
//! that become slots, each with its number and label. Saving asks where the `.zip.gpufxpack` goes,
//! then [`crate::template_save`] builds, zips and installs it on a thread.

use super::{theme, UiRequest};
use crate::editor::{clip_name, EditorState};
use crate::i18n::Message;
use crate::template_save::SlotChoice;
use crate::timecode::format_duration;

const DIALOG_WIDTH: f32 = 620.0;

/// What the dialog remembers between frames.
#[derive(Debug, Clone, Default)]
pub struct TemplateSaveUi {
    pub open: bool,
    pub name: String,
    pub description: String,
    pub tags: String,
    pub choices: Vec<SlotChoice>,
    /// The revision of the project the choices were made for: an edit meanwhile closes the dialog,
    /// since the clip keys may name other clips.
    pub revision: u64,
    /// Why Save did nothing, shown under the buttons.
    pub problem: Option<Message>,
    /// A save is running.
    pub saving: bool,
}

pub fn show(ctx: &egui::Context, state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    if !state.ui.template_save.open {
        return;
    }
    if state.ui.template_save.revision != state.revision() && !state.ui.template_save.saving {
        state.ui.template_save.open = false;
        return;
    }
    let language = state.language();
    let project = state.project().clone();
    let mut open = true;
    let mut save = false;
    let mut cancel = false;
    egui::Window::new(language.t(Message::TemplateSaveTitle)).id(egui::Id::unique("template-save")).open(&mut open).collapsible(false).default_width(DIALOG_WIDTH).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        let dialog = &mut state.ui.template_save;
        ui.add_enabled_ui(!dialog.saving, |ui| {
            egui::Grid::new("template-save-fields").num_columns(2).show(ui, |ui| {
                ui.label(language.t(Message::TemplateSaveName));
                ui.add(egui::TextEdit::singleline(&mut dialog.name).desired_width(400.0));
                ui.end_row();
                ui.label(language.t(Message::TemplateSaveDescription));
                ui.add(egui::TextEdit::multiline(&mut dialog.description).desired_rows(2).desired_width(400.0));
                ui.end_row();
                ui.label(language.t(Message::TemplateSaveTags));
                ui.add(egui::TextEdit::singleline(&mut dialog.tags).desired_width(400.0));
                ui.end_row();
            });
            ui.separator();
            ui.add(egui::Label::new(egui::RichText::new(language.t(Message::TemplateSaveSlots)).color(theme::text_dim())).wrap());
            if dialog.choices.is_empty() {
                ui.colored_label(theme::text_dim(), language.t(Message::TemplateSaveNoClips));
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                egui::Grid::new("template-save-slots").num_columns(5).striped(true).show(ui, |ui| {
                    for choice in &mut dialog.choices {
                        let Some(clip) = project.tracks.get(choice.key.track).and_then(|track| track.clips.get(choice.key.clip)) else { continue };
                        ui.checkbox(&mut choice.marked, "");
                        ui.add_enabled(choice.marked, egui::DragValue::new(&mut choice.index).range(1..=engine::MAX_SLOT_INDEX).prefix("#"));
                        ui.label(language.t(Message::TemplateSlotKind(choice.kind)));
                        ui.label(format!("{}  {}", format_duration(clip.start), clip_name(clip))).on_hover_text(&clip.source);
                        ui.add_enabled(choice.marked, egui::TextEdit::singleline(&mut choice.label).hint_text(language.t(Message::TemplateSaveLabel)).desired_width(160.0));
                        ui.end_row();
                    }
                });
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            if dialog.saving {
                ui.spinner();
                ui.label(language.t(Message::TemplateSaving));
            } else {
                save = ui.button(language.t(Message::TemplateSaveButton)).clicked();
                cancel = ui.button(language.t(Message::Cancel)).clicked();
            }
        });
        if let Some(problem) = &dialog.problem {
            ui.colored_label(theme::refused(), language.t(problem.clone()));
        }
    });
    let dialog = &mut state.ui.template_save;
    if save {
        if dialog.name.trim().is_empty() {
            dialog.problem = Some(Message::TemplateSaveNoName);
        } else {
            dialog.problem = None;
            requests.push(UiRequest::SaveTemplate);
        }
    }
    if (!open || cancel || ctx.input(|input| input.key_pressed(egui::Key::Escape))) && !dialog.saving {
        dialog.open = false;
    }
}
