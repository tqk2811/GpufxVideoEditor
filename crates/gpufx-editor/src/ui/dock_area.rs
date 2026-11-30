//! Draws the docked panels with `egui_dock`: their tabs are dragged to another side or into
//! another stack, the bars between them resize them, and every tab but the player closes.

use super::{in_rect, inspector, left_panel, player, theme, timeline_panel, UiRequest};
use crate::dock::{DockLayout, Tab};
use crate::editor::EditorState;
use crate::i18n::Message;
use crate::presenter::PreviewTexture;
use egui::{Id, Margin, Stroke, WidgetText};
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
        self.state.ui.dock_rects[tab_index(*tab)] = Some(rect);
        if rect.width() < 2.0 || rect.height() < 2.0 {
            return;
        }
        let enabled = !self.state.is_exporting();
        let (state, requests, preview) = (&mut *self.state, &mut *self.requests, self.preview);
        // The panels draw inside a one point border, as they did as cards.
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

fn style(ui: &egui::Ui) -> Style {
    let mut style = Style::from_egui(ui.style());
    style.tab.tab_body.inner_margin = Margin::ZERO;
    style.tab.tab_body.bg_fill = theme::panel();
    style.tab.tab_body.stroke = Stroke::new(1.0, theme::border());
    style.tab_bar.bg_fill = theme::background();
    style.separator.color_idle = theme::background();
    style.separator.color_hovered = theme::accent();
    style.separator.color_dragged = theme::accent();
    style
}

/// Draws the tree of the main window (`window` `None`) or of floating window `window`. Tabs
/// dragged out of it wait in [`crate::dock::DockLayout::tear_offs`] for a window of their own.
pub(super) fn show(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, preview: Option<PreviewTexture>, window: Option<u64>) {
    if state.ui.dock_saved.is_none() {
        state.ui.dock_saved = Some(state.ui.dock.shape());
    }
    let slot = match window {
        None => Some(&mut state.ui.dock.state),
        Some(id) => state.ui.dock.window_mut(id).map(|window| &mut window.state),
    };
    let Some(slot) = slot else { return };
    let mut dock = std::mem::replace(slot, DockState::new(Vec::new()));
    let style = style(ui);
    let id = match window {
        None => Id::unique("main-dock"),
        Some(window) => Id::unique(("floating-dock", window)),
    };
    tear_off_dropped(ui.ctx(), &mut dock, id, window.is_some());
    DockArea::new(&mut dock)
        .id(id)
        .style(style)
        .show_add_buttons(false)
        .tab_context_menus(false)
        .show_leaf_close_all_buttons(false)
        .show_leaf_collapse_buttons(false)
        .window_bounds(ui.max_rect())
        .show_inside(ui, &mut Viewer { state, requests, preview });
    let pointer = ui.ctx().input(|input| input.pointer.latest_pos());
    let torn = DockLayout::take_egui_windows(&mut dock, window, pointer, ui.ctx().pixels_per_point());
    state.ui.dock.tear_offs.extend(torn);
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

/// Remembers the tab being dragged and, on the frame it is released over no stack (the top bar,
/// or outside the OS window: winit captures the mouse on Windows, so the release still comes),
/// tears it off. `egui_dock` names a tab's widget by its place in the tree, and only acts on a
/// drop inside a stack itself.
fn tear_off_dropped(ctx: &egui::Context, dock: &mut DockState<Tab>, id: Id, floating: bool) {
    let key = id.with("dragged-tab");
    let tab_id = |path: egui_dock::TabPath| id.with((path.surface, "surface")).with((path.node, "node")).with((path.tab.0, "tab"));
    let (dragging, released, pointer) = ctx.input(|input| (input.pointer.is_decidedly_dragging(), input.pointer.primary_released(), input.pointer.latest_pos()));
    if let Some(dragged) = ctx.dragged_id().filter(|_| dragging) {
        let found = dock.iter_all_tabs().map(|(path, _)| path).find(|path| tab_id(*path) == dragged);
        if let Some(path) = found {
            ctx.data_mut(|data| data.insert_temp(key, path));
        }
    }
    if !released {
        return;
    }
    let Some(path) = ctx.data_mut(|data| data.remove_temp::<egui_dock::TabPath>(key)) else { return };
    let Some(pointer) = pointer else { return };
    let lonely = floating && dock.iter_all_tabs().count() <= 1;
    DockLayout::detach_dropped(dock, path, pointer, lonely);
}

/// Asks to save the layout if it is not the one saved last.
pub(super) fn save_if_changed(state: &mut EditorState, requests: &mut Vec<UiRequest>) {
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
