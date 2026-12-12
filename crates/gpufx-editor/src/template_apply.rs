//! Using a template (see `docs/plans/spec-template-vi.md`, "Dùng template"): its slots, where each
//! one shows on the timeline, which media fits which slot, and the new project made from the
//! template with the media the user gave. No window here; the dialog is
//! [`crate::ui::template_apply`].
//!
//! A slot's media is cut hard to the length of the slot from the start of the file. A video shorter
//! than the slot holds its last frame there, as the decoder holds the last frame past the end of a
//! file. A picture is placed to cover the slot's box (fill), centred on it, and cut to the box
//! ([`engine::Clip::crop`], measured on the clip's own box so it moves with the clip). Keyframes of
//! the slot's place are moved with it, so an animated slot box slides and zooms with its media.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use d3d12_backend::{parse_template_manifest, TemplateManifest};
use engine::{ClipCrop, ClipPlacement, ClipProperty, ClipSlot, PlacedRect, Project, SlotKind, Time, MAX_PLACEMENT_WIDTH};

use crate::asset_install::MANIFEST;
use crate::i18n::pack::PackTranslations;
use crate::template_install::{check_project, PROJECT_FILE};

/// A template read from its installed folder, ready to fill.
#[derive(Debug, Clone)]
pub struct LoadedTemplate {
    pub folder: PathBuf,
    pub manifest: TemplateManifest,
    /// The project, every source absolute in `folder`, made from this template: its
    /// [`Project::template`] is the template's id, so the packs it brings are looked for first.
    pub project: Project,
    pub translations: PackTranslations,
}

impl LoadedTemplate {
    /// The name in language `code`, else the manifest's.
    pub fn name(&self, code: &str) -> String {
        self.translations.pack().name(code, &self.manifest.name).to_owned()
    }

    /// The label of `slot` in language `code`: its translation, else the manifest's English label.
    pub fn label(&self, slot: &ClipSlot, code: &str) -> Option<String> {
        let key = slot.label_key.as_deref()?;
        let english = self.manifest.labels.get(key).map_or(key, String::as_str);
        Some(self.translations.item(key).name(code, english).to_owned())
    }
}

/// Reads the template installed in `folder`: its manifest and its project, the sources of the
/// project made absolute in `folder` and its [`Project::template`] set to the template's id. Package
/// names stay as written: they resolve through [`d3d12_backend::ProjectPaths::with_template`].
pub fn load_template(folder: &Path) -> Result<LoadedTemplate, String> {
    let read = |name: &str| std::fs::read(folder.join(name)).map_err(|e| format!("{}: {e}", folder.join(name).display()));
    let manifest = parse_template_manifest(&read(MANIFEST)?)?;
    let project = check_project(&read(PROJECT_FILE)?).map_err(|e| format!("{e:?}"))?;
    let mut project = crate::project_file::with_absolute_sources(project, &folder.join(PROJECT_FILE));
    project.template = Some(manifest.id.clone());
    Ok(LoadedTemplate { folder: folder.to_path_buf(), manifest, project, translations: PackTranslations::read_folder(folder) })
}

/// One slot of a template, from every clip of its index.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotInfo {
    /// The slot of the first clip of the index.
    pub slot: ClipSlot,
    /// The longest clip of the slot: the most of the media it may show.
    pub duration: Time,
    /// Where the slot shows on the timeline, by start, one range per clip.
    pub spans: Vec<(Time, Time)>,
    /// What the slot holds in the template: the packed music of an audio slot, the text of a text
    /// slot; `None` when it is empty.
    pub preset: Option<SlotFill>,
}

impl SlotInfo {
    /// The first time the slot shows.
    pub fn first_shown(&self) -> Time {
        self.spans.first().map_or(Time::ZERO, |span| span.0)
    }
}

/// The slots of `project`, by index. Only the clips of the top tracks count for the times.
pub fn slots_of(project: &Project) -> Vec<SlotInfo> {
    let mut slots: BTreeMap<u32, SlotInfo> = BTreeMap::new();
    for clip in project.tracks.iter().flat_map(|track| &track.clips) {
        let Some(slot) = &clip.slot else { continue };
        let span = (clip.start, clip.start.saturating_add(clip.duration));
        let preset = match slot.kind {
            SlotKind::Text => clip.text.as_ref().map(|text| SlotFill::Text(text.content.clone())),
            _ if clip.source.is_empty() => None,
            _ => Some(SlotFill::Media(MediaChoice { path: PathBuf::from(&clip.source), facts: MediaFacts::assumed_for(slot.kind) })),
        };
        let info = slots.entry(slot.index).or_insert_with(|| SlotInfo { slot: slot.clone(), duration: Time::ZERO, spans: Vec::new(), preset: preset.clone() });
        info.duration = info.duration.max(clip.duration);
        info.spans.push(span);
        if info.preset.is_none() {
            info.preset = preset;
        }
    }
    let mut slots: Vec<SlotInfo> = slots.into_values().collect();
    for slot in &mut slots {
        slot.spans.sort_by_key(|span| span.0);
    }
    slots
}

/// What a file holds, as far as filling a slot goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaFacts {
    /// A still picture.
    pub image: bool,
    pub has_video: bool,
    pub has_audio: bool,
    /// Width over height of its pictures, when known.
    pub aspect: Option<f64>,
}

impl MediaFacts {
    /// What the media a template already holds for a slot of `kind` is taken to be.
    fn assumed_for(kind: SlotKind) -> MediaFacts {
        MediaFacts { image: kind == SlotKind::Image, has_video: kind != SlotKind::Audio, has_audio: kind == SlotKind::Audio, aspect: None }
    }

    /// Whether a slot of `kind` takes this media.
    pub fn fits(&self, kind: SlotKind) -> bool {
        match kind {
            SlotKind::Video => self.has_video && !self.image,
            SlotKind::Image => self.image,
            SlotKind::Media => self.has_video || self.image,
            SlotKind::Audio => self.has_audio,
            SlotKind::Text => false,
        }
    }
}

/// A file given for a slot.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaChoice {
    pub path: PathBuf,
    pub facts: MediaFacts,
}

/// What a slot is filled with.
#[derive(Debug, Clone, PartialEq)]
pub enum SlotFill {
    Media(MediaChoice),
    /// The text of a text slot.
    Text(String),
}

/// The place that makes a picture of `media_aspect` cover the box of a slot (fill), centred on the
/// box: the box is where the clip rests (`placement`) in the shape the slot was made with
/// (`slot_aspect`, else the frame's). All aspects are width over height.
pub fn fill_placement(placement: Option<ClipPlacement>, slot_aspect: Option<f64>, output_aspect: f64, media_aspect: f64) -> ClipPlacement {
    let area = PlacedRect::of(placement, output_aspect, slot_aspect.unwrap_or(output_aspect));
    // The height in parts of the frame of a picture `width` wide is `width * output / media`.
    let width = area.width.max(area.height * media_aspect / output_aspect).min(MAX_PLACEMENT_WIDTH);
    let height = width * output_aspect / media_aspect;
    ClipPlacement { x: area.x + (area.width - width) / 2.0, y: area.y + (area.height - height) / 2.0, width }
}

/// The box of a slot: where the clip rests (`placement`) in the shape the slot was made with
/// (`slot_aspect`, else the frame's), in parts of the frame.
pub fn slot_box(placement: Option<ClipPlacement>, slot_aspect: Option<f64>, output_aspect: f64) -> PlacedRect {
    PlacedRect::of(placement, output_aspect, slot_aspect.unwrap_or(output_aspect))
}

/// The crop that keeps a filled slot inside its box `area` (in parts of the frame, at the clip's
/// resting place) when its media rests at `placed`: measured on the clip's own box, so the cut
/// moves and scales with the clip's keyframes, motion path, animation and tracking (user decision
/// 2026-12-12, the slot box itself moves). `None` when the media fits the box exactly, or when the
/// box covers the frame and the clip never moves (the frame cuts it already).
pub fn slot_crop(clip: &engine::Clip, area: PlacedRect, placed: PlacedRect) -> Option<ClipCrop> {
    let crop = ClipCrop::of_area(area, placed).filter(|crop| crop.is_valid() && !crop.covers_box())?;
    let motion = &clip.motion;
    let moves = motion.path.is_some() || !clip.animation.is_empty() || clip.follow.is_some() || [ClipProperty::X, ClipProperty::Y, ClipProperty::Width].into_iter().any(|property| motion.has_keyframes(property));
    let covers_frame = area.x <= 0.0 && area.y <= 0.0 && area.x + area.width >= 1.0 && area.y + area.height >= 1.0;
    (moves || !covers_frame).then_some(crop)
}

/// Moves the keyframes of a slot's place from its box `area` to the media that covers it at
/// `placed`: a Width is scaled by how much wider the media is, an X or a Y keeps the media centred
/// on the box as wide as the box is at that keyframe.
fn follow_slot_keyframes(clip: &mut engine::Clip, area: PlacedRect, placed: PlacedRect) {
    if !(area.width > 0.0) {
        return;
    }
    let scale = placed.width / area.width;
    let widths = clip.motion.keyframes.get(&ClipProperty::Width).cloned().unwrap_or_default();
    // How wide the box is at `at`, in parts of the box at rest.
    let width_at = |at: Time| engine::sample_keyframes(&widths, at).map_or(1.0, |width| width / area.width);
    for (property, shift) in [(ClipProperty::X, placed.x - area.x), (ClipProperty::Y, placed.y - area.y)] {
        if let Some(keys) = clip.motion.keyframes.get_mut(&property) {
            for key in keys {
                key.value += shift * width_at(key.at);
            }
        }
    }
    if let Some(keys) = clip.motion.keyframes.get_mut(&ClipProperty::Width) {
        for key in keys {
            key.value *= scale;
        }
    }
}

/// The project made from `template` with `fills` by slot index: a slot given media plays it from
/// the start of the file for the slot's length, placed to fill its box; a text slot given a text
/// shows it; a media slot with no fill is left empty (its packed media dropped). Everything else of
/// the clips stays.
pub fn apply(template: &Project, fills: &BTreeMap<u32, SlotFill>) -> Project {
    let mut project = template.clone();
    let output_aspect = project.output_aspect();
    for clip in project.all_clips_mut() {
        let Some(slot) = clip.slot.clone() else { continue };
        match (slot.kind, fills.get(&slot.index)) {
            (SlotKind::Text, Some(SlotFill::Text(text))) => {
                if let Some(content) = clip.text.as_mut().filter(|_| !text.trim().is_empty()) {
                    content.content = text.clone();
                }
            }
            (SlotKind::Text, _) => {}
            (_, Some(SlotFill::Media(choice))) => {
                clip.source = choice.path.to_string_lossy().into_owned();
                clip.source_in = Time::ZERO;
                if slot.kind != SlotKind::Audio {
                    let aspect = choice.facts.aspect.filter(|aspect| aspect.is_finite() && *aspect > 0.0).or(slot.aspect).unwrap_or(output_aspect);
                    let area = slot_box(clip.placement, slot.aspect, output_aspect);
                    let placement = fill_placement(clip.placement, slot.aspect, output_aspect, aspect);
                    let placed = PlacedRect::of(Some(placement), output_aspect, aspect);
                    follow_slot_keyframes(clip, area, placed);
                    // A crop the template sets itself wins over the box.
                    if clip.crop.is_none() {
                        clip.crop = slot_crop(clip, area, placed);
                    }
                    clip.placement = Some(placement);
                }
            }
            (_, _) => clip.source.clear(),
        }
    }
    project
}

/// The fills `paths` give in turn to the slots of `slots` that are still empty in `fills` and take
/// them, skipping a path that fits no such slot. Returns the paths given no slot.
pub fn fill_in_turn(slots: &[SlotInfo], fills: &mut BTreeMap<u32, SlotFill>, paths: Vec<MediaChoice>) -> Vec<MediaChoice> {
    let mut left = Vec::new();
    for choice in paths {
        let free = slots.iter().find(|slot| slot.slot.kind != SlotKind::Text && !fills.contains_key(&slot.slot.index) && choice.facts.fits(slot.slot.kind));
        match free {
            Some(slot) => {
                fills.insert(slot.slot.index, SlotFill::Media(choice));
            }
            None => left.push(choice),
        }
    }
    left
}

/// The fills a template starts with: the media and texts it already holds.
pub fn preset_fills(slots: &[SlotInfo]) -> BTreeMap<u32, SlotFill> {
    slots.iter().filter_map(|slot| Some((slot.slot.index, slot.preset.clone()?))).collect()
}

/// What a file holds, read from it: a still by its name, else by a probe of its streams.
pub fn probe_choice(path: &Path) -> Result<MediaChoice, String> {
    use crate::visuals::worker::Generator;
    let facts = crate::visuals::backend::FfmpegGenerator.inspect(path)?;
    let image = engine::is_image_source(&path.to_string_lossy());
    let aspect = (facts.has_video && facts.aspect > 0.0).then_some(f64::from(facts.aspect));
    Ok(MediaChoice { path: path.to_path_buf(), facts: MediaFacts { image, has_video: facts.has_video, has_audio: facts.has_audio, aspect } })
}

/// Files read on a thread for the dialog: the slot they were given to (`None`: the empty slots in
/// turn) and what came of each.
#[derive(Debug, Clone)]
pub struct Picked {
    pub slot: Option<u32>,
    pub files: Vec<Result<MediaChoice, (PathBuf, String)>>,
}

/// Counts the states of every session, so a preview frame of one is never taken for another, nor
/// for one of the open project.
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

/// The template dialog's work: the template, what the user gave each slot, and the project that
/// makes. Kept apart from the window so the launcher can open it too.
#[derive(Debug, Clone)]
pub struct TemplateSession {
    pub template: Arc<LoadedTemplate>,
    pub slots: Vec<SlotInfo>,
    pub fills: BTreeMap<u32, SlotFill>,
    /// The slot clicked last.
    pub selected: Option<u32>,
    /// Where the preview stands.
    pub time: Time,
    /// The files given that fit no slot or could not be read, for the dialog to say.
    pub refused: Vec<String>,
    /// Files being read on a thread.
    pub reading: usize,
    revision: u64,
    project: Arc<Project>,
    inbox: Arc<Mutex<Vec<Picked>>>,
}

impl TemplateSession {
    /// Opens the template installed in `folder`, with the media and texts it holds.
    pub fn open(folder: &Path) -> Result<TemplateSession, String> {
        let template = load_template(folder)?;
        let slots = slots_of(&template.project);
        let fills = preset_fills(&slots);
        let project = Arc::new(apply(&template.project, &fills));
        Ok(TemplateSession { template: Arc::new(template), slots, fills, selected: None, time: Time::ZERO, refused: Vec::new(), reading: 0, revision: NEXT_REVISION.fetch_add(1, Ordering::Relaxed), project, inbox: Arc::default() })
    }

    /// The project as filled now, which the preview shows.
    pub fn project(&self) -> &Arc<Project> {
        &self.project
    }

    /// The revision preview requests of this state go out with: the top bit set, so it is never
    /// one of the open project.
    pub fn preview_revision(&self) -> u64 {
        (1 << 63) | self.revision
    }

    /// How long the template lasts.
    pub fn length(&self) -> Time {
        self.project.tracks.iter().flat_map(|track| &track.clips).map(|clip| clip.start.saturating_add(clip.duration)).max().unwrap_or(Time::ZERO)
    }

    fn changed(&mut self) {
        self.project = Arc::new(apply(&self.template.project, &self.fills));
        self.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    }

    /// Makes `index` the selected slot and moves the preview to where it first shows.
    pub fn select(&mut self, index: u32) {
        self.selected = Some(index);
        if let Some(slot) = self.slot(index) {
            self.time = slot.first_shown();
        }
    }

    pub fn slot(&self, index: u32) -> Option<&SlotInfo> {
        self.slots.iter().find(|slot| slot.slot.index == index)
    }

    /// Sets what slot `index` holds; `None` empties it.
    pub fn set_fill(&mut self, index: u32, fill: Option<SlotFill>) {
        match fill {
            Some(fill) => self.fills.insert(index, fill),
            None => self.fills.remove(&index),
        };
        self.changed();
    }

    /// Takes `choice` for slot `index` when it fits, else says why not.
    pub fn give(&mut self, index: u32, choice: MediaChoice) -> Result<(), String> {
        let kind = self.slot(index).map(|slot| slot.slot.kind).ok_or_else(|| format!("no slot {index}"))?;
        if !choice.facts.fits(kind) {
            return Err(choice.path.display().to_string());
        }
        self.set_fill(index, Some(SlotFill::Media(choice)));
        Ok(())
    }

    /// Reads `paths` on a thread, then gives them to slot `slot`, or with `None` to the empty
    /// slots in turn; see [`Self::take_picked`].
    pub fn read_files(&mut self, slot: Option<u32>, paths: Vec<PathBuf>, done: impl Fn() + Send + 'static) {
        if !paths.is_empty() {
            self.choose_and_read(slot, move || paths, done);
        }
    }

    /// [`Self::read_files`] for the paths `choose` gives on the thread, such as from a file dialog.
    pub fn choose_and_read(&mut self, slot: Option<u32>, choose: impl FnOnce() -> Vec<PathBuf> + Send + 'static, done: impl Fn() + Send + 'static) {
        self.reading += 1;
        let inbox = self.inbox.clone();
        std::thread::spawn(move || {
            let files = choose().into_iter().map(|path| probe_choice(&path).map_err(|e| (path, e))).collect();
            inbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Picked { slot, files });
            done();
        });
    }

    /// Takes in the files read since the last call. Returns whether anything changed.
    pub fn take_picked(&mut self) -> bool {
        let picked = std::mem::take(&mut *self.inbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if picked.is_empty() {
            return false;
        }
        for Picked { slot, files } in picked {
            self.reading = self.reading.saturating_sub(1);
            self.take_files(slot, files);
        }
        true
    }

    /// Gives `files` to slot `slot`, or with `None` to the empty slots in turn.
    pub fn take_files(&mut self, slot: Option<u32>, files: Vec<Result<MediaChoice, (PathBuf, String)>>) {
        self.refused.clear();
        let mut good = Vec::new();
        for file in files {
            match file {
                Ok(choice) => good.push(choice),
                Err((path, reason)) => self.refused.push(format!("{}: {reason}", path.display())),
            }
        }
        match slot {
            Some(index) => {
                if let Some(choice) = good.into_iter().next() {
                    if let Err(name) = self.give(index, choice) {
                        self.refused.push(name);
                    }
                }
            }
            None => {
                let mut fills = std::mem::take(&mut self.fills);
                let left = fill_in_turn(&self.slots, &mut fills, good);
                self.fills = fills;
                self.refused.extend(left.into_iter().map(|choice| choice.path.display().to_string()));
                self.changed();
            }
        }
    }

    /// The project to open: the template filled, with every clip where the template put it.
    pub fn make(&self) -> Project {
        apply(&self.template.project, &self.fills)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = r#"{"version":1,"output":{"width":1080,"height":1920,"frame_rate":{"num":30,"den":1}},"tracks":[
        {"clips":[
            {"source":"","start":0,"source_in":0,"duration":180000,"slot":{"index":2,"kind":"video","label_key":"opening"}},
            {"source":"","start":180000,"source_in":90000,"duration":270000,"slot":{"index":1,"kind":"media"},"effects":[{"package":"gpufx/x/y","params":{}}]},
            {"source":"","start":540000,"source_in":0,"duration":90000,"slot":{"index":2,"kind":"video"}}
        ]},
        {"kind":"audio","clips":[{"source":"media/audio/song.mp3","start":0,"source_in":0,"duration":630000,"slot":{"index":3,"kind":"audio"}}]}
    ]}"#;

    fn template() -> Project {
        let project = Project::from_flat_json(PROJECT).unwrap();
        crate::project_file::with_absolute_sources(project, Path::new("C:/tpl/project.json"))
    }

    fn video(path: &str, aspect: f64) -> MediaChoice {
        MediaChoice { path: PathBuf::from(path), facts: MediaFacts { image: false, has_video: true, has_audio: true, aspect: Some(aspect) } }
    }

    fn picture(path: &str, aspect: f64) -> MediaChoice {
        MediaChoice { path: PathBuf::from(path), facts: MediaFacts { image: true, has_video: true, has_audio: false, aspect: Some(aspect) } }
    }

    fn sound(path: &str) -> MediaChoice {
        MediaChoice { path: PathBuf::from(path), facts: MediaFacts { image: false, has_video: false, has_audio: true, aspect: None } }
    }

    #[test]
    fn the_slots_list_every_range_their_clips_show_in() {
        let slots = slots_of(&template());
        assert_eq!(slots.iter().map(|slot| slot.slot.index).collect::<Vec<_>>(), [1, 2, 3]);
        let two = &slots[1];
        assert_eq!(two.spans, [(Time::from_ticks(0), Time::from_ticks(180_000)), (Time::from_ticks(540_000), Time::from_ticks(630_000))]);
        assert_eq!(two.first_shown(), Time::ZERO);
        assert_eq!(two.duration, Time::from_ticks(180_000), "the longest clip");
        assert_eq!(slots[0].first_shown(), Time::from_ticks(180_000));
        assert!(two.preset.is_none());
        let Some(SlotFill::Media(music)) = &slots[2].preset else { panic!("{:?}", slots[2].preset) };
        assert!(music.path.is_absolute() && music.path.ends_with("media/audio/song.mp3"), "the packed music, in the template folder: {music:?}");
    }

    #[test]
    fn media_is_cut_from_the_start_of_the_file_to_the_length_of_the_slot() {
        let template = template();
        let mut fills = preset_fills(&slots_of(&template));
        fills.insert(1, SlotFill::Media(video("D:/me/a.mp4", 1080.0 / 1920.0)));
        let project = apply(&template, &fills);
        let clip = &project.tracks[0].clips[1];
        assert_eq!(clip.source, "D:/me/a.mp4");
        assert_eq!((clip.source_in, clip.start, clip.duration), (Time::ZERO, Time::from_ticks(180_000), Time::from_ticks(270_000)), "from the start of the file, the slot's place and length");
        assert_eq!(clip.effects.len(), 1, "the effects of the slot stay");
        assert!(project.tracks[0].clips[0].is_empty_slot() && project.tracks[0].clips[2].is_empty_slot(), "a slot given nothing stays empty");
        assert!(project.tracks[1].clips[0].source.ends_with("song.mp3"), "the packed music stays");
        // A video shorter than the slot is not shortened or slowed: the decoder holds its last
        // frame for the rest of the slot.
        assert_eq!(clip.speed, 1.0);
        assert!(!clip.freeze);
    }

    #[test]
    fn clips_of_one_index_share_the_media_and_a_cleared_audio_slot_is_empty() {
        let template = template();
        let mut fills = BTreeMap::new();
        fills.insert(2, SlotFill::Media(video("D:/me/b.mp4", 16.0 / 9.0)));
        let project = apply(&template, &fills);
        assert_eq!(project.tracks[0].clips[0].source, "D:/me/b.mp4");
        assert_eq!(project.tracks[0].clips[2].source, "D:/me/b.mp4");
        assert!(project.tracks[1].clips[0].is_empty_slot(), "the music was taken away");
        fills.insert(3, SlotFill::Media(sound("D:/me/song.wav")));
        assert_eq!(apply(&template, &fills).tracks[1].clips[0].source, "D:/me/song.wav");
        assert!(apply(&template, &fills).tracks[1].clips[0].placement.is_none(), "a sound has no place");
    }

    #[test]
    fn a_picture_fills_the_box_of_its_slot() {
        let tall = 1080.0 / 1920.0;
        // A wide video in a tall frame: as tall as the frame, wider than it, centred.
        let wide = fill_placement(None, None, tall, 16.0 / 9.0);
        let rect = PlacedRect::of(Some(wide), tall, 16.0 / 9.0);
        assert!((rect.height - 1.0).abs() < 1e-9 && rect.width > 1.0 && (rect.x + rect.width / 2.0 - 0.5).abs() < 1e-9, "{rect:?}");
        // The same shape as the frame just fills it.
        let same = PlacedRect::of(Some(fill_placement(None, None, tall, tall)), tall, tall);
        assert!(same.fills_frame(1080, 1920), "{same:?}");
        // A square box in the upper half of the frame, a tall picture: as wide as the box.
        let square = Some(ClipPlacement { x: 0.0, y: 0.0, width: 1.0 });
        let placed = fill_placement(square, Some(1.0), tall, 0.5);
        let area = PlacedRect::of(square, tall, 1.0);
        let rect = PlacedRect::of(Some(placed), tall, 0.5);
        assert!((rect.width - area.width).abs() < 1e-9 && rect.height > area.height, "{rect:?} in {area:?}");
        assert!((rect.y + rect.height / 2.0 - (area.y + area.height / 2.0)).abs() < 1e-9, "centred on the box");

        let mut fills = BTreeMap::new();
        fills.insert(1, SlotFill::Media(picture("D:/me/p.png", 16.0 / 9.0)));
        let project = apply(&template(), &fills);
        assert_eq!(project.tracks[0].clips[1].placement, Some(wide));
    }

    #[test]
    fn a_slot_smaller_than_the_frame_is_cut_to_its_box() {
        let tall = 1080.0 / 1920.0;
        let mut template = template();
        let square = ClipPlacement { x: 0.1, y: 0.1, width: 0.5 };
        template.tracks[0].clips[1].placement = Some(square);
        template.tracks[0].clips[1].slot.as_mut().unwrap().aspect = Some(1.0);
        let mut fills = BTreeMap::new();
        fills.insert(1, SlotFill::Media(picture("D:/me/p.png", 16.0 / 9.0)));
        let project = apply(&template, &fills);
        let area = PlacedRect::of(Some(square), tall, 1.0);
        let clip = &project.tracks[0].clips[1];
        let crop = clip.crop.expect("cut to the box");
        let cut = crop.in_frame(PlacedRect::of(clip.placement, tall, 16.0 / 9.0));
        assert!((cut.x - area.x).abs() < 1e-9 && (cut.y - area.y).abs() < 1e-9 && (cut.width - area.width).abs() < 1e-9 && (cut.height - area.height).abs() < 1e-9, "{cut:?} vs {area:?}");
        // A slot covering the frame needs no crop.
        assert!(apply(&self::template(), &fills).tracks[0].clips[1].crop.is_none());
    }

    /// A slot box that slides and grows (X, Y and Width keyframes) keeps its media cut to the box
    /// at every moment, the media centred on it.
    #[test]
    fn an_animated_slot_moves_its_box_with_the_media() {
        let tall = 1080.0 / 1920.0;
        let mut template = template();
        let square = ClipPlacement { x: 0.0, y: 0.0, width: 0.5 };
        let key = |at: i64, value: f64| engine::Keyframe { at: Time::from_ticks(at), value, easing: Default::default() };
        {
            let clip = &mut template.tracks[0].clips[1];
            clip.placement = Some(square);
            clip.slot.as_mut().unwrap().aspect = Some(1.0);
            clip.motion.keyframes.insert(ClipProperty::X, vec![key(0, 0.0), key(90_000, 0.5)]);
            clip.motion.keyframes.insert(ClipProperty::Y, vec![key(0, 0.0), key(90_000, 0.25)]);
            clip.motion.keyframes.insert(ClipProperty::Width, vec![key(0, 0.5), key(90_000, 0.25)]);
        }
        // The box of the empty slot at a moment, from the template's own keyframes.
        let slot_at = |at: i64| engine::ClipTransform { placement: Some(square), x: Some(0.5 * at as f64 / 90_000.0), y: Some(0.25 * at as f64 / 90_000.0), width: Some(0.5 - 0.25 * at as f64 / 90_000.0), ..engine::ClipTransform::still(Some(square)) }.rect(tall, 1.0);
        let mut fills = BTreeMap::new();
        fills.insert(1, SlotFill::Media(picture("D:/me/p.png", 16.0 / 9.0)));
        let project = apply(&template, &fills);
        let clip = &project.tracks[0].clips[1];
        let crop = clip.crop.expect("an animated slot is cut to its box");
        for at in [0, 90_000] {
            let sample = |property| engine::sample_keyframes(&clip.motion.keyframes[&property], Time::from_ticks(at));
            let media = engine::ClipTransform { x: sample(ClipProperty::X), y: sample(ClipProperty::Y), width: sample(ClipProperty::Width), ..engine::ClipTransform::still(clip.placement) }.rect(tall, 16.0 / 9.0);
            let (cut, area) = (crop.in_frame(media), slot_at(at));
            assert!((cut.x - area.x).abs() < 1e-9 && (cut.y - area.y).abs() < 1e-9 && (cut.width - area.width).abs() < 1e-9 && (cut.height - area.height).abs() < 1e-9, "at {at}: {cut:?} vs {area:?}");
            assert!(media.width > area.width - 1e-9 && media.height > area.height - 1e-9, "at {at}: the media covers the box: {media:?} vs {area:?}");
        }
    }

    #[test]
    fn a_slot_takes_only_media_of_its_kind() {
        let clip = video("a.mp4", 1.0).facts;
        let still = picture("a.png", 1.0).facts;
        let song = sound("a.mp3").facts;
        assert!(clip.fits(SlotKind::Video) && !still.fits(SlotKind::Video) && !song.fits(SlotKind::Video));
        assert!(!clip.fits(SlotKind::Image) && still.fits(SlotKind::Image));
        assert!(clip.fits(SlotKind::Media) && still.fits(SlotKind::Media) && !song.fits(SlotKind::Media));
        assert!(song.fits(SlotKind::Audio) && clip.fits(SlotKind::Audio) && !still.fits(SlotKind::Audio), "a video's sound fits an audio slot");
        assert!(!clip.fits(SlotKind::Text));
    }

    #[test]
    fn many_files_fill_the_empty_slots_in_turn() {
        let slots = slots_of(&template());
        let mut fills = preset_fills(&slots);
        let left = fill_in_turn(&slots, &mut fills, vec![sound("s.mp3"), picture("p.png", 1.0), video("v.mp4", 1.0)]);
        assert_eq!(left, [sound("s.mp3")], "the audio slot holds its music already");
        assert_eq!(fills.get(&1), Some(&SlotFill::Media(picture("p.png", 1.0))), "slot 1 takes a picture");
        assert_eq!(fills.get(&2), Some(&SlotFill::Media(video("v.mp4", 1.0))));
    }

    #[test]
    fn a_text_slot_takes_new_words_and_keeps_its_style() {
        let mut project = template();
        project.tracks.push(serde_json::from_str(r#"{"kind":"text","clips":[{"source":"text:","start":0,"source_in":0,"duration":90000,"text":{"content":"Hello","size":0.05},"slot":{"index":4,"kind":"text"}}]}"#).unwrap());
        let slots = slots_of(&project);
        assert_eq!(slots[3].preset, Some(SlotFill::Text("Hello".to_owned())));
        let mut fills = preset_fills(&slots);
        fills.insert(4, SlotFill::Text("Xin chào".to_owned()));
        let made = apply(&project, &fills);
        let text = made.tracks[2].clips[0].text.as_ref().unwrap();
        assert_eq!((text.content.as_str(), text.size), ("Xin chào", 0.05));
        fills.insert(4, SlotFill::Text("  ".to_owned()));
        assert_eq!(apply(&project, &fills).tracks[2].clips[0].text.as_ref().unwrap().content, "Hello", "no text keeps the template's");
    }

    #[test]
    fn a_session_refuses_media_of_another_kind_and_changes_its_preview_revision() {
        let template = template();
        let slots = slots_of(&template);
        let fills = preset_fills(&slots);
        let project = Arc::new(apply(&template, &fills));
        let mut session = TemplateSession { template: Arc::new(LoadedTemplate { folder: PathBuf::from("C:/tpl"), manifest: parse_template_manifest(br#"{"format":1,"type":"template","id":"t","name":"T","version":"1","aspect":"9:16","duration_ms":7000}"#).unwrap(), project: template, translations: PackTranslations::default() }), slots, fills, selected: None, time: Time::ZERO, refused: Vec::new(), reading: 0, revision: 0, project, inbox: Arc::default() };
        let before = session.preview_revision();
        assert!(before >> 63 == 1, "never a revision of the open project");
        assert!(session.give(2, picture("p.png", 1.0)).is_err(), "a video slot");
        assert_eq!(session.preview_revision(), before);
        session.give(2, video("v.mp4", 1.0)).unwrap();
        assert_ne!(session.preview_revision(), before);
        assert_eq!(session.project().tracks[0].clips[2].source, "v.mp4");
        session.select(2);
        assert_eq!((session.selected, session.time), (Some(2), Time::ZERO));
        session.select(1);
        assert_eq!(session.time, Time::from_ticks(180_000), "the preview goes to where the slot first shows");
        session.take_files(None, vec![Ok(sound("s.mp3")), Err((PathBuf::from("bad.mp4"), "broken".to_owned())), Ok(picture("p.png", 1.0))]);
        assert_eq!(session.fills.get(&1), Some(&SlotFill::Media(picture("p.png", 1.0))));
        assert_eq!(session.refused, ["bad.mp4: broken", "s.mp3"]);
        assert_eq!(session.length(), Time::from_ticks(630_000));
        assert_eq!(session.make(), *session.project().as_ref());
    }

    #[test]
    fn a_template_folder_makes_a_project_with_its_sources_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("gpufx-template-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("i18n")).unwrap();
        std::fs::write(dir.join("manifest.json"), r#"{"format":1,"type":"template","id":"t","name":"Vlog","version":"1","aspect":"9:16","duration_ms":7000,"labels":{"opening":"Opening shot"}}"#).unwrap();
        std::fs::write(dir.join("project.json"), engine::Project::from_flat_json(&PROJECT).expect("a flat test project").to_json()).unwrap();
        std::fs::write(dir.join("i18n/vi.json"), r#"{"name":"Nhật ký","items":{"opening":{"name":"Cảnh mở"}}}"#).unwrap();
        let loaded = load_template(&dir).unwrap();
        assert_eq!((loaded.name("vi"), loaded.name("en")), ("Nhật ký".to_owned(), "Vlog".to_owned()));
        let slots = slots_of(&loaded.project);
        assert_eq!(loaded.label(&slots[1].slot, "vi").as_deref(), Some("Cảnh mở"));
        assert_eq!(loaded.label(&slots[1].slot, "en").as_deref(), Some("Opening shot"));
        let made = apply(&loaded.project, &preset_fills(&slots));
        assert_eq!(Path::new(&made.tracks[1].clips[0].source), std::path::absolute(dir.join("media/audio/song.mp3")).unwrap());
        assert!(engine::validate(&made, &engine::validate::AcceptAll).is_empty());
        std::fs::write(dir.join("project.json"), "{}").unwrap();
        assert!(load_template(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
