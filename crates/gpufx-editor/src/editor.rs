//! Editor state without a window: the project history, the selection and the status line. The UI
//! calls these methods and draws the result; every timeline change goes through an engine command.

use crate::export::{EncoderOption, ExportOutcome, ExportProgress};
use crate::i18n::{ClipAction, ClipEdge, Language, Message, StreamKind, TrackLabel};
use crate::media::{choose_track, item_from_probe, MediaItem, MediaLibrary, TrackChoice};
use crate::package_import::InstalledPackage;
use crate::packages::{Catalog, PackageKind, PickerState};
use crate::project_lock::ProjectLock;
use crate::playback::plan::{start_time, TransportCommand};
use crate::timeline::drag::{begin_drag, clamp_source_in, clamp_trim, drag_command, ClipDrag, DragKind, EditCommand};
use crate::timeline::hit::{ClipHit, TransitionKey};
use crate::timeline::snap::{marker_drag_points, scrub_points, snap_command, snap_onto_track, snap_points, snap_span, snap_time, snap_tolerance, trim_snap_points, Snapped};
use crate::timeline::view::TimelineView;
use crate::asset_install::InstalledAudioPack;
use crate::audio_library::AudioLibrary;
use crate::clip_animation_install::InstalledClipAnimationPack;
use crate::clip_animation_library::ClipAnimationLibrary;
use crate::subtitle_style_install::SubtitleLayout;
use crate::text_shapes::available_families;
use crate::subtitle_track::{cue_spans, track_srt, CueNote, WordCue, DEFAULT_SUBTITLE_LAYOUT};
use crate::text_style_library::{subtitle_placement, LibraryTextStyle, TextStyleLibrary};
use crate::sticker_install::InstalledStickerPack;
use crate::sticker_library::StickerLibrary;
use crate::font_install::InstalledFontPack;
use crate::font_library::FontLibrary;
use crate::effect_previews::PreviewManager;
use crate::visuals::{ClipVisuals, SourceView};
use crate::text_shapes::TextShapes;
use crate::text_clip::{default_text, natural_placement, rescaled_placement};
use crate::beats::{BeatDetector, BeatStatus};
use engine::{
    keyframe_neighbors, keyframe_tolerance, nearest_keyframe_inside, sample_keyframes, Keyframe, remove_keyframe, set_effect_params_at, set_keyframe, set_motion_value, ClipPlacement, ClipProperty, Easing, KeyframeTarget, PlacedRect,
    add_effect, add_track, add_transition_report, audio_sample_count, clip_at, delete_clip, nearest_free_start, remove_effect, remove_transition, set_effect_params, set_fades, set_gain, set_muted, set_placement, set_speed,
    add_text_clip, set_text, TextContent, set_transition_params, split_clip, trim_end, trim_source_in, trim_start, AudioOutput, Clip, ClipKey, EditError, Effect, FrameRate, Output, Project, Time, TrackKind, Transition, SUPPORTED_VERSION,
};
use d3d12_backend::{MediaProbe, ProjectPaths};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

mod layers;
pub use layers::{acts_on_nothing, ancestry, anchor_point, clip_picture_corners, content_corners, tracked_layer_corners, tracked_layer_place, in_frame_axes, layer_corners, layer_start, moved_position, panned, parent_frame_aspect, scaled_by_grip, sized_by_hand, takes_auto_size, turned_by_handle, turned_in_parent, wheel_zoomed, with_content_value
 as content_with_value, with_layer_value as layers_with_value, WHEEL_ZOOM_STEP};

#[path = "editor_layers.rs"]
mod timeline_layers;

const UNDO_DEPTH: usize = 200;
/// The reports of finished tracker runs kept for an agent that asks later.
pub const MAX_TRACK_REPORTS: usize = 64;
/// The project file of [`EditorState::font_paths`]: a font pack is found in the package roots only.
pub const FONT_PATHS_FILE: &str = "fonts.json";

/// Length given to a clip whose file states none, and to a clip added without a probe.
pub const DEFAULT_CLIP_DURATION: Time = Time::from_ticks(900_000);
/// How long a new clip of a still image runs; its end can be dragged out as far as wanted.
pub const DEFAULT_IMAGE_DURATION: Time = Time::from_ticks(5 * engine::TICKS_PER_SECOND);
/// How much of the frame width a new sticker takes.
const STICKER_WIDTH: f64 = 0.25;
/// Width of a picture of the library dropped on the player, as a fraction of the frame width.
const DROPPED_IMAGE_WIDTH: f64 = 0.5;
/// Length given to a new transition, until the inspector changes it.
pub const DEFAULT_TRANSITION_DURATION: Time = Time::from_ticks(90_000);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Idle,
    Info(Message),
    /// The edit was made, but it also undid something the user had set; shown in a colour that
    /// stands out.
    Warning(Message),
    Refused(Message),
    Error(Message),
}

pub struct EditorState {
    history: crate::layer_doc::DocHistory,
    selection: Option<ClipKey>,
    /// The selected transition. A clip selection wins over it, so setting one drops the other.
    transition_selection: Option<TransitionKey>,
    playhead: Time,
    status: Status,
    /// Counts the changes of the project; equal values mean an equal project.
    revision: u64,
    /// The revision of the last change audio must hear.
    audio_revision: u64,
    /// The file the project was last saved to or opened from.
    project_file: Option<PathBuf>,
    /// The revision that is on disk.
    saved_revision: u64,
    /// Counts the projects opened or started, so work begun for one is not applied to the next.
    project_generation: u64,
    preview_error: Option<String>,
    /// Why the preview of a live edit shows the committed layers instead (set while it does).
    layers_fault: RefCell<Option<String>>,
    playing: bool,
    transport: Vec<TransportCommand>,
    /// Where a held ruler press last sought to, so holding it does not seek every frame.
    scrub_target: Option<Time>,
    playback_message: Option<String>,
    silence_ms: u64,
    /// Why playback runs without sound; stays until a device opens.
    no_sound: Option<String>,
    pub view: TimelineView,
    pub drag: Option<ClipDrag>,
    /// The name of the file a background load is reading.
    loading: Option<String>,
    pub catalog: Catalog,
    /// The audio packs installed on this machine.
    pub audio_library: AudioLibrary,
    pub sticker_library: StickerLibrary,
    /// The font packs installed on this machine.
    pub font_library: FontLibrary,
    /// Where a font of a font pack is, found as the compositor finds it, so the editor measures and
    /// warns about the same file the preview and the export draw with; the library only lists them.
    pub font_paths: ProjectPaths,
    /// The clip animation packs installed on this machine.
    pub clip_animation_library: ClipAnimationLibrary,
    /// The text and subtitle style packs installed on this machine.
    pub text_style_library: TextStyleLibrary,
    /// The audio filter packs installed on this machine.
    pub audio_filter_library: crate::audio_filter_library::AudioFilterLibrary,
    /// The transition list of the left panel.
    pub picker: PickerState,
    /// The effect list of the clip inspector's Effects tab.
    pub effect_picker: PickerState,
    pub encoders: Vec<EncoderOption>,
    pub encoder: usize,
    /// The running export, which turns editing, playback and scrubbing off.
    export: Option<ExportProgress>,
    /// A control being dragged; see [`LiveEdit`].
    live: Option<LiveEdit>,
    /// Escape or a lost window focus dropped a held control: it keeps reporting the pointer, so
    /// its changes are ignored until the button is released.
    hold_cancelled: bool,
    /// What this session imported and what the open project uses.
    pub library: MediaLibrary,
    /// The last export an agent started, which it can ask about later.
    agent_export: Option<AgentExport>,
    agent_job_count: u64,
    /// Keeps other processes off the project file while it is open here.
    project_lock: Option<ProjectLock>,
    pub ui: UiState,
    /// Thumbnails and level bars; drawn from `&self`, so behind a cell.
    pub visuals: RefCell<ClipVisuals>,
    /// Previews of the effect packages; asked for while drawing, so behind a cell.
    pub previews: RefCell<PreviewManager>,
    /// The moving pictures of hovered animated stickers; asked for while drawing, so behind a cell.
    pub sticker_motion: RefCell<crate::sticker_motion::StickerMotion>,
    /// The shapes of the pictures of text clips; asked for while drawing, so behind a cell.
    pub text_shapes: RefCell<TextShapes>,
    language: Language,
    /// Beat detection of source files, in the background.
    pub beats: BeatDetector,
    /// Detections the user started from a clip, whose beats go to the clip's source when they are
    /// ready; at most one per source.
    beat_requests: Vec<BeatRequest>,
    /// Scene cut detection of video files, in the background.
    pub scenes: crate::scenes::SceneDetector,
    /// The detection the user started from a clip, applied to it when ready; one at a time.
    scene_request: Option<SceneRequest>,
    /// Object tracker runs in the background; the samples of a finished one are written as one
    /// undo step by [`Self::poll_tracking`].
    pub tracking: crate::tracking::TrackRunner,
    /// Automatic face censor jobs in the background; a finished one writes its censor regions as one
    /// undo step in [`Self::poll_face_censor`].
    pub faces: crate::face_censor::FaceCensorJobs,
    /// What finished runs did, by job id; the last [`MAX_TRACK_REPORTS`].
    pub track_reports: std::collections::BTreeMap<u64, crate::tracking::RunReport>,
    /// The tracker job started last.
    pub last_track_job: Option<u64>,
    /// Backward runs waiting for a forward run of the same track to end, by the forward job
    /// (see [`Self::start_tracking_both`]).
    track_chain: Vec<ChainedRun>,
    /// The backward job each forward job of [`Self::start_tracking_both`] went on with.
    pub chained_track_jobs: std::collections::BTreeMap<u64, u64>,
    /// The forward jobs of [`Self::start_tracking_both`] whose backward run could not start
    /// because the sample both start from changed or went meanwhile; the last few.
    pub chained_track_stale: std::collections::BTreeSet<u64>,
    /// The snap points of the drag or press going on, built once rather than every frame.
    snap_cache: RefCell<Option<SnapCache>>,
    /// Clips added to the selection with Ctrl + click, besides [`Self::selection`]. Only "Paste
    /// attributes" acts on them; any edit or a plain click drops them, since clip keys move.
    extra_selection: Vec<ClipKey>,
    /// What "Copy attributes" took last.
    copied_attributes: Option<crate::clip_attrs::CopiedAttributes>,
    /// The layers selected by their blocks on the timeline; see `editor_layers.rs`. Layer ids
    /// last across edits, so an edit keeps them, unlike clip keys.
    layer_selection: Vec<engine::layer::LayerId>,
    /// A layer block being dragged on the timeline.
    pub layer_drag: Option<crate::timeline::layers::LayerDrag>,
}

/// A backward tracker run that starts once forward job `after` has ended.
#[derive(Debug, Clone)]
struct ChainedRun {
    after: u64,
    decode_path: PathBuf,
    track_id: u32,
    /// The source time of the sample both runs start from.
    from: Time,
    rotation: bool,
    mode: crate::tracking::TrackMode,
}

/// What a set of snap points was built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapPurpose {
    Move(ClipKey),
    Trim(ClipKey),
    Scrub,
    /// A drag of this marker, whose own place is no point.
    Marker(usize),
}

/// Snap points built for `purpose` while the project had revision `revision` (for a marker drag,
/// the revision at its press, as its live moves change the revision but not what it snaps to) and
/// the playhead was at `playhead` (`None` when the points leave it out).
struct SnapCache {
    purpose: SnapPurpose,
    revision: u64,
    playhead: Option<Time>,
    points: std::rc::Rc<[Time]>,
}

/// A marker held on the ruler: it moves once the pointer has gone a few points from the press, and a
/// press that never moved is a click, which brings the playhead to it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkerDrag {
    pub marker: usize,
    pub press_x: f32,
    pub moved: bool,
    /// The revision when the press began: the snap points of the drag are built once for it.
    pub revision: u64,
}

/// A scene detection started on clip `key`, as it was then; the result is applied only while the
/// clip is still the same.
#[derive(Debug, Clone, PartialEq)]
struct SceneRequest {
    key: ClipKey,
    clip: Clip,
    range: crate::scenes::SceneRange,
    markers_only: bool,
}

/// A detection started for the beats of `source`, resolved to `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BeatRequest {
    source: String,
    path: PathBuf,
}

/// The tempo of beats as the panel and the status line write it: up to two decimals, without
/// trailing zeros.
pub fn tempo_text(tempo: f64) -> String {
    let text = format!("{tempo:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// An export started by an agent. `outcome` stays `None` while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentExport {
    pub job: u64,
    pub out: PathBuf,
    pub outcome: Option<ExportOutcome>,
    /// The template slots with no media the export leaves out, read from the project it started
    /// with.
    pub empty_slots: Vec<crate::export::EmptySlot>,
}

/// One held control: the project shows `shown` while `history` stays where it was, and the release
/// makes it one undo step.
struct LiveEdit {
    shown: Project,
    /// Whether the project was clean when the drag began.
    was_clean: bool,
}

/// `project` with clip `key` given `placement` first, when there is one (see
/// [`EditorState::needed_placement`]).
fn placed(project: &Project, key: ClipKey, placement: Option<engine::ClipPlacement>) -> Result<Project, EditError> {
    match placement {
        Some(placement) => set_placement(project, key, Some(placement)),
        None => Ok(project.clone()),
    }
}

/// The command that lays out the clips of sound row `key.track` of the view from clip `key.clip`
/// on `beats`, a cut every `every` beats, on the sound track alone
/// ([`engine::layer_edit::change_audio_clip_flat`]): a sound track holds no layers, and the
/// command sees only its clips.
pub(crate) fn audio_beats_command(view: &Project, key: ClipKey, beats: Vec<Time>, every: usize) -> Result<impl FnOnce(&engine::layer::LayerProject) -> Result<engine::layer::LayerProject, engine::layer_edit::EditError>, EditError> {
    let track = view.tracks.get(key.track).ok_or(EditError::TrackNotFound { track: key.track })?;
    let Some(engine::TrackRef::Audio(index)) = track.origin.0 else {
        return Err(EditError::TrackNotFound { track: key.track });
    };
    let audio = engine::layer_edit::AudioClipKey { track: index, clip: key.clip };
    Ok(move |layers: &engine::layer::LayerProject| engine::layer_edit::change_audio_clip_flat(layers, audio, |project, at| engine::arrange_on_beats(project, at.track, at.clip, &beats, every)))
}

/// The layers that laying out on beats from clip `key` of the view moves (decision 13 of the layer
/// model: the clips of a picture track are arranged as the layers they sit in): the layers the
/// clips of that track show from that clip on, in order, each once. `None` for a sound track, whose
/// clips have no layer.
pub(crate) fn beat_layers(view: &Project, key: ClipKey) -> Result<Option<Vec<engine::layer::LayerId>>, EditError> {
    let track = view.tracks.get(key.track).ok_or(EditError::TrackNotFound { track: key.track })?;
    if key.clip >= track.clips.len() {
        return Err(EditError::ClipNotFound { key });
    }
    if matches!(track.origin.0, Some(engine::TrackRef::Audio(_))) {
        return Ok(None);
    }
    let mut ids = Vec::new();
    for (clip, shown) in track.clips.iter().enumerate().skip(key.clip) {
        let (id, _) = shown.origin.0.ok_or(EditError::ClipNotFound { key: ClipKey { track: key.track, clip } })?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(Some(ids))
}

/// The status after a paste: how many clips took something and, never left out silently, what
/// was skipped and why (the first few, then how many more).
pub(crate) fn paste_report(changed: usize, skipped: &[String]) -> Message {
    const SHOWN: usize = 4;
    if skipped.is_empty() {
        return Message::AttributesPasted(changed);
    }
    let mut text = skipped.iter().take(SHOWN).cloned().collect::<Vec<_>>().join("; ");
    if skipped.len() > SHOWN {
        text.push_str(&format!("; +{}", skipped.len() - SHOWN));
    }
    Message::AttributesPastedSkipped { changed, skipped: text }
}

/// Track `index` as the timeline labels it, numbered within its kind from 1.
fn track_label(project: &Project, index: usize) -> TrackLabel {
    let Some(track) = project.tracks.get(index) else { return TrackLabel::Position(index + 1) };
    let number = project.tracks[..=index].iter().filter(|other| other.kind == track.kind).count();
    match track.kind {
        TrackKind::Video => TrackLabel::Video(number),
        TrackKind::Audio => TrackLabel::Audio(number),
        TrackKind::Sticker => TrackLabel::Sticker(number),
        TrackKind::Text => TrackLabel::Text(number),
    }
}

fn seconds_text(time: Time) -> String {
    format!("{:.2}", crate::timecode::to_seconds(time))
}

fn is_text_clip(project: &Project, key: ClipKey) -> bool {
    project.tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_some_and(Clip::is_text)
}

/// What the status line says for a refused edit. No `_` arm: a new reason must be given a message.
fn refusal_message(project: &Project, error: &EditError) -> Message {
    let label = |track: usize| track_label(project, track);
    match error {
        EditError::TrackNotFound { track } => Message::EditTrackNotFound(track + 1),
        EditError::ClipNotFound { key } => Message::EditClipNotFound { track: label(key.track), clip: key.clip + 1 },
        EditError::EffectNotFound { key, effect } => Message::EditEffectNotFound { track: label(key.track), clip: key.clip + 1, effect: effect + 1 },
        EditError::TransitionNotFound { track, after_clip } => Message::EditTransitionNotFound { track: label(*track), after_clip: after_clip + 1 },
        EditError::TrackKindMismatch { from, to } => Message::EditTrackKindMismatch { from: *from, to: *to },
        EditError::NoRoom { track } => Message::EditNoRoom(label(*track)),
        EditError::Overlap { track, start, end } => Message::EditOverlap { track: label(*track), start: seconds_text(*start), end: seconds_text(*end) },
        EditError::TimeOverflow { key } => Message::EditTimeOverflow { track: label(key.track), clip: key.clip + 1 },
        EditError::TransitionOnEdge { key, edge } => Message::EditTransitionOnEdge { track: label(key.track), edge: if *edge == "start" { ClipEdge::Start } else { ClipEdge::End } },
        EditError::BeforeSourceStart { key, .. } => Message::EditBeforeSourceStart(label(key.track)),
        EditError::SplitOutsideClip { key, at } => Message::EditSplitOutsideClip { track: label(key.track), at: seconds_text(*at) },
        EditError::SplitInsideFade { key, at } => Message::EditSplitInsideFade { track: label(key.track), at: seconds_text(*at) },
        EditError::SplitInsideTransition { key, at } => Message::EditSplitInsideTransition { track: label(key.track), at: seconds_text(*at) },
        EditError::SplitInsideHold { key, at } => Message::EditSplitInsideHold { track: label(key.track), at: seconds_text(*at) },
        EditError::TrackLocked { track } => Message::EditTrackLocked(label(*track)),
        EditError::SpeedOverlap { key, end, next_start } => Message::EditSpeedOverlap { track: label(key.track), end: seconds_text(*end), next: seconds_text(*next_start) },
        EditError::SpeedOfImage { key } if is_text_clip(project, *key) => Message::EditSpeedOfText(label(key.track)),
        EditError::SpeedOfImage { key } => Message::EditSpeedOfImage(label(key.track)),
        EditError::RampedClip { key } => Message::EditRampedClip(label(key.track)),
        EditError::FreezeOfStill { key } => Message::EditFreezeOfStill(label(key.track)),
        EditError::FreezeLength { key, .. } => Message::EditFreezeLength(label(key.track)),
        EditError::ReverseOfStill { key } => Message::EditReverseOfStill(label(key.track)),
        EditError::KeyframeOutsideClip { key, .. } => Message::EditKeyframeOutsideClip(label(key.track)),
        EditError::KeyframeNotFound { key, .. } => Message::EditKeyframeNotFound(label(key.track)),
        EditError::NoPlacement { key } => Message::EditNoPlacement(label(key.track)),
        EditError::MarkerNotFound { marker } => Message::EditMarkerNotFound(marker + 1),
        EditError::NotText { .. } | EditError::NotCensor { .. } | EditError::MotionTrackNotFound { .. } | EditError::TrackRunStale { .. } | EditError::NotFollowing { .. } | EditError::BakePerspective { .. } | EditError::NotLocked { .. } | EditError::NotImage { .. } | EditError::KenBurnsStrength { .. } | EditError::AudioFilterParams { .. } => Message::EditInvalid(error.to_string()),
        EditError::Invalid(errors) => Message::EditInvalid(errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")),
        // A clip edit run on the clips of one layer ([`engine::layer_edit::change_clip_flat`]) says
        // why as the flat edit did; the editor names the row on screen in it
        // ([`crate::editor::layers::on_view_row`]).
        EditError::Layer(error) => match error.as_ref() {
            engine::layer_edit::EditError::Clip { error, .. } | engine::layer_edit::EditError::AudioClip { error, .. } => refusal_message(project, error),
            error => Message::EditLayerRefused(error.to_string()),
        },
    }
}

/// Where a sound of the library goes once its real length is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryTarget {
    Playhead,
    /// Dropped on the timeline: on `track`, or a new one when `None`, as near `at` as the clips allow.
    Dropped { track: Option<usize>, at: Time },
}

/// What the Audio tab wants the preview to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundPreviewWish {
    Play { source: String, duration: Option<Time> },
    Stop,
}

/// The tab of the left panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeftTab {
    #[default]
    Media,
    Audio,
    Transitions,
    Effects,
    Animations,
    Stickers,
    Text,
}

/// The sub-tab of the left panel's Animations tab: one per animation group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationTab {
    #[default]
    In,
    Out,
    Loop,
}

impl AnimationTab {
    pub const ALL: [AnimationTab; 3] = [AnimationTab::In, AnimationTab::Out, AnimationTab::Loop];

    pub fn group(self) -> engine::AnimationGroup {
        match self {
            AnimationTab::In => engine::AnimationGroup::Enter,
            AnimationTab::Out => engine::AnimationGroup::Exit,
            AnimationTab::Loop => engine::AnimationGroup::Repeat,
        }
    }

    pub fn of(group: engine::AnimationGroup) -> Self {
        match group {
            engine::AnimationGroup::Enter => AnimationTab::In,
            engine::AnimationGroup::Exit => AnimationTab::Out,
            engine::AnimationGroup::Repeat => AnimationTab::Loop,
        }
    }
}

/// What the panels remember between frames.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    /// The text clip whose font file the inspector asked to choose; the window opens the dialog.
    pub font_file_request: Option<ClipKey>,
    /// The text clip and the paint of it whose texture picture the inspector asked to choose; the
    /// window opens the dialog.
    pub texture_file_request: Option<(ClipKey, crate::text_clip::PaintSlot)>,
    /// The subtitle track the inspector asked to export; the window opens the Save dialog.
    pub subtitle_export_request: Option<usize>,
    /// The matting model the inspector asked to import from a zip; the window opens the dialog.
    pub matte_import_request: Option<engine::MatteModel>,
    /// The matting model the inspector asked to download; the window fetches it.
    pub matte_fetch_request: Option<engine::MatteModel>,
    pub left_tab: LeftTab,
    pub media_search: String,
    pub audio_search: String,
    pub sticker_search: String,
    /// The category the Sticker tab is filtered by; `None` shows them all.
    pub sticker_category: Option<String>,
    pub fullscreen: bool,
    /// When the pointer or a key last did something in fullscreen; the controls hide after a while.
    pub fullscreen_activity: Option<f64>,
    /// A time field being dragged; the clip changes on release.
    pub clip_field: Option<ClipField>,
    /// The clip the last right click on the timeline landed on, whose menu shows.
    pub clip_menu: Option<ClipKey>,
    /// The layer whose block the last right click on the timeline landed on, whose menu shows.
    pub layer_menu: Option<engine::layer::LayerId>,
    /// The groups ticked in the open "Paste attributes" dialog; `None` while it is closed.
    pub paste_attributes: Option<crate::clip_attrs::AttrGroups>,
    /// The groups ticked the last time attributes were pasted, which the dialog opens with.
    pub paste_groups: crate::clip_attrs::AttrGroups,
    /// The before/after comparison of the preview.
    pub compare: crate::preview::CompareMode,
    /// Where the divider of [`crate::preview::CompareMode::Split`] is, in parts of the picture
    /// width from its left edge; `None` is the middle.
    pub compare_split: Option<f32>,
    /// The clip the inspector showed last, to notice when that changes.
    pub inspector_clip: Option<(ClipKey, String, i64)>,
    /// The tab of the clip card; it stays when another clip is selected.
    pub clip_tab: ClipTab,
    pub picture_tab: PictureTab,
    /// The group the Animations tab of the left panel browses.
    pub animation_tab: AnimationTab,
    pub animation_search: String,
    /// The Animations tile the pointer stays on and when it got there, in egui seconds; its
    /// preview plays from then.
    pub animation_hover: Option<(String, f64)>,
    pub dock: crate::dock::DockLayout,
    /// The dock tree as last saved, to notice a drag or a close that changed it.
    pub dock_saved: Option<serde_json::Value>,
    /// Where each docked panel was drawn last frame, by [`crate::dock::Tab::ALL`] order.
    pub dock_rects: [Option<egui::Rect>; 4],
    /// Whether a pointer button was down, or released, in any window during this frame's passes.
    pub frame_pointer_down: bool,
    pub frame_pointer_released: bool,
    /// The window the files of `files_dropped` were dropped on.
    pub files_dropped_viewport: egui::ViewportId,
    /// When Alt + wheel last changed the track height; it is saved once the wheel rests.
    pub track_height_changed_at: Option<f64>,
    pub theme: crate::ui::theme::ThemeChoice,
    /// Files the window was given, with where the pointer was in physical pixels when known.
    pub files_dropped: Vec<(PathBuf, Option<egui::Pos2>)>,
    /// Drops on the timeline, the first being read one file at a time.
    pub drop_batches: VecDeque<DropBatch>,
    /// Snapping to clip edges is off. The default, false, keeps it on.
    pub snap_off: bool,
    /// The timeline does not scroll after the playhead during playback. The default, false, follows it.
    pub follow_playhead_off: bool,
    /// The marker held on the ruler.
    pub marker_drag: Option<MarkerDrag>,
    /// The marker whose menu shows, and the label being typed in it.
    pub marker_menu: Option<(usize, String)>,
    /// A library sound waiting to be measured and placed.
    pub library_add: Option<(MediaItem, LibraryTarget)>,
    /// What the Audio tab asked of the preview this frame.
    pub preview_wish: Option<SoundPreviewWish>,
    /// The source being heard, as the Audio tab shows it.
    pub previewing: Option<String>,
    /// The effect picker tile the pointer stays on; cleared when the picker is not drawn.
    pub tile_hover: crate::effect_previews::play::TileHover,
    /// The same for the effect grid of the inspector's Effects tab.
    pub effect_tile_hover: crate::effect_previews::play::TileHover,
    /// The sticker tile the pointer stays on, by source.
    pub sticker_hover: crate::effect_previews::play::TileHover,
    /// How often a changed project is autosaved, in seconds; zero is off.
    pub autosave_seconds: u64,
    /// Autosaves of editors that did not close cleanly, offered for recovery at start.
    pub recovery_offers: Vec<RecoveryOffer>,
    /// Which videos the preview decodes from a smaller proxy file.
    pub proxy_mode: crate::proxy::ProxyMode,
    /// Where the proxy of each video source of the project stands, by clip source.
    pub proxy_badges: std::collections::HashMap<String, crate::proxy::ProxyStatus>,
    /// Proxies queued or being made, and the progress of the running one.
    pub proxy_pending: (usize, Option<f32>),
    /// How many proxies failed or were stopped, so can be retried.
    pub proxy_retryable: usize,
    /// The files copied and to copy of a save with its bundle running in the background.
    pub bundle_progress: Option<(usize, usize)>,
    /// The package manager window.
    pub packages: crate::ui::package_manager::PackageManagerUi,
    /// The template picker and the dialog that fills a template.
    pub template_apply: crate::ui::template_apply::TemplateApplyUi,
    /// The Save as template dialog.
    pub template_save: crate::ui::template_save::TemplateSaveUi,
    /// The MCP server window, and how the server stands.
    pub mcp: crate::ui::mcp_settings::McpPanel,
    /// The launcher, while it shows instead of the editor (see `ui::launcher`).
    pub launcher: Option<crate::ui::launcher::LauncherUi>,
    /// The projects opened lately, newest first, as last read from `recent.json`.
    pub recent: Vec<crate::recent::RecentEntry>,
    /// The launcher lists its projects in rows instead of a grid (kept in the settings).
    pub launcher_list: bool,
    /// The video clip whose preview takes a box drawn for a new motion track, with its source
    /// file; read it through [`EditorState::track_pick`], which drops a stale one.
    pub tracking_pick: Option<(ClipKey, String)>,
    /// The shape being drawn on the preview for a new censor clip, if one is; see
    /// [`crate::censor_draw`].
    pub censor_draw: Option<crate::censor_draw::CensorDraw>,
    /// Counts the censor drawings ended or cancelled: part of the id of the preview's drawing
    /// area, so a drag going when Escape cancelled one never finishes into a clip.
    pub censor_draw_round: u32,
    /// Counts the picks ended by Escape: part of the id of the preview's drawing area, so a box
    /// drag that was going when Escape ended the pick never finishes into a track.
    pub tracking_pick_round: u32,
    /// The motion track the inspector, the preview and the timeline show, when it is of the
    /// selected clip's file.
    pub motion_track: Option<u32>,
    /// The tracker run the inspector asked for; the window starts it with the preview's paths.
    pub track_run_request: Option<crate::track_edit::TrackRunAsk>,
    /// The video clip whose faces the inspector asked to censor; the window starts the job with
    /// the preview's paths.
    pub face_censor_request: Option<ClipKey>,
    /// The video clip whose scene cuts the clip menu asked for, and whether only markers go there
    /// (else the clip is split); the window starts the detection with the preview's paths.
    pub scene_request: Option<(ClipKey, bool)>,
    /// The tracker the inspector's runs use.
    pub track_mode: crate::tracking::TrackMode,
    /// A model of tracking is to be imported from a zip the user picks (which one is read from the zip).
    pub tracking_model_import_request: bool,
    /// A model of tracking is to be downloaded.
    pub tracking_model_fetch_request: Option<crate::tracking_models::TrackingModel>,
}

/// An autosave left behind by an editor that did not close cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryOffer {
    pub id: String,
    /// The project file it belongs to; `None` for a project never saved.
    pub original: Option<PathBuf>,
    /// When it was written, in seconds since 1970.
    pub saved_at: u64,
    /// Whether the project file changed after the autosave was written.
    pub original_newer: bool,
}

/// What the user chose for one autosave of the recovery dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryChoice {
    Restore,
    Discard,
    /// Ask again at the next start.
    Later,
}

/// The files of one drop on the timeline and the place the next of them goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropBatch {
    pub files: VecDeque<PathBuf>,
    /// The track of the clips so far, or the row dropped on; `None` makes a new track.
    pub track: Option<usize>,
    pub at: Time,
}

/// The tabs of the clip card of the inspector. The one chosen last is kept when another clip is
/// selected; a clip without it shows [`ClipTab::General`] until it is chosen again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipTab {
    /// The times and the speed, named after what the clip is.
    #[default]
    General,
    /// Place, motion, text, animations and effects, for a clip with a picture.
    Picture,
    /// Volume, fades, noise, voice and beats, for a clip with a sound.
    Sound,
    /// Fit, pan, zoom, turn, crop and opacity of the clip inside the frame of its layer.
    Content,
}

/// The tabs inside [`ClipTab::Picture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PictureTab {
    /// Place, motion, background removal and, for a text clip, its text and font.
    #[default]
    Properties,
    /// The in, out and loop presets.
    Animation,
    /// The effects on the clip and the list to add more from.
    Effects,
}

/// What may be chosen in the inspector's time fields. Waits for the release of a drag, as a clip
/// edit renumbers clips.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipField {
    Start(f64),
    /// Where the clip begins in its source.
    SourceIn(f64),
    /// How much of the source the clip plays; its length on the timeline follows from the speed.
    Duration(f64),
}

/// A speed as the factor the project stores, without trailing zeros: `1.237`, `2`.
pub fn speed_text(speed: f64) -> String {
    let text = format!("{speed:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A speed as the factor shown to the user, for example `2x` or `1.237x`.
pub fn format_speed(speed: f64) -> String {
    format!("{}x", speed_text(speed))
}

/// The first value in `low..=high` where `holds` is true, for a `holds` that stays true once it
/// is, or `high + 1` when there is none.
fn first_holding(mut low: i64, mut high: i64, holds: impl Fn(i64) -> bool) -> i64 {
    let end = high + 1;
    let mut found = end;
    while low <= high {
        let middle = low + (high - low) / 2;
        if holds(middle) {
            found = middle;
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    found
}

/// The speeds clip `key` may take where it is, as `(lowest, highest)` in project units: the lowest
/// keeps it clear of the next clip and the highest leaves room for its fades and the transition at
/// its start. Always holds the current speed. `None` when the clip has a transition on its end,
/// where the speed cannot change at all. Mirrors the rounding of [`engine::set_speed`].
pub fn speed_limits(project: &Project, key: ClipKey) -> Option<(f64, f64)> {
    let track = project.tracks.get(key.track)?;
    let clip = track.clips.get(key.clip)?;
    if track.transitions.iter().any(|transition| transition.after_clip == key.clip) {
        return None;
    }
    let source_length = i128::from(clip.duration.ticks()) * i128::from(clip.speed_milli());
    let duration = |milli: i64| i64::try_from(((source_length + i128::from(milli) / 2) / i128::from(milli)).max(1)).unwrap_or(i64::MAX);
    let room = track.clips.get(key.clip + 1).map(|next| next.start.saturating_sub(clip.start).ticks());
    let head = key.clip.checked_sub(1).and_then(|previous| track.transitions.iter().find(|transition| transition.after_clip == previous)).map_or(Time::ZERO, |transition| transition.duration.saturating_sub(transition.duration.half_floor()));
    let shortest = clip.fade_in.saturating_add(clip.fade_out).max(head).ticks().max(1);
    let lowest = room.map_or(100, |room| first_holding(100, 10_000, |milli| duration(milli) <= room));
    // The speeds that still fit form the range below the first that no longer does.
    let highest = first_holding(100, 10_000, |milli| duration(milli) < shortest) - 1;
    let current = clip.speed_milli();
    let scale = engine::SPEED_SCALE as f64;
    Some((lowest.min(current) as f64 / scale, highest.max(current) as f64 / scale))
}

/// The sizes offered for the output, widest shapes first.
pub const OUTPUT_PRESETS: [(u32, u32); 6] = [(3840, 2160), (2560, 1440), (1920, 1080), (1280, 720), (1080, 1920), (1080, 1080)];
pub const MAX_OUTPUT_SIDE: u32 = 7680;
/// The frame rates offered for the output: 23.976, 24, 25, 29.97, 30, 50, 59.94 and 60 fps, the
/// NTSC ones as their exact fractions.
pub const OUTPUT_FRAME_RATES: [FrameRate; 8] = [FrameRate::NTSC_FILM, FrameRate::whole(24), FrameRate::whole(25), FrameRate::NTSC, FrameRate::whole(30), FrameRate::whole(50), FrameRate::NTSC_DOUBLE, FrameRate::whole(60)];

/// `side` as an output side: encoders of 4:2:0 video need it even.
pub(crate) fn even_side(side: u32) -> u32 {
    side.clamp(2, MAX_OUTPUT_SIDE) & !1
}

/// A clip of the whole default length at `start`, with no effects.
pub fn new_clip(source: &str, start: Time, duration: Time) -> Clip {
    Clip { origin: Default::default(),
        source: source.to_owned(),
        start,
        source_in: Time::ZERO,
        duration,
        effects: Vec::new(),
        gain_db: 0.0,
        muted: false,
        fade_in: Time::ZERO,
        fade_out: Time::ZERO,
        speed: 1.0,
        placement: None,
        motion: Default::default(),
        text: None,
        animation: Default::default(),
        denoise: Default::default(),
        voice: Default::default(), audio_filter: None, audio_filter_params: Default::default(),
        reverse: false,
        matte: Default::default(),
        follow: None,
        lock: None,
        censor: None, slot: None, crop: None,
        ramp: None,
        freeze: false,
    }
}

/// Clip `key` of `project`, or the refusal of an edit of a clip that is not there.
fn clip_in(project: &Project, key: ClipKey) -> Result<&Clip, EditError> {
    project.tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).ok_or(EditError::ClipNotFound { key })
}

pub(crate) fn default_project() -> Project {
    Project {
        version: SUPPORTED_VERSION,
        output: Output {
            width: 1920,
            height: 1080,
            frame_rate: FrameRate::whole(30),
            audio: Some(AudioOutput { sample_rate: 48_000, channels: 2, bitrate: 192_000 }),
        },
        tracks: Vec::new(),
        markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None,
        layer_origin: Default::default(),
    }
}

impl Default for EditorState {
    fn default() -> Self {
        Self::new(default_project())
    }
}

impl EditorState {
    /// A state on `project`. Panics when the layers of the project cannot be made, which only a
    /// view edited by hand can cause: code that holds a project from a file uses [`Self::try_new`].
    pub fn new(project: Project) -> Self {
        Self::try_new(project).unwrap_or_else(|error| panic!("{error}"))
    }

    /// A state on `project`, or why its layers cannot be made.
    pub fn try_new(project: Project) -> Result<Self, String> {
        Ok(Self {
            history: crate::layer_doc::DocHistory::new(project, UNDO_DEPTH)?,
            selection: None,
            transition_selection: None,
            playhead: Time::ZERO,
            status: Status::Idle,
            revision: 0,
            audio_revision: 0,
            project_file: None,
            saved_revision: 0,
            project_generation: 0,
            preview_error: None,
            playing: false,
            transport: Vec::new(),
            scrub_target: None,
            playback_message: None,
            silence_ms: 0,
            no_sound: None,
            view: TimelineView::default(),
            drag: None,
            loading: None,
            catalog: Catalog::default(),
            audio_library: AudioLibrary::default(),
            sticker_library: StickerLibrary::default(),
            font_library: FontLibrary::default(),
            font_paths: ProjectPaths::roots_only(Path::new(FONT_PATHS_FILE), Vec::new()),
            clip_animation_library: ClipAnimationLibrary::default(),
            text_style_library: TextStyleLibrary::default(),
            audio_filter_library: Default::default(),
            picker: PickerState { kind: PackageKind::Transition, ..PickerState::default() },
            effect_picker: PickerState::default(),
            encoders: Vec::new(),
            encoder: 0,
            export: None,
            live: None,
            hold_cancelled: false,
            library: MediaLibrary::default(),
            agent_export: None,
            agent_job_count: 0,
            project_lock: None,
            ui: UiState::default(),
            visuals: RefCell::new(ClipVisuals::default()),
            previews: RefCell::new(PreviewManager::default()),
            sticker_motion: RefCell::new(Default::default()),
            text_shapes: RefCell::new(TextShapes::default()),
            language: Language::default(),
            beats: BeatDetector::default(),
            beat_requests: Vec::new(),
            scenes: crate::scenes::SceneDetector::default(),
            scene_request: None,
            tracking: crate::tracking::TrackRunner::default(),
            faces: crate::face_censor::FaceCensorJobs::default(),
            track_reports: std::collections::BTreeMap::new(),
            last_track_job: None,
            track_chain: Vec::new(),
            chained_track_jobs: std::collections::BTreeMap::new(),
            chained_track_stale: std::collections::BTreeSet::new(),
            snap_cache: RefCell::new(None),
            extra_selection: Vec::new(),
            copied_attributes: None,
            layer_selection: Vec::new(),
            layer_drag: None,
            layers_fault: RefCell::new(None),
        })
    }

    /// The project as shown: during a live edit, its preview.
    pub fn project(&self) -> &Project {
        self.live.as_ref().map_or_else(|| self.history.current(), |live| &live.shown)
    }

    pub fn selection(&self) -> Option<ClipKey> {
        self.selection
    }

    pub fn playhead(&self) -> Time {
        self.playhead
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn set_language(&mut self, language: Language) {
        self.language = language;
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Why the live preview of the layers cannot be shown, while that is so.
    pub fn layers_fault(&self) -> Option<String> {
        self.layers_fault.borrow().clone()
    }

    pub fn preview_error(&self) -> Option<&str> {
        self.preview_error.as_deref()
    }

    pub fn project_file(&self) -> Option<&Path> {
        self.project_file.as_deref()
    }

    /// Changes whenever another project replaces this one (opened, new or restored).
    pub fn project_generation(&self) -> u64 {
        self.project_generation
    }

    /// Whether the project changed since it was last saved or opened.
    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Records a successful save to `file`.
    /// Counts the project as not saved, though its file was just written: it still lacks something.
    pub fn mark_unsaved(&mut self) {
        // Revisions only grow, so this one is never reached again.
        self.saved_revision = self.revision.wrapping_sub(1);
    }

    pub fn mark_saved(&mut self, file: PathBuf) {
        self.status = Status::Info(Message::Saved(file.display().to_string()));
        self.project_file = Some(file);
        self.saved_revision = self.revision;
    }

    /// Points every path of the project, in every undo step too, at the files that moved there (old
    /// path to new path), as no edit of its own. A new revision rebuilds preview and audio from the
    /// new paths; whether the project counts as saved is left as it was, except that a step the
    /// change was refused on leaves it unsaved (the file on disk and the project then differ).
    pub fn relocate_files(&mut self, relocated: &std::collections::BTreeMap<String, String>) {
        if relocated.is_empty() {
            return;
        }
        self.rewrite_everywhere(|layers| crate::project_bundle::relocate_layers(layers, relocated), |view| crate::project_bundle::relocate_flat(view, relocated));
        self.library.relocate(relocated);
    }

    /// Writes `change` onto the layer project of every undo step, and `on_view` onto the view a
    /// live edit shows ([`Self::relocate_files`]).
    fn rewrite_everywhere(&mut self, change: impl FnMut(&mut engine::layer::LayerProject), on_view: impl FnOnce(&mut Project)) {
        let mut clean = !self.is_dirty();
        if let Err(error) = self.history.rewrite_all(change) {
            self.refuse(&error);
            clean = false;
        }
        if let Some(live) = self.live.as_mut() {
            on_view(&mut live.shown);
        }
        self.revision += 1;
        self.audio_revision = self.revision;
        if clean {
            self.saved_revision = self.revision;
        }
    }

    /// Says that `installed` is there and shows it in its own list, selected.
    pub fn show_installed_package(&mut self, installed: &InstalledPackage) {
        let transition = installed.kind == PackageKind::Transition;
        self.report_info(Message::PackageInstalled { name: installed.name.clone(), transition, replaced: installed.replaced });
        // An effect is listed on the Effects tab of the clip inspector, a transition on the left.
        // An effect opens the tab only when a clip with a picture is chosen; otherwise the tabs stay as
        // they are, so the next clip chosen does not open on the Effects tab, and the package is just
        // selected in the list for when the tab is opened.
        let picture_clip = self.selection().and_then(|key| self.project().tracks.get(key.track)).is_some_and(|track| track.kind.shows_picture());
        let picker = if transition {
            self.ui.left_tab = LeftTab::Transitions;
            &mut self.picker
        } else {
            if picture_clip {
                (self.ui.clip_tab, self.ui.picture_tab) = (ClipTab::Picture, PictureTab::Effects);
            }
            &mut self.effect_picker
        };
        picker.filter.clear();
        picker.selected = Some(installed.package.clone());
    }

    pub fn report_error(&mut self, message: Message) {
        self.status = Status::Error(message);
    }

    pub fn report_info(&mut self, message: Message) {
        self.status = Status::Info(message);
    }

    /// Something worked, but not the way it should have; shown in a colour that stands out.
    pub fn report_warning(&mut self, message: Message) {
        self.status = Status::Warning(message);
    }

    pub fn report_refused(&mut self, message: Message) {
        self.status = Status::Refused(message);
    }

    pub fn loading(&self) -> Option<&str> {
        self.loading.as_deref()
    }

    pub fn set_loading(&mut self, name: Option<String>) {
        self.loading = name;
    }

    /// Replaces the project with a new or opened one: a fresh history, and a new revision so preview
    /// and audio rebuild. The new project counts as saved.
    ///
    /// A project whose layers cannot be made is not put in place: the open one stays and the status
    /// says why (see [`Self::try_replace_project`] to handle that instead).
    pub fn replace_project(&mut self, project: Project, file: Option<PathBuf>) {
        if let Err(error) = self.try_replace_project(project, file) {
            self.status = Status::Error(Message::EditLayerRefused(error));
        }
    }

    /// [`Self::replace_project`], or why the layers of `project` cannot be made, with nothing
    /// changed.
    pub fn try_replace_project(&mut self, project: Project, file: Option<PathBuf>) -> Result<(), String> {
        let history = crate::layer_doc::DocHistory::new(project.clone(), UNDO_DEPTH)?;
        self.ui.drop_batches.clear();
        if self.playing {
            self.transport.push(TransportCommand::Stop);
        }
        self.live = None;
        self.ui.clip_field = None;
        self.library.adopt_project_media(&project);
        // Detections started in the old project are not for this one.
        for request in std::mem::take(&mut self.beat_requests) {
            self.beats.cancel(&request.path);
        }
        self.cancel_scenes();
        self.history = history;
        self.project_generation += 1;
        self.revision += 1;
        self.audio_revision = self.revision;
        self.saved_revision = self.revision;
        self.status = match &file {
            Some(file) => Status::Info(Message::Opened(file.display().to_string())),
            None => Status::Idle,
        };
        self.project_file = file;
        self.selection = None;
        self.transition_selection = None;
        self.ui.tracking_pick = None;
        self.playhead = Time::ZERO;
        self.playing = false;
        self.scrub_target = None;
        self.preview_error = None;
        self.playback_message = None;
        self.silence_ms = 0;
        self.no_sound = None;
        // The track height is the user's choice for this machine, not part of a project.
        let track_height = self.view.track_height();
        self.view = TimelineView::default();
        self.view.set_track_height(track_height);
        self.drag = None;
        Ok(())
    }

    /// A project restored from an autosave of `file` (`None`: never saved). It stays unsaved, since
    /// the file on disk does not hold it.
    pub fn restore_project(&mut self, project: Project, file: Option<PathBuf>) {
        let shown = file.as_ref().map_or_else(String::new, |file| file.display().to_string());
        self.replace_project(project, file);
        // Revisions only grow, so this one is never reached again.
        self.saved_revision = self.revision.wrapping_sub(1);
        self.status = Status::Info(Message::RecoveryRestored(shown));
    }

    /// Opens the template dialog on the template installed in `folder`, stopping playback: the
    /// preview shows the template while the dialog is up.
    pub fn open_template(&mut self, folder: &Path) {
        match crate::template_apply::TemplateSession::open(folder) {
            Ok(session) => {
                if self.playing {
                    self.toggle_playback();
                }
                self.ui.template_apply.picker_open = false;
                self.ui.template_apply.session = Some(session);
            }
            Err(message) => self.status = Status::Error(Message::TemplateOpenFailed(message)),
        }
    }

    /// Opens the Save as template dialog on the open project: its clips that can become slots,
    /// marked as [`crate::template_save::slot_choices`] says, and a name from the project file.
    pub fn open_template_save(&mut self) {
        let name = self.project_file().and_then(|file| file.file_stem()).map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let choices = match crate::template_save::slot_choices(self.project(), |slot| slot.label_key.clone()) {
            Ok(choices) => choices,
            Err(message) => {
                self.status = Status::Error(Message::EditLayerRefused(message));
                return;
            }
        };
        if self.playing {
            self.toggle_playback();
        }
        self.ui.template_save = crate::ui::template_save::TemplateSaveUi { open: true, name, choices, revision: self.revision(), ..Default::default() };
    }

    /// Puts the project the template dialog made in place of the open one and closes the dialog.
    /// The new project is not saved yet. Returns whether there was one.
    pub fn open_template_project(&mut self) -> bool {
        let Some((project, name)) = self.ui.template_apply.made.take() else { return false };
        self.ui.template_apply.session = None;
        self.replace_project(project, None);
        // Revisions only grow, so this one is never reached again.
        self.saved_revision = self.revision.wrapping_sub(1);
        self.status = Status::Info(Message::TemplateCreated(name));
        true
    }

    /// An empty project, replacing the current one.
    pub fn new_project(&mut self) {
        self.replace_project(default_project(), None);
    }

    /// An empty project with a frame of `width` by `height`, replacing the current one.
    pub fn new_project_framed(&mut self, width: u32, height: u32) {
        let mut project = default_project();
        (project.output.width, project.output.height) = (width, height);
        self.replace_project(project, None);
    }

    pub fn is_exporting(&self) -> bool {
        self.export.is_some()
    }

    pub fn export_progress(&self) -> Option<ExportProgress> {
        self.export
    }

    /// Stops playback and turns editing off until [`Self::end_export`].
    pub fn begin_export(&mut self, total: i64) {
        if self.playing {
            self.transport.push(TransportCommand::Stop);
        }
        self.playing = false;
        self.scrub_target = None;
        self.drag = None;
        self.cancel_live();
        self.ui.clip_field = None;
        self.export = Some(ExportProgress { done: 0, total });
        self.status = Status::Info(Message::Exporting);
    }

    pub fn set_export_progress(&mut self, progress: ExportProgress) {
        self.export = Some(progress);
    }

    pub fn end_export(&mut self, status: Status) {
        self.export = None;
        self.status = status;
    }

    pub fn set_preview_error(&mut self, error: Option<String>) {
        self.preview_error = error;
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn playback_message(&self) -> Option<&str> {
        self.playback_message.as_deref()
    }

    pub fn no_sound(&self) -> Option<&str> {
        self.no_sound.as_deref()
    }

    pub fn set_no_sound(&mut self, reason: Option<String>) {
        self.no_sound = reason;
    }

    pub fn silence_ms(&self) -> u64 {
        self.silence_ms
    }

    pub fn set_silence_ms(&mut self, silence_ms: u64) {
        self.silence_ms = silence_ms;
    }

    /// The audio thread was replaced while the state still says playing: plays on from the playhead.
    pub fn reopen_playback(&mut self) {
        if !self.playing {
            return;
        }
        let from = start_time(self.playhead, audio_sample_count(self.project()));
        self.playhead = from;
        self.transport.push(TransportCommand::Play { from });
    }

    /// Space: starts from the playhead or stops where it is. A timeline with no samples cannot play.
    pub fn toggle_playback(&mut self) {
        if self.is_exporting() {
            self.status = Status::Info(Message::ExportRunning);
            return;
        }
        if self.playing {
            self.playing = false;
            self.transport.push(TransportCommand::Stop);
            return;
        }
        let end = audio_sample_count(self.project());
        if end <= 0 {
            self.status = Status::Info(Message::NothingToPlay);
            return;
        }
        let from = start_time(self.playhead, end);
        self.playhead = from;
        self.playing = true;
        self.playback_message = None;
        self.transport.push(TransportCommand::Play { from });
    }

    /// The commands of this frame, for the window to carry out.
    pub fn take_transport(&mut self) -> Vec<TransportCommand> {
        std::mem::take(&mut self.transport)
    }

    /// A ruler press at `time`. Moves the playhead and, while playing, seeks once per new place.
    pub fn scrub_to(&mut self, time: Time) {
        if self.is_exporting() {
            return;
        }
        self.set_playhead(time);
        let time = self.playhead;
        if self.playing && self.scrub_target != Some(time) {
            self.transport.push(TransportCommand::Seek(time));
        }
        self.scrub_target = Some(time);
    }

    pub fn end_scrub(&mut self) {
        self.scrub_target = None;
    }

    /// The playhead while playing, from the audio clock.
    pub fn follow_clock(&mut self, time: Time) {
        if self.playing {
            self.set_playhead(time);
        }
    }

    /// Playback ended by itself: at the end, or with a message for the status line.
    pub fn playback_ended(&mut self, message: Option<String>) {
        self.playing = false;
        self.scrub_target = None;
        if message.is_some() {
            self.playback_message = message;
        }
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn set_playhead(&mut self, time: Time) {
        self.playhead = time.max(Time::ZERO);
    }

    pub fn select(&mut self, selection: Option<ClipKey>) {
        if self.selection != selection {
            self.ui.tracking_pick = None;
        }
        self.selection = selection;
        self.transition_selection = None;
        self.extra_selection.clear();
        self.layer_selection.clear();
    }

    /// Adds `key` to the selection or takes it out, as Ctrl + click does. With nothing selected it
    /// becomes the selection.
    pub fn toggle_in_selection(&mut self, key: ClipKey) {
        if self.selection == Some(key) {
            // The first extra one takes its place, so the inspector keeps showing a clip.
            let next = (!self.extra_selection.is_empty()).then(|| self.extra_selection.remove(0));
            let extra = std::mem::take(&mut self.extra_selection);
            self.select(next);
            self.extra_selection = extra;
        } else if let Some(index) = self.extra_selection.iter().position(|k| *k == key) {
            self.extra_selection.remove(index);
        } else if self.selection.is_none() {
            self.select(Some(key));
        } else {
            self.extra_selection.push(key);
        }
    }

    /// Every selected clip: the selection first, then those added with Ctrl + click.
    pub fn selected_clips(&self) -> Vec<ClipKey> {
        self.selection.into_iter().chain(self.extra_selection.iter().copied()).collect()
    }

    /// Whether `key` is selected, as the selection or with Ctrl + click.
    pub fn is_selected(&self, key: ClipKey) -> bool {
        self.selection == Some(key) || self.extra_selection.contains(&key)
    }

    /// Whether "Copy attributes" has taken something to paste.
    pub fn has_copied_attributes(&self) -> bool {
        self.copied_attributes.is_some()
    }

    /// Takes the attributes of the selected clip for "Paste attributes".
    pub fn copy_attributes(&mut self) {
        let Some(clip) = self.selection.and_then(|key| self.project().tracks.get(key.track)?.clips.get(key.clip)) else {
            self.status = Status::Info(Message::SelectClip(ClipAction::CopyAttributes));
            return;
        };
        self.copied_attributes = Some(crate::clip_attrs::CopiedAttributes::of_layered(clip, self.history.layers()));
        self.status = Status::Info(Message::AttributesCopied);
    }

    /// Opens the dialog of "Paste attributes" when there is something to paste and a clip to take it.
    pub fn open_paste_attributes(&mut self) {
        if self.copied_attributes.is_none() {
            self.status = Status::Info(Message::NoAttributesCopied);
        } else if self.selection.is_none() {
            self.status = Status::Info(Message::SelectClip(ClipAction::PasteAttributes));
        } else {
            self.ui.paste_attributes = Some(self.ui.paste_groups);
        }
    }

    /// Pastes the copied `groups` onto every selected clip, as one undo step.
    pub fn paste_attributes(&mut self, groups: crate::clip_attrs::AttrGroups) {
        self.ui.paste_groups = groups;
        let Some(copied) = self.copied_attributes.clone() else {
            self.status = Status::Info(Message::NoAttributesCopied);
            return;
        };
        let targets = self.selected_clips();
        if targets.is_empty() {
            self.status = Status::Info(Message::SelectClip(ClipAction::PasteAttributes));
            return;
        }
        let mut outcome = None;
        let extra = self.extra_selection.clone();
        let view = self.history.current().clone();
        if self.run_layers(|layers| {
            let (next, pasted) = crate::clip_attrs::paste_onto_layers(layers, &view, &copied, &targets, groups)?;
            outcome = Some((pasted.changed, pasted.skipped));
            Ok(next)
        }) {
            // A paste moves no clip but a hold; the keys still name the same clips.
            self.extra_selection = extra;
            let (changed, skipped) = outcome.unwrap_or_default();
            self.status = Status::Info(paste_report(changed, &skipped));
        }
    }

    /// Selects clip `key` and brings the playhead to its start, as a double click on it does.
    pub fn select_and_seek(&mut self, key: ClipKey) {
        let Some(start) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).map(|clip| clip.start) else { return };
        self.select(Some(key));
        self.set_playhead(start);
    }

    /// Selects the transition `key`, dropping the clip selection. A transition chosen opens the
    /// Transitions tab of the left panel.
    pub fn select_transition(&mut self, key: Option<TransitionKey>) {
        self.selection = None;
        self.transition_selection = key;
        // Once, as the transition is chosen: the left panel may be switched elsewhere afterwards.
        if key.is_some() {
            self.ui.left_tab = LeftTab::Transitions;
        }
    }

    /// The selected transition while no clip is selected and the transition is still in the project.
    pub fn selected_transition(&self) -> Option<TransitionKey> {
        let key = self.transition_selection.filter(|_| self.selection.is_none())?;
        let track = self.project().tracks.get(key.track)?;
        (track.transitions.iter().any(|tr| tr.after_clip == key.after_clip) && key.after_clip + 1 < track.clips.len()).then_some(key)
    }

    pub(crate) fn refuse(&mut self, error: &EditError) {
        self.status = Status::Refused(refusal_message(self.project(), error));
    }

    /// An export renders the project it started with, so edits wait for it. A drag holds a clip key,
    /// and any edit could make that key name another clip, so edits wait for the drop; the same
    /// goes for a held inspector control. True, with a status, while any is in progress.
    pub(crate) fn edits_blocked(&mut self) -> bool {
        if self.export.is_some() {
            self.status = Status::Info(Message::ExportRunning);
            return true;
        }
        if !self.is_holding() {
            return false;
        }
        self.status = Status::Info(Message::FinishDragFirst);
        true
    }

    /// Runs a command on an unblocked state. The revisions follow only a real change.
    /// Test only: every edit of the editor and of an agent goes to the layers (layer model phase 9),
    /// so the flat write-back is kept for the tests that set a project up through the view.
    #[cfg(test)]
    fn apply_command<F>(&mut self, command: F) -> Result<(), EditError>
    where
        F: FnOnce(&Project) -> Result<Project, EditError>,
    {
        let before = self.history.layers().clone();
        self.history.apply(command)?;
        if *self.history.layers() != before {
            self.revision += 1;
            self.audio_revision = self.revision;
            self.extra_selection.clear();
        }
        self.status = Status::Idle;
        Ok(())
    }

    /// Runs a command. A refusal goes to the status line and the result is false.
    /// Test only: every edit of the editor and of an agent goes to the layers (layer model phase 9),
    /// so the flat write-back is kept for the tests that set a project up through the view.
    #[cfg(test)]
    pub(crate) fn run<F>(&mut self, command: F) -> bool
    where
        F: FnOnce(&Project) -> Result<Project, EditError>,
    {
        if self.edits_blocked() {
            return false;
        }
        match self.apply_command(command) {
            Ok(()) => true,
            Err(error) => {
                self.refuse(&error);
                false
            }
        }
    }

    /// Whether an edit from an agent has to wait, the same rule as [`Self::edits_blocked`] for a
    /// person, and why.
    pub fn agent_busy_reason(&self) -> Option<&'static str> {
        if self.export.is_some() {
            Some("an export is running")
        } else if self.is_holding() {
            Some("the user is dragging a control")
        } else {
            None
        }
    }

    /// Runs a command of an agent through the path a person's edit takes. The selection is dropped
    /// after a real change, because clip keys name clips of one project.
    /// Test only: every edit of the editor and of an agent goes to the layers (layer model phase 9),
    /// so the flat write-back is kept for the tests that set a project up through the view.
    #[cfg(test)]
    pub fn apply_agent_command<F>(&mut self, command: F) -> Result<(), EditError>
    where
        F: FnOnce(&Project) -> Result<Project, EditError>,
    {
        let revision = self.revision;
        self.apply_command(command)?;
        if self.revision != revision {
            self.selection = None;
            self.transition_selection = None;
            self.library.adopt_project_media(self.history.current());
        }
        Ok(())
    }

    /// [`EditorState::add_subtitle_layer`] for an agent, like [`EditorState::apply_agent_command`].
    pub fn add_agent_subtitle_layer(&mut self, subtitle: engine::SubtitleTrack, clips: Vec<engine::Clip>, layout: &SubtitleLayout) -> Result<(), EditError> {
        let revision = self.revision;
        self.add_subtitle_layer(subtitle, clips, layout)?;
        if self.revision != revision {
            self.selection = None;
            self.transition_selection = None;
            self.library.adopt_project_media(self.history.current());
        }
        Ok(())
    }

    /// The layer project behind [`EditorState::project`], the model the file, the render and the
    /// undo history hold.
    pub fn layers(&self) -> &engine::layer::LayerProject {
        self.history.layers()
    }

    /// Runs a command of [`engine::layer_edit`] for an agent, as one undo step; like
    /// [`EditorState::apply_agent_command`].
    pub fn apply_agent_layers(&mut self, command: impl FnOnce(&engine::layer::LayerProject) -> Result<engine::layer::LayerProject, engine::layer_edit::EditError>) -> Result<(), EditError> {
        let before = self.history.layers().clone();
        self.history.apply_layers(command)?;
        if *self.history.layers() != before {
            self.revision += 1;
            self.audio_revision = self.revision;
            self.extra_selection.clear();
            self.selection = None;
            self.transition_selection = None;
            self.library.adopt_project_media(self.history.current());
        }
        self.status = Status::Idle;
        Ok(())
    }

    /// Runs `change`, a flat edit of the markers, beats or motion tracks only, on the layer
    /// project for an agent ([`engine::layer_edit::change_extras_flat`]), like
    /// [`EditorState::apply_agent_layers`].
    pub fn apply_agent_extras(&mut self, change: impl FnOnce(&Project) -> Result<Project, EditError>) -> Result<(), EditError> {
        self.apply_agent_layers(|layers| engine::layer_edit::change_extras_flat(layers, change))
    }

    /// Sets a track's lock. Like the button, not an undo step and not heard by the audio.
    pub fn set_track_locked(&mut self, track: usize, locked: bool) -> Result<(), EditError> {
        if self.is_track_locked(track) == locked && track < self.project().tracks.len() {
            return Ok(());
        }
        self.history.set_track_locked(track, locked)?;
        self.revision += 1;
        self.status = Status::Idle;
        Ok(())
    }

    /// Goes back one step for an agent; false when there is none.
    pub fn agent_undo(&mut self) -> bool {
        let stepped = self.history.undo();
        if stepped {
            self.after_history_step();
        }
        stepped
    }

    /// Goes forward one step for an agent; false when there is none.
    pub fn agent_redo(&mut self) -> bool {
        let stepped = self.history.redo();
        if stepped {
            self.after_history_step();
        }
        stepped
    }

    /// Takes the lock of `file`, keeping one already held for it. False when another process has it.
    pub fn claim_project_lock(&mut self, file: &Path) -> bool {
        if self.project_lock.as_ref().is_some_and(|lock| d3d12_backend::same_file(lock.file(), file)) {
            return true;
        }
        match ProjectLock::acquire(file) {
            Ok(Some(lock)) => {
                self.project_lock = Some(lock);
                true
            }
            Ok(None) => false,
            // A folder that takes no lock file is no reason to refuse the project.
            Err(_) => {
                self.project_lock = None;
                true
            }
        }
    }

    /// Records an export an agent has just started and returns its job number.
    pub fn begin_agent_export(&mut self, out: PathBuf) -> u64 {
        self.agent_job_count += 1;
        let empty_slots = crate::export::empty_slot_list(self.project());
        self.agent_export = Some(AgentExport { job: self.agent_job_count, out, outcome: None, empty_slots });
        self.agent_job_count
    }

    /// Records how the running export ended, for the agent that started it.
    pub fn finish_agent_export(&mut self, outcome: &ExportOutcome) {
        if let Some(record) = self.agent_export.as_mut().filter(|record| record.outcome.is_none()) {
            record.outcome = Some(outcome.clone());
        }
    }

    pub fn agent_export(&self) -> Option<&AgentExport> {
        self.agent_export.as_ref()
    }

    /// Lets go of the project lock, for a project with no file.
    pub fn release_project_lock(&mut self) {
        self.project_lock = None;
    }

    pub fn add_track(&mut self, kind: TrackKind) {
        let command = self.add_row_command(kind);
        self.run_layers(command);
    }

    pub fn is_track_locked(&self, track: usize) -> bool {
        self.project().tracks.get(track).is_some_and(|target| target.locked)
    }

    /// Whether the selected clip sits on a locked track.
    pub fn selection_locked(&self) -> bool {
        self.selection.is_some_and(|key| self.is_track_locked(key.track))
    }

    /// Not an undo step. The project is dirty, because the flag is saved with it, but nothing that
    /// is heard changed, so the audio ring stays.
    pub fn toggle_track_locked(&mut self, track: usize) {
        if self.edits_blocked() {
            return;
        }
        let locked = self.is_track_locked(track);
        match self.history.set_track_locked(track, !locked) {
            Ok(()) => {
                self.revision += 1;
                self.status = Status::Idle;
            }
            Err(error) => self.refuse(&error),
        }
    }

    /// Removes `track` with its clips, as one undo step. The selection follows its clip down a
    /// place, or goes when its clip went with the track; requests naming tracks are dropped.
    pub fn remove_track(&mut self, track: usize) {
        if self.edits_blocked() {
            return;
        }
        let selection = self.selection;
        let transition = self.transition_selection;
        let done = match self.remove_row_command(track) {
            Ok(command) => self.run_layers(command),
            Err(error) => {
                self.refuse(&error);
                false
            }
        };
        if !done {
            return;
        }
        // The rows above move down one place; the view is rebuilt, so the selection is worked
        // out from what it was.
        (self.selection, self.transition_selection) = (selection, transition);
        self.selection = match self.selection {
            Some(key) if key.track == track => None,
            Some(key) if key.track > track => Some(ClipKey { track: key.track - 1, ..key }),
            other => other,
        };
        self.transition_selection = match self.transition_selection {
            Some(key) if key.track == track => None,
            Some(key) if key.track > track => Some(TransitionKey { track: key.track - 1, ..key }),
            other => other,
        };
        self.ui.font_file_request = None;
        self.ui.texture_file_request = None;
        self.ui.subtitle_export_request = None;
        self.ui.matte_import_request = None;
        self.ui.matte_fetch_request = None;
        self.ui.drop_batches.clear();
        self.ui.clip_menu = None;
    }

    pub fn toggle_track_hidden(&mut self, track: usize) {
        let hidden = self.project().tracks.get(track).is_some_and(|target| target.hidden);
        match self.hide_row_command(track, !hidden) {
            Ok(command) => {
                self.run_layers(command);
            }
            Err(error) => self.refuse(&error),
        }
    }

    /// Starts dragging the clip at `hit`, unless its track is locked, which the status then says.
    pub fn begin_clip_drag(&mut self, hit: ClipHit, press_time: Time) {
        if self.is_track_locked(hit.key.track) {
            self.refuse(&EditError::TrackLocked { track: hit.key.track });
            return;
        }
        self.drag = begin_drag(self.project(), hit, press_time);
    }

    /// Adds a clip of `duration` for `path` to `track`, at the free position nearest the playhead
    /// and selected. False, with a status, when it could not be added.
    fn place_clip(&mut self, track: usize, path: &Path, duration: Time) -> bool {
        if self.edits_blocked() {
            return false;
        }
        let Some(target) = self.project().tracks.get(track) else {
            self.refuse(&EditError::TrackNotFound { track });
            return false;
        };
        let Some(start) = nearest_free_start(target, None, duration, self.playhead) else {
            self.refuse(&EditError::NoRoom { track });
            return false;
        };
        let clip = new_clip(&path.to_string_lossy(), start, duration);
        if !self.run_add_clip(track, None, clip) {
            return false;
        }
        self.library.adopt_project_media(self.history.current());
        true
    }

    /// Adds a clip of [`DEFAULT_CLIP_DURATION`] for `path` to `track`.
    pub fn add_clip_from_file(&mut self, track: usize, path: &Path) {
        if self.place_clip(track, path, DEFAULT_CLIP_DURATION) {
            self.status = Status::Info(Message::Added(clip_label(&path.to_string_lossy()).to_owned()));
        }
    }

    /// Adds a file a background probe has read to `track`, as long as the stream it runs on. A file
    /// lacking the stream the track plays is refused: on an audio track a project holding one would
    /// not validate (`SourceHasNoAudio`), and a video track would have nothing to show. The status
    /// says why the stream is unusable when the probe knows.
    pub fn add_probed_file(&mut self, track: usize, path: &Path, probe: &MediaProbe) {
        let name = clip_label(&path.to_string_lossy()).to_owned();
        let Some(kind) = self.project().tracks.get(track).map(|target| target.kind) else {
            self.refuse(&EditError::TrackNotFound { track });
            return;
        };
        let Some(length) = self.stream_length(kind, &name, probe) else { return };
        if let Some(item) = item_from_probe(&path.to_string_lossy(), probe) {
            self.library.add(item);
        }
        let is_image = engine::is_image_source(&path.to_string_lossy());
        let fallback = if is_image { DEFAULT_IMAGE_DURATION } else { DEFAULT_CLIP_DURATION };
        if self.place_clip(track, path, length.unwrap_or(fallback)) {
            self.status = Status::Info(match length {
                Some(length) => Message::AddedWithLength { name, seconds: format!("{:.2}", length.ticks() as f64 / engine::TICKS_PER_SECOND as f64) },
                None if is_image => Message::Added(name),
                None => Message::AddedNoLength { name, seconds: DEFAULT_CLIP_DURATION.ticks() / engine::TICKS_PER_SECOND },
            });
        }
    }

    /// The stated length of the stream a track of `kind` plays, `Some(None)` when it states none.
    /// `None`, with a status, when the file has no such stream.
    fn stream_length(&mut self, kind: TrackKind, name: &str, probe: &MediaProbe) -> Option<Option<Time>> {
        let (present, stated, needed, problem) = match kind {
            // A sticker or text track shows a picture, as a video track does.
            TrackKind::Video | TrackKind::Sticker | TrackKind::Text => (probe.has_video, probe.video_duration, StreamKind::Video, probe.video_problem.as_deref()),
            TrackKind::Audio => (probe.has_audio, probe.audio_duration, StreamKind::Audio, probe.audio_problem.as_deref()),
        };
        if !present {
            self.status = Status::Refused(match problem {
                Some(reason) => Message::StreamUnusable { name: name.to_owned(), stream: needed, reason: reason.to_owned() },
                None => Message::StreamMissing { name: name.to_owned(), stream: needed },
            });
            return None;
        }
        Some(stated.filter(|length| *length > Time::ZERO))
    }

    /// Adds a dropped file that has been read, at the place its batch has reached. A file that
    /// cannot go there leaves the place as it is, for the next file of the batch.
    pub fn add_dropped_file(&mut self, path: &Path, probe: &MediaProbe) -> Option<ClipKey> {
        let (track, at) = self.ui.drop_batches.front().map(|batch| (batch.track, batch.at))?;
        let name = clip_label(&path.to_string_lossy()).to_owned();
        let own = if probe.has_video { TrackKind::Video } else { TrackKind::Audio };
        let kind = track.and_then(|index| self.project().tracks.get(index)).map_or(own, |target| target.kind);
        let duration = self.stream_length(kind, &name, probe)?;
        if let Some(item) = item_from_probe(&path.to_string_lossy(), probe) {
            self.library.add(item);
        }
        let media_kind = if kind == TrackKind::Audio { crate::media::MediaKind::Audio } else { crate::media::MediaKind::Video };
        let is_image = engine::is_image_source(&path.to_string_lossy());
        let item = MediaItem { source: path.to_string_lossy().into_owned(), name: name.clone(), kind: media_kind, duration: if is_image { Some(DEFAULT_IMAGE_DURATION) } else { duration }, estimated: is_image };
        let key = self.drop_media(&item, track, at)?;
        if duration.is_none() && !is_image {
            self.status = Status::Info(Message::AddedNoLength { name, seconds: DEFAULT_CLIP_DURATION.ticks() / engine::TICKS_PER_SECOND });
        }
        let end = self.project().tracks[key.track].clips[key.clip].end();
        if let (Some(batch), Some(end)) = (self.ui.drop_batches.front_mut(), end) {
            batch.track = Some(key.track);
            batch.at = end;
        }
        Some(key)
    }

    /// Whether a drag of an inspector control is previewing.
    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// Whether a timeline drag, a live edit or a time field drag is in progress.
    pub fn is_holding(&self) -> bool {
        self.drag.is_some() || self.layer_drag.is_some() || self.live.is_some() || self.ui.clip_field.is_some()
    }

    /// Refuses, with a status, what must not see the preview of a live edit as the project: saving
    /// it or starting from its revision. True while one is shown.
    pub fn refuse_while_live(&mut self) -> bool {
        if self.live.is_none() {
            return false;
        }
        self.status = Status::Info(Message::FinishDragFirst);
        true
    }

    /// Whether a held control was cancelled and the button is still down.
    pub fn hold_cancelled(&self) -> bool {
        self.hold_cancelled
    }

    /// No pointer button is down any more: ends what a hold left behind.
    pub fn pointer_released(&mut self) {
        self.commit_live();
        self.ui.clip_field = None;
        self.hold_cancelled = false;
        if self.shows_hold_refusal() {
            self.status = Status::Idle;
        }
    }

    /// Whether the status says a request has to wait for the hold, which only the release ends.
    fn shows_hold_refusal(&self) -> bool {
        self.status == Status::Info(Message::FinishDragFirst)
    }

    /// The revision audio has to follow: live previews do not count, the release does.
    pub fn audio_revision(&self) -> u64 {
        self.audio_revision
    }

    /// Shows the result of `command` on the project before the drag, without touching the history.
    /// A refused step goes to the status line and the last good one stays shown.
    /// Test only: every edit of the editor and of an agent goes to the layers (layer model phase 9),
    /// so the flat write-back is kept for the tests that set a project up through the view.
    #[cfg(test)]
    pub fn live_edit<F>(&mut self, command: F)
    where
        F: FnOnce(&Project) -> Result<Project, EditError>,
    {
        if self.hold_cancelled {
            return;
        }
        if self.live.is_none() && (self.export.is_some() || self.drag.is_some()) {
            self.edits_blocked();
            return;
        }
        match self.history.preview(command) {
            Ok(shown) => {
                let changed = shown != *self.project();
                let was_clean = self.live.as_ref().map_or(!self.is_dirty(), |live| live.was_clean);
                self.live = Some(LiveEdit { shown, was_clean });
                if changed {
                    self.revision += 1;
                }
                if !self.shows_hold_refusal() {
                    self.status = Status::Idle;
                }
            }
            Err(error) => self.refuse(&error),
        }
    }

    /// Ends the live edit, leaving at most one undo step.
    pub fn commit_live(&mut self) {
        let Some(live) = self.live.take() else { return };
        let unchanged = live.shown == *self.history.current();
        if let Err(error) = self.history.commit_view(&live.shown) {
            self.revision += 1;
            self.refuse(&error);
            return;
        }
        self.revision += 1;
        self.audio_revision = self.revision;
        if unchanged && live.was_clean {
            self.saved_revision = self.revision;
        }
    }

    /// Ends the live edit and shows the project as it was before the drag.
    pub fn cancel_live(&mut self) {
        let Some(live) = self.live.take() else { return };
        self.revision += 1;
        // Playback opened during the drag holds the preview, so audio has to follow this too.
        self.audio_revision = self.revision;
        if live.was_clean {
            self.saved_revision = self.revision;
        }
    }

    /// The command of `drag` with the pointer at `pointer_time`, pulled onto the edges of other
    /// clips, the playhead and zero, and the time to draw a guide line at. `free` turns snapping off
    /// for this moment, as holding Shift does. The preview and the release both use this, so they
    /// always agree.
    pub fn snapped_drag(&self, drag: &ClipDrag, pointer_time: Time, pointer_track: Option<usize>, free: bool) -> Snapped {
        let command = drag_command(drag, pointer_time, pointer_track);
        if self.ui.snap_off || free {
            return Snapped { command: clamp_trim(self.project(), command), guide: None };
        }
        let (purpose, playhead) = match drag.kind {
            DragKind::Move => (SnapPurpose::Move(drag.key), self.playhead()),
            DragKind::TrimStart | DragKind::TrimEnd => (SnapPurpose::Trim(drag.key), self.playhead()),
        };
        let points = self.cached_snap_points(purpose, self.revision, Some(playhead), || match purpose {
            SnapPurpose::Move(key) => snap_points(self.project(), Some(key), playhead),
            _ => trim_snap_points(self.project(), drag.key, playhead),
        });
        snap_command(self.project(), command, &points, snap_tolerance(self.view.pixels_per_second()))
    }

    /// The snap points for `purpose`, built by `build` unless the ones built last were for the same
    /// purpose, revision and playhead: a drag asks every frame, and the project does not change
    /// under it.
    fn cached_snap_points(&self, purpose: SnapPurpose, revision: u64, playhead: Option<Time>, build: impl FnOnce() -> Vec<Time>) -> std::rc::Rc<[Time]> {
        let mut cache = self.snap_cache.borrow_mut();
        if let Some(cached) = cache.as_ref().filter(|cached| cached.purpose == purpose && cached.revision == revision && cached.playhead == playhead) {
            return cached.points.clone();
        }
        let points: std::rc::Rc<[Time]> = build().into();
        *cache = Some(SnapCache { purpose, revision, playhead, points: points.clone() });
        points
    }

    /// Where a ruler press at `time` puts the playhead: on the nearest clip edge, marker or beat
    /// within the snap distance, unless snapping is off or `free`.
    pub fn snapped_scrub_time(&self, time: Time, free: bool) -> Time {
        if self.ui.snap_off || free {
            return time;
        }
        let points = self.cached_snap_points(SnapPurpose::Scrub, self.revision, None, || scrub_points(self.project()));
        snap_time(&points, time, snap_tolerance(self.view.pixels_per_second())).unwrap_or(time)
    }

    /// Where the marker of `drag` goes with the pointer at `time`: pulled onto a clip edge, beat or
    /// another marker, unless snapping is off or `free`.
    /// The points come from the project as it was at the press, without the dragged marker: the
    /// live project has it where the pointer just put it, and snapping to that would hold it back.
    pub fn snapped_marker_time(&self, drag: MarkerDrag, time: Time, free: bool) -> Time {
        if self.ui.snap_off || free {
            return time;
        }
        let points = self.cached_snap_points(SnapPurpose::Marker(drag.marker), drag.revision, None, || marker_drag_points(self.history.current(), drag.marker));
        snap_time(&points, time, snap_tolerance(self.view.pixels_per_second())).unwrap_or(time)
    }

    /// Where a library item dropped with its start at `at` begins: pulled onto a snap point by its
    /// start or end unless snapping is off or `free`. On `track` only a start the track really has
    /// free counts; `None` is a new track, where anything does. An unknown `duration` counts as the
    /// default.
    pub fn snapped_drop_time(&self, at: Time, duration: Option<Time>, track: Option<usize>, free: bool) -> Time {
        if self.ui.snap_off || free {
            return at;
        }
        let duration = duration.unwrap_or(DEFAULT_CLIP_DURATION);
        let points = snap_points(self.project(), None, self.playhead());
        let tolerance = snap_tolerance(self.view.pixels_per_second());
        match track {
            Some(track) => snap_onto_track(self.project(), track, &points, at, duration, tolerance),
            None => snap_span(&points, at, duration, tolerance).map_or(at, |(start, _)| start),
        }
    }

    /// Issues the command of a finished drag and selects the clip where it landed.
    pub fn finish_drag(&mut self, command: EditCommand) {
        self.drag = None;
        let landing = command.landing(self.project());
        if self.move_clip_out_of_its_layer(command, landing) {
            return;
        }
        let moved = match self.timeline_command(command, landing) {
            Ok(command) => self.run_layers(command),
            Err(error) => {
                self.refuse(&error);
                false
            }
        };
        if moved {
            self.selection = landing.and_then(|span| clip_at(self.project(), span.track, span.start));
        }
    }

    /// A time field of the selected clip, once its value is final.
    pub fn apply_clip_field(&mut self, field: ClipField) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        let Some(clip) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) else { return };
        let command = match field {
            ClipField::SourceIn(seconds) => {
                if let Some(source_in) = clamp_source_in(self.project(), key, crate::timecode::from_seconds(seconds)) {
                    self.run_clip(key, |project, key| trim_source_in(project, key, source_in));
                }
                return;
            }
            ClipField::Start(seconds) => EditCommand::Move { key, track: key.track, desired_start: crate::timecode::from_seconds(seconds) },
            // The field gives the source the moving part plays; the holds keep their length.
            ClipField::Duration(seconds) => {
                let holds = clip.duration.saturating_sub(clip.media_duration());
                // A freeze frame plays no source: the field is its timeline length.
                let length = if clip.freeze { crate::timecode::from_seconds(seconds) } else { clip.timeline_ticks(crate::timecode::from_seconds(seconds)) };
                EditCommand::TrimEnd { key, new_end: clip.start.saturating_add(holds).saturating_add(length) }
            }
        };
        let command = clamp_trim(self.project(), command);
        self.finish_drag(command);
    }

    /// Puts the selected clip back where it fits the frame, or a text at its natural size, as one undo step.
    pub fn reset_placement(&mut self) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        // A text goes back to its natural size in the middle, where its font size still counts.
        let text = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).and_then(|clip| clip.text.clone());
        let placement = text.and_then(|text| natural_placement(self.text_pixels(&text), self.output_pixels()));
        self.run_clip(key, |project, key| set_placement(project, key, placement));
    }

    /// Ticks from the start of clip `key` to the playhead, when the playhead is on it.
    pub fn playhead_offset(&self, key: ClipKey) -> Option<Time> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        (self.playhead >= clip.start && self.playhead < clip.start.saturating_add(clip.duration)).then(|| self.playhead.saturating_sub(clip.start))
    }

    fn output_aspect(&self) -> f64 {
        let output = &self.project().output;
        f64::from(output.width) / f64::from(output.height)
    }

    /// Width over height of `source`, or of the output until a probe says otherwise.
    pub fn source_aspect(&self, source: &str) -> f64 {
        let mut visuals = self.visuals.borrow_mut();
        let slot = visuals.slot(source);
        match visuals.view(slot) {
            SourceView::Known(facts) if facts.aspect > 0.0 => f64::from(facts.aspect),
            _ => self.output_aspect(),
        }
    }

    /// The frame rate of video `source` as `(num, den)` frames per second, once a probe said it.
    pub fn source_rate(&self, source: &str) -> Option<(i32, i32)> {
        let mut visuals = self.visuals.borrow_mut();
        let slot = visuals.slot(source);
        match visuals.view(slot) {
            SourceView::Known(facts) => facts.rate.filter(|(num, den)| *num > 0 && *den > 0),
            _ => None,
        }
    }

    /// Width over height of the picture of `clip`: that of its rasterized text for a text clip,
    /// else that of its source.
    pub fn clip_aspect(&self, clip: &Clip) -> f64 {
        if let Some(censor) = &clip.censor {
            // The box's own shape, in output pixels, stands for the shape of a source.
            return censor.aspect;
        }
        if clip.is_adjustment() {
            return self.project().output_aspect();
        }
        match &clip.text {
            Some(text) => self.text_shapes.borrow_mut().shape(&self.resolved_font(text), self.project().output.height).aspect,
            None => self.source_aspect(&clip.source),
        }
    }

    /// The font family text clip `key` asks for that is not installed, so the default font draws
    /// it; for a warning. `None` for a media clip or a font that is there.
    pub fn missing_font(&self, key: ClipKey) -> Option<String> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        let text = clip.text.as_ref()?;
        self.text_shapes.borrow_mut().shape(&self.resolved_font(text), self.project().output.height).missing_family
    }

    /// The first texture picture text clip `key` paints with that cannot be drawn, so its layer is
    /// left out; for a warning. `None` for a media clip or when every picture is there.
    pub fn missing_texture(&self, key: ClipKey) -> Option<String> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        missing_texture(&self.font_paths, clip.text.as_ref()?)
    }

    /// `text` with a font of an installed font pack as the file it is, found through
    /// [`Self::font_paths`] as the compositor finds it, whether or not the scan of the library has
    /// finished. A font pack not installed stays, so the shape names it as missing.
    pub fn resolved_font<'a>(&self, text: &'a TextContent) -> std::borrow::Cow<'a, TextContent> {
        match &text.font {
            engine::FontRef::Pack { pack, file } => match self.font_paths.font_pack_path(pack, file) {
                Ok(path) => std::borrow::Cow::Owned(TextContent { font: engine::FontRef::File { path: path.to_string_lossy().into_owned() }, ..text.clone() }),
                Err(_) => std::borrow::Cow::Borrowed(text),
            },
            _ => std::borrow::Cow::Borrowed(text),
        }
    }

    /// Whether the shape of the picture of `clip` is known: always for text, which is measured on
    /// the spot, and for media once the probe has said.
    fn clip_shape_known(&self, clip: &Clip) -> bool {
        !clip.names_file() || self.source_shape_known(&clip.source)
    }

    /// The value of a property of clip `key` shown in the panels, at the playhead when it is on the
    /// clip and at the start of the clip otherwise.
    pub fn property_shown(&self, key: ClipKey, property: ClipProperty) -> Option<f64> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        let on_clip = self.playhead_offset(key);
        let mut offset = on_clip.unwrap_or(Time::ZERO);
        if on_clip.is_some() {
            // On a keyframe the number shows the value of that keyframe, the one a change of it is compared with.
            let keys = clip.keyframes_of(&KeyframeTarget::Property(property)).unwrap_or_default();
            offset = nearest_keyframe_inside(keys, offset, self.keyframe_tolerance(), clip.duration).unwrap_or(offset);
        }
        Some(clip.property_at(property, offset, self.output_aspect(), self.clip_aspect(clip)))
    }

    /// The parameters of effect `effect` of clip `key` shown in the panels: those at the playhead,
    /// except that a parameter with a keyframe under the playhead shows the value of that keyframe.
    pub fn effect_params_shown(&self, key: ClipKey, effect: usize) -> Option<Map<String, Value>> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        let target = clip.effects.get(effect)?;
        let on_clip = self.playhead_offset(key);
        let offset = on_clip.unwrap_or(Time::ZERO);
        let mut params = engine::effects_at(std::slice::from_ref(target), offset).first()?.params.clone();
        if on_clip.is_some() {
            for (name, keys) in &target.keyframes {
                let Some(near) = nearest_keyframe_inside(keys, offset, self.keyframe_tolerance(), clip.duration) else { continue };
                if let Some(number) = sample_keyframes(keys, near).and_then(serde_json::Number::from_f64) {
                    params.insert(name.clone(), Value::Number(number));
                }
            }
        }
        Some(params)
    }

    /// Whether the place of clip `key` can be changed: it has one, or the probe of its source has
    /// said what shape the picture is. Without either, the fit of the moment is that of the output,
    /// and a place made from it would keep the wrong shape.
    pub fn placement_ready(&self, key: ClipKey) -> bool {
        let Some(clip) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) else { return false };
        clip.placement.is_some() || self.clip_shape_known(clip)
    }

    /// Whether the probe of `source` has said what shape its picture is.
    fn source_shape_known(&self, source: &str) -> bool {
        let mut visuals = self.visuals.borrow_mut();
        let slot = visuals.slot(source);
        matches!(visuals.view(slot), SourceView::Known(facts) if facts.aspect > 0.0)
    }

    /// The aspects of the output and of the source of clip `key`, width over height.
    fn aspects_of(&self, key: ClipKey) -> (f64, f64) {
        let output = self.output_aspect();
        match self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) {
            Some(clip) => (output, self.clip_aspect(clip)),
            None => (output, output),
        }
    }

    /// `project` with clip `key` given the place it has now, when it has none, so a keyframe or a
    /// value of one number does not leave the others to the fit of the moment. Refused while the
    /// shape of the source is not known.
    fn with_placement(&self, project: &Project, key: ClipKey) -> Result<Project, EditError> {
        let Some(clip) = project.tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) else {
            return Err(EditError::ClipNotFound { key });
        };
        if clip.placement.is_some() {
            return Ok(project.clone());
        }
        if !self.clip_shape_known(clip) {
            return Err(EditError::NoPlacement { key });
        }
        let placement = clip.transform_at(Time::ZERO).placement_now(self.output_aspect(), self.clip_aspect(clip));
        set_placement(project, key, Some(placement))
    }

    /// The place [`Self::with_placement`] would give clip `key` of `project`, when it has none
    /// yet; `None` when it has one.
    fn needed_placement(&self, project: &Project, key: ClipKey) -> Result<Option<engine::ClipPlacement>, EditError> {
        if clip_in(project, key)?.placement.is_some() {
            return Ok(None);
        }
        let placed = self.with_placement(project, key)?;
        Ok(clip_in(&placed, key)?.placement)
    }

    /// Adds a keyframe of `target` at the playhead with the value shown, or removes the one there.
    /// `value` is what the row shows, for a property or parameter of a clip on the screen.
    pub fn toggle_keyframe(&mut self, key: ClipKey, target: KeyframeTarget, value: f64) {
        let Some(at) = self.playhead_offset(key) else { return };
        if let Some(existing) = self.keyframe_at_playhead(key, &target) {
            self.run_clip(key, |project, key| remove_keyframe(project, key, &target, existing.at));
            return;
        }
        let needs_placement = matches!(&target, KeyframeTarget::Property(property) if property.is_placement());
        let base = needs_placement.then(|| self.needed_placement(self.project(), key));
        self.run_clip(key, |project, key| match base {
            Some(Ok(placement)) => set_keyframe(&placed(project, key, placement)?, key, &target, at, value, None),
            Some(Err(error)) => Err(error),
            None => set_keyframe(project, key, &target, at, value, None),
        });
    }

    /// Sets how the keyframe of `target` under the playhead moves on to the next one.
    pub fn set_keyframe_easing(&mut self, key: ClipKey, target: KeyframeTarget, easing: Easing) {
        let Some(found) = self.keyframe_at_playhead(key, &target) else { return };
        self.run_clip(key, |project, key| set_keyframe(project, key, &target, found.at, found.value, Some(easing)));
    }

    /// How far from a keyframe the playhead still counts as on it.
    pub fn keyframe_tolerance(&self) -> Time {
        keyframe_tolerance(self.project().output.frame_rate.frame_duration())
    }

    /// The keyframe of `target` of clip `key` that the playhead is on, within half an output frame:
    /// the playhead is a raw tick, and a keyframe was put where a frame was.
    pub fn keyframe_at_playhead(&self, key: ClipKey, target: &KeyframeTarget) -> Option<Keyframe> {
        let at = self.playhead_offset(key)?;
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        let keys = clip.keyframes_of(target)?;
        let near = nearest_keyframe_inside(keys, at, self.keyframe_tolerance(), clip.duration)?;
        keys.iter().find(|keyframe| keyframe.at == near).copied()
    }

    /// Ticks from the start of clip `key` to the playhead, also when it is before or after the clip.
    pub fn playhead_position(&self, key: ClipKey) -> Option<Time> {
        let clip = self.project().tracks.get(key.track)?.clips.get(key.clip)?;
        Some(self.playhead.saturating_sub(clip.start))
    }

    /// The ticks of the keyframes of `target` of clip `key` before and after the playhead, inside the clip.
    pub fn keyframe_neighbors_of(&self, key: ClipKey, target: &KeyframeTarget) -> (Option<Time>, Option<Time>) {
        let Some(clip) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) else { return (None, None) };
        let Some(keys) = clip.keyframes_of(target) else { return (None, None) };
        keyframe_neighbors(keys, self.playhead.saturating_sub(clip.start), self.keyframe_tolerance(), clip.duration)
    }

    /// Moves the playhead onto the keyframe at `at` ticks from the start of clip `key`, when that
    /// is inside the clip.
    pub fn jump_to_keyframe(&mut self, key: ClipKey, at: Time) {
        let Some(clip) = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)) else { return };
        if at >= Time::ZERO && at < clip.duration {
            let target = clip.start.saturating_add(at);
            self.scrub_to(target);
            self.end_scrub();
        }
    }

    /// Changes `property` of clip `key` to `value`, at the playhead if it has keyframes there.
    pub fn live_motion_value(&mut self, key: ClipKey, property: ClipProperty, value: f64) {
        let at = self.playhead_offset(key).unwrap_or(Time::ZERO);
        // From the project the drag started from: a drag is many edits of one step, and the one that
        // has the place already would no longer say that this one needs it.
        let needs_placement = property.is_placement() && self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_some_and(|clip| clip.placement.is_none());
        let base = needs_placement.then(|| self.needed_placement(self.history.current(), key));
        let (output_aspect, source_aspect) = self.aspects_of(key);
        self.live_clip(key, |project, key| match base {
            Some(Ok(placement)) => set_motion_value(&placed(project, key, placement)?, key, property, at, value, output_aspect, source_aspect),
            Some(Err(error)) => Err(error),
            None => set_motion_value(project, key, property, at, value, output_aspect, source_aspect),
        });
    }

    /// Sets effect `effect` of the selected clip from the parameters shown at the playhead.
    pub fn live_effect_params_shown(&mut self, effect: usize, params: Map<String, Value>) {
        let Some(key) = self.selection else { return };
        let at = self.playhead_offset(key).unwrap_or(Time::ZERO);
        self.live_clip(key, |project, key| set_effect_params_at(project, key, effect, params, at));
    }

    /// Puts effect `effect` of the selected clip back to its defaults, keyframes included.
    pub fn reset_effect(&mut self, effect: usize) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        self.run_clip(key, |project, key| {
            let mut next = set_effect_params(project, key, effect, Map::new())?;
            next.tracks[key.track].clips[key.clip].effects[effect].keyframes.clear();
            Ok(next)
        });
    }

    /// The source time from where clip `key` begins to the end of its stream, when a probe stated
    /// the length of that stream.
    pub fn source_remaining(&self, key: ClipKey) -> Option<Time> {
        let track = self.project().tracks.get(key.track)?;
        let clip = track.clips.get(key.clip)?;
        // A text or censor clip names no file, so there is nothing to ask the library about.
        if !clip.names_file() {
            return None;
        }
        let length = self.library.probed_duration(&clip.source, track.kind)?;
        Some(length.saturating_sub(clip.source_in)).filter(|left| *left > Time::ZERO)
    }

    /// Sets the size of the output, as the nearest size encoders take.
    pub fn set_output_size(&mut self, width: u32, height: u32) {
        let (width, height) = (even_side(width), even_side(height));
        self.run_output(Output { width, height, ..self.project().output.clone() });
    }

    /// Sets the output to `output` as one undo step; a refusal goes to the status line.
    fn run_output(&mut self, output: Output) {
        match self.output_command(output) {
            Ok(command) => {
                self.run_layers(command);
            }
            Err(error) => self.refuse(&error),
        }
    }

    /// Sets the output frame rate.
    pub fn set_frame_rate(&mut self, frame_rate: FrameRate) {
        self.run_output(Output { frame_rate, ..self.project().output.clone() });
    }

    pub fn set_muted(&mut self, muted: bool) {
        let Some(key) = self.selected_for(ClipAction::Mute) else { return };
        self.run_clip(key, |project, key| set_muted(project, key, muted));
    }

    /// Plays the selected clip backwards, or forwards again: one undo step.
    pub fn set_reverse(&mut self, reverse: bool) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        self.run_clip(key, |project, key| engine::set_reverse(project, key, reverse));
    }

    pub fn live_gain(&mut self, gain_db: f64) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| set_gain(project, key, gain_db));
    }

    /// Sets the speed of the selected clip, keeping its source range: see [`engine::set_speed`]. A
    /// drag that overshoots lands on the limit of [`speed_limits`] instead of being refused. The
    /// limit comes from the project before the drag, which is what the edit starts from.
    pub fn live_speed(&mut self, speed: f64) {
        let Some(key) = self.selection else { return };
        let speed = speed_limits(self.history.current(), key).map_or(speed, |(lowest, highest)| speed.max(lowest).min(highest));
        self.live_clip(key, |project, key| set_speed(project, key, speed));
    }

    /// Sets the noise reduction method of the selected clip, keeping its strength: one undo step.
    pub fn set_denoise_mode(&mut self, mode: engine::DenoiseMode) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| {
            let denoise = engine::ClipDenoise { mode, ..clip_in(project, key)?.denoise };
            engine::set_denoise(project, key, denoise)
        });
    }

    /// Moves the noise reduction strength of the selected clip, merged like the other sliders.
    pub fn live_denoise_strength(&mut self, strength: f64) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| {
            let denoise = engine::ClipDenoise { strength, ..clip_in(project, key)?.denoise };
            engine::set_denoise(project, key, denoise)
        });
    }

    /// Sets the background removal model of the selected clip, keeping its other settings: one
    /// undo step.
    pub fn set_matte_model(&mut self, model: engine::MatteModel) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| {
            let matte = engine::ClipMatte { model, ..clip_in(project, key)?.matte };
            engine::set_matte(project, key, matte)
        });
    }

    /// Sets the whole background removal of the selected clip as one undo step (a check box).
    pub fn set_matte(&mut self, matte: engine::ClipMatte) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| engine::set_matte(project, key, matte));
    }

    /// Sets or removes the motion path of the selected clip, as one undo step.
    pub fn set_motion_path(&mut self, path: Option<engine::MotionPath>) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| engine::set_motion_path(project, key, path));
    }

    /// Gives the selected still image a slow zoom or pan, see [`engine::set_ken_burns`]: one undo step.
    /// A random move is the clip's own, so it stays the same until the clip changes.
    pub fn ken_burns(&mut self, preset: engine::KenBurnsPreset, strength: f64) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        let (output_aspect, source_aspect) = self.aspects_of(key);
        let seed = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).map_or(0, |clip| engine::ken_burns_clip_seed(&clip.source, clip.start.ticks()));
        self.run_clip(key, |project, key| engine::set_ken_burns(project, key, preset, strength, seed, output_aspect, source_aspect));
    }

    /// Moves a slider of the background removal of the selected clip, merged like the other sliders.
    pub fn live_matte(&mut self, matte: engine::ClipMatte) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| engine::set_matte(project, key, matte));
    }

    /// The file a source of the project reads, as the thumbnails resolve it.
    pub fn source_file(&self, source: &str) -> PathBuf {
        self.visuals.borrow().source_path(source)
    }

    /// Starts detecting the beats of the source of clip `key`; they are written to the source, so
    /// to every clip of it, as one undo step, when ready. A file already analysed gives them at once.
    /// Refused on a locked track, and on a still or text, which have no sound.
    pub fn detect_beats(&mut self, key: ClipKey) {
        let Ok(clip) = clip_in(self.project(), key) else { return };
        if clip.is_still() {
            return;
        }
        if self.is_track_locked(key.track) {
            self.refuse(&EditError::TrackLocked { track: key.track });
            return;
        }
        let source = clip.source.clone();
        let path = self.source_file(&source);
        // A file analysed already is written at once, as the user's own step.
        if let BeatStatus::Ready(analysis) = self.beats.start(&path) {
            self.beat_requests.retain(|request| request.source != source);
            self.write_beats(&source, &analysis);
            return;
        }
        if !self.beat_requests.iter().any(|request| request.source == source) {
            self.beat_requests.push(BeatRequest { source, path });
        }
        self.poll_beats();
    }

    /// The request of the source of clip `key`, if one waits.
    fn beat_request_of(&self, key: ClipKey) -> Option<usize> {
        let source = &clip_in(self.project(), key).ok()?.source;
        self.beat_requests.iter().position(|request| request.source == *source)
    }

    /// Stops the detection started for the source of clip `key`.
    pub fn cancel_beats(&mut self, key: ClipKey) {
        let Some(index) = self.beat_request_of(key) else { return };
        let request = self.beat_requests.remove(index);
        if !self.beat_requests.iter().any(|other| other.path == request.path) {
            self.beats.cancel(&request.path);
        }
    }

    /// How far the detection started for the source of clip `key` is, from 0 to 1, while it runs.
    pub fn beat_progress(&mut self, key: ClipKey) -> Option<f32> {
        let path = self.beat_requests[self.beat_request_of(key)?].path.clone();
        match self.beats.status(&path) {
            BeatStatus::Running(progress) => Some(progress),
            _ => None,
        }
    }

    /// Writes the beats of `analysis` to `source` as one undo step and says so on the status line.
    fn write_beats(&mut self, source: &str, analysis: &engine::beats::BeatAnalysis) {
        let beats = analysis.clip_beats();
        let (count, tempo) = (beats.beats.len(), beats.tempo);
        if self.run_extras(|project| engine::set_source_beats(project, source, beats)) {
            self.status = Status::Info(if count == 0 { Message::BeatsNotFound } else { Message::BeatsFound { count, tempo: tempo_text(tempo) } });
        }
    }

    /// Writes the beats of finished detections to the sources they were started for, and says
    /// whether any still runs. A source no clip plays any more gets nothing; the result stays
    /// cached, so starting again on it is instant. While edits wait (a drag or an export) finished
    /// results wait too. A result that arrives while there is a step to redo is not written either,
    /// as that edit would throw the redo step away: the status line says so, and Detect beats
    /// writes the cached result at once.
    pub fn poll_beats(&mut self) -> bool {
        let blocked = self.export.is_some() || self.is_holding();
        let mut index = 0;
        while index < self.beat_requests.len() {
            let request = self.beat_requests[index].clone();
            let status = self.beats.status(&request.path);
            if matches!(status, BeatStatus::Running(_)) || (blocked && !matches!(status, BeatStatus::Idle)) {
                index += 1;
                continue;
            }
            self.beat_requests.remove(index);
            let current = self.project().plays_source_sound(&request.source);
            match status {
                BeatStatus::Ready(_) if current && self.can_redo() => self.status = Status::Info(Message::BeatsKeptForRedo),
                BeatStatus::Ready(analysis) if current => self.write_beats(&request.source, &analysis),
                BeatStatus::Failed(message) if current => self.status = Status::Error(Message::BeatsFailed(message)),
                _ => {}
            }
        }
        self.beats.running()
    }

    /// Starts detecting the scene cuts of video clip `key`, reading `decode_path` (its file or the
    /// proxy); when found, the clip is split at them, or with `markers_only` markers are added
    /// there, as one undo step. One detection runs at a time: a new one replaces it.
    pub fn detect_scenes(&mut self, decode_path: PathBuf, key: ClipKey, markers_only: bool) {
        let Ok(clip) = clip_in(self.project(), key) else { return };
        if clip.is_still() || !self.project().tracks[key.track].kind.shows_picture() {
            return;
        }
        if !markers_only && self.is_track_locked(key.track) {
            self.refuse(&EditError::TrackLocked { track: key.track });
            return;
        }
        let clip = clip.clone();
        self.cancel_scenes();
        let range = crate::scenes::SceneRange { path: decode_path, from: clip.source_in, to: clip.source_end() };
        self.scenes.start(&range);
        self.scene_request = Some(SceneRequest { key, clip, range, markers_only });
        self.poll_scenes();
    }

    /// Stops the running scene detection.
    pub fn cancel_scenes(&mut self) {
        if let Some(request) = self.scene_request.take() {
            self.scenes.cancel(&request.range);
        }
    }

    /// The clip of the running scene detection and how far it is, from 0 to 1.
    pub fn scene_progress(&self) -> Option<(ClipKey, f32)> {
        let request = self.scene_request.as_ref()?;
        match self.scenes.status(&request.range) {
            crate::scenes::SceneStatus::Running(progress) => Some((request.key, progress)),
            _ => None,
        }
    }

    /// Applies a finished scene detection, and says whether one still runs or waits. While edits
    /// wait (a drag or an export) the result waits too.
    pub fn poll_scenes(&mut self) -> bool {
        use crate::scenes::SceneStatus;
        let Some(request) = self.scene_request.clone() else { return false };
        let status = self.scenes.status(&request.range);
        if matches!(status, SceneStatus::Running(_)) || ((self.export.is_some() || self.is_holding()) && !matches!(status, SceneStatus::Idle)) {
            return true;
        }
        self.cancel_scenes();
        match status {
            SceneStatus::Ready(cuts) => self.apply_scene_cuts(&request, &cuts),
            SceneStatus::Failed(message) => self.status = Status::Error(Message::ScenesFailed(message)),
            _ => {}
        }
        false
    }

    /// Splits the clip of `request` at `cuts` (source times), or adds markers there: one undo step.
    fn apply_scene_cuts(&mut self, request: &SceneRequest, cuts: &[Time]) {
        if clip_in(self.project(), request.key).ok() != Some(&request.clip) {
            self.status = Status::Info(Message::ScenesStale);
            return;
        }
        let times = crate::scenes::timeline_cuts(&request.clip, cuts);
        if times.is_empty() {
            self.status = Status::Info(Message::ScenesNone);
            return;
        }
        if request.markers_only {
            let count = times.len();
            if self.run_extras(|project| times.iter().try_fold(project.clone(), |next, &at| engine::add_marker(&next, engine::Marker::at(at)))) {
                self.status = Status::Info(Message::ScenesMarked { count });
            }
        } else {
            let mut count = 0;
            let key = request.key;
            if self.run_clip(key, |project, key| engine::split_clip_at_times(project, key, &times).map(|(next, made)| {
                count = made;
                next
            })) {
                self.status = Status::Info(Message::ScenesSplit { count });
            }
        }
    }

    /// Lays the clips of the track of `key`, from that clip on, out on the beats the clips of the
    /// other tracks play, a cut every `every` beats (see [`engine::arrange_on_beats`]): one undo
    /// step. Without such beats the status line says so.
    pub fn arrange_on_beats(&mut self, key: ClipKey, every: usize) {
        if self.is_track_locked(key.track) {
            self.refuse(&EditError::TrackLocked { track: key.track });
            return;
        }
        let beats = crate::beats::timeline_beats(self.project(), key.track);
        if beats.is_empty() {
            self.status = Status::Info(Message::ArrangeNoBeats);
            return;
        }
        let arranged = match beat_layers(self.project(), key) {
            Ok(Some(ids)) => self.run_layers(|layers| engine::layer_edit::arrange_layers_on_beats(layers, &ids, &beats, every)).then_some(ids.len()),
            // A sound track has no layers: its clips are laid out on the track alone.
            Ok(None) => {
                let count = self.project().tracks.get(key.track).map_or(0, |track| track.clips.len().saturating_sub(key.clip));
                match audio_beats_command(self.project(), key, beats, every) {
                    Ok(command) => self.run_layers(command).then_some(count),
                    Err(error) => {
                        self.refuse(&error);
                        None
                    }
                }
            }
            Err(error) => {
                self.refuse(&error);
                None
            }
        };
        if let Some(count) = arranged {
            self.status = Status::Info(Message::ArrangedOnBeats { count });
        }
    }

    /// Starts tracking motion track `track_id` from its sample at `from` (see
    /// [`crate::tracking::RunRequest::for_track`] for the default) in `direction`, reading
    /// `decode_path` (the file of the track, or its proxy). Answers the job id.
    pub fn start_tracking(&mut self, decode_path: PathBuf, track_id: u32, from: Option<Time>, direction: crate::tracking::Direction, rotation: bool, mode: crate::tracking::TrackMode) -> Result<u64, String> {
        let request = self.track_request(track_id, from, direction, rotation, mode)?;
        self.start_track_request(decode_path, request)
    }

    /// The run of motion track `track_id` from its sample at `from`, see
    /// [`crate::tracking::RunRequest::for_track`], with the tracker `mode` (refused when the robust
    /// tracker's model is not installed).
    pub fn track_request(&self, track_id: u32, from: Option<Time>, direction: crate::tracking::Direction, rotation: bool, mode: crate::tracking::TrackMode) -> Result<crate::tracking::RunRequest, String> {
        let track = self.project().motion_track(track_id).ok_or_else(|| EditError::MotionTrackNotFound { id: track_id }.to_string())?;
        crate::tracking::RunRequest::for_track(track, from, direction, rotation)?.with_mode(mode, &crate::project_file::package_roots())
    }

    /// Starts `request`, reading `decode_path`. Answers the job id.
    pub fn start_track_request(&mut self, decode_path: PathBuf, request: crate::tracking::RunRequest) -> Result<u64, String> {
        use crate::tracking::{FileFrames, FrameSource};
        let id = self.tracking.start(request, move || FileFrames::open(&decode_path).map(|frames| Box::new(frames) as Box<dyn FrameSource>))?;
        self.last_track_job = Some(id);
        Ok(id)
    }

    /// Tracks motion track `track_id` both ways from its sample at `from` (by default the last
    /// sample placed by hand): forwards first, then, once that run is written, backwards from the
    /// same sample, as [`Self::poll_tracking`] starts it. One track takes one run at a time, so the
    /// two cannot go together. A forward run that is stopped, fails or no longer fits does not go
    /// on. Answers the forward job.
    pub fn start_tracking_both(&mut self, decode_path: PathBuf, track_id: u32, from: Option<Time>, rotation: bool, mode: crate::tracking::TrackMode) -> Result<u64, String> {
        let request = self.track_request(track_id, from, crate::tracking::Direction::Forward, rotation, mode)?;
        let start = request.start.source_time;
        let job = self.start_track_request(decode_path.clone(), request)?;
        self.track_chain.push(ChainedRun { after: job, decode_path, track_id, from: start, rotation, mode });
        Ok(job)
    }

    /// Whether a backward run waits for forward job `job` to end.
    pub fn has_chained_run(&self, job: u64) -> bool {
        self.track_chain.iter().any(|chained| chained.after == job)
    }

    /// Starts the backward run that waited for job `id`, when its outcome lets it go on.
    fn go_on_with_chain(&mut self, id: u64, outcome: &str) {
        let Some(index) = self.track_chain.iter().position(|chained| chained.after == id) else { return };
        let chained = self.track_chain.remove(index);
        if !matches!(outcome, "done" | "lost") {
            return;
        }
        let started = self.track_request(chained.track_id, Some(chained.from), crate::tracking::Direction::Backward, chained.rotation, chained.mode).and_then(|request| self.start_track_request(chained.decode_path, request));
        match started {
            Ok(job) => {
                self.chained_track_jobs.insert(id, job);
                while self.chained_track_jobs.len() > MAX_TRACK_REPORTS {
                    self.chained_track_jobs.pop_first();
                }
            }
            // The sample both runs start from changed or went after the forward run was written:
            // the track changed under the chain, as a stale run.
            Err(_) if self.project().motion_track(chained.track_id).is_none_or(|track| !track.samples.iter().any(|s| s.source_time == chained.from)) => {
                self.status = Status::Error(Message::TrackingStale);
                self.chained_track_stale.insert(id);
                while self.chained_track_stale.len() > MAX_TRACK_REPORTS {
                    self.chained_track_stale.pop_first();
                }
            }
            Err(message) => self.status = Status::Error(Message::TrackingFailed(message)),
        }
    }

    /// Writes the samples of finished tracker runs, each as one undo step, says so on the status
    /// line and keeps a report (the last [`MAX_TRACK_REPORTS`]); says whether a run still goes.
    /// While edits wait (a drag or an export) finished runs wait too. A cancelled run writes the
    /// samples it made. A run whose track changed under it ([`engine::fit_track_run`]) writes
    /// nothing, and one cut by a box placed by hand meanwhile writes what lies before that box.
    pub fn poll_tracking(&mut self) -> bool {
        if self.export.is_some() || self.is_holding() {
            return self.tracking.running();
        }
        for (id, track_id, result) in self.tracking.take_finished() {
            let report = match result {
                Ok(result) => {
                    let run = match engine::fit_track_run(self.project(), &result.track_run()) {
                        Ok(run) => run,
                        Err(error) => {
                            self.status = Status::Error(Message::TrackingStale);
                            let report = crate::tracking::RunReport { track_id, outcome: "stale", count: 0, last: None, message: Some(error.to_string()) };
                            self.keep_track_report(id, report);
                            self.go_on_with_chain(id, "stale");
                            continue;
                        }
                    };
                    let count = run.samples.len();
                    let written = count == 0 || self.run_extras(|project| engine::apply_track_run(project, &run));
                    let end = match result.end {
                        engine::tracker::RunEnd::Lost if !run.lost => engine::tracker::RunEnd::Finished,
                        end => end,
                    };
                    let (outcome, message) = match (written, end) {
                        (false, _) => ("failed", Some(format!("motion track {} could not take the samples", run.track_id))),
                        (true, engine::tracker::RunEnd::Finished) => ("done", None),
                        (true, engine::tracker::RunEnd::Lost) => ("lost", None),
                        (true, engine::tracker::RunEnd::Cancelled) => ("cancelled", None),
                    };
                    if written {
                        self.status = match outcome {
                            "lost" => Status::Error(Message::TrackingLost { count }),
                            "cancelled" => Status::Info(Message::TrackingCancelled { count }),
                            _ => Status::Info(Message::TrackingDone { count }),
                        };
                    }
                    crate::tracking::RunReport { track_id: run.track_id, outcome, count: if written { count } else { 0 }, last: run.samples.last().copied(), message }
                }
                Err(message) => {
                    self.status = Status::Error(Message::TrackingFailed(message.clone()));
                    crate::tracking::RunReport { track_id, outcome: "failed", count: 0, last: None, message: Some(message) }
                }
            };
            let outcome = report.outcome;
            self.keep_track_report(id, report);
            self.go_on_with_chain(id, outcome);
        }
        self.tracking.running()
    }

    /// Keeps the report of tracker job `id`, forgetting the oldest past [`MAX_TRACK_REPORTS`].
    fn keep_track_report(&mut self, id: u64, report: crate::tracking::RunReport) {
        self.track_reports.insert(id, report);
        while self.track_reports.len() > MAX_TRACK_REPORTS {
            self.track_reports.pop_first();
        }
    }

    /// Takes the beats off the source of clip `key`, so off every clip of it: one undo step.
    pub fn clear_beats(&mut self, key: ClipKey) {
        self.cancel_beats(key);
        self.run_clip(key, |project, key| engine::set_beats(project, key, engine::ClipBeats::default()));
    }

    /// Adds a marker at the playhead: one undo step.
    pub fn add_marker_at_playhead(&mut self) {
        let at = self.playhead;
        self.run_extras(|project| engine::add_marker(project, engine::Marker::at(at)));
    }

    /// Moves marker `marker` while it is dragged; the release makes it one undo step.
    pub fn live_marker(&mut self, marker: usize, at: Time) {
        self.live_layers(|layers| engine::layer_edit::change_extras_flat(layers, |project| engine::move_marker(project, marker, at.max(Time::ZERO))));
    }

    pub fn remove_marker(&mut self, marker: usize) {
        self.run_extras(|project| engine::remove_marker(project, marker));
    }

    /// Changes the label and colour of marker `marker`, leaving its time: one undo step.
    pub fn set_marker(&mut self, marker: usize, label: String, color: Option<engine::Rgba>) {
        self.run_extras(|project| engine::set_marker(project, marker, label, color));
    }

    /// Gives the selected clip the pitch and audio filter of `preset`: one undo step.
    pub fn apply_voice_preset(&mut self, preset: engine::VoicePreset) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| {
            let next = engine::set_voice(project, key, preset.voice())?;
            engine::set_audio_filter(&next, key, preset.audio_filter())
        });
    }

    /// Moves the pitch shift of the selected clip, keeping its audio filter, merged like the other
    /// sliders.
    pub fn live_pitch(&mut self, semitones: f64) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| {
            clip_in(project, key)?;
            engine::set_voice(project, key, engine::ClipVoice { semitones })
        });
    }

    /// Sets the audio filter of the selected clip (a built-in id or `"<pack id>/<item id>"`), or
    /// removes it with `None`, keeping its pitch: one undo step.
    pub fn set_audio_filter(&mut self, filter: Option<String>) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| engine::set_audio_filter(project, key, filter.clone()));
    }

    /// Moves the value of plugin parameter `id` of the selected clip's audio filter, merged like the
    /// other sliders. A value the plugin does not take is refused with an error, never clamped.
    pub fn live_audio_filter_param(&mut self, id: &str, value: f64) {
        let Some(key) = self.selection else { return };
        let table = self.audio_filter_library.table();
        self.live_clip(key, |project, key| {
            let mut params = clip_in(project, key)?.audio_filter_params.clone();
            params.insert(id.to_owned(), value);
            engine::set_audio_filter_params(project, key, params, &table)
        });
    }

    /// Gives plugin parameter `id` of the selected clip back the preset's value: one undo step.
    pub fn reset_audio_filter_param(&mut self, id: &str) {
        let Some(key) = self.selection else { return };
        let table = self.audio_filter_library.table();
        self.run_clip(key, |project, key| {
            let mut params = clip_in(project, key)?.audio_filter_params.clone();
            params.remove(id);
            engine::set_audio_filter_params(project, key, params, &table)
        });
    }

    pub fn live_fades(&mut self, fade_in: Time, fade_out: Time) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| set_fades(project, key, fade_in, fade_out));
    }

    pub fn live_effect_params(&mut self, effect: usize, params: Map<String, Value>) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| set_effect_params(project, key, effect, params));
    }

    pub fn live_transition(&mut self, track: usize, after_clip: usize, params: Map<String, Value>, duration: Time) {
        match self.transition_command(track, after_clip, move |project, track, after_clip| set_transition_params(project, track, after_clip, params.clone(), duration)) {
            Ok(command) => self.live_layers(command),
            Err(error) => self.refuse(&error),
        }
    }

    /// Runs `change` on the transition after clip `after_clip` of row `track` as one undo step
    /// ([`Self::transition_command`]); a refusal goes to the status line.
    fn run_transition(&mut self, track: usize, after_clip: usize, change: impl Fn(&Project, usize, usize) -> Result<Project, EditError> + 'static) -> bool {
        match self.transition_command(track, after_clip, change) {
            Ok(command) => self.run_layers(command),
            Err(error) => {
                self.refuse(&error);
                false
            }
        }
    }

    /// Trims the selected clip so it starts at the playhead.
    pub fn trim_start_to_playhead(&mut self) {
        let Some(key) = self.selected_for(ClipAction::Trim) else { return };
        let at = self.playhead;
        // At another speed the start rounds up to a grid, which from the last grid of a clip is
        // at or past its end: nothing would be left of it.
        let lands_inside = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_some_and(|clip| clip.end().is_some_and(|end| clip.snapped_start(at) < end));
        if !self.playhead_inside(key) || !lands_inside {
            self.status = Status::Info(Message::NothingAtPlayhead);
            return;
        }
        if self.run_clip(key, |project, key| trim_start(project, key, at)) {
            // A trim keeps the order of the clips, and at another speed lands near `at`, not on it.
            self.selection = Some(key);
        }
    }

    /// Trims the selected clip so it ends at the playhead.
    pub fn trim_end_to_playhead(&mut self) {
        let Some(key) = self.selected_for(ClipAction::Trim) else { return };
        let at = self.playhead;
        if !self.playhead_inside(key) {
            self.status = Status::Info(Message::NothingAtPlayhead);
            return;
        }
        self.run_clip(key, |project, key| trim_end(project, key, at));
    }

    fn playhead_inside(&self, key: ClipKey) -> bool {
        let at = self.playhead;
        self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_some_and(|clip| at > clip.start && clip.end().is_some_and(|end| at < end))
    }

    /// Adds `item` at the playhead, on a track with room or a new one, as one undo step.
    pub fn add_media_at_playhead(&mut self, item: &MediaItem) {
        self.add_media(item, false);
    }

    /// Adds `item` at the end of the selected clip's track when the selected clip is of the same
    /// sort (video, sound or sticker); else at the playhead like
    /// [`Self::add_media_at_playhead`].
    pub fn add_media_to_selected_track(&mut self, item: &MediaItem) {
        self.add_media(item, true);
    }

    fn add_media(&mut self, item: &MediaItem, to_selected_track: bool) {
        if self.edits_blocked() {
            return;
        }
        let duration = item.duration.unwrap_or(DEFAULT_CLIP_DURATION);
        let track_kind = item.home_track();
        let at_end = self.selection.filter(|_| to_selected_track).and_then(|key| crate::media::end_of_selected_track(self.project(), key, item));
        let (choice, start) = match at_end {
            Some((track, end)) => (TrackChoice::Existing(track), end),
            None => (choose_track(self.project(), track_kind, duration, self.playhead), self.playhead),
        };
        let track = match choice {
            TrackChoice::Existing(index) => index,
            TrackChoice::New => self.project().tracks.len(),
        };
        let clip = self.new_library_clip(item, start, duration);
        let added = self.run_add_clip(track, (choice == TrackChoice::New).then_some(track_kind), clip);
        if added {
            self.status = Status::Info(Message::Added(item.name.clone()));
        }
    }

    /// Width and height in pixels of the picture of `text` at its natural size in the output.
    pub fn text_pixels(&self, text: &TextContent) -> (u32, u32) {
        self.text_shapes.borrow_mut().shape(&self.resolved_font(text), self.project().output.height).pixels
    }

    pub(crate) fn output_pixels(&self) -> (u32, u32) {
        let output = &self.project().output;
        (output.width, output.height)
    }

    /// Adds a default text at the playhead, on a text track with room or a new one, placed at its
    /// natural size in the middle of the frame and selected, as one undo step.
    pub fn add_text_at_playhead(&mut self) {
        let text = default_text(self.language().t(Message::DefaultTextContent));
        self.add_text_clip_at_playhead(text, None, None);
    }

    /// Adds a text in the style `reference` of the library at the playhead, as
    /// [`Self::add_text_at_playhead`] does: it shows the style's preview text, has the style's
    /// animations, and a subtitle style puts it where its layout says. Nothing for a style that is
    /// not installed.
    pub fn add_styled_text_at_playhead(&mut self, reference: &str) {
        let Some(style) = self.text_style_library.find(reference).cloned() else { return };
        let text = style.new_text(style.preview_text.clone(), &available_families(), &self.font_library.fonts);
        let animation = Some(style.animation_for(&engine::ClipAnimation::default())).filter(|animation| !animation.is_empty());
        self.add_text_clip_at_playhead(text, animation, style.layout);
    }

    /// Adds a censor region at the playhead, on a sticker track with room or a new one: a blurred
    /// box in the middle of the frame, a third of its width, selected, as one undo step.
    pub fn add_censor_at_playhead(&mut self) {
        if self.edits_blocked() {
            return;
        }
        let censor = engine::CensorContent::default();
        let placement = censor_placement(self.output_pixels(), &censor);
        self.add_censor_clip_at_playhead(censor, placement);
    }

    /// Adds censor clip `censor` with its box at `placement` at the playhead, as
    /// [`Self::add_censor_at_playhead`] does. Whether it was added.
    pub(crate) fn add_censor_clip_at_playhead(&mut self, censor: engine::CensorContent, placement: engine::ClipPlacement) -> bool {
        if self.edits_blocked() {
            return false;
        }
        let (start, duration) = (self.playhead, DEFAULT_IMAGE_DURATION);
        let choice = choose_track(self.project(), TrackKind::Sticker, duration, start);
        let track = match choice {
            TrackChoice::Existing(index) => index,
            TrackChoice::New => self.project().tracks.len(),
        };
        let added = self.run_add_clip(track, (choice == TrackChoice::New).then_some(TrackKind::Sticker), engine::censor_clip(start, duration, censor, Some(placement)));
        if added {
            self.status = Status::Info(Message::CensorAdded);
        }
        added
    }

    /// Adds an adjustment clip at the playhead, selected, as one undo step: on the top track when
    /// it is a video track with room there, otherwise on a new video track on top, so the clip is
    /// above what it changes. Whether it was added.
    pub fn add_adjustment_at_playhead(&mut self) -> bool {
        if self.edits_blocked() {
            return false;
        }
        let (start, duration) = (self.playhead, DEFAULT_IMAGE_DURATION);
        let top = adjustment_track(self.project(), start, duration);
        let track = top.unwrap_or(self.project().tracks.len());
        let added = self.run_add_clip(track, top.is_none().then_some(TrackKind::Video), engine::adjustment_clip(start, duration));
        if added {
            self.status = Status::Info(Message::AdjustmentLayerAdded);
        }
        added
    }

    /// Changes how the selected censor clip hides, as one undo step.
    pub fn set_censor(&mut self, censor: engine::CensorContent) {
        let Some(key) = self.selection else { return };
        self.run_clip(key, |project, key| engine::set_censor(project, key, censor));
    }

    /// Moves a slider of the selected censor clip, merged like the other sliders.
    pub fn live_censor(&mut self, censor: engine::CensorContent) {
        let Some(key) = self.selection else { return };
        self.live_clip(key, |project, key| engine::set_censor(project, key, censor));
    }

    fn add_text_clip_at_playhead(&mut self, text: TextContent, animation: Option<engine::ClipAnimation>, layout: Option<SubtitleLayout>) {
        if self.edits_blocked() {
            return;
        }
        let pixels = self.text_pixels(&text);
        let placement = match layout {
            Some(layout) => subtitle_placement(pixels, self.output_pixels(), &layout),
            None => natural_placement(pixels, self.output_pixels()),
        };
        let (start, duration) = (self.playhead, DEFAULT_IMAGE_DURATION);
        let choice = choose_track(self.project(), TrackKind::Text, duration, start);
        let track = match choice {
            TrackChoice::Existing(index) => index,
            TrackChoice::New => self.project().tracks.len(),
        };
        let new_row = (choice == TrackChoice::New).then_some(TrackKind::Text);
        let added = match self.new_text_clip(track, new_row, start, duration, text, animation, placement) {
            Ok(clip) => self.run_add_clip(track, new_row, clip),
            Err(error) => {
                self.refuse(&error);
                false
            }
        };
        if added {
            self.status = Status::Info(Message::TextAdded);
        }
    }

    /// The text clip a new text from `start` for `duration` on row `track` of the view (a new row
    /// on top with `new_row`) is: `text` with `animation` at `placement`, as the flat commands set
    /// them, so it is added in one step ([`Self::add_clip_command`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_text_clip(&self, track: usize, new_row: Option<TrackKind>, start: Time, duration: Time, text: TextContent, animation: Option<engine::ClipAnimation>, placement: Option<ClipPlacement>) -> Result<engine::Clip, EditError> {
        let project = self.project();
        let with_track = match new_row {
            Some(kind) => add_track(project, kind)?,
            None => project.clone(),
        };
        let next = add_text_clip(&with_track, track, start, duration, text)?;
        // The text was just added at `start`: not finding it there names the clip it should be.
        let key = clip_at(&next, track, start).ok_or_else(|| EditError::ClipNotFound { key: ClipKey { track, clip: next.tracks.get(track).map_or(0, |row| row.clips.partition_point(|clip| clip.start < start)) } })?;
        let next = match animation {
            Some(animation) => engine::set_animation(&next, key, animation)?,
            None => next,
        };
        let next = match placement {
            Some(placement) => set_placement(&next, key, Some(placement))?,
            None => next,
        };
        Ok(next.tracks[key.track].clips[key.clip].clone())
    }

    /// Shows the selected text clip with `text`, committed as one undo step when the control is
    /// let go (see [`EditorState::live_edit`]). A clip with a fixed place keeps the scale the user
    /// gave it around the same centre, so a new size or content changes the text on screen.
    pub fn live_text(&mut self, text: TextContent) {
        let Some(key) = self.selection else { return };
        if self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_none() {
            return;
        }
        let rescaled = self.rescaled_text_placement(key, &text);
        self.live_clip_shown(key, |project, key| {
            let next = set_text(project, key, text)?;
            match rescaled {
                Some(placement) => set_placement(&next, key, Some(placement)),
                None => Ok(next),
            }
        });
    }

    /// Replaces the preset animations of the selected clip, as a live edit. It builds on what a live
    /// edit already shows, so a text typed but not yet committed stays.
    pub fn live_animation(&mut self, animation: engine::ClipAnimation) {
        let Some(key) = self.selection else { return };
        if self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_none() {
            return;
        }
        let mut removed = false;
        self.live_clip_shown(key, |project, key| {
            engine::set_animation_report(project, key, animation).map(|(next, transitions)| {
                removed = !transitions.is_empty();
                next
            })
        });
        // A hold on a cut with a transition takes the transition away; say so, since it may be
        // off screen. The live edit is one undo step, so an undo brings it back.
        if removed && self.live.is_some() {
            self.status = Status::Warning(Message::HoldRemovedTransition);
        }
    }

    /// Gives text clip `key` the font `font` as one undo step, keeping a fixed place scaled like
    /// [`Self::live_text`] does. Nothing for a clip that is gone or is not a text.
    pub fn set_text_font(&mut self, key: ClipKey, font: engine::FontRef) {
        let Some(mut text) = self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).and_then(|clip| clip.text.clone()) else { return };
        if text.font == font {
            return;
        }
        text.font = font;
        let rescaled = self.rescaled_text_placement(key, &text);
        self.run_clip(key, |project, key| {
            let next = set_text(project, key, text)?;
            match rescaled {
                Some(placement) => set_placement(&next, key, Some(placement)),
                None => Ok(next),
            }
        });
    }

    /// Paints the layer `slot` of text clip `key` with the picture file `path`, as one undo step. A
    /// texture keeps how it covered the text; another paint becomes a texture at its natural size.
    /// Nothing when the clip or the layer is gone.
    pub fn set_text_texture_file(&mut self, key: ClipKey, slot: crate::text_clip::PaintSlot, path: String) {
        let Some(mut text) = self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).and_then(|clip| clip.text.clone()) else { return };
        let Some(paint) = slot.paint_mut(&mut text) else { return };
        let image = engine::TextImageRef::File { path };
        match paint {
            engine::TextPaint::Texture(texture) => texture.image = image,
            other => *other = crate::text_clip::texture_paint(image),
        }
        self.run_clip(key, |project, key| set_text(project, key, text));
    }

    /// Gives text clip `key` the style `reference` of the library as one undo step: the style's
    /// values are copied into the text, which keeps its content (see
    /// [`crate::text_style_library::LibraryTextStyle::apply`]); its animations replace the clip's
    /// when it has any. A subtitle style moves the text where its layout says; another keeps the
    /// place scaled as [`Self::live_text`] does. Nothing for a clip that is gone or is not a text,
    /// or a style that is not installed.
    pub fn apply_text_style(&mut self, key: ClipKey, reference: &str) {
        let Some(style) = self.text_style_library.find(reference).cloned() else { return };
        let Some(clip) = self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).cloned() else { return };
        let Some(current) = clip.text.as_ref() else { return };
        let mut text = style.apply(current, &available_families(), &self.font_library.fonts);
        // A cue given a style other than its track's keeps it when its subtitle track is given
        // another; the track's own style is not a style of its own.
        text.own_style = self.history.current().tracks.get(key.track).is_some_and(|track| track.is_subtitle() && track.subtitle.as_ref().and_then(|subtitle| subtitle.style.as_deref()).is_none_or(|own| !own.eq_ignore_ascii_case(&style.reference)));
        let animation = style.animation_for(&clip.animation);
        let placement = self.styled_text_placement(key, &text, style.layout.as_ref());
        if text == *current && animation == clip.animation && placement.is_none_or(|placement| clip.placement == Some(placement)) {
            return;
        }
        self.run_clip(key, |project, key| {
            let next = set_text(project, key, text)?;
            let next = if animation == clip.animation { next } else { engine::set_animation(&next, key, animation)? };
            match placement {
                Some(placement) => set_placement(&next, key, Some(placement)),
                None => Ok(next),
            }
        });
    }

    /// The clips of a subtitle track for the SRT text `srt`, one text clip per cue, and the notes
    /// about its cues. Each shows its cue in `style`, or as the default text when there is none,
    /// placed where the style's layout says (near the bottom without one).
    pub fn subtitle_clips(&self, srt: &str, style: Option<&LibraryTextStyle>) -> (Vec<engine::Clip>, Vec<CueNote>) {
        let (spans, notes) = cue_spans(srt, self.project().output.frame_rate.frame_duration());
        let families = if style.is_some() { available_families() } else { Default::default() };
        let layout = style.and_then(|style| style.layout).unwrap_or(DEFAULT_SUBTITLE_LAYOUT);
        let output = self.output_pixels();
        let clips = spans
            .into_iter()
            .map(|span| {
                let text = match style {
                    Some(style) => style.new_text(span.text, &families, &self.font_library.fonts),
                    None => default_text(span.text),
                };
                let placement = subtitle_placement(self.text_pixels(&text), output, &layout);
                let mut clip = engine::text_clip(span.start, span.end.saturating_sub(span.start), text);
                clip.placement = placement;
                if let Some(style) = style {
                    clip.animation = style.animation_for(&engine::ClipAnimation::default());
                }
                clip
            })
            .collect();
        (clips, notes)
    }

    /// The clips of word-timed cues (see [`crate::subtitle_track::word_cues`]) for a subtitle
    /// track, in `style` when given, placed as [`Self::subtitle_clips`] places them. The word times
    /// go into the text's karaoke, so a style that marks the spoken word follows the real times;
    /// with no karaoke in the style they are kept with the mode off.
    pub fn word_subtitle_clips(&self, cues: &[WordCue], style: Option<&LibraryTextStyle>) -> Result<Vec<engine::Clip>, String> {
        let families = if style.is_some() { available_families() } else { Default::default() };
        let layout = style.and_then(|style| style.layout).unwrap_or(DEFAULT_SUBTITLE_LAYOUT);
        let output = self.output_pixels();
        let mut clips = Vec::with_capacity(cues.len());
        for cue in cues {
            let mut text = match style {
                Some(style) => style.new_text(cue.text.clone(), &families, &self.font_library.fonts),
                None => default_text(cue.text.clone()),
            };
            if !cue.words.is_empty() {
                text.karaoke.get_or_insert_with(Default::default).words.clone_from(&cue.words);
            }
            if let Some(problem) = engine::karaoke_problem(&text) {
                return Err(problem);
            }
            let placement = subtitle_placement(self.text_pixels(&text), output, &layout);
            let mut clip = engine::text_clip(cue.start, cue.end.saturating_sub(cue.start), text);
            clip.placement = placement;
            if let Some(style) = style {
                clip.animation = style.animation_for(&engine::ClipAnimation::default());
            }
            clips.push(clip);
        }
        Ok(clips)
    }

    /// The new look of the clips of `track` in the subtitle `style`: the style is copied into each
    /// text, which keeps its content, and each goes where the style's layout says unless it has
    /// keyframes of its place. A clip with its own style ([`TextContent::own_style`]) is left as it
    /// is, unless `all`, which gives it the track's style back.
    pub fn subtitle_restyle(&self, track: usize, style: &LibraryTextStyle, all: bool) -> Result<Vec<engine::ClipRestyle>, EditError> {
        let target = self.project().tracks.get(track).ok_or(EditError::TrackNotFound { track })?;
        let families = available_families();
        let layout = style.layout.unwrap_or(DEFAULT_SUBTITLE_LAYOUT);
        let output = self.output_pixels();
        Ok(target
            .clips
            .iter()
            .enumerate()
            .filter_map(|(index, clip)| {
                let current = clip.text.as_ref().filter(|text| all || !text.own_style)?;
                let mut text = style.apply(current, &families, &self.font_library.fonts);
                text.own_style = false;
                let keyframed = ClipProperty::ALL.into_iter().any(|property| property.is_placement() && clip.motion.has_keyframes(property));
                let placement = if keyframed { None } else { subtitle_placement(self.text_pixels(&text), output, &layout) };
                Some(engine::ClipRestyle { clip: index, text, animation: style.animation_for(&clip.animation), placement })
            })
            .collect())
    }

    /// Adds the cues of the SRT text `srt` as a new subtitle track, as one undo step, in the
    /// subtitle style `style` when it is given and installed. Says on the status line how many cues
    /// came in and how many were left out. `None` when nothing was added.
    pub fn import_subtitles(&mut self, srt: &str, style: Option<&str>) -> Option<(usize, Vec<CueNote>)> {
        let style = style.and_then(|reference| self.text_style_library.find(reference).cloned());
        let (clips, notes) = self.subtitle_clips(srt, style.as_ref());
        if clips.is_empty() {
            self.status = Status::Refused(Message::SubtitlesNone);
            return None;
        }
        let cues = clips.len();
        let track = self.project().tracks.len();
        let layout = style.as_ref().and_then(|style| style.layout).unwrap_or(DEFAULT_SUBTITLE_LAYOUT);
        let subtitle = engine::SubtitleTrack { style: style.map(|style| style.reference) };
        if self.edits_blocked() {
            return None;
        }
        if let Err(error) = self.add_subtitle_layer(subtitle, clips, &layout) {
            self.refuse(&error);
            return None;
        }
        self.selection = Some(ClipKey { track, clip: 0 });
        self.status = Status::Info(Message::SubtitlesImported { cues, skipped: notes.iter().filter(|note| note.skipped()).count() });
        Some((track, notes))
    }

    /// Adds `clips` as a new subtitle track, as one undo step. Its layer has its frame pushed out by
    /// the largest cue (`auto_size`, fixed over the layer), anchored at the middle, which sits at
    /// `anchor_y` of `layout` (user chốt 2026-12-19, backlog item 5); shorter cues sit in the frame
    /// by the anchor. The lines of the cues are broken by the style for the output width, never by
    /// the frame.
    pub(crate) fn add_subtitle_layer(&mut self, subtitle: engine::SubtitleTrack, clips: Vec<engine::Clip>, layout: &SubtitleLayout) -> Result<(), EditError> {
        let before = self.history.layers().clone();
        let anchor_y = layout.anchor_y;
        // The flat edit is tried on the view first, so the refusals stay those of the timeline.
        engine::add_subtitle_track(self.project(), subtitle.clone(), clips.clone())?;
        let (rows, position) = (self.view_rows(), self.project().tracks.len());
        self.history.apply_layers(|layers| engine::layer_edit::add_subtitle_layer(&engine::layer_edit::pin_view_order(layers, &rows), subtitle, clips, position, anchor_y).map(|(next, _, _)| next))?;
        if *self.history.layers() != before {
            self.revision += 1;
            self.audio_revision = self.revision;
            self.extra_selection.clear();
        }
        self.status = Status::Idle;
        Ok(())
    }

    /// Reads the SRT file at `path` and imports it as [`Self::import_subtitles`] does, with no
    /// style. A file that cannot be read or is not UTF-8 is said on the status line.
    pub fn import_subtitles_file(&mut self, path: &Path) {
        match read_subtitle_file(path) {
            Ok(srt) => {
                self.import_subtitles(&srt, None);
            }
            Err(reason) => self.status = Status::Error(Message::SubtitleFileUnreadable(reason)),
        }
    }

    /// Gives subtitle track `track` the subtitle style `reference`, as one undo step: every clip
    /// without its own style takes it (see [`Self::subtitle_restyle`]). Nothing for a track that is
    /// not a subtitle track or a style that is not installed.
    pub fn set_subtitle_style(&mut self, track: usize, reference: &str) {
        let Some(style) = self.text_style_library.find(reference).cloned() else { return };
        if !self.project().tracks.get(track).is_some_and(|track| track.is_subtitle()) {
            return;
        }
        let Ok(restyled) = self.subtitle_restyle(track, &style, false) else { return };
        let subtitle = Some(engine::SubtitleTrack { style: Some(style.reference.clone()) });
        match self.restyle_command(track, subtitle, restyled) {
            Ok(command) => {
                self.run_layers(command);
            }
            Err(error) => self.refuse(&error),
        }
    }

    /// The text clips of `track` as an SRT file. `None` for a track that is not there.
    pub fn subtitle_srt(&self, track: usize) -> Option<String> {
        self.project().tracks.get(track).map(track_srt)
    }

    /// [`Self::export_subtitles_file`] for a track chosen while the project was at `revision`: when
    /// the project changed since, the track may be another or gone, so nothing is written and the
    /// status line says so.
    pub fn export_subtitles_for(&mut self, track: usize, revision: u64, path: &Path) {
        if revision != self.revision {
            self.status = Status::Refused(Message::SubtitleExportTargetChanged);
            return;
        }
        self.export_subtitles_file(track, path);
    }

    /// Writes the text clips of subtitle track `track` to `path` as an SRT file and says so on the
    /// status line. A track that is gone or is not a subtitle track is refused on the status line.
    pub fn export_subtitles_file(&mut self, track: usize, path: &Path) {
        if !self.project().tracks.get(track).is_some_and(|found| found.is_subtitle()) {
            self.status = Status::Refused(Message::SubtitleExportTargetChanged);
            return;
        }
        let Some(srt) = self.subtitle_srt(track) else { return };
        self.status = match std::fs::write(path, srt) {
            Ok(()) => Status::Info(Message::SubtitlesExported(path.display().to_string())),
            Err(error) => Status::Error(Message::SubtitleExportFailed(error.to_string())),
        };
    }

    /// The place the text clip `key` takes when it shows `text` in a style: where a subtitle
    /// `layout` says, else as [`Self::rescaled_text_placement`]. `None` leaves the place as it is,
    /// always so when the clip has keyframes of its place, which a layout must not overwrite with
    /// a fixed one.
    pub fn styled_text_placement(&self, key: ClipKey, text: &TextContent, layout: Option<&SubtitleLayout>) -> Option<ClipPlacement> {
        let Some(layout) = layout else { return self.rescaled_text_placement(key, text) };
        let clip = self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip))?;
        if ClipProperty::ALL.into_iter().any(|property| property.is_placement() && clip.motion.has_keyframes(property)) {
            return None;
        }
        subtitle_placement(self.text_pixels(text), self.output_pixels(), layout)
    }

    /// The place the text clip `key` takes when it shows `text`: its place scaled as the user gave
    /// it around the same centre. `None` when it has no fixed place, keyframes of its place, or
    /// when the picture of either text is empty, which leave the place as it is.
    pub fn rescaled_text_placement(&self, key: ClipKey, text: &TextContent) -> Option<ClipPlacement> {
        let before = self.history.current().tracks.get(key.track).and_then(|track| track.clips.get(key.clip))?;
        let placement = before.placement.filter(|_| !ClipProperty::ALL.into_iter().any(|property| property.is_placement() && before.motion.has_keyframes(property)))?;
        rescaled_placement(placement, self.text_pixels(before.text.as_ref()?), self.text_pixels(text), self.output_pixels())
    }

    /// Adds `item` where it was dropped: on `track`, as near `at` as the other clips allow, or on a
    /// new track of its own kind ([`MediaItem::home_track`]) when `track` is `None`, which is one
    /// undo step. A track that does not take it ([`MediaItem::fits_track`]) or a locked one refuses
    /// it. A video file dropped on an audio track gives a clip that only plays its sound. Dropped
    /// on the body of a layer block, the clip joins that layer ([`Self::drop_into_layer`]). The key
    /// of the new clip when it was added.
    pub fn drop_media(&mut self, item: &MediaItem, track: Option<usize>, at: Time) -> Option<ClipKey> {
        if self.edits_blocked() {
            return None;
        }
        let duration = item.duration.unwrap_or(DEFAULT_CLIP_DURATION);
        let kind = item.home_track();
        let at = at.max(Time::ZERO);
        let (index, start) = match track {
            Some(index) => {
                let fits = self.track_takes(item, index);
                let found = self.project().tracks.get(index).map(|target| (target.kind, target.locked, nearest_free_start(target, None, duration, at)));
                let error = match found {
                    None => EditError::TrackNotFound { track: index },
                    Some((to, _, _)) if !fits => EditError::TrackKindMismatch { from: kind, to },
                    Some((_, true, _)) => EditError::TrackLocked { track: index },
                    Some((to, false, Some(start))) => {
                        if let Some(added) = self.drop_into_layer(item, index, at, start, duration) {
                            return added;
                        }
                        return self.add_dropped(item, index, start, false, to, duration);
                    }
                    Some((_, false, None)) => EditError::NoRoom { track: index },
                };
                self.refuse(&error);
                return None;
            }
            None => (self.project().tracks.len(), at),
        };
        self.add_dropped(item, index, start, true, kind, duration)
    }

    /// Whether track `track` takes `item` dropped on it, by [`MediaItem::fits_track`] with what
    /// the thumbnails know of the file's sound. False when there is no such track.
    pub fn track_takes(&self, item: &MediaItem, track: usize) -> bool {
        let Some(kind) = self.project().tracks.get(track).map(|target| target.kind) else { return false };
        let has_audio = if kind == TrackKind::Audio && item.kind == crate::media::MediaKind::Video {
            let mut visuals = self.visuals.borrow_mut();
            let slot = visuals.slot(&item.source);
            match visuals.view(slot) {
                SourceView::Known(facts) => Some(facts.has_audio),
                SourceView::Failed | SourceView::Pending => None,
            }
        } else {
            None
        };
        item.fits_track(kind, has_audio)
    }

    /// A clip of `item`. A sticker comes small and centred, not as large as fits like other media.
    fn new_library_clip(&self, item: &MediaItem, start: Time, duration: Time) -> Clip {
        let mut clip = new_clip(&item.source, start, duration);
        if crate::media::is_sticker(&item.source) {
            clip.placement = Some(self.default_sticker_placement(&item.source));
        }
        clip
    }

    /// Where a sticker `source` goes when nothing says otherwise: small and centred, in its own shape.
    /// Shared by the Sticker tab and the agent's `clip_add`.
    pub(crate) fn default_sticker_placement(&self, source: &str) -> ClipPlacement {
        let output = &self.project().output;
        let output_aspect = f64::from(output.width) / f64::from(output.height.max(1));
        let source_aspect = self.sticker_library.aspect_of(source).unwrap_or(1.0);
        let wide = ClipPlacement { x: 0.0, y: 0.0, width: STICKER_WIDTH };
        let height = PlacedRect::of(Some(wide), output_aspect, source_aspect).height;
        ClipPlacement { x: (1.0 - STICKER_WIDTH) / 2.0, y: (1.0 - height) / 2.0, width: STICKER_WIDTH }
    }

    /// Width of picture `source` dropped on the player, as a fraction of the frame width: a
    /// sticker as small as a double click adds it, any other picture larger. `None` for what is
    /// not a picture.
    pub fn player_drop_width(source: &str) -> Option<f64> {
        if crate::media::is_sticker(source) {
            Some(STICKER_WIDTH)
        } else if engine::is_image_source(source) {
            Some(DROPPED_IMAGE_WIDTH)
        } else {
            None
        }
    }

    /// Width over height of picture `source`, 1 while it is not known yet.
    pub fn picture_aspect(&self, source: &str) -> f64 {
        self.sticker_library.aspect_of(source).or_else(|| self.visuals.borrow_mut().poster(source, None).map(|(_, aspect)| f64::from(aspect))).filter(|aspect| *aspect > 0.0).unwrap_or(1.0)
    }

    /// Adds picture `item`, a sticker or an image, dropped on the player: always on a new track,
    /// a sticker track for a sticker and a video track for an image, so an image never shares a
    /// track with stickers by itself, from the playhead, centred on `center`, the point of the frame it fell on, from 0 to
    /// 1 across and down. One undo step.
    pub fn drop_picture_on_player(&mut self, item: &MediaItem, center: (f64, f64)) -> Option<ClipKey> {
        let width = Self::player_drop_width(&item.source)?;
        if self.edits_blocked() {
            return None;
        }
        let duration = item.duration.unwrap_or(DEFAULT_IMAGE_DURATION);
        let start = self.playhead;
        let mut clip = new_clip(&item.source, start, duration);
        let output = &self.project().output;
        let output_aspect = f64::from(output.width) / f64::from(output.height.max(1));
        let sized = ClipPlacement { x: 0.0, y: 0.0, width };
        let height = PlacedRect::of(Some(sized), output_aspect, self.picture_aspect(&item.source)).height;
        clip.placement = Some(ClipPlacement { x: center.0 - width / 2.0, y: center.1 - height / 2.0, width });
        self.add_dropped_clip(item, self.project().tracks.len(), true, item.home_track(), clip)
    }

    fn add_dropped(&mut self, item: &MediaItem, track: usize, start: Time, new_track: bool, kind: TrackKind, duration: Time) -> Option<ClipKey> {
        let clip = self.new_library_clip(item, start, duration);
        self.add_dropped_clip(item, track, new_track, kind, clip)
    }

    fn add_dropped_clip(&mut self, item: &MediaItem, track: usize, new_track: bool, kind: TrackKind, clip: Clip) -> Option<ClipKey> {
        let added = self.run_add_clip(track, new_track.then_some(kind), clip);
        if !added {
            return None;
        }
        self.library.adopt_project_media(self.history.current());
        self.status = Status::Info(Message::Added(item.name.clone()));
        self.selection
    }

    /// Ends a move dropped outside the track rows: the clip goes to a new track of its kind, as
    /// one undo step. A drag that is not a move ends as it would anywhere else.
    /// `free` turns snapping off for this drop, as holding Shift does.
    pub fn finish_drag_on_new_track(&mut self, drag: ClipDrag, pointer_time: Time, free: bool) {
        let command = drag_command(&drag, pointer_time, None);
        let EditCommand::Move { key, mut desired_start, .. } = command else {
            let snapped = self.snapped_drag(&drag, pointer_time, None, free);
            self.finish_drag(snapped.command);
            return;
        };
        if !self.ui.snap_off && !free {
            let duration = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).map(|clip| clip.duration);
            let points = snap_points(self.project(), Some(key), self.playhead());
            if let Some((start, _)) = duration.and_then(|duration| snap_span(&points, desired_start, duration, snap_tolerance(self.view.pixels_per_second()))) {
                desired_start = start;
            }
        }
        self.drag = None;
        if let Some(error) = self.locked_row(key) {
            self.refuse(&error);
            return;
        }
        let Some(row) = self.project().tracks.get(key.track) else { return };
        let Some(clip) = row.clips.get(key.clip).cloned() else { return };
        // On the layers: a new picture track on top for a clip of a layer, a new sound track for a
        // sound clip; the clip lands where it is free there, so at `desired_start`.
        match (row.origin.0, clip.origin.0) {
            (_, Some((id, index))) => {
                let Some(layer) = engine::layer_edit::find_layer(self.history.layers(), id) else { return };
                let (single, inner) = (layer.clips.len() == 1, layer.clips[index].clip.start);
                // The new track shows as the next row, of the kind of the row the clip left.
                let hint = engine::layer::ViewHint { position: Some(self.project().tracks.len()), kind: Some(row.kind), subtitle: None };
                let mut moved = None;
                let rows = self.view_rows();
                if self.run_layers(|layers| {
                    let (mut next, track) = engine::layer_edit::add_track(&engine::layer_edit::pin_view_order(layers, &rows), None)?;
                    next.tracks[track].view_hint = hint;
                    if single {
                        moved = Some(id);
                        return engine::layer_edit::move_layer_to(&next, id, None, track, desired_start.saturating_sub(inner));
                    }
                    let (next, new_id) = crate::editor::timeline_layers::clip_to_own_layer(&next, id, index, None, track, desired_start)?;
                    moved = Some(new_id);
                    Ok(next)
                }) {
                    if let Some(id) = moved {
                        self.select_first_clip_of(id);
                    }
                }
            }
            (Some(engine::TrackRef::Audio(from)), None) => {
                let moved = Clip { start: desired_start, origin: Default::default(), ..clip };
                let mut added = None;
                if self.run_layers(|layers| {
                    let next = engine::layer_edit::remove_audio_clip(layers, engine::layer_edit::AudioClipKey { track: from, clip: key.clip })?;
                    let (next, track) = engine::layer_edit::add_audio_track(&next)?;
                    added = Some(track);
                    engine::layer_edit::add_audio_clip(&next, track, moved)
                }) {
                    // The new sound track is the last row.
                    let track = self.project().tracks.len().saturating_sub(1);
                    self.selection = added.and_then(|_| clip_at(self.project(), track, desired_start));
                }
            }
            _ => self.refuse(&EditError::ClipNotFound { key }),
        }
    }

    /// Says that an audio pack is there and shows the Audio tab.
    pub fn show_installed_audio_pack(&mut self, installed: &InstalledAudioPack) {
        self.report_info(Message::AudioPackInstalled { name: installed.name.clone(), replaced: installed.replaced });
        self.ui.left_tab = LeftTab::Audio;
    }

    /// Says that a clip animation pack is there. The animations of a pack are offered in the
    /// animation inspector, so no tab is shown.
    pub fn show_installed_clip_animation_pack(&mut self, installed: &InstalledClipAnimationPack) {
        self.report_info(Message::ClipAnimationPackInstalled { name: installed.name.clone(), replaced: installed.replaced });
    }

    /// Says that a text or subtitle style pack named `name` is there and shows the Text tab, where
    /// its styles are.
    pub fn show_installed_text_style_pack(&mut self, name: &str, replaced: bool) {
        self.report_info(Message::TextStylePackInstalled { name: name.to_owned(), replaced });
        self.ui.left_tab = LeftTab::Text;
    }

    /// Says that a font pack is there; its fonts are in the font list of the text inspector.
    pub fn show_installed_font_pack(&mut self, installed: &InstalledFontPack) {
        self.report_info(Message::FontPackInstalled { name: installed.name.clone(), replaced: installed.replaced });
    }

    /// Says that a sticker pack is there and shows the Sticker tab.
    pub fn show_installed_sticker_pack(&mut self, installed: &InstalledStickerPack) {
        self.report_info(Message::StickerPackInstalled { name: installed.name.clone(), replaced: installed.replaced });
        self.ui.left_tab = LeftTab::Stickers;
    }

    /// Places a sound of the library. Its manifest only gives an estimate: a sound not yet measured
    /// is first probed off the UI thread, and only then becomes a clip of its real length.
    pub fn place_library_audio(&mut self, item: &MediaItem, target: LibraryTarget) {
        if let Some(length) = self.library.probed_duration(&item.source, item.kind.track_kind()) {
            let measured = MediaItem { duration: Some(length), estimated: false, ..item.clone() };
            self.place_measured(&measured, target);
        } else {
            self.ui.library_add = Some((item.clone(), target));
        }
    }

    fn place_measured(&mut self, item: &MediaItem, target: LibraryTarget) {
        match target {
            LibraryTarget::Playhead => self.add_media_at_playhead(item),
            LibraryTarget::Dropped { track, at } => {
                self.drop_media(item, track, at);
            }
        }
    }

    /// Lists a measured sound of the library with its real length and places it.
    pub fn add_probed_library_item(&mut self, item: &MediaItem, target: LibraryTarget, probe: &MediaProbe) {
        if !probe.has_audio {
            self.status = Status::Refused(Message::NoUsableStream(item.name.clone()));
            return;
        }
        let duration = probe.audio_duration.filter(|length| *length > Time::ZERO).or(item.duration);
        let measured = MediaItem { duration, estimated: false, ..item.clone() };
        self.library.add(measured.clone());
        self.place_measured(&measured, target);
    }

    /// Records a probed file, whether or not a clip is made from it.
    pub fn import_probed(&mut self, path: &Path, probe: &MediaProbe) {
        match item_from_probe(&path.to_string_lossy(), probe) {
            Some(item) => {
                self.status = Status::Info(Message::Imported(item.name.clone()));
                self.library.add(item);
            }
            None => self.status = Status::Refused(Message::NoUsableStream(clip_label(&path.to_string_lossy()).to_owned())),
        }
    }

    /// Splits the selected clip at the playhead and selects the right half.
    pub fn split_selected(&mut self) {
        if self.split_selected_layer() {
            return;
        }
        let Some(key) = self.selection else {
            self.status = Status::Info(Message::SelectClip(ClipAction::Split));
            return;
        };
        let at = self.playhead;
        if self.run_clip(key, |project, key| split_clip(project, key, at)) {
            self.selection = Some(ClipKey { track: key.track, clip: key.clip + 1 });
        }
    }

    /// Freezes the frame of the selected clip at the playhead for [`engine::FREEZE_FRAME_LENGTH`]
    /// (see [`engine::freeze_frame`]) and selects the freeze frame. One undo step.
    pub fn freeze_selected(&mut self) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        let at = self.playhead;
        let starts_there = self.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).is_some_and(|clip| at <= clip.start);
        if self.run_clip(key, |project, key| engine::freeze_frame(project, key, at, engine::FREEZE_FRAME_LENGTH)) {
            self.selection = Some(ClipKey { track: key.track, clip: if starts_there { key.clip } else { key.clip + 1 } });
        }
    }

    /// Gives the selected clip a ready-made speed ramp, or takes its ramp away with `None`.
    pub fn set_ramp_preset(&mut self, preset: Option<engine::RampPreset>) {
        let Some(key) = self.selected_for(ClipAction::Change) else { return };
        self.run_clip(key, |project, key| engine::set_speed_ramp(project, key, preset.map(engine::RampPreset::ramp)));
    }

    /// The selected clip, or a status asking for one.
    fn selected_for(&mut self, action: ClipAction) -> Option<ClipKey> {
        if self.selection.is_none() {
            self.status = Status::Info(Message::SelectClip(action));
        }
        self.selection
    }

    /// Adds effect `package` to the selected clip with its default parameters.
    pub fn add_effect_package(&mut self, package: &str) {
        let Some(key) = self.selected_for(ClipAction::AddEffect) else { return };
        let effect = Effect { package: package.to_owned(), params: Map::new(), keyframes: Default::default(), region: None };
        self.run_clip(key, |project, key| add_effect(project, key, effect));
    }

    pub fn remove_effect_at(&mut self, effect: usize) {
        let Some(key) = self.selected_for(ClipAction::RemoveEffect) else { return };
        self.run_clip(key, |project, key| remove_effect(project, key, effect));
    }

    /// The command adding `transition` on row `track` of the view, and the holds on its cut it turns
    /// into plain animations (keys of the view): the flat edit runs once on the view, and those
    /// holds are the ones it reports there.
    pub(crate) fn add_transition_command(&self, track: usize, transition: Transition) -> Result<(layers::LayerCommand, Vec<engine::ReleasedHold>), EditError> {
        let report = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seen = report.clone();
        let command = self.transition_command(track, transition.after_clip, move |project, track, after_clip| {
            let (next, holds) = add_transition_report(project, track, Transition { after_clip, ..transition.clone() })?;
            // The first run is on the view; the later one, on the layer of the clip, has its keys.
            seen.borrow_mut().get_or_insert(holds);
            Ok(next)
        })?;
        let holds = report.borrow_mut().take().unwrap_or_default();
        Ok((command, holds))
    }

    /// Adds transition `package` where the selected clip touches a neighbour on its track.
    pub fn add_transition_package(&mut self, package: &str) {
        let Some(key) = self.selected_for(ClipAction::AddTransition) else { return };
        let Some(after_clip) = touching_pair(self.project(), key) else {
            self.status = Status::Refused(Message::NoNeighbour);
            return;
        };
        let transition = Transition { after_clip, package: package.to_owned(), duration: DEFAULT_TRANSITION_DURATION, params: Map::new() };
        let added = match self.add_transition_command(key.track, transition) {
            Ok((command, holds)) => self.run_layers(command).then_some(holds),
            Err(error) => {
                self.refuse(&error);
                None
            }
        };
        let (added, released) = (added.is_some(), added.is_some_and(|holds| !holds.is_empty()));
        // The holds on the cut became plain animations in the same undo step; say so.
        if added && released {
            self.status = Status::Warning(Message::TransitionReleasedHold);
        }
    }

    pub fn remove_transition_after(&mut self, track: usize, after_clip: usize) {
        if self.run_transition(track, after_clip, remove_transition) && self.transition_selection == Some(TransitionKey { track, after_clip }) {
            self.transition_selection = None;
        }
    }

    /// Deletes the selected clip, or the selected transition when no clip is selected.
    pub fn delete_selected(&mut self) {
        if let Some(key) = self.selected_transition() {
            if self.run_transition(key.track, key.after_clip, remove_transition) {
                self.transition_selection = None;
            }
            return;
        }
        if self.delete_selected_layers() {
            return;
        }
        let Some(key) = self.selection else {
            self.status = Status::Info(Message::SelectClip(ClipAction::Delete));
            return;
        };
        if self.run_clip(key, |project, key| delete_clip(project, key)) {
            self.selection = None;
        }
    }

    /// Drops the drag in progress without any edit.
    pub fn cancel_drag(&mut self) {
        self.hold_cancelled |= self.live.is_some() || self.ui.clip_field.is_some();
        self.cancel_live();
        self.ui.clip_field = None;
        if self.drag.take().is_some() | self.layer_drag.take().is_some() {
            self.status = Status::Idle;
        }
    }

    pub fn undo(&mut self) {
        if self.edits_blocked() {
            return;
        }
        if self.history.undo() {
            self.after_history_step();
        } else {
            self.status = Status::Info(Message::NothingToUndo);
        }
    }

    pub fn redo(&mut self) {
        if self.edits_blocked() {
            return;
        }
        if self.history.redo() {
            self.after_history_step();
        } else {
            self.status = Status::Info(Message::NothingToRedo);
        }
    }

    /// Clip keys name clips of one project, so the selection does not survive a step back or
    /// forward. There is no drag to drop here, because both steps wait for it.
    fn after_history_step(&mut self) {
        self.revision += 1;
        self.audio_revision = self.revision;
        self.selection = None;
        self.transition_selection = None;
        self.extra_selection.clear();
        self.ui.clip_menu = None;
        self.ui.tracking_pick = None;
        self.status = Status::Idle;
        self.keep_existing_layers();
    }
}

/// The first clip of a touching pair that includes `key`, preferring a pair with no transition yet.
pub fn touching_pair(project: &Project, key: ClipKey) -> Option<usize> {
    let track = project.tracks.get(key.track)?;
    let touches = |first: usize| track.clips.get(first + 1).is_some_and(|next| track.clips[first].end() == Some(next.start));
    let pairs: Vec<usize> = [Some(key.clip), key.clip.checked_sub(1)].into_iter().flatten().filter(|&first| touches(first)).collect();
    let free = |first: &&usize| !track.transitions.iter().any(|transition| transition.after_clip == **first);
    pairs.iter().find(free).or(pairs.first()).copied()
}

/// How long the transition after clip `after_clip` of `track` may be: at least a frame, at most
/// twice the shorter usable side. `None` when there is no such transition or room.
pub fn transition_duration_limits(project: &Project, track: usize, after_clip: usize) -> Option<(Time, Time)> {
    let target = project.tracks.get(track)?;
    let (first, second) = (target.clips.get(after_clip)?, target.clips.get(after_clip + 1)?);
    let head_used = |clip_index: usize| target.transitions.iter().find(|tr| tr.after_clip + 1 == clip_index).map_or(Time::ZERO, |tr| tr.duration.saturating_sub(tr.duration.half_floor()));
    let tail_used = |clip_index: usize| target.transitions.iter().find(|tr| tr.after_clip == clip_index).map_or(Time::ZERO, |tr| tr.duration.half_floor());
    let usable_first = first.duration.saturating_sub(head_used(after_clip));
    let usable_second = second.duration.saturating_sub(tail_used(after_clip + 1));
    let longest = Time::from_ticks(usable_first.min(usable_second).ticks().saturating_mul(2));
    let shortest = project.output.frame_rate.frame_duration();
    (longest >= shortest).then_some((shortest, longest))
}

/// What sits on a clip: its effects by position and the transitions on either side, by the index of
/// the clip before them.
pub fn applied_to(project: &Project, key: ClipKey) -> (Vec<String>, Vec<(usize, String)>) {
    let Some(track) = project.tracks.get(key.track) else { return (Vec::new(), Vec::new()) };
    let effects = track.clips.get(key.clip).map_or_else(Vec::new, |clip| clip.effects.iter().map(|effect| effect.package.clone()).collect());
    let transitions = track.transitions.iter().filter(|tr| tr.after_clip == key.clip || tr.after_clip.checked_add(1) == Some(key.clip)).map(|tr| (tr.after_clip, tr.package.clone())).collect();
    (effects, transitions)
}

/// The file name of a clip source, for its label.
pub fn clip_label(source: &str) -> &str {
    Path::new(source).file_name().and_then(|name| name.to_str()).unwrap_or(source)
}

/// The most characters of a text shown as the name of its clip.
const TEXT_NAME_CHARS: usize = 40;

/// Where a new censor region of `censor` goes in a frame of `output` pixels: a third of the frame
/// wide, in the middle.
pub fn censor_placement(output: (u32, u32), censor: &engine::CensorContent) -> engine::ClipPlacement {
    let width = 1.0 / 3.0;
    let height = width * f64::from(output.0) / f64::from(output.1.max(1)) / censor.aspect;
    engine::ClipPlacement { x: (1.0 - width) / 2.0, y: (1.0 - height) / 2.0, width }
}

/// The track an adjustment clip from `start` for `duration` goes on when none is named: the top
/// track when it is a video track with room there, so the clip is above everything it changes.
/// `None`: a new video track on top.
pub fn adjustment_track(project: &Project, start: Time, duration: Time) -> Option<usize> {
    project.tracks.len().checked_sub(1).filter(|&index| {
        let track = &project.tracks[index];
        track.kind == TrackKind::Video && !track.locked && !track.hidden && nearest_free_start(track, None, duration, start) == Some(start)
    })
}

pub fn clip_name(clip: &Clip) -> std::borrow::Cow<'_, str> {
    if clip.is_censor() {
        return "censor".into();
    }
    if clip.is_adjustment() {
        return "adjustment".into();
    }
    let Some(text) = &clip.text else { return clip_label(&clip.source).into() };
    let line = text.content.lines().next().unwrap_or("").trim();
    let more = line.chars().count() > TEXT_NAME_CHARS || text.content.trim_end().lines().nth(1).is_some();
    if !more {
        return line.to_owned().into();
    }
    let mut name: String = line.chars().take(TEXT_NAME_CHARS).collect();
    name.push('…');
    name.into()
}

/// The text of the subtitle file at `path`, without a byte order mark; the reason when it cannot
/// be read or is neither UTF-8 nor UTF-16 with a byte order mark.
pub fn read_subtitle_file(path: &Path) -> Result<String, String> {
    decode_subtitle_bytes(std::fs::read(path).map_err(|error| error.to_string())?)
}

/// The text of subtitle file contents: UTF-8, or UTF-16 of either byte order when it starts with
/// the mark. Text in another encoding is refused rather than shown with replacement characters.
pub fn decode_subtitle_bytes(bytes: Vec<u8>) -> Result<String, String> {
    let utf16 = |rest: &[u8], little: bool| -> Result<String, String> {
        if rest.len() % 2 != 0 {
            return Err("the UTF-16 file ends in the middle of a character".to_owned());
        }
        let units: Vec<u16> = rest.chunks_exact(2).map(|pair| if little { u16::from_le_bytes([pair[0], pair[1]]) } else { u16::from_be_bytes([pair[0], pair[1]]) }).collect();
        String::from_utf16(&units).map_err(|_| "the UTF-16 file holds an invalid character".to_owned())
    };
    match bytes.as_slice() {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).map_err(|_| NOT_UNICODE.to_owned()),
        _ => String::from_utf8(bytes).map_err(|_| NOT_UNICODE.to_owned()),
    }
}

const NOT_UNICODE: &str = "the file is not UTF-8 or UTF-16 text: save it as UTF-8 and try again";

/// The first picture `text` paints with that is not a readable file (a missing file, one on a
/// network share or left relative) or not in an installed text style pack, found through `paths`
/// as the compositor finds it. Only whether the file is there is checked, not that it decodes.
fn missing_texture(paths: &ProjectPaths, text: &TextContent) -> Option<String> {
    gpufx_text::text_images(text).into_iter().find_map(|image| {
        let present = match image {
            engine::TextImageRef::File { path } => gpufx_text::is_readable_texture_path(path) && Path::new(path).is_file(),
            engine::TextImageRef::Pack { pack, file, pack_type } => paths.texture_pack_path(pack_type.name(), pack, file).is_ok_and(|path| path.is_file()),
        };
        (!present).then(|| image.label())
    })
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_texture_that_cannot_be_read_is_named_for_the_warning() {
        let dir = std::env::temp_dir().join(format!("gpufx-editor-missing-texture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = dir.join("a.png");
        std::fs::write(&picture, b"png").unwrap();
        let paths = ProjectPaths::roots_only(&dir.join("p.json"), Vec::new());
        let mut text = engine::TextContent::new("Hi", 0.1);
        assert_eq!(super::missing_texture(&paths, &text), None, "no texture");
        let texture = |image: engine::TextImageRef| engine::TextPaint::Texture(engine::TextTexture { image, fit: engine::TextureFit::Stretch, scale: 1.0, angle: 0.0, opacity: 1.0, mix: 1.0, cells: 1, flip_x: false, flip_y: false, base: None });
        let file = |path: &str| engine::TextImageRef::File { path: path.to_owned() };
        text.fill = texture(file(&picture.to_string_lossy()));
        assert_eq!(super::missing_texture(&paths, &text), None);
        let gone = dir.join("gone.png").to_string_lossy().into_owned();
        for path in [gone.as_str(), r"\\server\share\a.png", "a.png"] {
            text.outlines = vec![engine::TextOutline { width: 0.1, paint: texture(file(path)) }];
            assert_eq!(super::missing_texture(&paths, &text).as_deref(), Some(path));
        }
        text.outlines = vec![engine::TextOutline { width: 0.1, paint: texture(engine::TextImageRef::text_style_pack("nope", "a.png")) }];
        assert_eq!(super::missing_texture(&paths, &text).as_deref(), Some("nope/a.png"));
        std::fs::remove_dir_all(&dir).ok();
    }

    use super::*;
    use crate::timeline::drag::{ClipDrag, DragKind, EditCommand};
    use engine::{Project, TICKS_PER_SECOND};

    fn seconds(value: i64) -> Time {
        Time::from_seconds(value).unwrap()
    }

    #[test]
    fn subtitle_files_in_utf16_or_with_a_utf8_mark_are_read() {
        let text = "1\r\n00:00:01,000 --> 00:00:02,000\r\nXin chào\r\n";
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect();
        let marked: Vec<u8> = [0xEF, 0xBB, 0xBF].into_iter().chain(text.bytes()).collect();
        assert_eq!(decode_subtitle_bytes(le).as_deref(), Ok(text));
        assert_eq!(decode_subtitle_bytes(be).as_deref(), Ok(text));
        assert_eq!(decode_subtitle_bytes(marked).as_deref(), Ok(text), "the mark is not part of the text");
        assert_eq!(decode_subtitle_bytes(text.as_bytes().to_vec()).as_deref(), Ok(text));
        assert!(decode_subtitle_bytes(vec![b'a', 0xE0, b'b']).is_err(), "Windows-1252 text is refused");
        assert!(decode_subtitle_bytes(vec![0xFF, 0xFE, 0x41]).is_err(), "a cut UTF-16 file is refused");
    }

    #[test]
    fn the_own_lock_counts_whatever_the_case_of_the_path() {
        let dir = std::env::temp_dir().join(format!("gpufx-editor-lock-case-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut state = EditorState::default();
        assert!(state.claim_project_lock(&dir.join("p.json")));
        assert!(state.claim_project_lock(&dir.join("P.JSON")), "the file it already holds");
        state.release_project_lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_motion_path_is_set_refused_when_broken_and_undone_in_one_step() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        let before = state.project().clone();
        state.set_motion_path(Some(engine::PathPreset::Circle.path()));
        assert_eq!(state.project().tracks[0].clips[0].motion.path, Some(engine::PathPreset::Circle.path()));
        let set = state.project().clone();
        state.set_motion_path(Some(engine::MotionPath::new("sin(", "", None)));
        assert_eq!(state.project(), &set, "a path that does not parse changes nothing");
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_keyframe_at_the_playhead_is_added_and_removed_in_one_undo_step_each() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(1));
        let before = state.project().clone();
        let target = KeyframeTarget::Property(ClipProperty::Rotation);
        state.toggle_keyframe(key(0), target.clone(), 30.0);
        assert_eq!(state.project().tracks[0].clips[0].motion.keyframes[&ClipProperty::Rotation].len(), 1);
        state.toggle_keyframe(key(0), target.clone(), 30.0);
        assert!(!state.project().tracks[0].clips[0].motion.has_keyframes(ClipProperty::Rotation), "pressed again it goes");
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0].motion.keyframes[&ClipProperty::Rotation].len(), 1);
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn nothing_happens_when_the_playhead_is_off_the_clip() {
        let mut state = state_with_clip();
        let end = state.project().tracks[0].clips[0].end().unwrap();
        state.set_playhead(end);
        let before = state.project().clone();
        state.toggle_keyframe(key(0), KeyframeTarget::Property(ClipProperty::Rotation), 30.0);
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn keying_a_place_number_keeps_the_fit_of_the_clip_as_its_place() {
        let mut state = state_with_clip();
        state.visuals.borrow_mut().set_known_for_test("C:/media/a.mp4", 16.0 / 9.0);
        state.set_playhead(seconds(1));
        let shown = state.property_shown(key(0), ClipProperty::Y).unwrap();
        state.toggle_keyframe(key(0), KeyframeTarget::Property(ClipProperty::X), 0.0);
        let clip = &state.project().tracks[0].clips[0];
        assert!(clip.placement.is_some(), "the numbers without keyframes need a value too");
        assert_eq!(clip.transform_at(Time::ZERO).rect(16.0 / 9.0, 16.0 / 9.0).y, shown);
    }

    #[test]
    fn a_live_value_goes_to_the_keyframe_under_the_playhead_and_commits_as_one_step() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(2));
        state.toggle_keyframe(key(0), KeyframeTarget::Property(ClipProperty::Opacity), 0.5);
        let before_edit = state.project().clone();
        state.live_motion_value(key(0), ClipProperty::Opacity, 0.25);
        state.live_motion_value(key(0), ClipProperty::Opacity, 0.125);
        state.commit_live();
        assert_eq!(state.project().tracks[0].clips[0].motion.keyframes[&ClipProperty::Opacity][0].value, 0.125);
        state.undo();
        assert_eq!(state.project(), &before_edit);
    }

    #[test]
    fn a_live_place_number_of_a_clip_without_a_place_works_for_every_frame_of_the_drag() {
        let mut state = state_with_clip();
        state.visuals.borrow_mut().set_known_for_test("C:/media/a.mp4", 16.0 / 9.0);
        state.set_playhead(seconds(1));
        let before = state.project().clone();
        state.live_motion_value(key(0), ClipProperty::X, 0.1);
        state.live_motion_value(key(0), ClipProperty::X, 0.2);
        state.live_motion_value(key(0), ClipProperty::X, 0.3);
        state.commit_live();
        assert_eq!(state.project().tracks[0].clips[0].placement.map(|placement| placement.x), Some(0.3), "the last frame of the drag is the value");
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0].placement, None);
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn the_playhead_a_tick_off_a_keyframe_is_on_it() {
        let mut state = state_with_clip();
        let target = KeyframeTarget::Property(ClipProperty::Opacity);
        state.run(|project| engine::set_keyframe(project, key(0), &target, Time::from_ticks(3_003), 0.5, None));
        state.set_playhead(Time::from_ticks(3_004));
        assert_eq!(state.keyframe_at_playhead(key(0), &target).map(|keyframe| keyframe.at), Some(Time::from_ticks(3_003)));
        state.live_motion_value(key(0), ClipProperty::Opacity, 0.25);
        state.commit_live();
        let keys = &state.project().tracks[0].clips[0].motion.keyframes[&ClipProperty::Opacity];
        assert_eq!(keys.iter().map(|keyframe| (keyframe.at, keyframe.value)).collect::<Vec<_>>(), vec![(Time::from_ticks(3_003), 0.25)], "no second keyframe beside it");
        state.set_keyframe_easing(key(0), target.clone(), Easing::EaseIn);
        assert_eq!(state.project().tracks[0].clips[0].motion.keyframes[&ClipProperty::Opacity][0].easing, Easing::EaseIn);
        state.toggle_keyframe(key(0), target, 0.25);
        assert!(!state.project().tracks[0].clips[0].motion.has_keyframes(ClipProperty::Opacity), "pressed a tick away it removes that keyframe");
    }

    #[test]
    fn the_arrows_go_to_the_keyframes_before_and_after_and_only_inside_the_clip() {
        let mut state = state_with_clip();
        let target = KeyframeTarget::Property(ClipProperty::Opacity);
        for at in [10_000, 30_000] {
            state.run(|project| engine::set_keyframe(project, key(0), &target, Time::from_ticks(at), 0.5, None));
        }
        let start = state.project().tracks[0].clips[0].start;
        state.set_playhead(start.saturating_add(Time::from_ticks(20_000)));
        let (before, after) = state.keyframe_neighbors_of(key(0), &target);
        assert_eq!((before, after), (Some(Time::from_ticks(10_000)), Some(Time::from_ticks(30_000))));
        state.jump_to_keyframe(key(0), after.unwrap());
        assert_eq!(state.playhead(), start.saturating_add(Time::from_ticks(30_000)));
        assert_eq!(state.keyframe_neighbors_of(key(0), &target).1, None, "nothing after the last");
        let duration = state.project().tracks[0].clips[0].duration;
        state.jump_to_keyframe(key(0), duration);
        assert_eq!(state.playhead(), start.saturating_add(Time::from_ticks(30_000)), "the end is not a place to go");
    }

    #[test]
    fn jumping_to_a_keyframe_while_playing_seeks_and_while_exporting_does_nothing() {
        let mut state = playable();
        let start = state.project().tracks[0].clips[0].start;
        state.toggle_playback();
        state.take_transport();
        state.jump_to_keyframe(key(0), Time::from_ticks(30_000));
        let target = start.saturating_add(Time::from_ticks(30_000));
        assert_eq!(state.playhead(), target);
        assert_eq!(state.take_transport(), vec![TransportCommand::Seek(target)]);
        state.jump_to_keyframe(key(0), Time::from_ticks(30_000));
        assert_eq!(state.take_transport(), vec![TransportCommand::Seek(target)], "the press ended, so the next one seeks again");
        state.begin_export(100);
        state.jump_to_keyframe(key(0), Time::from_ticks(10_000));
        assert_eq!(state.playhead(), target, "an export holds the playhead");
    }

    #[test]
    fn a_keyframe_before_the_clip_is_not_the_one_under_the_playhead() {
        let mut state = state_with_clip();
        let target = KeyframeTarget::Property(ClipProperty::Opacity);
        state.run(|project| {
            let mut next = project.clone();
            next.tracks[0].clips[0].motion.keyframes.insert(ClipProperty::Opacity, vec![Keyframe { at: Time::from_ticks(-10), value: 0.5, easing: Easing::Linear }]);
            Ok(next)
        });
        let start = state.project().tracks[0].clips[0].start;
        state.set_playhead(start.saturating_add(Time::from_ticks(100)));
        assert_eq!(state.keyframe_at_playhead(key(0), &target), None);
    }

    #[test]
    fn a_number_shows_the_value_of_the_keyframe_the_playhead_is_on() {
        let mut state = state_with_clip();
        let target = KeyframeTarget::Property(ClipProperty::Opacity);
        for (at, value) in [(3_003, 0.5), (9_003, 1.0)] {
            state.run(|project| engine::set_keyframe(project, key(0), &target, Time::from_ticks(at), value, None));
        }
        let start = state.project().tracks[0].clips[0].start;
        state.set_playhead(start.saturating_add(Time::from_ticks(3_004)));
        assert_eq!(state.property_shown(key(0), ClipProperty::Opacity), Some(0.5));
    }

    #[test]
    fn a_place_is_not_made_before_the_probe_says_what_shape_the_picture_is() {
        let mut state = state_with_clip();
        assert!(!state.placement_ready(key(0)), "the source is not probed");
        state.visuals.borrow_mut().set_known_for_test("C:/media/a.mp4", 0.0);
        assert!(!state.placement_ready(key(0)), "a probe without a shape says nothing either");
        state.set_playhead(seconds(1));
        let before = state.project().clone();
        state.toggle_keyframe(key(0), KeyframeTarget::Property(ClipProperty::X), 0.0);
        state.live_motion_value(key(0), ClipProperty::Width, 0.5);
        state.commit_live();
        assert_eq!(state.project(), &before, "no place was made from the shape of the output");
        state.visuals.borrow_mut().set_known_for_test("C:/media/a.mp4", 1.0);
        assert!(state.placement_ready(key(0)));
        state.toggle_keyframe(key(0), KeyframeTarget::Property(ClipProperty::X), 0.0);
        assert!(state.project().tracks[0].clips[0].placement.is_some());
    }

    #[test]
    fn resetting_an_effect_drops_its_keyframes() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        state.add_effect_package("blur");
        state.set_playhead(seconds(1));
        state.toggle_keyframe(key(0), KeyframeTarget::EffectParam { effect: 0, param: "radius".into() }, 3.0);
        state.reset_effect(0);
        let effect = &state.project().tracks[0].clips[0].effects[0];
        assert!(effect.keyframes.is_empty() && effect.params.is_empty());
    }

    #[test]
    fn deleting_a_track_takes_its_clips_moves_the_selection_down_and_undoes_in_one_step() {
        let mut state = state_with_clip();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(2, Path::new("C:/media/b.mp4"));
        assert_eq!(state.selection, Some(ClipKey { track: 2, clip: 0 }));
        state.remove_track(0);
        assert_eq!(state.project().tracks.len(), 2);
        assert_eq!(state.selection, Some(ClipKey { track: 1, clip: 0 }), "the selected clip moved down with its track");
        state.remove_track(1);
        assert_eq!(state.selection, None, "the selected clip went with its track");
        state.undo();
        assert_eq!(state.project().tracks.len(), 2);
        assert_eq!(state.project().tracks[1].clips.len(), 1);
    }

    #[test]
    fn a_locked_track_is_not_deleted() {
        let mut state = state_with_clip();
        state.toggle_track_locked(0);
        state.remove_track(0);
        assert_eq!(state.project().tracks.len(), 2);
        assert_eq!(state.project().tracks[0].clips.len(), 1);
    }

    fn state_with_clip() -> EditorState {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_track(TrackKind::Audio);
        state.add_clip_from_file(0, Path::new("C:/media/a.mp4"));
        state
    }

    fn key(clip: usize) -> ClipKey {
        ClipKey { track: 0, clip }
    }

    fn clips(project: &Project, track: usize) -> Vec<(Time, Time)> {
        project.tracks[track].clips.iter().map(|clip| (clip.start, clip.duration)).collect()
    }

    fn installed_effect() -> InstalledPackage {
        InstalledPackage { package: "packages/gpufx/user/t.demo.zip".to_owned(), name: "My Effect".to_owned(), kind: PackageKind::Effect, replaced: false }
    }

    #[test]
    fn importing_an_effect_without_a_picture_clip_selected_keeps_the_tabs_and_preselects_it() {
        let mut state = state_with_clip();
        let tabs = (state.ui.clip_tab, state.ui.picture_tab);
        state.select(None);
        state.show_installed_package(&installed_effect());
        assert_eq!((state.ui.clip_tab, state.ui.picture_tab), tabs, "no clip selected");
        assert_eq!(state.effect_picker.selected.as_deref(), Some("packages/gpufx/user/t.demo.zip"));
        state.add_clip_from_file(1, Path::new("C:/media/a.mp3"));
        state.select(Some(ClipKey { track: 1, clip: 0 }));
        assert!(state.selection().is_some(), "the sound clip is selected");
        state.effect_picker.selected = None;
        state.show_installed_package(&installed_effect());
        assert_eq!((state.ui.clip_tab, state.ui.picture_tab), tabs, "a sound clip has no picture");
        assert_eq!(state.effect_picker.selected.as_deref(), Some("packages/gpufx/user/t.demo.zip"));
    }

    #[test]
    fn importing_an_effect_with_a_picture_clip_selected_opens_its_effects_tab() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        state.show_installed_package(&installed_effect());
        assert_eq!((state.ui.clip_tab, state.ui.picture_tab), (ClipTab::Picture, PictureTab::Effects));
    }

    fn locked_clip_state() -> EditorState {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        state.toggle_track_locked(0);
        state
    }

    #[test]
    fn reversing_a_clip_is_one_undo_step_and_a_still_says_why_it_cannot() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        let before = state.project().clone();
        state.set_reverse(true);
        assert!(state.project().tracks[0].clips[0].reverse);
        state.undo();
        assert_eq!(state.project(), &before, "one step back undoes it");
        let mut project = before.clone();
        project.tracks[0].clips[0].source = "logo.png".into();
        let mut image = EditorState::default();
        image.replace_project(project, None);
        image.select(Some(key(0)));
        image.set_reverse(true);
        assert_eq!(image.status(), &Status::Refused(Message::EditReverseOfStill(TrackLabel::Video(1))));
    }

    #[test]
    fn locking_refuses_edits_of_the_track_with_a_translated_reason() {
        let mut state = locked_clip_state();
        assert!(state.is_track_locked(0));
        let before = state.project().clone();
        state.set_playhead(seconds(5));
        state.split_selected();
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Refused(Message::EditTrackLocked(TrackLabel::Video(1))));
        state.delete_selected();
        assert_eq!(state.project(), &before, "Delete is refused too");
        state.set_muted(true);
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_locked_clip_can_still_be_selected_and_its_refused_edit_leaves_the_selection() {
        let mut state = locked_clip_state();
        state.select(None);
        state.select(Some(key(0)));
        assert_eq!(state.selection(), Some(key(0)));
        state.delete_selected();
        assert_eq!(state.selection(), Some(key(0)));
    }

    #[test]
    fn hiding_is_an_undoable_step_and_the_lock_stays_through_it() {
        let mut state = state_with_clip();
        state.toggle_track_locked(0);
        state.toggle_track_hidden(0);
        let revision = state.revision();
        assert!(state.project().tracks[0].locked && state.project().tracks[0].hidden);
        state.undo();
        assert!(state.revision() > revision);
        assert!(state.project().tracks[0].locked && !state.project().tracks[0].hidden);
    }

    #[test]
    fn ctrl_z_after_locking_undoes_the_earlier_edit_and_leaves_the_lock() {
        let mut state = state_with_clip();
        state.toggle_track_hidden(0);
        state.toggle_track_locked(0);
        state.undo();
        assert!(!state.project().tracks[0].hidden, "the step before the lock");
        assert!(state.project().tracks[0].locked, "the lock is not undone");
    }

    #[test]
    fn locking_does_not_clear_redo_and_undo_keeps_the_lock_state_of_now() {
        let mut state = state_with_clip();
        state.toggle_track_hidden(0);
        state.undo();
        state.toggle_track_locked(0);
        assert!(state.can_redo(), "the lock is not an edit that replaces the future");
        state.redo();
        assert!(state.project().tracks[0].hidden);
        assert!(state.project().tracks[0].locked);
    }

    #[test]
    fn a_lock_dirties_the_project_survives_save_and_reopen_and_stays_out_of_the_audio() {
        let mut state = state_with_clip();
        state.mark_saved(PathBuf::from("a.json"));
        let audio = state.audio_revision();
        state.toggle_track_locked(0);
        assert!(state.is_dirty());
        assert_eq!(state.audio_revision(), audio);
        let folder = std::env::temp_dir().join(format!("gpufx-editor-lock-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("p.json");
        crate::project_file::save_project_file(state.project(), &file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let reopened = crate::project_file::parse_project(&text, &file, &engine::AcceptAll).unwrap();
        assert!(reopened.tracks[0].locked);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn locking_waits_for_a_held_control() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        state.live_gain(-6.0);
        state.toggle_track_locked(0);
        assert!(!state.is_track_locked(0));
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst));
    }

    #[test]
    fn hiding_a_track_makes_preview_and_audio_follow() {
        let mut state = state_with_clip();
        let (revision, audio) = (state.revision(), state.audio_revision());
        state.toggle_track_hidden(0);
        assert!(state.revision() > revision, "the preview is asked for again");
        assert!(state.audio_revision() > audio, "playback gets the new project");
        assert!(state.is_dirty());
    }

    #[test]
    fn toggling_lock_leaves_the_audio_revision_alone_but_toggling_hide_changes_it() {
        let mut state = state_with_clip();
        let (revision, audio) = (state.revision(), state.audio_revision());
        state.toggle_track_locked(0);
        assert!(state.revision() > revision, "the project changed and is dirty");
        assert_eq!(state.audio_revision(), audio, "a lock is not heard");
        state.toggle_track_locked(0);
        assert_eq!(state.audio_revision(), audio);
        state.toggle_track_hidden(0);
        assert!(state.audio_revision() > audio, "a hidden track is not heard");
    }

    #[test]
    fn unlocking_a_frame_on_a_locked_row_names_that_row() {
        let mut state = locked_clip_state();
        state.clear_lock(key(0));
        assert_eq!(state.status(), &Status::Refused(Message::EditTrackLocked(TrackLabel::Video(1))));
    }

    #[test]
    fn a_lock_on_a_layer_of_several_clips_is_refused_with_why() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        assert!(state.run_layers(|layers| engine::layer_edit::add_clip(layers, id, engine::Clip { start: Time::from_ticks(10 * engine::TICKS_PER_SECOND), ..layers_clip(layers, id) })));
        let before = state.project().clone();
        state.lock_to_track(key(0), 1);
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Refused(Message::LockSeveralClips));
    }

    /// Gives layer `id` an anchor off the middle, a skew and an effect of its own, and puts it in
    /// a group: what the flat view does not show.
    fn dress_layer(state: &mut EditorState, id: engine::layer::LayerId) -> engine::layer::LayerId {
        state.change_layer_motion(id, |motion| (motion.anchor, motion.skew_x) = ([0.0, 1.0], 12.0));
        let effect: engine::Effect = serde_json::from_value(serde_json::json!({ "package": "blur" })).unwrap();
        state.set_layer_effects(id, vec![effect]);
        state.group_layers(&[id]);
        engine::layer_edit::layer_place(state.layers(), id).and_then(|place| place.parent).expect("grouped")
    }

    #[test]
    fn edits_of_the_extras_and_of_motion_tracks_leave_a_dressed_layer_alone() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let mut frame = engine::layer_edit::find_layer(state.layers(), id).unwrap().frame.clone();
        frame.auto_size = true;
        assert!(state.run_layers(|layers| engine::layer_edit::set_layer_frame(layers, id, frame)));
        let dressed = |state: &EditorState| (engine::layer_edit::find_layer(state.layers(), id).cloned(), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone(), g.effects.clone())));
        let before = dressed(&state);
        let source = engine::layer_edit::find_layer(state.layers(), id).unwrap().clips[0].clip.source.clone();
        let track = engine::MotionTrack { id: 5, media_path: source, aspect: 16.0 / 9.0, samples: Vec::new() };
        assert!(state.run_extras(|project| engine::set_motion_track(project, track)));
        state.set_playhead(Time::from_ticks(engine::TICKS_PER_SECOND));
        state.add_marker_at_playhead();
        assert_eq!(state.layers().markers.len(), 1);
        state.live_track_smooth(5, 0.5);
        state.commit_live();
        state.delete_motion_track(5);
        assert!(state.layers().motion_tracks.is_empty(), "{:?}", state.status);
        // Rows, other layers and the output.
        let rows = state.project().tracks.len();
        state.add_track(TrackKind::Video);
        assert_eq!(state.project().tracks.len(), rows + 1, "{:?}", state.status);
        state.selection = None;
        state.add_text_at_playhead();
        state.toggle_track_hidden(rows);
        state.set_frame_rate(FrameRate::whole(25));
        state.remove_marker(0);
        assert!(state.layers().markers.is_empty(), "{:?}", state.status);
        assert_eq!(dressed(&state), before, "the dressed layer and its group are untouched");
    }

    #[test]
    fn adding_clips_makes_layers_and_leaves_the_others_as_they_are() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let dressed = (engine::layer_edit::find_layer(state.layers(), id).cloned(), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone())));
        let before = state.layers().tracks.len();
        // An adjustment on a new row, a censor and a dropped sticker each make one layer.
        state.set_playhead(Time::from_ticks(engine::TICKS_PER_SECOND));
        assert!(state.add_adjustment_at_playhead());
        state.add_censor_at_playhead();
        assert_eq!(state.status(), &Status::Info(Message::CensorAdded));
        let layers = state.layers();
        assert_eq!(layers.tracks.len(), before + 2, "a video row for the adjustment, a sticker row for the censor");
        let kinds: Vec<_> = layers.tracks[before..].iter().map(|track| (track.layers.len(), track.layers[0].kind, track.layers[0].motion.anchor)).collect();
        assert_eq!(kinds, vec![(1, engine::layer::LayerKind::Sticker, [0.5, 0.5]), (1, engine::layer::LayerKind::Sticker, [0.5, 0.5])], "new layers anchor in the middle");
        let censor = &layers.tracks[before + 1].layers[0];
        assert!(censor.clips[0].clip.is_censor() && censor.frame.aspect.is_some() && !censor.frame.auto_size);
        let selected = state.selection.expect("the censor is selected");
        assert_eq!(state.layer_of(selected).map(|(layer, _)| layer), Some(censor.id));
        let after = (engine::layer_edit::find_layer(state.layers(), id).cloned(), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone())));
        assert_eq!(after, dressed, "the dressed layer and its group are untouched");
        // A refusal of the flat timeline stays the same.
        let row = state.project().tracks.iter().position(|track| track.clips.iter().any(|clip| clip.is_censor())).expect("the censor row");
        assert!(!state.run_add_clip(row, None, engine::censor_clip(Time::from_ticks(engine::TICKS_PER_SECOND), Time::from_ticks(engine::TICKS_PER_SECOND), engine::CensorContent::default(), None)));
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn row_and_output_edits_run_on_the_layers_and_leave_a_dressed_layer_alone() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let dressed = |state: &EditorState| (engine::layer_edit::find_layer(state.layers(), id).cloned(), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone(), g.tracks.len())));
        let before = dressed(&state);
        let tracks = state.layers().tracks.len();
        state.add_track(TrackKind::Sticker);
        assert_eq!(state.layers().tracks.len(), tracks + 1);
        assert_eq!(state.layers().tracks[tracks].view_hint.kind, Some(TrackKind::Sticker), "the empty row keeps its kind");
        let row = state.project().tracks.iter().position(|track| track.kind == TrackKind::Sticker && track.clips.is_empty()).expect("the new row");
        state.toggle_track_hidden(row);
        assert!(state.layers().tracks[tracks].hidden);
        state.set_output_size(720, 1280);
        state.set_frame_rate(FrameRate::whole(25));
        assert_eq!((state.layers().output.width, state.layers().output.height, state.layers().output.frame_rate), (720, 1280, FrameRate::whole(25)));
        state.remove_track(row);
        assert_eq!(state.layers().tracks.len(), tracks);
        assert_eq!(dressed(&state), before, "the dressed layer and its group are untouched");
        // The row of the group holds a group: removing it is refused, as before.
        let top = state.layers().tracks.iter().position(|track| track.layers.iter().any(|layer| layer.id == group)).expect("the track of the group");
        let shown = state.project().tracks.iter().position(|track| matches!(track.origin.0, Some(engine::TrackRef::Picture { parent: None, index }) if index == top)).expect("the row of the group");
        state.remove_track(shown);
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(dressed(&state), before);
    }

    fn layers_clip(layers: &engine::layer::LayerProject, id: engine::layer::LayerId) -> engine::Clip {
        engine::layer_edit::find_layer(layers, id).expect("the layer").clips[0].clip.clone()
    }

    #[test]
    fn a_refused_clip_edit_names_the_row_on_screen() {
        let mut state = state_with_clip();
        state.add_track(TrackKind::Video);
        let row = state.project().tracks.iter().position(|track| track.kind == TrackKind::Video && track.clips.is_empty()).expect("the new row");
        state.add_clip_from_file(row, Path::new("C:/media/b.mp4"));
        let shown = ClipKey { track: row, clip: 0 };
        let at = Time::from_ticks(1000 * engine::TICKS_PER_SECOND);
        let flat = engine::split_clip(state.project(), shown, at).expect_err("outside the clip");
        assert!(!state.run_clip(shown, |project, key| engine::split_clip(project, key, at)));
        assert_eq!(state.status(), &Status::Refused(refusal_message(state.project(), &flat)));
    }

    #[test]
    fn restyling_a_sound_row_says_its_kind_is_wrong() {
        let state = state_with_clip();
        let row = state.project().tracks.iter().position(|track| track.kind == TrackKind::Audio).expect("a sound row");
        assert!(matches!(state.restyle_command(row, None, Vec::new()), Err(EditError::TrackKindMismatch { from: TrackKind::Audio, .. })));
    }

    #[test]
    fn a_locked_track_can_still_be_hidden_and_unlocked() {
        let mut state = locked_clip_state();
        state.toggle_track_hidden(0);
        assert!(state.project().tracks[0].hidden);
        state.toggle_track_locked(0);
        assert!(!state.project().tracks[0].locked);
    }

    #[test]
    fn a_drag_on_a_locked_track_does_not_start_and_says_why() {
        let mut state = locked_clip_state();
        state.begin_clip_drag(crate::timeline::hit::ClipHit { key: key(0), zone: crate::timeline::hit::ClipZone::Body }, seconds(1));
        assert_eq!(state.drag, None);
        assert_eq!(state.status(), &Status::Refused(Message::EditTrackLocked(TrackLabel::Video(1))));
    }

    #[test]
    fn dropping_a_clip_on_a_locked_track_is_refused_and_the_clip_stays() {
        let mut state = state_with_clip();
        state.add_track(TrackKind::Video);
        state.toggle_track_locked(2);
        let before = state.project().clone();
        state.finish_drag(EditCommand::Move { key: key(0), track: 2, desired_start: seconds(1) });
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Refused(Message::EditTrackLocked(TrackLabel::Video(2))));
    }

    #[test]
    fn a_new_clip_is_selected_and_uses_the_default_length() {
        let state = state_with_clip();
        assert_eq!(state.selection(), Some(key(0)));
        assert_eq!(clips(state.project(), 0), vec![(Time::ZERO, DEFAULT_CLIP_DURATION)]);
        assert_eq!(state.status(), &Status::Info(Message::Added("a.mp4".to_owned())));
    }

    #[test]
    fn a_second_clip_lands_after_the_first() {
        let mut state = state_with_clip();
        state.add_clip_from_file(0, Path::new("b.mp4"));
        assert_eq!(clips(state.project(), 0)[1].0, DEFAULT_CLIP_DURATION);
        assert_eq!(state.selection(), Some(key(1)));
    }

    fn video_probe(video: Option<i64>, audio: Option<i64>) -> MediaProbe {
        MediaProbe {
            has_video: video.is_some(),
            has_audio: audio.is_some(),
            video_duration: video.map(seconds),
            audio_duration: audio.map(seconds),
            video_problem: None,
            audio_problem: None,
        }
    }

    #[test]
    fn a_file_without_sound_is_refused_on_an_audio_track_only() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.add_probed_file(1, Path::new("silent.mp4"), &video_probe(Some(3), None));
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Refused(Message::StreamMissing { name: "silent.mp4".to_owned(), stream: StreamKind::Audio }));
        state.add_probed_file(1, Path::new("sound.wav"), &video_probe(None, Some(3)));
        assert_eq!(state.project().tracks[1].clips.len(), 1);
        state.add_probed_file(0, Path::new("silent.mp4"), &video_probe(Some(3), None));
        assert_eq!(state.project().tracks[0].clips.len(), 2, "a video track does not need sound");
    }

    #[test]
    fn an_audio_only_file_is_refused_on_a_video_track() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.add_probed_file(0, Path::new("music.mp3"), &video_probe(None, Some(4)));
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Refused(Message::StreamMissing { name: "music.mp3".to_owned(), stream: StreamKind::Video }));
    }

    #[test]
    fn an_unusable_stream_is_refused_with_its_real_reason() {
        let mut state = state_with_clip();
        let probe = MediaProbe { video_problem: Some("no decoder for its video codec hevc".to_owned()), ..video_probe(None, Some(4)) };
        state.add_probed_file(0, Path::new("movie.mkv"), &probe);
        assert_eq!(state.status(), &Status::Refused(Message::StreamUnusable { name: "movie.mkv".to_owned(), stream: StreamKind::Video, reason: "no decoder for its video codec hevc".to_owned() }));
    }

    #[test]
    fn a_probed_clip_takes_the_length_of_the_stream_its_track_plays() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_track(TrackKind::Audio);
        state.add_probed_file(0, Path::new("a.mp4"), &video_probe(Some(5), Some(8)));
        assert_eq!(state.project().tracks[0].clips[0].duration, seconds(5));
        assert_eq!(state.status(), &Status::Info(Message::AddedWithLength { name: "a.mp4".to_owned(), seconds: "5.00".to_owned() }));
        state.add_probed_file(1, Path::new("a.mp4"), &video_probe(Some(5), Some(8)));
        assert_eq!(state.project().tracks[1].clips[0].duration, seconds(8));
    }

    #[test]
    fn a_probed_clip_with_no_stated_length_gets_the_default_and_says_so() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        let unknown = MediaProbe { has_video: true, has_audio: false, video_duration: None, audio_duration: None, video_problem: None, audio_problem: None };
        state.add_probed_file(0, Path::new("raw.h264"), &unknown);
        assert_eq!(state.project().tracks[0].clips[0].duration, DEFAULT_CLIP_DURATION);
        assert!(matches!(state.status(), Status::Info(Message::AddedNoLength { .. })), "{:?}", state.status());
    }

    #[test]
    fn a_refused_edit_is_told_in_the_language_of_the_editor() {
        let mut state = EditorState::default();
        state.set_language(Language::from_code("vi").unwrap());
        state.add_clip_from_file(7, Path::new("a.mp4"));
        assert_eq!(state.status(), &Status::Refused(Message::EditTrackNotFound(8)));
        assert_eq!(Language::from_code("vi").unwrap().text(&Message::EditTrackNotFound(8)), "Track 8 không tồn tại");
    }

    #[test]
    fn every_edit_refusal_has_text_and_names_its_track_as_the_timeline_does() {
        let mut project = EditorState::default().project().clone();
        for kind in [TrackKind::Video, TrackKind::Audio, TrackKind::Video] {
            project.tracks.push(engine::Track { origin: Default::default(), kind, clips: Vec::new(), transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
        }
        let key = ClipKey { track: 2, clip: 0 };
        let at = Time::from_seconds(3).unwrap();
        let errors = [
            EditError::ClipNotFound { key },
            EditError::EffectNotFound { key, effect: 0 },
            EditError::TransitionNotFound { track: 2, after_clip: 0 },
            EditError::NoRoom { track: 2 },
            EditError::Overlap { track: 2, start: at, end: at },
            EditError::TimeOverflow { key },
            EditError::TransitionOnEdge { key, edge: "start" },
            EditError::TransitionOnEdge { key, edge: "end" },
            EditError::BeforeSourceStart { key, source_in: at },
            EditError::SplitOutsideClip { key, at },
            EditError::SplitInsideFade { key, at },
            EditError::SplitInsideTransition { key, at },
            EditError::SplitInsideHold { key, at },
            EditError::SpeedOverlap { key, end: at, next_start: at },
        ];
        for error in &errors {
            let message = refusal_message(&project, error);
            assert!(!matches!(message, Message::Technical(_)), "{error:?}");
            assert!(Language::ENGLISH.text(&message).starts_with("Video track 2"), "{error:?}");
            assert!(Language::from_code("vi").unwrap().text(&message).starts_with("Track video 2"), "{error:?}");
        }
        let start = refusal_message(&project, &EditError::TransitionOnEdge { key, edge: "start" });
        let end = refusal_message(&project, &EditError::TransitionOnEdge { key, edge: "end" });
        assert_ne!(Language::from_code("vi").unwrap().text(&start), Language::from_code("vi").unwrap().text(&end));

        let mismatch = refusal_message(&project, &EditError::TrackKindMismatch { from: TrackKind::Audio, to: TrackKind::Video });
        assert_eq!(Language::ENGLISH.text(&mismatch), "A clip cannot move from an audio track to a video track");
        assert_eq!(Language::from_code("vi").unwrap().text(&mismatch), "Không thể chuyển clip từ track âm thanh sang track video");
        assert_eq!(refusal_message(&project, &EditError::TrackNotFound { track: 9 }), Message::EditTrackNotFound(10));
        let invalid = refusal_message(&project, &EditError::Invalid(Vec::new()));
        assert!(Language::from_code("vi").unwrap().text(&invalid).starts_with("Kết quả không hợp lệ"));
    }

    #[test]
    fn another_project_changes_the_generation_and_an_edit_does_not() {
        let mut state = EditorState::default();
        let first = state.project_generation();
        state.add_clip_from_file(0, Path::new("a.mp4"));
        assert_eq!(state.project_generation(), first, "an edit keeps the project");
        state.new_project();
        assert_ne!(state.project_generation(), first, "a save begun for the old project is not for this one");
    }

    #[test]
    fn a_missing_track_is_reported_not_panicked() {
        let mut state = EditorState::default();
        state.add_clip_from_file(7, Path::new("a.mp4"));
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn split_selects_the_right_half_even_when_the_cut_moves() {
        let mut moved = 0;
        for offset in 1000..1040 {
            let project = {
                let mut base = default_project();
                base.tracks.push(engine::Track { origin: Default::default(), kind: TrackKind::Video, clips: Vec::new(), transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
                let mut clip = new_clip("a.mp4", Time::ZERO, DEFAULT_CLIP_DURATION);
                clip.source_in = Time::from_ticks(1);
                base.tracks[0].clips.push(clip);
                base
            };
            let mut state = EditorState::new(project);
            state.select(Some(key(0)));
            let at = Time::from_ticks(offset);
            state.set_playhead(at);
            state.split_selected();

            assert_eq!(state.selection(), Some(key(1)), "cut at {at}");
            let parts = clips(state.project(), 0);
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[1].0.ticks() + parts[1].1.ticks(), DEFAULT_CLIP_DURATION.ticks());
            assert!((parts[1].0.ticks() - offset).abs() <= 14);
            if parts[1].0 != at {
                moved += 1;
            }
        }
        assert!(moved > 0, "no cut moved, so the test would not catch a lookup by time");
    }

    fn one_clip_state() -> EditorState {
        let mut base = default_project();
        base.tracks.push(engine::Track { origin: Default::default(), kind: TrackKind::Video, clips: Vec::new(), transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
        base.tracks[0].clips.push(new_clip("a.mp4", Time::ZERO, DEFAULT_CLIP_DURATION));
        let mut state = EditorState::new(base);
        state.select(Some(key(0)));
        state
    }

    #[test]
    fn freeze_selected_inserts_the_freeze_frame_selects_it_and_undoes_in_one_step() {
        let mut state = one_clip_state();
        let before = state.project().clone();
        state.set_playhead(Time::from_ticks(DEFAULT_CLIP_DURATION.ticks() / 2));
        state.freeze_selected();
        assert_eq!(state.selection(), Some(key(1)));
        let parts = &state.project().tracks[0].clips;
        assert_eq!(parts.len(), 3);
        assert!(parts[1].freeze && parts[1].duration == engine::FREEZE_FRAME_LENGTH);
        assert_eq!(parts[2].end(), DEFAULT_CLIP_DURATION.checked_add(engine::FREEZE_FRAME_LENGTH), "the rest moves later");
        // The duration field of a freeze frame sets its timeline length (the next clip blocks growing).
        state.apply_clip_field(ClipField::Duration(1.0));
        assert_eq!(state.project().tracks[0].clips[1].duration, Time::from_ticks(engine::TICKS_PER_SECOND));
        state.undo();
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_ramp_preset_retimes_the_clip_and_refuses_a_split() {
        let mut state = one_clip_state();
        state.set_ramp_preset(Some(engine::RampPreset::SlowMiddle));
        let clip = state.project().tracks[0].clips[0].clone();
        assert_eq!(clip.ramp, Some(engine::RampPreset::SlowMiddle.ramp()));
        assert!(clip.duration > DEFAULT_CLIP_DURATION, "slow in the middle: longer");
        state.set_playhead(Time::from_ticks(clip.duration.ticks() / 2));
        state.split_selected();
        assert_eq!(state.project().tracks[0].clips.len(), 1);
        assert_eq!(refusal_message(state.project(), &EditError::RampedClip { key: key(0) }), Message::EditRampedClip(TrackLabel::Video(1)));
        state.set_ramp_preset(None);
        assert_eq!(state.project().tracks[0].clips[0].ramp, None);
    }

    #[test]
    fn split_outside_the_clip_is_refused_with_a_status() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(50));
        let before = state.project().clone();
        state.split_selected();
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn split_and_delete_without_selection_explain_themselves() {
        let mut state = EditorState::default();
        state.split_selected();
        assert!(matches!(state.status(), Status::Info(_)));
        state.delete_selected();
        assert!(matches!(state.status(), Status::Info(_)));
    }

    #[test]
    fn delete_clears_the_selection_and_undo_restores_the_clip() {
        let mut state = state_with_clip();
        let with_clip = state.project().clone();
        state.delete_selected();
        assert_eq!(state.selection(), None);
        assert!(state.project().tracks[0].clips.is_empty());
        state.undo();
        assert_eq!(state.project(), &with_clip);
        state.redo();
        assert!(state.project().tracks[0].clips.is_empty());
    }

    #[test]
    fn undo_and_redo_drop_stale_selection() {
        let mut state = state_with_clip();
        state.undo();
        assert_eq!(state.selection(), None);
        state.select(Some(key(0)));
        state.redo();
        assert_eq!(state.selection(), None);
    }

    #[test]
    fn undo_with_an_empty_history_reports_it() {
        let mut state = EditorState::default();
        state.undo();
        assert_eq!(state.status(), &Status::Info(Message::NothingToUndo));
        state.redo();
        assert_eq!(state.status(), &Status::Info(Message::NothingToRedo));
    }

    #[test]
    fn a_drop_on_a_taken_place_lands_next_to_it_and_stays_selected() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(30));
        state.add_clip_from_file(0, Path::new("b.mp4"));
        // The clip at 30 s asked to sit at 5 s: the free spot next to the first clip is 10 s.
        state.finish_drag(EditCommand::Move { key: key(1), track: 0, desired_start: seconds(5) });
        assert_eq!(state.status(), &Status::Idle);
        assert_eq!(clips(state.project(), 0)[1].0, seconds(10));
        assert_eq!(state.selection(), Some(key(1)));
        assert_eq!(state.drag, None);
    }

    #[test]
    fn a_drop_on_another_kind_of_track_is_refused_with_a_status() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.finish_drag(EditCommand::Move { key: key(0), track: 1, desired_start: Time::ZERO });
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_drop_on_the_same_place_adds_no_undo_step() {
        let mut state = state_with_clip();
        state.add_clip_from_file(0, Path::new("b.mp4"));
        state.undo();
        assert!(state.can_redo(), "the redo step must be alive before the drop");
        state.select(Some(key(0)));
        state.finish_drag(EditCommand::Move { key: key(0), track: 0, desired_start: Time::ZERO });
        assert!(state.can_redo(), "a drop that changes nothing must not clear the redo stack");
        assert_eq!(state.selection(), Some(key(0)));
    }

    fn state_with_two_clips_and_a_drag_on_the_first() -> EditorState {
        let mut state = state_with_clip();
        state.set_playhead(seconds(30));
        state.add_clip_from_file(0, Path::new("b.mp4"));
        state.select(Some(key(0)));
        state.drag = Some(ClipDrag { key: key(0), kind: DragKind::Move, grab_offset: Time::ZERO });
        state
    }

    #[test]
    fn editing_during_a_drag_changes_nothing_and_says_why() {
        let mut state = state_with_two_clips_and_a_drag_on_the_first();
        let before = state.project().clone();
        let drag = state.drag;
        state.delete_selected();
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst));
        state.set_playhead(seconds(5));
        state.split_selected();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("c.mp4"));
        state.undo();
        state.redo();
        assert_eq!(state.project(), &before);
        assert_eq!(state.drag, drag);
        assert_eq!(state.selection(), Some(key(0)));
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst));
    }

    #[test]
    fn undo_and_redo_do_not_cancel_a_drag() {
        let mut state = state_with_two_clips_and_a_drag_on_the_first();
        let drag = state.drag;
        state.undo();
        assert_eq!(state.drag, drag);
        state.redo();
        assert_eq!(state.drag, drag);
    }

    #[test]
    fn a_key_in_range_that_names_another_clip_does_not_move_that_clip() {
        let mut state = state_with_two_clips_and_a_drag_on_the_first();
        // Delete pressed in the middle of the drag of a.mp4. If it went through, key 0 would name
        // b.mp4 and the release would move that clip instead.
        state.delete_selected();
        state.finish_drag(EditCommand::Move { key: key(0), track: 0, desired_start: seconds(60) });
        let placed: Vec<(String, Time)> = state.project().tracks[0].clips.iter().map(|clip| (clip.source.clone(), clip.start)).collect();
        assert_eq!(placed, vec![("b.mp4".to_owned(), seconds(30)), ("C:/media/a.mp4".to_owned(), seconds(60))]);
    }

    #[test]
    fn a_control_held_after_escape_is_ignored_until_the_release() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.live_gain(-6.0);
        state.cancel_drag();
        state.live_gain(-3.0);
        assert!(!state.is_live(), "the slider still reports the pointer, which must not restart the edit");
        assert_eq!(state.project(), &before);
        state.pointer_released();
        state.live_gain(-3.0);
        assert!(state.is_live(), "after the release a new hold works");
    }

    #[test]
    fn a_refused_request_stays_on_the_status_line_until_the_hold_ends() {
        let mut state = state_with_clip();
        state.live_gain(-3.0);
        assert!(state.refuse_while_live());
        state.live_gain(-4.0);
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst), "the next step of the drag must not wipe it");
        state.pointer_released();
        assert_eq!(state.status(), &Status::Idle, "the release ends what it was waiting for");
    }

    #[test]
    fn a_held_time_field_blocks_edits_and_escape_clears_it() {
        let mut state = state_with_clip();
        state.ui.clip_field = Some(ClipField::Start(1.0));
        let before = state.project().clone();
        state.delete_selected();
        state.split_selected();
        state.undo();
        assert_eq!(state.project(), &before, "every edit waits for the release");
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst));
        state.cancel_drag();
        assert_eq!(state.ui.clip_field, None);
        assert!(state.hold_cancelled(), "the field keeps reporting the pointer until the release");
        state.pointer_released();
        assert!(!state.hold_cancelled());
        state.delete_selected();
        assert!(state.project().tracks[0].clips.is_empty());
    }

    #[test]
    fn escape_tells_audio_to_drop_a_preview_it_may_hold() {
        let mut state = state_with_clip();
        state.live_gain(-6.0);
        let audio = state.audio_revision();
        state.cancel_drag();
        assert!(state.audio_revision() > audio, "playback opened during the hold plays the preview");
    }

    #[test]
    fn cancel_drag_drops_the_drag_without_an_edit() {
        let mut state = state_with_two_clips_and_a_drag_on_the_first();
        let before = state.project().clone();
        state.cancel_drag();
        assert_eq!(state.drag, None);
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_finished_drag_still_edits() {
        let mut state = state_with_two_clips_and_a_drag_on_the_first();
        state.finish_drag(EditCommand::Move { key: key(0), track: 0, desired_start: seconds(60) });
        assert_eq!(state.drag, None);
        assert_eq!(clips(state.project(), 0)[1].0, seconds(60));
    }

    #[test]
    fn trimming_a_sped_clip_to_the_playhead_keeps_it_selected() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("a.mp4"));
        let key = ClipKey { track: 0, clip: 0 };
        state.select(Some(key));
        state.live_speed(1.5);
        state.commit_live();
        state.scrub_to(Time::from_ticks(90_001));
        state.trim_start_to_playhead();
        assert_ne!(state.project().tracks[0].clips[0].start, Time::ZERO);
        assert_eq!(state.selection(), Some(key));
    }

    #[test]
    fn a_speed_shows_every_decimal_the_project_stores_and_no_more() {
        assert_eq!(format_speed(1.237), "1.237x");
        assert_eq!(format_speed(1.004), "1.004x");
        assert_eq!(format_speed(2.0), "2x");
        assert_eq!(format_speed(0.1), "0.1x");
        assert_eq!(format_speed(10.0), "10x");
        assert_eq!(speed_text(1.5), "1.5");
    }

    #[test]
    fn trimming_to_a_playhead_in_the_last_grid_of_a_sped_clip_says_nothing_is_there() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("a.mp4"));
        let key = ClipKey { track: 0, clip: 0 };
        state.select(Some(key));
        state.live_speed(1.234);
        state.commit_live();
        let before = state.project().clone();
        let end = before.tracks[0].clips[0].end().unwrap();
        state.scrub_to(end.saturating_sub(Time::from_ticks(1)));
        state.trim_start_to_playhead();
        assert_eq!(state.status(), &Status::Info(Message::NothingAtPlayhead), "not a raw refusal");
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_speed_drag_is_one_undo_step_and_can_be_cancelled() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("a.mp4"));
        let key = ClipKey { track: 0, clip: 0 };
        state.select(Some(key));
        let before = state.project().tracks[0].clips[0].clone();
        state.live_speed(2.0);
        state.live_speed(4.0);
        assert_eq!(state.project().tracks[0].clips[0].speed, 4.0, "the preview follows the drag");
        state.commit_live();
        let done = state.project().tracks[0].clips[0].clone();
        assert_eq!((done.speed, done.source_in, done.start), (4.0, before.source_in, before.start));
        assert_eq!(done.source_end(), before.source_end(), "the same part of the source");
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0], before, "one undo step");

        state.live_speed(2.0);
        state.cancel_live();
        assert_eq!(state.project().tracks[0].clips[0], before, "Esc restores the clip");
    }

    #[test]
    fn a_speed_against_a_neighbour_stays_where_it_is_with_no_refusal() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("a.mp4"));
        state.add_clip_from_file(0, Path::new("b.mp4"));
        let key = ClipKey { track: 0, clip: 0 };
        state.select(Some(key));
        let before = state.project().tracks[0].clips[0].clone();
        state.live_speed(0.5);
        state.commit_live();
        assert_eq!(state.project().tracks[0].clips[0], before, "the next clip touches it");
        assert!(!matches!(state.status(), Status::Refused(_)), "{:?}", state.status());
    }

    /// Two clips with a gap: the first at 0, the second where the first would need less than
    /// twice its length.
    fn state_with_a_gap() -> (EditorState, ClipKey, Time) {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("a.mp4"));
        let length = state.project().tracks[0].clips[0].duration;
        let next = Time::from_ticks(length.ticks() * 3 / 2);
        state.set_playhead(next);
        state.add_clip_from_file(0, Path::new("b.mp4"));
        let key = ClipKey { track: 0, clip: 0 };
        state.select(Some(key));
        (state, key, next)
    }

    #[test]
    fn a_fast_drag_lands_exactly_on_the_next_clip_with_no_refusal() {
        let (mut state, key, next) = state_with_a_gap();
        state.live_speed(0.1);
        assert!(!matches!(state.status(), Status::Refused(_)), "{:?}", state.status());
        state.commit_live();
        let clip = state.project().tracks[0].clips[0].clone();
        assert!(clip.end().unwrap() <= next, "stays clear of the next clip");
        assert_ne!(clip.speed, 1.0, "the clip did change");
        // One step slower no longer fits: this is the limit, not a stop short of it.
        assert!(matches!(set_speed(state.project(), key, clip.speed - 0.001), Err(EditError::SpeedOverlap { .. })));
    }

    #[test]
    fn a_fast_drag_to_a_short_length_stops_where_the_fades_still_fit() {
        let (mut state, key, _) = state_with_a_gap();
        let length = state.project().tracks[0].clips[0].duration;
        state.live_fades(Time::from_ticks(length.ticks() / 2), Time::from_ticks(length.ticks() / 4));
        state.commit_live();
        state.live_speed(10.0);
        assert!(!matches!(state.status(), Status::Refused(_)), "{:?}", state.status());
        state.commit_live();
        let clip = state.project().tracks[0].clips[0].clone();
        assert!(clip.speed < 10.0 && clip.speed > 1.0, "{}", clip.speed);
        assert!(clip.duration >= clip.fade_in.saturating_add(clip.fade_out));
        assert!(set_speed(state.project(), key, clip.speed + 0.001).is_err(), "one step faster does not fit");
    }

    #[test]
    fn speed_limits_follow_the_gap_the_fades_and_the_start_transition() {
        let (state, key, _) = state_with_a_gap();
        let (lowest, highest) = speed_limits(state.project(), key).unwrap();
        assert!((lowest - 2.0 / 3.0).abs() < 0.002, "{lowest}");
        assert_eq!(highest, 10.0);
        let second = ClipKey { track: 0, clip: 1 };
        assert_eq!(speed_limits(state.project(), second), Some((0.1, 10.0)), "nothing after the last clip");
        let mut joined = state.project().clone();
        let transition = engine::Transition { after_clip: 0, package: "fade".to_owned(), duration: joined.tracks[0].clips[1].duration, params: Default::default() };
        joined.tracks[0].transitions.push(transition);
        assert_eq!(speed_limits(&joined, key), None, "a transition on its end");
        let (_, highest) = speed_limits(&joined, second).unwrap();
        assert!((highest - 2.0).abs() < 0.002, "half of the transition sits on the head of the clip: {highest}");
        assert_eq!(speed_limits(state.project(), ClipKey { track: 5, clip: 0 }), None);
    }

    #[test]
    fn a_trim_past_the_source_start_is_refused() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(30));
        state.add_clip_from_file(0, Path::new("b.mp4"));
        state.finish_drag(EditCommand::TrimStart { key: key(1), new_start: seconds(29) });
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn a_trim_end_keeps_the_clip_selected() {
        let mut state = state_with_clip();
        state.finish_drag(EditCommand::TrimEnd { key: key(0), new_end: seconds(4) });
        assert_eq!(clips(state.project(), 0), vec![(Time::ZERO, seconds(4))]);
        assert_eq!(state.selection(), Some(key(0)));
    }

    #[test]
    fn the_playhead_never_goes_negative() {
        let mut state = EditorState::default();
        state.set_playhead(Time::from_ticks(-TICKS_PER_SECOND));
        assert_eq!(state.playhead(), Time::ZERO);
    }

    #[test]
    fn every_project_change_advances_the_revision() {
        let mut state = EditorState::default();
        assert_eq!(state.revision(), 0);
        state.add_track(TrackKind::Video);
        assert_eq!(state.revision(), 1);
        state.add_clip_from_file(0, Path::new("C:/media/a.mp4"));
        assert_eq!(state.revision(), 2);
        state.undo();
        assert_eq!(state.revision(), 3);
        state.redo();
        assert_eq!(state.revision(), 4);
    }

    #[test]
    fn nothing_changing_leaves_the_revision_alone() {
        let mut state = state_with_clip();
        let revision = state.revision();
        state.set_playhead(seconds(1));
        state.select(None);
        state.finish_drag(EditCommand::Move { key: key(0), track: 0, desired_start: Time::ZERO });
        assert_eq!(state.revision(), revision, "a drop on the same place changes nothing");
        state.finish_drag(EditCommand::Move { key: key(0), track: 1, desired_start: Time::ZERO });
        assert_eq!(state.revision(), revision, "a refused drop changes nothing");
        let mut empty = EditorState::default();
        empty.undo();
        assert_eq!(empty.revision(), 0, "an empty undo changes nothing");
    }

    fn playable() -> EditorState {
        let mut state = state_with_clip();
        state.take_transport();
        state
    }

    #[test]
    fn space_starts_from_the_playhead_and_stops_where_it_is() {
        let mut state = playable();
        state.set_playhead(seconds(2));
        state.toggle_playback();
        assert!(state.is_playing());
        assert_eq!(state.take_transport(), vec![TransportCommand::Play { from: seconds(2) }]);
        state.follow_clock(seconds(3));
        state.toggle_playback();
        assert!(!state.is_playing());
        assert_eq!(state.take_transport(), vec![TransportCommand::Stop]);
        assert_eq!(state.playhead(), seconds(3), "the playhead stays where it stopped");
    }

    #[test]
    fn playing_from_the_end_starts_over() {
        let mut state = playable();
        state.set_playhead(seconds(10));
        state.toggle_playback();
        assert_eq!(state.take_transport(), vec![TransportCommand::Play { from: Time::ZERO }]);
        assert_eq!(state.playhead(), Time::ZERO);
    }

    #[test]
    fn an_empty_timeline_explains_why_it_does_not_play() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Audio);
        state.take_transport();
        state.toggle_playback();
        assert!(!state.is_playing());
        assert!(state.take_transport().is_empty());
        assert_eq!(state.status(), &Status::Info(Message::NothingToPlay));
    }

    #[test]
    fn an_audio_only_timeline_plays() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Audio);
        state.add_clip_from_file(0, Path::new("music.wav"));
        state.take_transport();
        state.toggle_playback();
        assert!(state.is_playing(), "music alone has a length and plays over a black picture");
        assert_eq!(state.take_transport(), vec![TransportCommand::Play { from: Time::ZERO }]);
    }

    #[test]
    fn a_reopened_playback_plays_on_from_the_playhead() {
        let mut state = playable();
        state.toggle_playback();
        state.take_transport();
        state.follow_clock(seconds(4));
        state.reopen_playback();
        assert!(state.is_playing());
        assert_eq!(state.take_transport(), vec![TransportCommand::Play { from: seconds(4) }]);
    }

    #[test]
    fn a_stopped_timeline_is_not_reopened() {
        let mut state = playable();
        state.reopen_playback();
        assert!(state.take_transport().is_empty());
        assert!(!state.is_playing());
    }

    #[test]
    fn a_stopped_ruler_press_only_moves_the_playhead() {
        let mut state = playable();
        state.scrub_to(seconds(4));
        assert_eq!(state.playhead(), seconds(4));
        assert!(state.take_transport().is_empty());
    }

    #[test]
    fn a_ruler_press_while_playing_seeks_once_per_new_place() {
        let mut state = playable();
        state.toggle_playback();
        state.take_transport();
        state.scrub_to(seconds(4));
        state.follow_clock(seconds(5));
        state.scrub_to(seconds(4));
        assert_eq!(state.take_transport(), vec![TransportCommand::Seek(seconds(4))], "a held press seeks once");
        state.scrub_to(seconds(6));
        assert_eq!(state.take_transport(), vec![TransportCommand::Seek(seconds(6))]);
        state.end_scrub();
        state.scrub_to(seconds(6));
        assert_eq!(state.take_transport(), vec![TransportCommand::Seek(seconds(6))], "a new press seeks again");
    }

    #[test]
    fn following_the_clock_only_applies_while_playing() {
        let mut state = playable();
        state.set_playhead(seconds(1));
        state.follow_clock(seconds(7));
        assert_eq!(state.playhead(), seconds(1));
    }

    #[test]
    fn an_end_with_a_message_reaches_the_status_and_stops() {
        let mut state = playable();
        state.toggle_playback();
        state.playback_ended(Some("broken".to_owned()));
        assert!(!state.is_playing());
        assert_eq!(state.playback_message(), Some("broken"));
        state.toggle_playback();
        assert_eq!(state.playback_message(), None, "a new start clears it");
    }

    fn two_touching_clips() -> EditorState {
        let mut state = state_with_clip();
        state.add_clip_from_file(0, Path::new("b.mp4"));
        state.select(Some(key(0)));
        state
    }

    #[test]
    fn effects_are_added_and_removed_through_commands_and_undo() {
        let mut state = two_touching_clips();
        state.add_effect_package("packages/gpufx/ffmpeg/grayscale");
        let (effects, _) = applied_to(state.project(), key(0));
        assert_eq!(effects, vec!["packages/gpufx/ffmpeg/grayscale".to_owned()]);
        assert_eq!(state.project().tracks[0].clips[0].effects[0].params, Map::new(), "default parameters");
        assert_eq!(state.selection(), Some(key(0)));
        state.undo();
        assert!(state.project().tracks[0].clips[0].effects.is_empty());
        state.redo();
        assert_eq!(state.project().tracks[0].clips[0].effects.len(), 1);
    }

    #[test]
    fn removing_an_effect_uses_its_index() {
        let mut state = two_touching_clips();
        state.add_effect_package("a");
        state.select(Some(key(0)));
        state.add_effect_package("b");
        state.select(Some(key(0)));
        state.remove_effect_at(0);
        assert_eq!(applied_to(state.project(), key(0)).0, vec!["b".to_owned()]);
        state.select(Some(key(0)));
        state.remove_effect_at(9);
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn effects_need_a_selection_and_a_video_clip() {
        let mut state = state_with_clip();
        state.select(None);
        state.add_effect_package("a");
        assert!(matches!(state.status(), Status::Info(_)));
        let mut audio = EditorState::default();
        audio.add_track(TrackKind::Audio);
        audio.add_clip_from_file(0, Path::new("a.wav"));
        audio.add_effect_package("a");
        assert!(matches!(audio.status(), Status::Refused(_)), "audio tracks have no picture");
    }

    #[test]
    fn a_transition_joins_the_selected_clip_with_a_touching_neighbour() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        let track = &state.project().tracks[0];
        assert_eq!(track.transitions.len(), 1);
        assert_eq!(track.transitions[0].after_clip, 0);
        assert_eq!(track.transitions[0].duration, DEFAULT_TRANSITION_DURATION);
        state.undo();
        assert!(state.project().tracks[0].transitions.is_empty());
    }

    #[test]
    fn transitions_markers_and_samples_run_on_the_layers_and_leave_a_dressed_layer_alone() {
        let mut state = two_touching_clips();
        let (id, _) = state.layer_of(key(1)).expect("a layer");
        state.change_layer_motion(id, |motion| (motion.anchor, motion.skew_x) = ([0.0, 1.0], 12.0));
        let effect: engine::Effect = serde_json::from_value(serde_json::json!({ "package": "blur" })).unwrap();
        state.set_layer_effects(id, vec![effect]);
        let dressed = |state: &EditorState| engine::layer_edit::find_layer(state.layers(), id).map(|layer| (layer.frame.clone(), layer.motion.clone(), layer.effects.clone()));
        let before = dressed(&state);
        state.select(Some(key(0)));
        state.add_transition_package("mix");
        let row = state.project().tracks[0].origin.0;
        let Some(engine::TrackRef::Picture { parent: None, index }) = row else { panic!("{row:?}") };
        assert_eq!(state.layers().tracks[index].transitions.len(), 1, "the transition joins the two layers");
        state.live_transition(0, 0, Map::new(), Time::from_ticks(TICKS_PER_SECOND / 4));
        state.commit_live();
        assert_eq!(state.project().tracks[0].transitions[0].duration, Time::from_ticks(TICKS_PER_SECOND / 4));
        state.remove_transition_after(0, 0);
        assert!(state.layers().tracks[index].transitions.is_empty());
        // Markers.
        state.set_playhead(Time::from_ticks(TICKS_PER_SECOND));
        state.add_marker_at_playhead();
        state.set_marker(0, "Here".to_owned(), None);
        state.live_marker(0, Time::from_ticks(2 * TICKS_PER_SECOND));
        state.commit_live();
        assert_eq!((state.layers().markers[0].at, state.layers().markers[0].label.as_str()), (Time::from_ticks(2 * TICKS_PER_SECOND), "Here"));
        state.remove_marker(0);
        assert!(state.layers().markers.is_empty());
        // Beats and motion tracks.
        let source = state.project().tracks[0].clips[0].source.clone();
        let beats = engine::ClipBeats { tempo: 120.0, beats: vec![engine::Beat { at: Time::ZERO, downbeat: true }] };
        assert!(state.run_extras(|project| engine::set_source_beats(project, &source, beats)));
        assert!(state.layers().beats.contains_key(&source));
        assert_eq!(dressed(&state), before, "the dressed layer is untouched");
        // A flat edit of clips is not one of these.
        assert!(!state.run_extras(|project| engine::delete_clip(project, key(0))));
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn a_transition_releases_a_hold_on_the_clip_after_it_too() {
        let mut state = two_touching_clips();
        state.select(Some(key(1)));
        state.live_animation(engine::ClipAnimation { enter: hold(-0.5), ..Default::default() });
        state.commit_live();
        state.select(Some(key(0)));
        state.add_transition_package("mix");
        assert_eq!(state.status(), &Status::Warning(Message::TransitionReleasedHold));
        let track = &state.project().tracks[0];
        assert_eq!(track.transitions.len(), 1);
        assert_eq!(track.clips[1].animation.enter, hold(0.5), "the hold of the clip in the other layer is released too");
    }

    fn hold(seconds: f64) -> Option<engine::AnimationRef> {
        Some(engine::AnimationRef { preset: "fade".to_owned(), duration: Time::from_ticks((seconds * TICKS_PER_SECOND as f64) as i64) })
    }

    #[test]
    fn a_hold_on_a_cut_with_a_transition_removes_it_in_one_step_and_warns() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        let before = state.project().clone();
        state.select(Some(key(0)));
        state.live_animation(engine::ClipAnimation { exit: hold(-0.5), ..Default::default() });
        state.commit_live();
        assert_eq!(state.status(), &Status::Warning(Message::HoldRemovedTransition));
        let track = &state.project().tracks[0];
        assert!(track.transitions.is_empty());
        assert_eq!(track.clips[1].start, before.tracks[0].clips[1].start.saturating_add(Time::from_ticks(TICKS_PER_SECOND / 2)), "the next clip moves by the hold");
        state.undo();
        assert_eq!(state.project(), &before, "one undo brings the transition back");
    }

    #[test]
    fn a_transition_on_a_held_cut_releases_the_holds_in_one_step_and_warns() {
        let mut state = two_touching_clips();
        let before = state.project().clone();
        state.live_animation(engine::ClipAnimation { exit: hold(-0.5), ..Default::default() });
        state.commit_live();
        let held = state.project().clone();
        assert_eq!(state.status(), &Status::Idle, "no transition was there to remove");
        state.add_transition_package("mix");
        assert_eq!(state.status(), &Status::Warning(Message::TransitionReleasedHold));
        let track = &state.project().tracks[0];
        assert_eq!(track.transitions.len(), 1);
        assert_eq!(track.clips[1].start, before.tracks[0].clips[1].start);
        assert_eq!(track.clips[0].animation.exit, hold(0.5));
        state.undo();
        assert_eq!(state.project(), &held);
    }

    #[test]
    fn the_video_duration_field_keeps_the_holds() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        state.live_animation(engine::ClipAnimation { enter: hold(-1.0), ..Default::default() });
        state.commit_live();
        state.apply_clip_field(ClipField::Duration(2.0));
        let clip = &state.project().tracks[0].clips[0];
        assert_eq!((clip.duration, clip.media_duration()), (seconds(3), seconds(2)));
    }

    #[test]
    fn select_and_seek_moves_the_playhead_to_the_clip_start() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        state.select_transition(Some(TransitionKey { track: 0, after_clip: 0 }));
        let start = state.project().tracks[0].clips[1].start;
        state.select_and_seek(key(1));
        assert_eq!(state.selection(), Some(key(1)));
        assert_eq!(state.selected_transition(), None);
        assert_eq!(state.playhead(), start);
        state.select_and_seek(key(5));
        assert_eq!(state.selection(), Some(key(1)), "a missing clip changes nothing");
    }

    #[test]
    fn selecting_a_transition_opens_the_transitions_tab_once() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        state.ui.left_tab = LeftTab::Media;
        state.select_transition(Some(TransitionKey { track: 0, after_clip: 0 }));
        assert_eq!(state.ui.left_tab, LeftTab::Transitions);
        state.ui.left_tab = LeftTab::Audio;
        assert_eq!(state.selected_transition().is_some(), true);
        assert_eq!(state.ui.left_tab, LeftTab::Audio, "reading the selection does not switch the tab");
        state.select_transition(None);
        assert_eq!(state.ui.left_tab, LeftTab::Audio, "clearing it does not either");
    }

    #[test]
    fn selecting_a_transition_drops_the_clip_selection_and_back() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        let transition = TransitionKey { track: 0, after_clip: 0 };
        state.select_transition(Some(transition));
        assert_eq!(state.selection(), None);
        assert_eq!(state.selected_transition(), Some(transition));
        state.select(Some(key(1)));
        assert_eq!(state.selected_transition(), None);
        assert_eq!(state.selection(), Some(key(1)));
    }

    #[test]
    fn delete_removes_the_selected_transition_and_undo_brings_it_back() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        state.select_transition(Some(TransitionKey { track: 0, after_clip: 0 }));
        state.delete_selected();
        assert!(state.project().tracks[0].transitions.is_empty());
        assert_eq!(state.project().tracks[0].clips.len(), 2, "the clips stay");
        assert_eq!(state.selected_transition(), None);
        state.undo();
        assert_eq!(state.project().tracks[0].transitions.len(), 1);
        assert_eq!(state.selected_transition(), None, "undo drops a stale selection");
    }

    #[test]
    fn a_transition_selection_goes_stale_with_its_transition() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        let transition = TransitionKey { track: 0, after_clip: 0 };
        state.select_transition(Some(transition));
        state.remove_transition_after(0, 0);
        assert_eq!(state.selected_transition(), None);
        state.undo();
        state.select_transition(Some(transition));
        state.select(Some(key(1)));
        state.delete_selected();
        state.select_transition(Some(transition));
        assert_eq!(state.selected_transition(), None, "a transition without its second clip is not selectable");
    }

    #[test]
    fn the_second_of_two_clips_also_finds_the_pair() {
        let mut state = two_touching_clips();
        state.select(Some(key(1)));
        state.add_transition_package("mix");
        assert_eq!(state.project().tracks[0].transitions[0].after_clip, 0);
        let (_, transitions) = applied_to(state.project(), key(1));
        assert_eq!(transitions, vec![(0, "mix".to_owned())]);
    }

    #[test]
    fn a_clip_with_no_neighbour_refuses_a_transition() {
        let mut state = state_with_clip();
        state.add_transition_package("mix");
        assert_eq!(state.status(), &Status::Refused(Message::NoNeighbour));
        assert!(state.project().tracks[0].transitions.is_empty());
    }

    #[test]
    fn a_second_transition_on_the_same_cut_is_refused() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        state.select(Some(key(0)));
        state.add_transition_package("wipe");
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(state.project().tracks[0].transitions.len(), 1);
    }

    #[test]
    fn removing_a_transition_is_undoable() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        state.remove_transition_after(0, 0);
        assert!(state.project().tracks[0].transitions.is_empty());
        state.undo();
        assert_eq!(state.project().tracks[0].transitions.len(), 1);
    }

    #[test]
    fn a_change_makes_the_project_dirty_and_a_save_clean() {
        let mut state = EditorState::default();
        assert!(!state.is_dirty());
        state.add_track(TrackKind::Video);
        assert!(state.is_dirty());
        state.mark_saved(PathBuf::from("a.json"));
        assert!(!state.is_dirty());
        assert_eq!(state.project_file(), Some(Path::new("a.json")));
        state.add_track(TrackKind::Audio);
        assert!(state.is_dirty());
    }

    #[test]
    fn opening_a_project_replaces_the_history_and_counts_as_saved() {
        let mut state = state_with_clip();
        state.toggle_playback();
        state.take_transport();
        let revision = state.revision();
        let opened = state.project().clone();
        state.replace_project(opened.clone(), Some(PathBuf::from("b.json")));

        assert_eq!(state.revision(), revision + 1, "preview and audio must refresh");
        assert!(!state.can_undo() && !state.can_redo(), "a fresh history");
        assert!(!state.is_dirty());
        assert!(!state.is_playing());
        assert_eq!(state.take_transport(), vec![TransportCommand::Stop]);
        assert_eq!(state.selection(), None);
        assert_eq!(state.playhead(), Time::ZERO);
        assert_eq!(state.project(), &opened);
    }

    #[test]
    fn opening_a_project_clears_the_audio_notes() {
        let mut state = state_with_clip();
        state.set_no_sound(Some("no device".to_owned()));
        state.set_silence_ms(40);
        state.replace_project(default_project(), None);
        assert_eq!(state.no_sound(), None);
        assert_eq!(state.silence_ms(), 0);
    }

    #[test]
    fn a_new_project_has_no_file() {
        let mut state = state_with_clip();
        state.mark_saved(PathBuf::from("a.json"));
        state.new_project();
        assert_eq!(state.project_file(), None);
        assert!(state.project().tracks.is_empty());
    }

    #[test]
    fn an_export_stops_playback_and_turns_editing_off() {
        let mut state = two_touching_clips();
        state.toggle_playback();
        state.take_transport();
        let before = state.project().clone();
        state.begin_export(90);

        assert!(!state.is_playing());
        assert_eq!(state.take_transport(), vec![TransportCommand::Stop]);
        state.add_track(TrackKind::Video);
        state.add_clip_from_file(0, Path::new("c.mp4"));
        state.select(Some(key(0)));
        state.add_effect_package("a");
        state.split_selected();
        state.delete_selected();
        state.undo();
        state.redo();
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Info(Message::ExportRunning));
        state.toggle_playback();
        assert!(!state.is_playing());
        state.scrub_to(seconds(4));
        assert_eq!(state.playhead(), Time::ZERO);

        state.end_export(Status::Idle);
        state.add_track(TrackKind::Video);
        assert_ne!(state.project(), &before);
    }

    #[test]
    fn export_progress_is_shown_until_the_export_ends() {
        let mut state = EditorState::default();
        state.begin_export(10);
        state.set_export_progress(ExportProgress { done: 3, total: 10 });
        assert_eq!(state.export_progress().unwrap().fraction(), 0.3);
        state.end_export(Status::Error(Message::ExportFailed("disk full".to_owned())));
        assert_eq!(state.export_progress(), None);
        assert_eq!(state.status(), &Status::Error(Message::ExportFailed("disk full".to_owned())));
    }

    fn with_effect() -> EditorState {
        let mut state = two_touching_clips();
        state.add_effect_package("blur");
        state.select(Some(key(0)));
        state
    }

    fn radius(value: f64) -> Map<String, Value> {
        serde_json::json!({ "radius": value }).as_object().unwrap().clone()
    }

    #[test]
    fn a_slider_drag_previews_without_history_and_commits_one_undo_step() {
        let mut state = with_effect();
        let before = state.project().clone();
        let base_revision = state.revision();
        for value in [1.0, 2.0, 3.0] {
            state.live_effect_params(0, radius(value));
            assert_eq!(state.project().tracks[0].clips[0].effects[0].params, radius(value));
        }
        assert!(state.is_live());
        assert_eq!(state.revision(), base_revision + 3, "each step refreshes the preview");
        assert_eq!(state.history.current(), &before, "the history has not moved");
        state.commit_live();
        assert!(!state.is_live());
        assert_eq!(state.project().tracks[0].clips[0].effects[0].params, radius(3.0));
        state.undo();
        assert_eq!(state.project(), &before, "one drag is one undo step");
        state.redo();
        assert_eq!(state.project().tracks[0].clips[0].effects[0].params, radius(3.0));
    }

    #[test]
    fn a_held_control_blocks_edits_like_a_timeline_drag() {
        let mut state = with_effect();
        state.live_effect_params(0, radius(5.0));
        let shown = state.project().clone();
        state.delete_selected();
        state.undo();
        state.split_selected();
        state.add_track(TrackKind::Video);
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst));
        assert_eq!(state.project(), &shown);
        assert!(state.is_live());
    }

    #[test]
    fn a_timeline_drag_blocks_a_live_edit() {
        let mut state = state_with_two_clips_and_a_drag_on_the_first();
        let before = state.project().clone();
        state.live_gain(-6.0);
        assert!(!state.is_live());
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Info(Message::FinishDragFirst));
    }

    #[test]
    fn cancelling_a_live_edit_restores_the_project_and_stays_clean() {
        let mut state = with_effect();
        state.mark_saved(PathBuf::from("a.json"));
        let before = state.project().clone();
        let revision = state.revision();
        state.live_effect_params(0, radius(5.0));
        assert!(state.is_dirty());
        state.cancel_live();
        assert_eq!(state.project(), &before);
        assert!(state.revision() > revision, "the preview must come back");
        assert!(!state.is_dirty());
    }

    #[test]
    fn a_commit_that_changed_nothing_leaves_a_clean_project_clean_and_adds_no_step() {
        let mut state = with_effect();
        state.undo();
        state.redo();
        state.mark_saved(PathBuf::from("a.json"));
        assert!(state.can_undo());
        state.select(Some(key(0)));
        let params = state.project().tracks[0].clips[0].effects[0].params.clone();
        state.live_effect_params(0, params);
        state.commit_live();
        assert!(!state.is_dirty());
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0].effects.len(), 0, "the earlier step is still next");
    }

    #[test]
    fn audio_hears_a_live_edit_only_at_the_release() {
        let mut state = state_with_clip();
        let audio = state.audio_revision();
        state.live_gain(-6.0);
        assert_eq!(state.audio_revision(), audio);
        state.commit_live();
        assert!(state.audio_revision() > audio);
        assert_eq!(state.project().tracks[0].clips[0].gain_db, -6.0);
    }

    #[test]
    fn plugin_params_of_an_audio_filter_merge_while_dragged_undo_and_reset_to_the_preset() {
        let dir = std::env::temp_dir().join(format!("gpufx-editor-filter-params-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("packages/audio-filter/shock");
        std::fs::create_dir_all(folder.join("wasm")).unwrap();
        std::fs::write(folder.join("manifest.json"), crate::audio_filter_install::tests::wasm_manifest("shock")).unwrap();
        std::fs::write(folder.join("LICENSE.txt"), "MIT").unwrap();
        std::fs::write(folder.join("wasm/gain.wasm"), crate::audio_filter_install::tests::gain_module()).unwrap();
        let mut state = state_with_clip();
        state.audio_filter_library = crate::audio_filter_library::scan_audio_filter_packs(std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        let effect = state.audio_filter_library.find("shock/inner-voice").expect("read").1.clone();
        assert_eq!(effect.controls().map(|control| control.id.as_str()).collect::<Vec<_>>(), vec!["gain"]);
        assert_eq!(effect.preset_value("gain"), Some(2.0));
        assert_eq!(effect.control_label("vi", effect.controls().next().unwrap()), "gain", "the label key, then the id, without language files");
        let params = |state: &EditorState| state.project().tracks[0].clips[0].audio_filter_params.clone();
        state.set_audio_filter(Some("shock/inner-voice".to_owned()));
        state.live_audio_filter_param("gain", 3.0);
        state.live_audio_filter_param("gain", 3.5);
        state.commit_live();
        assert_eq!(params(&state).get("gain"), Some(&3.5));
        // A value the plugin does not take is refused, the clip keeps its value.
        state.live_audio_filter_param("gain", 9.0);
        state.commit_live();
        assert_eq!(params(&state).get("gain"), Some(&3.5));
        state.reset_audio_filter_param("gain");
        assert!(params(&state).is_empty());
        state.undo();
        assert_eq!(params(&state).get("gain"), Some(&3.5), "the reset was one step");
        state.undo();
        assert!(params(&state).is_empty(), "the drag was one step");
        assert_eq!(state.project().tracks[0].clips[0].audio_filter.as_deref(), Some("shock/inner-voice"));
    }

    #[test]
    fn denoise_and_voice_edits_are_one_undo_step_each_and_sliders_merge() {
        let mut state = state_with_clip();
        let clip = |state: &EditorState| state.project().tracks[0].clips[0].clone();
        state.set_denoise_mode(engine::DenoiseMode::Voice);
        state.live_denoise_strength(0.8);
        state.live_denoise_strength(0.4);
        state.commit_live();
        assert_eq!(clip(&state).denoise, engine::ClipDenoise { mode: engine::DenoiseMode::Voice, strength: 0.4 });
        // A new method keeps the strength.
        state.set_denoise_mode(engine::DenoiseMode::General);
        assert_eq!(clip(&state).denoise.strength, 0.4);
        state.apply_voice_preset(engine::VoicePreset::Chipmunk);
        state.live_pitch(3.0);
        state.live_pitch(-4.5);
        state.commit_live();
        state.set_audio_filter(Some("avs-filter-fx-robot/robot".to_owned()));
        assert_eq!(clip(&state).voice, engine::ClipVoice { semitones: -4.5 });
        assert_eq!(clip(&state).audio_filter.as_deref(), Some("avs-filter-fx-robot/robot"));
        assert_eq!(engine::VoicePreset::of(&clip(&state).voice, clip(&state).audio_filter.as_deref()), None);
        state.undo();
        assert_eq!(clip(&state).voice.semitones, -4.5, "the effect was its own step");
        state.undo();
        assert_eq!(clip(&state).voice, engine::VoicePreset::Chipmunk.voice(), "the slider drag was one step");
        state.undo();
        state.undo();
        assert_eq!(clip(&state).denoise.mode, engine::DenoiseMode::Voice);
        state.undo();
        assert_eq!(clip(&state).denoise, engine::ClipDenoise { mode: engine::DenoiseMode::Voice, strength: 1.0 }, "the strength drag was one step");
        state.undo();
        assert_eq!(clip(&state).denoise, engine::ClipDenoise::default());
    }

    #[test]
    fn matte_edits_undo_like_the_other_clip_settings() {
        let mut state = state_with_clip();
        let clip = |state: &EditorState| state.project().tracks[0].clips[0].clone();
        state.set_matte_model(engine::MatteModel::Fast);
        let fast = clip(&state).matte;
        state.live_matte(engine::ClipMatte { feather: 2.0, ..fast });
        state.live_matte(engine::ClipMatte { feather: 4.0, ..fast });
        state.commit_live();
        state.set_matte(engine::ClipMatte { invert: true, ..clip(&state).matte });
        assert_eq!(clip(&state).matte, engine::ClipMatte { model: engine::MatteModel::Fast, feather: 4.0, invert: true, ..Default::default() });
        state.set_matte_model(engine::MatteModel::Quality);
        assert_eq!(clip(&state).matte.feather, 4.0, "a new model keeps the shaping");
        state.undo();
        state.undo();
        assert_eq!(clip(&state).matte.feather, 4.0);
        assert!(!clip(&state).matte.invert);
        state.undo();
        assert_eq!(clip(&state).matte, fast, "the slider drag was one step");
        state.undo();
        assert!(clip(&state).matte.is_off());
        state.redo();
        assert_eq!(clip(&state).matte.model, engine::MatteModel::Fast);
    }

    #[test]
    fn a_refused_live_step_keeps_the_last_good_one() {
        let mut state = state_with_clip();
        state.live_gain(-6.0);
        state.live_gain(99.0);
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(state.project().tracks[0].clips[0].gain_db, -6.0);
        state.commit_live();
        assert_eq!(state.project().tracks[0].clips[0].gain_db, -6.0);
    }

    #[test]
    fn escape_ends_a_live_edit_without_a_change() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.live_gain(-6.0);
        state.cancel_drag();
        assert_eq!(state.project(), &before);
        assert!(!state.is_live());
    }

    #[test]
    fn a_new_project_drops_a_live_edit() {
        let mut state = state_with_clip();
        state.live_gain(-6.0);
        state.new_project();
        assert!(!state.is_live());
        assert!(state.project().tracks.is_empty());
    }

    #[test]
    fn a_transition_duration_edit_is_one_step_and_stays_within_its_limits() {
        let mut state = two_touching_clips();
        state.add_transition_package("mix");
        let (shortest, longest) = transition_duration_limits(state.project(), 0, 0).unwrap();
        assert_eq!(shortest, state.project().output.frame_rate.frame_duration());
        assert_eq!(longest, Time::from_ticks(DEFAULT_CLIP_DURATION.ticks() * 2));
        state.live_transition(0, 0, Map::new(), seconds(4));
        state.commit_live();
        assert_eq!(state.project().tracks[0].transitions[0].duration, seconds(4));
        state.undo();
        assert_eq!(state.project().tracks[0].transitions[0].duration, DEFAULT_TRANSITION_DURATION);
        assert_eq!(transition_duration_limits(state.project(), 0, 5), None);
    }

    #[test]
    fn a_neighbouring_transition_takes_its_share_of_a_clip() {
        let mut state = two_touching_clips();
        state.add_clip_from_file(0, Path::new("c.mp4"));
        state.select(Some(key(0)));
        state.add_transition_package("mix");
        state.select(Some(key(1)));
        state.add_transition_package("mix");
        let (_, longest) = transition_duration_limits(state.project(), 0, 1).unwrap();
        let taken = DEFAULT_TRANSITION_DURATION.saturating_sub(DEFAULT_TRANSITION_DURATION.half_floor());
        assert_eq!(longest.ticks(), 2 * (DEFAULT_CLIP_DURATION.ticks() - taken.ticks()));
    }

    #[test]
    fn the_start_and_duration_fields_edit_and_keep_the_selection() {
        let mut state = state_with_clip();
        state.apply_clip_field(ClipField::Start(4.0));
        assert_eq!(clips(state.project(), 0), vec![(seconds(4), DEFAULT_CLIP_DURATION)]);
        assert_eq!(state.selection(), Some(key(0)));
        state.apply_clip_field(ClipField::Duration(2.0));
        assert_eq!(clips(state.project(), 0), vec![(seconds(4), seconds(2))]);
    }

    #[test]
    fn the_output_size_is_even_within_limits_and_undoes() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.set_output_size(1281, 719);
        assert_eq!((state.project().output.width, state.project().output.height), (1280, 718));
        state.set_output_size(1, 99_999);
        assert_eq!((state.project().output.width, state.project().output.height), (2, 7680));
        state.undo();
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_custom_frame_rate_outside_the_presets_is_kept_and_undoes() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        let custom = FrameRate::from_fps(7.0).expect("in range");
        state.set_frame_rate(custom);
        assert_eq!(state.project().output.frame_rate, FrameRate::whole(7));
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn the_frame_rate_changes_and_undoes() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        state.set_frame_rate(OUTPUT_FRAME_RATES[0]);
        assert_eq!(state.project().output.frame_rate, FrameRate::NTSC_FILM);
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_drop_with_no_track_makes_one_of_its_kind_in_one_undo_step() {
        let mut state = EditorState::default();
        let at = seconds(2);
        let added = state.drop_media(&media("a.mp4", crate::media::MediaKind::Video, Some(3)), None, at).unwrap();
        assert_eq!(added, ClipKey { track: 0, clip: 0 });
        assert_eq!(state.project().tracks[0].kind, TrackKind::Video);
        assert_eq!(clips(state.project(), 0), vec![(at, seconds(3))]);
        assert_eq!(state.selection(), Some(added));
        state.undo();
        assert!(state.project().tracks.is_empty(), "the track goes with the clip");
    }

    #[test]
    fn a_drop_on_a_track_lands_at_the_nearest_free_place() {
        let mut state = state_with_clip();
        let before = clips(state.project(), 0);
        let added = state.drop_media(&media("b.mp4", crate::media::MediaKind::Video, Some(1)), Some(0), seconds(1)).unwrap();
        assert_eq!(state.project().tracks.len(), 2, "no new track");
        assert_eq!(added.track, 0);
        assert_eq!(state.project().tracks[0].clips[added.clip].start, before[0].1, "after the clip it was dropped on");
    }

    #[test]
    fn a_drop_on_the_wrong_kind_or_a_locked_track_is_refused_and_makes_no_track() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        assert_eq!(state.drop_media(&media("m.wav", crate::media::MediaKind::Audio, Some(1)), Some(0), seconds(1)), None);
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(state.project(), &before, "a sound does not go on a video track");
        state.toggle_track_locked(0);
        let locked = state.project().clone();
        assert_eq!(state.drop_media(&media("b.mp4", crate::media::MediaKind::Video, Some(1)), Some(0), seconds(30)), None);
        assert_eq!(state.project(), &locked);
        assert_eq!(locked.tracks.len(), before.tracks.len());
    }

    #[test]
    fn a_video_dropped_on_an_audio_track_gives_a_sound_clip_there() {
        let mut state = state_with_clip();
        let added = state.drop_media(&media("b.mp4", crate::media::MediaKind::Video, Some(1)), Some(1), seconds(30)).unwrap();
        assert_eq!(state.project().tracks.len(), 2, "no new track");
        assert_eq!((added.track, state.project().tracks[1].kind), (1, TrackKind::Audio));
        assert_eq!(state.project().tracks[1].clips[added.clip].source, "b.mp4");
    }

    #[test]
    fn a_sticker_goes_on_a_sticker_track_and_an_image_may_join_it() {
        let mut state = EditorState::default();
        let sticker = crate::sticker_library::LibrarySticker { i18n: Default::default(), source: "asset:sticker/p/images/a.png".to_owned(), name: "A".to_owned(), tags: Vec::new(), category: "c".to_owned(), size: None, animation: None };
        state.add_media_at_playhead(&sticker.media_item());
        assert_eq!(state.project().tracks.iter().map(|track| track.kind).collect::<Vec<_>>(), vec![TrackKind::Sticker]);
        let dropped = state.drop_media(&sticker.media_item(), None, seconds(30)).unwrap();
        assert_eq!(state.project().tracks[dropped.track].kind, TrackKind::Sticker, "a sticker dropped below the rows makes a sticker track");
        let image = media("C:/media/logo.png", crate::media::MediaKind::Video, Some(5));
        let joined = state.drop_media(&image, Some(0), seconds(60)).unwrap();
        assert_eq!(joined.track, 0, "an image dragged on a sticker track joins it");
        state.set_playhead(seconds(100));
        state.add_media_at_playhead(&image);
        assert_eq!(state.project().tracks.last().unwrap().kind, TrackKind::Video, "an image added by itself goes on a video track");
        let video = media("C:/media/b.mp4", crate::media::MediaKind::Video, Some(5));
        assert_eq!(state.drop_media(&video, Some(0), seconds(200)), None, "a video file does not go on a sticker track");
        assert_eq!(state.drop_media(&sticker.media_item(), Some(state.project().tracks.len() - 1), seconds(200)), None, "a sticker does not go on a video track");
    }

    #[test]
    fn a_clip_moved_outside_the_rows_gets_a_new_track_in_one_undo_step() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        let hit = ClipHit { key: key(0), zone: crate::timeline::hit::ClipZone::Body };
        let drag = begin_drag(state.project(), hit, Time::ZERO).unwrap();
        state.finish_drag_on_new_track(drag, seconds(4), false);
        assert_eq!(state.project().tracks.len(), 3);
        assert_eq!(state.project().tracks[2].kind, TrackKind::Video);
        assert_eq!(clips(state.project(), 2), vec![(seconds(4), DEFAULT_CLIP_DURATION)]);
        assert_eq!(state.selection(), Some(ClipKey { track: 2, clip: 0 }));
        assert!(state.project().tracks[0].clips.is_empty());
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn a_clip_of_a_locked_track_stays_when_moved_outside_the_rows() {
        let mut state = state_with_clip();
        let hit = ClipHit { key: key(0), zone: crate::timeline::hit::ClipZone::Body };
        let drag = begin_drag(state.project(), hit, Time::ZERO).unwrap();
        state.toggle_track_locked(0);
        let before = state.project().clone();
        state.finish_drag_on_new_track(drag, seconds(4), false);
        assert_eq!(state.project(), &before);
    }

    /// Two clips on track 0: a at 0 for the default 10 s, and b after a gap, at 20 s.
    fn state_with_two_clips() -> EditorState {
        let mut state = state_with_clip();
        state.add_clip_from_file(0, Path::new("C:/media/b.mp4"));
        let clip = state.project().tracks[0].clips[1].clone();
        let moved = EditCommand::Move { key: key(1), track: 0, desired_start: seconds(20) };
        assert_eq!(clip.start, DEFAULT_CLIP_DURATION);
        state.finish_drag(moved);
        state
    }

    /// Half the snap tolerance at the default zoom: close enough to snap.
    fn nudge() -> Time {
        Time::from_ticks(snap_tolerance(state_view_pps()).ticks() / 2)
    }

    fn state_view_pps() -> f64 {
        EditorState::default().view.pixels_per_second()
    }

    #[test]
    fn snapped_drag_pulls_to_an_edge_unless_free_or_off() {
        let mut state = state_with_two_clips();
        let hit = ClipHit { key: key(1), zone: crate::timeline::hit::ClipZone::Body };
        let drag = begin_drag(state.project(), hit, seconds(20)).unwrap();
        let near = DEFAULT_CLIP_DURATION.saturating_add(nudge());
        let snapped = state.snapped_drag(&drag, near, Some(0), false);
        assert_eq!(snapped.command, EditCommand::Move { key: key(1), track: 0, desired_start: DEFAULT_CLIP_DURATION });
        assert_eq!(snapped.guide, Some(DEFAULT_CLIP_DURATION));
        let free = state.snapped_drag(&drag, near, Some(0), true);
        assert_eq!(free, Snapped { command: EditCommand::Move { key: key(1), track: 0, desired_start: near }, guide: None });
        state.ui.snap_off = true;
        assert_eq!(state.snapped_drag(&drag, near, Some(0), false), free);
    }

    #[test]
    fn a_clip_moved_outside_the_rows_snaps_unless_free() {
        let mut state = state_with_two_clips();
        let hit = ClipHit { key: key(1), zone: crate::timeline::hit::ClipZone::Body };
        let drag = begin_drag(state.project(), hit, seconds(20)).unwrap();
        let near = DEFAULT_CLIP_DURATION.saturating_add(nudge());
        let before = state.project().clone();
        state.finish_drag_on_new_track(drag, near, true);
        assert_eq!(clips(state.project(), 2)[0].0, near);
        state.undo();
        assert_eq!(state.project(), &before);
        state.finish_drag_on_new_track(drag, near, false);
        assert_eq!(clips(state.project(), 2)[0].0, DEFAULT_CLIP_DURATION);
    }

    #[test]
    fn snapped_drop_time_pulls_the_item_to_an_edge_unless_free_or_off() {
        let mut state = state_with_two_clips();
        let near = DEFAULT_CLIP_DURATION.saturating_add(nudge());
        assert_eq!(state.snapped_drop_time(near, Some(seconds(3)), Some(0), false), DEFAULT_CLIP_DURATION);
        // By its end: 3 s long, ending a little past where b starts.
        let end_near = seconds(20).saturating_add(nudge()).saturating_sub(seconds(3));
        assert_eq!(state.snapped_drop_time(end_near, Some(seconds(3)), Some(0), false), seconds(17));
        assert_eq!(state.snapped_drop_time(end_near, Some(seconds(3)), None, false), seconds(17));
        assert_eq!(state.snapped_drop_time(near, Some(seconds(3)), Some(0), true), near);
        state.ui.snap_off = true;
        assert_eq!(state.snapped_drop_time(near, None, Some(0), false), near);
    }

    #[test]
    fn the_source_in_field_cuts_the_head_and_goes_back_to_the_first_frame() {
        let mut state = state_with_clip();
        let whole = DEFAULT_CLIP_DURATION;
        state.apply_clip_field(ClipField::SourceIn(2.0));
        let clip = &state.project().tracks[0].clips[0];
        assert_eq!((clip.start, clip.source_in, clip.duration), (Time::ZERO, seconds(2), whole.saturating_sub(seconds(2))));
        assert_eq!(state.selection(), Some(key(0)));
        state.apply_clip_field(ClipField::SourceIn(0.0));
        let clip = &state.project().tracks[0].clips[0];
        assert_eq!((clip.source_in, clip.duration), (Time::ZERO, whole));
    }

    #[test]
    fn resetting_the_placement_clears_it_in_one_undo_step() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        let placed = Some(engine::ClipPlacement { x: 0.1, y: 0.2, width: 0.5 });
        assert!(state.run(|project| set_placement(project, key(0), placed)));
        state.reset_placement();
        assert_eq!(state.project().tracks[0].clips[0].placement, None);
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0].placement, placed, "one undo brings it back");
        state.undo();
        assert_eq!(state.project().tracks[0].clips[0].placement, None, "and the step before it was the clip without one");
    }

    #[test]
    fn resetting_the_placement_of_a_clip_on_a_locked_track_changes_nothing() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        let placed = Some(engine::ClipPlacement { x: 0.1, y: 0.2, width: 0.5 });
        assert!(state.run(|project| set_placement(project, key(0), placed)));
        state.toggle_track_locked(0);
        let before = state.project().clone();
        state.reset_placement();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn the_source_in_field_stops_at_the_next_clip_and_at_the_shortest_length() {
        let mut state = state_with_clip();
        state.apply_clip_field(ClipField::SourceIn(1_000.0));
        let frame = state.project().output.frame_rate.frame_duration();
        assert_eq!(state.project().tracks[0].clips[0].duration, frame, "a cut leaves one frame");
        state.apply_clip_field(ClipField::SourceIn(0.0));
        assert_eq!(state.project().tracks[0].clips[0].source_in, Time::ZERO);

        state.apply_clip_field(ClipField::SourceIn(2.0));
        let end = state.project().tracks[0].clips[0].end().unwrap();
        let second = new_clip("b.mp4", end.saturating_add(seconds(1)), seconds(1));
        assert!(state.run(|project| engine::add_clip(project, 0, second)));
        state.apply_clip_field(ClipField::SourceIn(0.0));
        let clip = &state.project().tracks[0].clips[0];
        assert_eq!(clip.source_in, seconds(1), "only the gap of one second can be given back");
        assert_eq!(clip.end(), Some(end.saturating_add(seconds(1))));
    }

    #[test]
    fn the_duration_field_counts_source_time_at_another_speed() {
        let mut state = state_with_clip();
        assert!(state.run(|project| set_speed(project, key(0), 2.0)));
        state.apply_clip_field(ClipField::Duration(4.0));
        assert_eq!(state.project().tracks[0].clips[0].duration, seconds(2));
    }

    #[test]
    fn what_remains_of_the_source_needs_a_probed_length_and_counts_the_cut() {
        let mut state = state_with_clip();
        assert_eq!(state.source_remaining(key(0)), None, "nothing stated the length of the file");
        let source = state.project().tracks[0].clips[0].source.clone();
        state.library.add(crate::media::MediaItem { source, name: "a".to_owned(), kind: crate::media::MediaKind::Video, duration: Some(seconds(20)), estimated: false });
        assert_eq!(state.source_remaining(key(0)), Some(seconds(20)));
        state.apply_clip_field(ClipField::SourceIn(2.0));
        assert_eq!(state.source_remaining(key(0)), Some(seconds(18)));
    }

    #[test]
    fn a_text_clip_has_no_source_left_even_if_the_library_knows_its_source_name() {
        let mut state = state_with_clip();
        let mut project = state.project().clone();
        let clip = &mut project.tracks[0].clips[0];
        clip.source = engine::TEXT_SOURCE.to_owned();
        clip.source_in = Time::ZERO;
        clip.text = Some(engine::TextContent::new("Hi", 0.1));
        assert!(state.run(|_| Ok(project)));
        state.library.add(crate::media::MediaItem { source: engine::TEXT_SOURCE.to_owned(), name: "t".to_owned(), kind: crate::media::MediaKind::Video, duration: Some(seconds(20)), estimated: false });
        assert_eq!(state.source_remaining(key(0)), None);
    }

    #[test]
    fn the_source_in_field_reaches_the_first_frame_at_a_speed_off_the_grid() {
        let mut state = state_with_clip();
        state.apply_clip_field(ClipField::SourceIn(2.0));
        assert!(state.run(|project| set_speed(project, key(0), 1.237)));
        state.apply_clip_field(ClipField::SourceIn(0.0));
        assert_eq!(state.project().tracks[0].clips[0].source_in, Time::ZERO);
    }

    #[test]
    fn trimming_to_the_playhead_cuts_each_side() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(2));
        state.trim_start_to_playhead();
        assert_eq!(clips(state.project(), 0), vec![(seconds(2), seconds(8))]);
        assert_eq!(state.selection(), Some(key(0)));
        state.set_playhead(seconds(7));
        state.trim_end_to_playhead();
        assert_eq!(clips(state.project(), 0), vec![(seconds(2), seconds(5))]);
    }

    #[test]
    fn trimming_with_the_playhead_outside_the_clip_explains_itself() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(50));
        let before = state.project().clone();
        state.trim_start_to_playhead();
        state.trim_end_to_playhead();
        assert_eq!(state.project(), &before);
        assert_eq!(state.status(), &Status::Info(Message::NothingAtPlayhead));
    }

    fn media(source: &str, kind: crate::media::MediaKind, length: Option<i64>) -> MediaItem {
        MediaItem { source: source.to_owned(), name: source.to_owned(), kind, duration: length.map(seconds), estimated: false }
    }

    #[test]
    fn media_is_added_at_the_playhead_making_a_track_in_one_undo_step() {
        let mut state = EditorState::default();
        state.set_playhead(seconds(2));
        let before = state.project().clone();
        state.add_media_at_playhead(&media("a.mp4", crate::media::MediaKind::Video, Some(3)));
        assert_eq!(state.project().tracks.len(), 1);
        assert_eq!(clips(state.project(), 0), vec![(seconds(2), seconds(3))]);
        assert_eq!(state.selection(), Some(key(0)));
        state.undo();
        assert_eq!(state.project(), &before, "the track and the clip are one step");
    }

    #[test]
    fn media_of_the_selected_track_kind_goes_at_the_end_of_that_track() {
        let mut state = state_with_clip();
        state.select(Some(key(0)));
        let end = state.project().tracks[0].clips[0].end().unwrap();
        state.set_playhead(Time::ZERO);
        state.add_media_to_selected_track(&media("b.mp4", crate::media::MediaKind::Video, Some(3)));
        assert_eq!(state.project().tracks.len(), 2, "no new track");
        assert_eq!(clips(state.project(), 0)[1], (end, seconds(3)));
        assert_eq!(state.selection(), Some(ClipKey { track: 0, clip: 1 }), "the new clip is selected, so the next one follows it");
        state.add_media_to_selected_track(&media("m.wav", crate::media::MediaKind::Audio, Some(1)));
        assert_eq!(state.project().tracks[1].clips[0].start, Time::ZERO, "another kind goes to the playhead");
    }

    #[test]
    fn a_sticker_dropped_on_the_player_gets_a_new_track_from_the_playhead_centred_where_it_fell() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(1));
        let sticker = crate::sticker_library::LibrarySticker { i18n: Default::default(), source: "asset:sticker/p/images/a.png".to_owned(), name: "A".to_owned(), tags: Vec::new(), category: "c".to_owned(), size: None, animation: None };
        let before = state.project().clone();
        let key = state.drop_picture_on_player(&sticker.media_item(), (0.25, 0.75)).unwrap();
        assert_eq!(state.project().tracks.len(), 3, "a new track");
        let clip = &state.project().tracks[key.track].clips[key.clip];
        assert_eq!((state.project().tracks[key.track].kind, clip.start), (TrackKind::Sticker, seconds(1)));
        let placement = clip.placement.unwrap();
        assert!((placement.x + placement.width / 2.0 - 0.25).abs() < 1e-9, "centred across on the point");
        assert!(placement.y < 0.75 && placement.y > 0.5, "and down");
        state.undo();
        assert_eq!(state.project(), &before, "one undo step");
    }

    #[test]
    fn an_image_dropped_on_the_player_gets_its_own_new_track_even_next_to_a_sticker() {
        let mut state = state_with_clip();
        let sticker = crate::sticker_library::LibrarySticker { i18n: Default::default(), source: "asset:sticker/p/images/a.png".to_owned(), name: "A".to_owned(), tags: Vec::new(), category: "c".to_owned(), size: None, animation: None };
        let first = state.drop_picture_on_player(&sticker.media_item(), (0.5, 0.5)).unwrap();
        state.set_playhead(seconds(60));
        let image = media("C:/media/logo.png", crate::media::MediaKind::Video, Some(5));
        let second = state.drop_picture_on_player(&image, (0.5, 0.5)).unwrap();
        assert_ne!(first.track, second.track, "a track of its own");
        assert_eq!(state.project().tracks[second.track].kind, TrackKind::Video, "an image dropped on the player makes a video track");
        assert_eq!(state.project().tracks[second.track].clips[0].placement.unwrap().width, DROPPED_IMAGE_WIDTH);
        assert_eq!(state.drop_picture_on_player(&media("C:/media/b.mp4", crate::media::MediaKind::Video, Some(5)), (0.5, 0.5)), None, "a video is not dropped on the player");
    }

    #[test]
    fn media_with_no_room_at_the_playhead_goes_on_a_new_track() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(1));
        state.add_media_at_playhead(&media("b.mp4", crate::media::MediaKind::Video, Some(3)));
        assert_eq!(state.project().tracks.len(), 3);
        assert_eq!(state.project().tracks[2].clips[0].source, "b.mp4");
        state.add_media_at_playhead(&media("m.wav", crate::media::MediaKind::Audio, None));
        assert_eq!(state.project().tracks[1].clips.len(), 1, "the free audio track takes it");
        assert_eq!(state.project().tracks[1].clips[0].duration, DEFAULT_CLIP_DURATION);
    }

    #[test]
    fn a_dropped_or_added_image_runs_five_seconds_and_can_be_dragged_longer() {
        let mut state = EditorState::default();
        let with_track = add_track(state.project(), TrackKind::Video).unwrap();
        state.replace_project(with_track, None);
        state.add_probed_file(0, Path::new("C:/a/logo.png"), &MediaProbe { has_video: true, has_audio: false, video_duration: None, audio_duration: None, video_problem: None, audio_problem: None });
        let clip = state.project().tracks[0].clips[0].clone();
        assert_eq!((clip.duration, clip.placement), (DEFAULT_IMAGE_DURATION, None));
        assert!(matches!(state.status(), Status::Info(Message::Added(_))), "no word about a missing length: {:?}", state.status());
        assert_eq!(state.source_remaining(ClipKey { track: 0, clip: 0 }), None, "no length to stop at");
        let listed = state.library.visible(crate::media::MediaKind::Video, "");
        assert_eq!((listed.len(), listed[0].duration), (1, Some(DEFAULT_IMAGE_DURATION)));
        let longer = engine::trim_end(state.project(), ClipKey { track: 0, clip: 0 }, seconds(90)).unwrap();
        state.replace_project(longer, None);
        assert_eq!(state.library.visible(crate::media::MediaKind::Video, "")[0].duration, Some(DEFAULT_IMAGE_DURATION), "a long clip does not make the library item long");
    }

    #[test]
    fn a_sticker_of_the_library_comes_small_and_centred() {
        let mut state = EditorState::default();
        let sticker = crate::sticker_library::LibrarySticker { i18n: Default::default(), source: "asset:sticker/p/images/a.png".to_owned(), name: "A".to_owned(), tags: Vec::new(), category: "c".to_owned(), size: None, animation: None };
        state.add_media_at_playhead(&sticker.media_item());
        let clip = state.project().tracks.iter().find(|track| track.kind == TrackKind::Sticker).unwrap().clips[0].clone();
        assert_eq!(clip.duration, DEFAULT_IMAGE_DURATION);
        let placement = clip.placement.expect("a sticker is not stretched over the whole frame");
        assert!((placement.width - STICKER_WIDTH).abs() < 1e-9 && placement.x > 0.0 && placement.y > 0.0, "{placement:?}");
    }

    /// The placement a sticker of `size` gets, and the height its rectangle has in the frame.
    fn placed_sticker(size: (u32, u32)) -> (ClipPlacement, f64) {
        let mut state = EditorState::default();
        let source = "asset:sticker/p/images/a.png";
        let sticker = crate::sticker_library::LibrarySticker { i18n: Default::default(), source: source.to_owned(), name: "A".to_owned(), tags: Vec::new(), category: "c".to_owned(), size: Some(size), animation: None };
        state.sticker_library = crate::sticker_library::StickerLibrary { packs: vec![crate::sticker_library::StickerPack { collection: Default::default(), i18n: Default::default(), id: "p".to_owned(), name: "P".to_owned(), stickers: vec![sticker.clone()] }], problems: Vec::new(), loaded: true };
        state.add_media_at_playhead(&sticker.media_item());
        let output = state.project().output.clone();
        let clip = state.project().tracks.iter().find(|track| track.kind == TrackKind::Sticker).unwrap().clips[0].clone();
        let placement = clip.placement.unwrap();
        let aspect = f64::from(size.0) / f64::from(size.1);
        (placement, PlacedRect::of(Some(placement), f64::from(output.width) / f64::from(output.height), aspect).height)
    }

    #[test]
    fn a_sticker_of_any_shape_is_centred_by_its_real_height() {
        for size in [(100, 200), (400, 100)] {
            let (placement, height) = placed_sticker(size);
            assert!((placement.y + height / 2.0 - 0.5).abs() < 1e-9, "{size:?}: y {} with height {height}", placement.y);
            assert!((placement.x + STICKER_WIDTH / 2.0 - 0.5).abs() < 1e-9, "{size:?}");
        }
    }

    #[test]
    fn opening_a_project_lists_its_media() {
        let mut state = EditorState::default();
        let mut project = default_project();
        project.tracks.push(engine::Track { origin: Default::default(), kind: TrackKind::Video, clips: vec![new_clip("C:/v/x.mp4", Time::ZERO, seconds(4))], transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
        state.replace_project(project, Some(PathBuf::from("p.json")));
        let listed = state.library.visible(crate::media::MediaKind::Video, "");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "x.mp4");
    }

    #[test]
    fn a_probed_import_is_listed_without_touching_the_project() {
        let mut state = EditorState::default();
        let before = state.project().clone();
        state.import_probed(Path::new("C:/a.mp4"), &video_probe(Some(5), Some(5)));
        assert_eq!(state.project(), &before);
        assert_eq!(state.library.visible(crate::media::MediaKind::Video, "").len(), 1);
        state.import_probed(Path::new("C:/none.bin"), &video_probe(None, None));
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn a_clip_is_labelled_by_its_file_name() {
        assert_eq!(clip_label("C:/media/a.mp4"), "a.mp4");
        assert_eq!(clip_label("b.wav"), "b.wav");
    }

    #[test]
    fn a_text_clip_is_named_by_its_first_line() {
        let text_clip = |content: &str| engine::Clip { source: engine::TEXT_SOURCE.to_owned(), text: Some(engine::TextContent::new(content, 0.1)), ..new_clip("x", Time::ZERO, seconds(1)) };
        assert_eq!(clip_name(&text_clip("Hello")), "Hello");
        assert_eq!(clip_name(&text_clip("  Title  
second line")), "Title…");
        assert_eq!(clip_name(&text_clip("Trailing
")), "Trailing");
        let long = "a".repeat(50);
        assert_eq!(clip_name(&text_clip(&long)), format!("{}…", "a".repeat(40)));
        let mut file = text_clip("x");
        file.text = None;
        file.source = "C:/media/a.mp4".into();
        assert_eq!(clip_name(&file), "a.mp4");
    }

    fn style_library() -> crate::text_style_library::TextStyleLibrary {
        use crate::text_style_install::{PackOutline, PackTextStyle};
        use crate::text_style_library::{LibraryTextStyle, StyleKind, TextStylePack};
        let bold = LibraryTextStyle {
            i18n: Default::default(),
            reference: "p/bold".to_owned(),
            name: "Bold".to_owned(),
            category: None,
            preview_text: "Bold!".to_owned(),
            kind: StyleKind::Text,
            style: PackTextStyle { weight: Some(800), color: Some([255, 0, 0, 255]), outline: Some(PackOutline { color: [0, 0, 0, 255], width: 0.1 }), ..PackTextStyle::default() },
            animation: Some(crate::text_clip::choose_preset(&engine::ClipAnimation::default(), engine::AnimationGroup::Enter, Some("pop"))),
            layout: None,
            karaoke: None,
            cover: None,
        };
        let subtitle = LibraryTextStyle { i18n: Default::default(), reference: "s/low".to_owned(), name: "Low".to_owned(), kind: StyleKind::Subtitle, animation: None, layout: Some(SubtitleLayout { anchor_y: 0.85, max_width: 0.9, max_lines: 2 }), ..bold.clone() };
        crate::text_style_library::TextStyleLibrary {
            packs: vec![TextStylePack { collection: Default::default(), i18n: Default::default(), id: "p".to_owned(), name: "P".to_owned(), kind: StyleKind::Text, styles: vec![bold] }, TextStylePack { collection: Default::default(), i18n: Default::default(), id: "s".to_owned(), name: "S".to_owned(), kind: StyleKind::Subtitle, styles: vec![subtitle] }],
            problems: Vec::new(),
            loaded: true,
        }
    }

    #[test]
    fn applying_a_style_copies_it_into_the_text_as_one_undo_step() {
        let (mut state, key) = added_text_state();
        state.text_style_library = style_library();
        let before = state.project().clone();
        let content = state.project().tracks[key.track].clips[key.clip].text.as_ref().unwrap().content.clone();

        state.apply_text_style(key, "p/bold");

        let clip = &state.project().tracks[key.track].clips[key.clip];
        let text = clip.text.as_ref().unwrap();
        assert_eq!((text.content.as_str(), text.weight, text.fill.main_color()), (content.as_str(), 800, [255, 0, 0, 255]));
        assert!(text.outlines.first().is_some());
        assert_eq!(clip.animation.enter.as_ref().map(|value| value.preset.as_str()), Some("pop"));
        state.undo();
        assert_eq!(*state.project(), before, "one undo step takes it all back");

        state.apply_text_style(key, "p/missing");
        assert_eq!(*state.project(), before, "a style not installed does nothing");
    }

    #[test]
    fn a_subtitle_style_moves_the_text_to_its_anchor() {
        let (mut state, key) = added_text_state();
        state.text_style_library = style_library();
        state.apply_text_style(key, "s/low");
        let clip = state.project().tracks[key.track].clips[key.clip].clone();
        let (x, y) = centre_of(&state, &clip);
        assert!((x - 0.5).abs() < 1e-6 && (y - 0.85).abs() < 1e-6, "{x} {y}");
        assert!(clip.animation.is_empty(), "a style without animations keeps the clip's");
    }

    const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nOne\n\n2\n00:00:03,000 --> 00:00:04,500\n<i>Two</i>\nlines\n\n3\nbroken\n";

    #[test]
    fn importing_subtitles_adds_one_text_clip_per_cue_as_one_undo_step() {
        let mut state = EditorState::default();
        let before = state.project().clone();
        let (track, notes) = state.import_subtitles(SRT, None).expect("imported");
        assert_eq!(notes.iter().filter(|note| note.skipped()).count(), 1, "{notes:?}");
        let added = &state.project().tracks[track];
        assert_eq!(added.subtitle, Some(engine::SubtitleTrack { style: None }));
        let cues: Vec<(i64, i64, &str)> = added.clips.iter().map(|clip| (clip.start.ticks(), clip.duration.ticks(), clip.text.as_ref().unwrap().content.as_str())).collect();
        assert_eq!(cues, vec![(90_000, 90_000, "One"), (270_000, 135_000, "Two\nlines")]);
        // The cues have no place of their own: the frame of the subtitle layer places them. The
        // largest cue pushes it out (backlog item 5), its anchor (the middle) at the anchor of the
        // layout (decision 24, user chốt 2026-12-19).
        let layer = subtitle_layer(&state);
        assert!((layer.motion.x - 0.5).abs() < 1e-9 && (layer.motion.y - DEFAULT_SUBTITLE_LAYOUT.anchor_y).abs() < 1e-9, "{:?}", layer.motion);
        assert!(layer.frame.auto_size && layer.frame.aspect.is_none(), "{:?}", layer.frame);
        assert_eq!(layer.motion.anchor, [0.5, 0.5]);
        assert_eq!(state.status, Status::Info(Message::SubtitlesImported { cues: 2, skipped: 1 }));
        assert_eq!(state.subtitle_srt(track).unwrap(), "1\r\n00:00:01,000 --> 00:00:02,000\r\nOne\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,500\r\nTwo\r\nlines\r\n\r\n");
        state.undo();
        assert_eq!(*state.project(), before, "one undo step takes the whole track back");

        assert!(state.import_subtitles("garbage", None).is_none());
        assert_eq!(state.status, Status::Refused(Message::SubtitlesNone));
        assert_eq!(*state.project(), before);
    }

    #[test]
    fn subtitles_and_their_cues_are_added_on_the_layers_and_leave_a_dressed_layer_alone() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let dressed = |state: &EditorState| (engine::layer_edit::find_layer(state.layers(), id).cloned(), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone(), g.tracks.len())));
        let before = dressed(&state);
        let rows: Vec<_> = state.view_rows();
        let (track, _) = state.import_subtitles(SRT, None).expect("imported");
        assert_eq!(track, rows.len(), "the subtitle row comes on top");
        assert_eq!(state.view_rows()[..rows.len()], rows[..], "the other rows stay where they were");
        let subtitle = subtitle_layer(&state);
        assert_eq!((subtitle.start.ticks(), subtitle.clips.len()), (90_000, 2));
        // The subtitle layer itself is dressed: a cue before it moves its start, its keyframe stays
        // at its place on the project.
        state.change_layer_motion(subtitle.id, |motion| motion.skew_x = 5.0);
        assert!(state.run_layers(|layers| engine::layer_edit::set_layer_keyframe(layers, subtitle.id, engine::layer::LayerProperty::Opacity, Time::from_ticks(90_000), 0.5, None)));
        let cue = engine::text_clip(Time::from_ticks(9_000), Time::from_ticks(45_000), TextContent::new("Zero", 0.1));
        let command = state.add_clip_command(track, None, cue).expect("a cue fits");
        assert!(state.run_layers(command));
        let grown = subtitle_layer(&state);
        assert_eq!(grown.id, subtitle.id, "the cue joins the subtitle layer");
        assert_eq!(grown.start.ticks(), 9_000);
        assert_eq!(grown.clips.iter().map(|held| held.clip.start.ticks()).collect::<Vec<_>>(), vec![0, 81_000, 261_000]);
        assert_eq!(grown.motion.skew_x, 5.0);
        let key = &grown.motion.keyframes[&engine::layer::LayerProperty::Opacity][0];
        assert_eq!(key.at.ticks() + grown.start.ticks(), subtitle.start.ticks() + 90_000, "the keyframe (a time of the layer) keeps its time on the project");
        assert_eq!(state.project().tracks[track].clips.len(), 3);
        // A cue over another is refused as the timeline refuses it.
        let over = engine::text_clip(Time::from_ticks(100_000), Time::from_ticks(45_000), TextContent::new("Over", 0.1));
        assert!(matches!(state.add_clip_command(track, None, over), Err(EditError::Overlap { .. })));
        assert_eq!(dressed(&state), before, "the dressed layer and its group are untouched");
    }

    #[test]
    fn a_short_subtitle_sits_in_the_pushed_frame_by_the_anchor_in_a_real_project() {
        // The measure the compositor gives the engine, so nothing else is measured differently.
        engine::layer_render::set_text_measure(d3d12_backend::measure_text_box);
        let mut state = EditorState::default();
        state.import_subtitles(SRT, None).unwrap();
        let id = subtitle_layer(&state).id;
        let sources = engine::layer_render::SourceAspects::default();
        let parent = [f64::from(state.layers().output.width), f64::from(state.layers().output.height)];
        let boxes: Vec<_> = subtitle_layer(&state).clips.iter().map(|held| engine::layer_render::text_box(held.clip.text.as_ref().unwrap(), parent[1])).collect();
        let (Some(short), Some(long)) = (boxes[0], boxes[1]) else {
            assert!(std::env::var_os("GPUFX_REQUIRE_FONTS").is_none(), "no font to measure the cues with");
            eprintln!("skipped: no font to measure the cues with");
            return;
        };
        assert!(short[1] < long[1], "One is one line, Two/lines two: {short:?} {long:?}");
        let before = crate::editor::layer_corners(state.layers(), id, Time::ZERO, &sources).unwrap();
        assert!(state.run_layers(|p| engine::layer_edit::set_layer_anchor(p, id, [0.5, 1.0], &sources)));
        let after = crate::editor::layer_corners(state.layers(), id, Time::ZERO, &sources).unwrap();
        for (a, b) in before.iter().zip(&after) {
            assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9, "the frame stays: {before:?} {after:?}");
        }
        let layer = subtitle_layer(&state);
        let frame = engine::layer_render::frame_size(&layer, parent, &sources);
        // The short cue keeps to the bottom of the frame, in the middle across.
        let corners = crate::editor::content_corners(&layer, 0, Time::ZERO, frame, parent, short[0] / short[1], &sources).unwrap();
        assert!((corners[2][1] - 1.0).abs() < 1e-6 && (corners[3][1] - 1.0).abs() < 1e-6, "{corners:?}");
        assert!(((corners[0][0] + corners[1][0]) / 2.0 - 0.5).abs() < 1e-6 && corners[0][1] > 0.01, "{corners:?}");
        // The lines are broken when the cues are made, never by the width of the frame: a group
        // around the layer, half as wide, keeps every line as it was.
        let texts: Vec<_> = layer.clips.iter().map(|held| held.clip.text.clone()).collect();
        state.select_layer(Some(id));
        state.group_selected();
        let group = engine::layer_edit::layer_place(state.layers(), id).and_then(|place| place.parent).expect("grouped");
        let mut group_frame = engine::layer_edit::find_layer(state.layers(), group).unwrap().frame.clone();
        group_frame.width = 0.5;
        assert!(state.run_layers(|p| engine::layer_edit::set_layer_frame(p, group, group_frame)));
        let regrouped: Vec<_> = subtitle_layer(&state).clips.iter().map(|held| held.clip.text.clone()).collect();
        assert_eq!(regrouped, texts);
    }

    #[test]
    fn a_styled_import_copies_the_style_and_remembers_it_on_the_track() {
        let mut state = EditorState::default();
        state.text_style_library = style_library();
        let (track, _) = state.import_subtitles(SRT, Some("s/low")).unwrap();
        let added = &state.project().tracks[track];
        assert_eq!(added.subtitle.as_ref().and_then(|subtitle| subtitle.style.as_deref()), Some("s/low"));
        assert!(added.clips.iter().all(|clip| clip.text.as_ref().is_some_and(|text| text.weight == 800 && !text.own_style)));
        let y = subtitle_layer(&state).motion.y;
        assert!((y - 0.85).abs() < 1e-9, "the anchor of the style's layout: {y}");
    }

    #[test]
    fn a_track_style_skips_cues_with_their_own_style() {
        let mut state = EditorState::default();
        state.text_style_library = style_library();
        let (track, _) = state.import_subtitles(SRT, None).unwrap();
        let first = ClipKey { track, clip: 0 };
        state.apply_text_style(first, "p/bold");
        assert!(state.project().tracks[track].clips[0].text.as_ref().unwrap().own_style, "a style given to one cue is its own");
        let own = state.project().tracks[track].clips[0].clone();

        state.set_subtitle_style(track, "s/low");

        let restyled = &state.project().tracks[track];
        assert_eq!(restyled.subtitle.as_ref().and_then(|subtitle| subtitle.style.as_deref()), Some("s/low"));
        assert_eq!(restyled.clips[0], own, "the cue with its own style stays");
        let second = restyled.clips[1].text.as_ref().unwrap();
        assert_eq!((second.content.as_str(), second.weight), ("Two\nlines", 800));
        state.undo();
        assert_eq!(state.project().tracks[track].subtitle, Some(engine::SubtitleTrack { style: None }), "one undo step");

        let all = state.subtitle_restyle(track, state.text_style_library.find("s/low").unwrap(), true).unwrap();
        assert_eq!(all.len(), 2, "all: the cue with its own style takes the track's too");
        assert!(all.iter().all(|change| !change.text.own_style));
    }

    #[test]
    fn a_layered_subtitle_style_gives_the_cues_of_its_track_their_layers_bloom_and_pictures() {
        let mut state = EditorState::default();
        let mut library = style_library();
        let texture = engine::TextImageRef::Pack { pack: "s".into(), file: "glow.png".into(), pack_type: engine::TexturePackType::SubtitleStyle };
        let fill = engine::TextPaint::Texture(engine::TextTexture { image: texture, fit: engine::TextureFit::Tile, scale: 1.0, angle: 0.0, opacity: 1.0, mix: 1.0, cells: 1, flip_x: false, flip_y: false, base: None });
        let bloom = engine::TextBloom { color: [255, 255, 0, 255], strength: 0.7, range: 0.3, dir_x: 0.0, dir_y: 0.2 };
        let mut layered = library.packs[1].styles[0].clone();
        layered.reference = "s/glow".to_owned();
        layered.style = crate::text_style_install::PackTextStyle { fill: Some(fill.clone()), shadows: Some(vec![engine::TextShadow::solid([0, 0, 0, 255], [0.02, 0.02], 0.0)]), bloom: Some(bloom), ..Default::default() };
        library.packs[1].styles.push(layered);
        state.text_style_library = library;
        let (track, _) = state.import_subtitles(SRT, None).unwrap();
        state.apply_text_style(ClipKey { track, clip: 0 }, "p/bold");
        let own = state.project().tracks[track].clips[0].clone();

        state.set_subtitle_style(track, "s/glow");

        let clips = &state.project().tracks[track].clips;
        assert_eq!(clips[0], own, "the cue with its own style stays");
        let cue = clips[1].text.as_ref().unwrap();
        assert_eq!((&cue.fill, cue.shadows.len(), cue.bloom, cue.content.as_str()), (&fill, 1, Some(bloom), "Two
lines"));
        assert!(!cue.own_style);
    }

    #[test]
    fn the_style_of_the_track_given_to_a_cue_is_not_a_style_of_its_own() {
        let mut state = EditorState::default();
        state.text_style_library = style_library();
        let (track, _) = state.import_subtitles(SRT, Some("s/low")).unwrap();
        let cue = ClipKey { track, clip: 0 };
        state.apply_text_style(cue, "s/low");
        assert!(!state.project().tracks[track].clips[0].text.as_ref().unwrap().own_style, "the track's own style");
        state.apply_text_style(cue, "p/bold");
        assert!(state.project().tracks[track].clips[0].text.as_ref().unwrap().own_style, "another style is the cue's own");
        state.apply_text_style(cue, "S/LOW");
        assert!(!state.project().tracks[track].clips[0].text.as_ref().unwrap().own_style, "back to the track's, whatever the case");
    }

    #[test]
    fn a_subtitle_style_leaves_a_place_with_keyframes_alone() {
        let (mut state, key) = added_text_state();
        state.text_style_library = style_library();
        state.toggle_keyframe(key, KeyframeTarget::Property(ClipProperty::X), 0.2);
        let before = state.project().tracks[key.track].clips[key.clip].placement;
        assert!(before.is_some(), "keying a number gives the place a value");
        state.apply_text_style(key, "s/low");
        let clip = &state.project().tracks[key.track].clips[key.clip];
        assert_eq!(clip.placement, before, "the layout does not overwrite a keyframed place");
        assert_eq!(clip.text.as_ref().map(|text| text.weight), Some(800), "the text itself is still styled");
    }

    #[test]
    fn a_styled_text_is_added_with_its_preview_and_animation() {
        let mut state = EditorState::default();
        state.text_style_library = style_library();
        state.add_styled_text_at_playhead("p/bold");
        let key = state.selection().expect("the new text is selected");
        let clip = &state.project().tracks[key.track].clips[key.clip];
        assert_eq!(clip.text.as_ref().map(|text| (text.content.as_str(), text.weight)), Some(("Bold!", 800)));
        assert!(clip.animation.enter.is_some());
        assert!(clip.placement.is_some());
        let tracks = state.project().tracks.len();
        state.add_styled_text_at_playhead("nope/none");
        assert_eq!(state.project().tracks.len(), tracks, "nothing for a style not installed");
    }

    fn added_text_state() -> (EditorState, ClipKey) {
        let mut state = EditorState::default();
        state.add_text_at_playhead();
        let key = state.selection().expect("the new text is selected");
        (state, key)
    }

    /// The last subtitle layer of the project of `state`.
    fn subtitle_layer(state: &EditorState) -> engine::layer::Layer {
        fn find(tracks: &[engine::layer::Track], found: &mut Option<engine::layer::Layer>) {
            for layer in tracks.iter().flat_map(|track| &track.layers) {
                if layer.kind == engine::layer::LayerKind::Subtitle {
                    *found = Some(layer.clone());
                }
                find(&layer.tracks, found);
            }
        }
        let mut found = None;
        find(&state.layers().tracks, &mut found);
        found.expect("a subtitle layer")
    }

    fn centre_of(state: &EditorState, clip: &Clip) -> (f64, f64) {
        let output = &state.project().output;
        let rect = PlacedRect::of(clip.placement, f64::from(output.width) / f64::from(output.height), state.clip_aspect(clip));
        (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
    }

    #[test]
    fn a_new_censor_region_is_a_selected_box_in_the_middle_that_the_inspector_changes() {
        let mut state = EditorState::default();
        state.add_censor_at_playhead();
        let key = state.selection().expect("the new region is selected");
        assert_eq!(state.project().tracks[key.track].kind, TrackKind::Sticker);
        let clip = state.project().tracks[key.track].clips[key.clip].clone();
        let (x, y) = centre_of(&state, &clip);
        assert!((x - 0.5).abs() < 1e-9 && (y - 0.5).abs() < 1e-9, "in the middle: {x} {y}");
        assert_eq!(clip_name(&clip), "censor");
        let censor = engine::CensorContent { mode: engine::CensorMode::Pixelate { block: 40.0 }, ..clip.censor.expect("a censor region") };
        state.set_censor(censor.clone());
        assert_eq!(state.project().tracks[key.track].clips[key.clip].censor, Some(censor));
        assert!(state.can_undo(), "undo steps");
    }

    #[test]
    fn a_new_text_is_placed_at_its_natural_size_in_the_middle() {
        let (state, key) = added_text_state();
        let track = &state.project().tracks[key.track];
        assert_eq!(track.kind, TrackKind::Text);
        let clip = track.clips[key.clip].clone();
        let text = clip.text.clone().expect("a text clip");
        assert_eq!(text.content, state.language().t(Message::DefaultTextContent));
        assert_eq!(text.size, crate::text_clip::DEFAULT_TEXT_SIZE);
        assert_eq!(clip.duration, DEFAULT_IMAGE_DURATION);
        let pixels = state.text_pixels(&text);
        let placement = clip.placement.expect("a text is placed, so its size counts");
        assert!((placement.width - f64::from(pixels.0) / f64::from(state.project().output.width)).abs() < 1e-9, "{placement:?} for {pixels:?}");
        let (x, y) = centre_of(&state, &clip);
        assert!((x - 0.5).abs() < 1e-6 && (y - 0.5).abs() < 1e-6, "{x} {y}");
        assert_eq!(state.status, Status::Info(Message::TextAdded));
    }

    #[test]
    fn adding_a_layer_after_a_drag_of_another_is_its_own_undo_step() {
        let (mut state, key) = added_text_state();
        let before = state.project().tracks[key.track].clips[key.clip].text.clone().unwrap();
        let mut text = before.clone();
        text.outlines.push(engine::TextOutline { width: 0.01, paint: engine::TextPaint::solid([0, 0, 0, 255]) });
        state.live_text(text.clone());
        state.pointer_released();
        // Drag the width of the outline.
        for width in [0.02, 0.04, 0.06] {
            text.outlines[0].width = width;
            state.live_text(text.clone());
        }
        state.pointer_released();
        let dragged = text.clone();
        // The Add button: one more outline, committed by the release of the click.
        text.outlines.push(engine::TextOutline { width: 0.01, paint: engine::TextPaint::solid([255, 0, 0, 255]) });
        state.live_text(text.clone());
        state.pointer_released();
        let current = |state: &EditorState| state.project().tracks[key.track].clips[key.clip].text.clone().unwrap();
        assert_eq!(current(&state), text);
        state.undo();
        assert_eq!(current(&state), dragged, "one undo removes only the added layer");
        state.undo();
        assert_eq!(current(&state).outlines.len(), 1);
        assert_eq!(current(&state).outlines[0].width, 0.01, "the next one takes back the drag");
    }

    #[test]
    fn a_bigger_font_draws_a_bigger_text_in_one_undo_step() {
        let (mut state, key) = added_text_state();
        let before = state.project().tracks[key.track].clips[key.clip].clone();
        let mut text = before.text.clone().unwrap();
        for size in [0.1, 0.13, 0.16] {
            text.size = size;
            state.live_text(text.clone());
        }
        state.commit_live();
        let after = state.project().tracks[key.track].clips[key.clip].clone();
        assert_eq!(after.text.as_ref().map(|text| text.size), Some(0.16));
        let grown = after.placement.unwrap().width / before.placement.unwrap().width;
        assert!(grown > 1.5, "the text grew by {grown}");
        let (old, new) = (centre_of(&state, &before), centre_of(&state, &after));
        assert!((old.0 - new.0).abs() < 1e-6 && (old.1 - new.1).abs() < 1e-6, "{old:?} {new:?}");
        state.undo();
        assert_eq!(state.project().tracks[key.track].clips[key.clip], before, "the whole drag is one step");
    }

    #[test]
    fn an_animation_chosen_after_a_live_text_edit_keeps_the_text() {
        let (mut state, key) = added_text_state();
        let mut text = state.project().tracks[key.track].clips[key.clip].text.clone().unwrap();
        text.content = "typed".to_owned();
        state.live_text(text.clone());
        let fade = engine::ClipAnimation { enter: Some(engine::AnimationRef { preset: "fade".to_owned(), duration: Time::from_seconds(1).unwrap() }), ..Default::default() };
        state.live_animation(fade.clone());
        let shown = state.project().tracks[key.track].clips[key.clip].clone();
        assert_eq!(shown.text.as_ref().map(|text| text.content.as_str()), Some("typed"));
        assert_eq!(shown.animation, fade);
    }

    #[test]
    fn resetting_the_place_of_a_text_brings_back_its_natural_size() {
        let (mut state, key) = added_text_state();
        let natural = state.project().tracks[key.track].clips[key.clip].placement;
        assert!(state.run(|project| set_placement(project, key, Some(ClipPlacement { x: 0.0, y: 0.0, width: 0.9 }))));
        state.reset_placement();
        assert_eq!(state.project().tracks[key.track].clips[key.clip].placement, natural);
    }

    #[test]
    fn a_text_refusing_a_speed_is_not_called_an_image() {
        let (state, key) = added_text_state();
        assert_eq!(refusal_message(state.project(), &EditError::SpeedOfImage { key }), Message::EditSpeedOfText(TrackLabel::Text(1)));
        let image = state_with_clip();
        assert_eq!(refusal_message(image.project(), &EditError::SpeedOfImage { key: ClipKey { track: 0, clip: 0 } }), Message::EditSpeedOfImage(TrackLabel::Video(1)));
    }

    #[test]
    fn a_marker_drag_is_one_undo_step_and_a_ruler_press_snaps_to_markers() {
        let mut state = state_with_clip();
        state.set_playhead(seconds(3));
        state.add_marker_at_playhead();
        state.live_marker(0, seconds(5));
        state.live_marker(0, seconds(6));
        state.pointer_released();
        assert_eq!(state.project().markers[0].at, seconds(6));
        state.undo();
        assert_eq!(state.project().markers[0].at, seconds(3), "the drag was one step");
        let near = seconds(3).saturating_add(nudge());
        assert_eq!(state.snapped_scrub_time(near, false), seconds(3));
        assert_eq!(state.snapped_scrub_time(near, true), near, "Shift");
        state.ui.snap_off = true;
        assert_eq!(state.snapped_scrub_time(near, false), near);
    }

    #[test]
    fn a_dragged_marker_does_not_snap_to_its_own_place() {
        let mut state = state_with_clip();
        let start = seconds(30);
        state.set_playhead(start);
        state.add_marker_at_playhead();
        state.set_playhead(seconds(60));
        state.add_marker_at_playhead();
        let drag = MarkerDrag { marker: 0, press_x: 0.0, moved: true, revision: state.revision() };
        let step = nudge();
        let mut pointer = start;
        // Each step stays within the snap distance of where the marker just was, and far from
        // every other point: the marker follows the pointer exactly.
        for index in 1..=6 {
            pointer = pointer.saturating_add(step);
            let at = state.snapped_marker_time(drag, pointer, false);
            assert_eq!(at, pointer, "step {index}");
            state.live_marker(0, at);
        }
        // Near the other marker it snaps there.
        let near = seconds(60).saturating_sub(step);
        assert_eq!(state.snapped_marker_time(drag, near, false), seconds(60));
        state.live_marker(0, pointer);
        state.pointer_released();
        assert_eq!(state.project().markers[0].at, start.saturating_add(Time::from_ticks(step.ticks() * 6)));
    }

    #[test]
    fn a_start_trim_snaps_to_a_beat_of_the_clip_itself() {
        let mut state = state_with_two_clips();
        // Clip b (at 20 s, source from 0) gets a beat at source 1 s, so at 21 s.
        let beats = engine::ClipBeats { tempo: 60.0, beats: vec![engine::Beat { at: seconds(1), downbeat: true }] };
        let b = key(1);
        state.history.apply(|project| engine::set_beats(project, b, beats)).unwrap();
        let hit = ClipHit { key: b, zone: crate::timeline::hit::ClipZone::StartEdge };
        let trim = begin_drag(state.project(), hit, seconds(20)).unwrap();
        let snapped = state.snapped_drag(&trim, seconds(21).saturating_add(nudge()), Some(0), false);
        assert_eq!(snapped.guide, Some(seconds(21)), "its own beat stays put under a trim");
        // A move of clip b does not snap to its own beat, which moves with it.
        let hit = ClipHit { key: b, zone: crate::timeline::hit::ClipZone::Body };
        let moving = begin_drag(state.project(), hit, seconds(20)).unwrap();
        assert_eq!(state.snapped_drag(&moving, seconds(21).saturating_add(nudge()), Some(0), false).guide, None);
    }

    #[test]
    fn beats_of_a_still_or_on_a_locked_track_are_not_detected() {
        let mut state = state_with_clip();
        state.toggle_track_locked(0);
        state.detect_beats(key(0));
        assert!(matches!(state.status(), Status::Refused(_)));
        assert_eq!(state.beat_progress(key(0)), None);
    }

    fn scene_request(state: &EditorState, markers_only: bool) -> SceneRequest {
        let clip = state.project().tracks[0].clips[0].clone();
        let range = crate::scenes::SceneRange { path: PathBuf::from("C:/media/a.mp4"), from: clip.source_in, to: clip.source_end() };
        SceneRequest { key: key(0), clip, range, markers_only }
    }

    #[test]
    fn scene_cuts_split_the_clip_as_one_undo_step() {
        let mut state = state_with_clip();
        let before = state.project().clone();
        let request = scene_request(&state, false);
        state.apply_scene_cuts(&request, &[seconds(1), seconds(3)]);
        assert_eq!(state.status(), &Status::Info(Message::ScenesSplit { count: 2 }));
        let starts: Vec<(Time, Time)> = state.project().tracks[0].clips.iter().map(|clip| (clip.start, clip.source_in)).collect();
        assert_eq!(starts, vec![(Time::ZERO, Time::ZERO), (seconds(1), seconds(1)), (seconds(3), seconds(3))]);
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn scene_cuts_can_only_add_markers_and_skip_a_changed_clip() {
        let mut state = state_with_clip();
        let request = scene_request(&state, true);
        state.apply_scene_cuts(&request, &[seconds(2)]);
        assert_eq!(state.project().markers.iter().map(|marker| marker.at).collect::<Vec<_>>(), vec![seconds(2)]);
        assert_eq!(state.project().tracks[0].clips.len(), 1);
        state.history.apply(|project| engine::trim_end(project, key(0), seconds(3))).unwrap();
        let markers = state.project().markers.len();
        state.apply_scene_cuts(&scene_request_of(request), &[seconds(1)]);
        assert_eq!(state.status(), &Status::Info(Message::ScenesStale));
        assert_eq!(state.project().markers.len(), markers);
    }

    fn scene_request_of(request: SceneRequest) -> SceneRequest {
        SceneRequest { markers_only: false, ..request }
    }

    #[test]
    fn clips_are_laid_out_on_the_beats_of_the_other_tracks_as_one_undo_step() {
        let mut state = state_with_two_clips();
        let mut song: Clip = serde_json::from_str(r#"{"source":"C:/media/song.mp3","start":0,"source_in":0,"duration":1}"#).unwrap();
        song.duration = seconds(30);
        state.history.apply(|project| engine::add_clip(project, 1, song)).unwrap();
        state.arrange_on_beats(key(0), 1);
        assert_eq!(state.status(), &Status::Info(Message::ArrangeNoBeats), "no beats yet");
        let beats = engine::ClipBeats { tempo: 30.0, beats: (0..15).map(|i| engine::Beat { at: seconds(i * 2), downbeat: false }).collect() };
        state.history.apply(|project| engine::set_beats(project, ClipKey { track: 1, clip: 0 }, beats)).unwrap();
        let before = state.project().clone();
        state.arrange_on_beats(key(0), 1);
        assert_eq!(state.status(), &Status::Info(Message::ArrangedOnBeats { count: 2 }));
        assert_eq!(clips(state.project(), 0), vec![(Time::ZERO, seconds(2)), (seconds(2), seconds(2))]);
        state.undo();
        assert_eq!(state.project(), &before);
    }

    #[test]
    fn the_tempo_is_written_without_trailing_zeros() {
        assert_eq!(tempo_text(120.0), "120");
        assert_eq!(tempo_text(103.5), "103.5");
        assert_eq!(tempo_text(99.456), "99.46");
    }

    /// A still, textured picture of one second at 30 frames a second.
    struct Still;

    impl crate::tracking::FrameSource for Still {
        fn timing(&self) -> (Option<(i32, i32)>, Option<Time>) {
            (Some((30, 1)), Some(Time::from_ticks(engine::TICKS_PER_SECOND)))
        }

        fn frame_at(&mut self, at: Time, _: &dyn Fn() -> bool) -> Result<(crate::tracking::TrackFrame, Time), String> {
            let (width, height) = (160usize, 90usize);
            let data = (0..width * height).map(|i| ((i % width) as f32 * 0.9).sin() * ((i / width) as f32 * 0.7).cos() * 0.25 + 0.5).collect();
            let frame = at.ticks() * 30 / engine::TICKS_PER_SECOND;
            Ok((crate::tracking::TrackFrame::gray(engine::tracker::GrayImage::new(width, height, data)), Time::from_ticks((frame * engine::TICKS_PER_SECOND + 29) / 30)))
        }
    }

    fn box_at(source_time: Time, cx: f64, manual: bool) -> engine::TrackSample {
        engine::TrackSample { source_time, cx, cy: 0.5, w: 0.2, h: 0.3, angle: 0.0, confidence: 1.0, manual, quad: None }
    }

    /// A state with motion track 3 on `a.mp4`, its box placed by hand at the start, and a finished
    /// tracker run forwards from it, not written yet.
    fn state_with_a_finished_run() -> (EditorState, u64) {
        let mut state = EditorState::default();
        let mut project = state.project().clone();
        project.motion_tracks.push(engine::MotionTrack { id: 3, media_path: "a.mp4".into(), aspect: 16.0 / 9.0, samples: vec![box_at(Time::ZERO, 0.5, true)] });
        state.replace_project(project, None);
        let request = crate::tracking::RunRequest::for_track(state.project().motion_track(3).unwrap(), None, crate::tracking::Direction::Forward, false).unwrap();
        let id = state.tracking.start(request, || Ok(Box::new(Still) as Box<dyn crate::tracking::FrameSource>)).unwrap();
        state.tracking.wait(id);
        (state, id)
    }

    #[test]
    fn a_finished_run_is_written_unless_its_track_changed_meanwhile() {
        let (mut state, id) = state_with_a_finished_run();
        state.poll_tracking();
        assert_eq!(state.track_reports[&id].outcome, "done");
        assert_eq!(state.project().motion_track(3).unwrap().samples.len(), 30);

        let (mut state, id) = state_with_a_finished_run();
        // The user moved the start box while the run went.
        assert!(state.run(|project| engine::set_track_sample(project, 3, box_at(Time::ZERO, 0.4, true))));
        state.poll_tracking();
        assert_eq!(state.track_reports[&id].outcome, "stale");
        assert_eq!(state.project().motion_track(3).unwrap().samples, vec![box_at(Time::ZERO, 0.4, true)], "nothing of the run is written");

        let (mut state, id) = state_with_a_finished_run();
        // A box placed by hand inside the run's span cuts the run there.
        let placed = box_at(Time::from_ticks(engine::TICKS_PER_SECOND / 3), 0.6, true);
        assert!(state.run(|project| engine::set_track_sample(project, 3, placed)));
        state.poll_tracking();
        let report = &state.track_reports[&id];
        assert_eq!((report.outcome, report.count), ("done", 9));
        let samples = &state.project().motion_track(3).unwrap().samples;
        assert_eq!(samples.len(), 11);
        assert!(samples.iter().all(|s| s.manual || s.source_time < placed.source_time));
    }

    #[test]
    fn a_chained_backward_run_whose_start_sample_went_is_stale_rather_than_failed() {
        let (mut state, id) = state_with_a_finished_run();
        // The backward run waits for a sample that is not there once the forward run is written.
        state.track_chain.push(ChainedRun { after: id, decode_path: PathBuf::from("a.mp4"), track_id: 3, from: Time::from_ticks(5), rotation: false, mode: crate::tracking::TrackMode::Fast });
        state.poll_tracking();
        assert_eq!(state.track_reports[&id].outcome, "done");
        assert!(state.chained_track_stale.contains(&id) && !state.chained_track_jobs.contains_key(&id));
        assert!(matches!(state.status, Status::Error(Message::TrackingStale)), "{:?}", state.status);
    }

    #[test]
    fn only_the_last_tracker_reports_are_kept() {
        let mut state = EditorState::default();
        for id in 1..=(MAX_TRACK_REPORTS as u64 + 6) {
            state.keep_track_report(id, crate::tracking::RunReport { track_id: 1, outcome: "done", count: 0, last: None, message: None });
        }
        assert_eq!(state.track_reports.len(), MAX_TRACK_REPORTS);
        assert_eq!(state.track_reports.keys().next(), Some(&7));
    }

    /// A live view whose layers cannot be made (a clip with no length), as a drag would never give.
    pub(crate) fn unwritable_live_view(state: &mut EditorState) {
        let mut shown = state.project().clone();
        shown.tracks[0].clips[0].duration = Time::ZERO;
        state.live = Some(LiveEdit { shown, was_clean: !state.is_dirty() });
    }

    #[test]
    fn pasting_effects_runs_on_the_clips_of_the_layers_and_leaves_a_dressed_layer_alone() {
        let mut state = two_touching_clips();
        let (id, _) = state.layer_of(key(1)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let dressed = |state: &EditorState| (engine::layer_edit::find_layer(state.layers(), id).map(|layer| (layer.frame.clone(), layer.motion.clone(), layer.effects.clone())), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone())));
        let before = dressed(&state);
        state.select(Some(key(0)));
        state.add_effect_package("blur");
        let effects = state.project().tracks[0].clips[0].effects.clone();
        assert_eq!(effects.len(), 1);
        assert_eq!(dressed(&state), before, "adding an effect leaves the dressed layer alone");
        state.copy_attributes();
        let target = state.project().tracks.iter().enumerate().find_map(|(t, row)| row.clips.iter().position(|clip| clip.origin.0.map(|(layer, _)| layer) == Some(id)).map(|c| ClipKey { track: t, clip: c })).expect("the dressed clip");
        state.select(Some(target));
        state.paste_attributes(crate::clip_attrs::AttrGroups { effects: true, color: false, transform: false, animation: false, layer_motion: false });
        assert_eq!(engine::layer_edit::find_layer(state.layers(), id).unwrap().clips[0].clip.effects, effects, "{:?}", state.status());
        assert_eq!(dressed(&state), before, "the dressed layer and its group are untouched");
    }

    #[test]
    fn relative_sources_are_written_on_the_layers_and_leave_a_dressed_layer_alone() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let dressed = |layers: &engine::layer::LayerProject| (engine::layer_edit::find_layer(layers, id).map(|layer| (layer.frame.clone(), layer.motion.clone(), layer.effects.clone())), engine::layer_edit::find_layer(layers, group).map(|g| (g.frame.clone(), g.motion.clone())));
        let before = dressed(state.layers());
        let file = Path::new("C:/media/project.json");
        let stored = crate::project_file::with_relative_sources(state.project(), file);
        let layers = stored.layer_project().unwrap();
        assert_eq!(engine::layer_edit::find_layer(&layers, id).unwrap().clips[0].clip.source, "a.mp4");
        assert_eq!(dressed(&layers), before, "the dressed layer and its group are untouched");
        let read = crate::project_file::with_absolute_sources(stored.clone(), file);
        let layers = read.layer_project().unwrap();
        assert!(engine::layer_edit::find_layer(&layers, id).unwrap().clips[0].clip.source.ends_with("a.mp4"));
        assert_eq!(dressed(&layers), before);
    }

    #[test]
    fn relocating_files_rewrites_the_layers_and_leaves_a_dressed_layer_alone() {
        let mut state = state_with_clip();
        let (id, _) = state.layer_of(key(0)).expect("a layer");
        let group = dress_layer(&mut state, id);
        let dressed = |state: &EditorState| (engine::layer_edit::find_layer(state.layers(), id).map(|layer| (layer.frame.clone(), layer.motion.clone(), layer.effects.clone())), engine::layer_edit::find_layer(state.layers(), group).map(|g| (g.frame.clone(), g.motion.clone())));
        let before = dressed(&state);
        state.add_clip_from_file(0, Path::new("C:/media/a.mp4"));
        let moved = std::collections::BTreeMap::from([("C:/media/a.mp4".to_owned(), "D:/media/a.mp4".to_owned())]);
        state.relocate_files(&moved);
        let mut sources = Vec::new();
        let mut layers = state.layers().clone();
        layers.for_each_clip_mut(|clip| sources.push(clip.source.clone()));
        assert!(!sources.is_empty() && sources.iter().all(|source| source == "D:/media/a.mp4"), "{sources:?}");
        assert_eq!(dressed(&state), before, "the dressed layer and its group are untouched");
        state.undo();
        let mut sources = Vec::new();
        state.layers().clone().for_each_clip_mut(|clip| sources.push(clip.source.clone()));
        assert!(sources.iter().all(|source| source == "D:/media/a.mp4"), "the undo steps are rewritten too: {sources:?}");
    }

    #[test]
    fn a_failed_relocation_leaves_a_clean_project_unsaved() {
        let mut state = state_with_clip();
        state.mark_saved(PathBuf::from("p.json"));
        assert!(!state.is_dirty());
        // A clip with no length is refused when written onto the layers.
        state.rewrite_everywhere(|layers| layers.for_each_clip_mut(|clip| clip.duration = Time::ZERO), |_| {});
        assert!(matches!(state.status(), Status::Refused(_)), "{:?}", state.status());
        assert!(state.is_dirty(), "the project and its file differ now");
        let moved = std::collections::BTreeMap::from([("C:/media/a.mp4".to_owned(), "D:/media/a.mp4".to_owned())]);
        state.mark_saved(PathBuf::from("p.json"));
        state.relocate_files(&moved);
        assert!(!state.is_dirty(), "a relocation that held keeps a clean project clean");
    }
}
