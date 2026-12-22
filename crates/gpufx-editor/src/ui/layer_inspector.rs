//! The Layer tab of the inspector (the frame, motion, effects, path and follow of a selected
//! layer) and the Content tab of a clip (fit, pan, zoom, turn, crop and opacity of the clip inside
//! its frame). Every control goes through the commands of `editor/layers.rs`, which the tests call
//! the same way. See `docs/designs/LayerRules-vi.md`, section "Inspector".

use super::icons;
use super::numeric::drag_field;
use super::theme;
use crate::editor::{acts_on_nothing, EditorState};
use crate::i18n::{Language, Message};
use crate::packages::short_name;
use engine::layer::{ClipContent, ContentCrop, ContentFit, ContentProperty, Layer, LayerFollow, LayerId, LayerKind, LayerProperty, MAX_LAYER_OFFSET, MAX_SKEW};
use engine::layer_edit as edit;
use engine::{Easing, MotionPath, Time, MAX_ROTATION};

/// One row of a number of a layer or of its content.
struct Row {
    label: Message,
    range: std::ops::RangeInclusive<f64>,
    speed: f64,
    suffix: &'static str,
}

fn layer_row(property: LayerProperty) -> Row {
    match property {
        LayerProperty::X => Row { label: Message::FieldPositionX, range: -MAX_LAYER_OFFSET..=MAX_LAYER_OFFSET, speed: 0.005, suffix: "" },
        LayerProperty::Y => Row { label: Message::FieldPositionY, range: -MAX_LAYER_OFFSET..=MAX_LAYER_OFFSET, speed: 0.005, suffix: "" },
        LayerProperty::Scale => Row { label: Message::FieldScale, range: 0.01..=100.0, speed: 0.005, suffix: "" },
        LayerProperty::Rotation => Row { label: Message::FieldRotation, range: -MAX_ROTATION..=MAX_ROTATION, speed: 0.5, suffix: "\u{b0}" },
        LayerProperty::SkewX => Row { label: Message::FieldSkewX, range: -MAX_SKEW..=MAX_SKEW, speed: 0.5, suffix: "\u{b0}" },
        LayerProperty::SkewY => Row { label: Message::FieldSkewY, range: -MAX_SKEW..=MAX_SKEW, speed: 0.5, suffix: "\u{b0}" },
        LayerProperty::Opacity => Row { label: Message::FieldOpacity, range: 0.0..=1.0, speed: 0.005, suffix: "" },
    }
}

fn content_row(property: ContentProperty) -> Row {
    match property {
        ContentProperty::PanX => Row { label: Message::FieldPanX, range: -MAX_LAYER_OFFSET..=MAX_LAYER_OFFSET, speed: 0.005, suffix: "" },
        ContentProperty::PanY => Row { label: Message::FieldPanY, range: -MAX_LAYER_OFFSET..=MAX_LAYER_OFFSET, speed: 0.005, suffix: "" },
        ContentProperty::Zoom => Row { label: Message::FieldZoom, range: 0.01..=100.0, speed: 0.005, suffix: "" },
        ContentProperty::Rotation => Row { label: Message::FieldRotation, range: -MAX_ROTATION..=MAX_ROTATION, speed: 0.5, suffix: "\u{b0}" },
        ContentProperty::Opacity => Row { label: Message::FieldOpacity, range: 0.0..=1.0, speed: 0.005, suffix: "" },
    }
}

/// What a press of a number row asks for.
enum RowAction {
    None,
    Set(f64),
    Toggle,
}

/// A labelled number with its keyframe diamond: `keyed` when the property has keyframes, `on`
/// when one is at the playhead, `timed` when the playhead is on the layer or clip.
fn number_row(ui: &mut egui::Ui, language: Language, row: &Row, value: f64, keyed: bool, on: bool, timed: bool) -> RowAction {
    let mut action = RowAction::None;
    ui.horizontal(|ui| {
        ui.colored_label(theme::text_dim(), language.t(row.label.clone()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let tooltip = language.t(if on { Message::KeyframeRemove } else { Message::KeyframeAdd });
            if ui.add_enabled_ui(timed, |ui| icons::keyframe_button(ui, on, keyed, &tooltip).clicked()).inner {
                action = RowAction::Toggle;
            }
            // A value with keyframes can only be set where the playhead gives it a time.
            ui.add_enabled_ui(timed || !keyed, |ui| {
                let mut value = value;
                if drag_field(ui, &mut value, row.range.clone(), row.speed, 3, row.suffix, None).1 {
                    action = RowAction::Set(value);
                }
            });
        });
    });
    action
}

/// A labelled number without keyframes. The new value when it changed.
fn plain_row(ui: &mut egui::Ui, label: &str, value: f64, range: std::ops::RangeInclusive<f64>, speed: f64) -> Option<f64> {
    let mut changed = None;
    ui.horizontal(|ui| {
        ui.colored_label(theme::text_dim(), label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut value = value;
            if drag_field(ui, &mut value, range, speed, 3, "", None).1 {
                changed = Some(value);
            }
        });
    });
    changed
}

/// The warning on a censor or adjustment layer that sits in no group (user chốt 2026-12-12),
/// with the button that groups it.
fn acts_on_nothing_warning(ui: &mut egui::Ui, state: &mut EditorState) {
    let language = state.language();
    ui.add(egui::Label::new(egui::RichText::new(language.t(Message::ActsOnNoLayer)).color(theme::refused())).wrap());
    if ui.button(language.t(Message::GroupLayers)).clicked() {
        state.group_selected();
    }
    ui.separator();
}

/// The Layer tab of layer `id`.
pub(super) fn show_layer(ui: &mut egui::Ui, state: &mut EditorState, id: LayerId) {
    let Some(layer) = edit::find_layer(&state.layers_shown(), id).cloned() else { return };
    let language = state.language();
    if state.is_layer_locked(id) {
        ui.add(egui::Label::new(egui::RichText::new(language.t(Message::TrackLockedNote)).color(theme::text_dim())).wrap());
        ui.add_enabled_ui(false, |ui| layer_body(ui, state, &layer));
    } else {
        layer_body(ui, state, &layer);
    }
}

fn layer_body(ui: &mut egui::Ui, state: &mut EditorState, layer: &Layer) {
    let (language, id) = (state.language(), layer.id);
    if acts_on_nothing(state.layers(), id) {
        acts_on_nothing_warning(ui, state);
    }
    ui.horizontal(|ui| {
        if ui.button(language.t(Message::GroupLayers)).clicked() {
            state.group_selected();
        }
        if layer.is_group() && ui.button(language.t(Message::UngroupLayer)).clicked() {
            state.ungroup(id);
        }
    });
    ui.separator();
    frame_rows(ui, state, layer);
    ui.separator();
    motion_rows(ui, state, layer);
    ui.separator();
    effect_rows(ui, state, layer);
    ui.separator();
    path_rows(ui, state, id, layer.motion.path.as_ref());
    ui.separator();
    follow_rows(ui, state, layer);
}

/// The size of the frame: by hand (width, aspect or that of the parent), or pushed out by its
/// content ("Content pushes the frame", user chốt 2026-12-19).
fn frame_rows(ui: &mut egui::Ui, state: &mut EditorState, layer: &Layer) {
    let language = state.language();
    let frame = &layer.frame;
    ui.label(language.t(Message::LayerFrameSection));
    if crate::editor::takes_auto_size(layer) {
        let mut auto = frame.auto_size;
        if ui.checkbox(&mut auto, language.t(Message::FrameAutoSize)).changed() {
            state.live_layer_frame(layer.id, engine::layer::LayerFrame { auto_size: auto, ..frame.clone() });
            state.commit_live();
        }
        // Never silent: the render fails the layer with the same reason.
        if let Some(problem) = engine::layer_render::frame_problem(layer, &state.source_aspects(&state.layers_shown())) {
            ui.add(egui::Label::new(egui::RichText::new(language.t(Message::FrameNotMeasured(problem))).color(theme::refused())).wrap());
        }
        if frame.auto_size {
            if let Some(padding) = plain_row(ui, &language.t(Message::FramePadding), frame.padding, 0.0..=1.0, 0.002) {
                state.live_layer_frame(layer.id, engine::layer::LayerFrame { padding, ..frame.clone() });
            }
            // A picture keeps the width it is shown at; its frame takes the shape of the picture.
            if matches!(layer.kind, LayerKind::Video | LayerKind::Sticker) {
                if let Some(width) = plain_row(ui, &language.t(Message::FieldWidth), frame.width, 0.01..=MAX_LAYER_OFFSET, 0.005) {
                    state.live_layer_frame(layer.id, engine::layer::LayerFrame { width, ..frame.clone() });
                }
            }
            return;
        }
    }
    if let Some(width) = plain_row(ui, &language.t(Message::FieldWidth), frame.width, 0.01..=MAX_LAYER_OFFSET, 0.005) {
        state.live_layer_frame(layer.id, crate::editor::sized_by_hand(frame, width, frame.aspect));
    }
    let mut of_parent = frame.aspect.is_none();
    if ui.checkbox(&mut of_parent, language.t(Message::FrameAspectOfParent)).changed() {
        // Unticked, the frame keeps the shape the parent gave it (a group's frame, not the output).
        let output = &state.project().output;
        let aspect = (!of_parent).then(|| crate::editor::parent_frame_aspect(state.layers(), layer.id, &state.source_aspects(state.layers())).unwrap_or(f64::from(output.width) / f64::from(output.height)));
        state.live_layer_frame(layer.id, crate::editor::sized_by_hand(frame, frame.width, aspect));
        state.commit_live();
    }
    if let Some(aspect) = frame.aspect {
        if let Some(aspect) = plain_row(ui, &language.t(Message::FieldAspect), aspect, 0.05..=20.0, 0.005) {
            state.live_layer_frame(layer.id, crate::editor::sized_by_hand(frame, frame.width, Some(aspect)));
        }
    }
}

/// Position, scale, turn, skew and opacity with their keyframes, the easing of the keyframe at the
/// playhead, and the pivot.
fn motion_rows(ui: &mut egui::Ui, state: &mut EditorState, layer: &Layer) {
    let language = state.language();
    let offset = state.layer_playhead_offset(layer.id);
    for property in LayerProperty::ALL {
        let Some(value) = state.layer_value(layer.id, property) else { return };
        let keys = layer.motion.keyframes.get(&property).cloned().unwrap_or_default();
        let on = offset.and_then(|at| keys.iter().find(|key| key.at == at).copied());
        match number_row(ui, language, &layer_row(property), value, !keys.is_empty(), on.is_some(), offset.is_some()) {
            RowAction::Set(value) => state.live_layer_value(layer.id, property, value),
            RowAction::Toggle => state.toggle_layer_keyframe(layer.id, property),
            RowAction::None => {}
        }
        if let (Some(key), Some(at)) = (on, offset) {
            if let Some(easing) = easing_row(ui, language, ("layer-easing", layer.id, property), key.easing) {
                let id = layer.id;
                state.run_layers(|p| edit::set_layer_keyframe(p, id, property, at, key.value, Some(easing)));
            }
        }
    }
    anchor_rows(ui, state, layer);
}

/// The anchor point of the frame: a picker of nine points (corners, middles of the sides, the
/// middle) and its two numbers. Moving it moves x, y so the frame stays on screen, one undo step
/// (user chốt 2026-12-19).
fn anchor_rows(ui: &mut egui::Ui, state: &mut EditorState, layer: &Layer) {
    let language = state.language();
    let anchor = layer.motion.anchor;
    let id = layer.id;
    ui.colored_label(theme::text_dim(), language.t(Message::LayerAnchorSection));
    egui::Grid::new(("layer-anchor", id)).spacing([2.0, 2.0]).show(ui, |ui| {
        for row in 0..3 {
            for column in 0..3 {
                let point = crate::editor::anchor_point(column, row);
                let on = (point[0] - anchor[0]).abs() < 1e-9 && (point[1] - anchor[1]).abs() < 1e-9;
                if ui.selectable_label(on, if on { "●" } else { "○" }).clicked() && !on {
                    let sources = state.source_aspects(state.layers());
                    state.run_layers(|p| edit::set_layer_anchor(p, id, point, &sources));
                }
            }
            ui.end_row();
        }
    });
    for (axis, label) in [(0, Message::FieldAnchorX), (1, Message::FieldAnchorY)] {
        if let Some(value) = plain_row(ui, &language.t(label), anchor[axis], -MAX_LAYER_OFFSET..=MAX_LAYER_OFFSET, 0.005) {
            let mut point = anchor;
            point[axis] = value;
            let sources = state.source_aspects(state.layers());
            state.live_layers(|p| edit::set_layer_anchor(p, id, point, &sources));
        }
    }
}

/// The easing of a keyframe. The one picked, when one was.
fn easing_row(ui: &mut egui::Ui, language: Language, salt: impl std::hash::Hash + std::fmt::Debug, easing: Easing) -> Option<Easing> {
    let mut chosen = None;
    ui.horizontal(|ui| {
        ui.colored_label(theme::text_dim(), language.t(Message::FieldEasing));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            egui::ComboBox::from_id_salt(salt).selected_text(language.t(super::inspector::easing_label(easing))).show_ui(ui, |ui| {
                for option in Easing::ALL {
                    if ui.selectable_label(option == easing, language.t(super::inspector::easing_label(option))).clicked() {
                        chosen = Some(option);
                        ui.close();
                    }
                }
            });
        });
    });
    chosen.filter(|picked| *picked != easing)
}

/// The effects drawn on the composed picture of the layer, in order, with the editor of the
/// effects of a clip: a menu that adds one, and for each its parameters with keyframes (times from
/// the start of the layer) and buttons that move it, reset it or remove it.
fn effect_rows(ui: &mut egui::Ui, state: &mut EditorState, layer: &Layer) {
    let language = state.language();
    ui.horizontal(|ui| {
        ui.label(language.t(Message::LayerEffectsSection));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.menu_button(language.t(Message::AddLayerEffect), |ui| {
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    let entries: Vec<(String, String)> = state.catalog.effects.iter().filter(|entry| !entry.hidden).map(|entry| (entry.package.clone(), entry.display_name(language.code()).to_owned())).collect();
                    for (package, name) in entries {
                        if ui.button(name).clicked() {
                            state.add_layer_effect(layer.id, &package);
                            ui.close();
                        }
                    }
                });
            });
        });
    });
    if layer.effects.is_empty() {
        ui.colored_label(theme::text_dim(), language.t(Message::NoLayerEffects));
        return;
    }
    let mut remove = None;
    let count = layer.effects.len();
    for (index, effect) in layer.effects.iter().enumerate() {
        ui.push_id(("layer-effect", layer.id, index, &effect.package), |ui| {
            egui::CollapsingHeader::new(short_name(&effect.package)).default_open(true).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button(language.t(Message::Remove)).clicked() {
                        remove = Some(index);
                    }
                    if ui.small_button(language.t(Message::Reset)).clicked() {
                        state.reset_layer_effect(layer.id, index);
                    }
                    if ui.add_enabled(index > 0, egui::Button::new(language.t(Message::MoveEffectUp)).small()).clicked() {
                        state.move_layer_effect(layer.id, index, true);
                    }
                    if ui.add_enabled(index + 1 < count, egui::Button::new(language.t(Message::MoveEffectDown)).small()).clicked() {
                        state.move_layer_effect(layer.id, index, false);
                    }
                });
                match state.catalog.params_of(&effect.package).map(<[d3d12_backend::ParamInfo]>::to_vec) {
                    Some(infos) => {
                        let offset = state.layer_playhead_offset(layer.id);
                        let start = crate::editor::layer_start(&state.layers_shown(), layer.id).unwrap_or(Time::ZERO);
                        let shown = state.layer_effect_params_shown(layer.id, index).unwrap_or_default();
                        let mut keyframes = super::param_widgets::RowKeyframes {
                            keyframes: &effect.keyframes,
                            offset,
                            position: state.playhead().saturating_sub(start),
                            duration: layer.duration,
                            tolerance: state.keyframe_tolerance(),
                            toggled: None,
                            jump: None,
                        };
                        let texts = state.catalog.param_texts_of(&effect.package).cloned().unwrap_or_default();
                        if let Some(next) = super::param_widgets::rows(ui, ui.scope_id(), language, &infos, &texts, &shown, Some(&mut keyframes)) {
                            state.live_layer_effect_params(layer.id, index, next);
                        }
                        if let Some((param, value)) = keyframes.toggled.take() {
                            state.toggle_layer_effect_keyframe(layer.id, index, &param, value);
                        }
                        if let Some(at) = keyframes.jump.take() {
                            state.jump_to_layer_keyframe(layer.id, at);
                        }
                    }
                    None => {
                        ui.colored_label(theme::text_dim(), language.t(Message::PackageParamsUnreadable));
                    }
                }
            });
        });
    }
    if let Some(index) = remove {
        let mut effects = layer.effects.clone();
        effects.remove(index);
        state.set_layer_effects(layer.id, effects);
    }
}

/// The equations of the frame: whether it has some, each of them (with the new pivot, stretch and
/// skew), and ready-made curves.
fn path_rows(ui: &mut egui::Ui, state: &mut EditorState, id: LayerId, path: Option<&MotionPath>) {
    let language = state.language();
    let mut on = path.is_some();
    if ui.checkbox(&mut on, language.t(Message::MotionPath)).changed() {
        state.set_layer_path(id, on.then(MotionPath::default));
    }
    let Some(path) = path else { return };
    let optional = |value: &Option<String>| value.clone().unwrap_or_default();
    let fields = [
        (Message::MotionPathX, path.x.clone(), false),
        (Message::MotionPathY, path.y.clone(), false),
        (Message::MotionPathRotation, optional(&path.rotation), true),
        (Message::MotionPathAnchorX, optional(&path.anchor_x), false),
        (Message::MotionPathAnchorY, optional(&path.anchor_y), false),
        (Message::MotionPathScaleX, optional(&path.scale_x), false),
        (Message::MotionPathScaleY, optional(&path.scale_y), false),
        (Message::MotionPathSkewX, optional(&path.skew_x), false),
        (Message::MotionPathSkewY, optional(&path.skew_y), false),
    ];
    for (index, (label, saved, rotation)) in fields.into_iter().enumerate() {
        ui.colored_label(theme::text_dim(), language.t(label));
        let vars = if rotation { engine::motion_path::rotation_vars() } else { engine::motion_path::position_vars() };
        let changed = ui.push_id(("layer-path", id, index), |ui| super::param_widgets::expression_text(ui, language, saved, &vars, true)).inner;
        if let Some(text) = changed {
            state.set_layer_path(id, Some(with_path_field(path, index, text)));
        }
    }
    ui.colored_label(theme::text_dim(), language.t(Message::MotionPathHint));
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(theme::text_dim(), language.t(Message::MotionPathPresets));
        for preset in engine::PathPreset::ALL {
            if ui.button(language.t(super::inspector::path_preset_label(preset))).clicked() {
                state.set_layer_path(id, Some(preset.path()));
            }
        }
    });
}

/// `path` with field `index` (in the order of [`path_rows`]) set to `text`; an empty optional
/// field is cleared. Its time base stays.
pub(crate) fn with_path_field(path: &MotionPath, index: usize, text: String) -> MotionPath {
    let mut next = path.fresh();
    let optional = (!text.trim().is_empty()).then(|| text.clone());
    match index {
        0 => next.x = text,
        1 => next.y = text,
        2 => next.rotation = optional,
        3 => next.anchor_x = optional,
        4 => next.anchor_y = optional,
        5 => next.scale_x = optional,
        6 => next.scale_y = optional,
        7 => next.skew_x = optional,
        _ => next.skew_y = optional,
    }
    next
}

/// Whether the frame follows or is locked to a tracked object, the button that stops it, and a
/// menu of the motion tracks of the project the frame can follow ([`EditorState::follow_layer_motion_track`]).
fn follow_rows(ui: &mut egui::Ui, state: &mut EditorState, layer: &Layer) {
    let language = state.language();
    ui.label(language.t(Message::LayerFollowSection));
    let note = if layer.motion.follow.is_some() {
        Message::LayerFollowing
    } else if layer.motion.lock.is_some() {
        Message::LayerLocked
    } else {
        Message::LayerNoFollow
    };
    ui.colored_label(theme::text_dim(), language.t(note));
    if let Some(follow) = layer.motion.follow {
        if let Some(next) = follow_option_rows(ui, language, follow) {
            set_follow_options(state, layer.id, next);
        }
    }
    ui.horizontal(|ui| {
        let tracks: Vec<(u32, String)> = state.project().motion_tracks.iter().map(|track| (track.id, format!("#{} {}", track.id, crate::editor::clip_label(&track.media_path)))).collect();
        ui.add_enabled_ui(!tracks.is_empty(), |ui| {
            ui.menu_button(language.t(Message::LayerFollowTrack), |ui| {
                for (id, label) in tracks {
                    if ui.button(label).clicked() {
                        state.follow_layer_motion_track(layer.id, id);
                        ui.close();
                    }
                }
            });
        });
        if (layer.motion.follow.is_some() || layer.motion.lock.is_some()) && ui.button(language.t(Message::StopFollowing)).clicked() {
            state.change_layer_motion(layer.id, |motion| {
                motion.follow = None;
                motion.lock = None;
            });
        }
    });
}

/// The options of a follow, as on a clip that follows (tracking inspector): scale and distance
/// with the object, turn, and perspective. The follow with them when one was clicked.
fn follow_option_rows(ui: &mut egui::Ui, language: Language, follow: LayerFollow) -> Option<LayerFollow> {
    let (mut scale, mut distance, mut rotation, mut perspective) = (follow.link.follow_scale, follow.follow_distance_scale, follow.link.follow_rotation, follow.perspective);
    let changed = ui.checkbox(&mut scale, language.t(Message::FollowScale)).changed()
        | ui.checkbox(&mut distance, language.t(Message::FollowDistanceScale)).changed()
        | ui.checkbox(&mut rotation, language.t(Message::FollowRotation)).changed()
        | ui.checkbox(&mut perspective, language.t(Message::FollowPerspective)).on_hover_text(language.t(Message::FollowPerspectiveHint)).changed();
    changed.then(|| with_follow_options(follow, scale, distance, rotation, perspective))
}

/// `follow` with its scale, distance, turn and perspective options; the track, anchor, smoothing,
/// reference and offset stay.
pub(crate) fn with_follow_options(follow: LayerFollow, scale: bool, distance: bool, rotation: bool, perspective: bool) -> LayerFollow {
    let mut next = follow;
    next.link.follow_scale = scale;
    next.follow_distance_scale = distance;
    next.link.follow_rotation = rotation;
    next.perspective = perspective;
    next
}

/// Sets the follow of layer `id` to `next`, one undo step; a refusal shows on the status line as
/// every layer edit does.
pub(crate) fn set_follow_options(state: &mut EditorState, id: LayerId, next: LayerFollow) {
    state.change_layer_motion(id, |motion| motion.follow = Some(next));
}

/// The title of the inspector for a layer.
pub(super) fn layer_title(layer: &Layer) -> Message {
    if layer.is_group() { Message::GroupTitle } else { Message::LayerTitle }
}

/// The Content tab of clip `key` of the layers: fit, pan, zoom, turn and opacity with their
/// keyframes, the crop of the source, and Ken Burns for a still image.
pub(super) fn content_rows(ui: &mut egui::Ui, state: &mut EditorState, key: edit::ClipKey, clip: &engine::Clip) {
    let language = state.language();
    let Some(content) = state.content_of(key) else { return };
    ui.colored_label(theme::text_dim(), language.t(Message::FieldFit));
    ui.horizontal(|ui| {
        for (fit, label) in [(ContentFit::Cover, Message::FitCover), (ContentFit::Contain, Message::FitContain), (ContentFit::Stretch, Message::FitStretch)] {
            if ui.selectable_label(content.fit == fit, language.t(label)).clicked() && content.fit != fit {
                state.set_content(key, ClipContent { fit, ..content.clone() });
            }
        }
    });
    let offset = state.content_playhead_offset(key);
    for property in ContentProperty::ALL {
        let Some(value) = state.content_value(key, property) else { return };
        let keys = content.keyframes.get(&property).cloned().unwrap_or_default();
        let on = offset.and_then(|at| keys.iter().find(|k| k.at == at).copied());
        match number_row(ui, language, &content_row(property), value, !keys.is_empty(), on.is_some(), offset.is_some()) {
            RowAction::Set(value) => state.live_content_value(key, property, value),
            RowAction::Toggle => state.toggle_content_keyframe(key, property),
            RowAction::None => {}
        }
        if let (Some(keyframe), Some(at)) = (on, offset) {
            if let Some(easing) = easing_row(ui, language, ("content-easing", key.layer, key.clip, property), keyframe.easing) {
                state.run_layers(|p| edit::set_content_keyframe(p, key, property, at, keyframe.value, Some(easing)));
            }
        }
    }
    ui.separator();
    crop_rows(ui, state, key, &content);
    if clip.is_image() && !clip.is_text() && !clip.is_censor() {
        ui.separator();
        ken_burns_rows(ui, state, key);
    }
}

/// The crop of the source, its four sides in parts of the source.
fn crop_rows(ui: &mut egui::Ui, state: &mut EditorState, key: edit::ClipKey, content: &ClipContent) {
    let language = state.language();
    ui.label(language.t(Message::ContentCropSection));
    let crop = content.crop;
    let sides = [(Message::CropLeft, crop.left), (Message::CropTop, crop.top), (Message::CropRight, crop.right), (Message::CropBottom, crop.bottom)];
    for (index, (label, value)) in sides.into_iter().enumerate() {
        if let Some(value) = plain_row(ui, &language.t(label), value, 0.0..=1.0, 0.002) {
            if let Some(next) = with_crop_side(crop, index, value) {
                state.live_content(key, ClipContent { crop: next, ..content.clone() });
            }
        }
    }
}

/// `crop` with side `index` (left, top, right, bottom) at `value`, when the sides stay apart.
pub(crate) fn with_crop_side(crop: ContentCrop, index: usize, value: f64) -> Option<ContentCrop> {
    let mut next = crop;
    *[&mut next.left, &mut next.top, &mut next.right, &mut next.bottom][index] = value;
    (next.left < next.right && next.top < next.bottom).then_some(next)
}

/// The Ken Burns buttons of a still image: a strength, then one button per move, on its content.
fn ken_burns_rows(ui: &mut egui::Ui, state: &mut EditorState, key: edit::ClipKey) {
    let language = state.language();
    ui.label(language.t(Message::KenBurns));
    let id = ui.scope_id().with("ken-burns-strength");
    let mut percent = ui.data_mut(|data| *data.get_temp_mut_or(id, engine::DEFAULT_KEN_BURNS_STRENGTH * 100.0));
    ui.horizontal(|ui| {
        ui.colored_label(theme::text_dim(), language.t(Message::KenBurnsStrength));
        let max = engine::MAX_KEN_BURNS_STRENGTH * 100.0;
        if drag_field(ui, &mut percent, 0.0..=max, 0.5, 0, "%", None).1 {
            ui.data_mut(|data| data.insert_temp(id, percent));
        }
    });
    ui.horizontal_wrapped(|ui| {
        for preset in engine::KenBurnsPreset::ALL {
            if ui.button(language.t(super::inspector::ken_burns_label(preset))).clicked() {
                state.content_ken_burns(key, preset, percent / 100.0);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text one pass of the Layer tab of `id` draws.
    fn layer_tab_texts(state: &mut EditorState, id: LayerId) -> Vec<String> {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show_layer(ui, state, id));
        output.textures_delta.clear();
        fn collect(shape: &egui::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut texts);
        }
        texts
    }

    #[test]
    fn the_layer_tab_lists_the_layer_effects_with_their_buttons_and_offers_a_follow() {
        let empty = engine::layer::LayerProject { version: engine::SUPPORTED_VERSION, output: engine::Output { width: 1920, height: 1080, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![engine::layer::Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
        let clip = crate::editor::new_clip("a.mp4", Time::ZERO, Time::from_ticks(4 * engine::TICKS_PER_SECOND));
        let (p, id) = edit::add_clip_layer(&empty, engine::layer::LayerKind::Video, None, 0, clip, None).unwrap();
        let mut state = EditorState::new(p.view());
        state.add_layer_effect(id, "packages/fx/blur");
        let language = state.language();
        let texts = layer_tab_texts(&mut state, id);
        for message in [Message::AddLayerEffect, Message::MoveEffectUp, Message::MoveEffectDown, Message::Reset, Message::LayerFollowTrack] {
            let text = language.t(message);
            assert!(texts.iter().any(|drawn| *drawn == text), "{text} in {texts:?}");
        }
        assert!(texts.iter().any(|drawn| drawn == "blur"), "the effect has its card");
        assert!(!texts.iter().any(|drawn| *drawn == language.t(Message::NoLayerEffects)));
    }

    #[test]
    fn a_path_field_left_empty_clears_it_and_keeps_the_time_base() {
        let mut path = MotionPath::new("0", "0", None);
        path.origin = 2.0;
        let next = with_path_field(&path, 5, "1 + 0.1*t".to_owned());
        assert_eq!(next.scale_x.as_deref(), Some("1 + 0.1*t"));
        assert_eq!(next.origin, 2.0);
        let cleared = with_path_field(&next, 5, "  ".to_owned());
        assert_eq!(cleared.scale_x, None);
        let anchor = with_path_field(&path, 3, "0.5 + 0.1*t".to_owned());
        assert_eq!(anchor.anchor_x.as_deref(), Some("0.5 + 0.1*t"));
        assert_eq!(with_path_field(&path, 8, "t".to_owned()).skew_y.as_deref(), Some("t"));
    }

    #[test]
    fn the_follow_options_of_a_layer_are_set_from_the_layer_tab_in_one_undo_step() {
        let empty = engine::layer::LayerProject { version: engine::SUPPORTED_VERSION, output: engine::Output { width: 1920, height: 1080, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![engine::layer::Track::default(), engine::layer::Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
        let four = Time::from_ticks(4 * engine::TICKS_PER_SECOND);
        let (p, source) = edit::add_clip_layer(&empty, LayerKind::Video, None, 0, crate::editor::new_clip("a.mp4", Time::ZERO, four), None).unwrap();
        let (mut p, follower) = edit::add_clip_layer(&p, LayerKind::Video, None, 1, crate::editor::new_clip("b.mp4", Time::ZERO, four), None).unwrap();
        let sample = engine::TrackSample { source_time: Time::ZERO, cx: 0.5, cy: 0.5, w: 0.2, h: 0.2, angle: 0.0, confidence: 1.0, manual: true, quad: None };
        p.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 1, media_path: "a.mp4".into(), aspect: 16.0 / 9.0, samples: vec![sample] });
        let follow = LayerFollow { link: engine::TrackLink { track_id: 1, anchor_source_time: Time::ZERO, follow_scale: false, follow_rotation: false, smooth: 0.5 }, ref_layer: source, ref_clip: 0, offset: [0.1, 0.0], follow_distance_scale: false, perspective: false };
        let mut motion = edit::find_layer(&p, follower).unwrap().motion.clone();
        motion.follow = Some(follow);
        let p = edit::set_layer_motion(&p, follower, motion).unwrap();
        let mut state = EditorState::new(p.view());
        let language = state.language();
        let texts = layer_tab_texts(&mut state, follower);
        for message in [Message::FollowScale, Message::FollowDistanceScale, Message::FollowRotation, Message::FollowPerspective] {
            let text = language.t(message);
            assert!(texts.iter().any(|drawn| *drawn == text), "{text} in {texts:?}");
        }
        let next = with_follow_options(follow, true, true, true, true);
        assert_eq!((next.link.track_id, next.link.smooth, next.ref_layer, next.offset), (1, 0.5, source, [0.1, 0.0]), "only the options change");
        set_follow_options(&mut state, follower, next);
        assert_eq!(edit::find_layer(state.layers(), follower).unwrap().motion.follow, Some(next));
        state.undo();
        assert_eq!(edit::find_layer(state.layers(), follower).unwrap().motion.follow, Some(follow), "one undo step");
    }

    #[test]
    fn a_crop_side_past_the_opposite_one_is_refused() {
        let crop = ContentCrop::default();
        assert_eq!(with_crop_side(crop, 0, 0.25).map(|c| c.left), Some(0.25));
        assert_eq!(with_crop_side(crop, 2, 0.0), None);
    }
}
