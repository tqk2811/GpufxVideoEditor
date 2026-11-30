//! Where the panels sit: an `egui_dock` tree of tabs in the main window, and the windows of their
//! own that tabs were torn off into. Each such window holds a tree of its own. The trees are saved
//! in the settings, with where each window was on the screen.

use egui_dock::{DockState, Node, NodeIndex, Surface, Tree};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A panel that can be docked. The player is always somewhere: it cannot be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    Library,
    Player,
    Inspector,
    Timeline,
}

impl Tab {
    pub const ALL: [Self; 4] = [Self::Library, Self::Player, Self::Inspector, Self::Timeline];

    pub fn closable(self) -> bool {
        self != Self::Player
    }
}

/// How much of the body the panels above the timeline take.
const MAIN_SHARE: f32 = 0.64;
/// How much of the row the library takes.
const LIBRARY_SHARE: f32 = 0.22;
/// How much of what is right of the library the player takes.
const PLAYER_SHARE: f32 = 0.74;

/// The smallest and largest window side, in physical pixels, a saved window may have.
const MIN_WINDOW_SIDE: u32 = 120;
const MAX_WINDOW_SIDE: u32 = 16384;

/// A window of its own holding torn off tabs, by its outer position and inner size in physical pixels.
#[derive(Debug, Clone)]
pub struct FloatingWindow {
    /// Names the window while the app runs; not saved.
    pub id: u64,
    pub state: DockState<Tab>,
    pub position: [i32; 2],
    pub size: [u32; 2],
}

/// Tabs dragged out of a dock area this frame, which the app turns into a window: where they were
/// dropped in points of the window they left, and the size egui gave them.
#[derive(Debug, Clone)]
pub struct TearOff {
    /// The floating window the tabs left, or `None` for the main window.
    pub from: Option<u64>,
    pub state: DockState<Tab>,
    pub at: egui::Pos2,
    pub size: egui::Vec2,
    pub pixels_per_point: f32,
    /// Torn off while the tab was still dragged: the window opens under the pointer and the OS
    /// moves it on with the button still down. Holds where the pointer holds the new window: in
    /// points from the top left corner of its dock area, so the point of the tab that was pressed
    /// stays under the pointer.
    pub live: Option<egui::Vec2>,
}

/// A monitor as (position, size) in physical pixels.
pub type MonitorRect = ([i32; 2], [u32; 2]);

/// How far, in points, the pointer dragging a tab must go out of the tab bar of its stack before
/// the tab tears off into a window of its own, as in Visual Studio.
pub const TEAR_OFF_MARGIN: f32 = 24.0;
/// Where the pointer holds a window torn off by a drag, in points from the corner of its tab bar,
/// when the point of the tab that was pressed is not known.
pub const TEAR_OFF_GRAB: egui::Vec2 = egui::vec2(48.0, 12.0);

/// Whether a tab dragged to `pointer` has left the tab bar `bar` of its stack far enough to tear
/// off. Measured from the bar, not the dock area, which covers the whole window body: a tab pulled
/// down into the panels tears off while still inside the window, and one dragged along the bar
/// is only reordered.
pub fn crossed_tear_off(bar: egui::Rect, pointer: egui::Pos2) -> bool {
    !bar.expand(TEAR_OFF_MARGIN).contains(pointer)
}

/// The tab bar of the stack holding `tab` on the main surface of `state`, as last drawn: the strip
/// of the stack above its body. `None` before the stack was drawn.
pub fn tab_bar_rect(state: &DockState<Tab>, tab: Tab) -> Option<egui::Rect> {
    let path = state.find_tab(&tab).filter(|path| path.surface.is_main())?;
    let leaf = state.leaf(path.node_path()).ok()?;
    let (rect, body) = (leaf.rect, leaf.viewport);
    let bar = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, body.min.y));
    (bar.is_finite() && bar.width() > 0.0 && bar.height() > 0.0).then_some(bar)
}

/// A side of a stack, or of a whole dock area, or its middle, that a window can be dropped on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DropZone {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

/// Where a window dropped on a dock area puts its tabs: into or beside stack `node`, or along an
/// edge of the whole area when `node` is `None` (or into it, when it holds no tab).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropTarget {
    pub node: Option<NodeIndex>,
    pub zone: DropZone,
}

/// The side of a guide button on an edge of the area, in points.
pub const GUIDE_SIZE: f32 = 32.0;
/// The gap between the guides of a stack: `egui_dock`'s `OverlayStyle::button_spacing`, which
/// `Style::from_egui` takes from egui's `icon_spacing`, so the guides of a dragged window lie as
/// those `egui_dock` shows for a dragged tab.
pub const GUIDE_GAP: f32 = 4.0;
/// The largest guide of a stack: `egui_dock`'s `OverlayStyle::max_button_size`.
const GUIDE_MAX_SIZE: f32 = 100.0;
/// How far the guides of the area's edges are from them, in points.
const GUIDE_EDGE_INSET: f32 = 8.0;
/// The share of a stack or area the dropped tabs take beside it.
const DOCKED_SHARE: f32 = 0.3;

/// The stack of the main surface of `state` under `pointer`, with where it was last drawn.
fn stack_at(state: &DockState<Tab>, pointer: egui::Pos2) -> Option<(NodeIndex, egui::Rect)> {
    state.iter_leaves().filter(|(path, _)| path.surface.is_main()).map(|(path, leaf)| (path.node, leaf.rect())).find(|(_, rect)| rect.is_finite() && rect.is_positive() && rect.contains(pointer))
}

/// The side of the guides on stack `rect`, sized as `egui_dock` sizes its overlay buttons: a
/// third of the stack, less the gaps, at most [`GUIDE_MAX_SIZE`].
pub fn stack_guide_side(rect: egui::Rect) -> f32 {
    let rect = rect.shrink(GUIDE_GAP);
    ((rect.width() - GUIDE_GAP * 2.0) / 3.0).min((rect.height() - GUIDE_GAP * 2.0) / 3.0).min(GUIDE_MAX_SIZE).max(8.0)
}

/// The guides shown while a window is dragged to `pointer` over the dock area `area` holding
/// `state`, as Visual Studio shows them: a cross of five on the stack under the pointer (its
/// middle and its sides), and one on each edge of the area. An area without tabs has one guide in
/// its middle. None when the pointer is outside the area.
pub fn drop_guides(state: &DockState<Tab>, area: egui::Rect, pointer: egui::Pos2) -> Vec<(DropTarget, egui::Rect)> {
    let mut guides = Vec::new();
    if !area.contains(pointer) {
        return guides;
    }
    let guide = |center: egui::Pos2| egui::Rect::from_center_size(center, egui::Vec2::splat(GUIDE_SIZE));
    if state.main_surface().num_tabs() == 0 {
        guides.push((DropTarget { node: None, zone: DropZone::Center }, guide(area.center())));
        return guides;
    }
    if let Some((node, rect)) = stack_at(state, pointer) {
        let center = rect.center();
        let side = stack_guide_side(rect);
        let step = side + GUIDE_GAP;
        let guide = |center: egui::Pos2| egui::Rect::from_center_size(center, egui::Vec2::splat(side));
        for (zone, offset) in [(DropZone::Center, egui::Vec2::ZERO), (DropZone::Left, egui::vec2(-step, 0.0)), (DropZone::Right, egui::vec2(step, 0.0)), (DropZone::Top, egui::vec2(0.0, -step)), (DropZone::Bottom, egui::vec2(0.0, step))] {
            guides.push((DropTarget { node: Some(node), zone }, guide(center + offset)));
        }
    }
    let inset = GUIDE_EDGE_INSET + GUIDE_SIZE / 2.0;
    let center = area.center();
    for (zone, at) in [
        (DropZone::Left, egui::pos2(area.left() + inset, center.y)),
        (DropZone::Right, egui::pos2(area.right() - inset, center.y)),
        (DropZone::Top, egui::pos2(center.x, area.top() + inset)),
        (DropZone::Bottom, egui::pos2(center.x, area.bottom() - inset)),
    ] {
        guides.push((DropTarget { node: None, zone }, guide(at)));
    }
    guides
}

/// The guide under `pointer`, if any: where a window dropped there goes.
pub fn drop_target_at(state: &DockState<Tab>, area: egui::Rect, pointer: egui::Pos2) -> Option<DropTarget> {
    drop_guides(state, area, pointer).into_iter().find(|(_, rect)| rect.contains(pointer)).map(|(target, _)| target)
}

/// The part of the area `target` gives the dropped tabs, to show before the drop.
pub fn drop_preview(state: &DockState<Tab>, area: egui::Rect, target: DropTarget) -> Option<egui::Rect> {
    let base = match target.node {
        Some(node) => state.main_surface().leaf(node).ok()?.rect(),
        None => area,
    };
    if !base.is_finite() || !base.is_positive() {
        return None;
    }
    let (width, height) = (base.width() * DOCKED_SHARE, base.height() * DOCKED_SHARE);
    Some(match target.zone {
        DropZone::Center => base,
        DropZone::Left => egui::Rect::from_min_max(base.min, egui::pos2(base.left() + width, base.bottom())),
        DropZone::Right => egui::Rect::from_min_max(egui::pos2(base.right() - width, base.top()), base.max),
        DropZone::Top => egui::Rect::from_min_max(base.min, egui::pos2(base.right(), base.top() + height)),
        DropZone::Bottom => egui::Rect::from_min_max(egui::pos2(base.left(), base.bottom() - height), base.max),
    })
}

/// Whether `tabs` can go into `tree` at `target`.
fn can_insert(tree: &Tree<Tab>, target: DropTarget) -> bool {
    if tree.num_tabs() == 0 {
        return true;
    }
    match target.node {
        Some(node) => tree.leaf(node).is_ok(),
        None => target.zone != DropZone::Center,
    }
}

/// Puts `tabs` into `tree` at `target`, which [`can_insert`] allowed.
fn insert_tabs(tree: &mut Tree<Tab>, tabs: Vec<Tab>, target: DropTarget) {
    if tree.num_tabs() == 0 {
        *tree = Tree::new(tabs);
        return;
    }
    let node = target.node.unwrap_or(NodeIndex::root());
    match target.zone {
        DropZone::Center => {
            if let Ok(leaf) = tree.leaf_mut(node) {
                let first = leaf.tabs.len();
                leaf.tabs.extend(tabs);
                let _ = leaf.set_active_tab(first);
            }
        }
        // The fraction of a split is the share of the node on the left or on top.
        DropZone::Left => {
            tree.split_left(node, DOCKED_SHARE, tabs);
        }
        DropZone::Right => {
            tree.split_right(node, 1.0 - DOCKED_SHARE, tabs);
        }
        DropZone::Top => {
            tree.split_above(node, DOCKED_SHARE, tabs);
        }
        DropZone::Bottom => {
            tree.split_below(node, 1.0 - DOCKED_SHARE, tabs);
        }
    }
}

/// Puts the whole of `source`, its splits and their fractions kept, into `tree` at `target`,
/// which [`can_insert`] allowed. A centre target only makes sense for an empty `tree`.
fn insert_subtree(tree: &mut Tree<Tab>, source: &Tree<Tab>, target: DropTarget) {
    let Some(first) = source.iter().find_map(|node| node.iter_tabs().next().copied()) else { return };
    // A stand-in tab opens the place, then the source fills it.
    let placeholder = vec![first];
    let at = if tree.num_tabs() == 0 {
        *tree = Tree::new(placeholder);
        NodeIndex::root()
    } else {
        let node = target.node.unwrap_or(NodeIndex::root());
        match target.zone {
            DropZone::Center | DropZone::Left => tree.split_left(node, DOCKED_SHARE, placeholder)[1],
            DropZone::Right => tree.split_right(node, 1.0 - DOCKED_SHARE, placeholder)[1],
            DropZone::Top => tree.split_above(node, DOCKED_SHARE, placeholder)[1],
            DropZone::Bottom => tree.split_below(node, 1.0 - DOCKED_SHARE, placeholder)[1],
        }
    };
    fill_from(tree, at, source, NodeIndex::root());
}

/// Makes leaf `at` of `tree` hold what node `from` of `source` holds, splitting it as `from` is.
fn fill_from(tree: &mut Tree<Tab>, at: NodeIndex, source: &Tree<Tab>, from: NodeIndex) {
    let split = match &source[from] {
        Node::Horizontal(split) => Some((true, split.fraction)),
        Node::Vertical(split) => Some((false, split.fraction)),
        _ => None,
    };
    let Some((horizontal, fraction)) = split else {
        let Ok(leaf) = source.leaf(from) else { return };
        let (tabs, active) = (leaf.tabs.clone(), leaf.active);
        if let Ok(target) = tree.leaf_mut(at) {
            target.tabs = tabs;
            let _ = target.set_active_tab(active);
        }
        return;
    };
    let (left, right) = (from.left(), from.right());
    let first_of = |side: NodeIndex| source.iter().enumerate().filter(|(index, _)| descends(NodeIndex(*index), side)).find_map(|(_, node)| node.iter_tabs().next().copied());
    let (Some(_), Some(second)) = (first_of(left), first_of(right)) else {
        // One side is empty: the other takes the whole place.
        let only = if first_of(left).is_some() { left } else { right };
        fill_from(tree, at, source, only);
        return;
    };
    // The fraction of a split is the share of the node on the left or on top, which `at` keeps.
    let [kept, added] = if horizontal { tree.split_right(at, fraction, vec![second]) } else { tree.split_below(at, fraction, vec![second]) };
    fill_from(tree, kept, source, left);
    fill_from(tree, added, source, right);
}

/// Where a dock area was last drawn: `window` `None` for the main window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawnArea {
    pub window: Option<u64>,
    /// In points of its window.
    pub rect: egui::Rect,
    pub pixels_per_point: f32,
}

/// The dock area under the pointer while a floating window is moved by the OS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragOver {
    /// The window of the dock area: `None` for the main window.
    pub window: Option<u64>,
    /// The pointer in points of that window.
    pub pointer: egui::Pos2,
}

/// A floating window the OS is moving, and the dock area it is over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowDrag {
    pub window: u64,
    pub over: Option<DragOver>,
}

/// A floating window the OS is to move with the pointer, the button still down, after a tab of
/// window `from` (`None` for the main window) was dragged out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeMove {
    pub window: u64,
    pub from: Option<u64>,
    /// Where the pointer holds the window, in points from the top left corner of its dock area.
    pub grab: egui::Vec2,
}

/// An edge of the main window that auto-hidden panels wait along, as tabs of a strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    /// Whether the strip of this side runs up and down the window.
    pub fn vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Where a panel waits that was not drawn in the main window when it was hidden: the edge the
    /// default layout has it nearest to.
    pub fn of(tab: Tab) -> Self {
        match tab {
            Tab::Library => Self::Left,
            Tab::Inspector => Self::Right,
            Tab::Timeline => Self::Bottom,
            Tab::Player => Self::Top,
        }
    }

    /// The edge of `area` that `rect` is nearest to; a tie goes to the edge `rect` covers the most
    /// of (a panel across the bottom goes bottom), then left, right, top, bottom.
    pub fn nearest(rect: egui::Rect, area: egui::Rect) -> Self {
        let down = rect.height() / area.height().max(1.0);
        let across = rect.width() / area.width().max(1.0);
        let gaps = [(Self::Left, rect.left() - area.left(), down), (Self::Right, area.right() - rect.right(), down), (Self::Top, rect.top() - area.top(), across), (Self::Bottom, area.bottom() - rect.bottom(), across)];
        gaps.into_iter().fold((Self::Left, f32::INFINITY, f32::NEG_INFINITY), |best, (side, gap, cover)| if gap < best.1 || (gap == best.1 && cover > best.2) { (side, gap, cover) } else { best }).0
    }
}

/// Where an auto-hidden panel was docked: into the stack of `neighbours` (`zone` centre), or on
/// side `zone` of the smallest part of the tree holding them, the split giving `fraction` to its
/// left or top part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub neighbours: Vec<Tab>,
    pub zone: DropZone,
    pub fraction: f32,
}

/// A panel taken out of the tree (unpinned), waiting as a tab of the strip on `side` of the main
/// window. It slides out `size` points wide (or high) over the panels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoHidden {
    pub tab: Tab,
    pub side: Side,
    pub size: f32,
    #[serde(default)]
    pub anchor: Option<Anchor>,
}

/// The size an auto-hidden panel slides out at when its docked size is not known, and the
/// bounds a saved size is kept in.
pub const AUTO_HIDE_SIZE: f32 = 320.0;
const AUTO_HIDE_MIN: f32 = 80.0;
const AUTO_HIDE_MAX: f32 = 4000.0;

/// The auto-hidden panel slid out now; not saved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoHideOpen {
    pub tab: Tab,
    /// Clicked: it stays out until a press lands outside it, not only while hovered.
    pub focused: bool,
    /// Where it was drawn last, in points of the main window.
    pub rect: Option<egui::Rect>,
}

/// Whether `node` is `ancestor` or lies under it.
fn descends(node: NodeIndex, ancestor: NodeIndex) -> bool {
    let mut at = Some(node);
    while let Some(index) = at {
        if index == ancestor {
            return true;
        }
        at = index.parent();
    }
    false
}

/// Where `tab` sits in `tree`, as an [`Anchor`] to put it back there. `None` for the only stack.
fn anchor_of(tree: &Tree<Tab>, tab: Tab) -> Option<Anchor> {
    let (node, _) = tree.find_tab(&tab)?;
    let leaf = tree.leaf(node).ok()?;
    if leaf.tabs.len() > 1 {
        return Some(Anchor { neighbours: leaf.tabs.iter().copied().filter(|other| *other != tab).collect(), zone: DropZone::Center, fraction: 0.5 });
    }
    let parent = node.parent()?;
    let sibling = if node.is_left() { parent.right() } else { parent.left() };
    let neighbours: Vec<Tab> = tree.iter().enumerate().filter(|(index, _)| descends(NodeIndex(*index), sibling)).flat_map(|(_, node)| node.iter_tabs().copied()).collect();
    let (horizontal, fraction) = match &tree[parent] {
        Node::Horizontal(split) => (true, split.fraction),
        Node::Vertical(split) => (false, split.fraction),
        _ => return None,
    };
    let zone = match (horizontal, node.is_left()) {
        (true, true) => DropZone::Left,
        (true, false) => DropZone::Right,
        (false, true) => DropZone::Top,
        (false, false) => DropZone::Bottom,
    };
    (!neighbours.is_empty()).then_some(Anchor { neighbours, zone, fraction })
}

/// The smallest part of `tree` holding every tab of `tabs` it still has.
fn common_node(tree: &Tree<Tab>, tabs: &[Tab]) -> Option<NodeIndex> {
    let mut nodes = tabs.iter().filter_map(|tab| tree.find_tab(tab)).map(|(node, _)| node);
    let first = nodes.next()?;
    nodes.try_fold(first, |mut common, node| {
        while !descends(node, common) {
            common = common.parent()?;
        }
        Some(common)
    })
}

/// Puts `tab` back in `tree` where `anchor` says, or where the default layout has it when the
/// neighbours are all gone.
fn restore(tree: &mut Tree<Tab>, tab: Tab, anchor: Option<&Anchor>) {
    let found = anchor.and_then(|anchor| common_node(tree, &anchor.neighbours).map(|node| (anchor, node)));
    let Some((anchor, node)) = found else {
        place(tree, tab);
        return;
    };
    let fraction = if anchor.fraction.is_finite() { anchor.fraction.clamp(0.05, 0.95) } else { 0.5 };
    match anchor.zone {
        DropZone::Center => {
            let leaf = anchor.neighbours.iter().find_map(|other| tree.find_tab(other)).map(|(node, _)| node);
            match leaf.and_then(|leaf| tree.leaf_mut(leaf).ok()) {
                Some(leaf) => {
                    leaf.tabs.push(tab);
                    let last = leaf.tabs.len() - 1;
                    let _ = leaf.set_active_tab(last);
                }
                None => place(tree, tab),
            }
        }
        DropZone::Left => {
            tree.split_left(node, fraction, vec![tab]);
        }
        DropZone::Right => {
            tree.split_right(node, fraction, vec![tab]);
        }
        DropZone::Top => {
            tree.split_above(node, fraction, vec![tab]);
        }
        DropZone::Bottom => {
            tree.split_below(node, fraction, vec![tab]);
        }
    }
}

/// Where a panel is in the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabPlace {
    Main,
    Window(u64),
    AutoHidden,
}

#[derive(Debug, Clone)]
pub struct DockLayout {
    /// The main window's tree: only its main surface is used.
    pub state: DockState<Tab>,
    pub windows: Vec<FloatingWindow>,
    /// Tear-offs waiting for the app to give them a window.
    pub tear_offs: Vec<TearOff>,
    /// Where each dock area was drawn last; not saved.
    pub areas: Vec<DrawnArea>,
    /// The floating window being moved, while the OS moves it; not saved.
    pub window_drag: Option<WindowDrag>,
    /// Windows the app starts moving with the pointer after this frame.
    pub native_moves: Vec<NativeMove>,
    /// The panels unpinned to the strips of the main window, in the order of their strips.
    pub auto_hidden: Vec<AutoHidden>,
    /// The auto-hidden panel slid out now; not saved.
    pub auto_hide_open: Option<AutoHideOpen>,
    next_id: u64,
}

impl Default for DockLayout {
    /// The library on the left, the player in the middle, the inspector on the right and the
    /// timeline across the bottom.
    fn default() -> Self {
        let mut state = DockState::new(vec![Tab::Player]);
        let surface = state.main_surface_mut();
        let [main, _timeline] = surface.split_below(NodeIndex::root(), MAIN_SHARE, vec![Tab::Timeline]);
        // The fraction of a split is the share of the node on the left or on top.
        let [player, _library] = surface.split_left(main, LIBRARY_SHARE, vec![Tab::Library]);
        surface.split_right(player, PLAYER_SHARE, vec![Tab::Inspector]);
        Self { state, windows: Vec::new(), tear_offs: Vec::new(), areas: Vec::new(), window_drag: None, native_moves: Vec::new(), auto_hidden: Vec::new(), auto_hide_open: None, next_id: 1 }
    }
}

/// Puts `tab` in `tree` where the default layout has it, as near as the tabs there allow.
fn place(tree: &mut Tree<Tab>, tab: Tab) {
    if tree.num_tabs() == 0 {
        *tree = Tree::new(vec![tab]);
        return;
    }
    let player = tree.find_tab(&Tab::Player).map(|(node, _)| node);
    let root = NodeIndex::root();
    match tab {
        Tab::Library => {
            tree.split_left(player.unwrap_or(root), LIBRARY_SHARE, vec![tab]);
        }
        Tab::Inspector => {
            tree.split_right(player.unwrap_or(root), PLAYER_SHARE, vec![tab]);
        }
        Tab::Timeline => {
            tree.split_below(root, MAIN_SHARE, vec![tab]);
        }
        Tab::Player => {
            tree.split_above(root, MAIN_SHARE, vec![tab]);
        }
    }
}

fn tabs_of(state: &DockState<Tab>) -> Vec<Tab> {
    state.iter_all_tabs().map(|(_, tab)| *tab).collect()
}

fn strip(value: &mut Value, keys: &[&str]) {
    match value {
        Value::Object(map) => {
            for key in keys {
                map.remove(*key);
            }
            map.values_mut().for_each(|value| strip(value, keys));
        }
        Value::Array(items) => items.iter_mut().for_each(|value| strip(value, keys)),
        _ => {}
    }
}

fn stripped_state(state: &DockState<Tab>, keys: &[&str]) -> Value {
    let mut value = serde_json::to_value(state).unwrap_or(Value::Null);
    strip(&mut value, keys);
    value
}

/// A saved tree with only a main surface, or nothing.
fn read_state(value: &Value) -> Option<DockState<Tab>> {
    let state: DockState<Tab> = serde_json::from_value(value.clone()).ok()?;
    // `main_surface` panics without a main surface first.
    let usable = matches!(state.iter_surfaces().next(), Some(Surface::Main(_))) && state.iter_surfaces().skip(1).all(|surface| surface.iter_all_tabs().next().is_none());
    usable.then_some(state)
}

impl DockLayout {
    /// Whether `tab` is shown, in a window or in a tear-off still waiting for one.
    pub fn is_open(&self, tab: Tab) -> bool {
        self.all_tabs().contains(&tab)
    }

    /// Every tab of the layout: the main window's first, then the windows' and the tear-offs'.
    pub fn all_tabs(&self) -> Vec<Tab> {
        let mut tabs = tabs_of(&self.state);
        for window in &self.windows {
            tabs.extend(tabs_of(&window.state));
        }
        for tear_off in &self.tear_offs {
            tabs.extend(tabs_of(&tear_off.state));
        }
        tabs.extend(self.auto_hidden.iter().map(|hidden| hidden.tab));
        tabs
    }

    /// Where `tab` is, if it is open. A tear-off waiting for its window counts as nowhere.
    pub fn place_of(&self, tab: Tab) -> Option<TabPlace> {
        if self.state.find_tab(&tab).is_some() {
            return Some(TabPlace::Main);
        }
        if let Some(window) = self.windows.iter().find(|window| window.state.find_tab(&tab).is_some()) {
            return Some(TabPlace::Window(window.id));
        }
        self.is_auto_hidden(tab).then_some(TabPlace::AutoHidden)
    }

    pub fn is_auto_hidden(&self, tab: Tab) -> bool {
        self.auto_hidden.iter().any(|hidden| hidden.tab == tab)
    }

    /// The auto-hidden panel slid out now.
    pub fn open_auto_hidden(&self) -> Option<&AutoHidden> {
        let open = self.auto_hide_open?;
        self.auto_hidden.iter().find(|hidden| hidden.tab == open.tab)
    }

    fn forget_open(&mut self, tab: Tab) {
        if self.auto_hide_open.is_some_and(|open| open.tab == tab) {
            self.auto_hide_open = None;
        }
    }

    /// Unpins `tab`: takes it out of the tree it is in and puts it on the strip of the main
    /// window's edge it was nearest to, remembering where it was docked. A tab of a floating
    /// window goes to the main window's strip too, on the side the default layout has it nearest,
    /// and is pinned into the main window. Returns whether it moved.
    pub fn auto_hide(&mut self, tab: Tab) -> bool {
        let place = self.place_of(tab);
        let main_area = self.area(None).map(|area| area.rect);
        let tree = match place {
            Some(TabPlace::Main) => &mut self.state,
            Some(TabPlace::Window(id)) => &mut self.windows.iter_mut().find(|window| window.id == id).expect("found above").state,
            _ => return false,
        };
        let path = tree.find_tab(&tab).expect("found above");
        let drawn = tree.leaf(path.node_path()).ok().map(|leaf| leaf.rect()).filter(|rect| rect.is_finite() && rect.is_positive());
        let anchor = if place == Some(TabPlace::Main) { anchor_of(tree.main_surface(), tab) } else { None };
        tree.remove_tab(path);
        let side = match (place, drawn, main_area) {
            (Some(TabPlace::Main), Some(rect), Some(area)) => Side::nearest(rect, area),
            _ => Side::of(tab),
        };
        let size = drawn.map_or(AUTO_HIDE_SIZE, |rect| if side.vertical() { rect.width() } else { rect.height() });
        self.drop_empty_windows();
        self.auto_hidden.push(AutoHidden { tab, side, size: size.clamp(AUTO_HIDE_MIN, AUTO_HIDE_MAX), anchor });
        self.auto_hide_open = None;
        true
    }

    /// Tears auto-hidden `tab` off, dragged by its strip tab or the header of its flyout: a live
    /// tear-off from the main window, whose window opens under `pointer` (points of the main
    /// window) held at `grab` and moves with it, then docks where a guide takes it as any floating
    /// window does. It opens as large as its flyout. Returns whether it was auto-hidden.
    pub fn tear_off_auto_hidden(&mut self, tab: Tab, pointer: egui::Pos2, grab: egui::Vec2) -> bool {
        let Some(index) = self.auto_hidden.iter().position(|hidden| hidden.tab == tab) else { return false };
        let hidden = self.auto_hidden.remove(index);
        self.forget_open(tab);
        let size = if hidden.side.vertical() { egui::vec2(hidden.size, 420.0) } else { egui::vec2(640.0, hidden.size) };
        let pixels_per_point = self.area(None).map_or(1.0, |area| area.pixels_per_point);
        self.tear_offs.push(TearOff { from: None, state: DockState::new(vec![tab]), at: pointer - grab, size, pixels_per_point, live: Some(grab) });
        true
    }

    /// Sets the size auto-hidden `tab` slides out at, kept in its bounds. Returns whether it changed.
    pub fn resize_auto_hidden(&mut self, tab: Tab, size: f32) -> bool {
        if !size.is_finite() {
            return false;
        }
        let Some(hidden) = self.auto_hidden.iter_mut().find(|hidden| hidden.tab == tab) else { return false };
        let size = size.clamp(AUTO_HIDE_MIN, AUTO_HIDE_MAX);
        let changed = hidden.size != size;
        hidden.size = size;
        changed
    }

    /// Pins auto-hidden `tab` back into the main window where it was docked, or where the default
    /// layout has it when that place is gone. Returns whether it was auto-hidden.
    pub fn pin(&mut self, tab: Tab) -> bool {
        let Some(index) = self.auto_hidden.iter().position(|hidden| hidden.tab == tab) else { return false };
        let hidden = self.auto_hidden.remove(index);
        restore(self.state.main_surface_mut(), tab, hidden.anchor.as_ref());
        self.forget_open(tab);
        true
    }

    /// Closes `tab` wherever it is: docked, floating or auto-hidden. The player never closes.
    /// Returns whether it closed.
    pub fn close(&mut self, tab: Tab) -> bool {
        if !tab.closable() {
            return false;
        }
        match self.place_of(tab) {
            Some(TabPlace::Main) => {
                let path = self.state.find_tab(&tab).expect("found above");
                self.state.remove_tab(path);
            }
            Some(TabPlace::Window(id)) => {
                let window = self.window_mut(id).expect("found above");
                let path = window.state.find_tab(&tab).expect("found above");
                window.state.remove_tab(path);
                self.drop_empty_windows();
            }
            Some(TabPlace::AutoHidden) => {
                self.auto_hidden.retain(|hidden| hidden.tab != tab);
                self.forget_open(tab);
            }
            None => {
                // A tear-off waiting for its window: the tab leaves it, an emptied one goes.
                let Some(tear_off) = self.tear_offs.iter_mut().find(|tear_off| tear_off.state.find_tab(&tab).is_some()) else { return false };
                let path = tear_off.state.find_tab(&tab).expect("found above");
                tear_off.state.remove_tab(path);
                self.tear_offs.retain(|tear_off| tear_off.state.iter_all_tabs().next().is_some());
            }
        }
        true
    }

    /// Puts `tab` back in the main window: a floating tab where the default layout has it, an
    /// auto-hidden one where it was docked. Returns whether it moved.
    pub fn dock(&mut self, tab: Tab) -> bool {
        match self.place_of(tab) {
            Some(TabPlace::Window(id)) => {
                let window = self.window_mut(id).expect("found above");
                let path = window.state.find_tab(&tab).expect("found above");
                window.state.remove_tab(path);
                self.drop_empty_windows();
                place(self.state.main_surface_mut(), tab);
                true
            }
            Some(TabPlace::AutoHidden) => self.pin(tab),
            _ => false,
        }
    }

    /// Whether `tab` can go into a window of its own: not when it already is the only tab of one.
    pub fn can_float(&self, tab: Tab) -> bool {
        match self.place_of(tab) {
            Some(TabPlace::Window(id)) => self.window(id).is_some_and(|window| window.state.iter_all_tabs().count() > 1),
            Some(_) => true,
            None => false,
        }
    }

    /// Takes `tab` into a window of its own: a tear-off the app opens where the tab was, at its
    /// size. Returns whether it did.
    pub fn float(&mut self, tab: Tab) -> bool {
        if !self.can_float(tab) {
            return false;
        }
        let place = self.place_of(tab);
        let from = match place {
            Some(TabPlace::Window(id)) => Some(id),
            _ => None,
        };
        let area = self.area(from);
        let pixels_per_point = area.map_or(1.0, |area| area.pixels_per_point);
        let fallback = area.map_or(egui::Pos2::ZERO, |area| area.rect.min) + egui::vec2(40.0, 40.0);
        let (at, size) = if place == Some(TabPlace::AutoHidden) {
            let index = self.auto_hidden.iter().position(|hidden| hidden.tab == tab).expect("auto-hidden");
            let hidden = self.auto_hidden.remove(index);
            self.forget_open(tab);
            (fallback, if hidden.side.vertical() { egui::vec2(hidden.size, 420.0) } else { egui::vec2(640.0, hidden.size) })
        } else {
            let tree = match from {
                None => &mut self.state,
                Some(id) => &mut self.windows.iter_mut().find(|window| window.id == id).expect("found above").state,
            };
            let path = tree.find_tab(&tab).expect("found above");
            let rect = tree.leaf(path.node_path()).ok().map(|leaf| leaf.rect()).filter(|rect| rect.is_finite() && rect.is_positive());
            tree.remove_tab(path);
            rect.map_or((fallback, egui::vec2(640.0, 420.0)), |rect| (rect.min, rect.size()))
        };
        self.tear_offs.push(TearOff { from, state: DockState::new(vec![tab]), at, size, pixels_per_point, live: None });
        self.drop_empty_windows();
        true
    }

    pub fn window(&self, id: u64) -> Option<&FloatingWindow> {
        self.windows.iter().find(|window| window.id == id)
    }

    pub fn window_mut(&mut self, id: u64) -> Option<&mut FloatingWindow> {
        self.windows.iter_mut().find(|window| window.id == id)
    }

    /// Closes `tab` wherever it is, or opens it in the main window where the default layout has it.
    /// A window left without tabs goes.
    pub fn toggle(&mut self, tab: Tab) {
        // A tab in a tear-off still waiting for its window is open too: it must not be placed again.
        if self.is_open(tab) {
            self.close(tab);
            return;
        }
        place(self.state.main_surface_mut(), tab);
    }

    /// Puts every panel back where it starts; the floating windows go. Window ids are not reused.
    pub fn reset(&mut self) {
        let next_id = self.next_id;
        *self = Self { next_id, ..Self::default() };
    }

    /// Removes the windows that hold no tab, as after their last tab was closed.
    pub fn drop_empty_windows(&mut self) {
        self.windows.retain(|window| window.state.iter_all_tabs().next().is_some());
    }

    /// The user closed window `id`: its tabs close too, but the player, which cannot close, goes
    /// back to the main window.
    pub fn close_window(&mut self, id: u64) {
        let Some(index) = self.windows.iter().position(|window| window.id == id) else { return };
        let window = self.windows.remove(index);
        for tab in tabs_of(&window.state) {
            if !tab.closable() {
                place(self.state.main_surface_mut(), tab);
            }
        }
    }

    /// Puts every tab of window `id` back in the main window, each where the default layout has it.
    pub fn dock_back(&mut self, id: u64) {
        let Some(index) = self.windows.iter().position(|window| window.id == id) else { return };
        let window = self.windows.remove(index);
        for tab in tabs_of(&window.state) {
            place(self.state.main_surface_mut(), tab);
        }
    }

    /// Gives tabs torn off a window of their own and returns its id.
    pub fn add_window(&mut self, state: DockState<Tab>, position: [i32; 2], size: [u32; 2]) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.windows.push(FloatingWindow { id, state, position, size });
        id
    }

    /// Takes the windows `egui_dock` made in `state` this frame, when tabs were dragged out of a
    /// dock area, as tear-offs. A window never drawn yet has no rectangle: then it starts at
    /// `pointer`, where the tabs were dropped.
    pub fn take_egui_windows(state: &mut DockState<Tab>, from: Option<u64>, pointer: Option<egui::Pos2>, pixels_per_point: f32) -> Vec<TearOff> {
        let indices: Vec<_> = state.iter_surfaces_indexed().filter(|(_, surface)| matches!(surface, Surface::Window(..))).map(|(index, _)| index).collect();
        let mut tear_offs = Vec::new();
        for index in indices {
            let Some(Surface::Window(tree, window)) = state.remove_surface(index) else { continue };
            if tree.num_tabs() == 0 {
                continue;
            }
            let rect = window.rect();
            let (at, size) = if rect.is_finite() && rect.is_positive() { (rect.min, rect.size()) } else { (pointer.unwrap_or_default(), egui::vec2(640.0, 420.0)) };
            let mut torn = DockState::new(Vec::new());
            *torn.main_surface_mut() = tree;
            tear_offs.push(TearOff { from, state: torn, at, size, pixels_per_point, live: None });
        }
        tear_offs
    }

    /// Detaches `dragged` into an `egui_dock` window at `pointer` when a tab drag ended over no
    /// stack of `state`: `egui_dock` only makes a window when the drop lands inside a stack, so a
    /// drop on the top bar or outside the OS window would do nothing. A window's only tab stays,
    /// since tearing it off would only move the window. Returns whether it detached.
    ///
    /// The tab is looked up by value where it is now, so a move `egui_dock` made this frame
    /// cannot leave a stale path.
    pub fn detach_dropped(state: &mut DockState<Tab>, dragged: Tab, pointer: egui::Pos2, lonely: bool) -> bool {
        if lonely || state.iter_leaves().any(|(_, leaf)| leaf.rect().contains(pointer)) {
            return false;
        }
        Self::detach_at(state, dragged, pointer)
    }

    /// Detaches `tab`, if the main surface of `state` holds it, into an `egui_dock` window at
    /// `at`, for [`Self::take_egui_windows`] to take.
    pub fn detach_at(state: &mut DockState<Tab>, tab: Tab, at: egui::Pos2) -> bool {
        let Some(path) = state.find_tab(&tab).filter(|path| path.surface.is_main()) else { return false };
        let Ok(leaf) = state.leaf(path.node_path()) else { return false };
        let size = leaf.rect().size();
        let size = if size.is_finite() && size.x > 0.0 && size.y > 0.0 { size } else { egui::vec2(640.0, 420.0) };
        state.detach_tab(path, egui::Rect::from_min_size(at, size));
        true
    }

    /// Remembers where the dock area of `window` (`None` for the main window) was drawn.
    pub fn set_area(&mut self, window: Option<u64>, rect: egui::Rect, pixels_per_point: f32) {
        self.areas.retain(|area| area.window != window);
        self.areas.push(DrawnArea { window, rect, pixels_per_point });
    }

    /// Where the dock area of `window` was drawn last.
    pub fn area(&self, window: Option<u64>) -> Option<DrawnArea> {
        self.areas.iter().find(|area| area.window == window).copied()
    }

    /// The tree of `window`, `None` for the main window.
    pub fn tree(&self, window: Option<u64>) -> Option<&DockState<Tab>> {
        match window {
            None => Some(&self.state),
            Some(id) => self.window(id).map(|window| &window.state),
        }
    }

    /// The guide under the pointer of `over`, where a window dropped now would go.
    pub fn drop_target(&self, over: DragOver) -> Option<DropTarget> {
        let area = self.area(over.window)?;
        drop_target_at(self.tree(over.window)?, area.rect, over.pointer)
    }

    /// Moves every tab of floating window `id` into the tree of `into` (`None` for the main
    /// window) at `target`, and removes the window. Beside a stack or an edge the window's splits go in
    /// whole; into a stack its tabs join that stack. Returns
    /// whether they moved; nothing changes when the target is not there.
    pub fn dock_window_into(&mut self, id: u64, into: Option<u64>, target: DropTarget) -> bool {
        if into == Some(id) {
            return false;
        }
        let Some(index) = self.windows.iter().position(|window| window.id == id) else { return false };
        let usable = self.tree(into).is_some_and(|tree| can_insert(tree.main_surface(), target));
        if !usable {
            return false;
        }
        let window = self.windows.remove(index);
        let tabs = tabs_of(&window.state);
        if tabs.is_empty() {
            return true;
        }
        let tree = match into {
            None => &mut self.state,
            Some(other) => &mut self.window_mut(other).expect("checked above").state,
        };
        let tree = tree.main_surface_mut();
        // Into a stack the tabs merge; anywhere else the window's splits go in whole.
        let merge = target.zone == DropZone::Center && tree.num_tabs() > 0;
        if merge {
            insert_tabs(tree, tabs, target);
        } else {
            insert_subtree(tree, window.state.main_surface(), target);
        }
        true
    }

    /// Moves each saved window onto the monitor it overlaps most, shrunk to fit; a window that
    /// overlaps none goes on the first monitor. With no monitor or a size that makes no sense, the
    /// window's tabs go back to the main window.
    pub fn fit_onto(&mut self, monitors: &[MonitorRect]) {
        let unusable: Vec<u64> = self
            .windows
            .iter_mut()
            .filter_map(|window| match fit_window(window.position, window.size, monitors) {
                Some((position, size)) => {
                    window.position = position;
                    window.size = size;
                    None
                }
                None => Some(window.id),
            })
            .collect();
        for id in unusable {
            self.dock_back(id);
        }
    }

    /// The layout as the settings keep it, without where the trees were last drawn: a node never
    /// drawn has an infinite rectangle, which JSON cannot hold.
    pub fn to_json(&self) -> Value {
        self.value(&["rect", "viewport", "scroll"])
    }

    /// The layout without what changes as it is drawn or clicked, so a window resize or a click in
    /// a panel alone changes nothing.
    pub fn shape(&self) -> Value {
        self.value(&["rect", "viewport", "scroll", "focused_node", "focused_surface"])
    }

    fn value(&self, keys: &[&str]) -> Value {
        let windows: Vec<Value> = self.windows.iter().map(|window| json!({"tabs": stripped_state(&window.state, keys), "position": window.position, "size": window.size})).collect();
        json!({"main": stripped_state(&self.state, keys), "windows": windows, "autoHidden": serde_json::to_value(&self.auto_hidden).unwrap_or(Value::Null)})
    }

    /// A saved layout, if it can be used: its main tree reads, it holds the player and no panel
    /// twice. A window that does not read is left out: its tabs go to the main window if they
    /// read, a window without tabs is dropped. Where the windows go is checked at startup by
    /// [`Self::fit_onto`].
    pub fn from_json(value: &Value) -> Option<Self> {
        let state = read_state(value.get("main")?)?;
        let mut layout = Self { state, windows: Vec::new(), ..Self::default() };
        for window in value.get("windows").and_then(Value::as_array).cloned().unwrap_or_default() {
            let Some(state) = window.get("tabs").and_then(read_state) else { continue };
            if state.iter_all_tabs().next().is_none() {
                continue;
            }
            let position = window.get("position").and_then(|value| serde_json::from_value::<[i32; 2]>(value.clone()).ok());
            let size = window.get("size").and_then(|value| serde_json::from_value::<[u32; 2]>(value.clone()).ok());
            match (position, size) {
                (Some(position), Some(size)) => {
                    layout.add_window(state, position, size);
                }
                _ => {
                    for tab in tabs_of(&state) {
                        place(layout.state.main_surface_mut(), tab);
                    }
                }
            }
        }
        // An entry that does not read, or whose size makes no sense, is left out.
        for entry in value.get("autoHidden").and_then(Value::as_array).cloned().unwrap_or_default() {
            let Ok(mut hidden) = serde_json::from_value::<AutoHidden>(entry) else { continue };
            if !hidden.size.is_finite() {
                continue;
            }
            hidden.size = hidden.size.clamp(AUTO_HIDE_MIN, AUTO_HIDE_MAX);
            layout.auto_hidden.push(hidden);
        }
        let tabs = layout.all_tabs();
        let unique = Tab::ALL.iter().all(|tab| tabs.iter().filter(|other| *other == tab).count() <= 1);
        (unique && tabs.contains(&Tab::Player)).then_some(layout)
    }
}

/// Where a window at `position` of `size` goes on `monitors`, or `None` when it cannot be shown.
pub fn fit_window(position: [i32; 2], size: [u32; 2], monitors: &[MonitorRect]) -> Option<([i32; 2], [u32; 2])> {
    let valid = |side: u32| (MIN_WINDOW_SIDE..=MAX_WINDOW_SIDE).contains(&side);
    if !valid(size[0]) || !valid(size[1]) {
        return None;
    }
    let overlap = |(origin, extent): &MonitorRect| {
        let side = |axis: usize| {
            let start = position[axis].max(origin[axis]) as i64;
            let end = (position[axis] as i64 + size[axis] as i64).min(origin[axis] as i64 + extent[axis] as i64);
            (end - start).max(0)
        };
        side(0) * side(1)
    };
    let best = monitors.iter().filter(|monitor| overlap(monitor) > 0).max_by_key(|monitor| overlap(monitor)).or_else(|| monitors.first())?;
    let (origin, extent) = *best;
    let fitted = [size[0].min(extent[0]), size[1].min(extent[1])];
    let clamp = |axis: usize| {
        let max = origin[axis] as i64 + extent[axis] as i64 - fitted[axis] as i64;
        (position[axis] as i64).clamp(origin[axis] as i64, max) as i32
    };
    Some(([clamp(0), clamp(1)], fitted))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: MonitorRect = ([0, 0], [1920, 1080]);

    fn torn(tabs: Vec<Tab>) -> DockState<Tab> {
        DockState::new(tabs)
    }

    /// The default layout with `tabs` moved into a window of their own.
    fn with_window(tabs: &[Tab]) -> (DockLayout, u64) {
        let mut layout = DockLayout::default();
        for tab in tabs {
            let path = layout.state.find_tab(tab).unwrap();
            layout.state.remove_tab(path);
        }
        let id = layout.add_window(torn(tabs.to_vec()), [100, 100], [800, 600]);
        (layout, id)
    }

    #[test]
    fn the_default_layout_holds_every_panel_once() {
        let layout = DockLayout::default();
        for tab in Tab::ALL {
            assert!(layout.is_open(tab), "{tab:?}");
        }
        assert_eq!(layout.all_tabs().len(), 4);
    }

    #[test]
    fn a_closed_panel_comes_back_and_the_player_never_closes() {
        let mut layout = DockLayout::default();
        for tab in [Tab::Library, Tab::Inspector, Tab::Timeline] {
            layout.toggle(tab);
            assert!(!layout.is_open(tab), "{tab:?}");
            layout.toggle(tab);
            assert!(layout.is_open(tab), "{tab:?}");
        }
        layout.toggle(Tab::Player);
        assert!(layout.is_open(Tab::Player));
        assert_eq!(layout.all_tabs().len(), 4);
    }

    #[test]
    fn the_layout_reads_back_what_it_wrote() {
        let mut layout = DockLayout::default();
        layout.toggle(Tab::Inspector);
        let back = DockLayout::from_json(&layout.to_json()).expect("usable");
        assert!(!back.is_open(Tab::Inspector));
        assert!(back.is_open(Tab::Library) && back.is_open(Tab::Player) && back.is_open(Tab::Timeline));
    }

    #[test]
    fn a_window_reads_back_with_its_tabs_and_place() {
        let (layout, _) = with_window(&[Tab::Player, Tab::Timeline]);
        let back = DockLayout::from_json(&layout.to_json()).expect("usable");
        assert_eq!(back.windows.len(), 1);
        let window = &back.windows[0];
        assert_eq!((window.position, window.size), ([100, 100], [800, 600]));
        assert_eq!(tabs_of(&window.state), vec![Tab::Player, Tab::Timeline]);
        assert_eq!(back.shape(), layout.shape());
    }

    #[test]
    fn an_unusable_layout_is_refused() {
        assert!(DockLayout::from_json(&json!({"nothing": 1})).is_none());
        assert!(DockLayout::from_json(&Value::Null).is_none());
        let only = |state: DockState<Tab>| DockLayout { state, ..DockLayout::default() };
        assert!(DockLayout::from_json(&only(torn(vec![Tab::Timeline])).to_json()).is_none(), "no player");
        assert!(DockLayout::from_json(&only(torn(vec![Tab::Player, Tab::Player])).to_json()).is_none(), "twice");
        let mut layout = DockLayout::default();
        layout.add_window(torn(vec![Tab::Timeline]), [0, 0], [400, 300]);
        assert!(DockLayout::from_json(&layout.to_json()).is_none(), "a panel in a window and in the main window");
    }

    #[test]
    fn a_broken_window_is_left_out_and_the_rest_of_the_layout_kept() {
        let mut empty = DockLayout::default();
        empty.windows.push(FloatingWindow { id: 5, state: torn(Vec::new()), position: [0, 0], size: [400, 300] });
        let back = DockLayout::from_json(&empty.to_json()).expect("a window without tabs is dropped");
        assert!(back.windows.is_empty());
        assert_eq!(back.all_tabs().len(), 4);

        // A window whose place does not read: its tabs go back to the main window.
        let (layout, _) = with_window(&[Tab::Player, Tab::Timeline]);
        let mut value = layout.to_json();
        value["windows"][0]["size"] = json!("big");
        let back = DockLayout::from_json(&value).expect("usable");
        assert!(back.windows.is_empty());
        assert!(back.state.find_tab(&Tab::Player).is_some() && back.state.find_tab(&Tab::Timeline).is_some());
        assert_eq!(back.all_tabs().len(), 4);

        // A window whose tabs do not read is dropped; one that read is kept.
        let (mut layout, _) = with_window(&[Tab::Timeline]);
        layout.add_window(torn(vec![]), [0, 0], [400, 300]);
        let mut value = layout.to_json();
        value["windows"][1]["tabs"] = json!(42);
        let back = DockLayout::from_json(&value).expect("usable");
        assert_eq!(back.windows.len(), 1);
        assert_eq!(tabs_of(&back.windows[0].state), vec![Tab::Timeline]);

        // The checks still apply after the recovery: the player held only by a broken window is lost.
        let (layout, _) = with_window(&[Tab::Player]);
        let mut value = layout.to_json();
        value["windows"][0]["tabs"] = json!(42);
        assert!(DockLayout::from_json(&value).is_none(), "no player left");
    }

    #[test]
    fn the_tabs_of_a_tear_off_count_as_open() {
        let mut layout = DockLayout::default();
        let path = layout.state.find_tab(&Tab::Inspector).unwrap();
        layout.state.remove_tab(path);
        layout.tear_offs.push(TearOff { from: None, state: torn(vec![Tab::Inspector]), at: egui::Pos2::ZERO, size: egui::vec2(100.0, 100.0), pixels_per_point: 1.0, live: None });
        assert!(layout.is_open(Tab::Inspector));
        assert_eq!(layout.all_tabs().len(), 4);
    }

    #[test]
    fn a_window_with_splits_docked_beside_a_stack_keeps_its_splits() {
        let (mut layout, _) = with_window(&[]);
        layout.windows.clear();
        for tab in [Tab::Library, Tab::Inspector, Tab::Timeline] {
            let path = layout.state.find_tab(&tab).unwrap();
            layout.state.remove_tab(path);
        }
        let mut window = torn(vec![Tab::Library]);
        window.main_surface_mut().split_below(NodeIndex::root(), 0.25, vec![Tab::Inspector, Tab::Timeline]);
        let id = layout.add_window(window, [0, 0], [800, 600]);
        let player = layout.state.main_surface().find_tab(&Tab::Player).unwrap().0;
        assert!(layout.dock_window_into(id, None, DropTarget { node: Some(player), zone: DropZone::Right }));
        let tree = layout.state.main_surface();
        let (library, _) = tree.find_tab(&Tab::Library).unwrap();
        let (inspector, _) = tree.find_tab(&Tab::Inspector).unwrap();
        assert_ne!(library, inspector, "the window's two stacks stay apart");
        assert_eq!(tree.find_tab(&Tab::Timeline).unwrap().0, inspector, "a stack keeps its tabs together");
        let parent = library.parent().unwrap();
        assert_eq!(inspector.parent(), Some(parent));
        match &tree[parent] {
            Node::Vertical(split) => assert_eq!(split.fraction, 0.25),
            _ => panic!("the window's split is lost"),
        }
        assert!(library.is_left(), "the library stays on top");
    }

    #[test]
    fn a_resized_flyout_keeps_its_size_in_bounds_and_saves_it() {
        let mut layout = DockLayout::default();
        assert!(layout.auto_hide(Tab::Library));
        assert!(layout.resize_auto_hidden(Tab::Library, 450.0));
        assert!(!layout.resize_auto_hidden(Tab::Library, 450.0), "the same size changes nothing");
        assert!(layout.resize_auto_hidden(Tab::Library, 10.0));
        assert_eq!(layout.auto_hidden[0].size, AUTO_HIDE_MIN);
        assert!(layout.resize_auto_hidden(Tab::Library, 1.0e6));
        assert_eq!(layout.auto_hidden[0].size, AUTO_HIDE_MAX);
        assert!(!layout.resize_auto_hidden(Tab::Library, f32::NAN));
        assert!(!layout.resize_auto_hidden(Tab::Inspector, 300.0), "a docked panel has no flyout");
        layout.resize_auto_hidden(Tab::Library, 450.0);
        let read = DockLayout::from_json(&layout.to_json()).unwrap();
        assert_eq!(read.auto_hidden[0].size, 450.0);
    }

    #[test]
    fn an_auto_hidden_panel_dragged_away_tears_off_live_at_its_flyout_size() {
        let mut layout = DockLayout::default();
        layout.set_area(None, egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0)), 1.5);
        assert!(layout.auto_hide(Tab::Library));
        layout.resize_auto_hidden(Tab::Library, 350.0);
        layout.auto_hide_open = Some(AutoHideOpen { tab: Tab::Library, focused: true, rect: None });
        assert!(layout.tear_off_auto_hidden(Tab::Library, egui::pos2(500.0, 300.0), egui::vec2(40.0, 10.0)));
        assert!(!layout.is_auto_hidden(Tab::Library));
        assert!(layout.auto_hide_open.is_none(), "its flyout goes");
        let tear_off = &layout.tear_offs[0];
        assert_eq!(tabs_of(&tear_off.state), vec![Tab::Library]);
        assert_eq!(tear_off.live, Some(egui::vec2(40.0, 10.0)), "the window moves with the pointer");
        assert_eq!(tear_off.at, egui::pos2(460.0, 290.0));
        assert_eq!(tear_off.size.x, 350.0);
        assert_eq!(tear_off.pixels_per_point, 1.5);
        assert_eq!(layout.all_tabs().iter().filter(|tab| **tab == Tab::Library).count(), 1);
        assert!(!layout.tear_off_auto_hidden(Tab::Inspector, egui::Pos2::ZERO, egui::Vec2::ZERO), "only an auto-hidden panel");
    }

    #[test]
    fn toggling_a_panel_waiting_in_a_tear_off_closes_it_and_never_duplicates_it() {
        let mut layout = DockLayout::default();
        assert!(layout.float(Tab::Inspector));
        assert_eq!(layout.tear_offs.len(), 1);
        layout.toggle(Tab::Inspector);
        assert!(!layout.all_tabs().contains(&Tab::Inspector), "the menu closed the waiting panel");
        assert!(layout.tear_offs.is_empty(), "the emptied tear-off goes");
        // The player cannot close: toggling it while it waits leaves it there, once.
        assert!(layout.float(Tab::Player));
        layout.toggle(Tab::Player);
        assert_eq!(layout.all_tabs().iter().filter(|tab| **tab == Tab::Player).count(), 1);
    }

    #[test]
    fn closing_a_window_closes_its_panels_but_returns_the_player() {
        let (mut layout, id) = with_window(&[Tab::Player, Tab::Inspector]);
        layout.close_window(id);
        assert!(layout.windows.is_empty());
        assert!(layout.state.find_tab(&Tab::Player).is_some(), "the player is back in the main window");
        assert!(!layout.is_open(Tab::Inspector), "the inspector closed, so the layout menu shows it unchecked");
        layout.toggle(Tab::Inspector);
        assert!(layout.state.find_tab(&Tab::Inspector).is_some(), "the layout menu opens it again in the main window");
        assert_eq!(layout.all_tabs().len(), 4);
    }

    #[test]
    fn a_panel_closed_in_a_window_is_unchecked_and_its_empty_window_goes() {
        let (mut layout, _) = with_window(&[Tab::Library]);
        assert!(layout.is_open(Tab::Library));
        layout.toggle(Tab::Library);
        assert!(!layout.is_open(Tab::Library));
        assert!(layout.windows.is_empty());
        layout.toggle(Tab::Library);
        assert!(layout.state.find_tab(&Tab::Library).is_some());
    }

    #[test]
    fn the_player_in_a_window_cannot_be_closed_from_the_menu() {
        let (mut layout, _) = with_window(&[Tab::Player]);
        layout.toggle(Tab::Player);
        assert_eq!(layout.windows.len(), 1);
        assert!(layout.is_open(Tab::Player));
    }

    #[test]
    fn docking_back_returns_every_panel_to_the_main_window() {
        let (mut layout, id) = with_window(&[Tab::Player, Tab::Library, Tab::Timeline]);
        layout.dock_back(id);
        assert!(layout.windows.is_empty());
        for tab in Tab::ALL {
            assert!(layout.state.find_tab(&tab).is_some(), "{tab:?}");
        }
        assert_eq!(layout.all_tabs().len(), 4);
    }

    #[test]
    fn a_panel_goes_back_into_an_empty_main_window() {
        let mut layout = DockLayout::default();
        let tabs = tabs_of(&layout.state);
        *layout.state.main_surface_mut() = Tree::new(Vec::new());
        let id = layout.add_window(torn(tabs), [0, 0], [800, 600]);
        layout.dock_back(id);
        assert_eq!(tabs_of(&layout.state).len(), 4);
    }

    #[test]
    fn a_window_dragged_out_becomes_a_tear_off() {
        let mut state = DockLayout::default().state;
        let path = state.find_tab(&Tab::Inspector).unwrap();
        state.remove_tab(path);
        state.add_window(vec![Tab::Inspector]);
        let taken = DockLayout::take_egui_windows(&mut state, None, Some(egui::pos2(30.0, 40.0)), 1.5);
        assert_eq!(taken.len(), 1);
        assert_eq!(tabs_of(&taken[0].state), vec![Tab::Inspector]);
        assert_eq!(taken[0].at, egui::pos2(30.0, 40.0), "never drawn: it starts where it was dropped");
        assert!(state.iter_surfaces().skip(1).all(|surface| surface.iter_all_tabs().next().is_none()));
        assert!(state.find_tab(&Tab::Inspector).is_none());
    }

    #[test]
    fn a_tab_dropped_over_no_stack_is_torn_off() {
        let mut state = DockLayout::default().state;
        // Never drawn: every stack's rectangle is empty, so any point is over none.
        assert!(DockLayout::detach_dropped(&mut state, Tab::Inspector, egui::pos2(-200.0, 50.0), false));
        let taken = DockLayout::take_egui_windows(&mut state, None, None, 1.0);
        assert_eq!(taken.len(), 1);
        assert_eq!(tabs_of(&taken[0].state), vec![Tab::Inspector]);
        assert!(state.find_tab(&Tab::Inspector).is_none());
        assert!(!DockLayout::detach_dropped(&mut state, Tab::Library, egui::pos2(0.0, 0.0), true), "a window's only tab stays");
        assert!(!DockLayout::detach_dropped(&mut state, Tab::Inspector, egui::pos2(0.0, 0.0), false), "a tab no longer there");
    }

    const AREA: egui::Rect = egui::Rect { min: egui::pos2(0.0, 40.0), max: egui::pos2(1000.0, 640.0) };

    /// The main tree split into a left stack (0..400) holding the library and a right one
    /// (400..1000) holding the player, as if drawn in [`AREA`].
    fn two_stacks() -> (DockState<Tab>, NodeIndex, NodeIndex) {
        let mut state = DockState::new(vec![Tab::Player]);
        let [right, left] = state.main_surface_mut().split_left(NodeIndex::root(), 0.4, vec![Tab::Library]);
        state.main_surface_mut().leaf_mut(left).unwrap().set_rect(egui::Rect::from_min_max(AREA.min, egui::pos2(400.0, AREA.max.y)));
        state.main_surface_mut().leaf_mut(right).unwrap().set_rect(egui::Rect::from_min_max(egui::pos2(400.0, AREA.min.y), AREA.max));
        (state, left, right)
    }

    #[test]
    fn a_tab_tears_off_once_dragged_past_the_margin_of_its_tab_bar() {
        let bar = egui::Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(800.0, 64.0));
        assert!(!crossed_tear_off(bar, egui::pos2(400.0, 50.0)), "on the bar");
        assert!(!crossed_tear_off(bar, egui::pos2(-10.0, 50.0)), "along the bar, within the margin");
        assert!(!crossed_tear_off(bar, egui::pos2(400.0, 64.0 + TEAR_OFF_MARGIN - 1.0)), "just below, within the margin");
        assert!(crossed_tear_off(bar, egui::pos2(400.0, 64.0 + TEAR_OFF_MARGIN + 1.0)), "pulled down into the panels");
        assert!(crossed_tear_off(bar, egui::pos2(400.0, 40.0 - TEAR_OFF_MARGIN - 1.0)));
        assert!(crossed_tear_off(bar, egui::pos2(400.0, 300.0)));
    }

    #[test]
    fn the_guides_cross_the_stack_under_the_pointer_and_mark_the_edges() {
        let (state, left, right) = two_stacks();
        let guides = drop_guides(&state, AREA, egui::pos2(700.0, 300.0));
        assert_eq!(guides.len(), 9, "five on the stack, four on the edges");
        let center = guides.iter().find(|(target, _)| *target == DropTarget { node: Some(right), zone: DropZone::Center }).unwrap().1;
        assert_eq!(center.center(), egui::pos2(700.0, 340.0), "in the middle of the right stack");
        let at = |pointer: egui::Pos2| drop_target_at(&state, AREA, pointer);
        let step = stack_guide_side(state.main_surface()[right].rect().unwrap()) + GUIDE_GAP;
        assert_eq!(step, GUIDE_MAX_SIZE + GUIDE_GAP, "as large as egui_dock draws them");
        assert_eq!(at(egui::pos2(700.0, 340.0)), Some(DropTarget { node: Some(right), zone: DropZone::Center }));
        assert_eq!(at(egui::pos2(700.0 - step, 340.0)), Some(DropTarget { node: Some(right), zone: DropZone::Left }));
        assert_eq!(at(egui::pos2(700.0, 340.0 + step)), Some(DropTarget { node: Some(right), zone: DropZone::Bottom }));
        assert_eq!(at(egui::pos2(200.0, 340.0 - step)), Some(DropTarget { node: Some(left), zone: DropZone::Top }));
        assert_eq!(at(egui::pos2(AREA.left() + 20.0, 340.0)), Some(DropTarget { node: None, zone: DropZone::Left }), "the edge of the whole area");
        assert_eq!(at(egui::pos2(500.0, AREA.bottom() - 20.0)), Some(DropTarget { node: None, zone: DropZone::Bottom }));
        assert_eq!(at(egui::pos2(600.0, 200.0)), None, "between the guides");
        assert!(drop_guides(&state, AREA, egui::pos2(500.0, 10.0)).is_empty(), "outside the area");
        let preview = drop_preview(&state, AREA, DropTarget { node: Some(right), zone: DropZone::Right }).unwrap();
        assert_eq!(preview, egui::Rect::from_min_max(egui::pos2(820.0, 40.0), egui::pos2(1000.0, 640.0)));
        let empty = DockState::new(Vec::new());
        assert_eq!(drop_target_at(&empty, AREA, AREA.center()), Some(DropTarget { node: None, zone: DropZone::Center }));
    }

    #[test]
    fn a_window_dropped_on_a_guide_gives_its_tabs_to_that_place() {
        let (state, left, right) = two_stacks();
        let fresh = || {
            let mut layout = DockLayout { state: state.clone(), ..DockLayout::default() };
            let id = layout.add_window(torn(vec![Tab::Inspector, Tab::Timeline]), [0, 0], [400, 300]);
            (layout, id)
        };

        let (mut layout, id) = fresh();
        assert!(layout.dock_window_into(id, None, DropTarget { node: Some(right), zone: DropZone::Center }));
        assert!(layout.windows.is_empty());
        let leaf = layout.state.main_surface().leaf(right).unwrap();
        assert_eq!(leaf.tabs, vec![Tab::Player, Tab::Inspector, Tab::Timeline], "merged into the stack");
        assert_eq!(leaf.active.0, 1, "the first dropped tab shows");

        let (mut layout, id) = fresh();
        assert!(layout.dock_window_into(id, None, DropTarget { node: Some(left), zone: DropZone::Bottom }));
        let (path, _) = layout.state.iter_all_tabs().find(|(_, tab)| **tab == Tab::Inspector).unwrap();
        let stack = &layout.state.main_surface().leaf(path.node).unwrap().tabs;
        assert_eq!(stack, &vec![Tab::Inspector, Tab::Timeline], "a stack of their own beside the library");
        assert_eq!(layout.all_tabs().len(), 4);

        let (mut layout, id) = fresh();
        assert!(layout.dock_window_into(id, None, DropTarget { node: None, zone: DropZone::Left }));
        assert_eq!(layout.all_tabs().len(), 4);
        assert_eq!(layout.state.main_surface().num_tabs(), 4);

        // Into another floating window, and refusals that change nothing.
        let (mut layout, id) = fresh();
        let other = layout.add_window(torn(vec![]), [0, 0], [400, 300]);
        assert!(!layout.dock_window_into(id, Some(id), DropTarget { node: None, zone: DropZone::Left }), "onto itself");
        assert!(!layout.dock_window_into(id, None, DropTarget { node: None, zone: DropZone::Center }), "the middle of a full area is no guide");
        assert!(!layout.dock_window_into(id, None, DropTarget { node: Some(NodeIndex(99)), zone: DropZone::Center }), "a stack no longer there");
        assert_eq!(layout.windows.len(), 2);
        assert!(layout.dock_window_into(id, Some(other), DropTarget { node: None, zone: DropZone::Center }), "an empty window takes them whole");
        assert_eq!(tabs_of(&layout.window(other).unwrap().state), vec![Tab::Inspector, Tab::Timeline]);
        assert!(layout.window(id).is_none());
    }

    #[test]
    fn the_drop_target_is_read_from_the_area_drawn_last() {
        let (state, _, right) = two_stacks();
        let mut layout = DockLayout { state, ..DockLayout::default() };
        let over = DragOver { window: None, pointer: egui::pos2(700.0, 340.0) };
        assert_eq!(layout.drop_target(over), None, "never drawn");
        layout.set_area(None, AREA, 1.25);
        layout.set_area(None, AREA, 1.5);
        assert_eq!(layout.areas.len(), 1, "one per window");
        assert_eq!(layout.drop_target(over), Some(DropTarget { node: Some(right), zone: DropZone::Center }));
    }

    #[test]
    fn a_window_is_moved_onto_a_monitor_and_shrunk_to_fit() {
        assert_eq!(fit_window([100, 100], [800, 600], &[MONITOR]), Some(([100, 100], [800, 600])));
        assert_eq!(fit_window([1800, 900], [800, 600], &[MONITOR]), Some(([1120, 480], [800, 600])));
        assert_eq!(fit_window([-5000, -5000], [800, 600], &[MONITOR]), Some(([0, 0], [800, 600])), "on no monitor: the first");
        assert_eq!(fit_window([0, 0], [4000, 3000], &[MONITOR]), Some(([0, 0], [1920, 1080])));
        let second: MonitorRect = ([1920, 0], [2560, 1440]);
        assert_eq!(fit_window([2000, 100], [800, 600], &[MONITOR, second]), Some(([2000, 100], [800, 600])));
        assert_eq!(fit_window([0, 0], [800, 600], &[]), None);
        assert_eq!(fit_window([0, 0], [10, 600], &[MONITOR]), None);
    }

    #[test]
    fn an_unusable_window_puts_its_panels_back_at_startup() {
        let (mut layout, _) = with_window(&[Tab::Player, Tab::Timeline]);
        layout.fit_onto(&[]);
        assert!(layout.windows.is_empty());
        assert!(layout.state.find_tab(&Tab::Player).is_some() && layout.state.find_tab(&Tab::Timeline).is_some());
        let (mut layout, _) = with_window(&[Tab::Library]);
        layout.windows[0].position = [5000, 5000];
        layout.fit_onto(&[MONITOR]);
        assert_eq!(layout.windows[0].position, [1120, 480]);
    }

    #[test]
    fn an_unpinned_panel_is_pinned_back_where_it_was() {
        let start = DockLayout::default().shape();
        for tab in Tab::ALL {
            let mut layout = DockLayout::default();
            assert!(layout.auto_hide(tab), "{tab:?}");
            assert_eq!(layout.place_of(tab), Some(TabPlace::AutoHidden));
            assert!(layout.state.find_tab(&tab).is_none());
            assert!(layout.pin(tab));
            assert_eq!(layout.shape(), start, "{tab:?} back where it was");
        }
        // Two unpinned, pinned back in the other order.
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Inspector);
        layout.auto_hide(Tab::Library);
        layout.pin(Tab::Library);
        layout.pin(Tab::Inspector);
        assert_eq!(layout.shape(), start);
    }

    #[test]
    fn a_panel_unpinned_from_a_stack_goes_back_into_it() {
        let mut layout = DockLayout::default();
        layout.toggle(Tab::Inspector);
        let (node, _) = layout.state.main_surface().find_tab(&Tab::Player).unwrap();
        layout.state.main_surface_mut().leaf_mut(node).unwrap().tabs.push(Tab::Inspector);
        layout.auto_hide(Tab::Inspector);
        assert_eq!(layout.auto_hidden[0].anchor.as_ref().map(|anchor| anchor.zone), Some(DropZone::Center));
        layout.pin(Tab::Inspector);
        let (again, _) = layout.state.main_surface().find_tab(&Tab::Inspector).unwrap();
        assert_eq!(layout.state.main_surface().find_tab(&Tab::Player).unwrap().0, again, "the same stack");
    }

    #[test]
    fn a_panel_whose_neighbours_are_gone_is_pinned_where_the_default_has_it() {
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Library);
        layout.auto_hidden[0].anchor = Some(Anchor { neighbours: vec![Tab::Inspector], zone: DropZone::Left, fraction: 0.3 });
        layout.toggle(Tab::Inspector);
        layout.pin(Tab::Library);
        assert!(layout.state.find_tab(&Tab::Library).is_some());
    }

    #[test]
    fn an_unpinned_panel_waits_on_the_edge_it_was_nearest_to() {
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 600.0));
        let at = |x0: f32, y0: f32, x1: f32, y1: f32| Side::nearest(egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1)), area);
        assert_eq!(at(0.0, 0.0, 200.0, 400.0), Side::Left);
        assert_eq!(at(800.0, 0.0, 1000.0, 400.0), Side::Right);
        assert_eq!(at(0.0, 400.0, 1000.0, 600.0), Side::Bottom, "a tie goes to the edge it spans");
        assert_eq!(at(0.0, 0.0, 1000.0, 600.0), Side::Left, "a full tie goes left");
        assert_eq!(at(200.0, 400.0, 800.0, 600.0), Side::Bottom);
        assert_eq!(at(200.0, 0.0, 800.0, 400.0), Side::Top);
        // Never drawn: the edge the default layout has it nearest to, at the default size.
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Timeline);
        assert_eq!((layout.auto_hidden[0].side, layout.auto_hidden[0].size), (Side::Bottom, AUTO_HIDE_SIZE));
    }

    #[test]
    fn auto_hidden_panels_are_saved_and_read_back() {
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Library);
        layout.auto_hide(Tab::Player);
        layout.auto_hidden[1].size = 250.0;
        let read = DockLayout::from_json(&layout.to_json()).expect("reads");
        assert_eq!(read.auto_hidden, layout.auto_hidden, "side, size, order and where they were docked");
        assert_eq!(read.shape(), layout.shape());
        let mut read = read;
        assert!(read.pin(Tab::Player) && read.state.find_tab(&Tab::Player).is_some());
    }

    #[test]
    fn a_saved_layout_with_bad_auto_hidden_entries_is_checked() {
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Library);
        let mut value = layout.to_json();
        // A panel both docked and auto-hidden: the layout is not used.
        value["autoHidden"].as_array_mut().unwrap().push(json!({"tab": "Timeline", "side": "Bottom", "size": 200.0}));
        assert!(DockLayout::from_json(&value).is_none());
        // Entries that do not read are left out; a size out of bounds is brought in.
        let mut value = layout.to_json();
        let entries = value["autoHidden"].as_array_mut().unwrap();
        entries.push(json!({"tab": "Nothing", "side": "Bottom", "size": 200.0}));
        entries.push(json!("junk"));
        entries[0]["size"] = json!(1.0e9);
        let read = DockLayout::from_json(&value).expect("reads");
        assert_eq!(read.auto_hidden.len(), 1);
        assert_eq!(read.auto_hidden[0].size, AUTO_HIDE_MAX);
        // The player only auto-hidden counts as present; nowhere at all, it does not.
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Player);
        assert!(DockLayout::from_json(&layout.to_json()).is_some());
        let mut value = layout.to_json();
        value["autoHidden"] = json!([]);
        assert!(DockLayout::from_json(&value).is_none());
        // A layout saved before auto hide still reads.
        let mut value = DockLayout::default().to_json();
        value.as_object_mut().unwrap().remove("autoHidden");
        assert!(DockLayout::from_json(&value).is_some_and(|layout| layout.auto_hidden.is_empty()));
    }

    #[test]
    fn auto_hidden_panels_count_as_open_and_close_but_the_player() {
        let mut layout = DockLayout::default();
        layout.auto_hide(Tab::Timeline);
        layout.auto_hide(Tab::Player);
        assert!(layout.is_open(Tab::Timeline) && layout.is_open(Tab::Player));
        layout.toggle(Tab::Timeline);
        assert!(!layout.is_open(Tab::Timeline), "the layout menu closes it");
        layout.toggle(Tab::Player);
        assert!(!layout.close(Tab::Player));
        assert!(layout.is_auto_hidden(Tab::Player), "the player never closes");
        layout.toggle(Tab::Timeline);
        assert!(layout.state.find_tab(&Tab::Timeline).is_some(), "reopened docked");
        layout.reset();
        assert!(layout.auto_hidden.is_empty() && layout.auto_hide_open.is_none());
        assert_eq!(layout.shape(), DockLayout::default().shape());
    }

    #[test]
    fn a_floating_panel_auto_hides_to_the_main_window() {
        let (mut layout, id) = with_window(&[Tab::Inspector, Tab::Library]);
        assert!(layout.auto_hide(Tab::Inspector));
        assert_eq!(layout.auto_hidden[0].side, Side::Right);
        assert!(layout.auto_hidden[0].anchor.is_none());
        assert_eq!(layout.place_of(Tab::Library), Some(TabPlace::Window(id)));
        assert!(layout.auto_hide(Tab::Library));
        assert!(layout.windows.is_empty(), "the emptied window goes");
        assert!(layout.pin(Tab::Inspector) && layout.state.find_tab(&Tab::Inspector).is_some());
    }

    #[test]
    fn float_and_dock_move_a_panel_between_windows() {
        let mut layout = DockLayout::default();
        assert!(layout.float(Tab::Timeline));
        assert_eq!(layout.tear_offs.len(), 1);
        assert_eq!(layout.tear_offs[0].from, None);
        assert!(layout.state.find_tab(&Tab::Timeline).is_none());
        let (mut layout, id) = with_window(&[Tab::Timeline]);
        assert!(!layout.can_float(Tab::Timeline), "already alone in a window");
        assert!(!layout.float(Tab::Timeline));
        assert!(layout.dock(Tab::Timeline));
        assert!(layout.window(id).is_none() && layout.state.find_tab(&Tab::Timeline).is_some());
        assert!(!layout.dock(Tab::Timeline), "already docked");
        layout.auto_hide(Tab::Library);
        assert!(layout.float(Tab::Library) && !layout.is_auto_hidden(Tab::Library));
        assert_eq!(layout.tear_offs.len(), 1);
    }
}
