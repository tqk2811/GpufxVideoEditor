//! The timeline panel: toolbar, ruler, track headers and clips.

use super::icons::{self, Icon};
use super::{numeric, theme, UiRequest};
use crate::editor::{clip_name, format_speed, DropBatch, EditorState, MarkerDrag};
use crate::i18n::{Language, Message};
use crate::media::MediaItem;
use crate::timeline::drag::DragKind;
use crate::timeline::hit::{hit_test, transition_hit_test, transition_span, ClipZone, TransitionKey, MIN_CLIP_WIDTH};
use crate::timeline::ruler::{format_time, major_step, marker_at, ruler_ticks};
use crate::timeline::layers::{block_at, layer_zone, row_of, LayerBlock, LayerCommand, LayerZone};
use crate::timeline::view::{content_end, Row, RowShape, ViewArea, Wheel};
use crate::visuals::levels::{bar_fraction, peak_bucket};
use crate::visuals::plan::{bar_span, bucket_step, bucket_time, split_body, tile_source_ticks, tile_ticks, visible_cells, BAR_GAP, BAR_WIDTH};
use crate::visuals::{ClipVisuals, SourceView};
use egui::{Align, Align2, Color32, CornerRadius, CursorIcon, Event, FontId, Layout, Mesh, MouseWheelUnit, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, UiBuilder, Vec2};
use std::cell::RefCell;
use engine::{Clip, ClipKey, Time, TrackKind};

const TOOLBAR_HEIGHT: f32 = 36.0;
const RULER_HEIGHT: f32 = 26.0;
/// Room for the kind icon, a label such as "V12", and the three buttons of the row.
const HEADER_WIDTH: f32 = 132.0;
/// A button of a track header.
const HEADER_BUTTON: f32 = 24.0;
const LINE_SCROLL_POINTS: f32 = 50.0;
const CLIP_HEADER_HEIGHT: f32 = 14.0;
/// The side of the letter that marks a text clip in its name strip.
const TEXT_ICON_SIDE: f32 = 10.0;
const KEYFRAME_MARK_RADIUS: f32 = 3.5;
/// Pixels between the hatch lines of a hold.
const HOLD_HATCH_PITCH: f32 = 6.0;
/// How far above the bottom edge of a clip its keyframe marks sit.
const KEYFRAME_MARK_MARGIN: f32 = 5.0;
/// How tall the confidence strip of a motion track is at the bottom of a clip.
const TRACK_STRIP_HEIGHT: f32 = 3.0;
/// How far, in seconds of source, a sample colours the strip around it.
const TRACK_STRIP_REACH: f64 = 0.25;
const CLIP_RADIUS: u8 = 4;
const ZOOM_SLIDER_WIDTH: f32 = 130.0;
const PLAYHEAD_MARKER: f32 = 6.0;
/// The flag of a marker on the ruler: how wide and how tall.
const MARKER_FLAG_WIDTH: f32 = 9.0;
const MARKER_FLAG_HEIGHT: f32 = 9.0;
/// How far the pointer must go from the press before a held marker moves.
const MARKER_MOVE_POINTS: f32 = 3.0;
/// The colours a marker can be given in its menu, after the default one.
const MARKER_COLORS: [engine::Rgba; 6] = [[235, 70, 70, 255], [255, 150, 40, 255], [240, 210, 50, 255], [80, 200, 100, 255], [70, 150, 255, 255], [170, 100, 240, 255]];
/// How tall the tick of a beat is on a clip, and of a downbeat.
const BEAT_TICK: f32 = 5.0;
const DOWNBEAT_TICK: f32 = 9.0;
/// Beats closer than this on screen are not drawn one by one: only the downbeats are, and when
/// those are closer too, none.
const MIN_BEAT_SPACING: f32 = 4.0;
/// The picture shape used until a source says its own.
const DEFAULT_ASPECT: f32 = 16.0 / 9.0;
const DRAGGED_OPACITY: f32 = 0.5;
/// The bar along the top of a layer block: pressing it selects (and drags) the layer, not a clip.
const LAYER_BAR_HEIGHT: f32 = 5.0;
/// The square of the expand button and of the warning badge on a block.
const LAYER_BUTTON: f32 = 14.0;
/// How far each group level indents the header of its tracks.
const GROUP_INDENT: f32 = 8.0;
const HIDDEN_OPACITY: f32 = 0.35;

pub fn show(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    let rect = ui.max_rect();
    let toolbar_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), TOOLBAR_HEIGHT.min(rect.height())));
    let body = Rect::from_min_max(Pos2::new(rect.left(), toolbar_rect.bottom()), rect.max);
    ui.painter_at(rect).hline(rect.x_range(), toolbar_rect.bottom(), Stroke::new(1.0, theme::border()));
    ui.scope_builder(UiBuilder::new().max_rect(toolbar_rect.shrink2(Vec2::new(6.0, 0.0))), |ui| toolbar(ui, state, toolbar_rect));
    if body.height() > RULER_HEIGHT {
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| timeline(ui, state, requests, body));
    }
}

fn toolbar(ui: &mut egui::Ui, state: &mut EditorState, toolbar_rect: Rect) {
    let language = state.language();
    ui.allocate_ui_with_layout(ui.max_rect().size(), Layout::left_to_right(Align::Center), |ui| {
        ui.add_enabled_ui(state.can_undo(), |ui| {
            if icons::button(ui, Icon::Undo, &language.t(Message::UndoShortcut), false).clicked() {
                state.undo();
            }
        });
        ui.add_enabled_ui(state.can_redo(), |ui| {
            if icons::button(ui, Icon::Redo, &language.t(Message::RedoShortcut), false).clicked() {
                state.redo();
            }
        });
        ui.separator();
        let can_edit_selection = state.selection().is_some() && !state.selection_locked();
        ui.add_enabled_ui(can_edit_selection, |ui| {
            if icons::button(ui, Icon::Scissors, &language.t(Message::SplitShortcut), false).clicked() {
                state.split_selected();
            }
            if icons::button(ui, Icon::TrimLeft, &language.t(Message::TrimBefore), false).clicked() {
                state.trim_start_to_playhead();
            }
            if icons::button(ui, Icon::TrimRight, &language.t(Message::TrimAfter), false).clicked() {
                state.trim_end_to_playhead();
            }
        });
        let can_delete_transition = state.selected_transition().is_some_and(|key| !state.is_track_locked(key.track));
        ui.add_enabled_ui(can_edit_selection || can_delete_transition, |ui| {
            if icons::button(ui, Icon::Trash, &language.t(Message::DeleteShortcut), false).clicked() {
                state.delete_selected();
            }
        });
        ui.separator();
        if icons::button(ui, Icon::Marker, &language.t(Message::MarkerAddShortcut), false).clicked() {
            state.add_marker_at_playhead();
        }
        if icons::button(ui, Icon::Magnet, &language.t(Message::SnapToggle), !state.ui.snap_off).clicked() {
            state.ui.snap_off = !state.ui.snap_off;
        }
        if icons::button(ui, Icon::FollowPlayhead, &language.t(Message::FollowPlayheadToggle), !state.ui.follow_playhead_off).clicked() {
            state.ui.follow_playhead_off = !state.ui.follow_playhead_off;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| zoom_controls(ui, state, toolbar_rect));
    });
}

/// The zoom slider moves around the middle of the track area, as the wheel moves around the pointer.
fn zoom_controls(ui: &mut egui::Ui, state: &mut EditorState, toolbar_rect: Rect) {
    let width = f64::from((toolbar_rect.width() - HEADER_WIDTH).max(1.0));
    let area = ViewArea { content_end: content_end(state.project()), width, content_height: state.view.content_height(&track_kinds(state)), rows_height: 0.0 };
    let center = width / 2.0;
    let language = state.language();
    if icons::button(ui, Icon::ZoomIn, &language.t(Message::ZoomIn), false).clicked() {
        state.view.zoom_at(1.25, center, &area);
    }
    let mut fraction = state.view.zoom_fraction();
    ui.spacing_mut().slider_width = ZOOM_SLIDER_WIDTH;
    if numeric::add_slider(ui, egui::Slider::new(&mut fraction, 0.0..=1.0).show_value(false)).changed() {
        state.view.set_zoom_fraction(fraction, center, &area);
    }
    if icons::button(ui, Icon::ZoomOut, &language.t(Message::ZoomOut), false).clicked() {
        state.view.zoom_at(0.8, center, &area);
    }
}

fn timeline(ui: &mut egui::Ui, state: &mut EditorState, requests: &mut Vec<UiRequest>, rect: Rect) {
    ui.allocate_rect(rect, Sense::hover());
    let tracks_left = rect.left() + HEADER_WIDTH;
    let ruler_rect = Rect::from_min_max(Pos2::new(tracks_left, rect.top()), Pos2::new(rect.right(), rect.top() + RULER_HEIGHT));
    let tracks_rect = Rect::from_min_max(Pos2::new(tracks_left, ruler_rect.bottom()), rect.max);
    let header_rect = Rect::from_min_max(Pos2::new(rect.left(), ruler_rect.bottom()), Pos2::new(tracks_left, rect.bottom()));

    let area = view_area(state, tracks_rect);
    state.view.clamp_scroll(&area);
    // While playing, the view follows the playhead a page at a time, unless the user is dragging.
    if state.is_playing() && !state.ui.follow_playhead_off && state.drag.is_none() {
        let playhead = state.playhead();
        state.view.follow(playhead, &area);
    }
    handle_wheel(ui, state, rect, tracks_rect, &area);

    let ruler_response = ui.interact(ruler_rect, ui.scope_id().with("ruler"), Sense::click_and_drag());
    handle_ruler(ui, state, &ruler_response, tracks_left);

    let tracks_response = ui.interact(tracks_rect, ui.scope_id().with("tracks"), Sense::click_and_drag());
    handle_tracks(ui, state, &tracks_response, tracks_rect);
    layer_buttons(ui, state, tracks_rect);
    let media_preview = handle_media_drop(ui, state, rect, tracks_rect);
    resolve_file_drops(ui, state, rect, tracks_rect);
    // A drop can shrink the content, so the limits are measured again.
    state.view.clamp_scroll(&view_area(state, tracks_rect));

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, theme::panel());
    draw_rows(ui, state, tracks_rect);
    draw_ruler(&painter, state, ruler_rect);
    add_track_menu(ui, state, Rect::from_min_max(rect.min, Pos2::new(tracks_left, ruler_rect.bottom())));
    headers(ui, state, header_rect, requests);
    painter.vline(tracks_left, rect.y_range(), Stroke::new(1.0, theme::border()));
    draw_marker_lines(&painter, state, ruler_rect, tracks_rect);
    draw_playhead(&painter, state, ruler_rect, tracks_rect);
    let moving_out = state.drag.filter(|drag| matches!(drag.kind, DragKind::Move)).and_then(|drag| {
        let pointer = ui.ctx().pointer_latest_pos().filter(|pointer| outside_the_rows(state, tracks_rect, *pointer))?;
        let clip = state.project().tracks.get(drag.key.track)?.clips.get(drag.key.clip)?;
        let start = state.view.x_to_time(f64::from((pointer.x - tracks_rect.left()).max(0.0))).saturating_sub(drag.grab_offset).max(Time::ZERO);
        Some(DropPreview { track: None, start, end: start.saturating_add(clip.duration) })
    });
    if let Some(preview) = media_preview.or(moving_out) {
        draw_drop_preview(ui, state, tracks_rect, preview);
    }
}

/// A press on the ruler: on a marker it holds the marker, which a drag moves and a click goes to;
/// anywhere else it moves the playhead, pulled onto a clip edge, marker or beat unless Shift is
/// held. A right click on a marker opens its menu.
fn handle_ruler(ui: &egui::Ui, state: &mut EditorState, response: &egui::Response, tracks_left: f32) {
    let x_of = |pointer: Pos2| f64::from(pointer.x - tracks_left);
    let (primary, free) = ui.input(|input| (input.pointer.primary_down(), input.modifiers.shift));
    if response.is_pointer_button_down_on() && primary {
        if state.ui.marker_drag.is_none() && response.drag_started_by(egui::PointerButton::Primary) || state.ui.marker_drag.is_none() && ui.input(|input| input.pointer.primary_pressed()) {
            let press = ui.input(|input| input.pointer.press_origin());
            state.ui.marker_drag = press.and_then(|press| marker_at(&state.view, &state.project().markers, x_of(press)).map(|marker| MarkerDrag { marker, press_x: press.x, moved: false, revision: state.revision() }));
        }
        match (state.ui.marker_drag, response.interact_pointer_pos()) {
            (Some(mut drag), Some(pointer)) => {
                if drag.moved || (pointer.x - drag.press_x).abs() >= MARKER_MOVE_POINTS {
                    drag.moved = true;
                    state.ui.marker_drag = Some(drag);
                    let time = state.snapped_marker_time(drag, state.view.x_to_time(x_of(pointer)).max(Time::ZERO), free);
                    state.live_marker(drag.marker, time);
                }
            }
            (None, Some(pointer)) => {
                let time = state.snapped_scrub_time(state.view.x_to_time(x_of(pointer)).max(Time::ZERO), free);
                state.scrub_to(time);
            }
            _ => {}
        }
    } else {
        if let Some(drag) = state.ui.marker_drag.take() {
            if !drag.moved {
                if let Some(at) = state.project().markers.get(drag.marker).map(|marker| marker.at) {
                    state.scrub_to(at);
                }
            }
        }
        state.end_scrub();
    }

    let hovered = response.hover_pos().and_then(|pointer| marker_at(&state.view, &state.project().markers, x_of(pointer)));
    if hovered.is_some() || state.ui.marker_drag.is_some_and(|drag| drag.moved) {
        ui.ctx().set_cursor_icon(if state.ui.marker_drag.is_some() { CursorIcon::Grabbing } else { CursorIcon::Grab });
    }
    if hovered.is_some() && state.ui.marker_drag.is_none() {
        let hint = state.language().t(Message::MarkerHint);
        let label = hovered.and_then(|marker| state.project().markers.get(marker)).map(|marker| marker.label.clone()).filter(|label| !label.is_empty());
        response.clone().on_hover_text(label.map_or(hint.clone(), |label| format!("{label}\n{hint}")));
    }
    if response.secondary_clicked() {
        state.ui.marker_menu = response.interact_pointer_pos().and_then(|pointer| marker_at(&state.view, &state.project().markers, x_of(pointer))).and_then(|marker| state.project().markers.get(marker).map(|found| (marker, found.label.clone())));
    }
    marker_menu(state, response);
}

/// The menu of the marker last right-clicked: its label, its colour and a button to remove it.
/// The label is written when the field loses focus or Enter is pressed, as one undo step.
fn marker_menu(state: &mut EditorState, response: &egui::Response) {
    let Some((marker, mut label)) = state.ui.marker_menu.clone() else { return };
    let Some(current) = state.project().markers.get(marker).cloned() else {
        state.ui.marker_menu = None;
        return;
    };
    let language = state.language();
    let mut remove = false;
    let mut color = None;
    let mut commit_label = false;
    let shown = response.context_menu(|ui| {
        ui.horizontal(|ui| {
            ui.label(language.t(Message::MarkerLabel));
            let field = ui.add(egui::TextEdit::singleline(&mut label).char_limit(engine::MAX_MARKER_LABEL).desired_width(160.0));
            commit_label = field.lost_focus();
        });
        ui.horizontal(|ui| {
            ui.label(language.t(Message::MarkerColor));
            if ui.selectable_label(current.color.is_none(), language.t(Message::MarkerDefaultColor)).clicked() {
                color = Some(None);
            }
            for choice in MARKER_COLORS {
                let (rect, swatch) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                ui.painter().rect_filled(rect, CornerRadius::same(3), Color32::from_rgba_unmultiplied(choice[0], choice[1], choice[2], choice[3]));
                if current.color == Some(choice) {
                    ui.painter().rect_stroke(rect, CornerRadius::same(3), Stroke::new(2.0, theme::selected()), StrokeKind::Outside);
                }
                if swatch.clicked() {
                    color = Some(Some(choice));
                }
            }
        });
        ui.separator();
        if ui.button(language.t(Message::MarkerRemove)).clicked() {
            remove = true;
            ui.close();
        }
    });
    if remove {
        state.ui.marker_menu = None;
        state.remove_marker(marker);
        return;
    }
    if let Some(color) = color {
        state.set_marker(marker, label.trim().to_owned(), color);
    } else if commit_label && label.trim() != current.label {
        state.set_marker(marker, label.trim().to_owned(), current.color);
    }
    // A menu that closed takes its draft with it.
    state.ui.marker_menu = if shown.is_some() { Some((marker, label)) } else { None };
}

/// Where a clip held over the timeline would land: on track `track`, or on the new track a drop
/// makes when `None`, from `start` to `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DropPreview {
    track: Option<usize>,
    start: Time,
    end: Time,
}

/// Whether `pointer` is on the ruler, which is always there, or in the track area but on no row:
/// where a drop makes a new track.
fn outside_the_rows(state: &EditorState, tracks_rect: Rect, pointer: Pos2) -> bool {
    tracks_rect.with_min_y(tracks_rect.top() - RULER_HEIGHT).contains(pointer) && state.view.track_at_y(f64::from(pointer.y - tracks_rect.top()), &track_kinds(state), f64::from(tracks_rect.height())).is_none()
}

/// Where a drop at `pointer` goes: the row under it, or `None` for a new track, and the time.
fn drop_target(state: &EditorState, tracks_rect: Rect, pointer: Pos2) -> (Option<usize>, Time) {
    let track = state.view.track_at_y(f64::from(pointer.y - tracks_rect.top()), &track_kinds(state), f64::from(tracks_rect.height()));
    (track, state.view.x_to_time(f64::from((pointer.x - tracks_rect.left()).max(0.0))))
}

/// Takes a file dragged from the library when it is released over the timeline. While one is held
/// there, where it would land: nothing over a track that would refuse it.
fn handle_media_drop(ui: &egui::Ui, state: &mut EditorState, timeline_rect: Rect, tracks_rect: Rect) -> Option<DropPreview> {
    let ctx = ui.ctx().clone();
    let item = egui::DragAndDrop::payload::<MediaItem>(&ctx)?;
    let pointer = ctx.pointer_latest_pos()?;
    ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with("media-drag"))).text(pointer + Vec2::new(14.0, 14.0), Align2::LEFT_TOP, &item.name, FontId::proportional(13.0), theme::text());
    if !timeline_rect.contains(pointer) {
        return None;
    }
    let (track, at) = drop_target(state, tracks_rect, pointer);
    let free = ctx.input(|input| input.modifiers.shift);
    let at = state.snapped_drop_time(at, item.duration, track, free).max(Time::ZERO);
    if ctx.input(|input| input.pointer.any_released()) {
        if egui::DragAndDrop::take_payload::<MediaItem>(&ctx).is_some() {
            if d3d12_backend::is_asset_source(&item.source) && item.kind == crate::media::MediaKind::Audio {
                state.place_library_audio(&item, crate::editor::LibraryTarget::Dropped { track, at });
            } else {
                state.drop_media(&item, track, at);
            }
        }
        return None;
    }
    let duration = item.duration.unwrap_or(crate::editor::DEFAULT_CLIP_DURATION);
    let start = match track {
        None => at,
        Some(index) => {
            let target = state.project().tracks.get(index).filter(|target| !target.locked && state.track_takes(&item, index))?;
            engine::nearest_free_start(target, None, duration, at)?
        }
    };
    Some(DropPreview { track, start, end: start.saturating_add(duration) })
}

/// Turns the files the window was given into drops at the place they fell. Files of one drop share
/// that place: each follows the one before it.
fn resolve_file_drops(ui: &egui::Ui, state: &mut EditorState, timeline_rect: Rect, tracks_rect: Rect) {
    let files = std::mem::take(&mut state.ui.files_dropped);
    let Some((_, first)) = files.first() else { return };
    if state.edits_blocked() {
        return;
    }
    let points = ui.ctx().pixels_per_point();
    // A drop on another window did not fall on the timeline.
    let same_window = state.ui.files_dropped_viewport == ui.ctx().viewport_id();
    let place = first.filter(|_| same_window).map(|at| Pos2::new(at.x / points, at.y / points)).or_else(|| ui.ctx().pointer_latest_pos().filter(|_| same_window));
    let Some(pointer) = place.filter(|pointer| timeline_rect.contains(*pointer)) else {
        state.report_info(Message::DropOnTimeline);
        return;
    };
    let (track, at) = drop_target(state, tracks_rect, pointer);
    state.ui.drop_batches.push_back(DropBatch { files: files.into_iter().map(|(path, _)| path).collect(), track, at });
}

/// The frame of the clip a drop would add, where it would land. For a new track, the top row of the
/// track area, where that track will appear, is outlined and tinted as well.
fn draw_drop_preview(ui: &egui::Ui, state: &EditorState, tracks_rect: Rect, preview: DropPreview) {
    let painter = ui.painter_at(tracks_rect);
    let row = match preview.track {
        Some(track) => row_rect(state, tracks_rect, track, &track_kinds(state)),
        None => {
            let row = Rect::from_min_size(tracks_rect.left_top(), Vec2::new(tracks_rect.width(), state.view.row_height(TrackKind::Video) as f32));
            painter.rect_filled(row.shrink(1.0), CornerRadius::same(CLIP_RADIUS), theme::accent().gamma_multiply(0.18));
            painter.rect_stroke(row.shrink(1.0), CornerRadius::same(CLIP_RADIUS), Stroke::new(1.5, theme::accent()), StrokeKind::Inside);
            row
        }
    };
    let clip = span_rect(state, tracks_rect, row, preview.start, preview.end);
    painter.rect_filled(clip, CornerRadius::same(CLIP_RADIUS), theme::accent().gamma_multiply(0.35));
    painter.rect_stroke(clip, CornerRadius::same(CLIP_RADIUS), Stroke::new(2.0, theme::drop_outline()), StrokeKind::Inside);
}

fn add_track_menu(ui: &mut egui::Ui, state: &mut EditorState, rect: Rect) {
    let language = state.language();
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        ui.menu_button(language.t(Message::AddTrack), |ui| {
            if ui.button(language.t(Message::AddVideoTrack)).clicked() {
                state.add_track(TrackKind::Video);
                ui.close();
            }
            if ui.button(language.t(Message::AddAudioTrack)).clicked() {
                state.add_track(TrackKind::Audio);
                ui.close();
            }
            if ui.button(language.t(Message::AddStickerTrack)).clicked() {
                state.add_track(TrackKind::Sticker);
                ui.close();
            }
            if ui.button(language.t(Message::AddTextTrack)).clicked() {
                state.add_track(TrackKind::Text);
                ui.close();
            }
            ui.separator();
            if ui.button(language.t(Message::AddAdjustmentLayer)).on_hover_text(language.t(Message::AddAdjustmentLayerHint)).clicked() {
                state.add_adjustment_at_playhead();
                ui.close();
            }
        });
    });
}

fn view_area(state: &EditorState, tracks_rect: Rect) -> ViewArea {
    ViewArea { content_end: content_end(state.project()), width: f64::from(tracks_rect.width()), content_height: state.view.content_height(&track_kinds(state)), rows_height: f64::from(tracks_rect.height()) }
}

fn handle_wheel(ui: &egui::Ui, state: &mut EditorState, rect: Rect, tracks_rect: Rect, area: &ViewArea) {
    if !ui.rect_contains_pointer(rect) {
        return;
    }
    let cursor_x = ui.ctx().pointer_latest_pos().map_or(0.0, |p| f64::from(p.x - tracks_rect.left()));
    let view = &mut state.view;
    let height_before = view.track_height();
    let now = ui.ctx().input(|input| input.time);
    ui.ctx().input_mut(|input| {
        let mut consumed = false;
        input.events.retain(|event| {
            let Event::MouseWheel { unit, delta, modifiers, .. } = event else {
                return true;
            };
            let points = match unit {
                MouseWheelUnit::Point => *delta,
                MouseWheelUnit::Line => *delta * LINE_SCROLL_POINTS,
                MouseWheelUnit::Page => Vec2::new(delta.x * tracks_rect.width(), delta.y * tracks_rect.height()),
            };
            let wheel = Wheel { ctrl: modifiers.command, shift: modifiers.shift, alt: modifiers.alt, delta_x: f64::from(points.x), delta_y: f64::from(points.y), cursor_x };
            let used = view.apply_wheel(wheel, area);
            consumed |= used;
            !used
        });
        if consumed {
            input.smooth_scroll_delta = Vec2::ZERO;
        }
    });
    if view.track_height() != height_before {
        state.ui.track_height_changed_at = Some(now);
    }
}

fn handle_tracks(ui: &egui::Ui, state: &mut EditorState, response: &egui::Response, tracks_rect: Rect) {
    let kinds = track_kinds(state);
    let height = f64::from(tracks_rect.height());
    let local = |pos: Pos2| (f64::from(pos.x - tracks_rect.left()), f64::from(pos.y - tracks_rect.top()));

    let blocks = state.layer_blocks();
    let layer_hit = |state: &EditorState, pointer: Pos2| layer_hit(state, &blocks, &kinds, tracks_rect, pointer);

    if response.clicked() {
        if let Some((block, _)) = response.interact_pointer_pos().and_then(|pointer| layer_hit(state, pointer)) {
            if ui.input(|input| input.modifiers.command) {
                state.toggle_layer_in_selection(block.id);
            } else {
                state.select_layer(Some(block.id));
            }
        } else if let Some(pointer) = response.interact_pointer_pos() {
            let (x, y) = local(pointer);
            let track = state.view.track_at_y(y, &kinds, height);
            if let Some(transition) = track.and_then(|track| transition_hit_test(state.project(), &state.view, track, x)) {
                state.select_transition(Some(transition));
            } else {
                let hit = track.and_then(|track| hit_test(state.project(), &state.view, track, x));
                // Ctrl + click adds a clip to the selection, for "Paste attributes".
                let add = ui.input(|input| input.modifiers.command);
                match hit {
                    Some(hit) if add => state.toggle_in_selection(hit.key),
                    _ => state.select(hit.map(|hit| hit.key)),
                }
            }
        }
    }

    // A double click on a clip selects it and brings the playhead to its start.
    if response.double_clicked() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let (x, y) = local(pointer);
            let track = state.view.track_at_y(y, &kinds, height);
            let on_transition = track.and_then(|track| transition_hit_test(state.project(), &state.view, track, x)).is_some();
            if let Some(hit) = track.and_then(|track| hit_test(state.project(), &state.view, track, x)).filter(|_| !on_transition) {
                state.select_and_seek(hit.key);
            }
        }
    }

    // A right click on a layer bar selects the layer and opens the layer menu.
    if response.secondary_clicked() {
        state.ui.layer_menu = response.interact_pointer_pos().and_then(|pointer| layer_hit(state, pointer)).map(|(block, _)| block.id);
        if let Some(id) = state.ui.layer_menu.filter(|id| !state.is_layer_selected(*id)) {
            state.select_layer(Some(id));
        }
    }
    if state.ui.layer_menu.is_some() {
        layer_menu(state, response);
        return;
    }
    // A right click selects the clip under it and opens its menu; elsewhere it opens nothing.
    if response.secondary_clicked() {
        state.ui.clip_menu = response.interact_pointer_pos().and_then(|pointer| {
            let (x, y) = local(pointer);
            state.view.track_at_y(y, &kinds, height).and_then(|track| hit_test(state.project(), &state.view, track, x)).map(|hit| hit.key)
        });
        // A right click on a clip already selected keeps the others selected with it.
        if let Some(key) = state.ui.clip_menu.filter(|key| !state.is_selected(*key)) {
            state.select(Some(key));
        }
    }
    if let Some(key) = state.ui.clip_menu {
        let language = state.language();
        let locked = state.is_track_locked(key.track);
        let (has_sound, has_beats) = state.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).map_or((false, false), |clip| (!clip.is_still(), state.project().clip_beats(clip).is_some()));
        let mut delete = false;
        let mut detect = false;
        let mut clear = false;
        let reversed = state.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).map(|clip| clip.reverse);
        let mut reverse = None;
        let mut copy_attributes = false;
        let mut paste_attributes = false;
        let can_paste = state.has_copied_attributes();
        let shows_video = has_sound && state.project().tracks.get(key.track).is_some_and(|track| track.kind.shows_picture());
        let scene_progress = state.scene_progress().filter(|(running, _)| *running == key).map(|(_, progress)| progress);
        let mut scenes = None;
        let mut cancel_scenes = false;
        let mut arrange = None;
        // Laying clips on beats needs beats on another track.
        let can_arrange = !crate::beats::timeline_beats(state.project(), key.track).is_empty();
        response.context_menu(|ui| {
            let enabled = |ui: &mut egui::Ui, message: Message, flag: &mut bool| {
                let button = ui.add_enabled(!locked, egui::Button::new(language.t(message)));
                let button = if locked { button.on_disabled_hover_text(language.t(Message::TrackLockedNote)) } else { button };
                if button.clicked() {
                    *flag = true;
                    ui.close();
                }
            };
            enabled(ui, Message::DeleteShortcut, &mut delete);
            if ui.button(language.t(Message::CopyAttributesShortcut)).clicked() {
                copy_attributes = true;
                ui.close();
            }
            if ui.add_enabled(can_paste, egui::Button::new(language.t(Message::PasteAttributesShortcut))).clicked() {
                paste_attributes = true;
                ui.close();
            }
            // A still has no frames to play backwards.
            if let Some(mut on) = reversed.filter(|_| has_sound) {
                if ui.add_enabled(!locked, egui::Checkbox::new(&mut on, language.t(Message::Reverse))).clicked() {
                    reverse = Some(on);
                    ui.close();
                }
            }
            if has_sound {
                ui.separator();
                enabled(ui, Message::DetectBeats, &mut detect);
                if has_beats {
                    enabled(ui, Message::ClearBeats, &mut clear);
                }
            }
            if let Some(progress) = scene_progress {
                if ui.button(language.t(Message::CancelScenes((progress * 100.0).round() as u32))).clicked() {
                    cancel_scenes = true;
                    ui.close();
                }
            } else if shows_video {
                ui.menu_button(language.t(Message::SceneCuts), |ui| {
                    let mut split = false;
                    enabled(ui, Message::SplitAtScenes, &mut split);
                    if ui.button(language.t(Message::MarkScenes)).clicked() {
                        scenes = Some(true);
                        ui.close();
                    }
                    if split {
                        scenes = Some(false);
                    }
                });
            }
            if can_arrange {
                ui.add_enabled_ui(!locked, |ui| {
                    ui.menu_button(language.t(Message::ArrangeOnBeats), |ui| {
                        for every in [1, 2, 4] {
                            if ui.button(language.t(Message::ArrangeEvery(every))).on_hover_text(language.t(Message::ArrangeOnBeatsHint)).clicked() {
                                arrange = Some(every);
                                ui.close();
                            }
                        }
                    });
                });
            }
        });
        if cancel_scenes {
            state.ui.clip_menu = None;
            state.cancel_scenes();
        }
        if let Some(markers_only) = scenes {
            state.ui.clip_menu = None;
            state.ui.scene_request = Some((key, markers_only));
        }
        if let Some(every) = arrange {
            state.ui.clip_menu = None;
            state.arrange_on_beats(key, every as usize);
        }
        if delete || detect || clear || reverse.is_some() {
            state.ui.clip_menu = None;
            state.select(Some(key));
        }
        if copy_attributes || paste_attributes {
            state.ui.clip_menu = None;
        }
        if copy_attributes {
            // From the clip right-clicked, which may be one of several selected.
            let others = state.selected_clips();
            state.select(Some(key));
            state.copy_attributes();
            for other in others.into_iter().filter(|other| *other != key) {
                state.toggle_in_selection(other);
            }
        } else if paste_attributes {
            state.open_paste_attributes();
        } else if let Some(on) = reverse {
            state.set_reverse(on);
        } else if delete {
            state.delete_selected();
        } else if detect {
            state.detect_beats(key);
        } else if clear {
            state.clear_beats(key);
        }
    }

    if response.drag_started_by(egui::PointerButton::Primary) {
        let press = ui.ctx().input(|input| input.pointer.press_origin());
        if let Some((block, zone)) = press.and_then(|press| layer_hit(state, press)) {
            let (x, _) = local(press.unwrap_or_default());
            if !state.is_track_locked(block.row) {
                state.begin_layer_drag(&block, zone, state.view.x_to_time(x));
            }
        } else if let Some(press) = press {
            let (x, y) = local(press);
            let track = state.view.track_at_y(y, &kinds, height);
            if let Some(transition) = track.and_then(|track| transition_hit_test(state.project(), &state.view, track, x)) {
                state.select_transition(Some(transition));
            } else if let Some(hit) = track.and_then(|track| hit_test(state.project(), &state.view, track, x)) {
                state.select(Some(hit.key));
                state.begin_clip_drag(hit, state.view.x_to_time(x));
            }
        }
    }

    if response.drag_stopped_by(egui::PointerButton::Primary) && state.layer_drag.is_some() {
        match response.interact_pointer_pos() {
            Some(pointer) => {
                let (x, y) = local(pointer);
                let free = ui.input(|input| input.modifiers.shift);
                state.finish_layer_drag(state.view.x_to_time(x).max(Time::ZERO), state.view.track_at_y(y, &kinds, height), free);
            }
            None => state.layer_drag = None,
        }
    }
    if response.drag_stopped_by(egui::PointerButton::Primary) {
        if let (Some(drag), Some(pointer)) = (state.drag, response.interact_pointer_pos()) {
            let (x, y) = local(pointer);
            let free = ui.input(|input| input.modifiers.shift);
            if outside_the_rows(state, tracks_rect, pointer) {
                state.finish_drag_on_new_track(drag, state.view.x_to_time(x), free);
            } else {
                let snapped = state.snapped_drag(&drag, state.view.x_to_time(x), state.view.track_at_y(y, &kinds, height), free);
                state.finish_drag(snapped.command);
            }
        }
        state.drag = None;
    }

    let cursor = if state.drag.is_some() || state.layer_drag.is_some_and(|drag| drag.zone == LayerZone::Move) {
        Some(CursorIcon::Grabbing)
    } else if state.layer_drag.is_some() {
        Some(CursorIcon::ResizeHorizontal)
    } else {
        response.hover_pos().and_then(|pointer| {
            if let Some((block, zone)) = layer_hit(state, pointer) {
                if state.is_track_locked(block.row) {
                    return None;
                }
                return Some(if zone == LayerZone::Move { CursorIcon::Grab } else { CursorIcon::ResizeHorizontal });
            }
            let (x, y) = local(pointer);
            let track = state.view.track_at_y(y, &kinds, height)?;
            if transition_hit_test(state.project(), &state.view, track, x).is_some() {
                return Some(CursorIcon::PointingHand);
            }
            let hit = hit_test(state.project(), &state.view, track, x)?;
            if state.is_track_locked(hit.key.track) {
                return None;
            }
            Some(match hit.zone {
                ClipZone::Body => CursorIcon::Grab,
                ClipZone::StartEdge | ClipZone::EndEdge => CursorIcon::ResizeHorizontal,
            })
        })
    };
    if let Some(cursor) = cursor {
        ui.ctx().set_cursor_icon(cursor);
    }
}

fn row_rect(state: &EditorState, tracks_rect: Rect, track: usize, kinds: &[Row]) -> Rect {
    let top = tracks_rect.top() + state.view.track_top(track, kinds) as f32;
    let height = kinds.get(track).map_or(0.0, |row| row.height(&state.view));
    Rect::from_min_size(Pos2::new(tracks_rect.left(), top), Vec2::new(tracks_rect.width(), height as f32))
}

/// The row of every track, bottom first, which sets the row heights: the kind of the track, and
/// whether a collapsed group folds it away.
fn track_kinds(state: &EditorState) -> Vec<Row> {
    state.timeline_rows()
}

fn draw_rows(ui: &egui::Ui, state: &EditorState, tracks_rect: Rect) {
    let painter = ui.painter_at(tracks_rect);
    let project = state.project();
    let kinds = track_kinds(state);
    for (t, track) in project.tracks.iter().enumerate() {
        if kinds.get(t).is_some_and(|row| row.folded) {
            continue;
        }
        let row = row_rect(state, tracks_rect, t, &kinds);
        painter.rect_filled(row, CornerRadius::ZERO, if t % 2 == 0 { theme::row_even() } else { theme::row_odd() });
        for (c, clip) in track.clips.iter().enumerate() {
            let key = ClipKey { track: t, clip: c };
            let rect = span_rect(state, tracks_rect, row, clip.start, clip.start.saturating_add(clip.duration));
            if rect.intersects(tracks_rect) {
                let dragged = state.drag.is_some_and(|drag| drag.key == key);
                draw_clip(&painter, &ClipPaint { clip, kind: track.kind, language: state.language(), rect, clip_area: tracks_rect, selected: state.is_selected(key), dragged, hidden: track.hidden, visuals: Some(&state.visuals), pixels_per_second: state.view.pixels_per_second(), beats: state.project().clip_beats(clip), motion: state.motion_track_for(key) });
            }
        }
        draw_transitions(&painter, state, tracks_rect, row, t, track);
    }
    draw_audio_divider(&painter, state, tracks_rect, &kinds);
    draw_layer_blocks(&painter, state, tracks_rect, &kinds);
    draw_drag_preview(ui, state, tracks_rect);
    draw_layer_drag_preview(ui, state, tracks_rect, &kinds);
}

/// The block of a layer: its span on the row of its track.
fn block_rect(state: &EditorState, tracks_rect: Rect, kinds: &[Row], block: &LayerBlock) -> Rect {
    let row = row_rect(state, tracks_rect, block.row, kinds);
    let left = tracks_rect.left() + state.view.time_to_x(block.start) as f32;
    let right = (tracks_rect.left() + state.view.time_to_x(block.end) as f32).max(left + MIN_CLIP_WIDTH as f32);
    Rect::from_min_max(Pos2::new(left, row.top() + 1.0), Pos2::new(right, row.bottom() - 1.0))
}

/// The bar along the top of a block, which selects the layer.
fn layer_bar(block: Rect) -> Rect {
    block.with_max_y(block.top() + LAYER_BAR_HEIGHT)
}

/// The expand button of a group block, at the left of its bar.
fn expand_button(block: Rect) -> Rect {
    Rect::from_min_size(Pos2::new(block.left() + 2.0, block.top() + LAYER_BAR_HEIGHT + 1.0), Vec2::splat(LAYER_BUTTON))
}

/// The warning badge of a layer whose censor or adjustment acts on nothing, at the right of the block.
fn warning_badge(block: Rect) -> Rect {
    Rect::from_min_size(Pos2::new(block.right() - LAYER_BUTTON - 2.0, block.top() + LAYER_BAR_HEIGHT + 1.0), Vec2::splat(LAYER_BUTTON))
}

/// The layer under `pointer` when it is on a layer's bar, or anywhere on a group block (which holds
/// no clips on its row), with the zone of the block it is on.
fn layer_hit(state: &EditorState, blocks: &[LayerBlock], kinds: &[Row], tracks_rect: Rect, pointer: Pos2) -> Option<(LayerBlock, LayerZone)> {
    let y = f64::from(pointer.y - tracks_rect.top());
    let row = state.view.track_at_y(y, kinds, f64::from(tracks_rect.height()))?;
    let x = f64::from(pointer.x - tracks_rect.left());
    let block = block_at(blocks, row, state.view.x_to_time(x))?;
    let rect = block_rect(state, tracks_rect, kinds, block);
    if !block.is_group() && pointer.y > layer_bar(rect).bottom() + 1.0 {
        return None;
    }
    let zone = layer_zone(f64::from(pointer.x), f64::from(rect.left()), f64::from(rect.right()));
    Some((block.clone(), zone))
}

/// Every layer block over its row: a bar along the top (the accent colour when selected), an
/// outline around a layer of several clips (a one-clip layer has the outline of its clip), and a
/// group as a tinted block with its name, its expand button, and when collapsed a strip of what
/// it holds.
fn draw_layer_blocks(painter: &egui::Painter, state: &EditorState, tracks_rect: Rect, kinds: &[Row]) {
    let blocks = state.layer_blocks();
    let language = state.language();
    let dragged = state.layer_drag.map(|drag| drag.id);
    for block in &blocks {
        if kinds.get(block.row).is_none_or(|row| row.folded) {
            continue;
        }
        let rect = block_rect(state, tracks_rect, kinds, block);
        if !rect.intersects(tracks_rect) {
            continue;
        }
        let selected = state.is_layer_selected(block.id);
        let fade = if dragged == Some(block.id) { DRAGGED_OPACITY } else { 1.0 };
        let bar_color = if selected { theme::selected() } else { theme::text_dim() };
        if block.is_group() {
            painter.rect_filled(rect, CornerRadius::same(CLIP_RADIUS), theme::accent_soft().gamma_multiply(0.45 * fade));
            painter.rect_stroke(rect, CornerRadius::same(CLIP_RADIUS), Stroke::new(if selected { 2.0 } else { 1.0 }, bar_color.gamma_multiply(fade)), StrokeKind::Inside);
            let button = expand_button(rect);
            let arrow = if block.collapsed { "\u{25B8}" } else { "\u{25BE}" };
            painter.text(button.center(), Align2::CENTER_CENTER, arrow, FontId::proportional(12.0), theme::text());
            let name = block.name.clone().unwrap_or_else(|| language.t(Message::GroupLayer));
            painter.with_clip_rect(rect.intersect(tracks_rect)).text(Pos2::new(button.right() + 3.0, button.center().y), Align2::LEFT_CENTER, name, FontId::proportional(11.0), theme::text());
            if block.collapsed {
                // The summary strip: the spans of every layer inside, along the bottom of the block.
                let strip = rect.with_min_y((rect.bottom() - 6.0).max(button.bottom() + 1.0)).shrink2(Vec2::new(2.0, 1.0));
                for inner in blocks.iter().filter(|inner| inner.depth > block.depth && inner.start >= block.start && inner.end <= block.end && is_inside(&blocks, inner, block.id)) {
                    let left = tracks_rect.left() + state.view.time_to_x(inner.start) as f32;
                    let right = (tracks_rect.left() + state.view.time_to_x(inner.end) as f32).max(left + 2.0);
                    painter.rect_filled(Rect::from_min_max(Pos2::new(left, strip.top()), Pos2::new(right, strip.bottom())), CornerRadius::ZERO, theme::text_dim().gamma_multiply(0.6));
                }
            }
        } else if block.clips > 1 || selected {
            painter.rect_stroke(rect, CornerRadius::same(CLIP_RADIUS), Stroke::new(if selected { 2.0 } else { 1.0 }, bar_color.gamma_multiply(fade)), StrokeKind::Inside);
        }
        painter.rect_filled(layer_bar(rect), CornerRadius { nw: CLIP_RADIUS, ne: CLIP_RADIUS, sw: 0, se: 0 }, bar_color.gamma_multiply(fade));
        if block.no_effect {
            let badge = warning_badge(rect);
            painter.circle_filled(badge.center(), LAYER_BUTTON / 2.0, theme::refused());
            painter.text(badge.center(), Align2::CENTER_CENTER, "!", FontId::proportional(11.0), theme::on_accent());
        }
    }
}

/// Whether `inner` sits, at any depth, in group `group`.
fn is_inside(blocks: &[LayerBlock], inner: &LayerBlock, group: engine::layer::LayerId) -> bool {
    let mut parent = inner.parent;
    while let Some(id) = parent {
        if id == group {
            return true;
        }
        parent = blocks.iter().find(|block| block.id == id).and_then(|block| block.parent);
    }
    false
}

/// A line between the picture rows and the sound rows, where they meet.
fn draw_audio_divider(painter: &egui::Painter, state: &EditorState, tracks_rect: Rect, kinds: &[Row]) {
    for t in 1..kinds.len() {
        let (below, above) = (kinds[t - 1].kind == TrackKind::Audio, kinds[t].kind == TrackKind::Audio);
        if below != above {
            // Track `t` sits above track `t - 1`: the line is at the bottom of row `t`.
            let y = tracks_rect.top() + (state.view.track_top(t, kinds) + kinds[t].height(&state.view)) as f32;
            if tracks_rect.y_range().contains(y) {
                painter.hline(tracks_rect.x_range(), y, Stroke::new(2.0, theme::border()));
            }
        }
    }
}

/// The outline of where the dragged layer block would land, and of a trim's new edge.
fn draw_layer_drag_preview(ui: &egui::Ui, state: &EditorState, tracks_rect: Rect, kinds: &[Row]) {
    let Some(drag) = state.layer_drag else { return };
    let Some(pointer) = ui.ctx().pointer_latest_pos() else { return };
    let x = f64::from(pointer.x - tracks_rect.left());
    let y = f64::from(pointer.y - tracks_rect.top());
    let free = ui.input(|input| input.modifiers.shift);
    let row = state.view.track_at_y(y, kinds, f64::from(tracks_rect.height()));
    let Some(command) = state.layer_drag_command(state.view.x_to_time(x).max(Time::ZERO), row, free) else { return };
    let layers = state.layers();
    let (row, start, end) = match command {
        LayerCommand::Move { parent, track, start, .. } => {
            let start = crate::timeline::layers::parent_start(layers, parent).saturating_add(start);
            (row_of(state.project(), parent, track), start, start.saturating_add(drag.end.saturating_sub(drag.start)))
        }
        LayerCommand::Trim { id, edge, at } => {
            let place = engine::layer_edit::layer_place(layers, id);
            let at = crate::timeline::layers::parent_start(layers, place.and_then(|place| place.parent)).saturating_add(at);
            let row = state.layer_blocks().into_iter().find(|block| block.id == id).map(|block| block.row);
            match edge {
                engine::layer_edit::Edge::Start => (row, at, drag.end),
                engine::layer_edit::Edge::End => (row, drag.start, at),
            }
        }
    };
    let Some(row) = row else { return };
    let block = LayerBlock { id: drag.id, kind: engine::layer::LayerKind::Video, row, start, end, parent: None, depth: 0, collapsed: false, clips: 0, no_effect: false, name: None };
    let rect = block_rect(state, tracks_rect, kinds, &block);
    ui.painter_at(tracks_rect).rect_stroke(rect, CornerRadius::same(CLIP_RADIUS), Stroke::new(2.0, theme::drop_outline()), StrokeKind::Inside);
}

/// The buttons on the blocks: the expand button of a group and the Group button of a layer whose
/// censor or adjustment acts on nothing. Made after the track area, so they take the pointer.
fn layer_buttons(ui: &egui::Ui, state: &mut EditorState, tracks_rect: Rect) {
    let kinds = track_kinds(state);
    let language = state.language();
    let mut toggle = None;
    let mut group = None;
    for block in state.layer_blocks() {
        if kinds.get(block.row).is_none_or(|row| row.folded) {
            continue;
        }
        let rect = block_rect(state, tracks_rect, &kinds, &block);
        if !rect.intersects(tracks_rect) {
            continue;
        }
        if block.is_group() {
            let button = expand_button(rect).intersect(tracks_rect);
            let tip = if block.collapsed { Message::ExpandGroup } else { Message::CollapseGroup };
            if button.is_positive() && ui.interact(button, ui.scope_id().with(("layer-expand", block.id)), Sense::click()).on_hover_text(language.t(tip)).clicked() {
                toggle = Some((block.id, !block.collapsed));
            }
        }
        if block.no_effect {
            let badge = warning_badge(rect).intersect(tracks_rect);
            if badge.is_positive() {
                let tip = format!("{}\n{}", language.t(Message::LayerNoEffect), language.t(Message::GroupShortcut));
                if ui.interact(badge, ui.scope_id().with(("layer-warning", block.id)), Sense::click()).on_hover_text(tip).clicked() {
                    group = Some(block.id);
                }
            }
        }
    }
    if let Some((id, collapsed)) = toggle {
        state.set_group_collapsed(id, collapsed);
    }
    if let Some(id) = group {
        state.group_layers(&[id]);
    }
}

/// The menu of a right-clicked layer block: group, ungroup, split at the playhead, delete.
fn layer_menu(state: &mut EditorState, response: &egui::Response) {
    let language = state.language();
    let Some(id) = state.ui.layer_menu else { return };
    let is_group = engine::layer_edit::find_layer(state.layers(), id).is_some_and(|layer| layer.is_group());
    let mut action = None;
    response.context_menu(|ui| {
        for (message, which) in [(Message::GroupShortcut, 0), (Message::UngroupShortcut, 1), (Message::SplitShortcut, 2), (Message::DeleteShortcut, 3)] {
            if which == 1 && !is_group {
                continue;
            }
            if ui.button(language.t(message)).clicked() {
                action = Some(which);
                ui.close();
            }
        }
    });
    if response.context_menu_opened() && action.is_none() {
        return;
    }
    state.ui.layer_menu = None;
    match action {
        Some(0) => state.group_selected(),
        Some(1) => state.ungroup_selected(),
        Some(2) => state.split_selected(),
        Some(3) => state.delete_selected(),
        _ => {}
    }
}

/// One clip to draw. Lock or hide marks belong in [`draw_clip`].
pub struct ClipPaint<'a> {
    pub clip: &'a Clip,
    pub kind: TrackKind,
    /// The language of the name of an adjustment clip, which names no file.
    pub language: Language,
    pub rect: Rect,
    /// The part of the screen clips may draw in.
    pub clip_area: Rect,
    pub selected: bool,
    pub dragged: bool,
    /// The track is left out of the picture and the sound.
    pub hidden: bool,
    /// The thumbnails and levels to draw, when there are any to draw from.
    pub visuals: Option<&'a RefCell<ClipVisuals>>,
    pub pixels_per_second: f64,
    /// The beats of the clip's source, when some were found.
    pub beats: Option<&'a engine::ClipBeats>,
    /// The motion track of the clip's source that is chosen, for its confidence strip.
    pub motion: Option<&'a engine::MotionTrack>,
}

impl ClipPaint<'_> {
    /// How strongly the clip shows: a held clip and a hidden track are drawn fainter.
    fn opacity(&self) -> f32 {
        if self.hidden {
            HIDDEN_OPACITY
        } else if self.dragged {
            DRAGGED_OPACITY
        } else {
            1.0
        }
    }
}

/// Paints a clip's body, name strip, pictures, level bars and selection.
pub fn draw_clip(painter: &egui::Painter, paint: &ClipPaint<'_>) {
    let (body, header) = match paint.kind {
        TrackKind::Text => (theme::text_clip(), theme::text_clip_header()),
        _ if paint.clip.is_text() => (theme::text_clip(), theme::text_clip_header()),
        _ if paint.clip.is_adjustment() => (theme::adjustment_clip(), theme::adjustment_clip_header()),
        TrackKind::Video | TrackKind::Sticker => (theme::video_clip(), theme::video_clip_header()),
        TrackKind::Audio => (theme::audio_clip(), theme::audio_clip_header()),
    };
    let dim = |color: Color32| color.gamma_multiply(paint.opacity());
    let radius = CornerRadius::same(CLIP_RADIUS);
    painter.rect_filled(paint.rect, radius, dim(body));
    let strip = paint.rect.with_max_y(paint.rect.top() + CLIP_HEADER_HEIGHT);
    painter.rect_filled(strip, CornerRadius { nw: CLIP_RADIUS, ne: CLIP_RADIUS, sw: 0, se: 0 }, dim(header));
    let text = painter.with_clip_rect(paint.rect.intersect(paint.clip_area));
    let mut name_at = strip.left_center() + Vec2::new(6.0, 0.0);
    if paint.clip.is_text() {
        icons::paint(&text, Rect::from_min_size(name_at - Vec2::new(0.0, TEXT_ICON_SIDE / 2.0), Vec2::splat(TEXT_ICON_SIDE)), Icon::Text, theme::on_clip());
        name_at.x += TEXT_ICON_SIDE + 4.0;
    }
    let name = if paint.clip.is_adjustment() {
        paint.language.t(Message::AdjustmentLayer).into()
    } else {
        clip_name(paint.clip)
    };
    text.text(name_at, Align2::LEFT_CENTER, name, FontId::proportional(11.0), theme::on_clip());
    if paint.clip.has_speed() {
        let at = strip.right_center() - Vec2::new(6.0, 0.0);
        let font = FontId::proportional(11.0);
        let galley = text.layout_no_wrap(format_speed(paint.clip.speed), font, theme::on_clip_accent());
        let badge = Align2::RIGHT_CENTER.anchor_size(at, galley.size());
        text.rect_filled(badge.expand2(Vec2::new(3.0, 1.0)), CornerRadius::same(3), dim(header));
        text.galley(badge.min, galley, theme::on_clip_accent());
    }
    // A text or censor clip names no file, so there is no picture or sound to probe.
    if let Some(visuals) = paint.visuals.filter(|_| paint.clip.names_file()) {
        draw_clip_media(painter, paint, &mut visuals.borrow_mut(), paint.rect.with_min_y(strip.bottom()));
    }
    if paint.kind.shows_picture() {
        draw_holds(&text, paint, paint.rect.with_min_y(strip.bottom()));
        draw_keyframe_marks(&text, paint);
    }
    draw_beat_ticks(&text, paint, strip.bottom());
    draw_track_strip(&text, paint);
    if paint.selected {
        painter.rect_stroke(paint.rect, radius, Stroke::new(2.0, theme::selected()), StrokeKind::Inside);
    }
}

/// The parts of `body` that show a hold (a still of the first or last source frame, see
/// [`Clip::hold_start`]): the start one and the end one, each only when the clip has it.
fn hold_rects(clip: &Clip, body: Rect) -> [Option<Rect>; 2] {
    let duration = clip.duration.ticks().max(1) as f32;
    let width = |hold: Time| body.width() * (hold.ticks() as f32 / duration).min(1.0);
    let start = Some(clip.hold_start()).filter(|hold| *hold > Time::ZERO).map(|hold| body.with_max_x(body.left() + width(hold)));
    let end = Some(clip.hold_end()).filter(|hold| *hold > Time::ZERO).map(|hold| body.with_min_x(body.right() - width(hold)));
    [start, end]
}

/// Shades the holds of a clip and hatches them, so the still parts read apart from the video.
fn draw_holds(painter: &egui::Painter, paint: &ClipPaint<'_>, body: Rect) {
    let opacity = paint.opacity();
    let line = Stroke::new(1.0, theme::on_clip().gamma_multiply(0.35 * opacity));
    for rect in hold_rects(paint.clip, body).into_iter().flatten() {
        painter.rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha((110.0 * opacity) as u8));
        let hatch = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        let mut x = rect.left() - rect.height();
        while x < rect.right() {
            hatch.line_segment([Pos2::new(x, rect.bottom()), Pos2::new(x + rect.height(), rect.top())], line);
            x += HOLD_HATCH_PITCH;
        }
        let edge = if rect.left() <= body.left() { rect.right() } else { rect.left() };
        painter.vline(edge, rect.y_range(), Stroke::new(1.0, theme::on_clip().gamma_multiply(0.6 * opacity)));
    }
}

/// A tick hanging from the name strip at each beat the clip plays, a longer one at a downbeat.
/// Beats too close together on screen are thinned to the downbeats, then left out.
fn draw_beat_ticks(painter: &egui::Painter, paint: &ClipPaint<'_>, top: f32) {
    let Some(beats) = paint.beats else { return };
    // On screen a beat lasts 60 / tempo seconds of the source, sped up by the clip.
    let seconds_per_beat = if beats.tempo > 0.0 { 60.0 / beats.tempo / paint.clip.speed.max(f64::MIN_POSITIVE) } else { 0.0 };
    let spacing = (seconds_per_beat * paint.pixels_per_second) as f32;
    let downbeats_only = spacing > 0.0 && spacing < MIN_BEAT_SPACING;
    if downbeats_only && spacing * (engine::beats::BEATS_PER_BAR as f32) < MIN_BEAT_SPACING {
        return;
    }
    let duration = paint.clip.duration.ticks().max(1) as f32;
    let visible = painter.clip_rect().x_range();
    let color = theme::on_clip().gamma_multiply(0.75 * paint.opacity());
    let strong = theme::on_clip_accent().gamma_multiply(paint.opacity());
    // Only the beats inside the visible part of the clip, found by binary search.
    let time_at = |x: f32| {
        let part = f64::from((x - paint.rect.left()) / paint.rect.width().max(f32::MIN_POSITIVE));
        paint.clip.start.saturating_add(Time::from_ticks((part * f64::from(duration)).floor() as i64))
    };
    let (from, to) = (time_at(visible.min).saturating_sub(Time::from_ticks(1)), time_at(visible.max).saturating_add(Time::from_ticks(1)));
    for (at, beat) in paint.clip.beat_times_between(&beats.beats, from, to) {
        if downbeats_only && !beat.downbeat {
            continue;
        }
        let x = paint.rect.left() + paint.rect.width() * ((at.ticks() - paint.clip.start.ticks()) as f32 / duration);
        if !visible.contains(x) {
            continue;
        }
        let (height, stroke) = if beat.downbeat { (DOWNBEAT_TICK, Stroke::new(1.5, strong)) } else { (BEAT_TICK, Stroke::new(1.0, color)) };
        painter.line_segment([Pos2::new(x, top), Pos2::new(x, (top + height).min(paint.rect.bottom()))], stroke);
    }
}

/// The confidence of the chosen motion track along the bottom of the clip, red where the object
/// was lost, with a dot at each box placed by hand.
fn draw_track_strip(painter: &egui::Painter, paint: &ClipPaint<'_>) {
    let Some(motion) = paint.motion.filter(|motion| !motion.samples.is_empty()) else { return };
    let clip = paint.clip;
    let top = paint.rect.bottom() - TRACK_STRIP_HEIGHT;
    let duration = clip.duration.ticks().max(1) as f64;
    let visible = painter.clip_rect().x_range();
    let reach = (TRACK_STRIP_REACH * engine::TICKS_PER_SECOND as f64) as i64;
    let mut x = visible.min.max(paint.rect.left()).floor();
    while x < visible.max.min(paint.rect.right()) {
        let part = f64::from((x - paint.rect.left()) / paint.rect.width().max(f32::MIN_POSITIVE));
        let source = clip.source_time_at(Time::from_ticks((part * duration) as i64));
        let near = crate::track_edit::sample_near(motion, source, Time::from_ticks(reach));
        if let Some(sample) = near {
            let color = if sample.confidence < crate::track_edit::LOW_CONFIDENCE { Color32::from_rgb(230, 60, 60) } else { Color32::from_rgb(70, 200, 120) };
            painter.rect_filled(Rect::from_min_max(Pos2::new(x, top), Pos2::new(x + 1.0, paint.rect.bottom())), CornerRadius::ZERO, color.gamma_multiply(paint.opacity()));
        }
        x += 1.0;
    }
    for sample in motion.samples.iter().filter(|s| s.manual && clip.plays_source(s.source_time)) {
        let at = clip.timeline_time_of(sample.source_time).ticks() - clip.start.ticks();
        let x = paint.rect.left() + paint.rect.width() * (at as f64 / duration) as f32;
        if visible.contains(x) {
            painter.circle_filled(Pos2::new(x, top - 1.0), 2.5, Color32::from_rgb(255, 210, 0).gamma_multiply(paint.opacity()));
        }
    }
}

/// A small diamond on the clip at each moment that has a keyframe.
fn draw_keyframe_marks(painter: &egui::Painter, paint: &ClipPaint<'_>) {
    let times = paint.clip.keyframe_times();
    if times.is_empty() {
        return;
    }
    let y = paint.rect.bottom() - KEYFRAME_MARK_MARGIN;
    let duration = paint.clip.duration.ticks().max(1) as f32;
    for time in times {
        let x = paint.rect.left() + paint.rect.width() * (time.ticks() as f32 / duration);
        let center = Pos2::new(x, y);
        let radius = KEYFRAME_MARK_RADIUS;
        let points = vec![center + Vec2::new(0.0, -radius), center + Vec2::new(radius, 0.0), center + Vec2::new(0.0, radius), center + Vec2::new(-radius, 0.0)];
        painter.add(Shape::convex_polygon(points, theme::on_clip_accent().gamma_multiply(paint.opacity()), Stroke::NONE));
    }
}

/// The pictures and level bars under the name strip. Only what is on screen is asked for.
fn draw_clip_media(painter: &egui::Painter, paint: &ClipPaint<'_>, visuals: &mut ClipVisuals, body: Rect) {
    let clipped = painter.with_clip_rect(paint.rect.intersect(paint.clip_area));
    let slot = visuals.slot(&paint.clip.source);
    let view = visuals.view(slot);
    let (has_picture, has_sound, aspect, length) = match view {
        SourceView::Known(facts) => (facts.has_video, facts.has_audio, facts.aspect, facts.length),
        SourceView::Failed => (false, false, DEFAULT_ASPECT, None),
        SourceView::Pending => (paint.kind.shows_picture(), false, DEFAULT_ASPECT, None),
    };
    // An audio track has only sound, whatever else the file holds.
    let film = has_picture && paint.kind.shows_picture();
    // A source nothing can be drawn from keeps the placeholder over the whole body.
    let placeholder = view == SourceView::Failed && paint.kind.shows_picture();
    let (film_height, bars_height) = split_body(body.height(), film || placeholder, has_sound);
    if film_height > 0.0 {
        let strip = body.with_max_y(body.top() + film_height);
        draw_film_strip(&clipped, paint, visuals, slot, strip, aspect, length, film);
    }
    if bars_height > 0.0 {
        draw_level_bars(&clipped, paint, visuals, slot, body.with_min_y(body.bottom() - bars_height));
    } else if film_height == 0.0 {
        clipped.rect_filled(body, CornerRadius::ZERO, Color32::from_black_alpha(70));
    }
}

/// Contiguous pictures along the clip, anchored to its left edge so scrolling does not shift them.
#[allow(clippy::too_many_arguments)]
fn draw_film_strip(painter: &egui::Painter, paint: &ClipPaint<'_>, visuals: &mut ClipVisuals, slot: usize, strip: Rect, aspect: f32, length: Option<Time>, show_pictures: bool) {
    let tile_width = (strip.height() * aspect).max(8.0);
    let visible = paint.clip_area.x_range();
    let tint = Color32::WHITE.gamma_multiply(paint.opacity());
    let cells = visible_cells(f64::from(strip.left()), f64::from(tile_width), f64::from(strip.width()), f64::from(visible.min)..f64::from(visible.max));
    let step = bucket_step(tile_ticks(paint.clip, f64::from(tile_width), paint.pixels_per_second));
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    for index in cells {
        let left = strip.left() + index as f32 * tile_width;
        let tile = Rect::from_min_size(Pos2::new(left, strip.top()), Vec2::new(tile_width, strip.height()));
        let source = tile_source_ticks(paint.clip, f64::from(tile_width), paint.pixels_per_second, index);
        let texture = if show_pictures { visuals.tile(slot, bucket_time(source, step, length), step) } else { None };
        match texture {
            Some(texture) => painter.image(texture, tile, uv, tint),
            None => painter.rect_filled(tile, CornerRadius::ZERO, Color32::from_black_alpha(if index % 2 == 0 { 70 } else { 55 })),
        };
    }
}

/// One bar per few pixels, its height the loudest peak of that part of the source in dBFS.
fn draw_level_bars(painter: &egui::Painter, paint: &ClipPaint<'_>, visuals: &mut ClipVisuals, slot: usize, strip: Rect) {
    let pitch = BAR_WIDTH + BAR_GAP;
    let visible = paint.clip_area.x_range();
    let cells = visible_cells(f64::from(strip.left()), pitch, f64::from(strip.width()), f64::from(visible.min)..f64::from(visible.max));
    let Some(peaks) = visuals.peaks(slot) else {
        painter.rect_filled(strip, CornerRadius::ZERO, Color32::from_black_alpha(90));
        return;
    };
    let color = if paint.clip.muted { theme::bars_muted() } else { theme::bars() };
    let color = color.gamma_multiply(paint.opacity());
    let mut mesh = Mesh::default();
    for index in cells {
        let span = bar_span(paint.clip, paint.pixels_per_second, index);
        let peak = peaks.max_between(peak_bucket(span.start), peak_bucket(span.end - 1) + 1);
        let height = bar_fraction(peak, paint.clip.gain_db) * strip.height();
        if height <= 0.0 {
            continue;
        }
        let left = strip.left() + index as f32 * pitch as f32;
        let bar = Rect::from_min_max(Pos2::new(left, strip.bottom() - height), Pos2::new(left + BAR_WIDTH as f32, strip.bottom()));
        mesh.add_colored_rect(bar, color);
    }
    painter.add(Shape::mesh(mesh));
}

fn draw_transitions(painter: &egui::Painter, state: &EditorState, tracks_rect: Rect, row: Rect, index: usize, track: &engine::Track) {
    let selected = state.selected_transition();
    for transition in &track.transitions {
        let Some((start, end)) = transition_span(state.project(), index, transition.after_clip) else { continue };
        let rect = span_rect(state, tracks_rect, row, start, end);
        if rect.intersects(tracks_rect) {
            let opacity = if track.hidden { HIDDEN_OPACITY } else { 1.0 };
            painter.rect_filled(rect, CornerRadius::same(CLIP_RADIUS), theme::transition().gamma_multiply(opacity));
            painter.rect_stroke(rect, CornerRadius::same(CLIP_RADIUS), Stroke::new(1.0, theme::accent_text().gamma_multiply(opacity)), StrokeKind::Inside);
            if selected == Some(TransitionKey { track: index, after_clip: transition.after_clip }) {
                painter.rect_stroke(rect, CornerRadius::same(CLIP_RADIUS), Stroke::new(2.0, theme::selected()), StrokeKind::Inside);
            }
        }
    }
}

fn span_rect(state: &EditorState, tracks_rect: Rect, row: Rect, start: Time, end: Time) -> Rect {
    let left = tracks_rect.left() + state.view.time_to_x(start) as f32;
    let right = (tracks_rect.left() + state.view.time_to_x(end) as f32).max(left + MIN_CLIP_WIDTH as f32);
    // The top leaves room for the bar of the layer around the clip.
    Rect::from_min_max(Pos2::new(left, row.top() + LAYER_BAR_HEIGHT + 2.0), Pos2::new(right, row.bottom() - 3.0))
}

fn draw_drag_preview(ui: &egui::Ui, state: &EditorState, tracks_rect: Rect) {
    let Some(drag) = state.drag else { return };
    let Some(pointer) = ui.ctx().pointer_latest_pos() else { return };
    if matches!(drag.kind, DragKind::Move) && outside_the_rows(state, tracks_rect, pointer) {
        return;
    }
    let kinds = track_kinds(state);
    let height = f64::from(tracks_rect.height());
    let x = f64::from(pointer.x - tracks_rect.left());
    let y = f64::from(pointer.y - tracks_rect.top());
    let free = ui.input(|input| input.modifiers.shift);
    let snapped = state.snapped_drag(&drag, state.view.x_to_time(x), state.view.track_at_y(y, &kinds, height), free);
    let Some(span) = snapped.command.landing(state.project()) else { return };
    let row = row_rect(state, tracks_rect, span.track, &kinds);
    let rect = span_rect(state, tracks_rect, row, span.start, span.end);
    let painter = ui.painter_at(tracks_rect);
    painter.rect_stroke(rect, CornerRadius::same(CLIP_RADIUS), Stroke::new(2.0, theme::drop_outline()), StrokeKind::Inside);
    if let Some(guide) = snapped.guide {
        let guide_x = tracks_rect.left() + state.view.time_to_x(guide) as f32;
        if guide_x >= tracks_rect.left() && guide_x <= tracks_rect.right() {
            painter.vline(guide_x, tracks_rect.y_range(), Stroke::new(1.5, theme::accent()));
        }
    }
}

fn draw_ruler(painter: &egui::Painter, state: &EditorState, ruler_rect: Rect) {
    let ruler = painter.with_clip_rect(ruler_rect);
    ruler.rect_filled(ruler_rect, CornerRadius::ZERO, theme::ruler());
    let step = major_step(&state.view);
    for tick in ruler_ticks(&state.view, f64::from(ruler_rect.width())) {
        let x = ruler_rect.left() + tick.x as f32;
        let height = if tick.major { 10.0 } else { 5.0 };
        ruler.line_segment([Pos2::new(x, ruler_rect.bottom() - height), Pos2::new(x, ruler_rect.bottom())], Stroke::new(1.0, theme::tick()));
        if tick.major {
            ruler.text(Pos2::new(x + 3.0, ruler_rect.top() + 3.0), Align2::LEFT_TOP, format_time(tick.time, step), FontId::monospace(11.0), theme::text_dim());
        }
    }
    ruler.hline(ruler_rect.x_range(), ruler_rect.bottom(), Stroke::new(1.0, theme::border()));
    for marker in &state.project().markers {
        let x = ruler_rect.left() + state.view.time_to_x(marker.at) as f32;
        if x < ruler_rect.left() - MARKER_FLAG_WIDTH || x > ruler_rect.right() {
            continue;
        }
        let color = marker_color(marker);
        let top = ruler_rect.top() + 2.0;
        ruler.line_segment([Pos2::new(x, top), Pos2::new(x, ruler_rect.bottom())], Stroke::new(1.5, color));
        let flag = vec![Pos2::new(x, top), Pos2::new(x + MARKER_FLAG_WIDTH, top + MARKER_FLAG_HEIGHT / 2.0), Pos2::new(x, top + MARKER_FLAG_HEIGHT)];
        ruler.add(Shape::convex_polygon(flag, color, Stroke::NONE));
        if !marker.label.is_empty() {
            ruler.text(Pos2::new(x + MARKER_FLAG_WIDTH + 2.0, top + MARKER_FLAG_HEIGHT / 2.0), Align2::LEFT_CENTER, &marker.label, FontId::proportional(11.0), color);
        }
    }
}

fn marker_color(marker: &engine::Marker) -> Color32 {
    marker.color.map_or_else(theme::marker, |[r, g, b, a]| Color32::from_rgba_unmultiplied(r, g, b, a))
}

/// A faint line down the tracks under each marker, so clips can be lined up with it by eye.
fn draw_marker_lines(painter: &egui::Painter, state: &EditorState, ruler_rect: Rect, tracks_rect: Rect) {
    for marker in &state.project().markers {
        let x = ruler_rect.left() + state.view.time_to_x(marker.at) as f32;
        if x >= tracks_rect.left() && x <= tracks_rect.right() {
            painter.vline(x, tracks_rect.y_range(), Stroke::new(1.0, marker_color(marker).gamma_multiply(0.45)));
        }
    }
}

fn draw_playhead(painter: &egui::Painter, state: &EditorState, ruler_rect: Rect, tracks_rect: Rect) {
    let x = ruler_rect.left() + state.view.time_to_x(state.playhead()) as f32;
    if x < ruler_rect.left() || x > ruler_rect.right() {
        return;
    }
    let top = ruler_rect.top() + 1.0;
    painter.line_segment([Pos2::new(x, top), Pos2::new(x, tracks_rect.bottom())], Stroke::new(1.5, theme::playhead()));
    let marker = vec![Pos2::new(x - PLAYHEAD_MARKER, top), Pos2::new(x + PLAYHEAD_MARKER, top), Pos2::new(x + PLAYHEAD_MARKER, top + 7.0), Pos2::new(x, top + 13.0), Pos2::new(x - PLAYHEAD_MARKER, top + 7.0)];
    painter.add(Shape::convex_polygon(marker, theme::playhead(), Stroke::NONE));
}

/// The short label and tooltip of track `t`, numbered within its kind from the first of the kind.
fn track_label(language: Language, kinds: &[TrackKind], t: usize) -> (String, String) {
    let number = kinds[..=t].iter().filter(|kind| **kind == kinds[t]).count();
    match kinds[t] {
        TrackKind::Video => (format!("V{number}"), language.t(Message::VideoTrackNumber(number))),
        TrackKind::Audio => (format!("A{number}"), language.t(Message::AudioTrackNumber(number))),
        TrackKind::Sticker => (format!("S{number}"), language.t(Message::StickerTrackNumber(number))),
        TrackKind::Text => (format!("T{number}"), language.t(Message::TextTrackNumber(number))),
    }
}

/// The square of the header button `from_right` places from the right edge of `row`.
fn header_button_rect(row: Rect, from_right: usize) -> Rect {
    let right = row.right() - 4.0 - from_right as f32 * (HEADER_BUTTON + 1.0);
    Rect::from_center_size(Pos2::new(right - HEADER_BUTTON / 2.0, row.center().y), Vec2::splat(HEADER_BUTTON))
}

fn headers(ui: &mut egui::Ui, state: &mut EditorState, header_rect: Rect, requests: &mut Vec<UiRequest>) {
    let kinds = track_kinds(state);
    let language = state.language();
    let mut toggle_lock = None;
    let mut toggle_hide = None;
    let mut delete = None;
    ui.scope_builder(UiBuilder::new().max_rect(header_rect), |ui| {
        ui.set_clip_rect(header_rect);
        let plain: Vec<TrackKind> = kinds.iter().map(|row| row.kind).collect();
        for (t, shape) in kinds.iter().enumerate() {
            let kind = shape.kind;
            if shape.folded {
                continue;
            }
            let top = header_rect.top() + state.view.track_top(t, &kinds) as f32;
            let row = Rect::from_min_size(Pos2::new(header_rect.left(), top), Vec2::new(header_rect.width(), shape.height(&state.view) as f32));
            if !row.intersects(header_rect) {
                continue;
            }
            let (locked, hidden) = state.project().tracks.get(t).map_or((false, false), |track| (track.locked, track.hidden));
            // Made before the buttons, so they stay on top and a right click anywhere else opens the menu.
            ui.interact(row, ui.scope_id().with(("track-row", t)), Sense::click()).context_menu(|ui| {
                let button = ui.add_enabled(!locked, egui::Button::new(language.t(Message::DeleteTrack)));
                let button = if locked { button.on_disabled_hover_text(language.t(Message::TrackLockedNote)) } else { button };
                if button.clicked() {
                    delete = Some(t);
                    ui.close();
                }
            });
            let tint = if hidden { theme::tick() } else { theme::text_dim() };
            let icon = match kind {
                TrackKind::Video => Icon::Film,
                TrackKind::Audio => Icon::Music,
                TrackKind::Sticker => Icon::Sticker,
                TrackKind::Text => Icon::Text,
            };
            let (label, tip) = track_label(language, &plain, t);
            // The tracks of a group are indented by how deep the group is.
            let depth = match state.project().tracks.get(t).and_then(|track| track.origin.0) {
                Some(engine::TrackRef::Picture { parent, .. }) => crate::timeline::layers::depth_of(state.layers(), parent),
                _ => 0,
            };
            let indent = (depth as f32 * GROUP_INDENT).min(HEADER_WIDTH / 4.0);
            if depth > 0 {
                ui.painter().vline(row.left() + indent - 2.0, row.y_range().shrink(2.0), Stroke::new(2.0, theme::accent_soft()));
            }
            let icon_rect = Rect::from_center_size(Pos2::new(row.left() + 14.0 + indent, row.center().y), Vec2::splat(14.0));
            icons::paint(ui.painter(), icon_rect, icon, tint);
            let label_pos = Pos2::new(icon_rect.right() + 6.0, row.center().y);
            let label_rect = ui.painter().text(label_pos, Align2::LEFT_CENTER, label, FontId::proportional(12.0), tint);
            let id = ui.scope_id().with(("track-icon", t));
            ui.interact(icon_rect.union(label_rect), id, Sense::hover()).on_hover_text(tip);
            ui.scope_builder(UiBuilder::new().max_rect(header_button_rect(row, 2)).id_salt(("track-lock", t)), |ui| {
                let (icon, tip) = if locked { (Icon::Lock, Message::UnlockTrack) } else { (Icon::Unlock, Message::LockTrack) };
                if icons::button_of_size(ui, icon, &language.t(tip), locked, HEADER_BUTTON).clicked() {
                    toggle_lock = Some(t);
                }
            });
            ui.scope_builder(UiBuilder::new().max_rect(header_button_rect(row, 1)).id_salt(("track-hide", t)), |ui| {
                let (icon, tip) = if hidden { (Icon::EyeOff, Message::ShowTrack) } else { (Icon::Eye, Message::HideTrack) };
                if icons::button_of_size(ui, icon, &language.t(tip), hidden, HEADER_BUTTON).clicked() {
                    toggle_hide = Some(t);
                }
            });
            ui.scope_builder(UiBuilder::new().max_rect(header_button_rect(row, 0)).id_salt(("track-add", t)), |ui| {
                ui.add_enabled_ui(!locked, |ui| {
                    if icons::button_of_size(ui, Icon::Plus, &language.t(Message::AddClipFromFile), false, HEADER_BUTTON).clicked() {
                        requests.push(UiRequest::PickClipFile { track: t });
                    }
                });
            });
        }
    });
    if let Some(track) = toggle_lock {
        state.toggle_track_locked(track);
    }
    if let Some(track) = toggle_hide {
        state.toggle_track_hidden(track);
    }
    if let Some(track) = delete {
        state.remove_track(track);
    }
}

/// Where the track rows start in a timeline panel at `panel`, for tests that point at a clip.
#[cfg(test)]
pub(super) fn tracks_origin(panel: Rect) -> Pos2 {
    Pos2::new(panel.left() + 1.0 + HEADER_WIDTH, panel.top() + 1.0 + TOOLBAR_HEIGHT + RULER_HEIGHT)
}

/// The centre of the header button `from_right` places from the right of the row of track `t`.
#[cfg(test)]
pub(super) fn header_button_center(panel: Rect, state: &EditorState, t: usize, from_right: usize) -> Pos2 {
    let origin = tracks_origin(panel);
    let kinds = track_kinds(state);
    let top = origin.y + state.view.track_top(t, &kinds) as f32;
    let row = Rect::from_min_size(Pos2::new(panel.left() + 1.0, top), Vec2::new(HEADER_WIDTH, kinds[t].height(&state.view) as f32));
    header_button_rect(row, from_right).center()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_holds_cover_their_share_of_the_clip_body() {
        let fade = |ticks: i64| Some(engine::AnimationRef { preset: "fade".to_owned(), duration: Time::from_ticks(ticks) });
        let mut clip = crate::editor::new_clip("a.mp4", Time::ZERO, Time::from_ticks(400));
        let body = Rect::from_min_max(Pos2::new(100.0, 10.0), Pos2::new(500.0, 50.0));
        assert_eq!(hold_rects(&clip, body), [None, None], "no hold, nothing shaded");
        clip.animation.enter = fade(-100);
        clip.animation.exit = fade(50);
        assert_eq!(hold_rects(&clip, body), [Some(Rect::from_min_max(Pos2::new(100.0, 10.0), Pos2::new(200.0, 50.0))), None], "a plain out animation is no hold");
        clip.animation.exit = fade(-50);
        assert_eq!(hold_rects(&clip, body)[1], Some(Rect::from_min_max(Pos2::new(450.0, 10.0), Pos2::new(500.0, 50.0))));
    }

    #[test]
    fn the_track_label_stays_clear_of_the_header_buttons() {
        let row = Rect::from_min_size(Pos2::ZERO, Vec2::new(HEADER_WIDTH, crate::timeline::view::TRACK_HEIGHT as f32));
        let ctx = egui::Context::default();
        let mut right_of_label = 0.0;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let galley = ui.painter().layout_no_wrap("V12".to_owned(), FontId::proportional(12.0), Color32::WHITE);
            right_of_label = row.left() + 14.0 + 7.0 + 6.0 + galley.size().x;
        });
        output.textures_delta.clear();
        assert!(right_of_label <= header_button_rect(row, 2).left(), "{right_of_label}");
    }

    #[test]
    fn the_header_buttons_do_not_overlap_and_stay_in_the_row() {
        let row = Rect::from_min_size(Pos2::ZERO, Vec2::new(HEADER_WIDTH, crate::timeline::view::TEXT_TRACK_HEIGHT as f32));
        for place in 0..3 {
            assert!(row.contains_rect(header_button_rect(row, place)), "{place}");
            assert!(!header_button_rect(row, place).intersects(header_button_rect(row, place + 1)), "{place}");
        }
    }

    #[test]
    fn tracks_are_numbered_within_their_kind() {
        let kinds = [TrackKind::Video, TrackKind::Audio, TrackKind::Video];
        assert_eq!(track_label(Language::from_code("vi").unwrap(), &kinds, 0).0, "V1");
        assert_eq!(track_label(Language::from_code("vi").unwrap(), &kinds, 1).0, "A1");
        assert_eq!(track_label(Language::from_code("vi").unwrap(), &kinds, 2), ("V2".to_owned(), "Track video 2".to_owned()));
        let kinds = [TrackKind::Sticker, TrackKind::Text, TrackKind::Sticker];
        assert_eq!(track_label(Language::ENGLISH, &kinds, 1), ("T1".to_owned(), "Text track 1".to_owned()));
        assert_eq!(track_label(Language::ENGLISH, &kinds, 2), ("S2".to_owned(), "Sticker track 2".to_owned()));
    }
}
