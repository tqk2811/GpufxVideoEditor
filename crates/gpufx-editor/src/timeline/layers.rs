//! The layers of the timeline: the blocks drawn over the rows of the flat view, which rows a
//! collapsed group folds away, and the time commands a drag of a block gives. Read from the layer
//! project directly; the rows are those of the flat view, one a layer track, so a block lands on
//! the row of its track. Nothing here knows about egui. See `docs/designs/TimelineRules-vi.md`.

use super::snap::{snap_span, snap_time};
use super::view::Row;
use engine::layer::{LayerId, LayerKind, LayerProject, Track};
use engine::layer_edit::{self, Edge, EditError};
use engine::{Project, Time, TrackRef};

/// A layer as the timeline draws it: its block on the row of its track, in project time.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerBlock {
    pub id: LayerId,
    pub kind: LayerKind,
    /// The row (flat track) of the layer's track.
    pub row: usize,
    pub start: Time,
    pub end: Time,
    /// The group the layer is in, `None` at the top level.
    pub parent: Option<LayerId>,
    /// How many groups the layer is in.
    pub depth: usize,
    /// Only on groups: folded on the timeline.
    pub collapsed: bool,
    /// How many clips the layer holds (0 for a group).
    pub clips: usize,
    /// A top-level layer holding a censor or an adjustment, which then acts on nothing.
    pub no_effect: bool,
    pub name: Option<String>,
}

impl LayerBlock {
    pub fn is_group(&self) -> bool {
        self.kind == LayerKind::Group
    }

    pub fn contains(&self, at: Time) -> bool {
        self.start <= at && at < self.end
    }
}

/// The row of the flat view that shows picture track `index` of `parent`.
pub fn row_of(view: &Project, parent: Option<LayerId>, index: usize) -> Option<usize> {
    view.tracks.iter().position(|track| track.origin.0 == Some(TrackRef::Picture { parent, index }))
}

/// Every layer of `layers` with its block, groups before their layers.
pub fn layer_blocks(layers: &LayerProject, view: &Project) -> Vec<LayerBlock> {
    fn walk(tracks: &[Track], parent: Option<LayerId>, depth: usize, offset: Time, view: &Project, blocks: &mut Vec<LayerBlock>) {
        for (index, track) in tracks.iter().enumerate() {
            let Some(row) = row_of(view, parent, index) else { continue };
            for layer in &track.layers {
                let start = offset.saturating_add(layer.start);
                let end = start.saturating_add(layer.duration);
                let no_effect = parent.is_none() && layer.clips.iter().any(|held| held.clip.is_censor() || held.clip.is_adjustment());
                blocks.push(LayerBlock { id: layer.id, kind: layer.kind, row, start, end, parent, depth, collapsed: layer.collapsed, clips: layer.clips.len(), no_effect, name: layer.name.clone() });
                if layer.is_group() {
                    walk(&layer.tracks, Some(layer.id), depth + 1, start, view, blocks);
                }
            }
        }
    }
    let mut blocks = Vec::new();
    walk(&layers.tracks, None, 0, Time::ZERO, view, &mut blocks);
    blocks
}

/// The block on `row` at `at`, the innermost when several are (none are on one row).
pub fn block_at(blocks: &[LayerBlock], row: usize, at: Time) -> Option<&LayerBlock> {
    blocks.iter().filter(|block| block.row == row && block.contains(at)).max_by_key(|block| block.depth)
}

/// Whether group `id`, or a group it is in, is collapsed.
fn folded_by(layers: &LayerProject, mut id: Option<LayerId>) -> bool {
    while let Some(group) = id {
        let Some(layer) = layer_edit::find_layer(layers, group) else { return false };
        if layer.collapsed {
            return true;
        }
        id = layer_edit::layer_place(layers, group).and_then(|place| place.parent);
    }
    false
}

/// How many groups hold the tracks of `parent`.
pub fn depth_of(layers: &LayerProject, mut parent: Option<LayerId>) -> usize {
    let mut depth = 0;
    while let Some(group) = parent {
        depth += 1;
        parent = layer_edit::layer_place(layers, group).and_then(|place| place.parent);
    }
    depth
}

/// The rows of the view, in the order of the flat tracks: the tracks of a collapsed group fold
/// away, and each row gets its place from the top from the layer tree. Picture tracks come first,
/// the top track on top, and the tracks of a group stand directly below the row of the group's
/// track, its top track first; the sound tracks stand last, in an area of their own at the bottom.
pub fn rows(layers: &LayerProject, view: &Project) -> Vec<Row> {
    let order = row_order(layers, view);
    let mut rank = vec![0; view.tracks.len()];
    for (place, &track) in order.iter().enumerate() {
        rank[track] = place;
    }
    view.tracks
        .iter()
        .enumerate()
        .map(|(t, track)| {
            let folded = match track.origin.0 {
                Some(TrackRef::Picture { parent, .. }) => folded_by(layers, parent),
                _ => false,
            };
            Row { kind: track.kind, folded, rank: rank[t] }
        })
        .collect()
}

/// The flat tracks from the top row down; see [`rows`].
fn row_order(layers: &LayerProject, view: &Project) -> Vec<usize> {
    fn walk(tracks: &[Track], parent: Option<LayerId>, view: &Project, order: &mut Vec<usize>) {
        for index in (0..tracks.len()).rev() {
            if let Some(row) = row_of(view, parent, index) {
                order.push(row);
            }
            for layer in tracks[index].layers.iter().filter(|layer| layer.is_group()) {
                walk(&layer.tracks, Some(layer.id), view, order);
            }
        }
    }
    let mut order = Vec::with_capacity(view.tracks.len());
    walk(&layers.tracks, None, view, &mut order);
    // Tracks the tree does not name (added by a flat edit): pictures above the sound area, top first.
    let is_audio = |t: usize| view.tracks[t].kind == engine::TrackKind::Audio;
    for t in (0..view.tracks.len()).rev() {
        if !order.contains(&t) && !is_audio(t) {
            order.push(t);
        }
    }
    for t in (0..view.tracks.len()).rev() {
        if !order.contains(&t) {
            order.push(t);
        }
    }
    order
}

/// Where the time of `parent` starts on the project (0 for the project).
pub fn parent_start(layers: &LayerProject, mut parent: Option<LayerId>) -> Time {
    let mut start = Time::ZERO;
    while let Some(group) = parent {
        let Some(layer) = layer_edit::find_layer(layers, group) else { break };
        start = start.saturating_add(layer.start);
        parent = layer_edit::layer_place(layers, group).and_then(|place| place.parent);
    }
    start
}

/// The layers inside layer `id`, with itself.
fn ids_within(layers: &LayerProject, id: LayerId) -> Vec<LayerId> {
    fn walk(tracks: &[Track], ids: &mut Vec<LayerId>) {
        for layer in tracks.iter().flat_map(|track| &track.layers) {
            ids.push(layer.id);
            walk(&layer.tracks, ids);
        }
    }
    let mut ids = vec![id];
    if let Some(layer) = layer_edit::find_layer(layers, id) {
        walk(&layer.tracks, &mut ids);
    }
    ids
}

/// The times an edge of layer `id` may snap to: the start, the playhead, the markers, and the
/// edges of every clip and layer not inside `id`. Sorted, without repeats.
pub fn layer_snap_points(layers: &LayerProject, view: &Project, id: LayerId, playhead: Time) -> Vec<Time> {
    let inside = ids_within(layers, id);
    let mut points = vec![Time::ZERO, playhead];
    points.extend(view.markers.iter().map(|marker| marker.at));
    for clip in view.tracks.iter().flat_map(|track| &track.clips) {
        if clip.origin.0.is_some_and(|(layer, _)| inside.contains(&layer)) {
            continue;
        }
        points.push(clip.start);
        points.extend(clip.end());
    }
    for block in layer_blocks(layers, view).iter().filter(|block| !inside.contains(&block.id)) {
        points.push(block.start);
        points.push(block.end);
    }
    points.sort();
    points.dedup();
    points
}

/// The part of a block a drag holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerZone {
    Move,
    Start,
    End,
}

/// How near, in points, an edge of a block must be to trim it rather than move it.
pub const LAYER_EDGE_POINTS: f64 = 6.0;

/// The zone of a block from `left` to `right` at `x` (points).
pub fn layer_zone(x: f64, left: f64, right: f64) -> LayerZone {
    // A narrow block keeps a middle to move it by.
    let edge = LAYER_EDGE_POINTS.min((right - left) / 3.0);
    if x < left + edge {
        LayerZone::Start
    } else if x > right - edge {
        LayerZone::End
    } else {
        LayerZone::Move
    }
}

/// A block being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerDrag {
    pub id: LayerId,
    pub zone: LayerZone,
    /// The time under the press.
    pub press: Time,
    /// The block when the drag began, in project time.
    pub start: Time,
    pub end: Time,
}

impl LayerDrag {
    pub fn new(block: &LayerBlock, zone: LayerZone, press: Time) -> Self {
        Self { id: block.id, zone, press, start: block.start, end: block.end }
    }
}

/// What a drag of a block does, in the time of the parent it lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerCommand {
    /// Puts the layer on track `track` of `parent`, starting at `start` (a time of `parent`).
    Move { id: LayerId, parent: Option<LayerId>, track: usize, start: Time },
    /// Moves edge `edge` of the layer to `at` (a time of its parent).
    Trim { id: LayerId, edge: Edge, at: Time },
}

/// The command of `drag` with the pointer at `pointer` over row `pointer_row`, its edges pulled
/// onto `points` within `tolerance` unless `free`. A row the layer cannot go to (the audio, a
/// track inside the layer itself) keeps it on its own track.
pub fn layer_drag_command(layers: &LayerProject, view: &Project, drag: &LayerDrag, pointer: Time, pointer_row: Option<usize>, points: &[Time], tolerance: Time, free: bool) -> Option<LayerCommand> {
    let place = layer_edit::layer_place(layers, drag.id)?;
    let delta = pointer.saturating_sub(drag.press);
    let snap = |at: Time| if free { at } else { snap_time(points, at, tolerance).unwrap_or(at) };
    match drag.zone {
        LayerZone::Move => {
            let duration = drag.end.saturating_sub(drag.start);
            let mut start = drag.start.saturating_add(delta).max(Time::ZERO);
            if !free {
                if let Some((snapped, _)) = snap_span(points, start, duration, tolerance) {
                    start = snapped.max(Time::ZERO);
                }
            }
            let inside = ids_within(layers, drag.id);
            let (parent, track) = match pointer_row.and_then(|row| view.tracks.get(row)).and_then(|track| track.origin.0) {
                Some(TrackRef::Picture { parent, index }) if parent.is_none_or(|group| !inside.contains(&group)) => (parent, index),
                _ => (place.parent, place.track),
            };
            let base = parent_start(layers, parent);
            Some(LayerCommand::Move { id: drag.id, parent, track, start: start.saturating_sub(base).max(Time::ZERO) })
        }
        LayerZone::Start | LayerZone::End => {
            let (edge, from) = if drag.zone == LayerZone::Start { (Edge::Start, drag.start) } else { (Edge::End, drag.end) };
            let at = snap(from.saturating_add(delta)).max(Time::ZERO);
            let base = parent_start(layers, place.parent);
            Some(LayerCommand::Trim { id: drag.id, edge, at: at.saturating_sub(base) })
        }
    }
}

/// Runs `command` on `layers`.
pub fn apply_layer_command(layers: &LayerProject, command: LayerCommand) -> Result<LayerProject, EditError> {
    match command {
        LayerCommand::Move { id, parent, track, start } => {
            let place = layer_edit::layer_place(layers, id).ok_or(EditError::LayerNotFound { id })?;
            if place.parent == parent {
                return layer_edit::move_layer_time(layers, id, start, Some(track));
            }
            // Into another parent: change the time first where it frees the way, else after.
            layer_edit::move_layer(layers, id, parent, track)
                .and_then(|moved| layer_edit::move_layer_time(&moved, id, start, None))
                .or_else(|first| {
                    let base = parent_start(layers, place.parent);
                    let target = parent_start(layers, parent);
                    let local = start.saturating_add(target).saturating_sub(base).max(Time::ZERO);
                    layer_edit::move_layer_time(layers, id, local, None)
                        .and_then(|timed| layer_edit::move_layer(&timed, id, parent, track))
                        .and_then(|moved| layer_edit::move_layer_time(&moved, id, start, None))
                        .map_err(|_| first)
                })
        }
        LayerCommand::Trim { id, edge, at } => layer_edit::trim_layer(layers, id, edge, at),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::layer::Track;
    use engine::{Output, SUPPORTED_VERSION};

    const SECOND: i64 = 90_000;

    fn clip(source: &str, start: i64, duration: i64) -> engine::Clip {
        crate::editor::new_clip(source, Time::from_ticks(start * SECOND), Time::from_ticks(duration * SECOND))
    }

    fn empty(tracks: usize) -> LayerProject {
        LayerProject { version: SUPPORTED_VERSION, output: Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![Track::default(); tracks], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() }
    }

    /// Video `a` (0-10 s) at the bottom; a group from 2 s holding `b` (2-6 s) above it.
    fn grouped() -> (LayerProject, LayerId, LayerId, LayerId) {
        let (p, a) = layer_edit::add_clip_layer(&empty(2), LayerKind::Video, None, 0, clip("a.mp4", 0, 10), None).unwrap();
        let (p, b) = layer_edit::add_clip_layer(&p, LayerKind::Video, None, 1, clip("b.mp4", 2, 4), None).unwrap();
        let (p, group) = layer_edit::group_layers(&p, &[b]).unwrap();
        (p, a, b, group)
    }

    #[test]
    fn blocks_sit_on_the_row_of_their_track_in_project_time() {
        let (p, a, b, group) = grouped();
        let view = p.view();
        let blocks = layer_blocks(&p, &view);
        let of = |id| blocks.iter().find(|block| block.id == id).unwrap();
        assert_eq!((of(a).start, of(a).end), (Time::ZERO, Time::from_ticks(10 * SECOND)));
        assert_eq!((of(b).start, of(b).end, of(b).depth, of(b).parent), (Time::from_ticks(2 * SECOND), Time::from_ticks(6 * SECOND), 1, Some(group)));
        assert!(of(group).is_group());
        let row = view.tracks[of(b).row].origin.0;
        assert_eq!(row, Some(TrackRef::Picture { parent: Some(group), index: 0 }));
        assert_eq!(block_at(&blocks, of(b).row, Time::from_ticks(3 * SECOND)).map(|block| block.id), Some(b));
    }

    #[test]
    fn the_tracks_of_a_group_stand_below_its_row_and_sound_at_the_bottom() {
        let (mut p, a, b, group) = grouped();
        p.audio_tracks.push(Default::default());
        let view = p.view();
        let blocks = layer_blocks(&p, &view);
        let row = |id| blocks.iter().find(|block| block.id == id).unwrap().row;
        let rows = rows(&p, &view);
        let audio = view.tracks.iter().position(|track| track.kind == engine::TrackKind::Audio).unwrap();
        let rank = |t: usize| rows[t].rank;
        assert_eq!(rank(row(group)), 0, "the group's track is the top track");
        assert_eq!(rank(row(b)), 1, "the group's own track stands directly below it");
        assert_eq!(rank(row(a)), 2);
        assert_eq!(rank(audio), 3, "sound stands at the bottom");
    }

    #[test]
    fn a_collapsed_group_folds_its_rows() {
        let (mut p, _, b, group) = grouped();
        let view = p.view();
        let row_b = layer_blocks(&p, &view).iter().find(|block| block.id == b).unwrap().row;
        assert!(!rows(&p, &view)[row_b].folded);
        layer_edit::walk_mut(&mut p.tracks, group).unwrap().collapsed = true;
        let rows = rows(&p, &p.view());
        assert!(rows[row_b].folded, "the group's track folds");
        assert_eq!(rows.iter().filter(|row| row.folded).count(), 1, "nothing else folds");
    }

    #[test]
    fn a_top_level_adjustment_layer_is_flagged_and_one_in_a_group_is_not() {
        let adjustment = engine::edit::adjustment_clip(Time::ZERO, Time::from_ticks(2 * SECOND));
        let (p, id) = layer_edit::add_clip_layer(&empty(1), LayerKind::Sticker, None, 0, adjustment, None).unwrap();
        assert!(layer_blocks(&p, &p.view()).iter().find(|block| block.id == id).unwrap().no_effect);
        let (p, _) = layer_edit::group_layers(&p, &[id]).unwrap();
        assert!(!layer_blocks(&p, &p.view()).iter().find(|block| block.id == id).unwrap().no_effect);
    }

    #[test]
    fn dragging_a_block_moves_the_layer_with_snapping_and_into_an_open_group() {
        let (p, a, b, group) = grouped();
        let view = p.view();
        let blocks = layer_blocks(&p, &view);
        let block_a = blocks.iter().find(|block| block.id == a).unwrap().clone();
        let drag = LayerDrag::new(&block_a, LayerZone::Move, Time::from_ticks(SECOND));
        let points = layer_snap_points(&p, &view, a, Time::ZERO);
        // 20 s later, near enough to snap nothing; same row.
        let command = layer_drag_command(&p, &view, &drag, Time::from_ticks(21 * SECOND), Some(block_a.row), &points, Time::ZERO, false).unwrap();
        assert_eq!(command, LayerCommand::Move { id: a, parent: None, track: 0, start: Time::from_ticks(20 * SECOND) });
        let moved = apply_layer_command(&p, command).unwrap();
        assert_eq!(layer_edit::find_layer(&moved, a).unwrap().start, Time::from_ticks(20 * SECOND));
        // Onto the group's track, after `b`: the start becomes a time of the group.
        let row_b = blocks.iter().find(|block| block.id == b).unwrap().row;
        let command = layer_drag_command(&p, &view, &drag, Time::from_ticks(11 * SECOND), Some(row_b), &points, Time::ZERO, false).unwrap();
        assert_eq!(command, LayerCommand::Move { id: a, parent: Some(group), track: 0, start: Time::from_ticks(8 * SECOND) });
        let moved = apply_layer_command(&p, command).unwrap();
        assert_eq!(layer_edit::layer_place(&moved, a).unwrap().parent, Some(group));
        // An edge near the playhead snaps onto it.
        let points = layer_snap_points(&p, &view, a, Time::from_ticks(30 * SECOND));
        let command = layer_drag_command(&p, &view, &drag, Time::from_ticks(20 * SECOND + SECOND + SECOND / 10), Some(block_a.row), &points, Time::from_ticks(SECOND / 5), false).unwrap();
        assert_eq!(command, LayerCommand::Move { id: a, parent: None, track: 0, start: Time::from_ticks(20 * SECOND) }, "the end lands on the playhead");
    }

    #[test]
    fn dragging_an_edge_trims_the_layer() {
        let (p, a, _, _) = grouped();
        let view = p.view();
        let block = layer_blocks(&p, &view).into_iter().find(|block| block.id == a).unwrap();
        let drag = LayerDrag::new(&block, LayerZone::End, Time::from_ticks(10 * SECOND));
        let command = layer_drag_command(&p, &view, &drag, Time::from_ticks(7 * SECOND), Some(block.row), &[], Time::ZERO, false).unwrap();
        assert_eq!(command, LayerCommand::Trim { id: a, edge: Edge::End, at: Time::from_ticks(7 * SECOND) });
        let trimmed = apply_layer_command(&p, command).unwrap();
        let layer = layer_edit::find_layer(&trimmed, a).unwrap();
        assert_eq!((layer.duration, layer.clips[0].clip.duration), (Time::from_ticks(7 * SECOND), Time::from_ticks(7 * SECOND)), "a one-clip layer trims its clip");
    }

    #[test]
    fn the_zone_of_a_block_has_two_edges_and_a_middle() {
        assert_eq!(layer_zone(1.0, 0.0, 100.0), LayerZone::Start);
        assert_eq!(layer_zone(50.0, 0.0, 100.0), LayerZone::Move);
        assert_eq!(layer_zone(99.0, 0.0, 100.0), LayerZone::End);
        assert_eq!(layer_zone(5.0, 0.0, 9.0), LayerZone::Move, "a narrow block keeps a middle");
    }
}
