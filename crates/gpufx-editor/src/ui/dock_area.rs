//! Draws the docked panels with `egui_dock`: their tabs are dragged to another side or into
//! another stack, the bars between them resize them, and every tab but the player closes.
//!
//! Each stack has a header as Visual Studio's tool windows do: its tab bar, with a menu (float,
//! dock, auto hide, close), a pin and a close button at its right end, in the accent colour for
//! the focused stack. An unpinned panel waits as a tab of a strip along an edge of the main
//! window and slides out over the panels when clicked.

use super::{in_rect, inspector, left_panel, player, theme, timeline_panel, UiRequest};
use crate::dock::{AutoHideOpen, DockLayout, Side, Tab};
use crate::editor::EditorState;
use crate::i18n::{Language, Message};
use crate::presenter::PreviewTexture;
use egui::{Color32, Id, Margin, Rect, Sense, Stroke, UiBuilder, WidgetText};
use egui_dock::{DockArea, DockState, Style, TabViewer};

pub fn tab_title(tab: Tab) -> Message {
    match tab {
        Tab::Library => Message::PanelLibrary,
        Tab::Player => Message::PanelPlayer,
        Tab::Inspector => Message::PanelInspector,
        Tab::Timeline => Message::PanelTimeline,
    }
}

fn tab_index(tab: Tab) -> usize {
    Tab::ALL.iter().position(|other| *other == tab).unwrap_or(0)
}

struct Viewer<'a> {
    state: &'a mut EditorState,
    requests: &'a mut Vec<UiRequest>,
    preview: Option<PreviewTexture>,
}

impl TabViewer for Viewer<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> Id {
        Id::unique(("dock-tab", *tab))
    }

    fn title(&mut self, tab: &mut Tab) -> WidgetText {
        self.state.language().t(tab_title(*tab)).into()
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Tab) {
        let rect = ui.available_rect_before_wrap();
        panel_body(ui, rect, self.state, self.requests, self.preview, *tab);
    }

    fn is_closeable(&self, tab: &Tab) -> bool {
        tab.closable()
    }

    /// Every tab may be torn off into a window of its own.
    fn allowed_in_windows(&self, _tab: &mut Tab) -> bool {
        true
    }

    /// Each panel scrolls what needs it itself.
    fn scroll_bars(&self, _tab: &Tab) -> [bool; 2] {
        [false, false]
    }
}

/// Draws panel `tab` in `rect`, inside a one point border, as the panels were drawn as cards.
fn panel_body(ui: &mut egui::Ui, rect: Rect, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, tab: Tab) {
    state.ui.dock_rects[tab_index(tab)] = Some(rect);
    if rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }
    let enabled = !state.is_exporting();
    in_rect(ui, "dock-tab-body", rect.shrink(1.0), |ui| match tab {
        Tab::Library => {
            ui.add_enabled_ui(enabled, |ui| left_panel::show(ui, state, requests));
        }
        Tab::Player => player::show(ui, state, requests, preview),
        Tab::Inspector => {
            ui.add_enabled_ui(enabled, |ui| inspector::show(ui, state, requests));
        }
        Tab::Timeline => {
            ui.add_enabled_ui(enabled, |ui| timeline_panel::show(ui, state, requests));
        }
    });
}

fn style(ui: &egui::Ui) -> Style {
    let mut style = Style::from_egui(ui.style());
    style.tab.tab_body.inner_margin = Margin::ZERO;
    style.tab.tab_body.corner_radius = egui::CornerRadius::ZERO;
    style.tab_bar.corner_radius = egui::CornerRadius::ZERO;
    style.tab.tab_body.bg_fill = theme::panel();
    style.tab.tab_body.stroke = Stroke::new(1.0, theme::border());
    // The headers are painted under the bar, in the accent colour for the focused stack.
    style.tab_bar.bg_fill = Color32::TRANSPARENT;
    // Flat headers like a Visual Studio tool window: no accent fill, no outline, no rounding.
    for tab in [&mut style.tab.active, &mut style.tab.inactive, &mut style.tab.focused, &mut style.tab.hovered, &mut style.tab.active_with_kb_focus, &mut style.tab.inactive_with_kb_focus, &mut style.tab.focused_with_kb_focus] {
        tab.bg_fill = Color32::TRANSPARENT;
        tab.outline_color = Color32::TRANSPARENT;
        tab.corner_radius = egui::CornerRadius::ZERO;
        tab.text_color = theme::text();
    }
    style.separator.color_idle = theme::background();
    style.separator.color_hovered = theme::accent();
    style.separator.color_dragged = theme::accent();
    style
}

/// What a button or the menu of a panel's header asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeaderAction {
    Float,
    /// Back into the main window: a floating panel where the default layout has it, an
    /// auto-hidden one where it was docked (pinned).
    Dock,
    AutoHide,
    Close,
}

/// A button at the right end of a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum HeaderButton {
    Menu,
    Pin,
    Close,
}

/// The buttons of a header along `bar`, right to left: close (not for the player), pin, menu.
pub(super) fn header_buttons(bar: Rect, closable: bool) -> Vec<(HeaderButton, Rect)> {
    let side = bar.height().min(24.0);
    let mut right = bar.right() - 2.0;
    let mut buttons = Vec::new();
    for button in [HeaderButton::Close, HeaderButton::Pin, HeaderButton::Menu] {
        if button == HeaderButton::Close && !closable {
            continue;
        }
        let rect = Rect::from_min_size(egui::pos2(right - side, bar.center().y - side / 2.0), egui::vec2(side, side));
        buttons.push((button, rect.shrink(2.0)));
        right -= side;
    }
    buttons
}

fn header_button_id(tab: Tab, button: HeaderButton) -> Id {
    Id::unique(("dock-header", tab, button))
}

/// The id of the menu of `tab`'s header, as egui keeps it open: `Popup::default_response_id`
/// of its button, which egui 0.37 makes as below.
pub(super) fn header_menu_id(tab: Tab) -> Id {
    header_button_id(tab, HeaderButton::Menu).with("popup")
}

/// What a header can do for its panel.
#[derive(Debug, Clone, Copy)]
struct HeaderState {
    tab: Tab,
    /// Docked; `false` for an auto-hidden panel.
    pinned: bool,
    can_float: bool,
    can_dock: bool,
}

impl HeaderState {
    fn of(layout: &DockLayout, tab: Tab) -> Self {
        let place = layout.place_of(tab);
        Self { tab, pinned: place != Some(crate::dock::TabPlace::AutoHidden), can_float: layout.can_float(tab), can_dock: !matches!(place, Some(crate::dock::TabPlace::Main)) }
    }

    fn fill(&self) -> Color32 {
        theme::panel_raised()
    }

    fn ink(&self) -> Color32 {
        theme::text()
    }
}

/// Draws the buttons at the right end of header `bar`, on its fill, and the menu of the first;
/// returns what was asked.
fn header_controls(ui: &mut egui::Ui, bar: Rect, header: HeaderState, language: Language) -> Option<HeaderAction> {
    let buttons = header_buttons(bar, header.tab.closable());
    let left = buttons.iter().map(|(_, rect)| rect.left()).fold(bar.right(), f32::min) - 2.0;
    // Over the titles of the tabs that reach this far.
    ui.painter().rect_filled(Rect::from_min_max(egui::pos2(left, bar.top()), bar.max), 0.0, header.fill());
    let mut action = None;
    for (button, rect) in buttons {
        let response = ui.interact(rect, header_button_id(header.tab, button), Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 3.0, header.ink().gamma_multiply(0.2));
        }
        let stroke = Stroke::new(1.3, header.ink());
        let painter = ui.painter();
        let c = rect.center();
        match button {
            HeaderButton::Close => {
                let r = rect.width() * 0.22;
                painter.line_segment([c + egui::vec2(-r, -r), c + egui::vec2(r, r)], stroke);
                painter.line_segment([c + egui::vec2(r, -r), c + egui::vec2(-r, r)], stroke);
                if response.on_hover_text(language.t(Message::DockClose)).clicked() {
                    action = Some(HeaderAction::Close);
                }
            }
            HeaderButton::Pin => {
                draw_pin(painter, c, rect.width() * 0.24, header.pinned, stroke);
                let hint = if header.pinned { Message::DockAutoHide } else { Message::DockDock };
                if response.on_hover_text(language.t(hint)).clicked() {
                    action = Some(if header.pinned { HeaderAction::AutoHide } else { HeaderAction::Dock });
                }
            }
            HeaderButton::Menu => {
                let r = rect.width() * 0.2;
                painter.add(egui::Shape::convex_polygon(vec![c + egui::vec2(-r, -r * 0.5), c + egui::vec2(r, -r * 0.5), c + egui::vec2(0.0, r * 0.6)], header.ink(), Stroke::NONE));
                let response = response.on_hover_text(language.t(Message::DockWindowPosition));
                egui::Popup::menu(&response).show(|ui| {
                    let items = [
                        (Message::DockFloat, HeaderAction::Float, header.can_float),
                        (Message::DockDock, HeaderAction::Dock, header.can_dock),
                        (Message::DockAutoHide, HeaderAction::AutoHide, header.pinned),
                    ];
                    for (label, asked, enabled) in items {
                        if ui.add_enabled(enabled, egui::Button::new(language.t(label))).clicked() {
                            action = Some(asked);
                            ui.close();
                        }
                    }
                    // The player cannot close: its menu has no Close.
                    if header.tab.closable() {
                        ui.separator();
                        if ui.button(language.t(Message::DockClose)).clicked() {
                            action = Some(HeaderAction::Close);
                            ui.close();
                        }
                    }
                });
            }
        }
    }
    action
}

/// A pin as Visual Studio draws it: upright when pinned (docked), lying on its side when the panel
/// auto-hides.
fn draw_pin(painter: &egui::Painter, center: egui::Pos2, r: f32, pinned: bool, stroke: Stroke) {
    // Drawn upright, then turned a quarter for an unpinned one.
    let turn = |v: egui::Vec2| if pinned { center + v } else { center + egui::vec2(-v.y, v.x) };
    let head = [egui::vec2(-r * 0.6, -r), egui::vec2(r * 0.6, -r), egui::vec2(r * 0.6, r * 0.2), egui::vec2(-r * 0.6, r * 0.2)];
    painter.add(egui::Shape::closed_line(head.iter().map(|v| turn(*v)).collect(), stroke));
    painter.line_segment([turn(egui::vec2(-r, r * 0.2)), turn(egui::vec2(r, r * 0.2))], stroke);
    painter.line_segment([turn(egui::vec2(0.0, r * 0.2)), turn(egui::vec2(0.0, r * 1.2))], stroke);
}

/// Does what a header asked of `tab`, and asks to save the layout if it changed.
pub(super) fn apply_header_action(state: &mut EditorState, requests: &mut Vec<UiRequest>, tab: Tab, action: HeaderAction) {
    let layout = &mut state.ui.dock;
    match action {
        HeaderAction::Float => layout.float(tab),
        HeaderAction::Dock => layout.dock(tab),
        HeaderAction::AutoHide => layout.auto_hide(tab),
        HeaderAction::Close => layout.close(tab),
    };
    save_if_changed(state, requests);
}

/// How thick the strips of auto-hidden panels are, in points.
pub(super) const STRIP: f32 = 24.0;

/// The strips along the edges of `area` that hold auto-hidden panels, and what is left inside
/// them for the docked panels. The left and right strips run the whole height.
fn strips(area: Rect, layout: &DockLayout) -> (Vec<(Side, Rect)>, Rect) {
    let mut inner = area;
    let mut strips = Vec::new();
    for side in Side::ALL {
        if !layout.auto_hidden.iter().any(|hidden| hidden.side == side) {
            continue;
        }
        let strip = match side {
            Side::Left => {
                inner.min.x += STRIP;
                Rect::from_min_max(egui::pos2(inner.left() - STRIP, inner.top()), egui::pos2(inner.left(), inner.bottom()))
            }
            Side::Right => {
                inner.max.x -= STRIP;
                Rect::from_min_max(egui::pos2(inner.right(), inner.top()), egui::pos2(inner.right() + STRIP, inner.bottom()))
            }
            Side::Top => {
                inner.min.y += STRIP;
                Rect::from_min_max(egui::pos2(inner.left(), inner.top() - STRIP), egui::pos2(inner.right(), inner.top()))
            }
            Side::Bottom => {
                inner.max.y -= STRIP;
                Rect::from_min_max(egui::pos2(inner.left(), inner.bottom()), egui::pos2(inner.right(), inner.bottom() + STRIP))
            }
        };
        strips.push((side, strip));
    }
    (strips, inner)
}

pub(super) fn strip_tab_id(tab: Tab) -> Id {
    Id::unique(("auto-hide-tab", tab))
}

/// Where the panel slid out of the strip on `side` lies over `inner`, `size` across, at `t` of
/// its slide (1 when out).
fn flyout_rect(side: Side, size: f32, inner: Rect, t: f32) -> Rect {
    let across = if side.vertical() { inner.width() } else { inner.height() };
    let size = size.min(across * 0.9).max(across.min(80.0));
    let hidden = (1.0 - t) * size;
    match side {
        Side::Left => Rect::from_min_max(egui::pos2(inner.left() - hidden, inner.top()), egui::pos2(inner.left() + size - hidden, inner.bottom())),
        Side::Right => Rect::from_min_max(egui::pos2(inner.right() - size + hidden, inner.top()), egui::pos2(inner.right() + hidden, inner.bottom())),
        Side::Top => Rect::from_min_max(egui::pos2(inner.left(), inner.top() - hidden), egui::pos2(inner.right(), inner.top() + size - hidden)),
        Side::Bottom => Rect::from_min_max(egui::pos2(inner.left(), inner.bottom() - size + hidden), egui::pos2(inner.right(), inner.bottom() + hidden)),
    }
}

/// How wide the grip that resizes a flyout is, in points.
const FLYOUT_GRIP: f32 = 6.0;

/// The grip of flyout `rect` slid out of the strip on `side`: along its edge opposite the strip.
fn flyout_grip(side: Side, rect: Rect) -> Rect {
    match side {
        Side::Left => Rect::from_min_max(egui::pos2(rect.right() - FLYOUT_GRIP, rect.top()), rect.max),
        Side::Right => Rect::from_min_max(rect.min, egui::pos2(rect.left() + FLYOUT_GRIP, rect.bottom())),
        Side::Top => Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - FLYOUT_GRIP), rect.max),
        Side::Bottom => Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + FLYOUT_GRIP)),
    }
}

/// The size a flyout on `side` shown `shown` across takes once its grip moved by `delta`: as
/// large as [`flyout_rect`] lets it be over `inner`, and at least 80 points.
fn flyout_resized(side: Side, shown: f32, delta: egui::Vec2, inner: Rect) -> f32 {
    let across = if side.vertical() { inner.width() } else { inner.height() };
    let moved = match side {
        Side::Left => delta.x,
        Side::Right => -delta.x,
        Side::Top => delta.y,
        Side::Bottom => -delta.y,
    };
    (shown + moved).min(across * 0.9).max(80.0)
}

/// The pointer and where the press was, once `response` (over `from`) is dragged far enough out of
/// `from` to tear off, as a docked tab is out of its tab bar.
fn dragged_out(ctx: &egui::Context, response: &egui::Response, from: Rect) -> Option<(egui::Pos2, egui::Pos2)> {
    if !response.dragged() {
        return None;
    }
    let (pointer, press) = ctx.input(|input| (input.pointer.latest_pos(), input.pointer.press_origin()));
    let (pointer, press) = (pointer?, press?);
    crate::dock::crossed_tear_off(from, pointer).then_some((pointer, press))
}

/// Whether Escape this frame hides the flyout: not while a menu or a text field takes it.
fn escape_hides_flyout(escape: bool, popup_open: bool, typing: bool) -> bool {
    escape && !popup_open && !typing
}

/// Draws the strips of the auto-hidden panels and the one slid out, which opens once its strip
/// tab is clicked and goes when a press lands outside both.
fn auto_hide_ui(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, strips: &[(Side, Rect)], inner: Rect) -> Vec<(Tab, HeaderAction)> {
    let ctx = ui.ctx().clone();
    let language = state.language();
    let mut open = state.ui.dock.auto_hide_open.filter(|open| state.ui.dock.is_auto_hidden(open.tab));
    let mut open_tab_rect = None;
    // An auto-hidden panel dragged out of its strip tab or its flyout's header: where, and held how.
    let mut torn: Option<(Tab, egui::Pos2, egui::Vec2)> = None;
    let font = egui::FontId::proportional(12.0);
    for &(side, strip) in strips {
        ui.painter().rect_filled(strip, 0.0, theme::background());
        let mut along = 4.0;
        let tabs: Vec<Tab> = state.ui.dock.auto_hidden.iter().filter(|hidden| hidden.side == side).map(|hidden| hidden.tab).collect();
        for tab in tabs {
            let galley = ui.painter().layout_no_wrap(language.t(tab_title(tab)), font.clone(), theme::text());
            let length = galley.size().x + 16.0;
            let rect = if side.vertical() {
                Rect::from_min_size(egui::pos2(strip.left() + 2.0, strip.top() + along), egui::vec2(STRIP - 4.0, length))
            } else {
                Rect::from_min_size(egui::pos2(strip.left() + along, strip.top() + 2.0), egui::vec2(length, STRIP - 4.0))
            };
            along += length + 4.0;
            let response = ui.interact(rect, strip_tab_id(tab), Sense::click_and_drag());
            if torn.is_none() {
                torn = dragged_out(&ctx, &response, rect).map(|(pointer, _)| (tab, pointer, crate::dock::TEAR_OFF_GRAB));
            }
            let is_open = open.is_some_and(|open| open.tab == tab);
            // A click opens it, a second one hides it.
            if response.clicked() {
                open = if is_open { None } else { Some(AutoHideOpen { tab, focused: true, rect: None }) };
            }
            let shown = open.is_some_and(|open| open.tab == tab);
            if shown {
                open_tab_rect = Some(rect);
            }
            let fill = if shown { theme::accent_soft() } else if response.hovered() { theme::hover() } else { theme::panel_raised() };
            ui.painter().rect_filled(rect, 2.0, fill);
            // A bar along the edge of the window marks each tab, in the accent colour for the one out.
            let mark = if shown { theme::accent() } else { theme::border() };
            let edge = match side {
                Side::Left => Rect::from_min_max(rect.min, egui::pos2(rect.left() + 3.0, rect.bottom())),
                Side::Right => Rect::from_min_max(egui::pos2(rect.right() - 3.0, rect.top()), rect.max),
                Side::Top => Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + 3.0)),
                Side::Bottom => Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - 3.0), rect.max),
            };
            ui.painter().rect_filled(edge, 0.0, mark);
            let height = galley.size().y;
            if side.vertical() {
                // Turned a quarter clockwise: the text runs down the strip.
                let at = egui::pos2(rect.center().x + height / 2.0, rect.top() + 8.0);
                ui.painter().add(egui::epaint::TextShape::new(at, galley, theme::text()).with_angle(std::f32::consts::FRAC_PI_2));
            } else {
                ui.painter().galley(egui::pos2(rect.left() + 8.0, rect.center().y - height / 2.0), galley, theme::text());
            }
        }
    }
    let mut actions = Vec::new();
    if let Some(current) = open {
        let hidden = state.ui.dock.auto_hidden.iter().find(|hidden| hidden.tab == current.tab).cloned().expect("filtered above");
        // Shown at once: no slide.
        let rect = flyout_rect(hidden.side, hidden.size, inner, 1.0);
        let header = HeaderState::of(&state.ui.dock, current.tab);
        let height = style(ui).tab_bar.height;
        egui::Area::new(Id::unique("auto-hide-flyout")).order(egui::Order::Middle).fixed_pos(rect.min).constrain(false).movable(false).show(&ctx, |ui| {
            ui.set_clip_rect(rect.intersect(inner));
            ui.painter().rect_filled(rect, 0.0, theme::panel());
            let bar = Rect::from_min_size(rect.min, egui::vec2(rect.width(), height));
            ui.painter().rect_filled(bar, 0.0, header.fill());
            let title = ui.painter().layout_no_wrap(language.t(tab_title(current.tab)), egui::FontId::proportional(13.0), header.ink());
            ui.painter().galley(egui::pos2(bar.left() + 8.0, bar.center().y - title.size().y / 2.0), title, header.ink());
            // Takes the whole rectangle, so the panels under it get no hover.
            ui.allocate_rect(rect, Sense::hover());
            // Dragged by its header like a docked tab; the buttons, made after, keep their clicks.
            let drag = ui.interact(bar, Id::unique(("auto-hide-header", current.tab)), Sense::drag());
            if let Some((pointer, press)) = dragged_out(&ctx, &drag, bar) {
                // The pressed point stays under the pointer, as far as the new window's tab reaches.
                let grab = egui::vec2((press.x - bar.left()).clamp(0.0, 120.0), (press.y - bar.top()).clamp(0.0, bar.height()));
                torn = Some((current.tab, pointer, grab));
            }
            if let Some(action) = header_controls(ui, bar, header, language) {
                actions.push((current.tab, action));
            }
            // After the header and its buttons, so they do not cover the border.
            ui.painter().rect_stroke(rect, 0.0, Stroke::new(1.0, theme::border()), egui::StrokeKind::Inside);
            ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, theme::border()));
            let body = Rect::from_min_max(egui::pos2(rect.left(), bar.bottom()), rect.max);
            ui.scope_builder(UiBuilder::new().id_salt("auto-hide-body").max_rect(body), |ui| panel_body(ui, body, state, requests, preview, current.tab));
            // After the body, so its widgets do not take the edge from the grip.
            let grip = ui.interact(flyout_grip(hidden.side, rect), Id::unique(("auto-hide-grip", current.tab)), Sense::drag());
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(if hidden.side.vertical() { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
            }
            if grip.dragged() {
                let shown = if hidden.side.vertical() { rect.width() } else { rect.height() };
                state.ui.dock.resize_auto_hidden(current.tab, flyout_resized(hidden.side, shown, grip.drag_delta(), inner));
            }
        });
        open = Some(AutoHideOpen { rect: Some(rect), ..current });
    }
    if open.is_some() {
        let escape = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        if escape_hides_flyout(escape, egui::Popup::is_any_open(&ctx), ctx.text_edit_focused()) {
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            open = None;
        }
    }
    if let Some(current) = open {
        let (pointer, pressed) = ctx.input(|input| (input.pointer.hover_pos(), input.pointer.any_pressed()));
        let menu = egui::Popup::is_id_open(&ctx, header_menu_id(current.tab));
        let over = menu || pointer.is_some_and(|pointer| current.rect.is_some_and(|rect| rect.contains(pointer)) || open_tab_rect.is_some_and(|rect| rect.contains(pointer)));
        open = if pressed && !over {
            None
        } else if pressed {
            Some(AutoHideOpen { focused: true, ..current })
        } else if !current.focused && !over {
            None
        } else {
            Some(current)
        };
    }
    state.ui.dock.auto_hide_open = open;
    if let Some((tab, pointer, grab)) = torn {
        if state.ui.dock.tear_off_auto_hidden(tab, pointer, grab) {
            // The OS moves the new window from here, the button still down.
            ctx.stop_dragging();
        }
    }
    actions
}

/// Draws the tree of the main window (`window` `None`) or of floating window `window`, with the
/// strips of the auto-hidden panels around the main window's. Tabs dragged out of it wait in
/// [`crate::dock::DockLayout::tear_offs`] for a window of their own.
pub(super) fn show(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, window: Option<u64>) {
    if state.ui.dock_saved.is_none() {
        state.ui.dock_saved = Some(state.ui.dock.shape());
    }
    let (strips, inner) = match window {
        None => strips(ui.max_rect(), &state.ui.dock),
        Some(_) => (Vec::new(), ui.max_rect()),
    };
    let mut actions = Vec::new();
    in_rect(ui, "dock-tree", inner, |ui| show_tree(ui, state, requests, preview, window, &mut actions));
    if window.is_none() {
        actions.extend(auto_hide_ui(ui, state, requests, preview, &strips, inner));
    }
    for (tab, action) in actions {
        apply_header_action(state, requests, tab, action);
    }
}

/// Draws one tree of tabs with `egui_dock`, and the buttons of the headers of its stacks.
fn show_tree(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, window: Option<u64>, actions: &mut Vec<(Tab, HeaderAction)>) {
    let slot = match window {
        None => Some(&mut state.ui.dock.state),
        Some(id) => state.ui.dock.window_mut(id).map(|window| &mut window.state),
    };
    let Some(slot) = slot else { return };
    let mut dock = std::mem::replace(slot, DockState::new(Vec::new()));
    let style = style(ui);
    let base = match window {
        None => Id::unique("main-dock"),
        Some(window) => Id::unique(("floating-dock", window)),
    };
    let id = area_id(ui.ctx(), base, &dock);
    // Read before `egui_dock` draws: the widget ids of the tabs are those of the tree last drawn.
    let drag = track_dragged_tab(ui.ctx(), &dock, id);
    // Filled once `egui_dock` drew and the stacks are where they are this frame, under it.
    let fills = ui.painter().add(egui::Shape::Noop);
    DockArea::new(&mut dock)
        .id(id)
        .style(style)
        .show_add_buttons(false)
        .show_close_buttons(false)
        .tab_context_menus(false)
        .show_leaf_close_all_buttons(false)
        .show_leaf_collapse_buttons(false)
        .window_bounds(ui.max_rect())
        .show_inside(ui, &mut Viewer { state, requests, preview });
    remember_tree(ui.ctx(), base, &dock);
    // The headers: the tab bar of each stack, with its buttons at the right end.
    let language = state.language();
    let mut shapes = Vec::new();
    for (path, leaf) in dock.iter_leaves().filter(|(path, _)| path.surface.is_main()) {
        let (rect, body) = (leaf.rect, leaf.viewport);
        // Stops a point above the body, so the line under the header stays visible.
        // egui_dock draws the body's border a point inside the body (`rect_stroke_box`): the header
        // keeps to the same width.
        let bar = Rect::from_min_max(egui::pos2(body.min.x + 1.0, rect.min.y), egui::pos2(body.max.x - 1.0, body.min.y - 1.0));
        let Some(&tab) = leaf.tabs.get(leaf.active.0) else { continue };
        if !bar.is_finite() || bar.width() <= 0.0 || bar.height() <= 0.0 {
            continue;
        }
        // Read from this tree: the layout lacks it while it is drawn.
        let lonely = window.is_some() && dock.iter_all_tabs().count() <= 1;
        let header = HeaderState { tab, pinned: true, can_float: !lonely, can_dock: window.is_some() };
        shapes.push(egui::Shape::rect_filled(bar, 0.0, header.fill()));
        // With more than one tab, the open one is outlined and opens into the body, as in Visual Studio.
        let active = (leaf.tabs.len() > 1)
            .then(|| ui.ctx().read_response(tab_widget_id(id, egui_dock::TabPath::new(path.surface, path.node, leaf.active))))
            .flatten()
            .map(|title| Rect::from_min_max(egui::pos2(title.rect.min.x.max(bar.min.x), bar.min.y), egui::pos2(title.rect.max.x.min(bar.max.x), body.min.y)))
            .filter(|title| title.width() > 0.0);
        if let Some(title) = active {
            shapes.push(egui::Shape::rect_filled(title, 0.0, theme::panel()));
        }
        if let Some(action) = header_controls(ui, bar, header, language) {
            actions.push((tab, action));
        }
        // After the buttons' strip, on top of everything: the line under the header, as strong as the
        // body's border, broken under the open tab.
        for range in header_underline(bar.x_range(), active.map(|title| title.x_range())) {
            ui.painter().hline(range, body.min.y - 0.5, Stroke::new(1.0, theme::border()));
        }
        if let Some(title) = active {
            let stroke = Stroke::new(1.0, theme::border());
            let (left, right, top) = (title.left() + 0.5, title.right() - 0.5, title.top() + 0.5);
            ui.painter().line_segment([egui::pos2(left, body.min.y), egui::pos2(left, top)], stroke);
            ui.painter().line_segment([egui::pos2(left, top), egui::pos2(right, top)], stroke);
            ui.painter().line_segment([egui::pos2(right, top), egui::pos2(right, body.min.y)], stroke);
        }
        // And the sides of the header, which the body's border does not reach.
        // Without its bottom edge, which the line above draws.
        let outline = Rect::from_min_max(bar.min, egui::pos2(bar.max.x, body.min.y)).shrink(0.5);
        let stroke = Stroke::new(1.0, theme::border());
        ui.painter().line_segment([outline.left_bottom(), outline.left_top()], stroke);
        ui.painter().line_segment([outline.left_top(), outline.right_top()], stroke);
        ui.painter().line_segment([outline.right_top(), outline.right_bottom()], stroke);
    }
    ui.painter().set(fills, egui::Shape::Vec(shapes));
    // After `egui_dock` acted on the release: it may have moved the tab, which is found by value.
    tear_off_dropped(ui.ctx(), &mut dock, drag, window.is_some());
    let area = ui.max_rect();
    let live = tear_off_live(ui.ctx(), &mut dock, &mut state.ui.dock, drag, window);
    let pointer = ui.ctx().input(|input| input.pointer.latest_pos());
    let mut torn = DockLayout::take_egui_windows(&mut dock, window, pointer, ui.ctx().pixels_per_point());
    for tear_off in &mut torn {
        tear_off.live = live.then(|| held_at(drag));
    }
    state.ui.dock.tear_offs.extend(torn);
    state.ui.dock.set_area(window, area, ui.ctx().pixels_per_point());
    if let Some(over) = state.ui.dock.window_drag.and_then(|drag| drag.over).filter(|over| over.window == window) {
        draw_guides(ui, &dock, area, over.pointer);
    }
    match window {
        None => state.ui.dock.state = dock,
        Some(id) => {
            if let Some(slot) = state.ui.dock.window_mut(id) {
                slot.state = dock;
            }
            state.ui.dock.drop_empty_windows();
        }
    }
}

/// The parts of the line under a header across `bar`, left open under the open tab `active`.
fn header_underline(bar: egui::Rangef, active: Option<egui::Rangef>) -> Vec<egui::Rangef> {
    let Some(active) = active else { return vec![bar] };
    [egui::Rangef::new(bar.min, active.min.max(bar.min)), egui::Rangef::new(active.max.min(bar.max), bar.max)].into_iter().filter(|range| range.span() > 0.0).collect()
}

/// A hash of the nodes and tabs of `dock`, by index: what `egui_dock` keeps paths into.
fn tree_fingerprint(dock: &DockState<Tab>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (path, node) in dock.iter_all_nodes() {
        (path.surface.0, path.node.0, node.is_leaf(), node.is_empty(), node.is_horizontal()).hash(&mut hasher);
        node.iter_tabs().for_each(|tab| tab.hash(&mut hasher));
    }
    dock.iter_surfaces().count().hash(&mut hasher);
    hasher.finish()
}

/// The id `egui_dock` draws the tree of dock area `base` under this frame.
///
/// `egui_dock` keeps the drag it follows (`State::dnd`, and the `drag_data` and `hover_data` of
/// the frame before) in egui's memory under its id, as surface and node indices. When the app
/// changes the tree between two frames (a tab torn off live, a window docked into it, a window
/// closed or docked back mid-drag), those indices point into a tree that is gone, and
/// `egui_dock` 0.22 indexes them unchecked (`show_drag_drop_overlay`), which panics. Its state is
/// private to the crate and cannot be removed by type, so the id moves on to a new generation
/// instead whenever the tree is not the one `egui_dock` left last frame ([`remember_tree`]).
fn area_id(ctx: &egui::Context, base: Id, dock: &DockState<Tab>) -> Id {
    let (seen_key, generation_key) = (base.with("seen-tree"), base.with("generation"));
    let now = tree_fingerprint(dock);
    let generation = ctx.data_mut(|data| {
        let seen = data.get_temp::<u64>(seen_key);
        let generation = data.get_temp::<u64>(generation_key).unwrap_or(0);
        let generation = if seen.is_some_and(|seen| seen != now) { generation + 1 } else { generation };
        data.insert_temp(generation_key, generation);
        generation
    });
    base.with(("generation", generation))
}

/// Remembers the tree `egui_dock` left, right after it drew, for [`area_id`] the next frame.
fn remember_tree(ctx: &egui::Context, base: Id, dock: &DockState<Tab>) {
    let fingerprint = tree_fingerprint(dock);
    ctx.data_mut(|data| data.insert_temp(base.with("seen-tree"), fingerprint));
}

/// The tab drag of a dock area: the tab dragged in the previous frame and the one dragged now.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct TabDrag {
    previous: Option<Tab>,
    current: Option<Tab>,
    released: bool,
    /// Where the press that began the drag was, in points from the top left corner of the dock
    /// area of a window holding only the dragged tab: the point of the tab that was pressed, as
    /// if the tab were the first of a stack filling that area.
    grab: Option<egui::Vec2>,
}

/// The tab of `dock` whose widget egui is dragging, if a drag is under way.
///
/// `egui_dock` does not say which tab it drags, so its widget id is rebuilt here as
/// `egui_dock` 0.22 makes it (`show/leaf.rs`): the dock area id with the surface, node and tab
/// index. That scheme is internal, so the crate is pinned exactly and a test drags a real tab.
fn dragged_tab(ctx: &egui::Context, dock: &DockState<Tab>, id: Id) -> Option<Tab> {
    let dragging = ctx.input(|input| input.pointer.is_decidedly_dragging());
    let dragged = ctx.dragged_id().filter(|_| dragging)?;
    dock.iter_all_tabs().find(|(path, _)| tab_widget_id(id, *path) == dragged).map(|(_, tab)| *tab)
}

/// The widget id `egui_dock` 0.22 gives the title of the tab at `path` in dock area `id`.
fn tab_widget_id(id: Id, path: egui_dock::TabPath) -> Id {
    id.with((path.surface, "surface")).with((path.node, "node")).with((path.tab.0, "tab"))
}

/// Where `tab`, pressed at `press`, is held: the press in points from the corner of the tab's
/// title, moved by where the first title of a stack lies in its tab bar. A window opened with
/// only that tab, its dock area at this point under the pointer, keeps the pressed point there.
/// `None` when the title was not drawn.
fn tab_grab(ctx: &egui::Context, dock: &DockState<Tab>, id: Id, tab: Tab, press: egui::Pos2) -> Option<egui::Vec2> {
    let path = dock.find_tab(&tab)?;
    let title = ctx.read_response(tab_widget_id(id, path))?.rect;
    let first = ctx.read_response(tab_widget_id(id, egui_dock::TabPath::new(path.surface, path.node, egui_dock::TabIndex(0))))?.rect;
    let bar = crate::dock::tab_bar_rect(dock, tab)?;
    let inside = egui::vec2((press.x - title.min.x).clamp(0.0, title.width()), (press.y - title.min.y).clamp(0.0, title.height()));
    Some(egui::vec2(first.min.x - bar.min.x, title.min.y - bar.min.y) + inside)
}

/// Finds the tab dragged now and the one dragged in the previous frame, and remembers the one
/// now for the next frame. Whenever no tab is dragged the memory is cleared, so a drag cut short
/// (the focus lost mid-drag, no release seen) leaves nothing behind for a later click.
fn track_dragged_tab(ctx: &egui::Context, dock: &DockState<Tab>, id: Id) -> TabDrag {
    let key = id.with("dragged-tab");
    let current = dragged_tab(ctx, dock, id);
    let grab_key = id.with("dragged-tab-grab");
    let released = ctx.input(|input| input.pointer.primary_released());
    let previous = ctx.data_mut(|data| {
        let previous = data.remove_temp::<Option<Tab>>(key).flatten();
        if current.is_some() {
            data.insert_temp(key, current);
        }
        previous
    });
    // Measured once, when the drag begins: the title may move along its bar while dragged.
    let grab = match current {
        None => {
            ctx.data_mut(|data| data.remove_temp::<Option<egui::Vec2>>(grab_key));
            None
        }
        Some(tab) => {
            let kept = ctx.data(|data| data.get_temp::<Option<egui::Vec2>>(grab_key)).filter(|_| previous == current).flatten();
            let grab = kept.or_else(|| ctx.input(|input| input.pointer.press_origin()).and_then(|press| tab_grab(ctx, dock, id, tab, press)));
            ctx.data_mut(|data| data.insert_temp(grab_key, grab));
            grab
        }
    };
    TabDrag { previous, current, released, grab }
}

/// Tears the dragged tab off on the frame it is released over no stack (the top bar, or outside
/// the OS window: winit captures the mouse on Windows, so the release still comes). Only a tab
/// dragged in the previous frame counts. `egui_dock` itself only acts on a drop inside a stack.
fn tear_off_dropped(ctx: &egui::Context, dock: &mut DockState<Tab>, drag: TabDrag, floating: bool) {
    let (Some(tab), true) = (drag.previous, drag.released) else { return };
    let Some(pointer) = ctx.input(|input| input.pointer.latest_pos()) else { return };
    let lonely = floating && dock.iter_all_tabs().count() <= 1;
    DockLayout::detach_dropped(dock, tab, pointer, lonely);
}

/// Tears the dragged tab off while it is still dragged, once the pointer left the tab bar of its
/// stack by [`crate::dock::TEAR_OFF_MARGIN`], as Visual Studio does, even inside the window: the tab goes into a tear-off the app
/// opens under the pointer and hands to the OS to move on. A floating window's only tab moves its
/// window instead. egui's drag ends here, since the OS takes the rest. Returns whether a tab was
/// detached.
fn tear_off_live(ctx: &egui::Context, dock: &mut DockState<Tab>, layout: &mut DockLayout, drag: TabDrag, window: Option<u64>) -> bool {
    let Some(tab) = drag.current else { return false };
    let Some(pointer) = ctx.input(|input| input.pointer.latest_pos()) else { return false };
    // Before `egui_dock` moved it, the tab is still in the stack it was pulled from.
    let Some(bar) = crate::dock::tab_bar_rect(dock, tab) else { return false };
    if !crate::dock::crossed_tear_off(bar, pointer) {
        return false;
    }
    let lonely = window.is_some() && dock.iter_all_tabs().count() <= 1;
    let grab = held_at(drag);
    let detached = match window {
        Some(id) if lonely => {
            layout.native_moves.push(crate::dock::NativeMove { window: id, from: window, grab });
            false
        }
        _ => {
            if !DockLayout::detach_at(dock, tab, pointer) {
                return false;
            }
            true
        }
    };
    ctx.stop_dragging();
    detached
}

/// Where the pointer holds the window a tab of `drag` tears off into, in points from the corner of
/// its dock area.
fn held_at(drag: TabDrag) -> egui::Vec2 {
    drag.grab.unwrap_or(crate::dock::TEAR_OFF_GRAB)
}

/// The guides of a window dragged over this dock area, with the place the one under the pointer
/// would give the window's tabs. Drawn as `egui_dock` draws its overlay for a dragged tab, from
/// the same `OverlayStyle`, so both drags show the same guides in either theme.
fn draw_guides(ui: &egui::Ui, dock: &DockState<Tab>, area: egui::Rect, pointer: egui::Pos2) {
    use crate::dock::{drop_guides, drop_preview, drop_target_at};
    let overlay = style(ui).overlay;
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("dock-guides")));
    let target = drop_target_at(dock, area, pointer);
    if let Some(preview) = target.and_then(|target| drop_preview(dock, area, target)) {
        painter.rect_filled(preview, 0.0, overlay.selection_color);
    }
    for (guide, rect) in drop_guides(dock, area, pointer) {
        draw_guide_button(&painter, &overlay, rect, guide.zone, target == Some(guide));
    }
}

/// One guide button as `egui_dock` 0.22 draws it (`button_ui` in `drag_and_drop.rs`, private to
/// the crate): a bordered box, a smaller window inside with a filled title strip, a dashed line
/// splitting it for a side, and the half it gives filled with the selection color when hovered.
fn draw_guide_button(painter: &egui::Painter, overlay: &egui_dock::OverlayStyle, rect: egui::Rect, zone: crate::dock::DropZone, hovered: bool) {
    use crate::dock::DropZone;
    const DASHES: [f32; 8] = [0.0625, 0.1875, 0.3125, 0.4375, 0.5625, 0.6875, 0.8125, 0.9375];
    let stroke = Stroke::new(1.0, overlay.button_color);
    painter.rect_stroke(rect, 0.0, overlay.button_border_stroke, egui::StrokeKind::Inside);
    let rect = rect.shrink(rect.width() * 0.1);
    painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Inside);
    painter.rect_filled(egui::Rect::from_two_pos(rect.min, rect.lerp_inside(egui::vec2(1.0, 0.1))), 0.0, overlay.button_color);
    let top_bottom = matches!(zone, DropZone::Top | DropZone::Bottom);
    let along = |alpha: f32| if top_bottom { egui::vec2(alpha, 0.5) } else { egui::vec2(0.5, alpha) };
    if zone != DropZone::Center {
        for dash in DASHES.chunks(2) {
            painter.line_segment([rect.lerp_inside(along(dash[0])), rect.lerp_inside(along(dash[1]))], stroke);
        }
    }
    if hovered {
        let half = match zone {
            DropZone::Center => rect,
            DropZone::Left => egui::Rect::from_min_max(rect.min, egui::pos2(rect.center().x, rect.max.y)),
            DropZone::Right => egui::Rect::from_min_max(egui::pos2(rect.center().x, rect.min.y), rect.max),
            DropZone::Top => egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.center().y)),
            DropZone::Bottom => egui::Rect::from_min_max(egui::pos2(rect.min.x, rect.center().y), rect.max),
        };
        painter.rect_filled(half, 0.0, overlay.selection_color);
    }
}

/// Asks to save the layout if it is not the one saved last. Not while tabs torn off wait for a
/// window: the app saves the layout once it gave them one, and saving now would write it twice.
pub(super) fn save_if_changed(state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    if !state.ui.dock.tear_offs.is_empty() {
        return;
    }
    let shape = state.ui.dock.shape();
    if state.ui.dock_saved.as_ref().is_some_and(|saved| *saved != shape) {
        requests.push(UiRequest::SaveDockLayout);
    }
    state.ui.dock_saved = Some(shape);
}

/// Opens or closes `tab` from the layout menu.
pub(super) fn toggle(state: &mut EditorState, requests: &mut Vec<UiRequest>, tab: Tab) {
    state.ui.dock.toggle(tab);
    save_if_changed(state, requests);
}

/// Puts every panel back where it starts.
pub(super) fn reset(state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    // The floating windows go with their tabs: the app closes them once they leave the layout.
    state.ui.dock.reset();
    save_if_changed(state, requests);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, Rect};

    struct TestViewer;

    impl TabViewer for TestViewer {
        type Tab = Tab;

        fn id(&mut self, tab: &mut Tab) -> Id {
            Id::unique(("dock-tab", *tab))
        }

        fn title(&mut self, tab: &mut Tab) -> WidgetText {
            format!("{tab:?}").into()
        }

        fn ui(&mut self, _ui: &mut egui::Ui, _tab: &mut Tab) {}
    }

    /// One frame of a dock area holding `dock` with `events`, returning the drag seen before it drew.
    fn frame(ctx: &egui::Context, dock: &mut DockState<Tab>, events: Vec<Event>) -> TabDrag {
        let id = Id::unique("test-dock");
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))), events, ..Default::default() };
        let mut drag = TabDrag::default();
        let mut output = ctx.run_ui(raw, |ui| {
            drag = track_dragged_tab(ui.ctx(), dock, id);
            DockArea::new(dock).id(id).show_inside(ui, &mut TestViewer);
        });
        output.textures_delta.clear();
        drag
    }

    fn button(at: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    /// Presses on the first tab of the only stack and drags it down, leaving the button down.
    fn start_drag(ctx: &egui::Context, dock: &mut DockState<Tab>) -> (Pos2, TabDrag) {
        start_drag_by(ctx, dock, egui::vec2(0.0, 20.0), 6)
    }

    /// Presses on the first tab of the only stack and moves it `steps` times by `step`.
    fn start_drag_by(ctx: &egui::Context, dock: &mut DockState<Tab>, step: egui::Vec2, steps: usize) -> (Pos2, TabDrag) {
        // The tab bar runs along the top; the first tab starts after a button at its left end.
        start_drag_at(ctx, dock, egui::pos2(50.0, 12.0), step, steps)
    }

    /// Presses at `at` and moves the pointer `steps` times by `step`.
    fn start_drag_at(ctx: &egui::Context, dock: &mut DockState<Tab>, at: Pos2, step: egui::Vec2, steps: usize) -> (Pos2, TabDrag) {
        frame(ctx, dock, vec![]);
        frame(ctx, dock, vec![Event::PointerMoved(at)]);
        frame(ctx, dock, vec![Event::PointerMoved(at), button(at, true)]);
        let mut drag = TabDrag::default();
        let mut end = at;
        for index in 1..=steps {
            end = at + step * index as f32;
            drag = frame(ctx, dock, vec![Event::PointerMoved(end)]);
        }
        (end, drag)
    }

    /// Guards the widget id scheme of `egui_dock` that [`dragged_tab`] rebuilds: when an update
    /// changes it, no dragged tab is found and this fails.
    #[test]
    fn the_grip_of_a_flyout_lies_on_its_inner_edge_and_resizes_it_within_bounds() {
        let rect = Rect::from_min_max(Pos2::new(100.0, 50.0), Pos2::new(400.0, 650.0));
        assert_eq!(flyout_grip(Side::Left, rect).right(), rect.right());
        assert_eq!(flyout_grip(Side::Right, rect).left(), rect.left());
        assert_eq!(flyout_grip(Side::Top, rect).bottom(), rect.bottom());
        assert_eq!(flyout_grip(Side::Bottom, rect).top(), rect.top());
        assert!(rect.contains_rect(flyout_grip(Side::Left, rect)), "a press on the grip is a press inside the flyout");
        let inner = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 800.0));
        assert_eq!(flyout_resized(Side::Left, 300.0, egui::vec2(50.0, 0.0), inner), 350.0);
        assert_eq!(flyout_resized(Side::Right, 300.0, egui::vec2(50.0, 0.0), inner), 250.0);
        assert_eq!(flyout_resized(Side::Top, 300.0, egui::vec2(0.0, -20.0), inner), 280.0);
        assert_eq!(flyout_resized(Side::Bottom, 300.0, egui::vec2(0.0, -20.0), inner), 320.0);
        assert_eq!(flyout_resized(Side::Left, 300.0, egui::vec2(-1000.0, 0.0), inner), 80.0);
        assert_eq!(flyout_resized(Side::Left, 300.0, egui::vec2(5000.0, 0.0), inner), 900.0);
    }

    #[test]
    fn the_line_under_a_header_breaks_under_the_open_tab() {
        let bar = egui::Rangef::new(0.0, 300.0);
        assert_eq!(header_underline(bar, None), vec![bar], "a single tab: the line runs across");
        assert_eq!(header_underline(bar, Some(egui::Rangef::new(80.0, 160.0))), vec![egui::Rangef::new(0.0, 80.0), egui::Rangef::new(160.0, 300.0)]);
        assert_eq!(header_underline(bar, Some(egui::Rangef::new(0.0, 90.0))), vec![egui::Rangef::new(90.0, 300.0)], "the first tab leaves no stub");
    }

    #[test]
    fn a_strip_tab_tears_off_only_once_dragged_past_the_margin_and_a_click_stays_a_click() {
        let ctx = egui::Context::default();
        let tab = Rect::from_min_size(Pos2::new(0.0, 100.0), egui::vec2(24.0, 80.0));
        let step = |events: Vec<Event>| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))), events, ..Default::default() };
            let mut out = (None, false);
            let mut output = ctx.run_ui(raw, |ui| {
                let response = ui.interact(tab, Id::unique("strip-tab"), Sense::click_and_drag());
                out = (dragged_out(ui.ctx(), &response, tab), response.clicked());
            });
            output.textures_delta.clear();
            out
        };
        let press = Pos2::new(10.0, 120.0);
        step(vec![Event::PointerMoved(press)]);
        step(vec![button(press, true)]);
        assert_eq!(step(vec![button(press, false)]), (None, true), "a click opens or hides the flyout");
        step(vec![button(press, true)]);
        let mut torn = None;
        for x in 1..=10 {
            let (out, _) = step(vec![Event::PointerMoved(press + egui::vec2(x as f32 * 8.0, 0.0))]);
            if x * 8 <= 24 + 14 {
                assert_eq!(out, None, "within the margin at {x}");
            }
            torn = torn.or(out);
        }
        assert_eq!(torn.map(|(_, at)| at), Some(press), "torn off, with where it was pressed");
    }

    #[test]
    fn escape_hides_the_flyout_unless_a_menu_or_a_text_field_takes_it() {
        assert!(escape_hides_flyout(true, false, false));
        assert!(!escape_hides_flyout(false, false, false));
        assert!(!escape_hides_flyout(true, true, false));
        assert!(!escape_hides_flyout(true, false, true));
    }

    #[test]
    fn the_dragged_tab_is_found_by_its_widget_id() {
        let ctx = egui::Context::default();
        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let (end, drag) = start_drag(&ctx, &mut dock);
        assert_eq!(drag.current, Some(Tab::Library), "{drag:?}");
        assert_eq!(drag.previous, Some(Tab::Library), "{drag:?}");
        let released = frame(&ctx, &mut dock, vec![button(end, false)]);
        assert_eq!((released.previous, released.current, released.released), (Some(Tab::Library), None, true));
        let after = frame(&ctx, &mut dock, vec![]);
        assert_eq!(after, TabDrag::default(), "forgotten once the drag ended");
    }

    /// Presses the first tab of `dock`, starts a drag along its bar, then moves the pointer to `to`
    /// in a frame where floating window `window` (`None` for the main one) may tear it off live.
    /// Returns whether it detached the tab, what it asked, and whether egui still drags.
    fn drag_to(dock: &mut DockState<Tab>, window: Option<u64>, to: Pos2) -> (bool, DockLayout, bool) {
        let ctx = egui::Context::default();
        start_drag_by(&ctx, dock, egui::vec2(4.0, 0.0), 3);
        let area = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let id = Id::unique("test-dock");
        let mut layout = DockLayout::default();
        let mut detached = false;
        let raw = egui::RawInput { screen_rect: Some(area), events: vec![Event::PointerMoved(to)], ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            let drag = track_dragged_tab(ui.ctx(), dock, id);
            assert!(drag.current.is_some(), "the tab is dragged: {drag:?}");
            DockArea::new(dock).id(id).show_inside(ui, &mut TestViewer);
            detached = tear_off_live(ui.ctx(), dock, &mut layout, drag, window);
        });
        output.textures_delta.clear();
        (detached, layout, ctx.dragged_id().is_some())
    }

    /// The bar of the only stack of the test dock area, as drawn.
    fn bar(dock: &DockState<Tab>) -> Rect {
        crate::dock::tab_bar_rect(dock, Tab::Library).expect("drawn")
    }

    /// The point of the title pressed is where the torn-off window is held, whichever tab it was.
    #[test]
    fn the_drag_remembers_where_the_tab_was_pressed() {
        let grab_at = |tab_x: f32, dx: f32| {
            let ctx = egui::Context::default();
            let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
            frame(&ctx, &mut dock, vec![]);
            let titles: Vec<Rect> = dock.iter_all_tabs().map(|(path, _)| ctx.read_response(tab_widget_id(Id::unique("test-dock"), path)).expect("drawn").rect).collect();
            let title = if tab_x == 0.0 { titles[0] } else { titles[1] };
            let at = title.min + egui::vec2(dx, 5.0);
            let (_, drag) = start_drag_at(&ctx, &mut dock, at, egui::vec2(0.0, 20.0), 6);
            (titles[0], bar(&dock), drag.grab.expect("measured"))
        };
        let (first, bar, near) = grab_at(0.0, 4.0);
        assert_eq!(near, egui::vec2(first.min.x - bar.min.x + 4.0, first.min.y - bar.min.y + 5.0));
        let (_, _, far) = grab_at(0.0, 20.0);
        assert_eq!(far - near, egui::vec2(16.0, 0.0), "a press further right holds the window further right");
        let (_, _, second) = grab_at(1.0, 4.0);
        assert_eq!(second, near, "the second tab opens as the first of its window");
    }

    #[test]
    fn a_tab_pulled_down_from_its_bar_tears_off_inside_the_window() {
        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let (detached, layout, still_dragged) = drag_to(&mut dock, None, egui::pos2(50.0, 12.0 + 40.0));
        assert!(detached, "40 points down, far inside the window");
        assert!(!still_dragged, "the OS takes the rest of the drag");
        assert!(layout.native_moves.is_empty(), "the app asks for the move once the window is open");
        let torn = DockLayout::take_egui_windows(&mut dock, None, None, 1.0);
        assert_eq!(torn.len(), 1);
        assert_eq!(torn[0].state.iter_all_tabs().map(|(_, tab)| *tab).collect::<Vec<_>>(), vec![Tab::Library]);
    }

    #[test]
    fn a_tab_dragged_along_its_bar_or_within_the_margin_stays_in_egui_dock() {
        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let (detached, _, still_dragged) = drag_to(&mut dock, None, egui::pos2(300.0, 12.0));
        assert!(!detached && still_dragged, "reordering along the bar");

        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let ctx = egui::Context::default();
        frame(&ctx, &mut dock, vec![]);
        let below = bar(&dock).max.y + crate::dock::TEAR_OFF_MARGIN - 4.0;
        let (detached, _, still_dragged) = drag_to(&mut dock, None, egui::pos2(50.0, below));
        assert!(!detached && still_dragged, "within the margin under the bar");
    }

    #[test]
    fn the_only_tab_of_a_floating_window_dragged_out_moves_its_window() {
        let mut dock = DockState::new(vec![Tab::Player]);
        let (detached, layout, still_dragged) = drag_to(&mut dock, Some(7), egui::pos2(50.0, 12.0 + 40.0));
        assert!(!detached && !still_dragged);
        assert_eq!(layout.native_moves.iter().map(|moved| (moved.window, moved.from)).collect::<Vec<_>>(), vec![(7, Some(7))]);
        assert_eq!(dock.iter_all_tabs().count(), 1, "the tab stays in its window");
    }

    /// One frame of a dock area drawn as the app draws it, through [`area_id`].
    fn guarded_frame(ctx: &egui::Context, dock: &mut DockState<Tab>, events: Vec<Event>) {
        let base = Id::unique("guarded-dock");
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))), events, ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            let id = area_id(ui.ctx(), base, dock);
            DockArea::new(dock).id(id).show_inside(ui, &mut TestViewer);
            remember_tree(ui.ctx(), base, dock);
        });
        output.textures_delta.clear();
    }

    /// The crash of a tab dropped after a live tear-off: `egui_dock` kept the drag of a node the
    /// app took out of the tree, and indexed it on the next frame (`show/mod.rs:209`).
    #[test]
    fn a_tree_changed_by_the_app_mid_drag_does_not_crash_egui_dock() {
        let ctx = egui::Context::default();
        // Three stacks: the dragged tab sits in the last node of the tree.
        let mut dock = DockState::new(vec![Tab::Library]);
        let [_, right] = dock.main_surface_mut().split_right(egui_dock::NodeIndex::root(), 0.5, vec![Tab::Player]);
        dock.main_surface_mut().split_below(right, 0.5, vec![Tab::Inspector, Tab::Timeline]);
        guarded_frame(&ctx, &mut dock, vec![]);
        let rect = crate::dock::tab_bar_rect(&dock, Tab::Inspector).expect("drawn");
        let at = rect.left_center() + egui::vec2(40.0, 0.0);
        guarded_frame(&ctx, &mut dock, vec![Event::PointerMoved(at)]);
        guarded_frame(&ctx, &mut dock, vec![Event::PointerMoved(at), button(at, true)]);
        for step in 1..=6 {
            guarded_frame(&ctx, &mut dock, vec![Event::PointerMoved(at + egui::vec2(-30.0 * step as f32, 0.0))]);
        }
        // The app changes the tree outside `egui_dock`, as a tear-off or a docked window does.
        dock = DockState::new(vec![Tab::Library, Tab::Player, Tab::Inspector, Tab::Timeline]);
        let end = at + egui::vec2(-200.0, 0.0);
        guarded_frame(&ctx, &mut dock, vec![Event::PointerMoved(end)]);
        guarded_frame(&ctx, &mut dock, vec![button(end, false)]);
        guarded_frame(&ctx, &mut dock, vec![]);
        assert_eq!(dock.iter_all_tabs().count(), 4);
    }

    #[test]
    fn a_drag_cut_short_leaves_no_tab_for_a_later_release() {
        let ctx = egui::Context::default();
        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let (end, drag) = start_drag(&ctx, &mut dock);
        assert_eq!(drag.current, Some(Tab::Library));
        // The focus went away mid-drag: the app stops egui's drag, and no release came.
        ctx.stop_dragging();
        let lost = frame(&ctx, &mut dock, vec![Event::PointerMoved(end)]);
        assert_eq!(lost.current, None);
        let released = frame(&ctx, &mut dock, vec![button(end, false)]);
        assert_eq!(released.previous, None, "{released:?}");
    }
}