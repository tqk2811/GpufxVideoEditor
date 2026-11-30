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
    let base = match window {
        None => Id::unique("main-dock"),
        Some(window) => Id::unique(("floating-dock", window)),
    };
    let id = area_id(ui.ctx(), base, &dock);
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
    remember_tree(ui.ctx(), base, &dock);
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