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
    // Read before `egui_dock` draws: the widget ids of the tabs are those of the tree last drawn.
    let drag = track_dragged_tab(ui.ctx(), &dock, id);
    DockArea::new(&mut dock)
        .id(id)
        .style(style)
        .show_add_buttons(false)
        .tab_context_menus(false)
        .show_leaf_close_all_buttons(false)
        .show_leaf_collapse_buttons(false)
        .window_bounds(ui.max_rect())
        .show_inside(ui, &mut Viewer { state, requests, preview });
    // After `egui_dock` acted on the release: it may have moved the tab, which is found by value.
    tear_off_dropped(ui.ctx(), &mut dock, drag, window.is_some());
    let area = ui.max_rect();
    let live = tear_off_live(ui.ctx(), &mut dock, &mut state.ui.dock, drag, area, window);
    let pointer = ui.ctx().input(|input| input.pointer.latest_pos());
    let mut torn = DockLayout::take_egui_windows(&mut dock, window, pointer, ui.ctx().pixels_per_point());
    for tear_off in &mut torn {
        tear_off.live = live;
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

/// The tab drag of a dock area: the tab dragged in the previous frame and the one dragged now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct TabDrag {
    previous: Option<Tab>,
    current: Option<Tab>,
    released: bool,
}

/// The tab of `dock` whose widget egui is dragging, if a drag is under way.
///
/// `egui_dock` does not say which tab it drags, so its widget id is rebuilt here as
/// `egui_dock` 0.22 makes it (`show/leaf.rs`): the dock area id with the surface, node and tab
/// index. That scheme is internal, so the crate is pinned exactly and a test drags a real tab.
fn dragged_tab(ctx: &egui::Context, dock: &DockState<Tab>, id: Id) -> Option<Tab> {
    let tab_id = |path: egui_dock::TabPath| id.with((path.surface, "surface")).with((path.node, "node")).with((path.tab.0, "tab"));
    let dragging = ctx.input(|input| input.pointer.is_decidedly_dragging());
    let dragged = ctx.dragged_id().filter(|_| dragging)?;
    dock.iter_all_tabs().find(|(path, _)| tab_id(*path) == dragged).map(|(_, tab)| *tab)
}

/// Finds the tab dragged now and the one dragged in the previous frame, and remembers the one
/// now for the next frame. Whenever no tab is dragged the memory is cleared, so a drag cut short
/// (the focus lost mid-drag, no release seen) leaves nothing behind for a later click.
fn track_dragged_tab(ctx: &egui::Context, dock: &DockState<Tab>, id: Id) -> TabDrag {
    let key = id.with("dragged-tab");
    let current = dragged_tab(ctx, dock, id);
    let released = ctx.input(|input| input.pointer.primary_released());
    let previous = ctx.data_mut(|data| {
        let previous = data.remove_temp::<Option<Tab>>(key).flatten();
        if current.is_some() {
            data.insert_temp(key, current);
        }
        previous
    });
    TabDrag { previous, current, released }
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

/// Tears the dragged tab off while it is still dragged, once the pointer left the dock area by
/// [`crate::dock::TEAR_OFF_MARGIN`], as Visual Studio does: the tab goes into a tear-off the app
/// opens under the pointer and hands to the OS to move on. A floating window's only tab moves its
/// window instead. egui's drag ends here, since the OS takes the rest. Returns whether a tab was
/// detached.
fn tear_off_live(ctx: &egui::Context, dock: &mut DockState<Tab>, layout: &mut DockLayout, drag: TabDrag, area: egui::Rect, window: Option<u64>) -> bool {
    let Some(tab) = drag.current else { return false };
    let Some(pointer) = ctx.input(|input| input.pointer.latest_pos()) else { return false };
    if !crate::dock::crossed_tear_off(area, pointer) {
        return false;
    }
    let lonely = window.is_some() && dock.iter_all_tabs().count() <= 1;
    let detached = match window {
        Some(id) if lonely => {
            layout.native_moves.push(crate::dock::NativeMove { window: id, from: window });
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

/// The guides of a window dragged over this dock area, with the place the one under the pointer
/// would give the window's tabs.
fn draw_guides(ui: &egui::Ui, dock: &DockState<Tab>, area: egui::Rect, pointer: egui::Pos2) {
    use crate::dock::{drop_guides, drop_preview, drop_target_at, DropZone};
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("dock-guides")));
    let accent = theme::accent();
    let target = drop_target_at(dock, area, pointer);
    if let Some(preview) = target.and_then(|target| drop_preview(dock, area, target)) {
        painter.rect_filled(preview, 2.0, accent.gamma_multiply(0.25));
        painter.rect_stroke(preview, 2.0, Stroke::new(2.0, accent), egui::StrokeKind::Inside);
    }
    for (guide, rect) in drop_guides(dock, area, pointer) {
        let hovered = target == Some(guide);
        painter.rect_filled(rect, 4.0, theme::panel());
        painter.rect_stroke(rect, 4.0, Stroke::new(if hovered { 2.0 } else { 1.0 }, if hovered { accent } else { theme::border() }), egui::StrokeKind::Inside);
        // A small window in the button, filled on the side the tabs would take.
        let inner = rect.shrink(7.0);
        painter.rect_stroke(inner, 1.0, Stroke::new(1.0, theme::border()), egui::StrokeKind::Inside);
        let half = |zone: DropZone| match zone {
            DropZone::Center => inner,
            DropZone::Left => egui::Rect::from_min_max(inner.min, egui::pos2(inner.center().x, inner.max.y)),
            DropZone::Right => egui::Rect::from_min_max(egui::pos2(inner.center().x, inner.min.y), inner.max),
            DropZone::Top => egui::Rect::from_min_max(inner.min, egui::pos2(inner.max.x, inner.center().y)),
            DropZone::Bottom => egui::Rect::from_min_max(egui::pos2(inner.min.x, inner.center().y), inner.max),
        };
        painter.rect_filled(half(guide.zone).shrink(1.0), 0.0, if hovered { accent } else { accent.gamma_multiply(0.6) });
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
        frame(ctx, dock, vec![]);
        // The tab bar runs along the top; the first tab starts after a button at its left end.
        let at = egui::pos2(50.0, 12.0);
        frame(ctx, dock, vec![Event::PointerMoved(at)]);
        frame(ctx, dock, vec![Event::PointerMoved(at), button(at, true)]);
        let mut drag = TabDrag::default();
        let mut end = at;
        for step in 1..=6 {
            end = at + egui::vec2(0.0, 20.0 * step as f32);
            drag = frame(ctx, dock, vec![Event::PointerMoved(end)]);
        }
        (end, drag)
    }

    /// Guards the widget id scheme of `egui_dock` that [`dragged_tab`] rebuilds: when an update
    /// changes it, no dragged tab is found and this fails.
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

    /// Drags the first tab of `dock` out of the area, below it by `below` points, as floating
    /// window `window` (`None` for the main one), and returns what the live tear-off did.
    fn drag_out(dock: &mut DockState<Tab>, window: Option<u64>, below: f32) -> (bool, DockLayout, bool) {
        let ctx = egui::Context::default();
        start_drag(&ctx, dock);
        let area = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let out = egui::pos2(60.0, 600.0 + below);
        let id = Id::unique("test-dock");
        let mut layout = DockLayout::default();
        let mut detached = false;
        let raw = egui::RawInput { screen_rect: Some(area), events: vec![Event::PointerMoved(out)], ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            let drag = track_dragged_tab(ui.ctx(), dock, id);
            DockArea::new(dock).id(id).show_inside(ui, &mut TestViewer);
            detached = tear_off_live(ui.ctx(), dock, &mut layout, drag, area, window);
        });
        output.textures_delta.clear();
        (detached, layout, ctx.dragged_id().is_some())
    }

    #[test]
    fn a_tab_dragged_out_of_the_area_tears_off_while_still_held() {
        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let (detached, layout, still_dragged) = drag_out(&mut dock, None, crate::dock::TEAR_OFF_MARGIN + 10.0);
        assert!(detached);
        assert!(!still_dragged, "the OS takes the rest of the drag");
        assert!(layout.native_moves.is_empty(), "the app asks for the move once the window is open");
        let torn = DockLayout::take_egui_windows(&mut dock, None, None, 1.0);
        assert_eq!(torn.len(), 1);
        assert_eq!(torn[0].state.iter_all_tabs().map(|(_, tab)| *tab).collect::<Vec<_>>(), vec![Tab::Library]);

        let mut dock = DockState::new(vec![Tab::Library, Tab::Timeline]);
        let (detached, _, still_dragged) = drag_out(&mut dock, None, crate::dock::TEAR_OFF_MARGIN - 10.0);
        assert!(!detached && still_dragged, "within the margin the drag goes on in egui_dock");
    }

    #[test]
    fn the_only_tab_of_a_floating_window_dragged_out_moves_its_window() {
        let mut dock = DockState::new(vec![Tab::Player]);
        let (detached, layout, still_dragged) = drag_out(&mut dock, Some(7), crate::dock::TEAR_OFF_MARGIN + 10.0);
        assert!(!detached && !still_dragged);
        assert_eq!(layout.native_moves, vec![crate::dock::NativeMove { window: 7, from: Some(7) }]);
        assert_eq!(dock.iter_all_tabs().count(), 1, "the tab stays in its window");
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