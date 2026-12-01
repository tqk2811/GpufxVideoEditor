//! The Animation part of the inspector: one card per group (in, out, loop) of a clip with a
//! picture, with the animation's name, its duration and a button that removes it. Every change
//! goes through [`EditorState::live_animation`], so a drag of a duration is one undo step and a
//! click is one too.
//!
//! The animations are chosen on the Animations tab of the left panel (see
//! [`super::animation_panel`]); clicking a card opens that tab on the card's group.

use super::icons::{self, Icon};
use super::numeric::drag_field;
use super::theme;
use crate::clip_animation_library::ClipAnimationLibrary;
use crate::editor::{AnimationTab, EditorState, LeftTab};
use crate::i18n::{Language, Message};
use crate::text_clip::{animation_of, choose_preset, with_animation};
use crate::timecode::{from_seconds, to_seconds};
use engine::{AnimationGroup, AnimationRef, Clip, ClipAnimation, Time, TrackKind};
use std::ops::RangeInclusive;

const ANIMATION_SECONDS: RangeInclusive<f64> = 0.05..=10.0;
/// In and out may also be negative, as a hold (see [`engine::AnimationRef::duration`]).
const HOLD_SECONDS: RangeInclusive<f64> = -10.0..=10.0;
pub(super) const GROUPS: [AnimationGroup; 3] = [AnimationGroup::Enter, AnimationGroup::Exit, AnimationGroup::Repeat];

/// Whether a clip on a track of `kind` has a picture to animate: video, image, sticker and text
/// clips do, sound does not.
pub(super) fn shows_animation(kind: TrackKind) -> bool {
    kind.shows_picture()
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut EditorState, id: egui::Id, clip: &Clip) {
    let language = state.language();
    let animation = &clip.animation;
    let mut next = animation.clone();
    let mut opened = None;
    for group in GROUPS {
        if animation_card(ui, id, &mut next, group, language, &state.clip_animation_library) {
            opened = Some(group);
        }
        ui.add_space(4.0);
    }
    if next != *animation {
        state.live_animation(next);
    }
    if let Some(group) = opened {
        open_library(state, group);
    }
}

/// Opens the Animations tab of the left panel on `group`.
pub(super) fn open_library(state: &mut EditorState, group: AnimationGroup) {
    state.ui.left_tab = LeftTab::Animations;
    state.ui.animation_tab = AnimationTab::of(group);
}

pub(super) fn group_label(group: AnimationGroup) -> Message {
    match group {
        AnimationGroup::Enter => Message::AnimationEnter,
        AnimationGroup::Exit => Message::AnimationExit,
        AnimationGroup::Repeat => Message::AnimationRepeat,
    }
}

/// What a click picked for a group.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Choice {
    None,
    BuiltIn(&'static str),
    /// A preset of a pack, with the duration it gets when the group had none.
    Pack(String, Time),
}

/// `animation` once `choice` is made for `group`: a built-in preset keeps the duration the group
/// had (or the default), a pack preset too, else its own default.
pub(super) fn apply_choice(animation: &ClipAnimation, group: AnimationGroup, choice: Choice) -> ClipAnimation {
    match choice {
        Choice::None => choose_preset(animation, group, None),
        Choice::BuiltIn(preset) => choose_preset(animation, group, Some(preset)),
        Choice::Pack(preset, default_duration) => {
            let duration = animation_of(animation, group).map_or(default_duration, |value| value.duration);
            with_animation(animation, group, Some(AnimationRef { preset, duration }))
        }
    }
}

/// A label that does not take clicks, so a click on it reaches the card under it.
fn plain(ui: &mut egui::Ui, text: egui::RichText) -> egui::Response {
    ui.add(egui::Label::new(text).selectable(false).truncate())
}

/// The card of one animation group. Returns whether the card itself (not one of its controls)
/// was clicked.
fn animation_card(ui: &mut egui::Ui, id: egui::Id, animation: &mut ClipAnimation, group: AnimationGroup, language: Language, library: &ClipAnimationLibrary) -> bool {
    let current = animation_of(animation, group).cloned();
    let builder = egui::UiBuilder::new().id_salt(id.with(("animation-card", group as u8))).sense(egui::Sense::click());
    let card = ui.scope_builder(builder, |ui| {
        let fill = if ui.response().hovered() { theme::hover() } else { theme::panel_raised() };
        egui::Frame::new().fill(fill).corner_radius(theme::CONTROL_RADIUS).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut removed = false;
            ui.horizontal(|ui| {
                plain(ui, egui::RichText::new(language.t(group_label(group))).color(theme::text_dim()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if current.is_some() && icons::button_of_size(ui, Icon::Close, &language.t(Message::Remove), false, 20.0).clicked() {
                        removed = true;
                    }
                    let shown = current.as_ref().map_or_else(|| language.t(Message::AnimationNone), |value| shown_name(&value.preset, group, library, language));
                    let colour = if current.is_some() { theme::text() } else { theme::text_dim() };
                    plain(ui, egui::RichText::new(shown).color(colour).strong());
                });
            });
            if removed {
                *animation = apply_choice(animation, group, Choice::None);
                return;
            }
            let Some(current) = current.as_ref() else { return };
            ui.horizontal(|ui| {
                plain(ui, egui::RichText::new(language.t(Message::FieldAnimationDuration)).color(theme::text_dim())).on_hover_text(language.t(Message::AnimationDurationHint));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let before = to_seconds(current.duration);
                    let mut seconds = before;
                    let range = if group == AnimationGroup::Repeat { ANIMATION_SECONDS } else { HOLD_SECONDS };
                    if drag_field(ui, &mut seconds, range, 0.01, 2, " s", None).1 {
                        let duration = duration_from_seconds(seconds, before);
                        *animation = with_animation(animation, group, Some(AnimationRef { duration, ..current.clone() }));
                    }
                });
            });
            if current.is_hold() {
                plain(ui, egui::RichText::new(language.t(Message::AnimationHoldNote(format!("{:.2}", to_seconds(current.length()))))).color(theme::text_dim()));
            }
        });
    });
    card.response.clicked()
}

/// The duration typed or dragged as `seconds`, from `before`: never 0 nor shorter than the
/// shortest run either way, so a drag crosses 0 from the shortest run on one side to the shortest
/// on the other.
fn duration_from_seconds(seconds: f64, before: f64) -> Time {
    let shortest = *ANIMATION_SECONDS.start();
    let seconds = if seconds.abs() >= shortest {
        seconds
    } else if seconds < before {
        -shortest
    } else {
        shortest
    };
    signed_seconds(seconds)
}

/// Seconds as ticks, keeping the sign.
fn signed_seconds(seconds: f64) -> Time {
    let magnitude = from_seconds(seconds.abs()).max(Time::from_ticks(1));
    if seconds < 0.0 { Time::from_ticks(-magnitude.ticks()) } else { magnitude }
}

/// The text naming preset `id` of `group`: a built-in name, `pack: name` for an installed pack, or
/// the id marked as missing for a pack that is not installed.
pub(super) fn shown_name(id: &str, group: AnimationGroup, library: &ClipAnimationLibrary, language: Language) -> String {
    if !engine::is_pack_preset(id) {
        return language.t(preset_name(id));
    }
    match library.find(group, id) {
        Some((pack, preset)) => format!("{}: {}", pack.display_name(language.code()), preset.display_name(language.code())),
        None => language.t(Message::AnimationPackMissing(id.to_owned())),
    }
}

/// The message naming preset `id`, which the engine list holds for as long as the editor runs.
fn preset_name(id: &str) -> Message {
    let known = engine::ANIMATION_PRESETS.iter().find(|preset| preset.id == id).map(|preset| preset.id);
    match known {
        Some(id) => Message::AnimationPreset(id),
        None => Message::Technical(id.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_clip::presets_of;

    #[test]
    fn a_duration_skips_zero_and_keeps_its_sign() {
        assert_eq!(duration_from_seconds(-0.5, 0.5), signed_seconds(-0.5));
        assert_eq!(duration_from_seconds(-0.5, 0.5).ticks(), -45_000);
        assert_eq!(duration_from_seconds(0.01, 0.05), signed_seconds(-0.05), "dragged down past 0");
        assert_eq!(duration_from_seconds(-0.01, -0.05), from_seconds(0.05), "dragged up past 0");
        assert_eq!(duration_from_seconds(1.25, 1.0), from_seconds(1.25));
    }

    #[test]
    fn only_clips_with_a_picture_show_the_section() {
        assert!(shows_animation(TrackKind::Video));
        assert!(!shows_animation(TrackKind::Audio));
    }

    #[test]
    fn every_group_lists_only_its_own_presets() {
        for group in GROUPS {
            let presets = presets_of(group);
            assert!(!presets.is_empty(), "{group:?} has no preset");
            assert!(presets.iter().all(|id| engine::find_preset(group, id).is_some()));
        }
    }

    #[test]
    fn a_pack_choice_keeps_the_duration_the_group_had() {
        let empty = ClipAnimation::default();
        let first = apply_choice(&empty, AnimationGroup::Enter, Choice::Pack("p/rise".to_owned(), Time::from_ticks(7)));
        assert_eq!(first.enter.as_ref().map(|value| value.duration), Some(Time::from_ticks(7)));
        let longer = with_animation(&first, AnimationGroup::Enter, Some(AnimationRef { preset: "p/rise".to_owned(), duration: Time::from_ticks(9) }));
        let next = apply_choice(&longer, AnimationGroup::Enter, Choice::Pack("p/fall".to_owned(), Time::from_ticks(7)));
        assert_eq!(next.enter.as_ref().map(|value| (value.preset.as_str(), value.duration)), Some(("p/fall", Time::from_ticks(9))));
        assert_eq!(apply_choice(&next, AnimationGroup::Enter, Choice::None).enter, None);
    }

    #[test]
    fn a_pack_preset_is_named_with_its_pack_or_marked_missing() {
        let rise = crate::clip_animation_library::LibraryAnimation { i18n: Default::default(), per_unit: None, reference: "p/rise".to_owned(), name: "Rise".to_owned(), group: AnimationGroup::Enter, default_duration: Time::from_ticks(1), applies_to: None, curve: engine::AnimationCurve::default(), effect_package: None, effect: None };
        let library = ClipAnimationLibrary { packs: vec![crate::clip_animation_library::ClipAnimationPack { collection: Default::default(), i18n: Default::default(), id: "p".to_owned(), name: "Pack".to_owned(), animations: vec![rise] }], problems: Vec::new(), loaded: true };
        assert_eq!(shown_name("p/rise", AnimationGroup::Enter, &library, Language::ENGLISH), "Pack: Rise");
        assert_eq!(shown_name("q/gone", AnimationGroup::Enter, &library, Language::ENGLISH), "q/gone (pack not installed)");
        assert_eq!(shown_name("fade", AnimationGroup::Enter, &library, Language::ENGLISH), Language::ENGLISH.t(Message::AnimationPreset("fade")));
    }

    #[test]
    fn an_unknown_preset_is_named_by_its_id() {
        assert_eq!(preset_name("fade"), Message::AnimationPreset("fade"));
        assert_eq!(preset_name("no-such-preset"), Message::Technical("no-such-preset".to_owned()));
    }
}
