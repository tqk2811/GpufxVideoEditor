//! Where the panels sit in the main window: an `egui_dock` tree of tabs the user drags, groups and
//! resizes. The tree is saved in the settings as it is, so the floating windows `egui_dock` keeps
//! beside the main surface can be saved the same way once tabs may be torn off.

use egui_dock::{DockState, NodeIndex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

#[derive(Debug, Clone)]
pub struct DockLayout {
    pub state: DockState<Tab>,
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
        Self { state }
    }
}

impl DockLayout {
    pub fn is_open(&self, tab: Tab) -> bool {
        self.state.find_tab(&tab).is_some()
    }

    /// Closes `tab`, or opens it where the default layout has it, beside the player.
    pub fn toggle(&mut self, tab: Tab) {
        if let Some(path) = self.state.find_tab(&tab) {
            if tab.closable() {
                self.state.remove_tab(path);
            }
            return;
        }
        let surface = self.state.main_surface_mut();
        let Some((player, _)) = surface.find_tab(&Tab::Player) else {
            *self = Self::default();
            return;
        };
        match tab {
            Tab::Library => {
                surface.split_left(player, LIBRARY_SHARE, vec![tab]);
            }
            Tab::Inspector => {
                surface.split_right(player, PLAYER_SHARE, vec![tab]);
            }
            Tab::Timeline => {
                surface.split_below(NodeIndex::root(), MAIN_SHARE, vec![tab]);
            }
            Tab::Player => {}
        }
    }

    /// The tree as the settings keep it, without where it was last drawn: a node never drawn has
    /// an infinite rectangle, which JSON cannot hold.
    pub fn to_json(&self) -> Value {
        self.stripped(&["rect", "viewport", "scroll"])
    }

    /// The tree without what changes as it is drawn or clicked, so a window resize or a click in
    /// a panel alone changes nothing.
    pub fn shape(&self) -> Value {
        self.stripped(&["rect", "viewport", "scroll", "focused_node", "focused_surface"])
    }

    fn stripped(&self, keys: &[&str]) -> Value {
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
        let mut value = serde_json::to_value(&self.state).unwrap_or(Value::Null);
        strip(&mut value, keys);
        value
    }

    /// A saved tree, if it can be used: it reads, holds the player, and holds no panel twice.
    pub fn from_json(value: &Value) -> Option<Self> {
        let state: DockState<Tab> = serde_json::from_value(value.clone()).ok()?;
        // `main_surface` panics without a main surface first.
        if !matches!(state.iter_surfaces().next(), Some(egui_dock::Surface::Main(_))) {
            return None;
        }
        let tabs: Vec<Tab> = state.iter_all_tabs().map(|(_, tab)| *tab).collect();
        let unique = Tab::ALL.iter().all(|tab| tabs.iter().filter(|other| *other == tab).count() <= 1);
        // Floating windows come with tearing tabs off; until then a saved one is not trusted.
        let main_only = state.iter_surfaces().skip(1).all(|surface| surface.iter_all_tabs().next().is_none());
        (unique && main_only && state.main_surface().find_tab(&Tab::Player).is_some()).then_some(Self { state })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_layout_holds_every_panel_once() {
        let layout = DockLayout::default();
        for tab in Tab::ALL {
            assert!(layout.is_open(tab), "{tab:?}");
        }
        assert_eq!(layout.state.iter_all_tabs().count(), 4);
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
        assert_eq!(layout.state.iter_all_tabs().count(), 4);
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
    fn an_unusable_layout_is_refused() {
        assert!(DockLayout::from_json(&serde_json::json!({"nothing": 1})).is_none());
        assert!(DockLayout::from_json(&Value::Null).is_none());
        let without_player = DockLayout { state: DockState::new(vec![Tab::Timeline]) };
        assert!(DockLayout::from_json(&without_player.to_json()).is_none());
        let twice = DockLayout { state: DockState::new(vec![Tab::Player, Tab::Player]) };
        assert!(DockLayout::from_json(&twice.to_json()).is_none());
    }
}
