//! What the Windows title bar gave, drawn by the editor: the windows have no title bar of their own.
//!
//! The empty part of a bar moves the window and a double click on it maximises or restores the
//! window. The buttons at its right end minimise, maximise and close. A thin band around the edges
//! resizes the window while it is not maximised. Each of these is a [`WindowCommand`] the window
//! carries out after the frame.

use super::icons::{self, Icon};
use super::{theme, UiRequest};
use crate::i18n::{Language, Message};
use egui::{Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Vec2};

/// How far in from the edges of the window a press resizes it, in points.
pub const RESIZE_BAND: f32 = 4.0;
/// How far along an edge from a corner a press resizes from the corner, in points.
const CORNER_REACH: f32 = 12.0;
/// The width of a minimise, maximise or close button.
pub const CAPTION_BUTTON_WIDTH: f32 = 44.0;
/// The red behind a hovered close button, as Windows draws it.
const CLOSE_HOVER: Color32 = Color32::from_rgb(196, 43, 28);

/// The edge or corner a resize starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeEdge {
    pub fn cursor(self) -> CursorIcon {
        match self {
            Self::North => CursorIcon::ResizeNorth,
            Self::South => CursorIcon::ResizeSouth,
            Self::East => CursorIcon::ResizeEast,
            Self::West => CursorIcon::ResizeWest,
            Self::NorthEast => CursorIcon::ResizeNorthEast,
            Self::NorthWest => CursorIcon::ResizeNorthWest,
            Self::SouthEast => CursorIcon::ResizeSouthEast,
            Self::SouthWest => CursorIcon::ResizeSouthWest,
        }
    }
}

/// What a bar asks of its window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCommand {
    /// Moves the window with the pointer while the button is held.
    Drag,
    Minimize,
    ToggleMaximize,
    /// What the close button of the title bar did.
    Close,
    Resize(ResizeEdge),
}

/// The edge of `screen` whose resize band `pos` is in, a corner near the corners.
pub fn resize_edge(screen: Rect, pos: Pos2, band: f32) -> Option<ResizeEdge> {
    if !screen.contains(pos) {
        return None;
    }
    let reach = band.max(CORNER_REACH);
    let (left, right) = (pos.x < screen.left() + band, pos.x >= screen.right() - band);
    let (top, bottom) = (pos.y < screen.top() + band, pos.y >= screen.bottom() - band);
    let (near_left, near_right) = (pos.x < screen.left() + reach, pos.x >= screen.right() - reach);
    let (near_top, near_bottom) = (pos.y < screen.top() + reach, pos.y >= screen.bottom() - reach);
    Some(if (top && near_left) || (left && near_top) {
        ResizeEdge::NorthWest
    } else if (top && near_right) || (right && near_top) {
        ResizeEdge::NorthEast
    } else if (bottom && near_left) || (left && near_bottom) {
        ResizeEdge::SouthWest
    } else if (bottom && near_right) || (right && near_bottom) {
        ResizeEdge::SouthEast
    } else if top {
        ResizeEdge::North
    } else if bottom {
        ResizeEdge::South
    } else if left {
        ResizeEdge::West
    } else if right {
        ResizeEdge::East
    } else {
        return None;
    })
}

/// The empty part of bar `rect` moves the window, and a double click maximises or restores it.
/// Called before the bar's controls, which then lie over it and keep their own presses.
pub fn caption_area(ui: &mut egui::Ui, rect: Rect, window: Option<u64>, requests: &mut Vec<UiRequest>) {
    // It senses clicks alone: egui finds the widget to drag apart from the one to click, so a drag
    // sense here would take the drags that start on the buttons, which sense only clicks.
    // egui forgets the press of a click widget once the pointer moved too far for a click, so the
    // press is remembered here until the pointer moves or the button goes up.
    let id = ui.scope_id().with(("window-caption", window));
    let response = ui.interact(rect, id, Sense::click());
    let (pressed, down, dragging) = ui.input(|input| (input.pointer.primary_pressed(), input.pointer.primary_down(), input.pointer.is_decidedly_dragging() && input.pointer.delta() != Vec2::ZERO));
    let armed = if pressed { response.is_pointer_button_down_on() } else { down && ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false)) };
    ui.data_mut(|data| data.insert_temp(id, armed && !dragging));
    if response.double_clicked() {
        requests.push(UiRequest::Window { window, command: WindowCommand::ToggleMaximize });
    } else if armed && dragging {
        requests.push(UiRequest::Window { window, command: WindowCommand::Drag });
    }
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
        let hovered = response.hovered();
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

/// The resize band around `screen`, drawn last so it lies over the panels. It senses clicks too, so the
/// bars beneath do not take its presses. Nothing while the window
/// is maximised.
pub fn resize_borders(ui: &mut egui::Ui, screen: Rect, maximized: bool, window: Option<u64>, requests: &mut Vec<UiRequest>) {
    if maximized {
        return;
    }
    let band = RESIZE_BAND;
    let strips = [
        Rect::from_min_max(screen.min, Pos2::new(screen.right(), screen.top() + band)),
        Rect::from_min_max(Pos2::new(screen.left(), screen.bottom() - band), screen.max),
        Rect::from_min_max(screen.min, Pos2::new(screen.left() + band, screen.bottom())),
        Rect::from_min_max(Pos2::new(screen.right() - band, screen.top()), screen.max),
    ];
    let id = ui.scope_id().with("window-resize");
    let mut hovered = false;
    for (index, strip) in strips.into_iter().enumerate() {
        hovered |= ui.interact(strip, id.with(index), Sense::click_and_drag()).hovered();
    }
    if !hovered {
        return;
    }
    let (pos, pressed) = ui.input(|input| (input.pointer.hover_pos(), input.pointer.primary_pressed()));
    let Some(edge) = pos.and_then(|pos| resize_edge(screen, pos, band)) else { return };
    ui.ctx().set_cursor_icon(edge.cursor());
    if pressed {
        requests.push(UiRequest::Window { window, command: WindowCommand::Resize(edge) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_band_resizes_from_the_edge_or_corner_under_the_pointer() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let at = |x, y| resize_edge(screen, Pos2::new(x, y), RESIZE_BAND);
        assert_eq!(at(400.0, 1.0), Some(ResizeEdge::North));
        assert_eq!(at(400.0, 598.0), Some(ResizeEdge::South));
        assert_eq!(at(1.0, 300.0), Some(ResizeEdge::West));
        assert_eq!(at(799.0, 300.0), Some(ResizeEdge::East));
        assert_eq!(at(1.0, 1.0), Some(ResizeEdge::NorthWest));
        assert_eq!(at(10.0, 1.0), Some(ResizeEdge::NorthWest), "a corner reaches a little along the edge");
        assert_eq!(at(1.0, 10.0), Some(ResizeEdge::NorthWest));
        assert_eq!(at(795.0, 2.0), Some(ResizeEdge::NorthEast));
        assert_eq!(at(2.0, 595.0), Some(ResizeEdge::SouthWest));
        assert_eq!(at(799.0, 599.0), Some(ResizeEdge::SouthEast));
        assert_eq!(at(400.0, 300.0), None);
        assert_eq!(at(5.0, 5.0), None, "inside the band");
        assert_eq!(at(900.0, 1.0), None, "outside the window");
    }
}
