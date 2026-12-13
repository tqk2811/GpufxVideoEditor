//! The "Paste attributes" dialog: one check box a group, then Paste or Cancel.

use crate::clip_attrs::AttrGroup;
use crate::editor::EditorState;
use crate::i18n::Message;

use super::theme;

pub fn show(ctx: &egui::Context, state: &mut EditorState) {
    let Some(mut groups) = state.ui.paste_attributes else { return };
    let language = state.language();
    let mut open = true;
    let mut paste = false;
    let mut cancel = false;
    egui::Window::new(language.t(Message::PasteAttributesTitle)).id(egui::Id::unique("paste-attributes")).open(&mut open).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(language.t(Message::PasteAttributesHint)).color(theme::text_dim())).wrap());
        ui.add_space(4.0);
        for group in AttrGroup::ALL {
            let label = match group {
                AttrGroup::Effects => Message::AttrGroupEffects,
                AttrGroup::Color => Message::AttrGroupColor,
                AttrGroup::Transform => Message::AttrGroupContent,
                AttrGroup::LayerMotion => Message::AttrGroupLayerMotion,
                AttrGroup::Animation => Message::AttrGroupAnimation,
            };
            ui.checkbox(groups.flag_mut(group), language.t(label));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!groups.is_empty(), egui::Button::new(language.t(Message::Paste))).clicked() {
                paste = true;
            }
            if ui.button(language.t(Message::Cancel)).clicked() {
                cancel = true;
            }
        });
    });
    if paste {
        state.ui.paste_attributes = None;
        state.paste_attributes(groups);
    } else if cancel || !open {
        state.ui.paste_attributes = None;
    } else {
        state.ui.paste_attributes = Some(groups);
    }
}
