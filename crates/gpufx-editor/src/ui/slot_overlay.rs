//! The placeholders of template slots with no media on the player: a black box with the number of
//! the slot over the frame of its layer (a picture slot is a layer, see
//! `docs/designs/TemplateRules-vi.md`). The engine draws nothing for such a slot (see
//! [`engine::Clip::is_empty_slot`]), so an export leaves it out; the box is only drawn here.

use crate::editor::{tracked_layer_corners, EditorState};
use crate::i18n::Message;
use egui::{Align2, Color32, FontId, Pos2, Rect, Shape, Stroke};
use engine::layer::{LayerProject, Track};
use engine::{Project, SlotKind, Time};

const FILL: Color32 = Color32::from_rgb(0, 0, 0);
const LINE: Color32 = Color32::from_rgb(150, 150, 150);

/// The empty picture slots shown at `t`, bottom track first: the number of each and the corners of
/// the frame of its layer on the output (0..1), through its groups, at `t`.
pub fn placeholders(project: &Project, t: Time) -> Vec<(u32, [[f64; 2]; 4])> {
    // Drawing only: a view whose layers cannot be had shows no placeholder (saving it reports why).
    project.layer_project().map(|layers| layer_placeholders(&layers, t)).unwrap_or_default()
}

/// [`placeholders`] of the layer project itself.
pub fn layer_placeholders(project: &LayerProject, t: Time) -> Vec<(u32, [[f64; 2]; 4])> {
    fn collect(project: &LayerProject, tracks: &[Track], t: Time, offset: Time, out: &mut Vec<(u32, [[f64; 2]; 4])>) {
        for track in tracks.iter().filter(|track| !track.hidden) {
            for layer in &track.layers {
                let start = offset.saturating_add(layer.start);
                if t < start || t >= start.saturating_add(layer.duration) {
                    continue;
                }
                if layer.is_group() {
                    collect(project, &layer.tracks, t, start, out);
                    continue;
                }
                let Some(slot) = layer.slot.as_ref().filter(|slot| !matches!(slot.kind, SlotKind::Text | SlotKind::Audio)) else { continue };
                if !layer.clips.iter().all(|held| held.clip.source.is_empty()) {
                    continue;
                }
                // As the picture shows it: a follow or lock of the layer or its groups moves it.
                // An empty slot has no picture to measure: its frame is the one set by hand.
                if let Some(corners) = tracked_layer_corners(project, layer.id, t, false, &engine::layer_render::SourceAspects::default()) {
                    out.push((slot.index, corners));
                }
            }
        }
    }
    let mut out = Vec::new();
    collect(project, &project.tracks, t, Time::ZERO, &mut out);
    out
}

/// The smallest upright box around `corners`: left, top, right, bottom.
pub fn bounds(corners: &[[f64; 2]; 4]) -> [f64; 4] {
    let xs = corners.map(|c| c[0]);
    let ys = corners.map(|c| c[1]);
    let min = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
    let max = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
    [min(xs), min(ys), max(xs), max(ys)]
}

/// Draws the placeholders over `picture`, the frame on the screen.
pub(super) fn show(ui: &egui::Ui, state: &EditorState, picture: Rect) {
    if picture.width() < 1.0 || picture.height() < 1.0 {
        return;
    }
    paint(ui, state.project(), state.playhead(), picture, state.language());
}

/// Draws the placeholders of `project` at `t` over `picture`, the frame on the screen.
pub(super) fn paint(ui: &egui::Ui, project: &Project, t: Time, picture: Rect, language: crate::i18n::Language) {
    let shown = placeholders(project, t);
    if shown.is_empty() {
        return;
    }
    let painter = ui.painter_at(picture);
    let on_screen = |p: [f64; 2]| Pos2::new(picture.min.x + p[0] as f32 * picture.width(), picture.min.y + p[1] as f32 * picture.height());
    for (index, corners) in shown {
        let points: Vec<Pos2> = corners.iter().map(|c| on_screen(*c)).collect();
        painter.add(Shape::convex_polygon(points.clone(), FILL, Stroke::new(1.5, LINE)));
        let [left, top, right, bottom] = bounds(&corners);
        let area = Rect::from_min_max(on_screen([left, top]), on_screen([right, bottom]));
        let size = (area.height().min(area.width()) * 0.25).clamp(10.0, 72.0);
        let center = area.center();
        painter.text(center, Align2::CENTER_CENTER, index.to_string(), FontId::proportional(size), Color32::WHITE);
        let label = language.t(Message::SlotPlaceholder(index));
        painter.text(Pos2::new(center.x, center.y + size * 0.8), Align2::CENTER_TOP, label, FontId::proportional((size * 0.35).max(10.0)), LINE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ClipSlot;

    fn project() -> Project {
        let mut project = Project::from_flat_json(r#"{"version":1,"output":{"width":1080,"height":1920,"frame_rate":{"num":30,"den":1}},"tracks":[{"clips":[{"source":"","start":0,"source_in":0,"duration":90000},{"source":"a.mp4","start":90000,"source_in":0,"duration":90000}]}]}"#).unwrap();
        project.tracks[0].clips[0].slot = Some(ClipSlot { index: 4, kind: SlotKind::Video, label_key: None });
        project.tracks[0].clips[1].slot = Some(ClipSlot { index: 5, kind: SlotKind::Video, label_key: None });
        project.layered()
    }

    fn close(a: [f64; 4], b: [f64; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-9)
    }

    #[test]
    fn an_empty_slot_shows_its_number_over_the_frame_while_it_lasts() {
        let project = project();
        let shown = placeholders(&project, Time::from_ticks(1000));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, 4);
        assert!(close(bounds(&shown[0].1), [0.0, 0.0, 1.0, 1.0]), "a frame as large as the output: {:?}", shown[0].1);
        assert!(placeholders(&project, Time::from_ticks(100_000)).is_empty(), "a filled slot has no placeholder");
        let hidden = project.with_layers_changed(|layers| {
            layers.tracks[0].hidden = true;
            Ok(())
        }).expect("layers behind").unwrap();
        assert!(placeholders(&hidden, Time::from_ticks(1000)).is_empty());
    }

    #[test]
    fn the_placeholder_is_the_frame_of_the_slot_layer() {
        let mut layers = project().layer_project().unwrap().into_owned();
        let layer = &mut layers.tracks[0].layers[0];
        layer.frame.width = 0.5;
        layer.frame.aspect = Some(1.0);
        layer.motion.x = 0.25;
        let [left, top, right, bottom] = bounds(&layer_placeholders(&layers, Time::ZERO)[0].1);
        // Half the output wide, square in pixels, centred at x 0.25.
        let height = 0.5 * 1080.0 / 1920.0;
        assert!(close([left, top, right, bottom], [0.0, 0.5 - height / 2.0, 0.5, 0.5 + height / 2.0]), "{:?}", [left, top, right, bottom]);
    }
}
