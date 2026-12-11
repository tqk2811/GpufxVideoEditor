//! The red frame on the player that moves and resizes the selected clip. The shape of the picture
//! never changes: every grip scales it around the side opposite the grip.

use crate::editor::EditorState;
use crate::visuals::SourceView;
use egui::{Color32, CornerRadius, CursorIcon, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use engine::{ClipKey, ClipPlacement, ClipTransform, FollowPose, PlacedRect, MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_WIDTH, MIN_PLACEMENT_WIDTH};

const FRAME_WIDTH: f32 = 1.5;
/// Points of the drawn motion path of the selected clip: so many a second of its length, within limits.
const PATH_POINTS_PER_SECOND: f64 = 60.0;
const MIN_PATH_POINTS: usize = 2;
const MAX_PATH_POINTS: usize = 2000;
const PATH_WIDTH: f32 = 1.5;
const GRIP_SIZE: f32 = 8.0;
const GRIP_HIT_SIZE: f32 = 14.0;

/// A grip, by where it sits on the frame: 0 is the left or top side, 1 the right or bottom one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Grip {
    x: f64,
    y: f64,
    cursor: CursorIcon,
}

const GRIPS: [Grip; 8] = [
    Grip { x: 0.0, y: 0.0, cursor: CursorIcon::ResizeNwSe },
    Grip { x: 0.5, y: 0.0, cursor: CursorIcon::ResizeVertical },
    Grip { x: 1.0, y: 0.0, cursor: CursorIcon::ResizeNeSw },
    Grip { x: 0.0, y: 0.5, cursor: CursorIcon::ResizeHorizontal },
    Grip { x: 1.0, y: 0.5, cursor: CursorIcon::ResizeHorizontal },
    Grip { x: 0.0, y: 1.0, cursor: CursorIcon::ResizeNeSw },
    Grip { x: 0.5, y: 1.0, cursor: CursorIcon::ResizeVertical },
    Grip { x: 1.0, y: 1.0, cursor: CursorIcon::ResizeNwSe },
];

/// How much a side at `at` scales a length of `length` when dragged by `moved`. `None` for a grip
/// in the middle of this axis.
fn side_scale(at: f64, length: f64, moved: f64) -> Option<f64> {
    if at == 0.5 {
        None
    } else if at == 0.0 {
        Some((length - moved) / length)
    } else {
        Some((length + moved) / length)
    }
}

fn limited(x: f64, y: f64, width: f64) -> ClipPlacement {
    ClipPlacement { x: x.clamp(-MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_OFFSET), y: y.clamp(-MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_OFFSET), width }
}

/// `start` with its body dragged by `moved` parts of the frame.
fn moved_placement(start: PlacedRect, moved: (f64, f64)) -> ClipPlacement {
    limited(start.x + moved.0, start.y + moved.1, start.width.clamp(MIN_PLACEMENT_WIDTH, MAX_PLACEMENT_WIDTH))
}

/// `start` with `grip` dragged by `moved` parts of the frame. A corner follows the axis that asks
/// for the larger picture.
fn resized_placement(start: PlacedRect, grip: Grip, moved: (f64, f64)) -> ClipPlacement {
    let scale = match (side_scale(grip.x, start.width, moved.0), side_scale(grip.y, start.height, moved.1)) {
        (Some(across), Some(down)) => across.max(down),
        (Some(scale), None) | (None, Some(scale)) => scale,
        (None, None) => 1.0,
    };
    let width = (start.width * scale).clamp(MIN_PLACEMENT_WIDTH, MAX_PLACEMENT_WIDTH);
    let height = width * start.height / start.width;
    let (anchor_x, anchor_y) = (1.0 - grip.x, 1.0 - grip.y);
    limited(start.x + anchor_x * start.width - anchor_x * width, start.y + anchor_y * start.height - anchor_y * height, width)
}

/// `placement`, a place on screen of a clip that follows a motion track with `pose`, as the place
/// the clip has at its anchor, which the pose moves: the frame is drawn where the clip shows, and
/// a drag there edits the place it is moved from. `ratio` is the height over the width of the box,
/// in parts of the frame.
fn at_anchor(placement: ClipPlacement, pose: Option<FollowPose>, ratio: f64, output_aspect: f64) -> ClipPlacement {
    let Some(pose) = pose else { return placement };
    let scale = if pose.size > 1.0e-6 { pose.size } else { 1.0 };
    let middle = [placement.x + placement.width / 2.0, placement.y + placement.width * ratio / 2.0];
    let [x, y] = pose.unmap(middle, output_aspect);
    let width = (placement.width / scale).clamp(MIN_PLACEMENT_WIDTH, MAX_PLACEMENT_WIDTH);
    limited(x - width / 2.0, y - width * ratio / 2.0, width)
}

/// `rect`, in parts of the frame, on the screen where the frame is `picture`.
fn on_screen(rect: PlacedRect, picture: Rect) -> Rect {
    let min = picture.min + Vec2::new(rect.x as f32 * picture.width(), rect.y as f32 * picture.height());
    Rect::from_min_size(min, Vec2::new(rect.width as f32 * picture.width(), rect.height as f32 * picture.height()))
}

/// Whether the frame is shown: never while exporting, and during playback only while one of its
/// own handles is in the hand, so another held control (the timeline, a slider) does not bring it back.
fn visible(exporting: bool, playing: bool, own_handle_dragged: bool) -> bool {
    !exporting && (!playing || own_handle_dragged)
}

fn body_id(scope: Id) -> Id {
    scope.with("placement-body")
}

fn grip_id(scope: Id, index: usize) -> Id {
    scope.with(("placement-grip", index))
}

/// Where [`drag`] keeps the frame at the press of handle `id`.
fn start_id(id: Id) -> Id {
    id.with("start")
}

/// Whether handle `id` is in the hand: dragged now, or pressed and not yet through the frame of
/// its release, which still has to reach it.
fn in_hand(ctx: &egui::Context, id: Id) -> bool {
    ctx.is_being_dragged(id) || ctx.data(|data| data.get_temp::<PlacedRect>(start_id(id)).is_some())
}

/// Whether the body or a grip of the frame is in the hand.
fn own_handle_dragged(ctx: &egui::Context, scope: Id) -> bool {
    in_hand(ctx, body_id(scope)) || (0..GRIPS.len()).any(|index| in_hand(ctx, grip_id(scope, index)))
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

/// The clip the frame belongs to, how it rests at the playhead (moved by the motion track it
/// follows, if any), how it is shown there (its motion path on top of that), and the width over
/// height of its source. Only a clip that is on screen now and may be edited has a frame.
fn target(state: &EditorState) -> Option<(ClipKey, ClipTransform, ClipTransform, f64)> {
    let key = state.selection()?;
    let track = state.project().tracks.get(key.track)?;
    let clip = track.clips.get(key.clip)?;
    if !track.kind.shows_picture() || track.locked || track.hidden || state.playhead() < clip.start || state.playhead() >= clip.start.saturating_add(clip.duration) {
        return None;
    }
    // The resting place, without the text animation's pose: dragging edits the clip's own placement,
    // so the frame stays put while the text moves through its preset.
    // The motion path is left out of it too, but the frame is drawn where the path puts the clip.
    let offset = state.playhead().saturating_sub(clip.start);
    let mut transform = clip.transform_at(offset);
    let mut shown = transform.with_path(clip, offset, state.project().output_aspect());
    if let Some(follow) = &clip.follow {
        engine::follow_transform(state.project(), follow, &mut transform, state.playhead());
        engine::follow_transform(state.project(), follow, &mut shown, state.playhead());
    }
    if !clip.names_file() {
        return Some((key, transform, shown, state.clip_aspect(clip)));
    }
    let mut visuals = state.visuals.borrow_mut();
    let slot = visuals.slot(&clip.source);
    match visuals.view(slot) {
        SourceView::Known(facts) if facts.has_video && facts.aspect > 0.0 => Some((key, transform, shown, f64::from(facts.aspect))),
        _ => None,
    }
}

/// The corners of `frame` turned `rotation` clockwise degrees around its middle.
fn turned_corners(frame: Rect, rotation: f64) -> [Pos2; 4] {
    let center = frame.center();
    let (sine, cosine) = (rotation as f32).to_radians().sin_cos();
    [frame.left_top(), frame.right_top(), frame.right_bottom(), frame.left_bottom()].map(|corner| {
        let d = corner - center;
        center + Vec2::new(cosine * d.x - sine * d.y, sine * d.x + cosine * d.y)
    })
}

/// The smallest upright rectangle around `corners`.
fn bounds(corners: [Pos2; 4]) -> Rect {
    Rect::from_points(&corners)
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

/// How far the pointer has come since the press, in parts of the frame `picture`.
fn pointer_moved(ui: &egui::Ui, picture: Rect) -> Option<(f64, f64)> {
    let moved = ui.ctx().input(|input| input.pointer.press_origin().zip(input.pointer.latest_pos()).map(|(from, to)| to - from))?;
    Some((f64::from(moved.x / picture.width()), f64::from(moved.y / picture.height())))
}

/// Runs one drag handle: remembers the frame at the press, and shows `placement` of it until the release.
fn drag(ui: &egui::Ui, state: &mut EditorState, key: ClipKey, picture: Rect, response: &egui::Response, current: PlacedRect, placement: impl Fn(PlacedRect, (f64, f64)) -> ClipPlacement) {
    let id: Id = start_id(response.id);
    if response.drag_started() {
        ui.data_mut(|data| data.insert_temp(id, current));
    }
    if response.dragged() {
        let start = ui.data(|data| data.get_temp::<PlacedRect>(id));
        if let Some((start, moved)) = start.zip(pointer_moved(ui, picture)) {
            state.live_placement(key, placement(start, moved));
        }
    }
    if response.drag_stopped() {
        state.commit_live();
        ui.data_mut(|data| data.remove_temp::<PlacedRect>(id));
    }
}

/// Draws the frame of the selected clip over `picture`, inside `area`, and handles its grips.
pub(super) fn show(ui: &mut egui::Ui, state: &mut EditorState, area: Rect, picture: Rect) {
    if picture.width() < 1.0 || picture.height() < 1.0 || !visible(state.is_exporting(), state.is_playing(), own_handle_dragged(ui.ctx(), ui.scope_id())) {
        return;
    }
    let Some((key, transform, shown, source_aspect)) = target(state) else { return };
    draw_motion_path(ui, state, area, picture, key, source_aspect);
    show_frame(ui, state, area, picture, key, transform, shown, source_aspect);
}

/// How many points the drawn path of a clip `seconds` long has: [`PATH_POINTS_PER_SECOND`] a
/// second, from [`MIN_PATH_POINTS`] to [`MAX_PATH_POINTS`].
fn path_point_count(seconds: f64) -> usize {
    let wanted = (seconds.max(0.0) * PATH_POINTS_PER_SECOND).ceil();
    (wanted.min(MAX_PATH_POINTS as f64) as usize).max(MIN_PATH_POINTS)
}

/// Where the middle of `clip` is, in parts of the frame, at `count` evenly spaced times of its
/// length (its follow left out). Empty without a motion path.
fn motion_path_points(clip: &engine::Clip, output_aspect: f64, source_aspect: f64, count: usize) -> Vec<[f64; 2]> {
    if clip.motion.path.is_none() || count < 2 {
        return Vec::new();
    }
    let length = clip.duration.ticks().max(1);
    (0..count)
        .map(|i| {
            let offset = engine::Time::from_ticks(length.saturating_sub(1).saturating_mul(i as i64) / (count as i64 - 1));
            let rect = clip.transform_at(offset).with_path(clip, offset, output_aspect).rect(output_aspect, source_aspect);
            [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
        })
        .collect()
}

/// Draws the motion path of the selected clip: the curve its middle runs along.
fn draw_motion_path(ui: &egui::Ui, state: &EditorState, area: Rect, picture: Rect, key: ClipKey, source_aspect: f64) {
    let Some(clip) = state.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) else { return };
    if clip.follow.is_some() {
        return;
    }
    let output_aspect = state.project().output_aspect();
    let count = path_point_count(clip.duration.ticks() as f64 / engine::TICKS_PER_SECOND as f64);
    let points: Vec<Pos2> = motion_path_points(clip, output_aspect, source_aspect, count)
        .into_iter()
        .map(|[x, y]| picture.min + Vec2::new(x as f32 * picture.width(), y as f32 * picture.height()))
        .collect();
    if points.len() < 2 {
        return;
    }
    let painter = ui.painter_at(area);
    painter.add(egui::Shape::line(points.clone(), Stroke::new(PATH_WIDTH, Color32::from_rgb(255, 200, 40))));
    painter.circle_filled(points[0], 3.0, Color32::from_rgb(255, 200, 40));
}

/// Draws and handles the frame of `key`: `shown` is where the clip is on screen (its motion path
/// included), which is where the frame is drawn and pressed; `transform` is its resting place,
/// from which a drag starts, so a drag changes the place and never takes the path into it.
#[allow(clippy::too_many_arguments)]
fn show_frame(ui: &mut egui::Ui, state: &mut EditorState, area: Rect, picture: Rect, key: ClipKey, transform: ClipTransform, shown: ClipTransform, source_aspect: f64) {
    let scope = ui.scope_id();
    let output_aspect = state.project().output_aspect();
    let current = transform.rect(output_aspect, source_aspect);
    let frame = on_screen(shown.rect(output_aspect, source_aspect), picture);
    let corners = turned_corners(frame, shown.rotation);
    let body_id = body_id(scope);
    let body_in_hand = in_hand(ui.ctx(), body_id);
    // A turned frame takes the press only inside its own corners, not in the empty corners of its bounds.
    let over_frame = ui.ctx().pointer_hover_pos().is_some_and(|point| inside_corners(corners, point));
    let body_rect = if body_in_hand || over_frame { handle_rect(bounds(corners), area, body_in_hand) } else { Rect::NOTHING };
    let body = ui.interact(body_rect, body_id, Sense::drag());
    let (pose, ratio) = (transform.follow, current.height / current.width.max(1.0e-9));
    drag(ui, state, key, picture, &body, current, |start, moved| at_anchor(moved_placement(start, moved), pose, ratio, output_aspect));
    body.on_hover_and_drag_cursor(CursorIcon::Move);
    let painter = ui.painter_at(area);
    let outline = Stroke::new(FRAME_WIDTH, Color32::RED);
    if shown.rotation != 0.0 {
        painter.add(egui::Shape::closed_line(corners.to_vec(), outline));
        // The grips scale along the axes of the frame, which a turned picture does not have.
        return;
    }
    painter.rect_stroke(frame, CornerRadius::ZERO, outline, StrokeKind::Middle);
    for (index, grip) in GRIPS.into_iter().enumerate() {
        let center = Pos2::new(frame.left() + grip.x as f32 * frame.width(), frame.top() + grip.y as f32 * frame.height());
        let id = grip_id(scope, index);
        let hit = handle_rect(Rect::from_center_size(center, Vec2::splat(GRIP_HIT_SIZE)), area, in_hand(ui.ctx(), id));
        if hit.is_positive() {
            let response = ui.interact(hit, id, Sense::drag());
            drag(ui, state, key, picture, &response, current, |start, moved| at_anchor(resized_placement(start, grip, moved), pose, ratio, output_aspect));
            response.on_hover_and_drag_cursor(grip.cursor);
        }
        painter.rect_filled(Rect::from_center_size(center, Vec2::splat(GRIP_SIZE)), CornerRadius::ZERO, Color32::RED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: PlacedRect = PlacedRect { x: 0.25, y: 0.25, width: 0.5, height: 0.5 };

    #[test]
    fn the_motion_path_runs_through_the_middle_of_the_clip_over_its_length() {
        let mut clip = engine::Clip { placement: Some(ClipPlacement { x: 0.25, y: 0.25, width: 0.5 }), ..crate::editor::new_clip("a.png", engine::Time::ZERO, engine::Time::from_ticks(90_000)) };
        assert!(motion_path_points(&clip, 1.0, 1.0, 5).is_empty(), "no path, no points");
        clip.motion.path = Some(engine::MotionPath::new("0.2*p", "", None));
        let points = motion_path_points(&clip, 1.0, 1.0, 5);
        assert_eq!(points.len(), 5);
        assert!(close(points[0][0], 0.5) && close(points[0][1], 0.5), "{points:?}");
        assert!((points[4][0] - 0.7).abs() < 1e-4, "{points:?}");
    }

    #[test]
    fn a_turned_frame_holds_only_points_inside_its_corners() {
        let corners = turned_corners(Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.0)), 45.0);
        assert!(inside_corners(corners, Pos2::new(50.0, 50.0)));
        assert!(inside_corners(corners, Pos2::new(50.0, -15.0)));
        // A corner of the bounds is outside the turned frame.
        let outer = bounds(corners).left_top() + Vec2::splat(5.0);
        assert!(bounds(corners).contains(outer));
        assert!(!inside_corners(corners, outer));
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn grip(x: f64, y: f64) -> Grip {
        *GRIPS.iter().find(|grip| grip.x == x && grip.y == y).expect("a grip")
    }

    #[test]
    fn a_following_clip_is_edited_at_its_anchor() {
        // The object moved a quarter of the frame right and grew twice since the anchor.
        let pose = FollowPose { from: [0.5, 0.5], to: [0.75, 0.5], distance: 2.0, size: 2.0, rotation: 0.0 };
        let shown = ClipPlacement { x: 0.65, y: 0.4, width: 0.2 };
        let home = at_anchor(shown, Some(pose), 1.0, 1.0);
        assert!(close(home.width, 0.1) && close(home.x, 0.45) && close(home.y, 0.45), "{home:?}");
        // Drawn with the pose again, the anchor place is where the frame was.
        let middle = pose.map([home.x + home.width / 2.0, home.y + home.width / 2.0], 1.0);
        assert!(close(middle[0], 0.75) && close(middle[1], 0.5), "{middle:?}");
        let turned = FollowPose { rotation: 90.0, distance: 1.0, size: 1.0, ..pose };
        let back = turned.unmap(turned.map([0.6, 0.3], 16.0 / 9.0), 16.0 / 9.0);
        assert!(close(back[0], 0.6) && close(back[1], 0.3), "{back:?}");
        assert_eq!(at_anchor(shown, None, 1.0, 1.0), shown);
    }

    #[test]
    fn the_body_moves_without_resizing() {
        let moved = moved_placement(START, (0.1, -0.2));
        assert!(close(moved.x, 0.35) && close(moved.y, 0.05) && close(moved.width, 0.5), "{moved:?}");
    }

    #[test]
    fn a_corner_keeps_the_opposite_corner_in_place() {
        let resized = resized_placement(START, grip(0.0, 0.0), (-0.25, -0.1));
        assert!(close(resized.width, 0.75), "{resized:?}");
        assert!(close(resized.x + resized.width, 0.75), "the right edge stays: {resized:?}");
        assert!(close(resized.y + 0.75, 0.75), "the bottom edge stays: {resized:?}");
    }

    #[test]
    fn a_side_keeps_the_opposite_side_and_the_shape() {
        let resized = resized_placement(START, grip(1.0, 0.5), (0.25, 0.4));
        assert!(close(resized.x, 0.25) && close(resized.width, 0.75), "{resized:?}");
        assert!(close(resized.y + 0.375, 0.5), "the height grows around the middle: {resized:?}");

        let resized = resized_placement(START, grip(0.5, 0.0), (0.4, -0.25));
        assert!(close(resized.width, 0.75) && close(resized.y, 0.0), "{resized:?}");
        assert!(close(resized.x + 0.375, 0.5), "the width grows around the middle: {resized:?}");
    }

    #[test]
    fn the_picture_can_grow_past_the_frame_up_to_the_limit() {
        let resized = resized_placement(START, grip(1.0, 1.0), (1.0, 1.0));
        assert!(close(resized.width, 1.5), "{resized:?}");
        assert!(resized_placement(START, grip(1.0, 1.0), (100.0, 100.0)).is_valid());
    }

    #[test]
    fn a_drag_past_the_far_side_stops_at_the_smallest_picture() {
        let resized = resized_placement(START, grip(1.0, 1.0), (-5.0, -5.0));
        assert!(close(resized.width, MIN_PLACEMENT_WIDTH) && resized.is_valid(), "{resized:?}");
    }

    #[test]
    fn a_shape_that_is_not_square_stays_the_same() {
        let start = PlacedRect { x: 0.0, y: 0.0, width: 0.4, height: 0.2 };
        let resized = resized_placement(start, grip(0.0, 1.0), (0.0, 0.2));
        assert!(close(resized.width, 0.8), "double height means double width: {resized:?}");
    }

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

    fn pass(ctx: &egui::Context, state: &mut EditorState, area: Rect, events: Vec<egui::Event>) {
        let raw = egui::RawInput { events, screen_rect: Some(area), ..Default::default() };
        let key = ClipKey { track: 0, clip: 0 };
        let clip = &state.project().tracks[0].clips[0];
        // The resting place, as `target` gives it: the animation's pose is never dragged.
        let offset = state.playhead().saturating_sub(clip.start);
        let transform = clip.transform_at(offset);
        let aspect = state.project().output_aspect();
        let shown = transform.with_path(clip, offset, aspect);
        let mut output = ctx.run_ui(raw, |ui| show_frame(ui, state, area, area, key, transform, shown, aspect));
        output.textures_delta.clear();
    }

    fn button(at: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    fn width_now(state: &EditorState) -> f64 {
        let output = &state.project().output;
        let aspect = f64::from(output.width) / f64::from(output.height);
        PlacedRect::of(state.project().tracks[0].clips[0].placement, aspect, aspect).width
    }

    #[test]
    fn a_grip_dragged_past_the_panel_edge_keeps_enlarging_the_picture() {
        let ctx = egui::Context::default();
        let mut state = EditorState::default();
        state.add_track(engine::TrackKind::Video);
        state.add_clip_from_file(0, std::path::Path::new("a.mp4"));
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 225.0));
        pass(&ctx, &mut state, area, vec![]);
        pass(&ctx, &mut state, area, vec![]);
        // The bottom right grip sits on the corner of the panel.
        let grip = Pos2::new(397.0, 222.0);
        pass(&ctx, &mut state, area, vec![egui::Event::PointerMoved(grip)]);
        pass(&ctx, &mut state, area, vec![button(grip, true)]);
        let mut widths = Vec::new();
        for step in 1..=6 {
            let to = grip + Vec2::new(40.0 * step as f32, 22.5 * step as f32);
            pass(&ctx, &mut state, area, vec![egui::Event::PointerMoved(to)]);
            pass(&ctx, &mut state, area, vec![]);
            widths.push(width_now(&state));
        }
        assert!(widths.windows(2).all(|pair| pair[1] > pair[0] + 1e-6), "every step past the edge grows the picture: {widths:?}");
        assert!(widths[5] > 1.5, "{widths:?}");
        let last = grip + Vec2::new(240.0, 135.0);
        pass(&ctx, &mut state, area, vec![button(last, false)]);
        pass(&ctx, &mut state, area, vec![]);
        assert!(!state.is_live(), "the release ends the edit");
        assert!(state.can_undo());
    }

    #[test]
    fn the_frame_of_a_following_clip_is_where_it_shows() {
        let mut state = EditorState::default();
        state.add_track(engine::TrackKind::Video);
        state.add_clip_from_file(0, std::path::Path::new("a.mp4"));
        let mut project = state.project().clone();
        let sample = |seconds: i64, cx: f64| engine::TrackSample { source_time: engine::Time::from_ticks(seconds * engine::TICKS_PER_SECOND), cx, cy: 0.5, w: 0.1, h: 0.1, angle: 0.0, confidence: 1.0, manual: false, quad: None };
        project.motion_tracks.push(engine::MotionTrack { id: 1, media_path: "a.mp4".into(), aspect: 16.0 / 9.0, samples: vec![sample(0, 0.25), sample(2, 0.75)] });
        let link = engine::TrackLink { track_id: 1, anchor_source_time: engine::Time::ZERO, follow_scale: false, follow_rotation: false, smooth: 0.0 };
        let mut censor = engine::censor_clip(engine::Time::ZERO, engine::Time::from_ticks(engine::TICKS_PER_SECOND), engine::CensorContent::default(), Some(ClipPlacement { x: 0.1, y: 0.1, width: 0.2 }));
        censor.follow = Some(engine::Follow { link, ref_track: 0, ref_clip: 0, offset: [0.0, 0.0], perspective: false, follow_distance_scale: false });
        let mut stickers = engine::Track { kind: engine::TrackKind::Sticker, ..project.tracks[0].clone() };
        stickers.clips = vec![censor];
        stickers.transitions.clear();
        project.tracks.push(stickers);
        state.replace_project(project, None);
        state.select(Some(ClipKey { track: 1, clip: 0 }));
        state.set_playhead(engine::Time::from_ticks(engine::TICKS_PER_SECOND / 2));
        let (_, transform, _, aspect) = target(&state).expect("a frame");
        let rect = transform.rect(16.0 / 9.0, aspect);
        // Half a second in, the object went an eighth of the frame to the right.
        assert!(close(rect.x, 0.1 + 0.125), "{rect:?}");
    }

    #[test]
    fn the_frame_of_a_clip_on_a_path_is_drawn_where_it_shows_and_a_drag_moves_only_its_place() {
        let ctx = egui::Context::default();
        let mut state = EditorState::default();
        state.add_track(engine::TrackKind::Video);
        state.add_clip_from_file(0, std::path::Path::new("a.mp4"));
        let mut project = state.project().clone();
        project.tracks[0].clips[0].placement = Some(ClipPlacement { x: 0.1, y: 0.1, width: 0.3 });
        project.tracks[0].clips[0].motion.path = Some(engine::MotionPath::new("0.25", "", None));
        state.replace_project(project, None);
        state.select(Some(ClipKey { track: 0, clip: 0 }));
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 225.0));
        // Resting, the picture spans 40 to 160 points; the path shows it 100 points to the right.
        let shown = Pos2::new(200.0, 50.0);
        pass(&ctx, &mut state, area, vec![]);
        pass(&ctx, &mut state, area, vec![egui::Event::PointerMoved(shown)]);
        pass(&ctx, &mut state, area, vec![button(shown, true)]);
        for step in 1..=4 {
            pass(&ctx, &mut state, area, vec![egui::Event::PointerMoved(shown + Vec2::new(10.0 * step as f32, 0.0))]);
        }
        pass(&ctx, &mut state, area, vec![button(shown + Vec2::new(40.0, 0.0), false)]);
        pass(&ctx, &mut state, area, vec![]);
        let placement = state.project().tracks[0].clips[0].placement.expect("placed");
        assert!((placement.x - 0.2).abs() < 1e-4, "the drag of 40 points is all the place moved, the path stays out of it: {placement:?}");
        assert!(close(placement.width, 0.3), "{placement:?}");
    }

    #[test]
    fn the_drawn_path_has_points_for_its_length() {
        assert_eq!(path_point_count(0.0), MIN_PATH_POINTS);
        assert_eq!(path_point_count(2.0), 120);
        assert_eq!(path_point_count(600.0), MAX_PATH_POINTS);
    }

    #[test]
    fn the_frame_lands_on_the_picture() {
        let picture = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(200.0, 100.0));
        let rect = on_screen(PlacedRect { x: 0.5, y: 0.5, width: 0.25, height: 0.5 }, picture);
        assert_eq!(rect, Rect::from_min_size(Pos2::new(110.0, 70.0), Vec2::new(50.0, 50.0)));
    }
}
