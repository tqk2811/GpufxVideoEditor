//! Runs one request against an editor state. Work that reads the disk goes in [`prepare`], so an
//! open window does it away from its UI thread; [`execute`] is quick and runs where the state lives.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use base64::Engine as _;

use d3d12_backend::{animation_timing, is_asset_source, overwritten_input, probe_media, read_package_info, same_file, EncoderChoice, AnimationTiming, ExportJob, MediaProbe, ParamKind, ProjectPaths};
use engine::{clip_at, frame_count, frame_time, nearest_free_start, Clip, ClipKey, Effect, KeyframeTarget, Project, Time, TrackKind, Transition};
use serde_json::{json, Map, Value};

use super::image::encode_png;
use super::protocol::{AgentEdit, AgentError, AgentRequest, AgentResult, CaptureTarget, ClipRef, TrackAddr};
use super::text::{animation_list, apply_animation_patch, apply_patch, check_font_pack, font_list, patched_animation, styled_base, subtitle_style};
use crate::beats::BeatStatus;
use crate::editor::read_subtitle_file;
use crate::subtitle_track::track_srt;
use crate::clip_animation_library::AnimatedClipKind;
use crate::editor::{even_side, new_clip, AgentExport, MAX_OUTPUT_SIDE, EditorState, DEFAULT_CLIP_DURATION, DEFAULT_IMAGE_DURATION, DEFAULT_TRANSITION_DURATION};
use crate::export::{export_blocker, ExportOutcome};
use crate::i18n::pack::{Localized, ParamTranslations};
use crate::i18n::Language;
use crate::media::{choose_track, TrackChoice};
use crate::package_manager::{PackSource, PackTab};
use crate::packages::{filter_entries, scan, PackageEntry, PackageKind};
use crate::search::take_limit;
use crate::text_clip::{default_text, natural_placement};
use crate::text_shapes::available_families;
use crate::text_style_library::subtitle_placement;
use crate::sticker_library::animated_duration;
use crate::project_file::load_project_file_for_agent;
use crate::preview::plan::frame_index;
use crate::project_lock;

/// A request with what had to be read from disk for it.
#[derive(Debug)]
pub struct Prepared {
    pub request: AgentRequest,
    loaded: Option<Result<Project, AgentError>>,
    probe: Option<Result<MediaProbe, AgentError>>,
    /// The loop of the picture a `clip_add` adds, when it is an animated WebP or GIF.
    animation: Option<AnimationTiming>,
    packages_problem: Option<AgentError>,
    package_list: Option<Value>,
    /// What a template tool read from disk.
    template: Option<super::template::Read>,
}

/// What [`execute`] gives: the answer.
#[derive(Debug)]
pub enum Step {
    Done(AgentResult),
    /// A frame being rendered; [`PendingFrame::finish`] may block, so it runs off the UI thread.
    Frame(PendingFrame),
    /// A template being saved; [`super::template::PendingTemplate::finish`] blocks until it is
    /// written (and in a window until the user picked where), so it runs off the UI thread.
    Template(super::template::PendingTemplate),
}

impl Step {
    /// The answer, waiting for a capture or a template save when there is one.
    pub fn finish(self) -> AgentResult {
        match self {
            Step::Done(result) => result,
            Step::Frame(frame) => frame.finish(),
            Step::Template(template) => template.finish(),
        }
    }
}

/// A capture on its way: the picture arrives on `rgba`.
#[derive(Debug)]
pub struct PendingFrame {
    rgba: Receiver<Result<Vec<u8>, AgentError>>,
    width: u32,
    height: u32,
    frame: i64,
    time: Time,
    revision: u64,
    max_width: u32,
}

impl PendingFrame {
    /// Waits for the picture and encodes it.
    pub fn finish(self) -> AgentResult {
        let rgba = self.rgba.recv().map_err(|_| AgentError::new("capture_failed", "the frame was never rendered"))??;
        let (png, width, height) = encode_png(&rgba, self.width, self.height, self.max_width).map_err(|message| AgentError::new("capture_failed", message))?;
        let png = base64::engine::general_purpose::STANDARD.encode(png);
        Ok(json!({"png": png, "width": width, "height": height, "frame": self.frame, "time": self.time, "revision": self.revision}))
    }
}

/// The side of a session that differs between a window and no window.
pub trait AgentHost {
    /// `file` or `live`.
    fn mode(&self) -> &'static str;
    fn state(&mut self) -> &mut EditorState;
    /// Renders output frame `frame` of `project` as RGBA of its output size, without changing anything shown.
    fn capture(&mut self, project: Arc<Project>, frame: i64) -> Receiver<Result<Vec<u8>, AgentError>>;
    /// Starts exporting the project to `out`. `Err` when the job is refused before it starts.
    /// `overwrite` false keeps a file that appears at `out` while the render runs.
    fn start_export(&mut self, out: PathBuf, encoder: EncoderChoice, overwrite: bool) -> Result<(), AgentError>;
    /// Asks the running export to stop.
    fn cancel_export(&mut self);
    /// Whether a dialog, a prompt or a load of the window is in the way.
    fn tasks_busy(&self) -> bool {
        false
    }
    /// How files of the open project resolve.
    fn paths(&self) -> Arc<ProjectPaths>;
    /// How files resolve for decoding pictures the way the preview shows them: with the proxies
    /// where there are some, so a tracker run reads the frames the player and its boxes show.
    fn decode_paths(&self) -> Arc<ProjectPaths> {
        self.paths()
    }
    /// The file the running export writes, if one runs.
    fn export_out(&self) -> Option<PathBuf>;
    /// The project was replaced: what was built from the old one goes.
    fn project_replaced(&mut self) {}
    /// `recent.json`, the history `project_recent` reads.
    fn recent_file(&self) -> Option<PathBuf> {
        crate::recent::default_file()
    }
    /// Where `template_save` installs a template; the user's root of `LOCALAPPDATA` by default.
    fn user_root(&self) -> Option<PathBuf> {
        crate::project_file::user_package_root()
    }
    /// Writes the template pack `template_save` described to `out` and installs it as
    /// `request.user_root` says; the outcome arrives on the receiver. With no `out` a window asks
    /// the user where in its Save dialog (`cancelled` when the user closes it); this default, used
    /// with no window, refuses it with `out_required` and saves on the calling thread.
    fn save_template(&mut self, mut request: crate::template_save::SaveRequest, out: Option<PathBuf>) -> Result<Receiver<Result<crate::template_save::SaveOutcome, AgentError>>, AgentError> {
        let out = out.ok_or_else(|| AgentError::new("out_required", "give out: with no editor window there is no Save dialog to ask the user where the template goes"))?;
        request.out = out;
        let (sender, receiver) = std::sync::mpsc::channel();
        let _ = sender.send(crate::template_save::save_template(&request).map_err(|message| AgentError::new("save_failed", message)));
        Ok(receiver)
    }
}

/// Reads what `request` needs from disk.
pub fn prepare(request: AgentRequest, package_roots: &[PathBuf]) -> Prepared {
    let mut prepared = Prepared { request, loaded: None, probe: None, animation: None, packages_problem: None, package_list: None, template: None };
    match &prepared.request {
        AgentRequest::ProjectOpen { path, .. } => prepared.loaded = Some(load(path, package_roots)),
        AgentRequest::PackagesList { filter, limit } => prepared.package_list = Some(package_list(package_roots, filter.as_deref(), *limit)),
        AgentRequest::InstalledPacks { kind } => prepared.package_list = Some(installed_packs(package_roots, kind.as_deref())),
        AgentRequest::TemplateList | AgentRequest::TemplateApply { .. } => prepared.template = Some(super::template::read(&prepared.request, package_roots)),
        AgentRequest::Edit { edit: AgentEdit::ClipAdd { source, .. }, .. } => {
            prepared.probe = Some(probe(source, package_roots));
            prepared.animation = animation(source, package_roots);
        }
        AgentRequest::Edit { edit: AgentEdit::EffectAdd { package, .. } | AgentEdit::LayerEffectAdd { package, .. } | AgentEdit::TransitionAdd { package, .. }, .. } => prepared.packages_problem = package_problem(package, package_roots),
        _ => {}
    }
    prepared
}

fn load(path: &Path, package_roots: &[PathBuf]) -> Result<Project, AgentError> {
    let file = std::path::absolute(path).map_err(|e| AgentError::new("invalid_path", e.to_string()))?;
    load_project_file_for_agent(&file, package_roots).map_err(|message| AgentError::new("invalid_project", message))
}

/// The loop of the picture at `source` when it is an animated WebP or GIF; `None` for anything
/// else or a file that cannot be read, which [`probe`] reports.
fn animation(source: &Path, package_roots: &[PathBuf]) -> Option<AnimationTiming> {
    let text = source.to_string_lossy();
    if !engine::is_image_source(&text) {
        return None;
    }
    let file = if is_asset_source(&text) { ProjectPaths::roots_only(Path::new("agent.json"), package_roots.to_vec()).asset_path(&text).ok()? } else { source.to_path_buf() };
    animation_timing(&file).ok().flatten()
}

fn probe(source: &Path, package_roots: &[PathBuf]) -> Result<MediaProbe, AgentError> {
    let text = source.to_string_lossy();
    if is_asset_source(&text) {
        let paths = ProjectPaths::roots_only(Path::new("agent.json"), package_roots.to_vec());
        let file = paths.asset_path(&text).map_err(|problem| AgentError::new("source_not_found", problem.to_string()))?;
        return probe_media(&file).map_err(|message| AgentError::new("invalid_source", message));
    }
    if !source.is_file() {
        return Err(AgentError::new("source_not_found", format!("{} does not exist", source.display())));
    }
    probe_media(source).map_err(|message| AgentError::new("invalid_source", message))
}

/// Why `package` may not be used: a package is shader code, so only the package roots supply it.
fn package_problem(package: &str, package_roots: &[PathBuf]) -> Option<AgentError> {
    let paths = ProjectPaths::roots_only(Path::new("agent.json"), package_roots.to_vec());
    paths.package_path(package).is_none().then(|| AgentError::new("package_not_found", format!("no package {package} in the package roots")))
}

/// The key under which a list read in [`prepare`], before the editor's language is known, keeps
/// every translation of an item; [`pick_translations`] replaces it with the one of that language.
const PENDING_TRANSLATIONS: &str = "_translations";

/// Every translation of an item as `{"<code>": translation}` (see
/// [`crate::i18n::pack::Localized::translation_json`]), with the translated parameters of a package
/// under `params`; `None` when the pack brings none.
fn all_translations(i18n: &Localized, params: Option<&ParamTranslations>) -> Option<Value> {
    let mut codes: Vec<&str> = i18n.codes().chain(params.into_iter().flat_map(ParamTranslations::codes)).collect();
    codes.sort_unstable();
    codes.dedup();
    let all: Map<String, Value> = codes
        .into_iter()
        .filter_map(|code| {
            let mut translation = i18n.translation_json(code).unwrap_or_else(|| json!({"language": code}));
            if let Some(params) = params.and_then(|params| params.json_for(code)) {
                translation["params"] = params;
            }
            translation.as_object().is_some_and(|object| object.len() > 1).then(|| (code.to_owned(), translation))
        })
        .collect();
    (!all.is_empty()).then_some(Value::Object(all))
}

/// Replaces every pending set of translations in `value` with `translation`, the one of language
/// `code`, or with nothing for English or a language the pack does not bring.
fn pick_translations(value: &mut Value, code: &str) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(mut all)) = map.remove(PENDING_TRANSLATIONS) {
                if let Some(translation) = all.remove(&code.to_ascii_lowercase()).filter(|_| code != crate::i18n::catalog::ENGLISH_CODE) {
                    map.insert("translation".to_owned(), translation);
                }
            }
            map.values_mut().for_each(|value| pick_translations(value, code));
        }
        Value::Array(items) => items.iter_mut().for_each(|value| pick_translations(value, code)),
        _ => {}
    }
}

/// A list read in [`prepare`], with the translations of the editor's language `code` picked.
fn localized_list(list: Option<Value>, code: &str) -> Value {
    let mut list = list.unwrap_or_default();
    pick_translations(&mut list, code);
    list
}

/// `json` with `translation`, the item's texts in the editor's language `code`, when the pack brings
/// that language and it is not English.
pub(crate) fn with_translation(mut json: Value, i18n: &Localized, code: &str) -> Value {
    if let Some(translation) = i18n.translation_json(code) {
        json["translation"] = translation;
    }
    json
}

fn entry_json(entry: &&PackageEntry) -> Value {
    let mut json = json!({"package": entry.package, "name": entry.name, "description": entry.description, "params": entry.params.iter().filter(|param| !crate::params::is_clip_clock(&param.name)).map(|param| &param.name).collect::<Vec<_>>()});
    if let Some(all) = all_translations(&entry.i18n, Some(&entry.param_i18n)) {
        json[PENDING_TRANSLATIONS] = all;
    }
    json
}

fn package_list(package_roots: &[PathBuf], filter: Option<&str>, limit: Option<usize>) -> Value {
    let catalog = scan(package_roots, read_package_info);
    let filter = filter.unwrap_or("");
    let list = |kind| take_limit(filter_entries(catalog.entries(kind), filter), limit).iter().map(entry_json).collect::<Vec<_>>();
    json!({"effects": list(PackageKind::Effect), "transitions": list(PackageKind::Transition)})
}

/// The installed packs, turned off or not, of `kind` or of every kind.
fn installed_packs(package_roots: &[PathBuf], kind: Option<&str>) -> Value {
    let user_root = crate::project_file::user_package_root();
    let tab = kind.and_then(PackTab::from_code);
    if kind.is_some() && tab.is_none() {
        return Value::Null;
    }
    let packs: Vec<Value> = crate::package_manager::list_installed(package_roots, user_root.as_deref())
        .into_iter()
        .filter(|pack| tab.is_none_or(|tab| pack.tab == tab))
        .map(|pack| {
            let mut json = json!({
                "kind": pack.tab.code(),
                "key": pack.key,
                "id": pack.id,
                "name": pack.name,
                "version": pack.version,
                "source": match pack.source { PackSource::Shipped => "shipped", PackSource::User => "user" },
                "items": pack.items,
                "bytes": crate::package_manager::disk_size(&pack.path),
                "enabled": pack.enabled,
                "hidden": pack.hidden,
                "shadowed": pack.shadowed,
                "problem": pack.problem,
            });
            if let Some(all) = all_translations(&pack.i18n, None) {
                json[PENDING_TRANSLATIONS] = all;
            }
            json
        })
        .collect();
    json!({"packs": packs})
}

fn busy(reason: &str) -> AgentError {
    AgentError::new("busy", reason)
}

const TASKS_BUSY: &str = "a dialog, a prompt or a load is in progress";

/// Checks an export job, telling a project that cannot be rendered from an output that may not be written.
pub fn check_export(job: &ExportJob) -> Result<(), AgentError> {
    job.check_project().map_err(|message| AgentError::new("invalid_project", message))?;
    job.check_outputs("the output", "the hash file").map_err(|message| AgentError::new("invalid_output", message))
}

fn writable<H: AgentHost>(host: &mut H, expected: u64) -> Result<(), AgentError> {
    if host.tasks_busy() {
        return Err(busy(TASKS_BUSY));
    }
    let state = host.state();
    if let Some(reason) = state.agent_busy_reason() {
        return Err(busy(reason));
    }
    let revision = state.revision();
    if revision == expected {
        Ok(())
    } else {
        Err(AgentError::stale(revision, expected))
    }
}

/// Where the last clip of `project` ends, 0 for a project with none.
fn project_length(project: &Project) -> Time {
    project.tracks.iter().flat_map(|track| track.clips.iter()).map(|clip| clip.start.saturating_add(clip.duration)).max().unwrap_or(Time::ZERO)
}

fn clip_json(key: Option<ClipKey>) -> Value {
    key.map_or(Value::Null, |key| json!(ClipRef::from(key)))
}

/// The start a move lands on, as [`engine::move_clip`] works it out.
fn landing_start(project: &Project, clip: ClipRef, track: usize, start: Time) -> Option<Time> {
    let moved = project.tracks.get(clip.track())?.clips.get(clip.clip())?;
    let target = project.tracks.get(track)?;
    nearest_free_start(target, (track == clip.track()).then_some(clip.clip()), moved.duration, start)
}

/// The clip of a `clip_add`, checked against what the track plays.
fn added_clip(state: &EditorState, track: usize, source: &Path, start: Time, source_in: Option<Time>, duration: Option<Time>, speed: Option<f64>, probe: Option<Result<MediaProbe, AgentError>>, animation: Option<AnimationTiming>) -> Result<Clip, AgentError> {
    let probe = probe.unwrap_or_else(|| Err(AgentError::new("internal", "the source was not probed")))?;
    let Some(target) = state.project().tracks.get(track) else {
        return Err(AgentError::from_edit(&engine::EditError::TrackNotFound { track }));
    };
    let (present, stated, stream, problem) = match target.kind {
        TrackKind::Video | TrackKind::Sticker | TrackKind::Text => (probe.has_video, probe.video_duration, "video", probe.video_problem),
        TrackKind::Audio => (probe.has_audio, probe.audio_duration, "audio", probe.audio_problem),
    };
    if !present {
        return Err(AgentError::new("invalid_source", format!("{} has no usable {stream} stream{}", source.display(), problem.map_or_else(String::new, |reason| format!(": {reason}")))));
    }
    let stored = source.to_string_lossy().into_owned();
    let stored = if is_asset_source(&stored) { stored } else { std::path::absolute(source).map_err(|e| AgentError::new("invalid_path", e.to_string()))?.to_string_lossy().into_owned() };
    let source_in = source_in.unwrap_or(Time::ZERO);
    let known = stated.filter(|length| *length > Time::ZERO);
    let remaining = match known {
        Some(length) if source_in >= length => return Err(AgentError::new("out_of_range", format!("source_in {source_in} is at or past the {length} of the {stream} stream"))),
        Some(length) => length.checked_sub(source_in),
        None => None,
    };
    // What the source still holds lasts longer or shorter on the timeline at another speed.
    let speed = speed.unwrap_or(1.0);
    check_speed(speed)?;
    let mut clip = new_clip(&stored, start, Time::ZERO);
    clip.source_in = source_in;
    if crate::media::is_sticker(&stored) {
        // As small and centred as one added from the Sticker tab, not as large as fits.
        clip.placement = Some(state.default_sticker_placement(&stored));
    }
    if clip.is_image() {
        // A still has no source position or speed: it runs as long as asked, 5 seconds by default;
        // an animated one by default runs whole loops, as when it is dropped on the timeline.
        clip.source_in = Time::ZERO;
        clip.duration = duration.unwrap_or_else(|| animation.map_or(DEFAULT_IMAGE_DURATION, |timing| animated_duration(DEFAULT_IMAGE_DURATION, timing)));
        return Ok(clip);
    }
    clip.speed = engine::speed_milli(speed) as f64 / engine::SPEED_SCALE as f64;
    clip.duration = duration.or(remaining.map(|length| clip.timeline_ticks(length))).unwrap_or(DEFAULT_CLIP_DURATION);
    if let (Some(length), Some(duration)) = (known, duration) {
        if clip.source_end() > length {
            return Err(AgentError::new("out_of_range", format!("source_in {source_in} plus duration {duration} at speed {speed} reads past the {length} of the {stream} stream")));
        }
    }
    Ok(clip)
}

/// A speed the agent may not ask for is its mistake, told apart from a project that does not fit.
fn check_speed(speed: f64) -> Result<(), AgentError> {
    if engine::speed_in_range(speed) {
        Ok(())
    } else {
        Err(AgentError::new("out_of_range", format!("speed {speed} is outside {} to {}", engine::MIN_SPEED, engine::MAX_SPEED)))
    }
}

/// The clip `clip` refers to, refused like the engine commands refuse a missing one.
fn current_clip(project: &Project, clip: ClipRef) -> Result<&Clip, engine::EditError> {
    clip_in(project, clip.into())
}

/// Clip `key` of `project`.
fn clip_in(project: &Project, key: ClipKey) -> Result<&Clip, engine::EditError> {
    project.tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).ok_or(engine::EditError::ClipNotFound { key })
}

/// Only a float parameter that a package declares, and not one a clock drives, can have keyframes.
/// A package that is not in the catalog is left to the render to judge.
/// Refuses a keyframe of a parameter the effect has no float of, and, when `value` is given, one
/// outside the limits the package states for it.
fn check_keyframe_target(state: &EditorState, clip: ClipRef, target: &KeyframeTarget, value: Option<f64>) -> Result<(), AgentError> {
    let KeyframeTarget::EffectParam { effect, param } = target else { return Ok(()) };
    let package = state.project().tracks.get(clip.track()).and_then(|track| track.clips.get(clip.clip())).and_then(|found| found.effects.get(*effect)).map(|found| found.package.as_str());
    let Some(infos) = package.and_then(|package| state.catalog.params_of(package)) else { return Ok(()) };
    match infos.iter().find(|info| info.name == *param) {
        Some(info) if info.kind == ParamKind::Float && !crate::params::is_clip_clock(param) => match value {
            Some(value) if !value.is_finite() || info.min.is_some_and(|min| value < min) || info.max.is_some_and(|max| value > max) => {
                Err(AgentError::new("invalid_params", format!("{value} is outside the limits of parameter {param}")))
            }
            _ => Ok(()),
        },
        Some(_) => Err(AgentError::new("invalid_params", format!("parameter {param} cannot have keyframes: only float parameters can"))),
        None => Err(AgentError::new("invalid_params", format!("the package has no parameter {param}"))),
    }
}

/// The layer clip `clip` (a flat place after [`super::protocol::resolve_request`]) shows.
fn layer_key(state: &EditorState, clip: ClipRef) -> Result<engine::layer_edit::ClipKey, AgentError> {
    let key: ClipKey = clip.into();
    let shown = state.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).ok_or_else(|| AgentError::from_edit(&engine::EditError::ClipNotFound { key }))?;
    let (layer, clip) = shown.origin.0.ok_or_else(|| AgentError::new("wrong_layer_kind", "a sound clip has no layer and no content"))?;
    Ok(engine::layer_edit::ClipKey { layer, clip })
}

/// The new sticker layer of a censor or adjustment clip: on track `track` of `parent`, or on a
/// new track on top of `parent`; framed by `placement` (with the width over height `aspect`, in
/// pixels) when given. Answers its id and whether it is at the top level, where it changes nothing.
fn add_sticker_layer(state: &mut EditorState, parent: Option<engine::layer::LayerId>, track: Option<usize>, clip: Clip, placement: Option<(engine::ClipPlacement, f64)>) -> Result<engine::layer::LayerId, AgentError> {
    let output_aspect = state.project().output_aspect();
    // The layer model checks the layer; the clip itself (its censor or effects) is checked as
    // the flat model checks a clip, alone on a track that takes it.
    let mut alone = state.project().clone();
    alone.tracks = vec![engine::Track { origin: Default::default(), kind: if clip.is_adjustment() { TrackKind::Video } else { TrackKind::Sticker }, clips: vec![clip.clone()], transitions: Vec::new(), locked: false, hidden: false, subtitle: None }];
    let errors = engine::validate(&alone, &engine::AcceptAll);
    if !errors.is_empty() {
        return Err(AgentError::from_edit(&engine::EditError::Invalid(errors)));
    }
    let mut id = None;
    state
        .apply_agent_layers(|layers| {
            let (with_track, track) = match track {
                Some(track) => (layers.clone(), track),
                None => engine::layer_edit::add_track(layers, parent)?,
            };
            let (mut next, added) = engine::layer_edit::add_clip_layer(&with_track, engine::layer::LayerKind::Sticker, parent, track, clip, None)?;
            if let Some((placement, aspect)) = placement {
                let layer = engine::layer_edit::find_layer(&next, added).expect("just added").clone();
                let height = placement.width * output_aspect / aspect.max(f64::MIN_POSITIVE);
                let frame = engine::layer::LayerFrame { width: placement.width, aspect: Some(aspect), ..layer.frame };
                let motion = engine::layer::LayerMotion { x: placement.x + placement.width / 2.0, y: placement.y + height / 2.0, ..layer.motion };
                next = engine::layer_edit::set_layer_frame(&next, added, frame)?;
                next = engine::layer_edit::set_layer_motion(&next, added, motion)?;
            }
            id = Some(added);
            Ok(next)
        })
        .map_err(|error| AgentError::from_edit(&error))?;
    Ok(id.expect("set by the command"))
}

/// Runs a command of the layer model on the layer of `layer` for an agent.
fn layer_edit_of(state: &mut EditorState, command: impl FnOnce(&engine::layer::LayerProject) -> Result<engine::layer::LayerProject, engine::layer_edit::EditError>) -> Result<(), AgentError> {
    state.apply_agent_layers(command).map_err(|error| AgentError::from_edit(&error))
}

/// Changes the effects of layer `id` by `change`, which also sees the layer, as one undo step.
fn change_layer_effects(state: &mut EditorState, id: engine::layer::LayerId, change: impl FnOnce(&engine::layer::Layer, &mut Vec<Effect>) -> Result<(), AgentError>) -> Result<(), AgentError> {
    let layer = layer_of(state, id)?;
    let mut effects = layer.effects.clone();
    change(&layer, &mut effects)?;
    layer_edit_of(state, |layers| engine::layer_edit::set_layer_effects(layers, id, effects))
}

/// The error of effect `effect` that layer `id` does not have.
fn no_layer_effect(id: engine::layer::LayerId, effect: usize, count: usize) -> AgentError {
    AgentError::new("effect_not_found", format!("layer {id} has no effect {effect} ({count} effects)"))
}

fn layer_of(state: &EditorState, id: engine::layer::LayerId) -> Result<engine::layer::Layer, AgentError> {
    engine::layer_edit::find_layer(state.layers(), id).cloned().ok_or_else(|| AgentError::from_edit(&engine::layer_edit::EditError::LayerNotFound { id }.into()))
}

fn run_edit(state: &mut EditorState, edit: AgentEdit, probe: Option<Result<MediaProbe, AgentError>>, animation: Option<AnimationTiming>) -> Result<Value, AgentError> {
    let refused = |error: engine::EditError| AgentError::from_edit(&error);
    let mut result = Map::new();
    match edit {
        AgentEdit::AudioTrackAdd => {
            let mut added = 0;
            layer_edit_of(state, |layers| {
                let (next, index) = engine::layer_edit::add_audio_track(layers)?;
                added = index;
                Ok(next)
            })?;
            result.insert("audio_track".to_owned(), json!(added));
        }
        AgentEdit::TrackAdd { kind, parent } => {
            if kind == TrackKind::Audio {
                return Err(AgentError::new("invalid_params", "a sound track is added with audio_track_add"));
            }
            match parent {
                None => {
                    let command = state.add_row_command(kind);
                    layer_edit_of(state, command)?
                }
                Some(_) => layer_edit_of(state, |layers| engine::layer_edit::add_track(layers, parent).map(|(next, _)| next))?,
            }
            let tracks = match parent {
                None => state.layers().tracks.len(),
                Some(id) => layer_of(state, id)?.tracks.len(),
            };
            result.insert("track".to_owned(), json!({"parent": parent, "index": tracks - 1}));
        }
        AgentEdit::LayerAdd { kind, parent, track, start, duration, name } => {
            let mut added = None;
            layer_edit_of(state, |layers| {
                let (with_track, track) = match track {
                    Some(track) => (layers.clone(), track),
                    None => engine::layer_edit::add_track(layers, parent)?,
                };
                let (mut next, id) = engine::layer_edit::add_layer(&with_track, kind, parent, track, start, duration)?;
                if let Some(name) = name {
                    if let Some(layer) = engine::layer_edit::walk_mut(&mut next.tracks, id) {
                        layer.name = Some(name);
                    }
                    next = engine::layer_edit::set_layer_frame(&next, id, engine::layer_edit::find_layer(&next, id).expect("just added").frame.clone())?;
                }
                added = Some((id, track));
                Ok(next)
            })?;
            let (id, track) = added.expect("set by the command");
            result.insert("layer".to_owned(), json!(id));
            result.insert("track".to_owned(), json!({"parent": parent, "index": track}));
        }
        AgentEdit::LayerRemove { layer } => layer_edit_of(state, |layers| engine::layer_edit::remove_layer(layers, layer))?,
        AgentEdit::LayerMove { layer, parent, track, start } => {
            if track.is_none() && start.is_none() {
                return Err(AgentError::new("invalid_params", "give track, start or both"));
            }
            layer_edit_of(state, |layers| {
                let moved = match track {
                    Some(track) => engine::layer_edit::move_layer(layers, layer, parent, track)?,
                    None => layers.clone(),
                };
                match start {
                    Some(start) => engine::layer_edit::move_layer_time(&moved, layer, start, None),
                    None => Ok(moved),
                }
            })?;
        }
        AgentEdit::LayerGroup { layers: ids } => {
            let mut group = None;
            layer_edit_of(state, |layers| {
                let (next, id) = engine::layer_edit::group_layers(layers, &ids)?;
                group = Some(id);
                Ok(next)
            })?;
            result.insert("layer".to_owned(), json!(group));
        }
        AgentEdit::LayerUngroup { layer } => layer_edit_of(state, |layers| engine::layer_edit::ungroup(layers, layer))?,
        AgentEdit::LayerSetFrame { layer, width, aspect, auto_size, padding } => {
            let mut frame = layer_of(state, layer)?.frame;
            frame.width = width.unwrap_or(frame.width);
            frame.aspect = aspect.unwrap_or(frame.aspect);
            frame.auto_size = auto_size.unwrap_or(frame.auto_size);
            frame.padding = padding.unwrap_or(frame.padding);
            layer_edit_of(state, |layers| engine::layer_edit::set_layer_frame(layers, layer, frame))?;
        }
        AgentEdit::LayerSetTransform { layer, x, y, scale, rotation, skew_x, skew_y, anchor, opacity } => {
            // Scale, turn, skew and opacity first; then the anchor moves without moving the frame
            // (x, y follow it); then x, y given place the new anchor (user chốt 2026-12-19).
            let mut motion = layer_of(state, layer)?.motion;
            motion.scale = scale.unwrap_or(motion.scale);
            motion.rotation = rotation.unwrap_or(motion.rotation);
            motion.skew_x = skew_x.unwrap_or(motion.skew_x);
            motion.skew_y = skew_y.unwrap_or(motion.skew_y);
            motion.opacity = opacity.unwrap_or(motion.opacity);
            let sources = state.source_aspects(state.layers());
            layer_edit_of(state, |layers| {
                let mut next = engine::layer_edit::set_layer_motion(layers, layer, motion)?;
                if let Some(anchor) = anchor {
                    next = engine::layer_edit::set_layer_anchor(&next, layer, anchor, &sources)?;
                }
                if x.is_some() || y.is_some() {
                    let mut placed = engine::layer_edit::find_layer(&next, layer).ok_or(engine::layer_edit::EditError::LayerNotFound { id: layer })?.motion.clone();
                    placed.x = x.unwrap_or(placed.x);
                    placed.y = y.unwrap_or(placed.y);
                    next = engine::layer_edit::set_layer_motion(&next, layer, placed)?;
                }
                Ok(next)
            })?;
        }
        AgentEdit::LayerKeyframeSet { layer, property, at, value, easing } => layer_edit_of(state, |layers| engine::layer_edit::set_layer_keyframe(layers, layer, property, at, value, easing))?,
        AgentEdit::LayerEffectAdd { layer, package, params, index } => {
            let params = crate::params::without_clip_clock(state.catalog.params_of(&package), params);
            let mut at = 0;
            change_layer_effects(state, layer, |_, effects| {
                at = index.unwrap_or(effects.len());
                if at > effects.len() {
                    return Err(AgentError::new("invalid_params", format!("index {at} is past the {} effects of layer {layer}", effects.len())));
                }
                effects.insert(at, Effect { package, params, keyframes: Default::default(), region: None });
                Ok(())
            })?;
            result.insert("effect".to_owned(), json!(at));
        }
        AgentEdit::LayerEffectRemove { layer, effect } => change_layer_effects(state, layer, |_, effects| {
            if effect >= effects.len() {
                return Err(no_layer_effect(layer, effect, effects.len()));
            }
            effects.remove(effect);
            Ok(())
        })?,
        AgentEdit::LayerEffectMove { layer, effect, to } => change_layer_effects(state, layer, |_, effects| {
            if effect >= effects.len() {
                return Err(no_layer_effect(layer, effect, effects.len()));
            }
            if to >= effects.len() {
                return Err(AgentError::new("invalid_params", format!("to {to} is past the {} effects of layer {layer}", effects.len())));
            }
            let moved = effects.remove(effect);
            effects.insert(to, moved);
            Ok(())
        })?,
        AgentEdit::LayerEffectSetParams { layer, effect, params } => change_layer_effects(state, layer, |_, effects| {
            let count = effects.len();
            let target = effects.get_mut(effect).ok_or_else(|| no_layer_effect(layer, effect, count))?;
            target.params.extend(params);
            Ok(())
        })?,
        AgentEdit::LayerEffectKeyframeSet { layer, effect, param, at, value, easing } => change_layer_effects(state, layer, |found, effects| {
            // The time counts from the start of the layer (decision 25).
            if at < Time::ZERO || at >= found.duration {
                return Err(AgentError::from_edit(&engine::layer_edit::EditError::OutsideLayer { id: layer, at }.into()));
            }
            if !value.is_finite() {
                return Err(AgentError::new("invalid_params", format!("value {value} is not a finite number")));
            }
            let count = effects.len();
            let target = effects.get_mut(effect).ok_or_else(|| no_layer_effect(layer, effect, count))?;
            engine::keyframe::upsert_keyframe(target.keyframes.entry(param).or_default(), at, value, easing);
            Ok(())
        })?,
        AgentEdit::LayerEffectKeyframeRemove { layer, effect, param, at } => change_layer_effects(state, layer, |_, effects| {
            let count = effects.len();
            let target = effects.get_mut(effect).ok_or_else(|| no_layer_effect(layer, effect, count))?;
            let keys = target.keyframes.get_mut(&param).filter(|keys| keys.iter().any(|key| key.at == at));
            let Some(keys) = keys else { return Err(AgentError::from_edit(&engine::layer_edit::EditError::KeyframeNotFound { id: layer, at }.into())) };
            keys.retain(|key| key.at != at);
            if keys.is_empty() {
                target.keyframes.remove(&param);
            }
            Ok(())
        })?,
        AgentEdit::LayerKeyframeRemove { layer, property, at } => layer_edit_of(state, |layers| engine::layer_edit::remove_layer_keyframe(layers, layer, property, at))?,
        AgentEdit::LayerSetPath { layer, path } => {
            // Every equation of a layer path, the frame ones too.
            if let Some((field, problem)) = path.as_ref().and_then(|path| path.problems().into_iter().next()) {
                return Err(AgentError::new("invalid_expression", format!("path {}: {problem}", field.name())));
            }
            layer_edit_of(state, |layers| engine::layer_edit::set_layer_path(layers, layer, path))?
        }
        AgentEdit::LayerFollowSet { layer, link, ref_layer, ref_clip, offset, follow_distance_scale, perspective } => {
            let follow = engine::layer::LayerFollow { link, ref_layer, ref_clip, offset, follow_distance_scale, perspective };
            layer_edit_of(state, |layers| engine::layer_edit::set_layer_follow(layers, layer, Some(follow)))?
        }
        AgentEdit::LayerFollowClear { layer } => layer_edit_of(state, |layers| engine::layer_edit::set_layer_follow(layers, layer, None))?,
        AgentEdit::ClipSetContent { clip, fit, pan, zoom, rotation, opacity, crop } => {
            let key = layer_key(state, clip)?;
            let mut content = layer_of(state, key.layer)?.clips.get(key.clip).map(|held| held.content.clone()).unwrap_or_default();
            content.fit = fit.unwrap_or(content.fit);
            content.pan = pan.unwrap_or(content.pan);
            content.zoom = zoom.unwrap_or(content.zoom);
            content.rotation = rotation.unwrap_or(content.rotation);
            content.opacity = opacity.unwrap_or(content.opacity);
            content.crop = crop.unwrap_or(content.crop);
            layer_edit_of(state, |layers| engine::layer_edit::set_clip_content(layers, key, content))?;
        }
        AgentEdit::ContentKeyframeSet { clip, property, at, value, easing } => {
            let key = layer_key(state, clip)?;
            layer_edit_of(state, |layers| engine::layer_edit::set_content_keyframe(layers, key, property, at, value, easing))?
        }
        AgentEdit::ContentKeyframeRemove { clip, property, at } => {
            let key = layer_key(state, clip)?;
            layer_edit_of(state, |layers| engine::layer_edit::remove_content_keyframe(layers, key, property, at))?
        }
        AgentEdit::TrackSetLocked { track, locked } => state.set_track_locked(track.flat(), locked).map_err(refused)?,
        AgentEdit::TrackSetHidden { track, hidden } => {
            let track = track.flat();
            let command = state.hide_row_command(track, hidden).map_err(refused)?;
            layer_edit_of(state, command)?
        }
        AgentEdit::ProjectSetOutput { width, height, frame_rate } => {
            if width.is_none() && height.is_none() && frame_rate.is_none() {
                return Err(AgentError::new("invalid_params", "give at least one of width, height and frame_rate"));
            }
            for side in [width, height].into_iter().flatten() {
                if !(2..=MAX_OUTPUT_SIDE).contains(&side) {
                    return Err(AgentError::new("out_of_range", format!("side {side} is outside 2 to {MAX_OUTPUT_SIDE}")));
                }
            }
            if let Some(frame_rate) = frame_rate {
                if !frame_rate.is_output_rate() {
                    return Err(AgentError::new("out_of_range", format!("frame_rate {frame_rate} is outside {} to {} fps or has a zero part", engine::FrameRate::MIN, engine::FrameRate::MAX)));
                }
            }
            let output = &state.project().output;
            let output = engine::Output { width: even_side(width.unwrap_or(output.width)), height: even_side(height.unwrap_or(output.height)), frame_rate: frame_rate.map_or(output.frame_rate, |rate| engine::FrameRate::new(rate.num, rate.den)), ..output.clone() };
            let command = state.output_command(output).map_err(refused)?;
            layer_edit_of(state, command)?;
            let output = &state.project().output;
            result.insert("output".to_owned(), json!({"width": output.width, "height": output.height, "frame_rate": output.frame_rate}));
        }
        AgentEdit::ClipAdd { track, source, start, source_in, duration, speed } => {
            let track = track.flat();
            let clip = added_clip(state, track, &source, start, source_in, duration, speed, probe, animation)?;
            let id = engine::layer_edit::next_layer_id(state.layers());
            let command = state.add_clip_command(track, None, clip).map_err(refused)?;
            layer_edit_of(state, command)?;
            result.insert("clip".to_owned(), clip_json(state.added_clip_key(id, track, start)));
        }
        AgentEdit::TextAdd { track, start, duration, content, style } => {
            let track = track.map(TrackAddr::flat);
            if duration <= Time::ZERO {
                return Err(AgentError::new("invalid_params", "duration must be above 0"));
            }
            let patch = super::protocol::TextPatch { content: Some(content), ..style };
            let styled = styled_base(&state.text_style_library, &available_families(), &state.font_library.fonts, patch.style_id.as_deref(), &default_text(String::new()), &engine::ClipAnimation::default())?;
            check_font_pack(&state.font_paths, patch.font.as_ref())?;
            let text = apply_patch(&styled.text, &patch)?;
            let animation = apply_animation_patch(&state.clip_animation_library, AnimatedClipKind::Text, &styled.animation, &patch)?.unwrap_or(styled.animation);
            let animation = Some(animation).filter(|animation| !animation.is_empty());
            let placement = match styled.layout {
                Some(layout) => subtitle_placement(state.text_pixels(&text), state.output_pixels(), &layout),
                None => natural_placement(state.text_pixels(&text), state.output_pixels()),
            };
            let (track, new_track) = match track {
                Some(track) => (track, false),
                None => match choose_track(state.project(), TrackKind::Text, duration, start) {
                    TrackChoice::Existing(track) => (track, false),
                    TrackChoice::New => (state.project().tracks.len(), true),
                },
            };
            let new_row = new_track.then_some(TrackKind::Text);
            let clip = state.new_text_clip(track, new_row, start, duration, text, animation, placement).map_err(refused)?;
            let id = engine::layer_edit::next_layer_id(state.layers());
            let command = state.add_clip_command(track, new_row, clip).map_err(refused)?;
            layer_edit_of(state, command)?;
            result.insert("clip".to_owned(), clip_json(state.added_clip_key(id, track, start)));
        }
        AgentEdit::TextSet { clip, patch } => {
            if patch.is_empty() {
                return Err(AgentError::new("invalid_params", "give at least one field to change"));
            }
            let key = ClipKey::from(clip);
            let found = state.project().tracks.get(clip.track()).ok_or(engine::EditError::TrackNotFound { track: clip.track() }).and_then(|track| track.clips.get(clip.clip()).ok_or(engine::EditError::ClipNotFound { key })).map_err(|error| AgentError::from_edit(&error))?;
            let Some(old) = found.text.as_ref() else { return Err(AgentError::from_edit(&engine::EditError::NotText { key })) };
            let styled = styled_base(&state.text_style_library, &available_families(), &state.font_library.fonts, patch.style_id.as_deref(), old, &found.animation)?;
            check_font_pack(&state.font_paths, patch.font.as_ref())?;
            let mut text = apply_patch(&styled.text, &patch)?;
            // A cue of a subtitle track given a style of its own keeps it when the track's changes.
            // The track's own style is not a style of its own.
            if let Some(style_id) = patch.style_id.as_deref().filter(|_| state.project().tracks[clip.track()].is_subtitle()) {
                let track_style = state.project().tracks[clip.track()].subtitle.as_ref().and_then(|subtitle| subtitle.style.as_deref());
                text.own_style = !track_style.is_some_and(|own| own.eq_ignore_ascii_case(style_id));
            }
            let animation = apply_animation_patch(&state.clip_animation_library, AnimatedClipKind::of(found), &styled.animation, &patch)?.unwrap_or(styled.animation);
            let animation = Some(animation).filter(|animation| *animation != found.animation);
            let placement = state.styled_text_placement(key, &text, styled.layout.as_ref());
            state
                .apply_agent_clip(key, |project, key| {
                    let next = engine::set_text(project, key, text)?;
                    let next = match animation {
                        Some(animation) => engine::set_animation(&next, key, animation)?,
                        None => next,
                    };
                    match placement {
                        Some(placement) => engine::set_placement(&next, key, Some(placement)),
                        None => Ok(next),
                    }
                })
                .map_err(refused)?;
            result.insert("clip".to_owned(), json!(clip));
        }
        AgentEdit::ClipSetAnimation { clip, animation } => {
            let key = ClipKey::from(clip);
            let track = state.project().tracks.get(clip.track()).ok_or(engine::EditError::TrackNotFound { track: clip.track() }).map_err(|error| AgentError::from_edit(&error))?;
            let found = track.clips.get(clip.clip()).ok_or(engine::EditError::ClipNotFound { key }).map_err(|error| AgentError::from_edit(&error))?;
            if track.is_audio() {
                return Err(AgentError::new("invalid_params", format!("track {} is an audio track: its clips have no picture to animate", clip.track())));
            }
            let next = patched_animation(&state.clip_animation_library, AnimatedClipKind::of(found), &found.animation, &animation)?;
            let mut removed = Vec::new();
            state
                .apply_agent_clip(key, |project, key| {
                    engine::set_animation_report(project, key, next).map(|(next, transitions)| {
                        removed = transitions;
                        next
                    })
                })
                .map_err(refused)?;
            result.insert("clip".to_owned(), json!(clip));
            // A hold takes the transition of its cut away; say which.
            let removed: Vec<Value> = removed.iter().map(|tr| json!({"after": {"track": clip.track(), "clip": tr.after_clip}, "package": tr.package})).collect();
            result.insert("removed_transitions".to_owned(), Value::Array(removed));
        }
        AgentEdit::ClipMove { clip, track, start } => {
            let track = track.flat();
            let landing = landing_start(state.project(), clip, track, start);
            let command = crate::timeline::drag::EditCommand::Move { key: clip.into(), track, desired_start: start };
            let span = landing.map(|start| crate::timeline::drag::ClipSpan { track, start, end: start });
            let command = state.timeline_command(command, span).map_err(refused)?;
            state.apply_agent_layers(command).map_err(refused)?;
            result.insert("clip".to_owned(), clip_json(landing.and_then(|start| clip_at(state.project(), track, start))));
        }
        AgentEdit::ClipTrimStart { clip, start } => {
            state.apply_agent_clip(clip.into(), |project, key| engine::trim_start(project, key, start)).map_err(refused)?;
            // A trim keeps the order of the clips, and at another speed lands near `start`.
            result.insert("clip".to_owned(), json!(clip));
        }
        AgentEdit::ClipTrimEnd { clip, end } => {
            state.apply_agent_clip(clip.into(), |project, key| engine::trim_end(project, key, end)).map_err(refused)?;
            result.insert("clip".to_owned(), json!(clip));
        }
        AgentEdit::ClipSplit { clip, at } => {
            state.apply_agent_clip(clip.into(), |project, key| engine::split_clip(project, key, at)).map_err(refused)?;
            result.insert("clip".to_owned(), json!(ClipRef::Flat { track: clip.track(), clip: clip.clip() + 1 }));
        }
        AgentEdit::ClipDelete { clip } => state.apply_agent_clip(clip.into(), |project, key| engine::delete_clip(project, key)).map_err(refused)?,
        AgentEdit::SubtitleImport { path, content, style_id } => {
            let srt = match (path, content) {
                (Some(path), None) => read_subtitle_file(&path).map_err(|reason| AgentError::new("invalid_path", format!("{}: {reason}", path.display())))?,
                (None, Some(content)) => content,
                _ => return Err(AgentError::new("invalid_params", "give exactly one of path and content")),
            };
            let style = match style_id.as_deref() {
                Some(style_id) => Some(subtitle_style(&state.text_style_library, &available_families(), style_id)?),
                None => None,
            };
            let (clips, notes) = state.subtitle_clips(&srt, style.as_ref());
            let warnings: Vec<Value> = notes.iter().map(|note| json!({"skipped": note.skipped(), "message": note.to_string()})).collect();
            if clips.is_empty() {
                return Err(AgentError { code: "invalid_params".to_owned(), message: "the subtitles hold no cue that can be read".to_owned(), data: json!({"warnings": warnings}) });
            }
            let (track, cues) = (state.project().tracks.len(), clips.len());
            let layout = style.as_ref().and_then(|style| style.layout).unwrap_or(crate::subtitle_track::DEFAULT_SUBTITLE_LAYOUT);
            let subtitle = engine::SubtitleTrack { style: style.map(|style| style.reference) };
            state.add_agent_subtitle_layer(subtitle, clips, &layout).map_err(refused)?;
            result.insert("track".to_owned(), super::protocol::track_address(state.project(), track));
            result.insert("cues".to_owned(), json!(cues));
            result.insert("warnings".to_owned(), Value::Array(warnings));
        }
        AgentEdit::SubtitleAddWords { track, style_id, segments, max_chars_per_line, max_words_per_clip } => {
            let track = track.map(TrackAddr::flat);
            let style = match (style_id.as_deref(), track) {
                (Some(style_id), _) => Some(subtitle_style(&state.text_style_library, &available_families(), style_id)?),
                (None, Some(track)) => state.project().tracks.get(track).and_then(|target| target.subtitle.as_ref()).and_then(|subtitle| subtitle.style.as_deref()).and_then(|reference| state.text_style_library.find(reference)).cloned(),
                (None, None) => None,
            };
            if let Some(track) = track {
                let target = state.project().tracks.get(track).ok_or(engine::EditError::TrackNotFound { track }).map_err(|error| AgentError::from_edit(&error))?;
                if !target.is_subtitle() {
                    return Err(AgentError::new("invalid_params", format!("track {track} is not a subtitle track; leave track out to add a new one")));
                }
            }
            let segments: Vec<crate::subtitle_track::SegmentIn> = segments
                .into_iter()
                .map(|segment| crate::subtitle_track::SegmentIn { start: segment.start, end: segment.end, text: segment.text, words: segment.words.into_iter().map(|word| crate::subtitle_track::WordIn { text: word.text, start: word.start, end: word.end }).collect() })
                .collect();
            let max_lines = style.as_ref().and_then(|style| style.layout).unwrap_or(crate::subtitle_track::DEFAULT_SUBTITLE_LAYOUT).max_lines as usize;
            let limits = crate::subtitle_track::WordLimits { max_chars_per_line, max_words_per_clip, max_lines };
            let made = crate::subtitle_track::word_cues(&segments, limits, project_length(state.project())).map_err(|message| AgentError::new("invalid_params", message))?;
            if made.cues.is_empty() {
                return Err(AgentError::new("invalid_params", "segments holds nothing to show"));
            }
            let clips = state.word_subtitle_clips(&made.cues, style.as_ref()).map_err(|message| AgentError::new("invalid_params", message))?;
            let starts: Vec<Time> = clips.iter().map(|clip| clip.start).collect();
            let target = match track {
                Some(track) => {
                    let command = state.add_cues_command(track, clips.clone()).map_err(refused)?;
                    state.apply_agent_layers(command).map_err(refused)?;
                    track
                }
                None => {
                    let track = state.project().tracks.len();
                    let layout = style.as_ref().and_then(|style| style.layout).unwrap_or(crate::subtitle_track::DEFAULT_SUBTITLE_LAYOUT);
                    let subtitle = engine::SubtitleTrack { style: style.map(|style| style.reference) };
                    state.add_agent_subtitle_layer(subtitle, clips, &layout).map_err(refused)?;
                    track
                }
            };
            let refs: Vec<Value> = starts.iter().filter_map(|start| state.project().tracks[target].clips.iter().position(|clip| clip.start == *start)).map(|clip| json!({"track": target, "clip": clip})).collect();
            result.insert("track".to_owned(), super::protocol::track_address(state.project(), target));
            result.insert("cues".to_owned(), json!(refs.len()));
            result.insert("clips".to_owned(), Value::Array(refs));
            result.insert("adjusted".to_owned(), json!(made.adjusted));
        }
        AgentEdit::SubtitleSetStyle { track, style_id, all } => {
            let track = track.flat();
            let style = subtitle_style(&state.text_style_library, &available_families(), &style_id)?;
            let target = state.project().tracks.get(track).ok_or(engine::EditError::TrackNotFound { track }).map_err(|error| AgentError::from_edit(&error))?;
            if !target.is_subtitle() {
                return Err(AgentError::new("invalid_params", format!("track {track} is not a subtitle track; subtitle_import_srt makes one")));
            }
            let restyled = state.subtitle_restyle(track, &style, all).map_err(refused)?;
            let count = restyled.len();
            let subtitle = Some(engine::SubtitleTrack { style: Some(style.reference.clone()) });
            let command = state.restyle_command(track, subtitle, restyled).map_err(refused)?;
            state.apply_agent_layers(command).map_err(refused)?;
            result.insert("track".to_owned(), super::protocol::track_address(state.project(), track));
            result.insert("restyled".to_owned(), json!(count));
        }
        AgentEdit::EffectAdd { clip, package, params } => {
            let params = crate::params::without_clip_clock(state.catalog.params_of(&package), params);
            state.apply_agent_clip(clip.into(), |project, key| engine::add_effect(project, key, Effect { package, params, keyframes: Default::default(), region: None })).map_err(refused)?
        }
        AgentEdit::EffectRemove { clip, effect } => state.apply_agent_clip(clip.into(), |project, key| engine::remove_effect(project, key, effect)).map_err(refused)?,
        AgentEdit::CensorAdd { parent, track, start, duration, placement, censor } => {
            let placement = placement.unwrap_or_else(|| crate::editor::censor_placement(state.output_pixels(), &censor));
            let aspect = censor.aspect;
            let clip = engine::censor_clip(start, duration, censor, None);
            let id = add_sticker_layer(state, parent, track, clip, Some((placement, aspect)))?;
            result.insert("layer".to_owned(), json!(id));
            result.insert("clip".to_owned(), json!({"layer": id, "clip": 0}));
            if parent.is_none() {
                result.insert("warnings".to_owned(), json!(["no_effect"]));
            }
        }
        AgentEdit::AdjustmentAdd { parent, track, start, duration } => {
            let id = add_sticker_layer(state, parent, track, engine::adjustment_clip(start, duration), None)?;
            result.insert("layer".to_owned(), json!(id));
            result.insert("clip".to_owned(), json!({"layer": id, "clip": 0}));
            if parent.is_none() {
                result.insert("warnings".to_owned(), json!(["no_effect"]));
            }
        }
        AgentEdit::ClipFollowSet { clip, track_id, reference, at, follow_scale, follow_distance_scale, follow_rotation, smooth, perspective } => {
            let shown = current_clip(state.project(), reference).map_err(refused)?;
            let at = at.unwrap_or(shown.start);
            let anchor_source_time = shown.source_time_at(at.saturating_sub(shown.start)).max(Time::ZERO);
            let link = engine::TrackLink { track_id, anchor_source_time, follow_scale, follow_rotation, smooth };
            let follow = engine::Follow { link, ref_track: reference.track(), ref_clip: reference.clip(), offset: [0.0, 0.0], perspective, follow_distance_scale };
            let command = state.follow_command(clip.into(), Some(follow)).map_err(refused)?;
            state.apply_agent_layers(command).map_err(refused)?
        }
        AgentEdit::ClipFollowClear { clip } => {
            let command = state.follow_command(clip.into(), None).map_err(refused)?;
            state.apply_agent_layers(command).map_err(refused)?
        }
        AgentEdit::ClipLockSet { clip, track_id, at, lock_scale, lock_rotation, zoom, smooth, perspective } => {
            let shown = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?;
            let at = at.unwrap_or(shown.start);
            let anchor_source_time = shown.source_time_at(at.saturating_sub(shown.start)).max(Time::ZERO);
            let link = engine::TrackLink { track_id, anchor_source_time, follow_scale: lock_scale, follow_rotation: lock_rotation, smooth };
            if let Some(error) = state.locked_row(clip.into()) {
                return Err(AgentError::from_edit(&error));
            }
            let id = layer_key(state, clip)?.layer;
            // The lock anchors one source time of one clip (tạm, chờ user duyệt).
            if let Some(count) = state.layer_clip_count(id).filter(|count| *count > 1) {
                return Err(AgentError::new("layer_has_several_clips", format!("layer {id} holds {count} clips; a lock follows one clip, so lock a layer of one clip")));
            }
            let lock = engine::TrackLock { link, zoom: zoom.unwrap_or(1.0), perspective };
            state.apply_agent_layers(|layers| engine::layer_edit::set_layer_lock(layers, id, Some(lock))).map_err(refused)?
        }
        AgentEdit::EffectRegionSet { clip, effect, region, track_id, at, follow_scale, follow_rotation, perspective } => state
            .apply_agent_clip(clip.into(), |project, key| {
                let shown = clip_in(project, key)?;
                let link = track_id.map(|track_id| {
                    let at = at.unwrap_or(shown.start);
                    let anchor_source_time = shown.source_time_at(at.saturating_sub(shown.start)).max(Time::ZERO);
                    engine::TrackLink { track_id, anchor_source_time, follow_scale, follow_rotation, smooth: crate::track_edit::track_smooth(project, track_id) }
                });
                let region = engine::EffectRegion { link, perspective: perspective && link.is_some(), corners: None, ..region };
                engine::set_effect_region(project, key, effect, Some(region))
            })
            .map_err(refused)?,
        AgentEdit::EffectRegionClear { clip, effect } => state.apply_agent_clip(clip.into(), |project, key| engine::set_effect_region(project, key, effect, None)).map_err(refused)?,
        AgentEdit::ClipLockClear { clip } => {
            if let Some(error) = state.locked_row(clip.into()) {
                return Err(AgentError::from_edit(&error));
            }
            let id = layer_key(state, clip)?.layer;
            state.apply_agent_layers(|layers| engine::layer_edit::set_layer_lock(layers, id, None)).map_err(refused)?
        }
        AgentEdit::ClipSetStabilize { clip, remove, smooth, tripod, zoom, auto_zoom } => {
            let key: ClipKey = clip.into();
            if remove {
                if smooth.is_some() || tripod.is_some() || zoom.is_some() || auto_zoom.is_some() {
                    return Err(AgentError::new("invalid_params", "remove true takes no smooth, tripod, zoom or auto_zoom"));
                }
                state.apply_agent_clip(key, |project, key| engine::set_stabilize(project, key, None)).map_err(refused)?;
            } else {
                if zoom.is_some() && auto_zoom == Some(true) {
                    return Err(AgentError::new("invalid_params", "a zoom by hand and auto_zoom true contradict each other: give one"));
                }
                for (name, value, range) in [("smooth", smooth, 0.0..=engine::MAX_STABILIZE_SMOOTH), ("zoom", zoom, 1.0..=engine::MAX_STABILIZE_ZOOM)] {
                    if let Some(value) = value.filter(|value| !range.contains(value)) {
                        return Err(AgentError::new("out_of_range", format!("stabilize {name} {value} is outside {} to {}", range.start(), range.end())));
                    }
                }
                if let Some(error) = state.locked_row(key) {
                    return Err(AgentError::from_edit(&error));
                }
                let shown = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?.clone();
                if shown.is_still() {
                    return Err(AgentError::new("invalid_params", "only a video clip can be stabilized"));
                }
                // Checked before anything is made, so the refusal names the cause.
                if shown.follow.is_some() || shown.lock.is_some() {
                    return Err(AgentError::new("invalid_project", "a clip cannot both stabilize and follow or lock to a motion track"));
                }
                let (id, new) = state.camera_track_or_new(key).ok_or_else(|| AgentError::from_edit(&engine::EditError::ClipNotFound { key }))?;
                // The camera track (when the file has none) and the setting are one undo step, so a
                // refused setting leaves no track behind.
                let command = state
                    .stabilize_command(key, new, move |project, key| {
                        let current = clip_in(project, key)?.stabilize.unwrap_or(engine::ClipStabilize::new(id));
                        let settings = engine::ClipStabilize {
                            track_id: id,
                            smooth: smooth.unwrap_or(current.smooth),
                            tripod: tripod.unwrap_or(current.tripod),
                            zoom: zoom.unwrap_or(current.zoom),
                            auto_zoom: auto_zoom.unwrap_or(if zoom.is_some() { false } else { current.auto_zoom }),
                        };
                        engine::set_stabilize(project, key, Some(settings))
                    })
                    .ok_or_else(|| AgentError::from_edit(&engine::EditError::ClipNotFound { key }))?;
                state.apply_agent_layers(command).map_err(refused)?;
                result.insert("track_id".to_owned(), Value::from(id));
                result.insert("analysed".to_owned(), Value::from(state.camera_analysed(id)));
                let edges_show = current_clip(state.project(), clip).ok().and_then(|now| state.project().stabilize_edges_show(now));
                result.insert("edges_show".to_owned(), Value::from(edges_show.unwrap_or(false)));
            }
        }
        AgentEdit::TrackSetSample { track_id, clip, sample } => {
            let id = match (track_id, clip) {
                (Some(id), _) => {
                    // A sample with four corners takes its box from them, in the picture of the track.
                    let aspect = state.project().motion_track(id).map_or(1.0, |track| track.aspect);
                    let sample = with_quad_box(sample, aspect);
                    state.apply_agent_extras(|project| engine::set_track_sample(project, id, sample)).map_err(refused)?;
                    id
                }
                (None, Some(clip)) => {
                    let shown = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?.clone();
                    let id = state.project().next_motion_track_id();
                    let aspect = state.clip_aspect(&shown);
                    let track = engine::MotionTrack { kind: Default::default(), id, media_path: shown.source.clone(), aspect, samples: vec![with_quad_box(sample, aspect)] };
                    state.apply_agent_extras(|project| engine::set_motion_track(project, track)).map_err(refused)?;
                    id
                }
                (None, None) => return Err(AgentError::new("invalid_params", "give track_id, or clip to start a new track")),
            };
            result.insert("track_id".to_owned(), Value::from(id));
        }
        AgentEdit::TrackCreate { clip, at, sample } => {
            let shown = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?.clone();
            let at = at.unwrap_or(shown.start);
            if at < shown.start || at >= shown.start.saturating_add(shown.duration) {
                return Err(AgentError::new("invalid_params", "at is outside the clip"));
            }
            let source_time = shown.source_time_at(at.saturating_sub(shown.start)).max(Time::ZERO);
            let id = state.project().next_motion_track_id();
            let aspect = state.clip_aspect(&shown);
            let track = engine::MotionTrack { kind: Default::default(), id, media_path: shown.source.clone(), aspect, samples: vec![with_quad_box(engine::TrackSample { source_time, confidence: 1.0, manual: true, ..sample }, aspect)] };
            state.apply_agent_extras(|project| engine::set_motion_track(project, track)).map_err(refused)?;
            result.insert("track_id".to_owned(), Value::from(id));
            result.insert("source_time".to_owned(), Value::from(source_time.ticks()));
        }
        AgentEdit::TrackSmooth { track_id, smooth } => state.apply_agent_layers(|layers| engine::layer_edit::set_track_smooth(layers, track_id, smooth)).map_err(refused)?,
        AgentEdit::TrackBakeKeyframes { clip } => {
            let (aspect, locked) = current_clip(state.project(), clip).map(|shown| (state.clip_aspect(shown), shown.follow.is_none() && shown.lock.is_some())).map_err(|error| AgentError::from_edit(&error))?;
            // A lock bakes on the clips of its layer; a follow bakes into the motion of the layer.
            if locked {
                state.apply_agent_clip(clip.into(), |project, key| engine::bake_lock(project, key, aspect)).map_err(refused)?
            } else {
                if let Some(error) = state.locked_row(clip.into()) {
                    return Err(refused(error));
                }
                let id = layer_key(state, clip)?.layer;
                let command = state.bake_follow_command(id);
                layer_edit_of(state, command)?
            }
        }
        AgentEdit::AutoReframe { clip, track_id, aspect, set_output } => {
            let aspect = match aspect.as_deref() {
                None => crate::track_edit::ReframeAspect::default(),
                Some(name) => crate::track_edit::ReframeAspect::from_name(name).ok_or_else(|| AgentError::new("invalid_params", format!("aspect {name} is not 9:16, 1:1 or 4:5")))?,
            };
            let source = current_clip(state.project(), clip).map(|shown| shown.source.clone()).map_err(|error| AgentError::from_edit(&error))?;
            let track_id = match track_id {
                Some(id) => id,
                None => state.project().motion_tracks.iter().find(|track| track.media_path == source).map(|track| track.id).ok_or_else(|| AgentError::new("invalid_params", "the clip's file has no motion track; make one with track_create and track_run"))?,
            };
            let options = engine::ReframeOptions::new(aspect.ratio());
            let output = &state.project().output;
            let size = set_output.unwrap_or_else(|| crate::track_edit::reframe_sets_output_by_default(state.project())).then(|| engine::reframe::output_size_for(output.width, output.height, aspect.ratio()));
            // The crop window moves the content inside the frame of the layer (layer model).
            let key = layer_key(state, clip)?;
            layer_edit_of(state, |layers| engine::layer_edit::auto_reframe_content(layers, key, track_id, &options, size))?
        }
        AgentEdit::TransitionAdd { after, package, duration, params } => {
            let ClipKey { track, clip: after_clip } = after.into();
            let transition = Transition { after_clip, package, duration: duration.unwrap_or(DEFAULT_TRANSITION_DURATION), params };
            let (command, released) = state.add_transition_command(track, transition).map_err(refused)?;
            state.apply_agent_layers(command).map_err(refused)?;
            // The holds on the cut became plain animations; say which.
            let released: Vec<Value> = released
                .iter()
                .map(|hold| json!({"clip": {"track": hold.key.track, "clip": hold.key.clip}, "group": if hold.group == engine::AnimationGroup::Enter { "in" } else { "out" }}))
                .collect();
            result.insert("released_holds".to_owned(), Value::Array(released));
        }
        AgentEdit::TransitionRemove { after } => {
            let ClipKey { track, clip: after_clip } = after.into();
            let command = state.transition_command(track, after_clip, engine::remove_transition).map_err(refused)?;
            state.apply_agent_layers(command).map_err(refused)?
        }
        AgentEdit::ClipSetSpeed { clip, speed } => {
            check_speed(speed)?;
            state.apply_agent_clip(clip.into(), |project, key| engine::set_speed(project, key, speed)).map_err(refused)?;
        }
        AgentEdit::ClipSetSpeedRamp { clip, ramp } => {
            if let Some(problem) = ramp.as_ref().and_then(engine::SpeedRamp::problem) {
                return Err(AgentError::new("out_of_range", problem));
            }
            state.apply_agent_clip(clip.into(), |project, key| engine::set_speed_ramp(project, key, ramp.clone())).map_err(refused)?;
        }
        AgentEdit::ClipFreezeFrame { clip, at, length } => {
            state.apply_agent_clip(clip.into(), |project, key| engine::freeze_frame(project, key, at, length.unwrap_or(engine::FREEZE_FRAME_LENGTH))).map_err(refused)?;
        }
        AgentEdit::ClipSetGain { clip, gain_db } => state.apply_agent_clip(clip.into(), |project, key| engine::set_gain(project, key, gain_db)).map_err(refused)?,
        AgentEdit::ClipSetMuted { clip, muted } => state.apply_agent_clip(clip.into(), |project, key| engine::set_muted(project, key, muted)).map_err(refused)?,
        AgentEdit::ClipSetReverse { clip, reverse } => state.apply_agent_clip(clip.into(), |project, key| engine::set_reverse(project, key, reverse)).map_err(refused)?,
        AgentEdit::ClipPasteAttributes { source, targets, groups } => {
            use crate::clip_attrs::{paste_onto_layers, AttrGroup, AttrGroups, CopiedAttributes};
            let groups = groups
                .iter()
                .map(|name| AttrGroup::from_name(name).ok_or_else(|| AgentError::new("invalid_params", format!("group {name:?}: effects, color, transform, animation or layer_motion"))))
                .collect::<Result<Vec<_>, AgentError>>()?;
            let groups = if groups.is_empty() { AttrGroups::all() } else { AttrGroups::of(groups) };
            let key: engine::ClipKey = source.into();
            let clip = state.project().tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).ok_or_else(|| refused(engine::EditError::ClipNotFound { key }))?;
            // On the layer project (as the editor pastes): the layer motion of the source's layer
            // goes onto the targets' layers, and what is left out is reported, never dropped.
            let copied = CopiedAttributes::of_layered(clip, state.layers());
            let targets: Vec<engine::ClipKey> = targets.into_iter().map(Into::into).collect();
            let view = state.project().clone();
            let mut outcome = (0, Vec::new());
            layer_edit_of(state, |layers| {
                let (next, pasted) = paste_onto_layers(layers, &view, &copied, &targets, groups)?;
                outcome = (pasted.changed, pasted.skipped);
                Ok(next)
            })?;
            result.insert("changed".to_owned(), Value::from(outcome.0));
            result.insert("skipped".to_owned(), json!(outcome.1));
        }
        AgentEdit::ClipSetFades { clip, fade_in, fade_out } => state.apply_agent_clip(clip.into(), |project, key| engine::set_fades(project, key, fade_in, fade_out)).map_err(refused)?,
        AgentEdit::ClipSetDenoise { clip, mode, strength } => {
            if let Some(strength) = strength.filter(|strength| !(0.0..=1.0).contains(strength)) {
                return Err(AgentError::new("out_of_range", format!("denoise strength {strength} is outside 0 to 1")));
            }
            state
                .apply_agent_clip(clip.into(), |project, key| {
                    let current = clip_in(project, key)?.denoise;
                    let denoise = engine::ClipDenoise { mode: mode.unwrap_or(current.mode), strength: strength.unwrap_or(current.strength) };
                    engine::set_denoise(project, key, denoise)
                })
                .map_err(refused)?;
        }
        AgentEdit::ClipSetMatte { clip, model, threshold, feather, edge, invert, temporal } => {
            if state.project().tracks.get(clip.track()).is_some_and(|track| !track.kind.shows_picture()) {
                return Err(AgentError::new("no_picture", format!("track {} shows no picture, so its clips have no background to remove", clip.track())));
            }
            let max = engine::MAX_MATTE_PIXELS;
            for (name, value, range) in [("threshold", threshold, 0.0..=1.0), ("feather", feather, 0.0..=max), ("edge", edge, -max..=max), ("temporal", temporal.map(f64::from), 0.0..=f64::from(engine::MAX_MATTE_TEMPORAL))] {
                if let Some(value) = value.filter(|value| !range.contains(value)) {
                    return Err(AgentError::new("out_of_range", format!("matte {name} {value} is outside {} to {}", range.start(), range.end())));
                }
            }
            state
                .apply_agent_clip(clip.into(), |project, key| {
                    let current = clip_in(project, key)?.matte;
                    let matte = engine::ClipMatte {
                        model: model.unwrap_or(current.model),
                        threshold: threshold.unwrap_or(current.threshold),
                        feather: feather.unwrap_or(current.feather),
                        edge: edge.unwrap_or(current.edge),
                        invert: invert.unwrap_or(current.invert),
                        temporal: temporal.unwrap_or(current.temporal),
                    };
                    engine::set_matte(project, key, matte)
                })
                .map_err(refused)?;
        }
        AgentEdit::ClipSetPath { clip, path } => {
            if let Some((field, problem)) = path.as_ref().and_then(engine::MotionPath::problem) {
                return Err(AgentError::new("invalid_expression", format!("path {}: {problem}", field.name())));
            }
            state.apply_agent_clip(clip.into(), |project, key| engine::set_motion_path(project, key, path)).map_err(refused)?;
        }
        AgentEdit::ClipKenBurns { clip, preset, strength, seed } => {
            let flat: ClipKey = clip.into();
            let (source_aspect, own_seed) = {
                let project = state.project();
                let found = project.tracks.get(flat.track).and_then(|track| track.clips.get(flat.clip));
                match found {
                    Some(found) => (state.clip_aspect(found), engine::ken_burns_clip_seed(&found.source, found.start.ticks())),
                    None => return Err(refused(engine::EditError::ClipNotFound { key: flat })),
                }
            };
            // Ken Burns moves the content inside the frame of the layer (layer model).
            let key = layer_key(state, clip)?;
            layer_edit_of(state, |layers| engine::layer_edit::set_content_ken_burns(layers, key, preset, strength, seed.unwrap_or(own_seed), source_aspect))?;
        }
        AgentEdit::ClipSetVoice { clip, semitones, audio_filter } => {
            if let Some(semitones) = semitones.filter(|semitones| !(-engine::MAX_PITCH_SEMITONES..=engine::MAX_PITCH_SEMITONES).contains(semitones)) {
                return Err(AgentError::new("out_of_range", format!("semitones {semitones} is outside -{max} to {max}", max = engine::MAX_PITCH_SEMITONES)));
            }
            if let Some(filter) = audio_filter.as_deref() {
                super::audio_filter::check_audio_filter(&state.audio_filter_library, filter)?;
            }
            state
                .apply_agent_clip(clip.into(), |project, key| {
                    let current = clip_in(project, key)?;
                    let audio_filter = match audio_filter.as_deref() {
                        None => current.audio_filter.clone(),
                        Some("" | "none") => None,
                        Some(filter) => Some(filter.to_owned()),
                    };
                    let voice = engine::ClipVoice { semitones: semitones.unwrap_or(current.voice.semitones) };
                    let next = engine::set_voice(project, key, voice)?;
                    engine::set_audio_filter(&next, key, audio_filter)
                })
                .map_err(refused)?;
        }
        AgentEdit::ClipSetAudioFilterParams { clip, params } => {
            if !state.audio_filter_library.loaded {
                return Err(AgentError::new("loading", "the audio filter packs are still being read; try again"));
            }
            let table = state.audio_filter_library.table();
            state.apply_agent_clip(clip.into(), |project, key| engine::set_audio_filter_params(project, key, params.clone(), &table)).map_err(refused)?;
        }
        AgentEdit::KeyframeSet { clip, target, at, value, easing } => {
            check_keyframe_target(state, clip, &target, Some(value))?;
            state.apply_agent_clip(clip.into(), |project, key| engine::set_keyframe(project, key, &target, at, value, easing)).map_err(refused)?
        }
        // No check of the target: a keyframe of a parameter that has since changed kind must still go.
        AgentEdit::KeyframeRemove { clip, target, at } => {
            state.apply_agent_clip(clip.into(), |project, key| engine::remove_keyframe(project, key, &target, at)).map_err(refused)?
        }
        AgentEdit::MarkerAdd { at, label, color } => {
            let label = label.unwrap_or_default();
            check_marker(at, &label)?;
            let mut index = 0;
            state
                .apply_agent_extras(|project| {
                    engine::add_marker_report(project, engine::Marker { at, label, color }).map(|(next, at_index)| {
                        index = at_index;
                        next
                    })
                })
                .map_err(refused)?;
            result.insert("marker".to_owned(), json!(index));
        }
        AgentEdit::MarkerRemove { marker } => state.apply_agent_extras(|project| engine::remove_marker(project, marker)).map_err(refused)?,
        AgentEdit::MarkerMove { marker, at } => {
            check_marker(at, "")?;
            let mut index = marker;
            state
                .apply_agent_extras(|project| {
                    engine::move_marker_report(project, marker, at).map(|(next, at_index)| {
                        index = at_index;
                        next
                    })
                })
                .map_err(refused)?;
            result.insert("marker".to_owned(), json!(index));
        }
        AgentEdit::ClipBeatsClear { clip } => state.apply_agent_clip(clip.into(), |project, key| engine::set_beats(project, key, engine::ClipBeats::default())).map_err(refused)?,
        AgentEdit::ClipsArrangeOnBeats { clip, every } => {
            let beats = crate::beats::timeline_beats(state.project(), clip.track());
            if beats.is_empty() {
                return Err(AgentError::new("invalid_params", "no clip of another track has beats: run beats_detect on a music clip first"));
            }
            let every = every.unwrap_or(1);
            let count = match crate::editor::beat_layers(state.project(), clip.into()).map_err(|error| AgentError::from_edit(&error))? {
                Some(ids) => {
                    state.apply_agent_layers(|layers| engine::layer_edit::arrange_layers_on_beats(layers, &ids, &beats, every)).map_err(refused)?;
                    ids.len()
                }
                // A sound track has no layers: its clips are laid out on the track alone.
                None => {
                    let count = state.project().tracks.get(clip.track()).map_or(0, |track| track.clips.len().saturating_sub(clip.clip()));
                    let command = crate::editor::audio_beats_command(state.project(), clip.into(), beats, every).map_err(|error| AgentError::from_edit(&error))?;
                    state.apply_agent_layers(command).map_err(refused)?;
                    count
                }
            };
            result.insert("count".to_owned(), json!(count));
        }
    }
    Ok(Value::Object(result))
}

/// Refuses a marker time before zero and a label longer than the engine keeps.
fn check_marker(at: Time, label: &str) -> Result<(), AgentError> {
    if at < Time::ZERO {
        return Err(AgentError::new("out_of_range", format!("marker time {at} is negative")));
    }
    let length = label.chars().count();
    if length > engine::MAX_MARKER_LABEL {
        return Err(AgentError::new("out_of_range", format!("the label has {length} characters, more than {}", engine::MAX_MARKER_LABEL)));
    }
    Ok(())
}

/// The beats a clip plays (from the list of its source), in timeline time, as the tools give them.
fn beats_json(project: &Project, clip: &Clip) -> Value {
    Value::Array(project.clip_beat_times(clip).map(|(at, beat)| json!({"at": at, "downbeat": beat.downbeat})).collect())
}

fn markers_list(project: &Project) -> Value {
    let markers: Vec<Value> = project.markers.iter().enumerate().map(|(index, marker)| json!({"marker": index, "at": marker.at, "label": marker.label, "color": marker.color})).collect();
    let mut beats = Vec::new();
    for (track_index, track) in project.tracks.iter().enumerate() {
        for (clip_index, clip) in track.clips.iter().enumerate() {
            if let Some(found) = project.clip_beats(clip) {
                beats.push(json!({"clip": {"track": track_index, "clip": clip_index}, "source": clip.source, "tempo": found.tempo, "beats": beats_json(project, clip)}));
            }
        }
    }
    json!({"markers": markers, "beats": beats})
}

/// Detects the scene cuts of a video clip on the decode paths (the proxy when there is one) and
/// splits it there or adds markers; waits or answers `running` like [`beats_detect`].
fn scenes_detect<H: AgentHost>(host: &mut H, expected: u64, clip: ClipRef, markers_only: bool, retry: bool) -> Result<Value, AgentError> {
    use crate::scenes::{SceneRange, SceneStatus};
    writable(host, expected)?;
    let paths = host.decode_paths();
    let wait = host.mode() == "file";
    let state = host.state();
    let found = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?.clone();
    if found.is_still() || !state.project().tracks[clip.track()].kind.shows_picture() {
        return Err(AgentError::new("invalid_params", format!("track {}, clip {} is not a video clip", clip.track(), clip.clip())));
    }
    if !markers_only && state.is_track_locked(clip.track()) {
        return Err(AgentError::from_edit(&engine::EditError::TrackLocked { track: clip.track() }));
    }
    let range = SceneRange { path: paths.video_decode_path(&found.source), from: found.source_in, to: found.source_end() };
    let begin = match state.scenes.status(&range) {
        SceneStatus::Idle => true,
        SceneStatus::Failed(_) => retry,
        SceneStatus::Running(_) => wait,
        SceneStatus::Ready(_) => false,
    };
    let status = match (begin, wait) {
        (true, true) => state.scenes.wait(&range),
        (true, false) => state.scenes.start(&range),
        (false, _) => state.scenes.status(&range),
    };
    match status {
        SceneStatus::Idle => Ok(json!({"state": "running", "progress": 0.0, "clip": clip})),
        SceneStatus::Running(progress) => Ok(json!({"state": "running", "progress": progress, "clip": clip})),
        SceneStatus::Failed(message) => Err(AgentError::new("detect_failed", message)),
        SceneStatus::Ready(cuts) => {
            let times = crate::scenes::timeline_cuts(&found, &cuts);
            let mut count = times.len();
            if !times.is_empty() {
                if markers_only {
                    state.apply_agent_extras(|project| times.iter().try_fold(project.clone(), |next, &at| engine::add_marker(&next, engine::Marker::at(at)))).map_err(|error| AgentError::from_edit(&error))?;
                } else {
                    state
                        .apply_agent_clip(clip.into(), |project, key| {
                            engine::split_clip_at_times(project, key, &times).map(|(next, made)| {
                                count = made;
                                next
                            })
                        })
                        .map_err(|error| AgentError::from_edit(&error))?;
                }
            }
            // A finished result is forgotten, so the next call on the same range detects again.
            state.scenes.cancel(&range);
            Ok(json!({"state": "done", "clip": clip, "cuts": times, "count": count, "markers_only": markers_only}))
        }
    }
}

/// Polls first and starts a detection only when nothing is known for the file (or a failure is to
/// be retried), so a live agent that calls again and again neither restarts a failed detection nor
/// decodes the file anew; a failure is reported as `detect_failed` on every call until `retry`.
fn beats_detect<H: AgentHost>(host: &mut H, expected: u64, clip: ClipRef, retry: bool) -> Result<Value, AgentError> {
    writable(host, expected)?;
    let paths = host.paths();
    let wait = host.mode() == "file";
    let state = host.state();
    let found = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?;
    if found.is_still() {
        return Err(AgentError::new("invalid_params", format!("track {}, clip {} is a still or text, which has no sound", clip.track(), clip.clip())));
    }
    if state.is_track_locked(clip.track()) {
        return Err(AgentError::from_edit(&engine::EditError::TrackLocked { track: clip.track() }));
    }
    let source = found.source.clone();
    let path = paths.source_path(&source);
    let begin = match state.beats.status(&path) {
        BeatStatus::Idle => true,
        BeatStatus::Failed(_) => retry,
        BeatStatus::Running(_) => wait,
        BeatStatus::Ready(_) => false,
    };
    let status = match (begin, wait) {
        (true, true) => state.beats.wait(&path),
        (true, false) => state.beats.start(&path),
        (false, _) => state.beats.status(&path),
    };
    match status {
        BeatStatus::Idle => Ok(json!({"state": "running", "progress": 0.0, "clip": clip})),
        BeatStatus::Running(progress) => Ok(json!({"state": "running", "progress": progress, "clip": clip})),
        BeatStatus::Failed(message) => Err(AgentError::new("detect_failed", message)),
        BeatStatus::Ready(analysis) => {
            let beats = analysis.clip_beats();
            let tempo = beats.tempo;
            state.apply_agent_extras(|project| engine::set_source_beats(project, &source, beats)).map_err(|error| AgentError::from_edit(&error))?;
            let placed = current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?;
            let shown = beats_json(state.project(), placed);
            let count = shown.as_array().map_or(0, Vec::len);
            Ok(json!({"state": "done", "clip": clip, "tempo": tempo, "count": count, "beats": shown}))
        }
    }
}

/// Starts a tracker run; a session without a window waits for it and answers its outcome.
fn track_run<H: AgentHost>(host: &mut H, expected: u64, track_id: u32, from: Option<Time>, direction: Option<String>, rotation: Option<bool>, mode: Option<String>) -> Result<Value, AgentError> {
    writable(host, expected)?;
    let asked = match mode.as_deref() {
        None => None,
        Some(code) => Some(crate::tracking::TrackMode::from_code(code).ok_or_else(|| AgentError::new("invalid_params", format!("mode {code}: fast, robust or camera")))?),
    };
    let both = direction.as_deref() == Some("both");
    let direction = match direction.as_deref() {
        None | Some("both") => crate::tracking::Direction::Forward,
        Some(code) => crate::tracking::Direction::from_code(code).ok_or_else(|| AgentError::new("invalid_params", format!("direction {code}: forward, backward or both")))?,
    };
    let paths = host.decode_paths();
    let wait = host.mode() == "file";
    let state = host.state();
    let Some(track) = state.project().motion_track(track_id) else {
        return Err(AgentError::from_edit(&engine::EditError::MotionTrackNotFound { id: track_id }));
    };
    if let Some(job) = state.tracking.running_on(track_id) {
        return Err(AgentError::new("busy", format!("motion track {track_id} is being tracked by job {job}")));
    }
    // A camera track runs the camera tracker unless another is asked for (and refused).
    let mode = asked.unwrap_or(crate::tracking::TrackMode::default_for(track.kind, crate::tracking::TrackMode::Fast));
    let path = paths.video_decode_path(&track.media_path);
    let rotation = rotation.unwrap_or(true);
    let started = if both { state.start_tracking_both(path, track_id, from, rotation, mode) } else { state.start_tracking(path, track_id, from, direction, rotation, mode) };
    let job = started.map_err(|message| AgentError::new("invalid_params", message))?;
    if wait {
        state.tracking.wait(job);
        if both {
            // Writes the forward run, which starts the backward one.
            state.poll_tracking();
            if let Some(back) = state.chained_track_jobs.get(&job).copied() {
                state.tracking.wait(back);
            }
        }
    }
    let mut answer = track_status(state, Some(job))?;
    if both {
        answer["backward"] = match state.chained_track_jobs.get(&job).copied() {
            Some(back) => track_status(state, Some(back))?,
            None if state.has_chained_run(job) => json!({"state": "queued"}),
            None if state.chained_track_stale.contains(&job) => json!({"state": "stale"}),
            None => json!({"state": "not_started"}),
        };
    }
    Ok(answer)
}

/// Starts the automatic face censor of video `clip`; a session without a window waits for it and
/// answers its outcome.
fn censor_faces<H: AgentHost>(host: &mut H, expected: u64, clip: ClipRef, shape: Option<engine::RegionShape>, feather: Option<f64>, mode: Option<engine::CensorMode>) -> Result<Value, AgentError> {
    writable(host, expected)?;
    let paths = host.decode_paths();
    let wait = host.mode() == "file";
    let state = host.state();
    current_clip(state.project(), clip).map_err(|error| AgentError::from_edit(&error))?;
    if state.is_track_locked(clip.track()) {
        return Err(AgentError::from_edit(&engine::EditError::TrackLocked { track: clip.track() }));
    }
    let defaults = crate::face_censor::FaceCensorStyle::default();
    let style = crate::face_censor::FaceCensorStyle { shape: shape.unwrap_or(defaults.shape), feather: feather.unwrap_or(defaults.feather), mode: mode.unwrap_or(defaults.mode) };
    if let Some(problem) = (engine::CensorContent { shape: style.shape, points: Vec::new(), aspect: 1.0, feather: style.feather, mode: style.mode }).problem() {
        return Err(AgentError::new("invalid_params", problem));
    }
    let key: ClipKey = clip.into();
    if let Some(job) = state.faces.running_on(key) {
        return Err(AgentError::new("busy", format!("the faces of track {}, clip {} are being found by job {job}", clip.track(), clip.clip())));
    }
    let request = state.face_request(key, style).map_err(|message| AgentError::new("invalid_params", message))?;
    let path = paths.video_decode_path(&request.media_path);
    let job = state.start_face_censor(path, request).map_err(|message| AgentError::new("invalid_params", message))?;
    if wait {
        state.faces.wait(job);
    }
    censor_faces_status(state, Some(job))
}

/// Where face censor job `job` (the last one when absent) stands; writes finished jobs first.
fn censor_faces_status(state: &mut EditorState, job: Option<u64>) -> Result<Value, AgentError> {
    let Some(job) = job.or(state.faces.last_job) else {
        return Err(AgentError::new("job_not_found", "no face censor job was started"));
    };
    state.poll_face_censor();
    if let Some(status) = state.faces.status(job) {
        // Finished but not written yet (edits wait for a drag or an export): "finishing".
        let (done, total) = state.faces.counts(job).unwrap_or((0, 0));
        let name = if matches!(status, crate::face_censor::FaceState::Running { .. }) { "running" } else { "finishing" };
        return Ok(json!({"job": job, "state": name, "done": done, "total": total}));
    }
    let Some(report) = state.faces.reports.get(&job) else {
        return Err(AgentError::new("job_not_found", format!("no face censor job {job}")));
    };
    // By its layer clip: the flat index the job started on may name another clip since.
    let clip = match report.layer {
        Some((layer, clip)) => json!({"layer": layer, "clip": clip}),
        None => json!({"track": report.clip.track, "clip": report.clip.clip}),
    };
    let mut answer = json!({"job": job, "state": report.outcome, "clip": clip, "faces": report.faces, "track_ids": report.track_ids});
    if let Some(message) = &report.message {
        answer["message"] = Value::from(message.clone());
    }
    Ok(answer)
}

/// Where tracker job `job` (the last one when absent) stands; writes finished runs first.
fn track_status(state: &mut EditorState, job: Option<u64>) -> Result<Value, AgentError> {
    let Some(job) = job.or(state.last_track_job) else {
        return Err(AgentError::new("job_not_found", "no tracker job was started"));
    };
    state.poll_tracking();
    if let Some(status) = state.tracking.status(job) {
        // Finished but not written yet: edits wait for a drag or an export.
        let (done, total) = match status {
            crate::tracking::RunState::Running { done, total } => (done, total),
            _ => (1, 1),
        };
        return Ok(json!({"job": job, "state": "running", "done": done, "total": total}));
    }
    let Some(report) = state.track_reports.get(&job) else {
        return Err(AgentError::new("job_not_found", format!("no tracker job {job}")));
    };
    let mut answer = json!({"job": job, "state": report.outcome, "track_id": report.track_id, "count": report.count});
    if let Some(last) = report.last {
        answer["last"] = json!({"source_time": last.source_time, "cx": last.cx, "cy": last.cy, "w": last.w, "h": last.h, "angle": last.angle, "confidence": last.confidence});
    }
    if let Some(message) = &report.message {
        answer["message"] = Value::from(message.clone());
    }
    Ok(answer)
}

pub(super) fn replaceable<H: AgentHost>(host: &mut H, discard_changes: bool) -> Result<(), AgentError> {
    if host.tasks_busy() {
        return Err(busy(TASKS_BUSY));
    }
    // Unsaved work in an open window is the user's: an agent may not throw it away.
    let live = host.mode() == "live";
    let state = host.state();
    if let Some(reason) = state.agent_busy_reason() {
        return Err(busy(reason));
    }
    if state.is_dirty() && live {
        return Err(AgentError::new("unsaved_changes", "the open window has unsaved changes: the user must save or discard them"));
    }
    if state.is_dirty() && !discard_changes {
        return Err(AgentError::new("unsaved_changes", "the project has unsaved changes: save it or pass discard_changes"));
    }
    Ok(())
}

fn locked_error(file: &Path) -> AgentError {
    AgentError::new("project_locked", format!("{} is open in another process", file.display()))
}

fn project_open<H: AgentHost>(host: &mut H, path: &Path, discard_changes: bool, loaded: Option<Result<Project, AgentError>>) -> Result<Value, AgentError> {
    replaceable(host, discard_changes)?;
    let project = loaded.unwrap_or_else(|| Err(AgentError::new("internal", "the project was not read")))?;
    let file = std::path::absolute(path).map_err(|e| AgentError::new("invalid_path", e.to_string()))?;
    let state = host.state();
    if !state.claim_project_lock(&file) {
        return Err(locked_error(&file));
    }
    if let Err(message) = state.try_replace_project(project, Some(file.clone())) {
        state.release_project_lock();
        return Err(AgentError::new("invalid_project", message));
    }
    host.project_replaced();
    let mut answer = json!({});
    add_pack_versions(&mut answer, Some(&file), host.paths().package_roots());
    Ok(answer)
}

/// Adds to `answer` what `project_open` and `project_get` always carry: `pack_version_changes`,
/// the packs the project in `file` recorded at its last save in another version than the one
/// installed in `roots` now (each `{key, saved, installed}`), and `pack_version_problems`, the
/// installed packs whose version cannot be read (each `key (why)`). Both empty when nothing
/// differs or the project has no file.
fn add_pack_versions(answer: &mut Value, file: Option<&Path>, roots: &[PathBuf]) {
    let report = file.map(|file| crate::project_file::pack_version_changes_of(file, roots)).unwrap_or_default();
    answer["pack_version_changes"] = report.changes.into_iter().map(|change| json!({"key": change.key, "saved": change.saved, "installed": change.installed})).collect();
    answer["pack_version_problems"] = json!(report.unreadable);
}

fn project_save<H: AgentHost>(host: &mut H, path: Option<&Path>, overwrite: bool) -> Result<Value, AgentError> {
    let (paths, running_out) = (host.paths(), host.export_out());
    let state = host.state();
    if state.is_live() {
        return Err(busy("the user is dragging a control"));
    }
    let file = match path {
        Some(path) => std::path::absolute(path).map_err(|e| AgentError::new("invalid_path", e.to_string()))?,
        None => state.project_file().map(Path::to_path_buf).ok_or_else(|| AgentError::new("no_project_file", "the project has no file yet: give a path"))?,
    };
    if let Some(what) = overwritten_input(state.project(), &paths, &file) {
        return Err(AgentError::new("invalid_output", format!("{} is {what}; it would be overwritten", file.display())));
    }
    if running_out.is_some_and(|out| same_file(&out, &file)) {
        return Err(AgentError::new("invalid_output", format!("{} is the output of the running export", file.display())));
    }
    if !state.project_file().is_some_and(|current| same_file(current, &file)) {
        if project_lock::held_elsewhere(&file) {
            return Err(locked_error(&file));
        }
        if file.exists() && !overwrite {
            return Err(AgentError::new("file_exists", format!("{} exists: pass overwrite to replace it", file.display())));
        }
    }
    let (pack_versions, pack_problems) = crate::package_manager::used_pack_versions(state.project(), &paths).map_err(|message| AgentError::new("save_failed", format!("the pack versions to record: {message}")))?;
    crate::project_file::save_project_file_with_versions(state.project(), &file, pack_versions.clone()).map_err(|message| AgentError::new("save_failed", message))?;
    state.record_pack_versions(pack_versions);
    state.claim_project_lock(&file);
    state.mark_saved(file.clone());
    // A pack whose version cannot be read does not stop the save: it is named here, as in project_open.
    Ok(json!({"path": file, "pack_version_problems": pack_problems}))
}

/// The text clips of subtitle track `track` as SRT, also written to `path` when given. A file that
/// is there is refused unless `overwrite`, and a file the project reads always is.
/// The installed music, sfx and sticker items matching `filter`, as `asset_list` answers.
fn asset_list(state: &EditorState, kind: Option<&str>, filter: &str, limit: Option<usize>) -> Result<Value, AgentError> {
    if let Some(name) = kind {
        if !matches!(name, "music" | "sfx" | "sticker") {
            return Err(AgentError::new("invalid_params", format!("type must be music, sfx or sticker, not '{name}'")));
        }
    }
    let wanted = |name: &str| kind.is_none_or(|kind| kind == name);
    // Sounds and stickers are ranked together, so the best match of any type comes first.
    let mut found: Vec<(Value, crate::search::SearchFields)> = Vec::new();
    // Packs in name order, as the editor's sound list shows them, so an empty filter lists the same order.
    let code = state.language().code();
    let mut packs: Vec<_> = state.audio_library.packs.iter().filter(|pack| wanted(pack.kind.name())).collect();
    packs.sort_by_key(|pack| pack.name.to_lowercase());
    for pack in packs {
        for sound in &pack.sounds {
            let mut item = json!({"type": pack.kind.name(), "source": sound.source, "name": sound.name, "category": sound.category, "tags": sound.tags, "duration": sound.duration, "loop": sound.looped});
            if !sound.description.is_empty() {
                item["description"] = json!(sound.description);
            }
            let item = with_translation(item, &sound.i18n, code);
            found.push((item, pack.i18n.search(sound.search_fields().other([pack.name.as_str(), pack.id.as_str()]))));
        }
    }
    if wanted("sticker") {
        for pack in &state.sticker_library.packs {
            for sticker in &pack.stickers {
                let item = with_translation(json!({"type": "sticker", "source": sticker.source, "name": sticker.name, "category": sticker.category, "tags": sticker.tags, "size": sticker.size}), &sticker.i18n, code);
                found.push((item, pack.i18n.search(sticker.search_fields().other([pack.name.as_str(), pack.id.as_str()]))));
            }
        }
    }
    let items: Vec<Value> = take_limit(crate::search::rank(found, filter, |(_, fields)| fields.clone()), limit).into_iter().map(|(item, _)| item).collect();
    let loaded = state.audio_library.loaded && state.sticker_library.loaded;
    let problems: Vec<Value> = state.audio_library.problems.iter().chain(&state.sticker_library.problems).map(|problem| json!({"pack": problem.pack, "message": problem.message})).collect();
    Ok(json!({"state": if loaded { "ready" } else { "loading" }, "items": items, "problems": problems}))
}

fn subtitle_export<H: AgentHost>(host: &mut H, track: usize, path: Option<&Path>, overwrite: bool) -> Result<Value, AgentError> {
    let paths = host.paths();
    let state = host.state();
    let target = state.project().tracks.get(track).ok_or_else(|| AgentError::from_edit(&engine::EditError::TrackNotFound { track }))?;
    if !target.is_subtitle() {
        return Err(AgentError::new("invalid_params", format!("track {track} is not a subtitle track")));
    }
    let srt = track_srt(target);
    let cues = target.clips.iter().filter(|clip| clip.is_text()).count();
    let file = match path {
        Some(path) => {
            let file = subtitle_export_file(state.project_file(), path)?;
            if let Some(what) = overwritten_input(state.project(), &paths, &file) {
                return Err(AgentError::new("invalid_output", format!("{} is {what}; it would be overwritten", file.display())));
            }
            if file.exists() && !overwrite {
                return Err(AgentError::new("file_exists", format!("{} exists: pass overwrite to replace it", file.display())));
            }
            std::fs::write(&file, &srt).map_err(|e| AgentError::new("save_failed", e.to_string()))?;
            Some(file)
        }
        None => None,
    };
    Ok(json!({"track": super::protocol::track_address(state.project(), track), "cues": cues, "srt": srt, "path": file}))
}

/// The file a `subtitle_export_srt` writes: a `.srt` path, a relative one resolved against the
/// folder of the saved project. With no saved project there is nothing to resolve it against, and
/// the working directory of the editor is not something the agent can know, so it must be absolute.
fn subtitle_export_file(project_file: Option<&Path>, path: &Path) -> Result<PathBuf, AgentError> {
    if !path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("srt")) {
        return Err(AgentError::new("invalid_params", format!("{} is not a .srt file", path.display())));
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    match project_file.and_then(Path::parent) {
        Some(folder) => Ok(folder.join(path)),
        None => Err(AgentError::new("invalid_params", format!("{} is relative and the project is not saved: give an absolute path", path.display()))),
    }
}

/// The history in `file` (see [`crate::recent`]) for `project_recent`.
pub fn recent_projects(file: Option<&Path>, limit: Option<usize>) -> Value {
    let list = file.map(crate::recent::RecentList::load).unwrap_or_default();
    let projects: Vec<Value> = list
        .entries()
        .iter()
        .take(limit.unwrap_or(usize::MAX))
        .map(|entry| {
            let mut item = json!({"path": entry.path, "name": entry.name(), "last_opened": entry.last_opened, "exists": entry.exists()});
            if let Some(info) = &entry.info {
                item["width"] = json!(info.width);
                item["height"] = json!(info.height);
                item["duration_seconds"] = json!(info.duration_ms as f64 / 1000.0);
                item["size_bytes"] = json!(info.size_bytes);
            }
            item
        })
        .collect();
    json!({"projects": projects, "total": list.entries().len()})
}

fn project_summary(project: &Project, layers: &engine::layer::LayerProject) -> Value {
    let frames = frame_count(project);
    let duration = project.tracks.iter().flat_map(|track| &track.clips).filter_map(Clip::end).max().unwrap_or(Time::ZERO);
    // Clips whose audio filter cannot play: silent, and an export refuses them.
    let audio_filter_problems: Vec<Value> = engine::audio_filter_problems(project, &engine::audio_filters(), false)
        .into_iter()
        .map(|problem| json!({"track": problem.track, "clip": problem.clip, "filter": problem.filter, "reason": problem.reason}))
        .collect();
    json!({"project": layers, "duration": duration, "frames": frames, "audio_filter_problems": audio_filter_problems})
}

fn session_status<H: AgentHost>(host: &mut H) -> Value {
    let mode = host.mode();
    let state = host.state();
    json!({"mode": mode, "project_file": state.project_file(), "dirty": state.is_dirty(), "exporting": state.is_exporting(), "holding": state.is_holding(), "can_undo": state.can_undo(), "can_redo": state.can_redo()})
}

fn undo_or_redo<H: AgentHost>(host: &mut H, expected: u64, undo: bool) -> Result<Value, AgentError> {
    writable(host, expected)?;
    let state = host.state();
    let stepped = if undo { state.agent_undo() } else { state.agent_redo() };
    if stepped {
        Ok(json!({}))
    } else {
        Err(AgentError::new(if undo { "nothing_to_undo" } else { "nothing_to_redo" }, "no step to take"))
    }
}

fn export_json(state: &EditorState, record: &AgentExport) -> Value {
    let mut value = json!({"job": record.job, "out": record.out});
    let progress = state.export_progress();
    let fields = match &record.outcome {
        None => json!({"state": "running", "done": progress.map_or(0, |p| p.done), "total": progress.map_or(0, |p| p.total)}),
        Some(ExportOutcome::Finished(report)) => json!({"state": "finished", "report": report}),
        Some(ExportOutcome::Cancelled) => json!({"state": "cancelled"}),
        Some(ExportOutcome::Failed(message)) => json!({"state": "failed", "message": Language::ENGLISH.text(message)}),
    };
    if let (Value::Object(target), Value::Object(fields)) = (&mut value, fields) {
        target.extend(fields);
    }
    with_empty_slots(value, record)
}

/// `value` with the template slots with no media the export leaves out, and a warning saying so,
/// as the editor's status line says it; unchanged when there are none.
fn with_empty_slots(mut value: Value, record: &AgentExport) -> Value {
    if record.empty_slots.is_empty() {
        return value;
    }
    let warning = Language::ENGLISH.text(&crate::i18n::Message::ExportLeftEmptySlots { count: record.empty_slots.len(), path: record.out.display().to_string() });
    if let Value::Object(target) = &mut value {
        target.insert("warning".to_owned(), json!(warning));
        target.insert("empty_slots".to_owned(), json!(record.empty_slots));
    }
    value
}

fn export_start<H: AgentHost>(host: &mut H, out: &Path, overwrite: bool, codec: Option<String>, encoder: Option<String>) -> Result<Value, AgentError> {
    let encoder = EncoderChoice::parse(codec.as_deref(), encoder.as_deref()).map_err(|e| AgentError::new("invalid_encoder", e))?;
    if host.tasks_busy() {
        return Err(busy(TASKS_BUSY));
    }
    let state = host.state();
    if let Some(reason) = state.agent_busy_reason() {
        return Err(busy(reason));
    }
    if let Some(reason) = export_blocker(state.project()) {
        return Err(AgentError::new("nothing_to_export", Language::ENGLISH.text(&reason)));
    }
    let out = std::path::absolute(out).map_err(|e| AgentError::new("invalid_path", e.to_string()))?;
    if out.exists() && !overwrite {
        return Err(AgentError::new("file_exists", format!("{} exists: pass overwrite to replace it", out.display())));
    }
    host.start_export(out.clone(), encoder, overwrite)?;
    let job = host.state().begin_agent_export(out.clone());
    let record = export_record(host.state(), Some(job))?;
    Ok(with_empty_slots(json!({"job": job, "out": out}), &record))
}

/// The export `job` names, or the last one.
fn export_record(state: &EditorState, job: Option<u64>) -> Result<AgentExport, AgentError> {
    state.agent_export().filter(|record| job.is_none_or(|job| job == record.job)).cloned().ok_or_else(|| AgentError::new("job_not_found", "no such export"))
}

fn frame_capture<H: AgentHost>(host: &mut H, target: CaptureTarget, max_width: u32) -> Result<PendingFrame, AgentError> {
    let state = host.state();
    if state.is_exporting() {
        return Err(busy("an export is running"));
    }
    let revision = state.revision();
    let project = Arc::new(state.project().clone());
    let frame = match target {
        CaptureTarget::Time(time) if time >= Time::ZERO => frame_index(&project, time),
        CaptureTarget::Time(_) => -1,
        CaptureTarget::Frame(frame) => frame,
    };
    let frames = frame_count(&project);
    if frame < 0 || frame >= frames {
        return Err(AgentError { code: "out_of_range".to_owned(), message: format!("the timeline has {frames} frames: nothing at {target:?}"), data: json!({"frames": frames}) });
    }
    let time = frame_time(&project, frame).ok_or_else(|| AgentError::new("out_of_range", "the time of the frame overflows"))?;
    let (width, height) = (project.output.width, project.output.height);
    let rgba = host.capture(project, frame);
    Ok(PendingFrame { rgba, width, height, frame, time, revision, max_width })
}

/// Runs a prepared request against the host's state. `revision` is added to every object it answers.
pub fn execute<H: AgentHost>(host: &mut H, prepared: Prepared) -> Step {
    let Prepared { request, loaded, probe, animation, packages_problem, package_list, template } = prepared;
    // The agent names clips and tracks by layer (see `ClipRef`, `TrackAddr`); the commands work on
    // their places in the flat view.
    let revision = host.state().revision();
    let request = match super::protocol::resolve_request(host.state().project(), revision, request) {
        Ok(request) => request,
        Err(error) => return Step::Done(with_revision(Err(error), host.state().revision())),
    };
    let result = match request {
        AgentRequest::SessionStatus => Ok(session_status(host)),
        AgentRequest::ProjectNew { discard_changes } => replaceable(host, discard_changes).map(|()| {
            let state = host.state();
            state.new_project();
            state.release_project_lock();
            host.project_replaced();
            json!({})
        }),
        AgentRequest::ProjectOpen { path, discard_changes } => project_open(host, &path, discard_changes, loaded),
        AgentRequest::ProjectSave { path, overwrite } => project_save(host, path.as_deref(), overwrite),
        AgentRequest::ProjectGet => {
            let roots = host.paths();
            let state = &*host.state();
            let mut summary = project_summary(state.project(), state.layers());
            add_pack_versions(&mut summary, state.project_file(), roots.package_roots());
            Ok(summary)
        }
        AgentRequest::ProjectRecent { limit } => Ok(recent_projects(host.recent_file().as_deref(), limit)),
        AgentRequest::PackagesList { .. } => Ok(localized_list(package_list, host.state().language().code())),
        AgentRequest::InstalledPacks { kind } => match kind.as_deref().filter(|kind| PackTab::from_code(kind).is_none()) {
            Some(kind) => Err(AgentError::new("invalid_kind", format!("no pack kind {kind}; use one of {}", PackTab::ALL.map(PackTab::code).join(", ")))),
            None => Ok(localized_list(package_list, host.state().language().code())),
        },
        AgentRequest::FontList { filter, limit } => Ok(font_list(&host.state().font_library, filter.as_deref().unwrap_or(""), limit)),
        AgentRequest::ClipAnimationList { filter, limit } => {
            let state = &*host.state();
            Ok(animation_list(&state.clip_animation_library, filter.as_deref().unwrap_or(""), limit, state.language().code()))
        }
        AgentRequest::AudioFilterList { filter, limit } => {
            let state = &*host.state();
            Ok(super::audio_filter::audio_filter_list(&state.audio_filter_library, filter.as_deref().unwrap_or(""), limit, state.language().code()))
        }
        AgentRequest::TextStyleList { kind, filter, limit } => {
            let state = &*host.state();
            super::text::text_style_list(&state.text_style_library, kind.as_deref(), filter.as_deref().unwrap_or(""), limit, state.language().code())
        }
        AgentRequest::AssetList { kind, filter, limit } => asset_list(host.state(), kind.as_deref(), filter.as_deref().unwrap_or(""), limit),
        AgentRequest::SubtitleExport { track, path, overwrite } => subtitle_export(host, track.flat(), path.as_deref(), overwrite),
        AgentRequest::MarkersList => Ok(markers_list(host.state().project())),
        AgentRequest::BeatsDetect { expected_revision, clip, retry } => beats_detect(host, expected_revision, clip, retry),
        AgentRequest::ScenesDetect { expected_revision, clip, markers_only, retry } => scenes_detect(host, expected_revision, clip, markers_only, retry),
        AgentRequest::TrackRun { expected_revision, track_id, from, direction, rotation, mode } => track_run(host, expected_revision, track_id, from, direction, rotation, mode),
        AgentRequest::TrackStatus { job } => track_status(host.state(), job),
        AgentRequest::TrackCancel { job } => {
            let state = host.state();
            if let Some(job) = job.or(state.last_track_job) {
                state.tracking.cancel(job);
            }
            track_status(state, job)
        }
        AgentRequest::CensorFaces { expected_revision, clip, shape, feather, mode } => censor_faces(host, expected_revision, clip, shape, feather, mode),
        AgentRequest::CensorFacesStatus { job } => censor_faces_status(host.state(), job),
        AgentRequest::CensorFacesCancel { job } => {
            let state = host.state();
            if let Some(job) = job.or(state.faces.last_job) {
                state.faces.cancel(job);
            }
            censor_faces_status(state, job)
        }
        AgentRequest::Edit { expected_revision, edit } => match packages_problem {
            Some(error) => Err(error),
            None => writable(host, expected_revision).and_then(|()| run_edit(host.state(), edit, probe, animation)),
        },
        AgentRequest::Undo { expected_revision } => undo_or_redo(host, expected_revision, true),
        AgentRequest::Redo { expected_revision } => undo_or_redo(host, expected_revision, false),
        // The MCP server answers these without the editor, see `super::previews::PreviewService`.
        AgentRequest::TransitionPreview { .. } | AgentRequest::AssetPreview { .. } => Err(AgentError::new("unsupported", "previews are made by the MCP server, not by the editor")),
        AgentRequest::FrameCapture { target, max_width } => match frame_capture(host, target, max_width) {
            Ok(frame) => return Step::Frame(frame),
            Err(error) => Err(error),
        },
        AgentRequest::ExportStart { out, overwrite, codec, encoder } => export_start(host, &out, overwrite, codec, encoder),
        AgentRequest::ExportStatus { job } => {
            let state = host.state();
            export_record(state, job).map(|record| export_json(state, &record))
        }
        AgentRequest::TemplateList | AgentRequest::TemplateApply { .. } => super::template::execute(host, &request, template),
        AgentRequest::TemplateSave { .. } => match super::template::save(host, &request) {
            Ok(pending) => return Step::Template(pending),
            Err(error) => Err(error),
        },
        AgentRequest::ExportCancel { job } => match export_record(host.state(), job) {
            Ok(record) => {
                if record.outcome.is_none() {
                    host.cancel_export();
                }
                Ok(export_json(host.state(), &record))
            }
            Err(error) => Err(error),
        },
    };
    let result = result.map(|mut value| {
        super::protocol::to_layer_addresses(host.state().project(), &mut value);
        value
    });
    Step::Done(with_revision(result, host.state().revision()))
}

fn with_revision(result: AgentResult, revision: u64) -> AgentResult {
    result.map(|mut value| {
        if let Value::Object(object) = &mut value {
            object.insert("revision".to_owned(), json!(revision));
        }
        value
    })
}


/// `sample` with its box taken from its four corners when it has them, for a picture of `aspect`
/// (a box given beside corners is ignored).
fn with_quad_box(sample: engine::TrackSample, aspect: f64) -> engine::TrackSample {
    match sample.quad {
        Some(quad) => engine::TrackSample::from_quad(sample.source_time, quad, aspect, sample.confidence, sample.manual),
        None => sample,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    struct FakeHost {
        state: EditorState,
        mode: &'static str,
        busy: bool,
        running_out: Option<PathBuf>,
        started: Vec<PathBuf>,
        /// The paths pictures decode with, when they differ from the project's (a proxy).
        decode: Option<Arc<ProjectPaths>>,
    }

    impl FakeHost {
        fn new(mode: &'static str) -> Self {
            Self { state: EditorState::default(), mode, busy: false, running_out: None, started: Vec::new(), decode: None }
        }

        fn run(&mut self, request: AgentRequest) -> AgentResult {
            match execute(self, prepare(request, &[])) {
                Step::Done(result) => result,
                Step::Frame(_) => panic!("no capture in these tests"),
                Step::Template(template) => template.finish(),
            }
        }
    }

    impl AgentHost for FakeHost {
        fn mode(&self) -> &'static str {
            self.mode
        }

        fn state(&mut self) -> &mut EditorState {
            &mut self.state
        }

        fn capture(&mut self, _project: Arc<Project>, _frame: i64) -> Receiver<Result<Vec<u8>, AgentError>> {
            channel().1
        }

        fn start_export(&mut self, out: PathBuf, _encoder: EncoderChoice, _overwrite: bool) -> Result<(), AgentError> {
            self.started.push(out);
            Ok(())
        }

        fn cancel_export(&mut self) {}

        fn tasks_busy(&self) -> bool {
            self.busy
        }

        fn paths(&self) -> Arc<ProjectPaths> {
            Arc::new(ProjectPaths::new(Path::new("unsaved.json"), Vec::new()))
        }

        fn decode_paths(&self) -> Arc<ProjectPaths> {
            self.decode.clone().unwrap_or_else(|| self.paths())
        }

        fn export_out(&self) -> Option<PathBuf> {
            self.running_out.clone()
        }
    }

    fn code(result: AgentResult) -> String {
        result.expect_err("must be refused").code
    }

    #[test]
    fn project_recent_lists_the_history_newest_first_with_what_is_known() {
        let folder = std::env::temp_dir().join(format!("gpufx-agent-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("recent.json");
        let here = folder.join("here.json.gpufxproj");
        std::fs::write(&here, "{}").unwrap();
        let info = crate::recent::ProjectInfo { width: 1080, height: 1920, duration_ms: 2500, size_bytes: 77 };
        crate::recent::record(&file, &folder.join("gone.json.gpufxproj"), 1, None).unwrap();
        crate::recent::record(&file, &here, 2, Some(info)).unwrap();
        let all = recent_projects(Some(&file), None);
        assert_eq!(all["total"], 2);
        let first = &all["projects"][0];
        assert_eq!((first["name"].as_str(), first["exists"].as_bool(), first["last_opened"].as_u64()), (Some("here"), Some(true), Some(2)));
        assert_eq!((first["width"].as_u64(), first["duration_seconds"].as_f64(), first["size_bytes"].as_u64()), (Some(1080), Some(2.5), Some(77)));
        let second = &all["projects"][1];
        assert_eq!(second["exists"], false);
        assert!(second.get("width").is_none(), "nothing known, nothing said: {second}");
        let one = recent_projects(Some(&file), Some(1));
        assert_eq!((one["projects"].as_array().unwrap().len(), one["total"].as_u64()), (1, Some(2)));
        assert_eq!(recent_projects(None, None), json!({"projects": [], "total": 0}));
        let tool = crate::mcp::tools::all_tools().into_iter().find(|tool| tool.name == "project_recent").unwrap();
        assert!(matches!(tool.request(json!({"limit": 3})), Ok(AgentRequest::ProjectRecent { limit: Some(3) })));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn markers_are_added_moved_listed_and_removed_as_undo_steps() {
        let mut host = FakeHost::new("file");
        let revision = |host: &mut FakeHost| host.state.revision();
        let add = |at: i64, label: Option<&str>| AgentEdit::MarkerAdd { at: Time::from_ticks(at), label: label.map(str::to_owned), color: None };
        let now = revision(&mut host);
        let first = host.run(AgentRequest::Edit { expected_revision: now, edit: add(90_000, Some("Drop")) }).expect("add");
        assert_eq!(first["marker"], 0);
        let now = revision(&mut host);
        let second = host.run(AgentRequest::Edit { expected_revision: now, edit: add(45_000, None) }).expect("add");
        assert_eq!(second["marker"], 0, "sorted by time");
        let now = revision(&mut host);
        let moved = host.run(AgentRequest::Edit { expected_revision: now, edit: AgentEdit::MarkerMove { marker: 0, at: Time::from_ticks(180_000) } }).expect("move");
        assert_eq!(moved["marker"], 1);
        let listed = host.run(AgentRequest::MarkersList).expect("list");
        assert_eq!(listed["markers"][0]["label"], "Drop");
        assert_eq!(listed["markers"][1]["at"], 180_000);
        assert_eq!(listed["beats"], json!([]));
        let now = revision(&mut host);
        assert_eq!(code(host.run(AgentRequest::Edit { expected_revision: now, edit: add(-1, None) })), "out_of_range");
        assert_eq!(code(host.run(AgentRequest::Edit { expected_revision: now, edit: AgentEdit::MarkerRemove { marker: 5 } })), "marker_not_found");
        host.run(AgentRequest::Edit { expected_revision: now, edit: AgentEdit::MarkerRemove { marker: 0 } }).expect("remove");
        assert_eq!(host.state.project().markers.len(), 1);
        let now = revision(&mut host);
        host.run(AgentRequest::Undo { expected_revision: now }).expect("undo");
        assert_eq!(host.state.project().markers.len(), 2);
    }

    #[test]
    fn a_tracker_run_reads_the_file_the_preview_decodes() {
        let mut host = FakeHost::new("file");
        host.decode = Some(Arc::new(ProjectPaths::new(Path::new("Z:/gpufx-preview-decodes/unsaved.json"), Vec::new())));
        let mut project = host.state.project().clone();
        let sample = engine::TrackSample { source_time: Time::ZERO, cx: 0.5, cy: 0.5, w: 0.2, h: 0.2, angle: 0.0, confidence: 1.0, manual: true, quad: None };
        project.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 1, media_path: "missing.mp4".into(), aspect: 16.0 / 9.0, samples: vec![sample] });
        host.state.replace_project(project.layered(), None);
        let now = host.state.revision();
        let answer = host.run(AgentRequest::TrackRun { expected_revision: now, track_id: 1, from: None, direction: Some("forward".into()), rotation: Some(false), mode: None }).expect("an answer");
        assert_eq!(answer["state"], "failed", "{answer}");
        let message = answer["message"].as_str().unwrap_or_default();
        assert!(message.contains("gpufx-preview-decodes"), "opened through the decode paths: {message}");
        let now = host.state.revision();
        let refused = host.run(AgentRequest::TrackRun { expected_revision: now, track_id: 1, from: None, direction: None, rotation: None, mode: Some("slow".into()) });
        assert_eq!(code(refused), "invalid_params", "an unknown tracker mode");
    }

    /// Writes eight seconds of stereo 16-bit clicks at 120 BPM as a WAV file.
    fn click_wav(path: &Path) {
        let rate = 48_000_u32;
        let frames = rate as usize * 8;
        let mut samples = vec![0_i16; frames];
        for click in 0..15 {
            let first = click * rate as usize / 2 + rate as usize / 10;
            for n in 0..720 {
                let time = n as f64 / f64::from(rate);
                samples[first + n] = (20_000.0 * (-time / 0.004).exp() * (std::f64::consts::TAU * 1500.0 * time).sin()) as i16;
            }
        }
        let data = (frames * 4) as u32;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&[1, 0, 2, 0]);
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&[4, 0, 16, 0]);
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn in_live_mode_beats_detect_runs_in_the_background_until_a_call_finds_it_done() {
        let folder = std::env::temp_dir().join(format!("gpufx-live-beats-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("clicks.wav");
        click_wav(&path);
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Audio);
        let project = engine::add_clip(host.state.project(), 0, new_clip(&path.to_string_lossy(), Time::ZERO, Time::from_ticks(8 * 90_000))).unwrap();
        host.state.replace_project(project.layered(), None);
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let first = host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: false }).expect("started");
        assert_eq!(first["state"], "running", "{first}");
        assert!(host.state.project().beats.is_empty(), "no edit while it runs");
        let started = std::time::Instant::now();
        let done = loop {
            let answer = host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: false }).expect("polled");
            if answer["state"] == "done" {
                break answer;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(60), "detection hangs");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!((done["tempo"].as_f64().unwrap() - 120.0).abs() < 1.0, "{done}");
        assert!(host.state.project().clip_beats(&host.state.project().tracks[0].clips[0]).is_some());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn in_live_mode_a_failed_detection_is_reported_and_not_run_again() {
        let folder = std::env::temp_dir().join(format!("gpufx-live-beats-fail-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // Not a sound file: probing it fails.
        let path = folder.join("broken.wav");
        std::fs::write(&path, b"not a wave file").unwrap();
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Audio);
        let project = engine::add_clip(host.state.project(), 0, new_clip(&path.to_string_lossy(), Time::ZERO, Time::from_ticks(90_000))).unwrap();
        host.state.replace_project(project.layered(), None);
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let started = std::time::Instant::now();
        let failed = loop {
            match host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: false }) {
                Ok(answer) => assert_eq!(answer["state"], "running", "{answer}"),
                Err(error) => break error,
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(30), "the failure is never reported");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(failed.code, "detect_failed", "{failed:?}");
        // A later call reports the same failure without decoding the file again.
        let again = host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: false }).expect_err("still failed");
        assert_eq!(again.code, "detect_failed");
        assert!(!host.state.beats.running(), "no new detection was started");
        assert!(host.state.project().beats.is_empty() && !host.state.can_undo());
        // An explicit retry runs it again.
        let retried = host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: true });
        assert!(retried.as_ref().is_ok_and(|answer| answer["state"] == "running") || retried.as_ref().is_err_and(|error| error.code == "detect_failed"), "{retried:?}");
        assert!(host.state.beats.running() || retried.is_err(), "the retry started a detection");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn in_live_mode_polling_after_done_adds_no_undo_step() {
        let folder = std::env::temp_dir().join(format!("gpufx-live-beats-again-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("clicks.wav");
        click_wav(&path);
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Audio);
        let project = engine::add_clip(host.state.project(), 0, new_clip(&path.to_string_lossy(), Time::ZERO, Time::from_ticks(8 * 90_000))).unwrap();
        host.state.replace_project(project.layered(), None);
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let started = std::time::Instant::now();
        while host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: false }).expect("polled")["state"] != "done" {
            assert!(started.elapsed() < std::time::Duration::from_secs(60), "detection hangs");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let revision = host.state.revision();
        for _ in 0..3 {
            let answer = host.run(AgentRequest::BeatsDetect { expected_revision: host.state.revision(), clip, retry: false }).expect("again");
            assert_eq!(answer["state"], "done");
        }
        assert_eq!(host.state.revision(), revision, "a repeated call changes nothing");
        host.state.undo();
        assert!(!host.state.can_undo(), "one undo step for the beats");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn beats_are_listed_in_timeline_time_and_cleared() {
        let mut host = FakeHost::new("file");
        host.state.add_track(TrackKind::Audio);
        let mut clip = new_clip("C:/media/song.mp3", Time::from_ticks(450_000), Time::from_ticks(180_000));
        clip.source_in = Time::from_ticks(90_000);
        let mut project = engine::add_clip(host.state.project(), 0, clip).unwrap();
        project.beats.insert("C:/media/song.mp3".into(), std::sync::Arc::new(engine::ClipBeats { tempo: 60.0, beats: (0..5).map(|second| engine::Beat { at: Time::from_ticks(second * 90_000), downbeat: second == 2 }).collect() }));
        host.state.replace_project(project.layered(), None);
        let listed = host.run(AgentRequest::MarkersList).expect("list");
        // The clip plays source 1 to 3 s from 5 s: the beats at source 1 and 2 s.
        assert_eq!(listed["beats"][0]["beats"], json!([{"at": 450_000, "downbeat": false}, {"at": 540_000, "downbeat": true}]));
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let now = host.state.revision();
        host.run(AgentRequest::Edit { expected_revision: now, edit: AgentEdit::ClipBeatsClear { clip } }).expect("clear");
        assert!(host.state.project().beats.is_empty());
        assert_eq!(host.run(AgentRequest::MarkersList).expect("list")["beats"], json!([]));
    }

    fn probed(length: Time) -> MediaProbe {
        MediaProbe { has_video: true, has_audio: false, video_duration: Some(length), audio_duration: None, video_problem: None, audio_problem: None }
    }

    fn added(source_in: Option<Time>, duration: Option<Time>, speed: Option<f64>) -> Result<Clip, AgentError> {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Video);
        added_clip(&state, 0, Path::new("a.mp4"), Time::ZERO, source_in, duration, speed, Some(Ok(probed(Time::from_ticks(9000)))), None)
    }

    #[test]
    fn a_clip_add_keeps_an_asset_source_and_refuses_an_escaping_or_missing_one() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Audio);
        let asset = Path::new("asset:sfx/p/audio/a.flac");
        let audio = MediaProbe { has_video: false, has_audio: true, video_duration: None, audio_duration: Some(Time::from_ticks(9000)), video_problem: None, audio_problem: None };
        let track = state.project().tracks.iter().rposition(|track| track.is_audio()).expect("an audio track was added");
        let clip = added_clip(&state, track, asset, Time::ZERO, None, None, None, Some(Ok(audio)), None).unwrap();
        assert_eq!(clip.source, "asset:sfx/p/audio/a.flac", "no absolute path in the project");
        let escaping = probe(Path::new("asset:sfx/../../secret.flac"), &[]).unwrap_err();
        assert_eq!(escaping.code, "source_not_found");
        let missing = probe(Path::new("asset:sfx/nothing/audio/a.flac"), &[]).unwrap_err();
        assert!(missing.message.contains("nothing") && missing.message.contains("not installed"), "{}", missing.message);
    }

    #[test]
    fn an_animated_sticker_added_without_a_duration_runs_whole_loops_as_a_drop_does() {
        let gif = Path::new(env!("CARGO_MANIFEST_DIR")).join("../d3d12-backend/tests/fixtures/animated_subframes.gif");
        let timing = animation(&gif, &[]).expect("an animated gif");
        assert_eq!(timing, AnimationTiming { loop_ms: 500, loops: 3 });
        assert_eq!(animation(Path::new("a.mp4"), &[]), None, "only a picture is read");
        let mut state = EditorState::default();
        state.add_track(TrackKind::Sticker);
        let track = state.project().tracks.iter().rposition(|track| track.kind == TrackKind::Sticker).expect("a sticker track");
        let add = |duration: Option<Time>, animation: Option<AnimationTiming>| added_clip(&state, track, &gif, Time::ZERO, None, duration, None, Some(Ok(probed(Time::ZERO))), animation).unwrap().duration;
        assert_eq!(add(None, Some(timing)), Time::from_ticks(1500 * 90), "three plays of 500 ms");
        assert_eq!(add(None, Some(AnimationTiming { loop_ms: 600, loops: 0 })), animated_duration(DEFAULT_IMAGE_DURATION, AnimationTiming { loop_ms: 600, loops: 0 }));
        assert_eq!(add(None, None), DEFAULT_IMAGE_DURATION, "a still keeps the default");
        assert_eq!(add(Some(Time::from_ticks(9000)), Some(timing)), Time::from_ticks(9000), "an asked duration wins");
    }

    #[test]
    fn a_sticker_added_by_clip_add_is_placed_as_the_sticker_tab_places_it() {
        let mut state = EditorState::default();
        state.add_track(TrackKind::Sticker);
        let track = state.project().tracks.iter().rposition(|track| track.kind == TrackKind::Sticker).expect("a sticker track");
        let source = "asset:sticker/p/images/a.png";
        let clip = added_clip(&state, track, Path::new(source), Time::ZERO, None, None, None, Some(Ok(probed(Time::ZERO))), None).unwrap();
        assert_eq!(clip.placement, Some(state.default_sticker_placement(source)));
        assert!(clip.placement.is_some_and(|placement| placement.width < 1.0), "not as large as the frame");
    }

    #[test]
    fn the_default_length_of_a_clip_add_follows_its_speed_and_source_in() {
        assert_eq!(added(None, None, None).unwrap().duration, Time::from_ticks(9000));
        assert_eq!(added(None, None, Some(2.0)).unwrap().duration, Time::from_ticks(4500));
        let clip = added(Some(Time::from_ticks(3000)), None, Some(2.0)).unwrap();
        assert_eq!((clip.source_in, clip.duration), (Time::from_ticks(3000), Time::from_ticks(3000)));
    }

    #[test]
    fn an_explicit_duration_may_not_read_past_the_source() {
        // Exactly to the end is fine, at any speed.
        assert_eq!(added(Some(Time::from_ticks(3000)), Some(Time::from_ticks(3000)), Some(2.0)).unwrap().duration, Time::from_ticks(3000));
        assert_eq!(code(added(Some(Time::from_ticks(3000)), Some(Time::from_ticks(3002)), Some(2.0)).map(|_| json!({}))), "out_of_range");
        assert_eq!(code(added(None, Some(Time::from_ticks(9001)), None).map(|_| json!({}))), "out_of_range", "at 1x as well");
    }

    #[test]
    fn a_text_set_with_a_subtitle_style_leaves_a_place_with_keyframes_alone() {
        let mut host = FakeHost::new("live");
        host.state.text_style_library = crate::text_style_library::subtitle_library_for_test(&[]);
        host.state.add_text_at_playhead();
        let key = host.state.selection().expect("the new text is selected");
        host.state.toggle_keyframe(key, KeyframeTarget::Property(engine::ClipProperty::X), 0.2);
        let before = host.state.project().tracks[key.track].clips[key.clip].placement;
        let patch = super::super::protocol::TextPatch { style_id: Some("s/low".to_owned()), ..Default::default() };
        let edit = AgentEdit::TextSet { clip: ClipRef::Flat { track: key.track, clip: key.clip }, patch };
        let revision = host.state.revision();
        host.run(AgentRequest::Edit { expected_revision: revision, edit }).expect("text_set");
        let clip = &host.state.project().tracks[key.track].clips[key.clip];
        assert_eq!(clip.placement, before, "the layout does not overwrite a keyframed place");
        assert_eq!(clip.text.as_ref().map(|text| text.weight), Some(800));
    }

    #[test]
    fn a_subtitle_export_path_must_be_srt_and_absolute_unless_the_project_is_saved() {
        let saved = Path::new("C:/work/edit/p.json");
        let invalid = |result: Result<PathBuf, AgentError>| result.expect_err("refused").code;
        assert_eq!(invalid(subtitle_export_file(None, Path::new("out.srt"))), "invalid_params", "relative with no saved project");
        assert_eq!(invalid(subtitle_export_file(Some(saved), Path::new("out.txt"))), "invalid_params", "not .srt");
        assert_eq!(invalid(subtitle_export_file(Some(saved), Path::new("C:/work/p.json"))), "invalid_params", "the project file itself");
        assert_eq!(subtitle_export_file(Some(saved), Path::new("subs/out.SRT")).unwrap(), Path::new("C:/work/edit").join("subs/out.SRT"));
        let absolute = std::env::temp_dir().join("out.srt");
        assert_eq!(subtitle_export_file(None, &absolute).unwrap(), absolute);

        let mut host = FakeHost::new("live");
        let (clips, _) = host.state.subtitle_clips("1\n00:00:01,000 --> 00:00:02,000\nOne\n", None);
        host.state.add_agent_subtitle_layer(engine::SubtitleTrack { style: None }, clips, &crate::subtitle_track::DEFAULT_SUBTITLE_LAYOUT).unwrap();
        assert_eq!(code(host.run(AgentRequest::SubtitleExport { track: TrackAddr::Flat(0), path: Some(PathBuf::from("out.srt")), overwrite: false })), "invalid_params");
    }

    #[test]
    fn a_package_list_read_before_the_language_is_known_keeps_only_the_translation_of_the_editor() {
        let translations = crate::i18n::pack::PackTranslations::from_files([
            ("vi".to_owned(), r#"{"name": "Tuyết rơi", "params": {"amount": {"label": "Lượng"}}}"#.to_owned()),
            ("fr".to_owned(), r#"{"params": {"amount": {"description": "Quantité"}}}"#.to_owned()),
        ]);
        let entry = PackageEntry { tags: Vec::new(), i18n: translations.pack(), param_i18n: translations.params(), package: "packages/gpufx/a/snow".into(), name: "Snow".into(), description: String::new(), kind: PackageKind::Effect, params: Vec::new(), hidden: false };
        let pending = json!({"effects": [entry_json(&&entry)]});
        assert_eq!(pending["effects"][0][PENDING_TRANSLATIONS]["fr"], json!({"language": "fr", "params": {"amount": {"description": "Quantité"}}}), "a language with only parameters is kept");
        let vietnamese = localized_list(Some(pending.clone()), "vi");
        assert_eq!(vietnamese["effects"][0]["translation"], json!({"language": "vi", "name": "Tuyết rơi", "params": {"amount": {"label": "Lượng"}}}));
        assert_eq!(vietnamese["effects"][0]["name"], "Snow");
        assert!(vietnamese["effects"][0].get(PENDING_TRANSLATIONS).is_none());
        for code in ["en", "de"] {
            let list = localized_list(Some(pending.clone()), code);
            assert!(list["effects"][0].get("translation").is_none() && list["effects"][0].get(PENDING_TRANSLATIONS).is_none(), "{code}: {list}");
        }
    }

    #[test]
    fn asset_list_names_sounds_and_stickers_by_type_and_filter() {
        use crate::asset_install::AudioPackKind;
        use crate::audio_library::{LibraryPack, LibrarySound};
        use crate::sticker_library::{LibrarySticker, StickerPack};
        let mut host = FakeHost::new("live");
        let sound = |name: &str| LibrarySound { i18n: Default::default(), source: format!("asset:music/m/{name}.mp3"), name: name.to_owned(), duration: None, tags: vec!["happy".to_owned()], category: String::new(), looped: false, description: String::new() };
        host.state.audio_library.packs.push(LibraryPack { collection: Default::default(), i18n: Default::default(), kind: AudioPackKind::Music, id: "m".to_owned(), name: "M".to_owned(), version: "1".to_owned(), sounds: vec![sound("Kids Fun"), sound("Calm")] });
        host.state.audio_library.loaded = true;
        host.state.sticker_library.packs.push(StickerPack { collection: Default::default(), i18n: Default::default(), id: "s".to_owned(), name: "S".to_owned(), stickers: vec![LibrarySticker { i18n: Default::default(), source: "asset:sticker/s/star.png".to_owned(), name: "Star".to_owned(), tags: vec!["happy".to_owned()], category: String::new(), size: Some((64, 64)), animation: None }] });
        host.state.sticker_library.loaded = true;
        let sources = |result: AgentResult| result.expect("list")["items"].as_array().unwrap().iter().map(|item| item["source"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(sources(host.run(AgentRequest::AssetList { kind: None, filter: Some("happy".to_owned()), limit: None })).len(), 3);
        assert_eq!(sources(host.run(AgentRequest::AssetList { kind: None, filter: Some("happy".to_owned()), limit: Some(2) })).len(), 2);
        assert_eq!(sources(host.run(AgentRequest::AssetList { kind: Some("sticker".to_owned()), filter: None, limit: None })), ["asset:sticker/s/star.png"]);
        assert_eq!(sources(host.run(AgentRequest::AssetList { kind: Some("music".to_owned()), filter: Some("kids".to_owned()), limit: None })), ["asset:music/m/Kids Fun.mp3"]);
        assert!(sources(host.run(AgentRequest::AssetList { kind: Some("sfx".to_owned()), filter: None, limit: None })).is_empty());
        // A translated pack is found by its translation and, in a language it brings, lists it too.
        let translations = crate::i18n::pack::PackTranslations::from_files([("vi".to_owned(), r#"{"name": "Nhãn dán", "items": {"star": {"name": "Ngôi sao", "tags": ["vui"]}}}"#.to_owned())]);
        host.state.sticker_library.packs[0].i18n = translations.pack();
        host.state.sticker_library.packs[0].stickers[0].i18n = translations.item("star");
        let star = |host: &mut FakeHost, filter: &str| host.run(AgentRequest::AssetList { kind: Some("sticker".to_owned()), filter: Some(filter.to_owned()), limit: None }).expect("list")["items"].clone();
        let english = star(&mut host, "ngoi sao");
        assert_eq!(english[0]["name"], "Star", "the English name stays");
        assert!(english[0].get("translation").is_none(), "no translation while the editor is in English");
        assert_eq!(star(&mut host, "nhan dan").as_array().unwrap().len(), 1, "the pack's translated name is matched");
        host.state.set_language(Language::from_code("vi").unwrap());
        let vietnamese = star(&mut host, "star");
        assert_eq!(vietnamese[0]["translation"], json!({"language": "vi", "name": "Ngôi sao", "tags": ["vui"]}));
        host.state.set_language(Language::ENGLISH);
        // Without a filter the packs come in name order, as in the editor, not in load order.
        host.state.audio_library.packs.push(LibraryPack { collection: Default::default(), i18n: Default::default(), kind: AudioPackKind::Music, id: "a".to_owned(), name: "A".to_owned(), version: "1".to_owned(), sounds: vec![LibrarySound { i18n: Default::default(), source: "asset:music/a/x.mp3".to_owned(), ..sound("x") }] });
        assert_eq!(sources(host.run(AgentRequest::AssetList { kind: Some("music".to_owned()), filter: None, limit: None }))[0], "asset:music/a/x.mp3");
        assert_eq!(code(host.run(AgentRequest::AssetList { kind: Some("video".to_owned()), filter: None, limit: None })), "invalid_params");
    }

    #[test]
    fn project_set_output_changes_the_frame_in_one_undo_step() {
        let mut host = FakeHost::new("live");
        let before = host.state.project().output.clone();
        let revision = host.state.revision();
        let edit = AgentEdit::ProjectSetOutput { width: Some(1081), height: Some(1920), frame_rate: Some(engine::FrameRate { num: 48000, den: 2002 }) };
        let result = host.run(AgentRequest::Edit { expected_revision: revision, edit }).expect("set output");
        assert_eq!(result["output"], json!({"width": 1080, "height": 1920, "frame_rate": {"num": 24000, "den": 1001}}));
        let output = &host.state.project().output;
        assert_eq!((output.width, output.height, output.frame_rate), (1080, 1920, engine::FrameRate::NTSC_FILM));
        let revision = host.state.revision();
        host.run(AgentRequest::Undo { expected_revision: revision }).expect("undo");
        assert_eq!(host.state.project().output, before);
    }

    #[test]
    fn project_set_output_keeps_what_is_not_given_and_refuses_bad_values() {
        let mut host = FakeHost::new("live");
        let before = host.state.project().output.clone();
        let mut set = |width, height, frame_rate: Option<(u32, u32)>| {
            let revision = host.state.revision();
            let edit = AgentEdit::ProjectSetOutput { width, height, frame_rate: frame_rate.map(|(num, den)| engine::FrameRate { num, den }) };
            host.run(AgentRequest::Edit { expected_revision: revision, edit })
        };
        assert_eq!(code(set(None, None, None)), "invalid_params");
        assert_eq!(code(set(Some(0), None, None)), "out_of_range");
        assert_eq!(code(set(None, Some(MAX_OUTPUT_SIDE + 2), None)), "out_of_range");
        assert_eq!(code(set(None, None, Some((90, 1)))), "out_of_range");
        assert_eq!(code(set(None, None, Some((30, 0)))), "out_of_range");
        assert_eq!(code(set(None, None, Some((1, 2)))), "out_of_range");
        set(None, Some(720), None).expect("height alone");
        let output = &host.state.project().output;
        assert_eq!((output.width, output.height, output.frame_rate), (before.width, 720, before.frame_rate));
    }

    #[test]
    fn an_agent_adds_a_censor_region_that_follows_a_track_entered_by_hand() {
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.mp4"));
        let edit = |host: &mut FakeHost, edit: AgentEdit| {
            let revision = host.state.revision();
            host.run(AgentRequest::Edit { expected_revision: revision, edit })
        };
        let censor = engine::CensorContent { mode: engine::CensorMode::Pixelate { block: 20.0 }, ..Default::default() };
        let added = edit(&mut host, AgentEdit::CensorAdd { parent: None, track: None, start: Time::ZERO, duration: Time::from_ticks(90_000), placement: None, censor }).expect("censor");
        let censor_clip: ClipRef = serde_json::from_value(added["clip"].clone()).unwrap();
        let censor_track = host.state.project().tracks.iter().position(|track| track.clips.iter().any(Clip::is_censor)).expect("a censor track");
        assert_eq!(host.state.project().tracks[censor_track].kind, TrackKind::Sticker);
        assert!(host.state.project().tracks[censor_track].clips[0].placement.is_some(), "placed in the middle");

        let video = ClipRef::Flat { track: 0, clip: 0 };
        let sample = |at: i64, cx: f64| engine::TrackSample { source_time: Time::from_ticks(at), cx, cy: 0.5, w: 0.1, h: 0.1, angle: 0.0, confidence: 1.0, manual: true, quad: None };
        assert_eq!(code(edit(&mut host, AgentEdit::TrackSetSample { track_id: None, clip: None, sample: sample(0, 0.2) })), "invalid_params");
        let started = edit(&mut host, AgentEdit::TrackSetSample { track_id: None, clip: Some(video), sample: sample(0, 0.2) }).expect("new track");
        let id = started["track_id"].as_u64().unwrap() as u32;
        edit(&mut host, AgentEdit::TrackSetSample { track_id: Some(id), clip: None, sample: sample(90_000, 0.6) }).expect("second sample");
        assert_eq!(host.state.project().motion_tracks[0].samples.len(), 2);
        assert_eq!(code(edit(&mut host, AgentEdit::TrackSetSample { track_id: Some(id + 5), clip: None, sample: sample(0, 0.2) })), "motion_track_not_found");

        let follow = |track_id| AgentEdit::ClipFollowSet { clip: censor_clip, track_id, reference: video, at: None, follow_scale: false, follow_distance_scale: false, follow_rotation: false, smooth: 0.0, perspective: false };
        assert_eq!(code(edit(&mut host, follow(id + 5))), "invalid_project");
        edit(&mut host, follow(id)).expect("follow");
        let followed = host.state.project().tracks[censor_track].clips[0].follow.expect("set");
        assert_eq!((followed.ref_track, followed.ref_clip, followed.link.anchor_source_time), (0, 0, Time::ZERO));
        edit(&mut host, AgentEdit::ClipFollowClear { clip: censor_clip }).expect("clear");
        assert!(host.state.project().tracks[censor_track].clips[0].follow.is_none());

        let lock = |track_id, zoom| AgentEdit::ClipLockSet { clip: video, track_id, at: Some(Time::from_ticks(45_000)), lock_scale: true, lock_rotation: false, zoom, smooth: 0.0, perspective: false };
        assert_eq!(code(edit(&mut host, lock(id + 5, None))), "invalid_project");
        assert_eq!(code(edit(&mut host, lock(id, Some(50.0)))), "invalid_project");
        edit(&mut host, lock(id, Some(1.5))).expect("lock");
        let locked = host.state.project().tracks[0].clips[0].lock.expect("set");
        assert_eq!((locked.link.track_id, locked.link.anchor_source_time, locked.link.follow_scale, locked.zoom), (id, Time::from_ticks(45_000), true, 1.5));
        edit(&mut host, AgentEdit::ClipLockClear { clip: video }).expect("clear lock");
        assert!(host.state.project().tracks[0].clips[0].lock.is_none());

        // A lock in perspective needs four corners, and is not baked.
        let flat = |id| AgentEdit::ClipLockSet { clip: video, track_id: id, at: None, lock_scale: false, lock_rotation: false, zoom: None, smooth: 0.0, perspective: true };
        assert_eq!(code(edit(&mut host, flat(id))), "invalid_project");
        let quad = engine::TrackSample { quad: Some([[0.2, 0.3], [0.4, 0.3], [0.4, 0.6], [0.2, 0.6]]), ..sample(0, 0.3) };
        edit(&mut host, AgentEdit::TrackSetSample { track_id: Some(id), clip: None, sample: quad }).expect("four corners");
        edit(&mut host, flat(id)).expect("lock in perspective");
        assert!(host.state.project().tracks[0].clips[0].lock.expect("set").perspective);
        assert_eq!(code(edit(&mut host, AgentEdit::TrackBakeKeyframes { clip: video })), "bake_perspective");
    }

    #[test]
    fn a_speed_out_of_range_is_out_of_range() {
        assert_eq!(code(added(None, None, Some(20.0)).map(|_| json!({}))), "out_of_range");
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.mp4"));
        let revision = host.state.revision();
        let edit = AgentEdit::ClipSetSpeed { clip: ClipRef::Flat { track: 0, clip: 0 }, speed: 0.01 };
        assert_eq!(code(host.run(AgentRequest::Edit { expected_revision: revision, edit })), "out_of_range");
    }

    #[test]
    fn an_agent_sets_the_matte_of_a_video_clip_but_not_of_an_audio_clip() {
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.mp4"));
        let set = |host: &mut FakeHost, edit: AgentEdit| {
            let revision = host.state.revision();
            host.run(AgentRequest::Edit { expected_revision: revision, edit })
        };
        let matte = |track| AgentEdit::ClipSetMatte { clip: ClipRef::Flat { track, clip: 0 }, model: Some(engine::MatteModel::Fast), threshold: None, feather: Some(3.0), edge: None, invert: None, temporal: None };
        set(&mut host, matte(0)).expect("video clip");
        assert_eq!(host.state.project().tracks[0].clips[0].matte, engine::ClipMatte { model: engine::MatteModel::Fast, feather: 3.0, ..Default::default() });
        host.state.add_track(TrackKind::Audio);
        let audio = host.state.project().tracks.iter().rposition(|track| track.is_audio()).expect("an audio track");
        assert_eq!(code(set(&mut host, matte(audio))), "no_picture");
    }

    #[test]
    fn an_agent_reads_and_sets_the_plugin_params_of_an_audio_filter_and_bad_values_are_refused() {
        let dir = std::env::temp_dir().join(format!("gpufx-agent-filter-params-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("packages/audio-filter/shock");
        std::fs::create_dir_all(folder.join("wasm")).unwrap();
        std::fs::create_dir_all(folder.join("i18n")).unwrap();
        std::fs::write(folder.join("manifest.json"), crate::audio_filter_install::tests::wasm_manifest("shock")).unwrap();
        std::fs::write(folder.join("LICENSE.txt"), "MIT").unwrap();
        std::fs::write(folder.join("wasm/gain.wasm"), crate::audio_filter_install::tests::gain_module()).unwrap();
        std::fs::write(folder.join("i18n/en.json"), r#"{"params":{"gain":{"label":"Gain"}}}"#).unwrap();
        std::fs::write(folder.join("i18n/vi.json"), r#"{"params":{"gain":{"label":"Độ lợi"}}}"#).unwrap();
        let mut host = FakeHost::new("live");
        host.state.audio_filter_library = crate::audio_filter_library::scan_audio_filter_packs(std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(host.state.audio_filter_library.problems.is_empty(), "{:?}", host.state.audio_filter_library.problems);
        // The list gives the controls, labelled from the pack's language files.
        let list = super::super::audio_filter::audio_filter_list(&host.state.audio_filter_library, "", None, "vi");
        let controls = &list["effects"][1]["controls"];
        assert_eq!(controls, &json!([{"id": "gain", "label": "Độ lợi", "min": 0.0, "max": 4.0, "default": 1.0, "preset": 2.0, "step": 0.1, "unit": null}]));
        let english = super::super::audio_filter::audio_filter_list(&host.state.audio_filter_library, "", None, "fr");
        assert_eq!(english["effects"][1]["controls"][0]["label"], json!("Gain"), "English when the language has none");

        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.mp4"));
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let now = |host: &FakeHost| host.state.project().tracks[0].clips[0].clone();
        let set = |host: &mut FakeHost, edit: AgentEdit| {
            let revision = host.state.revision();
            host.run(AgentRequest::Edit { expected_revision: revision, edit })
        };
        let params = |pairs: &[(&str, f64)]| pairs.iter().map(|(id, value)| (id.to_string(), *value)).collect::<std::collections::BTreeMap<String, f64>>();
        assert_eq!(code(set(&mut host, AgentEdit::ClipSetAudioFilterParams { clip, params: params(&[("gain", 3.0)]) })), "invalid_params", "no audio filter yet");
        set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("shock/inner-voice".to_owned()) }).expect("pack filter");
        set(&mut host, AgentEdit::ClipSetAudioFilterParams { clip, params: params(&[("gain", 3.0)]) }).expect("in range");
        assert_eq!(now(&host).audio_filter_params, params(&[("gain", 3.0)]));
        let summary = host.run(AgentRequest::ProjectGet).expect("project_get");
        assert_eq!(summary["project"]["tracks"][0]["layers"][0]["clips"][0]["audio_filter_params"], json!({"gain": 3.0}));
        // Out of range or unknown: refused with why, nothing clamped or dropped.
        for bad in [params(&[("gain", 9.0)]), params(&[("volume", 1.0)])] {
            let error = set(&mut host, AgentEdit::ClipSetAudioFilterParams { clip, params: bad }).unwrap_err();
            assert_eq!(error.code, "invalid_params", "{error:?}");
            assert_eq!(now(&host).audio_filter_params, params(&[("gain", 3.0)]), "kept");
        }
        // {} goes back to the preset, and another filter clears the values.
        set(&mut host, AgentEdit::ClipSetAudioFilterParams { clip, params: params(&[]) }).expect("reset");
        assert!(now(&host).audio_filter_params.is_empty());
        set(&mut host, AgentEdit::ClipSetAudioFilterParams { clip, params: params(&[("gain", 0.5)]) }).expect("in range");
        set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("robot".to_owned()) }).expect("another filter");
        assert!(now(&host).audio_filter_params.is_empty(), "values belong to the filter they were set for");
    }

    #[test]
    fn an_agent_sets_the_denoise_and_voice_of_a_clip_keeping_what_it_leaves_out() {
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.mp4"));
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let now = |host: &FakeHost| host.state.project().tracks[0].clips[0].clone();
        let set = |host: &mut FakeHost, edit: AgentEdit| {
            let revision = host.state.revision();
            host.run(AgentRequest::Edit { expected_revision: revision, edit })
        };
        set(&mut host, AgentEdit::ClipSetDenoise { clip, mode: Some(engine::DenoiseMode::General), strength: Some(0.6) }).expect("denoise");
        let denoise = engine::ClipDenoise { mode: engine::DenoiseMode::General, strength: 0.6 };
        assert_eq!(now(&host).denoise, denoise);
        // What is left out keeps the clip's value.
        set(&mut host, AgentEdit::ClipSetDenoise { clip, mode: Some(engine::DenoiseMode::Voice), strength: None }).expect("mode only");
        assert_eq!(now(&host).denoise, engine::ClipDenoise { mode: engine::DenoiseMode::Voice, strength: 0.6 });
        set(&mut host, AgentEdit::ClipSetDenoise { clip, mode: None, strength: Some(0.3) }).expect("strength only");
        assert_eq!(now(&host).denoise, engine::ClipDenoise { mode: engine::DenoiseMode::Voice, strength: 0.3 });
        set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("robot".to_owned()) }).expect("audio filter");
        set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: Some(9.0), audio_filter: None }).expect("semitones");
        assert_eq!(now(&host).voice, engine::ClipVoice { semitones: 9.0 });
        assert_eq!(now(&host).audio_filter.as_deref(), Some("robot"));
        // Each is one undo step.
        host.state.undo();
        assert_eq!(now(&host).voice, engine::ClipVoice { semitones: 0.0 });
        assert_eq!(now(&host).audio_filter.as_deref(), Some("robot"));
        // A pack effect is named by its pack and item, installed or not; none removes it.
        set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("avs-filter-mind-inner-voice/inner-voice".to_owned()) }).expect("pack effect");
        assert_eq!(now(&host).audio_filter.as_deref(), Some("avs-filter-mind-inner-voice/inner-voice"));
        set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("none".to_owned()) }).expect("no effect");
        assert_eq!(now(&host).audio_filter, None);
        assert!(set(&mut host, AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("helium".to_owned()) }).is_err(), "an unknown built-in id");
        let loud = AgentEdit::ClipSetDenoise { clip, mode: None, strength: Some(1.5) };
        assert_eq!(code(set(&mut host, loud)), "out_of_range");
        let high = AgentEdit::ClipSetVoice { clip, semitones: Some(13.0), audio_filter: None };
        assert_eq!(code(set(&mut host, high)), "out_of_range");
        let missing = AgentEdit::ClipSetVoice { clip: ClipRef::Flat { track: 0, clip: 5 }, semitones: Some(1.0), audio_filter: None };
        assert!(set(&mut host, missing).is_err());
        // The wire form names the values as the project file does.
        let wire = serde_json::to_value(AgentEdit::ClipSetVoice { clip, semitones: None, audio_filter: Some("robot".to_owned()) }).unwrap();
        assert_eq!(wire, json!({"edit": "clip_set_voice", "clip": {"track": 0, "clip": 0}, "semitones": null, "audio_filter": "robot"}));
    }

    #[test]
    fn an_agent_gives_an_image_a_ken_burns_move_in_one_undo_step() {
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.png"));
        host.state.add_clip_from_file(0, Path::new("b.mp4"));
        let set = |host: &mut FakeHost, edit: AgentEdit| {
            let revision = host.state.revision();
            host.run(AgentRequest::Edit { expected_revision: revision, edit })
        };
        let image = ClipRef::Flat { track: 0, clip: 0 };
        let before = host.state.project().clone();
        set(&mut host, AgentEdit::ClipKenBurns { clip: image, preset: engine::KenBurnsPreset::ZoomIn, strength: 0.2, seed: None }).expect("image");
        // Ken Burns moves the content inside the frame of its layer.
        let keys = &host.state.layers().tracks[0].layers[0].clips[0].content.keyframes[&engine::layer::ContentProperty::Zoom];
        assert_eq!(keys.len(), 2);
        assert!((keys[1].value / keys[0].value - 1.2).abs() < 1e-9);
        host.state.undo();
        assert_eq!(host.state.project(), &before);
        let video = AgentEdit::ClipKenBurns { clip: ClipRef::Flat { track: 0, clip: 1 }, preset: engine::KenBurnsPreset::Random, strength: 0.2, seed: Some(3) };
        assert_eq!(code(set(&mut host, video)), "not_image");
        let strong = AgentEdit::ClipKenBurns { clip: image, preset: engine::KenBurnsPreset::PanLeft, strength: 2.0, seed: None };
        assert_eq!(code(set(&mut host, strong)), "out_of_range");
    }

    #[test]
    fn an_agent_sets_and_removes_a_keyframe_and_the_time_is_checked() {
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        host.state.add_clip_from_file(0, Path::new("a.mp4"));
        let clip = ClipRef::Flat { track: 0, clip: 0 };
        let target = KeyframeTarget::Property(engine::ClipProperty::Opacity);
        let revision = host.state.revision();
        let set = AgentEdit::KeyframeSet { clip, target: target.clone(), at: Time::from_ticks(900), value: 0.5, easing: None };
        host.run(AgentRequest::Edit { expected_revision: revision, edit: set }).expect("set");
        assert!(host.state.project().tracks[0].clips[0].motion.has_keyframes(engine::ClipProperty::Opacity));
        let revision = host.state.revision();
        let outside = AgentEdit::KeyframeSet { clip, target: target.clone(), at: Time::from_ticks(i64::MAX / 2), value: 0.5, easing: None };
        assert_eq!(code(host.run(AgentRequest::Edit { expected_revision: revision, edit: outside })), "keyframe_outside_clip");
        let remove = AgentEdit::KeyframeRemove { clip, target, at: Time::from_ticks(900) };
        host.run(AgentRequest::Edit { expected_revision: revision, edit: remove }).expect("remove");
        assert!(!host.state.project().tracks[0].clips[0].motion.has_keyframes(engine::ClipProperty::Opacity));
    }

    #[test]
    fn an_export_that_leaves_template_slots_out_says_which_ones() {
        let mut host = FakeHost::new("file");
        let out = std::path::absolute("slots-out.mp4").unwrap();
        host.state.replace_project(crate::export::tests::project_with_empty_slot().layered(), None);
        let started = host.run(AgentRequest::ExportStart { out: out.clone(), overwrite: true, codec: None, encoder: None }).expect("started");
        let slots = json!([{"index": 3, "label_key": "intro", "layer": 2, "clip": 0, "start": 9000, "duration": 9000}]);
        assert_eq!(started["empty_slots"], slots, "{started}");
        let warning = format!("Exported to {}, leaving out 1 template slot with no media.", out.display());
        assert_eq!(started["warning"], warning.as_str());
        let job = started["job"].as_u64();
        host.state.finish_agent_export(&ExportOutcome::Finished(d3d12_backend::ExportReport { encoder: "libx264".to_owned(), frames: 27, audio_samples: 0, clamped_samples: 0, pcm_sha256: None }));
        let finished = host.run(AgentRequest::ExportStatus { job }).expect("status");
        assert_eq!((finished["state"].as_str(), &finished["empty_slots"], finished["warning"].as_str()), (Some("finished"), &slots, Some(warning.as_str())));

        // Every slot filled: no warning.
        let mut project = crate::export::tests::project_with_empty_slot();
        project.tracks[0].clips[1].source = "b.mp4".into();
        host.state.replace_project(project.layered(), None);
        let started = host.run(AgentRequest::ExportStart { out, overwrite: true, codec: None, encoder: None }).expect("started");
        assert!(started.get("warning").is_none() && started.get("empty_slots").is_none(), "{started}");
    }

    #[test]
    fn export_start_waits_for_a_dialog_or_a_load() {
        let mut host = FakeHost::new("live");
        host.busy = true;
        let result = host.run(AgentRequest::ExportStart { out: PathBuf::from("out.mp4"), overwrite: false, codec: None, encoder: None });
        assert_eq!(code(result), "busy");
        assert!(host.started.is_empty());
    }

    #[test]
    fn export_start_refuses_an_unknown_codec_or_an_encoder_of_another_codec() {
        let mut host = FakeHost::new("live");
        for (codec, encoder) in [("vp9", None), ("hevc", Some("h264_nvenc"))] {
            let result = host.run(AgentRequest::ExportStart { out: PathBuf::from("out.mp4"), overwrite: false, codec: Some(codec.to_owned()), encoder: encoder.map(str::to_owned) });
            assert_eq!(code(result), "invalid_encoder");
        }
        assert!(host.started.is_empty());
    }

    #[test]
    fn edit_undo_and_redo_wait_for_a_dialog_a_prompt_or_a_load() {
        let mut host = FakeHost::new("live");
        host.state.add_track(TrackKind::Video);
        let revision = host.state.revision();
        host.busy = true;
        assert_eq!(code(host.run(AgentRequest::Edit { expected_revision: revision, edit: AgentEdit::AudioTrackAdd })), "busy");
        assert_eq!(code(host.run(AgentRequest::Undo { expected_revision: revision })), "busy");
        assert_eq!(code(host.run(AgentRequest::Redo { expected_revision: revision })), "busy");
        assert_eq!(host.state.project().tracks.len(), 1, "nothing changed");
    }

    #[test]
    fn a_live_window_keeps_unsaved_work_and_the_file_mode_can_discard() {
        let mut live = FakeHost::new("live");
        live.state.add_track(TrackKind::Video);
        assert_eq!(code(live.run(AgentRequest::ProjectNew { discard_changes: true })), "unsaved_changes");
        assert_eq!(live.state.project().tracks.len(), 1, "the user's work stays");
        let mut file = FakeHost::new("file");
        file.state.add_track(TrackKind::Video);
        file.run(AgentRequest::ProjectNew { discard_changes: true }).expect("the file mode keeps discard_changes");
        assert!(file.state.project().tracks.is_empty());
    }

    #[test]
    fn saving_over_the_output_of_the_running_export_is_refused() {
        let dir = std::env::temp_dir().join(format!("gpufx-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.mp4");
        let mut host = FakeHost::new("file");
        host.running_out = Some(out.clone());
        let upper = dir.join("OUT.MP4");
        assert_eq!(code(host.run(AgentRequest::ProjectSave { path: Some(upper), overwrite: true })), "invalid_output");
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
