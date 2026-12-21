//! The red frame on the player. With a layer selected it is the frame of the layer: drag the body
//! to move it, a corner to scale it, the middle of a side to stretch it, the round handle to turn it. With a clip selected it is the
//! frame of its layer and the content inside: drag inside the frame to pan the content, the wheel
//! or a corner of the content to zoom it; the part of the content the frame cuts away is outlined
//! and shaded outside the frame. A click on a side of the red frame then picks the layer, and a
//! double click inside the frame of a layer picks the content of its clip; a text clip shows the
//! frame of its layer. See `docs/designs/LayerRules-vi.md`, section "Overlay player".

use crate::editor::{content_corners, layer_corners, moved_position, side_stretch, stretched_frame, tracked_layer_corners, panned, scaled_by_grip, turned_in_parent, wheel_zoomed, EditorState};
use crate::i18n::Message;
use egui::{Color32, CursorIcon, Id, Pos2, Rect, Sense, Stroke, Vec2};
use engine::layer::{ContentProperty, LayerId, LayerProperty};
use engine::layer_edit as edit;
use engine::{ClipKey, Time};

const FRAME_WIDTH: f32 = 1.5;
/// Points of the drawn motion path of the selected layer: so many a second of its length, within limits.
const PATH_POINTS_PER_SECOND: f64 = 60.0;
const MIN_PATH_POINTS: usize = 2;
const MAX_PATH_POINTS: usize = 2000;
const PATH_WIDTH: f32 = 1.5;
const GRIP_SIZE: f32 = 8.0;
const GRIP_HIT_SIZE: f32 = 14.0;
/// How far the turn handle stands out from the middle of the top side, in points.
const TURN_HANDLE_DISTANCE: f32 = 24.0;
const TURN_HANDLE_RADIUS: f32 = 5.0;
/// The radius of the mark of the anchor of a layer frame.
const ANCHOR_RADIUS: f32 = 4.0;
/// Points of wheel scroll that count as one notch of zoom.
const WHEEL_POINTS_PER_NOTCH: f32 = 50.0;
/// How near the side of the red frame a click picks the layer, with a clip selected, in points.
const SIDE_HIT_REACH: f32 = 5.0;

/// What the frame edits.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    /// The frame of a selected layer.
    Layer(LayerId),
    /// The content of a selected clip (`view` its key in the view), inside the frame of its layer.
    Content { key: edit::ClipKey, view: ClipKey },
}

/// What a handle remembers at its press.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Start {
    /// The values the drag changes, as they were.
    values: [f64; 2],
    /// The corners on the output of the frame the drag is measured in.
    frame: [[f64; 2]; 4],
    /// Where the scale or turn is measured around, in points on screen.
    centre: [f64; 2],
    /// The size in pixels of the parent frame at scale 1, read when a turn starts (the turn is
    /// measured in its axes); `None` for the other handles, or a turn refused at its start.
    pixels: Option<[f64; 2]>,
}

/// Whether the frame is shown: never while exporting, and during playback only while one of its
/// own handles is in the hand, so another held control (the timeline, a slider) does not bring it back.
fn visible(exporting: bool, playing: bool, own_handle_dragged: bool) -> bool {
    !exporting && (!playing || own_handle_dragged)
}

fn handle_id(scope: Id, name: &str, index: usize) -> Id {
    scope.with(("placement", name, index))
}

/// Where [`drag`] keeps the [`Start`] of handle `id`.
fn start_id(id: Id) -> Id {
    id.with("start")
}

/// Whether handle `id` is in the hand: dragged now, or pressed and not yet through the frame of
/// its release, which still has to reach it.
fn in_hand(ctx: &egui::Context, id: Id) -> bool {
    ctx.is_being_dragged(id) || ctx.data(|data| data.get_temp::<Start>(start_id(id)).is_some())
}

/// Whether a handle of the frame is in the hand.
fn own_handle_dragged(ctx: &egui::Context, scope: Id) -> bool {
    ["body", "turn"].into_iter().any(|name| in_hand(ctx, handle_id(scope, name, 0))) || (0..4).any(|index| ["grip", "side"].into_iter().any(|name| in_hand(ctx, handle_id(scope, name, index))))
}

/// `rect` limited to `area`, for a handle at rest. A handle in the hand keeps all of `rect`: the
/// pointer, and so the grip with it, goes where the panel ends when the picture is enlarged, and
/// a handle with no room left would end the drag.
fn handle_rect(rect: Rect, area: Rect, dragged: bool) -> Rect {
    if dragged {
        rect
    } else {
        rect.intersect(area)
    }
}

/// What the frame edits now: the selected layer, or the content of the selected clip, when it is
/// on screen at the playhead and may be edited.
fn target(state: &EditorState) -> Option<Target> {
    if let Some(id) = state.selected_layer() {
        return layer_target(state, id);
    }
    let view = state.selection()?;
    let track = state.project().tracks.get(view.track)?;
    let clip = track.clips.get(view.clip)?;
    if !track.kind.shows_picture() || track.locked || track.hidden || state.playhead() < clip.start || state.playhead() >= clip.start.saturating_add(clip.duration) {
        return None;
    }
    let key = state.layer_clip_key(view)?;
    if clip.text.is_some() {
        // A text has no content to pan in its frame: its frame is the frame of its layer (user chốt 2026-12-20).
        return layer_target(state, key.layer);
    }
    state.content_playhead_offset(key)?;
    Some(Target::Content { key, view })
}

fn layer_target(state: &EditorState, id: LayerId) -> Option<Target> {
    (!state.is_layer_locked(id) && state.layer_playhead_offset(id).is_some()).then_some(Target::Layer(id))
}

/// The clip of the view in layer `id` under the playhead whose content can be framed: not a text.
fn content_clip_at_playhead(state: &EditorState, id: LayerId) -> Option<ClipKey> {
    let at = state.playhead();
    state.project().tracks.iter().enumerate().find_map(|(track, row)| {
        row.clips.iter().enumerate().find_map(|(clip, item)| {
            let key = ClipKey { track, clip };
            let on = item.text.is_none() && at >= item.start && at < item.start.saturating_add(item.duration);
            (on && state.layer_of(key).is_some_and(|(layer, _)| layer == id)).then_some(key)
        })
    })
}

/// Whether `point` is within `reach` points of a side of the quadrilateral `corners`.
fn near_sides(corners: [Pos2; 4], point: Pos2, reach: f32) -> bool {
    (0..4).any(|index| {
        let (from, to) = (corners[index], corners[(index + 1) % 4]);
        let side = to - from;
        let along = if side.length_sq() > 0.0 { ((point - from).dot(side) / side.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
        (from + side * along).distance(point) <= reach
    })
}

/// `point` in the 0..1 space of the output, on the screen where the output is `picture`.
fn to_screen(point: [f64; 2], picture: Rect) -> Pos2 {
    picture.min + Vec2::new(point[0] as f32 * picture.width(), point[1] as f32 * picture.height())
}

fn corners_on_screen(corners: &[[f64; 2]; 4], picture: Rect) -> [Pos2; 4] {
    corners.map(|corner| to_screen(corner, picture))
}

fn middle(points: &[Pos2; 4]) -> Pos2 {
    let sum = points.iter().fold(Vec2::ZERO, |sum, point| sum + point.to_vec2());
    (sum / 4.0).to_pos2()
}

fn as_array(point: Pos2) -> [f64; 2] {
    [f64::from(point.x), f64::from(point.y)]
}

/// `point` (points on screen) in the 0..1 space of the output shown on `picture`.
fn on_output(point: [f64; 2], picture: Rect) -> [f64; 2] {
    [(point[0] - f64::from(picture.min.x)) / f64::from(picture.width()), (point[1] - f64::from(picture.min.y)) / f64::from(picture.height())]
}

/// Whether `point` lies inside the convex quadrilateral `corners`, given in order around it.
fn inside_corners(corners: [Pos2; 4], point: Pos2) -> bool {
    let sides = (0..4).map(|index| {
        let (from, to) = (corners[index], corners[(index + 1) % 4]);
        (to - from).x * (point - from).y - (to - from).y * (point - from).x
    });
    let (mut positive, mut negative) = (false, false);
    for side in sides {
        positive |= side > 0.0;
        negative |= side < 0.0;
    }
    !(positive && negative)
}

/// How far the pointer has come since the press, in parts of the output `picture`.
fn pointer_moved(ui: &egui::Ui, picture: Rect) -> Option<[f64; 2]> {
    let moved = ui.ctx().input(|input| input.pointer.press_origin().zip(input.pointer.latest_pos()).map(|(from, to)| to - from))?;
    Some([f64::from(moved.x / picture.width()), f64::from(moved.y / picture.height())])
}

/// Runs one drag handle: remembers `start` at the press, and asks `apply` for the edit of each
/// move (with the start, the press and the pointer now in points, and the move in parts of the
/// output) until the release, which records it as one undo step.
fn drag(ui: &egui::Ui, state: &mut EditorState, picture: Rect, response: &egui::Response, start: Start, apply: impl Fn(&mut EditorState, Start, [f64; 2], [f64; 2], [f64; 2])) {
    let id = start_id(response.id);
    if response.drag_started() {
        ui.data_mut(|data| data.insert_temp(id, start));
    }
    if response.dragged() {
        let held = ui.data(|data| data.get_temp::<Start>(id));
        let points = ui.ctx().input(|input| input.pointer.press_origin().zip(input.pointer.latest_pos()));
        if let (Some(held), Some((press, now)), Some(moved)) = (held, points, pointer_moved(ui, picture)) {
            apply(state, held, as_array(press), as_array(now), moved);
        }
    }
    if response.drag_stopped() {
        state.commit_live();
        ui.data_mut(|data| data.remove_temp::<Start>(id));
    }
}

/// Draws the frame of the selection over `picture`, inside `area`, and handles its grips.
pub(super) fn show(ui: &mut egui::Ui, state: &mut EditorState, area: Rect, picture: Rect) {
    if picture.width() < 1.0 || picture.height() < 1.0 || !visible(state.is_exporting(), state.is_playing(), own_handle_dragged(ui.ctx(), ui.scope_id())) {
        return;
    }
    match target(state) {
        Some(Target::Layer(id)) => {
            draw_motion_path(ui, state, area, picture, id);
            layer_frame(ui, state, area, picture, id);
        }
        Some(Target::Content { key, view }) => content_frame(ui, state, area, picture, key, view),
        None => {}
    }
}

/// The corners on the output of the frame layer `id` sits in: its group's, or the output.
fn parent_corners(state: &EditorState, id: LayerId, at: Time) -> [[f64; 2]; 4] {
    let layers = state.layers_shown();
    let sources = state.source_aspects(&layers);
    edit::layer_place(&layers, id).and_then(|place| place.parent).and_then(|parent| tracked_layer_corners(&layers, parent, at, false, &sources)).unwrap_or([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]])
}

/// Draws and handles the frame of layer `id`: the body moves it, the corners scale it, the round
/// handle above the top side turns it.
fn layer_frame(ui: &mut egui::Ui, state: &mut EditorState, area: Rect, picture: Rect, id: LayerId) {
    let at = state.playhead();
    // Where the picture shows the frame: follow and lock move it (the drag still edits the place
    // they start from).
    let layers = state.layers_shown();
    let Some(corners) = tracked_layer_corners(&layers, id, at, false, &state.source_aspects(&layers)) else { return };
    drop(layers);
    let screen = corners_on_screen(&corners, picture);
    let centre = middle(&screen);
    // Scale and turn go around the anchor of the frame (user chốt 2026-12-19).
    let anchor = edit::find_layer(&state.layers_shown(), id).map_or([0.5, 0.5], |layer| layer.motion.anchor);
    let pivot = engine::layer_render::frame_map(&corners).and_then(|map| map.apply(anchor)).map_or(centre, |point| corners_on_screen(&[point; 4], picture)[0]);
    let scope = ui.scope_id();
    let value = |state: &EditorState, property| state.layer_value(id, property).unwrap_or_default();
    // The body.
    let body_id = handle_id(scope, "body", 0);
    let body_in_hand = in_hand(ui.ctx(), body_id);
    let over = ui.ctx().pointer_hover_pos().is_some_and(|point| inside_corners(screen, point));
    let body_rect = if body_in_hand || over { handle_rect(Rect::from_points(&screen), area, body_in_hand) } else { Rect::NOTHING };
    let body = ui.interact(body_rect, body_id, Sense::click_and_drag());
    // A double click inside picks the content of the clip under the playhead (user chốt 2026-12-20).
    if body.double_clicked() {
        if let Some(view) = content_clip_at_playhead(state, id) {
            state.select(Some(view));
            return;
        }
    }
    let start = Start { values: [value(state, LayerProperty::X), value(state, LayerProperty::Y)], frame: parent_corners(state, id, at), centre: as_array(pivot), pixels: None };
    drag(ui, state, picture, &body, start, move |state, start, _, _, moved| {
        let Some([x, y]) = moved_position(start.values, &start.frame, moved) else { return };
        let offset = state.layer_playhead_offset(id);
        state.live_layers(|p| {
            let p = crate::editor::layers_with_value(p, id, LayerProperty::X, offset, x)?;
            crate::editor::layers_with_value(&p, id, LayerProperty::Y, offset, y)
        });
    });
    body.on_hover_and_drag_cursor(CursorIcon::Move);
    let painter = ui.painter_at(area);
    let outline = Stroke::new(FRAME_WIDTH, Color32::RED);
    painter.add(egui::Shape::closed_line(screen.to_vec(), outline));
    // The anchor: a small cross in a circle.
    painter.circle_stroke(pivot, ANCHOR_RADIUS, outline);
    painter.line_segment([pivot - Vec2::new(ANCHOR_RADIUS * 1.6, 0.0), pivot + Vec2::new(ANCHOR_RADIUS * 1.6, 0.0)], outline);
    painter.line_segment([pivot - Vec2::new(0.0, ANCHOR_RADIUS * 1.6), pivot + Vec2::new(0.0, ANCHOR_RADIUS * 1.6)], outline);
    // The corners scale around the anchor.
    for (index, corner) in screen.into_iter().enumerate() {
        let grip_id = handle_id(scope, "grip", index);
        let hit = handle_rect(Rect::from_center_size(corner, Vec2::splat(GRIP_HIT_SIZE)), area, in_hand(ui.ctx(), grip_id));
        if hit.is_positive() {
            let response = ui.interact(hit, grip_id, Sense::drag());
            let start = Start { values: [value(state, LayerProperty::Scale), 0.0], ..start };
            drag(ui, state, picture, &response, start, move |state, start, press, now, _| {
                state.live_layer_value(id, LayerProperty::Scale, scaled_by_grip(start.values[0], start.centre, press, now));
            });
            response.on_hover_and_drag_cursor(CursorIcon::ResizeNwSe);
        }
        painter.rect_filled(Rect::from_center_size(corner, Vec2::splat(GRIP_SIZE)), 0.0, Color32::RED);
    }
    // The middles of the sides stretch the frame across or up and down, around the anchor: they
    // set its size, not keyframed. A frame the content sizes has no side grips.
    let frame = edit::find_layer(&state.layers_shown(), id).map(|layer| layer.frame.clone());
    if let Some(frame) = frame.filter(|frame| !frame.auto_size) {
        let parent_aspect = {
            let layers = state.layers_shown();
            edit::parent_pixels(&layers, id, &state.source_aspects(&layers)).map(|[w, h]| w / h)
        };
        if let Some(parent_aspect) = parent_aspect.filter(|aspect| aspect.is_finite() && *aspect > 0.0) {
            let aspect = frame.aspect.unwrap_or(parent_aspect);
            for index in 0..4 {
                let (from, to) = (screen[index], screen[(index + 1) % 4]);
                let grip = from + (to - from) / 2.0;
                // Sides 1 and 3 (right, left) stretch across, 0 and 2 (top, bottom) up and down.
                let horizontal = index % 2 == 1;
                let axis = if horizontal { screen[1] - screen[0] } else { screen[3] - screen[0] };
                let side_id = handle_id(scope, "side", index);
                let hit = handle_rect(Rect::from_center_size(grip, Vec2::splat(GRIP_HIT_SIZE)), area, in_hand(ui.ctx(), side_id));
                if hit.is_positive() {
                    let response = ui.interact(hit, side_id, Sense::drag());
                    let start = Start { values: [frame.width, aspect], ..start };
                    let axis = [f64::from(axis.x), f64::from(axis.y)];
                    let base = frame.clone();
                    drag(ui, state, picture, &response, start, move |state, start, press, now, _| {
                        let Some(factor) = side_stretch(start.centre, axis, press, now) else { return };
                        let (width, aspect) = stretched_frame(start.values[0], start.values[1], horizontal, factor);
                        state.live_layer_frame(id, engine::layer::LayerFrame { width, aspect: Some(aspect), ..base.clone() });
                    });
                    response.on_hover_and_drag_cursor(if horizontal { CursorIcon::ResizeHorizontal } else { CursorIcon::ResizeVertical });
                }
                painter.rect_filled(Rect::from_center_size(grip, Vec2::splat(GRIP_SIZE)), 0.0, Color32::RED);
            }
        }
    }
    // The turn handle, out from the middle of the top side.
    let top = screen[0] + (screen[1] - screen[0]) / 2.0;
    let outward = (top - centre).normalized();
    let knob = top + outward * TURN_HANDLE_DISTANCE;
    let turn_id = handle_id(scope, "turn", 0);
    let hit = handle_rect(Rect::from_center_size(knob, Vec2::splat(GRIP_HIT_SIZE)), area, in_hand(ui.ctx(), turn_id));
    if hit.is_positive() {
        let response = ui.interact(hit, turn_id, Sense::drag());
        let mut start = Start { values: [value(state, LayerProperty::Rotation), 0.0], ..start };
        // The turn is measured in the axes of the parent frame, as the layer turns in them: its
        // size is read once, when the turn starts, and a turn that cannot be measured says why.
        if response.drag_started() {
            let layers = state.layers_shown();
            let pixels = edit::parent_pixels(&layers, id, &state.source_aspects(&layers));
            drop(layers);
            let flat = engine::layer_render::frame_map(&start.frame).and_then(|map| map.inverse()).is_none();
            match pixels {
                None => state.report_refused(Message::TurnLayerMissing),
                Some(_) if flat => state.report_refused(Message::TurnParentFlat),
                Some(pixels) => start.pixels = Some(pixels),
            }
        }
        drag(ui, state, picture, &response, start, move |state, start, press, now, _| {
            let Some(pixels) = start.pixels else { return };
            let [pivot, press, now] = [start.centre, press, now].map(|point| on_output(point, picture));
            let Some(turn) = turned_in_parent(start.values[0], &start.frame, pixels, pivot, press, now) else { return };
            state.live_layer_value(id, LayerProperty::Rotation, turn);
        });
        response.on_hover_and_drag_cursor(CursorIcon::Grab);
    }
    painter.line_segment([top, knob], outline);
    painter.circle_filled(knob, TURN_HANDLE_RADIUS, Color32::RED);
}

/// Draws and handles the content of clip `key` in the frame of its layer: a drag inside the frame
/// pans it, the wheel over the frame or a corner of the content zooms it. The content outside the
/// frame is shaded and outlined, so the part the frame cuts away shows.
fn content_frame(ui: &mut egui::Ui, state: &mut EditorState, area: Rect, picture: Rect, key: edit::ClipKey, view: ClipKey) {
    let at = state.playhead();
    let layers = state.layers_shown().into_owned();
    let sources = state.source_aspects(&layers);
    let (Some(frame), Some(layer)) = (tracked_layer_corners(&layers, key.layer, at, false, &sources), edit::find_layer(&layers, key.layer)) else { return };
    let Some(offset) = state.content_playhead_offset(key) else { return };
    let Some(clip) = state.project().tracks.get(view.track).and_then(|track| track.clips.get(view.clip)).cloned() else { return };
    let Some(parent_pixels) = edit::parent_pixels(&layers, key.layer, &sources) else { return };
    let frame_pixels = engine::layer_render::frame_size(layer, parent_pixels, &sources);
    let Some(inside) = content_corners(layer, key.clip, offset, frame_pixels, parent_pixels, state.clip_aspect(&clip), &sources) else { return };
    let Some(map) = engine::layer_render::frame_map(&frame) else { return };
    let Some(content) = inside.iter().map(|point| map.apply(*point)).collect::<Option<Vec<_>>>() else { return };
    let content: [[f64; 2]; 4] = [content[0], content[1], content[2], content[3]];
    let frame_screen = corners_on_screen(&frame, picture);
    let content_screen = corners_on_screen(&content, picture);
    let painter = ui.painter_at(area);
    // The whole content shaded and outlined: where it passes the frame, it is cut away.
    painter.add(egui::Shape::convex_polygon(content_screen.to_vec(), Color32::from_black_alpha(70), Stroke::new(1.0, Color32::from_gray(200))));
    painter.add(egui::Shape::closed_line(frame_screen.to_vec(), Stroke::new(FRAME_WIDTH, Color32::RED)));
    let scope = ui.scope_id();
    let value = |state: &EditorState, property| state.content_value(key, property).unwrap_or_default();
    let body_id = handle_id(scope, "body", 0);
    let body_in_hand = in_hand(ui.ctx(), body_id);
    let hover = ui.ctx().pointer_hover_pos();
    let over = hover.is_some_and(|point| inside_corners(frame_screen, point));
    let body_rect = if body_in_hand || over { handle_rect(Rect::from_points(&frame_screen), area, body_in_hand) } else { Rect::NOTHING };
    let body = ui.interact(body_rect, body_id, Sense::drag());
    let start = Start { values: [value(state, ContentProperty::PanX), value(state, ContentProperty::PanY)], frame, centre: as_array(middle(&content_screen)), pixels: None };
    drag(ui, state, picture, &body, start, move |state, start, _, _, moved| {
        let Some([x, y]) = panned(start.values, &start.frame, moved) else { return };
        let offset = state.content_playhead_offset(key);
        state.live_layers(|p| {
            let p = crate::editor::content_with_value(p, key, ContentProperty::PanX, offset, x)?;
            crate::editor::content_with_value(&p, key, ContentProperty::PanY, offset, y)
        });
    });
    body.on_hover_and_drag_cursor(CursorIcon::Move);
    // A click on a side of the red frame picks its layer (user chốt 2026-12-20). Laid over the
    // body, so the press near a side goes here, not to the pan.
    let side_id = handle_id(scope, "side", 0);
    if let Some(point) = hover.filter(|point| !body_in_hand && near_sides(frame_screen, *point, SIDE_HIT_REACH)) {
        let side = ui.interact(Rect::from_center_size(point, Vec2::splat(SIDE_HIT_REACH * 2.0)).intersect(area), side_id, Sense::click_and_drag());
        painter.add(egui::Shape::closed_line(frame_screen.to_vec(), Stroke::new(FRAME_WIDTH * 2.0, Color32::RED)));
        if side.clicked() {
            state.select_layer(Some(key.layer));
            return;
        }
        side.on_hover_cursor(CursorIcon::PointingHand);
    }
    if over && !state.is_holding() {
        let scroll: f32 = ui.ctx().input(|input| {
            input.events.iter().map(|event| match event {
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, .. } => delta.y,
                egui::Event::MouseWheel { delta, .. } => delta.y * WHEEL_POINTS_PER_NOTCH,
                _ => 0.0,
            }).sum()
        });
        if scroll != 0.0 {
            let zoom = wheel_zoomed(value(state, ContentProperty::Zoom), f64::from(scroll / WHEEL_POINTS_PER_NOTCH));
            let at = state.content_playhead_offset(key);
            state.run_layers(|p| crate::editor::content_with_value(p, key, ContentProperty::Zoom, at, zoom));
        }
    }
    for (index, corner) in content_screen.into_iter().enumerate() {
        let grip_id = handle_id(scope, "grip", index);
        let hit = handle_rect(Rect::from_center_size(corner, Vec2::splat(GRIP_HIT_SIZE)), area, in_hand(ui.ctx(), grip_id));
        if hit.is_positive() {
            let response = ui.interact(hit, grip_id, Sense::drag());
            let start = Start { values: [value(state, ContentProperty::Zoom), 0.0], ..start };
            drag(ui, state, picture, &response, start, move |state, start, press, now, _| {
                state.live_content_value(key, ContentProperty::Zoom, scaled_by_grip(start.values[0], start.centre, press, now));
            });
            response.on_hover_and_drag_cursor(CursorIcon::ResizeNwSe);
        }
        painter.rect_filled(Rect::from_center_size(corner, Vec2::splat(GRIP_SIZE)), 0.0, Color32::from_gray(220));
    }
}


/// How many points the drawn path of a layer `seconds` long has: [`PATH_POINTS_PER_SECOND`] a
/// second, from [`MIN_PATH_POINTS`] to [`MAX_PATH_POINTS`].
fn path_point_count(seconds: f64) -> usize {
    let wanted = (seconds.max(0.0) * PATH_POINTS_PER_SECOND).ceil();
    (wanted.min(MAX_PATH_POINTS as f64) as usize).max(MIN_PATH_POINTS)
}

/// Where the middle of the frame of layer `id` is on the output at `count` evenly spaced times of
/// its length. Empty without a motion path.
fn motion_path_points(layers: &engine::layer::LayerProject, id: LayerId, count: usize, sources: &engine::layer_render::SourceAspects) -> Vec<[f64; 2]> {
    let (Some(layer), Some(start)) = (edit::find_layer(layers, id), crate::editor::layer_start(layers, id)) else { return Vec::new() };
    if layer.motion.path.is_none() || count < 2 {
        return Vec::new();
    }
    let length = layer.duration.ticks().max(1);
    (0..count)
        .filter_map(|i| {
            let at = start.saturating_add(Time::from_ticks(length.saturating_sub(1).saturating_mul(i as i64) / (count as i64 - 1)));
            let corners = layer_corners(layers, id, at, sources)?;
            Some([(corners[0][0] + corners[2][0]) / 2.0, (corners[0][1] + corners[2][1]) / 2.0])
        })
        .collect()
}

/// Draws the motion path of the selected layer: the curve the middle of its frame runs along.
fn draw_motion_path(ui: &egui::Ui, state: &EditorState, area: Rect, picture: Rect, id: LayerId) {
    let layers = state.layers_shown();
    let Some(layer) = edit::find_layer(&layers, id) else { return };
    if layer.motion.follow.is_some() {
        return;
    }
    let count = path_point_count(layer.duration.ticks() as f64 / engine::TICKS_PER_SECOND as f64);
    let points: Vec<Pos2> = motion_path_points(&layers, id, count, &state.source_aspects(&layers)).into_iter().map(|point| to_screen(point, picture)).collect();
    if points.len() < 2 {
        return;
    }
    let painter = ui.painter_at(area);
    painter.add(egui::Shape::line(points.clone(), Stroke::new(PATH_WIDTH, Color32::from_rgb(255, 200, 40))));
    painter.circle_filled(points[0], 3.0, Color32::from_rgb(255, 200, 40));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn during_playback_only_a_handle_of_the_frame_in_the_hand_keeps_it() {
        assert!(visible(false, false, false));
        assert!(!visible(false, true, false), "playing, even while another control is held");
        assert!(visible(false, true, true), "playing, and a grip is in the hand");
        assert!(!visible(true, false, false), "exporting");
        assert!(!visible(true, true, true));
    }

    #[test]
    fn a_handle_in_the_hand_keeps_the_part_outside_the_panel() {
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 100.0));
        let grip = Rect::from_center_size(Pos2::new(150.0, 50.0), Vec2::splat(14.0));
        assert!(!handle_rect(grip, area, false).is_positive(), "at rest it is clipped away");
        assert_eq!(handle_rect(grip, area, true), grip);
    }

    #[test]
    fn the_drawn_path_has_points_for_its_length() {
        assert_eq!(path_point_count(0.0), MIN_PATH_POINTS);
        assert_eq!(path_point_count(2.0), 120);
        assert_eq!(path_point_count(600.0), MAX_PATH_POINTS);
    }

    #[test]
    fn a_turned_frame_holds_only_points_inside_its_corners() {
        let corners = [Pos2::new(50.0, -20.0), Pos2::new(120.0, 50.0), Pos2::new(50.0, 120.0), Pos2::new(-20.0, 50.0)];
        assert!(inside_corners(corners, Pos2::new(50.0, 50.0)));
        assert!(!inside_corners(corners, Pos2::new(0.0, 0.0)));
    }

    fn pass(ctx: &egui::Context, state: &mut EditorState, area: Rect, events: Vec<egui::Event>) {
        let raw = egui::RawInput { events, screen_rect: Some(area), ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| show(ui, state, area, area));
        output.textures_delta.clear();
    }

    fn button(at: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    /// Drags from `from` by `by` points in a few steps, then lets go.
    fn drag_by(ctx: &egui::Context, state: &mut EditorState, area: Rect, from: Pos2, by: Vec2) {
        pass(ctx, state, area, vec![]);
        pass(ctx, state, area, vec![egui::Event::PointerMoved(from)]);
        pass(ctx, state, area, vec![button(from, true)]);
        for step in 1..=4 {
            pass(ctx, state, area, vec![egui::Event::PointerMoved(from + by * (step as f32 / 4.0))]);
        }
        pass(ctx, state, area, vec![button(from + by, false)]);
        pass(ctx, state, area, vec![]);
    }

    /// A state with a video clip of 2 s on the output, its layer half as wide as the output.
    fn state() -> (EditorState, LayerId) {
        let mut state = EditorState::default();
        state.add_track(engine::TrackKind::Video);
        state.add_clip_from_file(0, std::path::Path::new("a.mp4"));
        let (id, _) = state.layer_of(ClipKey { track: 0, clip: 0 }).expect("a layer");
        let frame = edit::find_layer(state.layers(), id).unwrap().frame.clone();
        state.live_layer_frame(id, crate::editor::sized_by_hand(&frame, 0.5, None));
        state.commit_live();
        state.set_playhead(Time::from_ticks(engine::TICKS_PER_SECOND / 2));
        (state, id)
    }

    #[test]
    fn dragging_the_frame_of_a_layer_moves_it_as_one_step() {
        let ctx = egui::Context::default();
        let (mut state, id) = state();
        state.select_layer(Some(id));
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 225.0));
        drag_by(&ctx, &mut state, area, Pos2::new(200.0, 112.0), Vec2::new(40.0, -22.5));
        let motion = &edit::find_layer(state.layers(), id).unwrap().motion;
        assert!((motion.x - 0.6).abs() < 1e-4 && (motion.y - 0.4).abs() < 1e-4, "{motion:?}");
        assert!(!state.is_live());
        state.undo();
        let motion = &edit::find_layer(state.layers(), id).unwrap().motion;
        assert_eq!((motion.x, motion.y), (0.5, 0.5), "one undo step takes back the whole drag");
    }

    #[test]
    fn a_corner_of_the_layer_frame_scales_it_and_the_handle_turns_it() {
        let ctx = egui::Context::default();
        let (mut state, id) = state();
        state.select_layer(Some(id));
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 225.0));
        // The frame spans 100..300 by 56.25..168.75; its bottom right corner goes twice as far out.
        drag_by(&ctx, &mut state, area, Pos2::new(300.0, 168.75), Vec2::new(100.0, 56.25));
        let scale = edit::find_layer(state.layers(), id).unwrap().motion.scale;
        assert!((scale - 2.0).abs() < 1e-3, "{scale}");
        let (mut state, id) = super::tests::state();
        state.select_layer(Some(id));
        let corners = layer_corners(state.layers(), id, state.playhead(), &engine::layer_render::SourceAspects::default()).unwrap();
        let top = to_screen([(corners[0][0] + corners[1][0]) / 2.0, (corners[0][1] + corners[1][1]) / 2.0], area);
        let knob = top + Vec2::new(0.0, -TURN_HANDLE_DISTANCE);
        // From straight up to straight right of the middle: a quarter turn clockwise.
        let centre = Pos2::new(200.0, 112.5);
        drag_by(&ctx, &mut state, area, knob, Pos2::new(centre.x + (centre.y - knob.y), centre.y) - knob);
        let rotation = edit::find_layer(state.layers(), id).unwrap().motion.rotation;
        assert!((rotation - 90.0).abs() < 0.5, "{rotation}");
    }

    #[test]
    fn dragging_inside_the_frame_of_a_clip_pans_its_content_and_the_wheel_zooms_it() {
        let ctx = egui::Context::default();
        let (mut state, id) = state();
        state.select(Some(ClipKey { track: 0, clip: 0 }));
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 225.0));
        // The frame is 200 points wide: 20 points are a tenth of it.
        drag_by(&ctx, &mut state, area, Pos2::new(200.0, 112.0), Vec2::new(20.0, 0.0));
        let key = edit::ClipKey { layer: id, clip: 0 };
        let content = state.content_of(key).unwrap();
        assert!((content.pan[0] - 0.6).abs() < 1e-4 && (content.pan[1] - 0.5).abs() < 1e-4, "{content:?}");
        let motion = &edit::find_layer(state.layers(), id).unwrap().motion;
        assert_eq!((motion.x, motion.y), (0.5, 0.5), "the layer stays");
        let raw = egui::RawInput { events: vec![egui::Event::PointerMoved(Pos2::new(200.0, 112.0))], screen_rect: Some(area), ..Default::default() };
        let _ = ctx.run_ui(raw, |ui| show(ui, &mut state, area, area));
        let raw = egui::RawInput { events: vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: Vec2::new(0.0, WHEEL_POINTS_PER_NOTCH), modifiers: egui::Modifiers::NONE, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel }], screen_rect: Some(area), ..Default::default() };
        let _ = ctx.run_ui(raw, |ui| show(ui, &mut state, area, area));
        let zoom = state.content_of(key).unwrap().zoom;
        assert!((zoom - crate::editor::WHEEL_ZOOM_STEP).abs() < 1e-6, "one notch up zooms in one step: {zoom}");
    }

    /// Clicks at `at` `times` times in a row.
    fn click(ctx: &egui::Context, state: &mut EditorState, area: Rect, at: Pos2, times: usize) {
        pass(ctx, state, area, vec![]);
        pass(ctx, state, area, vec![egui::Event::PointerMoved(at)]);
        for _ in 0..times {
            pass(ctx, state, area, vec![button(at, true)]);
            pass(ctx, state, area, vec![button(at, false)]);
        }
        pass(ctx, state, area, vec![]);
    }

    #[test]
    fn a_click_on_a_side_of_the_frame_picks_the_layer_and_a_double_click_inside_picks_the_clip() {
        let ctx = egui::Context::default();
        let (mut state, id) = state();
        let view = ClipKey { track: 0, clip: 0 };
        state.select(Some(view));
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 225.0));
        // The frame spans 100..300 by 56.25..168.75: its left side.
        click(&ctx, &mut state, area, Pos2::new(101.0, 112.0), 1);
        assert_eq!(state.selected_layer(), Some(id));
        assert_eq!(target(&state), Some(Target::Layer(id)));
        let ctx = egui::Context::default();
        click(&ctx, &mut state, area, Pos2::new(200.0, 112.0), 2);
        assert_eq!(state.selection(), Some(view));
        assert_eq!(state.selected_layer(), None);
    }

    #[test]
    fn a_selected_text_clip_shows_the_frame_of_its_layer() {
        let mut state = EditorState::default();
        state.add_text_at_playhead();
        let view = state.selection().expect("the new text is selected");
        let (id, _) = state.layer_of(view).expect("a layer");
        assert_eq!(target(&state), Some(Target::Layer(id)));
    }
}
