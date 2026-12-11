//! The placeholders of template slots with no media on the player: a black box with the number of
//! the slot where its clip sits. The engine draws nothing for such a slot (see
//! [`engine::Clip::is_empty_slot`]), so an export leaves it out; the box is only drawn here.

use crate::editor::EditorState;
use crate::i18n::Message;
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};
use engine::{PlacedRect, Project, Time};

const FILL: Color32 = Color32::from_rgb(0, 0, 0);
const LINE: Color32 = Color32::from_rgb(150, 150, 150);

/// The empty slots shown at `t`, bottom track first: the number of each and where its box sits, in
/// parts of the frame. The box keeps the clip's resting place and the shape the slot was made with.
pub fn placeholders(project: &Project, t: Time) -> Vec<(u32, PlacedRect)> {
    let output_aspect = project.output_aspect();
    project
        .tracks
        .iter()
        .filter(|track| track.kind.shows_picture() && !track.hidden)
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.is_empty_slot() && clip.start <= t && t < clip.start.saturating_add(clip.duration))
        .filter_map(|clip| {
            let slot = clip.slot.as_ref()?;
            Some((slot.index, PlacedRect::of(clip.placement, output_aspect, slot.aspect.unwrap_or(output_aspect))))
        })
        .collect()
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
    for (index, rect) in shown {
        let min = picture.min + Vec2::new(rect.x as f32 * picture.width(), rect.y as f32 * picture.height());
        let area = Rect::from_min_size(min, Vec2::new(rect.width as f32 * picture.width(), rect.height as f32 * picture.height()));
        painter.rect_filled(area, CornerRadius::ZERO, FILL);
        painter.rect_stroke(area.shrink(1.0), CornerRadius::ZERO, Stroke::new(1.5, LINE), StrokeKind::Inside);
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
    use engine::{ClipSlot, SlotKind};

    fn project() -> Project {
        let mut project: Project = serde_json::from_str(r#"{"version":1,"output":{"width":1080,"height":1920,"frame_rate":{"num":30,"den":1}},"tracks":[{"clips":[{"source":"","start":0,"source_in":0,"duration":90000},{"source":"a.mp4","start":90000,"source_in":0,"duration":90000}]}]}"#).unwrap();
        project.tracks[0].clips[0].slot = Some(ClipSlot { index: 4, kind: SlotKind::Video, label_key: None, aspect: Some(1080.0 / 1920.0) });
        project.tracks[0].clips[1].slot = Some(ClipSlot { index: 5, kind: SlotKind::Video, label_key: None, aspect: None });
        project
    }

    #[test]
    fn an_empty_slot_shows_its_number_over_the_frame_while_it_lasts() {
        let project = project();
        let shown = placeholders(&project, Time::from_ticks(1000));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, 4);
        assert!(shown[0].1.fills_frame(1080, 1920), "the shape of the frame fills it: {:?}", shown[0].1);
        assert!(placeholders(&project, Time::from_ticks(100_000)).is_empty(), "a filled slot has no placeholder");
        let mut hidden = project.clone();
        hidden.tracks[0].hidden = true;
        assert!(placeholders(&hidden, Time::from_ticks(1000)).is_empty());
    }

    #[test]
    fn a_wide_slot_sits_in_the_middle_of_a_tall_frame() {
        let mut project = project();
        project.tracks[0].clips[0].slot.as_mut().unwrap().aspect = Some(16.0 / 9.0);
        let (_, rect) = placeholders(&project, Time::ZERO)[0];
        assert!((rect.width - 1.0).abs() < 1e-9 && rect.height < 0.5 && (rect.y + rect.height / 2.0 - 0.5).abs() < 1e-9, "{rect:?}");
    }
}
