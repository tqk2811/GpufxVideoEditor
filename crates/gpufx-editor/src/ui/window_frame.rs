//! What the Windows title bar gave, drawn by the editor: the windows have no title bar of their own.
//!
//! The buttons at the right end of a bar minimise, maximise and close, each a [`WindowCommand`] the
//! window carries out after the frame. Moving the window with the empty part of a bar, maximising
//! it with a double click and resizing it from its edges are left to Windows: each pass tells
//! [`crate::frame_hit`] where the bar and its controls are ([`take_hits`]).

use super::icons::{self, Icon};
use super::{theme, UiRequest};
use crate::frame_hit::CaptionHits;
use crate::i18n::{Language, Message};
use egui::{Color32, CornerRadius, Id, Rect, Sense, Vec2};

/// The width of a minimise, maximise or close button.
pub const CAPTION_BUTTON_WIDTH: f32 = 44.0;
/// The red behind a hovered close button, as Windows draws it.
const CLOSE_HOVER: Color32 = Color32::from_rgb(196, 43, 28);

/// What a bar asks of its window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCommand {
    Minimize,
    ToggleMaximize,
    /// What the close button of the title bar did.
    Close,
}

/// Where the bar and the Maximize button of this pass's window are, kept until [`take_hits`].
#[derive(Clone, Copy)]
struct Marks {
    caption: Rect,
    maximize: Option<Rect>,
}

fn marks_id(ctx: &egui::Context) -> Id {
    Id::unique(("window-caption", ctx.viewport_id()))
}

/// Marks bar `rect` as the window's caption: its empty part moves the window, and a double click
/// on it maximises or restores the window (both done by Windows).
pub fn caption_area(ui: &egui::Ui, rect: Rect) {
    let id = marks_id(ui.ctx());
    ui.ctx().data_mut(|data| data.insert_temp(id, Marks { caption: rect, maximize: None }));
}

/// Whether the pointer is over the Maximize button of this pass's window, which egui does not see:
/// Windows owns that button, for its snap layouts. Set by the window before the pass.
pub fn set_maximize_hovered(ctx: &egui::Context, hovered: bool) {
    let id = marks_id(ctx).with("maximize-hovered");
    ctx.data_mut(|data| data.insert_temp(id, hovered));
}

fn maximize_hovered(ctx: &egui::Context) -> bool {
    let id = marks_id(ctx).with("maximize-hovered");
    ctx.data(|data| data.get_temp::<bool>(id).unwrap_or(false))
}

/// The bar this pass marked, with the controls on it, in physical pixels, or `None` when it marked
/// none. Called after the whole pass, so the controls of every layer are known: a widget that
/// takes presses there keeps them. One that covers the whole bar (a backdrop) is not one of them.
pub fn take_hits(ctx: &egui::Context) -> Option<CaptionHits> {
    let id = marks_id(ctx);
    let marks = ctx.data_mut(|data| {
        let marks = data.get_temp::<Marks>(id);
        data.remove::<Marks>(id);
        marks
    })?;
    let widgets: Vec<(egui::LayerId, Rect)> = ctx.viewport(|viewport| {
        viewport.this_pass.widgets.layers().flat_map(|(_, widgets)| widgets.iter()).filter(|widget| widget.sense.interactive()).map(|widget| (widget.layer_id, widget.interact_rect)).collect()
    });
    let controls: Vec<Rect> = widgets
        .into_iter()
        .map(|(layer, rect)| ctx.layer_transform_to_global(layer).map_or(rect, |transform| transform * rect))
        .filter(|rect| rect.intersects(marks.caption) && !rect.contains_rect(marks.caption))
        .collect();
    let scale = ctx.pixels_per_point();
    let physical = |rect: Rect| Rect::from_min_max((rect.min.to_vec2() * scale).to_pos2(), (rect.max.to_vec2() * scale).to_pos2());
    Some(CaptionHits { caption: physical(marks.caption), controls: controls.into_iter().map(physical).collect(), maximize: marks.maximize.map(physical) })
}

/// Minimise, maximise or restore, and close, laid out right to left at the right end of a bar.
pub fn caption_buttons(ui: &mut egui::Ui, language: Language, maximized: bool, window: Option<u64>, requests: &mut Vec<UiRequest>) {
    let height = ui.available_height();
    let buttons = [
        (Icon::Close, Message::WindowClose, WindowCommand::Close),
        if maximized { (Icon::Restore, Message::WindowRestore, WindowCommand::ToggleMaximize) } else { (Icon::Maximize, Message::WindowMaximize, WindowCommand::ToggleMaximize) },
        (Icon::Minimize, Message::WindowMinimize, WindowCommand::Minimize),
    ];
    let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 0.0);
    for (icon, tooltip, command) in buttons {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(CAPTION_BUTTON_WIDTH, height), Sense::click());
        let close = command == WindowCommand::Close;
        let toggle = command == WindowCommand::ToggleMaximize;
        if toggle {
            let id = marks_id(ui.ctx());
            // A bar marked without a caption has no empty part to move the window.
            ui.ctx().data_mut(|data| data.get_temp_mut_or_insert_with(id, || Marks { caption: Rect::NOTHING, maximize: None }).maximize = Some(rect));
        }
        let hovered = response.hovered() || (toggle && maximize_hovered(ui.ctx()));
        if hovered {
            ui.painter().rect_filled(rect, CornerRadius::ZERO, if close { CLOSE_HOVER } else { theme::panel_raised() });
        }
        let color = if hovered && close { Color32::WHITE } else { theme::text() };
        icons::paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(12.0)), icon, color);
        if response.on_hover_text(language.t(tooltip)).clicked() {
            requests.push(UiRequest::Window { window, command });
        }
    }
    ui.spacing_mut().item_spacing.x = spacing;
}
