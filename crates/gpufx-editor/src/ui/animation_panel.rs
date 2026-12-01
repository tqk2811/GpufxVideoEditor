//! The Animations tab of the left panel: the in, out and loop animations offered for the selected
//! clip, as a grid of tiles. A click applies the tile to that group of the clip through
//! [`EditorState::live_animation`], as the inspector's cards change it.
//!
//! A tile under the pointer plays its animation on a sample picture, looping. The animations are
//! curves of shift, scale, turn and opacity the engine evaluates on the CPU
//! ([`engine::preset_pose`]), so the preview is drawn here with egui, frame by frame, instead of
//! being rendered on the GPU. What a pack adds as a shader effect on top of its curve is not shown.

use super::animation_inspector::{apply_choice, group_label, Choice};
use super::theme;
use crate::clip_animation_library::AnimatedClipKind;
use crate::editor::{AnimationTab, EditorState};
use crate::i18n::Message;
use crate::layout::grid_columns;
use crate::text_clip::{animation_of, presets_of};
use engine::{AnimationGroup, AnimationPose};
use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

const TILE_MIN: f32 = 84.0;
const TILE_GAP: f32 = 8.0;
const TILE_CAPTION: f32 = 20.0;
const THUMB_RATIO: f32 = 0.75;
/// How long an in or out preview rests on its last pose before it plays again, in seconds.
const PREVIEW_REST: f64 = 0.6;
/// The progress a tile not under the pointer is drawn at.
const STILL_PROGRESS: f64 = 0.5;

/// One tile of the grid.
struct Tile {
    /// What a clip stores for it; empty for None.
    preset: String,
    name: String,
    /// The pack it comes from, for its hover text.
    pack: Option<String>,
    choice: Choice,
    /// How long one run of the animation lasts, in seconds.
    seconds: f64,
}

/// The tiles of `group` for a clip of `kind`: None, the built-in presets, then those of the packs.
fn tiles(state: &EditorState, group: AnimationGroup, kind: AnimatedClipKind) -> Vec<Tile> {
    let language = state.language();
    let code = language.code();
    let mut tiles = vec![Tile { preset: String::new(), name: language.t(Message::AnimationNone), pack: None, choice: Choice::None, seconds: 0.0 }];
    // A preset that moves the characters one by one is only for text.
    for id in presets_of(group).into_iter().filter(|id| kind == AnimatedClipKind::Text || !engine::preset_is_per_unit(group, id)) {
        let seconds = engine::find_preset(group, id).map_or(0.5, |preset| crate::timecode::to_seconds(preset.default_duration));
        tiles.push(Tile { preset: id.to_owned(), name: language.t(Message::AnimationPreset(id)), pack: None, choice: Choice::BuiltIn(id), seconds });
    }
    for (pack, animation) in state.clip_animation_library.offered(group, kind) {
        tiles.push(Tile {
            preset: animation.reference.clone(),
            name: animation.display_name(code).to_owned(),
            pack: Some(pack.display_name(code).to_owned()),
            choice: Choice::Pack(animation.reference.clone(), animation.default_duration),
            seconds: crate::timecode::to_seconds(animation.default_duration),
        });
    }
    tiles
}

/// Whether `tile` matches the search `query` (lower case): None always does.
fn matches(tile: &Tile, query: &str) -> bool {
    query.is_empty() || tile.preset.is_empty() || tile.name.to_lowercase().contains(query) || tile.pack.as_ref().is_some_and(|pack| pack.to_lowercase().contains(query))
}

/// How far the preview of `group` lasting `seconds` has played `elapsed` seconds after the
/// pointer came: in and out play then rest, loop goes round.
fn preview_progress(group: AnimationGroup, seconds: f64, elapsed: f64) -> f64 {
    let seconds = seconds.max(0.05);
    match group {
        AnimationGroup::Repeat => elapsed / seconds,
        _ => (elapsed.rem_euclid(seconds + PREVIEW_REST) / seconds).min(1.0),
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut EditorState) {
    let language = state.language();
    let selected = state.selection().and_then(|key| state.project().tracks.get(key.track)?.clips.get(key.clip).cloned());
    let may_apply = super::inspector::selection_takes_effects(state);
    let kind = selected.as_ref().map_or(AnimatedClipKind::Video, AnimatedClipKind::of);
    let labelled: Vec<(AnimationTab, String)> = AnimationTab::ALL.iter().map(|&tab| (tab, language.t(group_label(tab.group())))).collect();
    if let Some(tab) = super::inspector::tab_row(ui, &labelled, state.ui.animation_tab, 13.0, true) {
        state.ui.animation_tab = tab;
    }
    ui.add_space(6.0);
    ui.add(egui::TextEdit::singleline(&mut state.ui.animation_search).hint_text(language.t(Message::SearchAnimations)).desired_width(f32::INFINITY));
    if !may_apply {
        ui.add(egui::Label::new(egui::RichText::new(language.t(Message::AnimationsBrowseOnly)).color(theme::text_dim())).wrap());
    }
    ui.add_space(6.0);
    let group = state.ui.animation_tab.group();
    let query = state.ui.animation_search.trim().to_lowercase();
    let tiles: Vec<Tile> = tiles(state, group, kind).into_iter().filter(|tile| matches(tile, &query)).collect();
    let current = selected.as_ref().and_then(|clip| animation_of(&clip.animation, group)).map(|value| value.preset.clone()).unwrap_or_default();
    let now = ui.input(|input| input.time);
    let hover = state.ui.animation_hover.clone();
    let mut hovered: Option<String> = None;
    let mut clicked: Option<Choice> = None;
    egui::ScrollArea::vertical().id_salt("animation-tiles").auto_shrink([false, false]).show(ui, |ui| {
        let width = ui.available_width();
        let columns = grid_columns(width, TILE_MIN, TILE_GAP);
        let side = ((width - TILE_GAP * (columns as f32 - 1.0)) / columns as f32).max(1.0);
        let size = Vec2::new(side, side * THUMB_RATIO + TILE_CAPTION);
        ui.spacing_mut().item_spacing = Vec2::splat(TILE_GAP);
        for row in tiles.chunks(columns) {
            ui.horizontal(|ui| {
                for tile in row {
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    let on = response.hovered();
                    let elapsed = hover.as_ref().filter(|(key, _)| on && *key == tile.preset).map(|(_, since)| now - since);
                    paint_tile(ui, rect, tile, group, tile.preset == current, on, elapsed);
                    let response = match &tile.pack {
                        Some(pack) => response.on_hover_text(format!("{pack}: {}", tile.name)),
                        None => response,
                    };
                    if on {
                        hovered = Some(tile.preset.clone());
                    }
                    if response.clicked() && may_apply {
                        clicked = Some(tile.choice.clone());
                    }
                }
            });
        }
    });
    state.ui.animation_hover = match hovered {
        Some(key) => {
            ui.ctx().request_repaint();
            match hover {
                Some((before, since)) if before == key => Some((before, since)),
                _ => Some((key, now)),
            }
        }
        None => None,
    };
    if let (Some(choice), Some(clip)) = (clicked, selected) {
        let next = apply_choice(&clip.animation, group, choice);
        if next != clip.animation {
            state.live_animation(next);
        }
    }
}

/// One tile: the sample picture in the pose of the animation, the name under it.
fn paint_tile(ui: &egui::Ui, rect: Rect, tile: &Tile, group: AnimationGroup, applied: bool, hovered: bool, elapsed: Option<f64>) {
    let painter = ui.painter_at(rect);
    let thumb = Rect::from_min_size(rect.min, Vec2::new(rect.width(), rect.height() - TILE_CAPTION));
    painter.rect_filled(thumb, CornerRadius::same(theme::CONTROL_RADIUS), theme::thumb_bg());
    if tile.preset.is_empty() {
        // None: a slashed circle.
        let radius = thumb.height() * 0.22;
        let stroke = Stroke::new(1.5, theme::text_dim());
        painter.circle_stroke(thumb.center(), radius, stroke);
        let d = Vec2::splat(radius * std::f32::consts::FRAC_1_SQRT_2);
        painter.line_segment([thumb.center() - d, thumb.center() + d], stroke);
    } else {
        let progress = elapsed.map_or(STILL_PROGRESS, |elapsed| preview_progress(group, tile.seconds, elapsed));
        let pose = engine::preset_pose(group, &tile.preset, progress).unwrap_or(AnimationPose::IDENTITY);
        paint_sample(&ui.painter_at(thumb.shrink(1.0)), thumb, pose);
    }
    let outline = if applied {
        Stroke::new(2.0, theme::accent())
    } else if hovered {
        Stroke::new(1.0, theme::text_dim())
    } else {
        Stroke::new(1.0, theme::border())
    };
    painter.rect_stroke(thumb, CornerRadius::same(theme::CONTROL_RADIUS), outline, StrokeKind::Inside);
    let colour = if applied { theme::accent_text() } else { theme::text() };
    let caption = egui::pos2(rect.center().x, thumb.bottom() + TILE_CAPTION / 2.0);
    let galley = painter.layout_no_wrap(tile.name.clone(), FontId::proportional(12.0), colour);
    let galley = if galley.size().x > rect.width() {
        let mut job = egui::text::LayoutJob::simple_singleline(tile.name.clone(), FontId::proportional(12.0), colour);
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
        painter.layout_job(job)
    } else {
        galley
    };
    painter.galley(caption - galley.size() / 2.0, galley, colour);
}

/// The sample picture, a card with a sun on it, in `pose` inside a frame at `frame`.
fn paint_sample(painter: &egui::Painter, frame: Rect, pose: AnimationPose) {
    let opacity = pose.opacity.clamp(0.0, 1.0) as f32;
    if opacity <= 0.0 {
        return;
    }
    let centre = frame.center() + Vec2::new(pose.dx as f32 * frame.width(), pose.dy as f32 * frame.height());
    let (sx, sy) = ((pose.scale * pose.scale_x) as f32, (pose.scale * pose.scale_y) as f32);
    let (sin, cos) = (pose.rotation as f32).to_radians().sin_cos();
    let half = Vec2::new(frame.width() * 0.3, frame.height() * 0.3);
    // A point of the card, -1 to 1 across it, where the pose puts it.
    let place = |x: f32, y: f32| {
        let (px, py) = (x * half.x * sx, y * half.y * sy);
        centre + Vec2::new(px * cos - py * sin, px * sin + py * cos)
    };
    let fade = |colour: Color32| colour.gamma_multiply(opacity);
    let mut mesh = egui::Mesh::default();
    let corners = [(-1.0, -1.0, theme::accent()), (1.0, -1.0, theme::accent()), (1.0, 1.0, theme::accent_soft()), (-1.0, 1.0, theme::accent_soft())];
    for (x, y, colour) in corners {
        mesh.colored_vertex(place(x, y), fade(colour));
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
    let sun: Pos2 = place(0.45, -0.4);
    painter.circle_filled(sun, half.y * 0.28 * sx.abs().min(sy.abs()).max(0.0), fade(Color32::from_rgb(255, 224, 120)));
    let hill = vec![place(-1.0, 1.0), place(-0.2, 0.05), place(0.5, 1.0)];
    painter.add(egui::Shape::convex_polygon(hill, fade(theme::on_accent()), Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_in_preview_plays_then_rests_and_a_loop_goes_round() {
        assert_eq!(preview_progress(AnimationGroup::Enter, 1.0, 0.5), 0.5);
        assert_eq!(preview_progress(AnimationGroup::Enter, 1.0, 1.3), 1.0, "resting");
        assert!((preview_progress(AnimationGroup::Exit, 1.0, 1.0 + PREVIEW_REST + 0.25) - 0.25).abs() < 1e-9, "plays again");
        assert_eq!(preview_progress(AnimationGroup::Repeat, 0.5, 1.25), 2.5);
    }

    #[test]
    fn a_search_keeps_none_and_the_names_that_match() {
        let tile = |preset: &str, name: &str| Tile { preset: preset.to_owned(), name: name.to_owned(), pack: None, choice: Choice::None, seconds: 0.5 };
        assert!(matches(&tile("", "None"), "zoom"));
        assert!(matches(&tile("zoom", "Zoom in"), "zoom"));
        assert!(!matches(&tile("fade", "Fade"), "zoom"));
    }
}
