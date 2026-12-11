//! Saving the open project as a template (see `docs/plans/spec-template-vi.md`, "Tạo template"):
//! which clips become slots, the project with those slots emptied, the pack folder (manifest,
//! project, preview, fixed media under `media/`, the packs it uses under `packages/`), the
//! `<name>.zip.gpufxpack` written through a temporary file, then installed in the user's root. No
//! window here; the dialog is [`crate::ui::template_save`].
//!
//! A slot keeps everything of its clip (place, effects, keyframes, animation, transitions, crop)
//! but its media: a `video`/`image`/`media` slot loses its source, an `audio` slot keeps its media
//! as the default, a `text` slot keeps its words.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use d3d12_backend::{is_asset_source, ProjectPaths, TemplateManifest, TEMPLATE_FORMAT, TEMPLATE_TYPE};
use engine::{ClipKey, ClipSlot, PlacedRect, Project, SlotKind, Time, TrackKind};

use crate::asset_install::MANIFEST;
use crate::package_import::ImportOutcome;
use crate::template_install::{MEDIA_FOLDER, PACKAGES_FOLDER, PROJECT_FILE};

/// The file of the preview a saved template gets.
pub const PREVIEW_FILE: &str = "preview.webp";
/// The longer side of the preview, in pixels.
pub const PREVIEW_SIDE: u32 = 540;
/// What a template pack file ends with.
pub const TEMPLATE_EXTENSION: &str = ".zip.gpufxpack";

/// `path` ending with [`TEMPLATE_EXTENSION`]: a file dialog that filters on `gpufxpack` may give
/// `name.gpufxpack` or `name`.
pub fn with_template_extension(path: PathBuf) -> PathBuf {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if name.to_ascii_lowercase().ends_with(TEMPLATE_EXTENSION) {
        return path;
    }
    let stem = name.strip_suffix(".gpufxpack").or_else(|| name.strip_suffix(".GPUFXPACK")).or_else(|| name.strip_suffix(".zip")).unwrap_or(&name);
    path.with_file_name(format!("{stem}{TEMPLATE_EXTENSION}"))
}

/// A clip the dialog offers as a slot, and what the user made of it.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotChoice {
    pub key: ClipKey,
    pub kind: SlotKind,
    /// Becomes a slot.
    pub marked: bool,
    /// The number shown on the slot; clips of one number share one media.
    pub index: u32,
    /// The English label of the slot; empty for none.
    pub label: String,
}

/// The clips of `project` (its own tracks, not those inside compounds) that can become slots, in
/// timeline order: media clips of video and sticker tracks (`media`), clips of audio tracks
/// (`audio`) and text clips (`text`). Marked at first: a clip that already is a slot (keeping its
/// number, kind and label), and a picture the user brought in (a file, not a pack's `asset:`).
/// Clips playing one file share a number; numbers run from 1 in the order the files first show.
pub fn slot_choices(project: &Project, english_label: impl Fn(&ClipSlot) -> Option<String>) -> Vec<SlotChoice> {
    let mut found: Vec<(Time, SlotChoice, Option<String>)> = Vec::new();
    for (t, track) in project.tracks.iter().enumerate() {
        for (c, clip) in track.clips.iter().enumerate() {
            let key = ClipKey { track: t, clip: c };
            if let Some(slot) = &clip.slot {
                let label = english_label(slot).unwrap_or_default();
                found.push((clip.start, SlotChoice { key, kind: slot.kind, marked: true, index: slot.index, label }, None));
                continue;
            }
            let (kind, marked) = if clip.is_text() {
                (SlotKind::Text, false)
            } else if clip.is_censor() || clip.is_adjustment() || clip.is_compound() || clip.source.is_empty() {
                continue;
            } else if track.kind == TrackKind::Audio {
                (SlotKind::Audio, false)
            } else if matches!(track.kind, TrackKind::Video | TrackKind::Sticker) {
                (SlotKind::Media, !is_asset_source(&clip.source))
            } else {
                continue;
            };
            let shared = (kind != SlotKind::Text).then(|| clip.source.to_lowercase());
            found.push((clip.start, SlotChoice { key, kind, marked, index: 0, label: String::new() }, shared));
        }
    }
    found.sort_by_key(|(start, choice, _)| (*start, choice.key.track, choice.key.clip));
    let mut used: Vec<u32> = found.iter().map(|(_, choice, _)| choice.index).filter(|index| *index > 0).collect();
    let mut by_source: BTreeMap<String, u32> = BTreeMap::new();
    let mut next = 1;
    let mut take_next = |used: &mut Vec<u32>| {
        while used.contains(&next) {
            next += 1;
        }
        used.push(next);
        next
    };
    for (_, choice, shared) in &mut found {
        if choice.index > 0 {
            continue;
        }
        choice.index = match shared {
            Some(source) => match by_source.get(source) {
                Some(index) => *index,
                None => {
                    let index = take_next(&mut used);
                    by_source.insert(source.clone(), index);
                    index
                }
            },
            None => take_next(&mut used),
        };
    }
    found.into_iter().map(|(_, choice, _)| choice).collect()
}

/// The label key of slot `index`.
pub fn label_key(index: u32) -> String {
    format!("slot{index}")
}

/// `project` with the marked choices made slots: a picture slot loses its media and keeps the shape
/// of it (`aspect_of`, width over height) so its placeholder and the media given later fill the same
/// box; an audio slot keeps its media; a text slot its words. The template's own id is dropped: the
/// project made from it gets the id of the new template when it is opened.
pub fn template_project(project: &Project, choices: &[SlotChoice], aspect_of: impl Fn(ClipKey) -> Option<f64>) -> Result<Project, String> {
    let mut made = project.clone();
    made.template = None;
    for choice in choices {
        let clip = made.tracks.get_mut(choice.key.track).and_then(|track| track.clips.get_mut(choice.key.clip)).ok_or_else(|| format!("no clip {:?}", choice.key))?;
        if !choice.marked {
            clip.slot = None;
            continue;
        }
        if !(1..=engine::MAX_SLOT_INDEX).contains(&choice.index) {
            return Err(format!("slot number {} is not from 1 to {}", choice.index, engine::MAX_SLOT_INDEX));
        }
        let label = choice.label.trim();
        let mut slot = ClipSlot { index: choice.index, kind: choice.kind, label_key: (!label.is_empty()).then(|| label_key(choice.index)), aspect: None };
        if matches!(choice.kind, SlotKind::Video | SlotKind::Image | SlotKind::Media) {
            slot.aspect = clip.slot.as_ref().and_then(|old| old.aspect).or_else(|| aspect_of(choice.key)).filter(|aspect| aspect.is_finite() && *aspect > 0.0);
            clip.source.clear();
            clip.source_in = Time::ZERO;
        }
        clip.slot = Some(slot);
    }
    let bytes = serde_json::to_vec(&made).map_err(|e| e.to_string())?;
    crate::template_install::check_project(&bytes).map_err(|problem| format!("{problem:?}"))?;
    Ok(made)
}

/// The end of the last clip of `project`.
pub fn project_end(project: &Project) -> Time {
    project.tracks.iter().flat_map(|track| &track.clips).filter_map(engine::Clip::end).max().unwrap_or(Time::ZERO)
}

/// What the dialog asks for, besides the slots.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TemplateInfo {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
}

/// An id for a template named `name`: lower-case letters, digits and `-`, else `template`.
pub fn template_id(name: &str) -> String {
    let mut id = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.ends_with('-') && !id.is_empty() {
            id.push('-');
        }
    }
    let id = id.trim_end_matches('-').chars().take(64).collect::<String>();
    if id.is_empty() || !d3d12_backend::is_safe_id(&id) {
        "template".to_owned()
    } else {
        id
    }
}

/// `width:height` of the frame of `project`, reduced.
fn aspect_text(project: &Project) -> String {
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let (width, height) = (project.output.width.max(1), project.output.height.max(1));
    let common = gcd(width, height).max(1);
    format!("{}:{}", width / common, height / common)
}

/// The tags of `text`, split at commas, trimmed, without empty ones or repeats.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in text.split(',').map(str::trim).filter(|tag| !tag.is_empty()) {
        if !tags.iter().any(|known| known.eq_ignore_ascii_case(tag)) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

/// Builds the folder of the template of `project` (already made by [`template_project`]) in
/// `folder`, which must not exist: the fixed media copied (linked when it can be) under `media/`,
/// the packs it uses (resolved through `paths`) under `packages/`, the project with paths relative
/// to it, `preview` when given (WebP bytes), and the manifest. Returns the manifest written.
pub fn build_folder(project: &Project, paths: &ProjectPaths, info: &TemplateInfo, choices: &[SlotChoice], preview: Option<&[u8]>, folder: &Path) -> Result<TemplateManifest, String> {
    let io = |what: &str, e: std::io::Error| format!("{what}: {e}");
    fs::create_dir_all(folder).map_err(|e| io(&folder.display().to_string(), e))?;
    // The copies go beside a project file inside the folder, as a save with its bundle does, and
    // are then moved up to the folder itself.
    let anchor = folder.join("_template.json");
    let bundle = crate::package_manager::backup_folder(&anchor);
    let report = crate::project_bundle::bundle_media(project, &anchor);
    if let Some(problem) = report.failed.first().or(report.missing.first()) {
        return Err(problem.clone());
    }
    crate::package_manager::backup_used_packs(project, paths, &anchor)?;
    let mut relocated = BTreeMap::new();
    for (from, to) in &report.relocated {
        let inside = Path::new(to).strip_prefix(std::path::absolute(&bundle).unwrap_or(bundle.clone())).map_err(|_| format!("{to} is not in the bundle"))?;
        relocated.insert(from.clone(), folder.join(inside).to_string_lossy().into_owned());
    }
    for part in [MEDIA_FOLDER, PACKAGES_FOLDER] {
        if bundle.join(part).is_dir() {
            fs::rename(bundle.join(part), folder.join(part)).map_err(|e| io(part, e))?;
        }
    }
    fs::remove_dir_all(&bundle).map_err(|e| io(&bundle.display().to_string(), e))?;
    let mut stored = project.clone();
    crate::project_bundle::relocate(&mut stored, &relocated);
    let stored = crate::project_file::with_relative_sources(&stored, &folder.join(PROJECT_FILE));
    let text = serde_json::to_string_pretty(&stored).map_err(|e| format!("serialising the project failed: {e}"))?;
    fs::write(folder.join(PROJECT_FILE), text).map_err(|e| io(PROJECT_FILE, e))?;
    if let Some(preview) = preview {
        fs::write(folder.join(PREVIEW_FILE), preview).map_err(|e| io(PREVIEW_FILE, e))?;
    }

    let mut labels = BTreeMap::new();
    for choice in choices.iter().filter(|choice| choice.marked && !choice.label.trim().is_empty()) {
        labels.entry(label_key(choice.index)).or_insert_with(|| choice.label.trim().to_owned());
    }
    let requires = crate::template_install::bundled_keys(&folder.join(PACKAGES_FOLDER));
    let duration_ms = u64::try_from(project_end(project).ticks() * 1000 / engine::TICKS_PER_SECOND).unwrap_or(0).clamp(1, d3d12_backend::template_pack::MAX_TEMPLATE_DURATION_MS);
    let description = Some(info.description.trim().to_owned()).filter(|text| !text.is_empty());
    let manifest = serde_json::json!({
        "format": TEMPLATE_FORMAT,
        "type": TEMPLATE_TYPE,
        "id": template_id(&info.name),
        "name": info.name.trim(),
        "description": description,
        "version": "1.0.0",
        "aspect": aspect_text(project),
        "duration_ms": duration_ms,
        "tags": info.tags,
        "requires": requires,
        "labels": labels,
    });
    let mut manifest = manifest;
    if description.is_none() {
        manifest.as_object_mut().expect("an object").remove("description");
    }
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    let parsed = d3d12_backend::parse_template_manifest(&bytes)?;
    fs::write(folder.join(MANIFEST), bytes).map_err(|e| io(MANIFEST, e))?;
    Ok(parsed)
}

/// Zips the files under `folder` into `out` through a temporary file beside it, so a failure
/// leaves no half written pack.
pub fn zip_folder(folder: &Path, out: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_files(folder, "", &mut files).map_err(|e| format!("{}: {e}", folder.display()))?;
    let parent = out.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let temporary = parent.join(format!(".{}.{}", out.file_name().unwrap_or_default().to_string_lossy(), crate::package_manager::next_unique()));
    let written = (|| -> Result<(), String> {
        let mut writer = zip::ZipWriter::new(fs::File::create(&temporary).map_err(|e| e.to_string())?);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true);
        for (name, path) in files {
            writer.start_file(name.as_str(), options).map_err(|e| e.to_string())?;
            let mut source = fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            std::io::copy(&mut source, &mut writer).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let mut file = writer.finish().map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        Ok(())
    })();
    let result = written.and_then(|()| fs::rename(&temporary, out).map_err(|e| format!("{}: {e}", out.display())));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Every file under `folder`, as `(name with forward slashes, path)`, sorted.
fn collect_files(folder: &Path, prefix: &str, found: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(folder)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            collect_files(&entry.path(), &format!("{name}/"), found)?;
        } else {
            found.push((name, entry.path()));
        }
    }
    Ok(())
}

/// Draws the placeholder of every empty slot showing at `time` on `rgba` (`width` x `height`): a
/// dark box where the clip rests, with its number, as the preview shows it.
pub fn draw_placeholders(rgba: &mut [u8], width: u32, height: u32, project: &Project, time: Time) {
    let output_aspect = project.output_aspect();
    for track in project.tracks.iter().filter(|track| !track.hidden && !track.is_audio()) {
        for clip in track.clips.iter().filter(|clip| clip.is_empty_slot() && clip.start <= time && clip.end().is_some_and(|end| time < end)) {
            let Some(slot) = &clip.slot else { continue };
            let area = PlacedRect::of(clip.placement, output_aspect, slot.aspect.unwrap_or(output_aspect));
            let to_x = |v: f64| (v * f64::from(width)).round().clamp(0.0, f64::from(width)) as u32;
            let to_y = |v: f64| (v * f64::from(height)).round().clamp(0.0, f64::from(height)) as u32;
            let (left, top, right, bottom) = (to_x(area.x), to_y(area.y), to_x(area.x + area.width), to_y(area.y + area.height));
            if right <= left || bottom <= top {
                continue;
            }
            let border = ((right - left).min(bottom - top) / 60).max(1);
            for y in top..bottom {
                for x in left..right {
                    let edge = x < left + border || x >= right - border || y < top + border || y >= bottom - border;
                    put(rgba, width, x, y, if edge { [160, 160, 160] } else { [24, 24, 24] });
                }
            }
            draw_number(rgba, width, height, slot.index, (left + right) / 2, (top + bottom) / 2, ((bottom - top).min(right - left) / 4).max(5));
        }
    }
}

fn put(rgba: &mut [u8], width: u32, x: u32, y: u32, colour: [u8; 3]) {
    let at = (y as usize * width as usize + x as usize) * 4;
    if let Some(pixel) = rgba.get_mut(at..at + 4) {
        pixel.copy_from_slice(&[colour[0], colour[1], colour[2], 255]);
    }
}

/// The digits 0 to 9, 3 x 5 cells each, a row per 3 bits from the top.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Draws `number` in white, `size` pixels tall, centred on `(cx, cy)`.
fn draw_number(rgba: &mut [u8], width: u32, height: u32, number: u32, cx: u32, cy: u32, size: u32) {
    let digits: Vec<usize> = number.to_string().bytes().map(|b| usize::from(b - b'0')).collect();
    let cell = (size / 5).max(1);
    let total = (digits.len() as u32 * 4 - 1) * cell;
    let left = cx.saturating_sub(total / 2);
    let top = cy.saturating_sub(cell * 5 / 2);
    for (n, digit) in digits.iter().enumerate() {
        for (row, bits) in DIGITS[*digit].iter().enumerate() {
            for column in 0..3u32 {
                if bits & (0b100 >> column) == 0 {
                    continue;
                }
                let x0 = left + (n as u32 * 4 + column) * cell;
                let y0 = top + row as u32 * cell;
                for y in y0..(y0 + cell).min(height) {
                    for x in x0..(x0 + cell).min(width) {
                        put(rgba, width, x, y, [255, 255, 255]);
                    }
                }
            }
        }
    }
}

/// The time the preview shows: of a dozen times along the project, the first where the most empty
/// slots show.
pub fn preview_time(project: &Project) -> Time {
    let length = project_end(project).ticks();
    let samples = 12;
    (0..samples)
        .map(|n| Time::from_ticks(length * (2 * n + 1) / (2 * samples)))
        .max_by_key(|time| {
            let shown = project.tracks.iter().filter(|track| !track.is_audio()).flat_map(|track| &track.clips).filter(|clip| clip.is_empty_slot() && clip.start <= *time && clip.end().is_some_and(|end| *time < end)).count();
            // The first of the most: later times count less.
            (shown, std::cmp::Reverse(time.ticks()))
        })
        .unwrap_or(Time::ZERO)
}

/// The preview picture of a template.
pub struct Preview {
    /// WebP bytes.
    pub webp: Vec<u8>,
    /// Why no graphics card drew it, when the CPU (the WARP software adapter) did.
    pub cpu: Option<String>,
}

/// Renders the preview of `project` (the template project) with the placeholders drawn in, on the
/// GPU, or on the CPU (WARP) when no graphics card can (user chốt 2026-12-11: the preview is never
/// skipped; the CPU fallback is said in [`Preview::cpu`]). `Err` only when the CPU fails too.
pub fn render_preview(project: &Project, paths: Arc<ProjectPaths>) -> Result<Preview, String> {
    let reason = match d3d12_backend::Gpu::create() {
        Ok(gpu) if gpu.is_software() => {
            let reason = format!("the only D3D12 adapter is the software one ({})", gpu.adapter_name);
            return render_preview_on(Arc::new(gpu), project, paths).map(|webp| Preview { webp, cpu: Some(reason) }).map_err(|e| format!("the preview could not be rendered, even on the CPU: {e}"));
        }
        Ok(gpu) => match render_preview_on(Arc::new(gpu), project, paths.clone()) {
            Ok(webp) => return Ok(Preview { webp, cpu: None }),
            Err(e) => format!("the GPU failed: {e}"),
        },
        Err(e) => format!("no GPU: {e}"),
    };
    let gpu = d3d12_backend::Gpu::create_software().map_err(|e| format!("the preview could not be rendered ({reason}) and the CPU renderer did not open: {e}"))?;
    render_preview_on(Arc::new(gpu), project, paths).map(|webp| Preview { webp, cpu: Some(reason.clone()) }).map_err(|e| format!("the preview could not be rendered ({reason}), and on the CPU neither: {e}"))
}

/// Renders the preview on `gpu`, as WebP bytes.
pub fn render_preview_on(gpu: Arc<d3d12_backend::Gpu>, project: &Project, paths: Arc<ProjectPaths>) -> Result<Vec<u8>, String> {
    use engine::render::{Compositor, FrameRenderer};
    let (width, height) = (project.output.width, project.output.height);
    let mut compositor = d3d12_backend::D3d12Compositor::new(gpu, paths, width, height)?;
    let time = preview_time(project);
    let frame = project.output.frame_rate.frame_at(time);
    let mut rgba = Vec::new();
    FrameRenderer::default().render_frame(project, &mut compositor, frame, |compositor, image| compositor.read(image, &mut rgba)).map_err(|e| e.0)?;
    draw_placeholders(&mut rgba, width, height, project, time);
    d3d12_backend::encode_preview_webp(&rgba, width, height, PREVIEW_SIDE)
}

/// Everything a save as template needs, taken from the window.
pub struct SaveRequest {
    /// The open project, not yet made a template.
    pub project: Project,
    pub paths: Arc<ProjectPaths>,
    pub info: TemplateInfo,
    pub choices: Vec<SlotChoice>,
    /// The shape of each marked picture clip, width over height.
    pub aspects: BTreeMap<(usize, usize), f64>,
    /// Where the `.zip.gpufxpack` goes.
    pub out: PathBuf,
    /// The user's root, where the template is installed; `None` leaves it uninstalled.
    pub user_root: Option<PathBuf>,
    /// A folder for the work, removed afterwards.
    pub work: PathBuf,
    /// Renders the preview; off in tests without a GPU.
    pub preview: bool,
}

/// What a save as template did.
#[derive(Debug)]
pub struct SaveOutcome {
    pub out: PathBuf,
    pub manifest: TemplateManifest,
    /// `None` when the request installs nothing.
    pub installed: Option<ImportOutcome>,
    /// Why no graphics card drew the preview, when the CPU did.
    pub cpu_preview: Option<String>,
}

/// Saves `request.project` as a template: the slots made, the folder built, zipped to
/// `request.out` and installed (replacing an installed template of the same id).
pub fn save_template(request: &SaveRequest) -> Result<SaveOutcome, String> {
    let project = template_project(&request.project, &request.choices, |key| request.aspects.get(&(key.track, key.clip)).copied())?;
    let (preview, cpu_preview) = if request.preview {
        let preview = render_preview(&project, request.paths.clone())?;
        (Some(preview.webp), preview.cpu)
    } else {
        (None, None)
    };
    let folder = request.work.join(crate::package_manager::next_unique());
    let result = (|| {
        let manifest = build_folder(&project, &request.paths, &request.info, &request.choices, preview.as_deref(), &folder)?;
        zip_folder(&folder, &request.out)?;
        let installed = match &request.user_root {
            Some(user_root) => Some(crate::template_install::install_template_pack(&request.out, user_root, true).map_err(|problem| format!("{problem:?}"))?),
            None => None,
        };
        Ok(SaveOutcome { out: request.out.clone(), manifest, installed, cpu_preview: cpu_preview.clone() })
    })();
    let _ = fs::remove_dir_all(&folder);
    result
}

/// A save as template on a thread of its own, so the copy, the render and the zip do not stop the
/// window. The thread is never joined, like the other tasks of the window.
pub struct SaveJob {
    result: Receiver<Result<SaveOutcome, String>>,
}

impl SaveJob {
    /// Starts saving; `wake` is called on the thread once the result is in.
    pub fn start(request: SaveRequest, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let (sender, result) = channel();
        std::thread::Builder::new()
            .name("template-save".to_owned())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| save_template(&request))).unwrap_or_else(|_| Err("saving the template stopped unexpectedly".to_owned()));
                let _ = sender.send(outcome);
                wake();
            })
            .map_err(|e| format!("starting the template thread failed: {e}"))?;
        Ok(Self { result })
    }

    /// The outcome once the job ended, `None` while it runs.
    pub fn poll(&self) -> Option<Result<SaveOutcome, String>> {
        match self.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the template thread is gone".to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template_apply::{apply, load_template, slots_of, MediaChoice, MediaFacts, SlotFill};
    use engine::{AudioOutput, Clip, ClipPlacement, Output, Track};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-template-save-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, bytes: &[u8]) -> String {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn clip(source: &str, start: i64, duration: i64) -> Clip {
        Clip { source: source.to_owned(), start: Time::from_ticks(start), source_in: Time::from_ticks(9000), duration: Time::from_ticks(duration), effects: Vec::new(), gain_db: 0.0, muted: false, fade_in: Time::ZERO, fade_out: Time::ZERO, speed: 1.0, placement: None, motion: Default::default(), text: None, animation: Default::default(), denoise: Default::default(), voice: Default::default(), audio_filter: None, audio_filter_params: Default::default(), reverse: false, matte: Default::default(), follow: None, lock: None, censor: None, slot: None, crop: None, ramp: None, freeze: false }
    }

    fn track(kind: TrackKind, clips: Vec<Clip>) -> Track {
        Track { kind, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: None }
    }

    /// Two videos (the second file plays twice), a picture over a corner and a song.
    fn project(dir: &Path) -> Project {
        let a = write(&dir.join("in/a.mp4"), b"video a");
        let b = write(&dir.join("in/b.mp4"), b"video b");
        let picture = write(&dir.join("in/p.png"), b"picture");
        let song = write(&dir.join("in/song.mp3"), b"song");
        let mut corner = clip(&picture, 0, 180_000);
        corner.placement = Some(ClipPlacement { x: 0.5, y: 0.0, width: 0.5 });
        Project {
            version: engine::SUPPORTED_VERSION,
            output: Output { width: 1080, height: 1920, frame_rate: engine::FrameRate::whole(30), audio: Some(AudioOutput { sample_rate: 48_000, channels: 2, bitrate: 192_000 }) },
            tracks: vec![track(TrackKind::Video, vec![clip(&a, 0, 90_000), clip(&b, 90_000, 45_000), clip(&b, 135_000, 45_000)]), track(TrackKind::Sticker, vec![corner]), track(TrackKind::Audio, vec![clip(&song, 0, 180_000)])],
            markers: Vec::new(),
            beats: Default::default(),
            motion_tracks: Vec::new(),
            compounds: Vec::new(),
            template: None,
        }
    }

    #[test]
    fn the_user_s_pictures_are_marked_and_one_file_is_one_slot() {
        let dir = scratch("choices");
        let choices = slot_choices(&project(&dir), |_| None);
        let summary: Vec<(usize, SlotKind, bool, u32)> = choices.iter().map(|choice| (choice.key.track, choice.kind, choice.marked, choice.index)).collect();
        // In timeline order; at time 0 the video, the picture and the song.
        assert_eq!(summary, vec![(0, SlotKind::Media, true, 1), (1, SlotKind::Media, true, 2), (2, SlotKind::Audio, false, 3), (0, SlotKind::Media, true, 4), (0, SlotKind::Media, true, 4)]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_template_installs_and_fills_back_into_a_project() {
        let dir = scratch("round-trip");
        let source = project(&dir);
        let mut choices = slot_choices(&source, |_| None);
        choices[0].label = "Opening".to_owned();
        // The song becomes an audio slot and keeps its media.
        choices[2].marked = true;
        let mut aspects = BTreeMap::new();
        aspects.insert((1, 0), 1.0);
        let user_root = dir.join("user");
        let request = SaveRequest {
            project: source.clone(),
            paths: Arc::new(ProjectPaths::new(&dir.join("in/project.json"), Vec::new())),
            info: TemplateInfo { name: "My Vlog!".to_owned(), description: "A test".to_owned(), tags: parse_tags("vlog, , Vlog, fun") },
            choices,
            aspects,
            out: dir.join("out/my-vlog.zip.gpufxpack"),
            user_root: Some(user_root.clone()),
            work: dir.join("work"),
            preview: false,
        };
        let outcome = save_template(&request).unwrap();
        assert_eq!(outcome.manifest.id, "my-vlog");
        assert_eq!(outcome.manifest.aspect, "9:16");
        assert_eq!(outcome.manifest.duration_ms, 2000);
        assert_eq!(outcome.manifest.tags, vec!["vlog".to_owned(), "fun".to_owned()]);
        assert_eq!(outcome.manifest.labels.get("slot1").map(String::as_str), Some("Opening"));
        assert!(matches!(outcome.installed, Some(ImportOutcome::TemplateInstalled(_))), "{:?}", outcome.installed);
        assert!(request.out.is_file() && fs::read_dir(dir.join("work")).map_or(true, |mut entries| entries.next().is_none()), "the work folder is cleaned up");

        let folder = user_root.join("packages/template/my-vlog");
        assert!(folder.join("media/audio/song.mp3").is_file(), "the song is packed");
        assert!(!folder.join("media/video").exists() && !folder.join("media/images").exists(), "slot media is not packed");
        let template = load_template(&folder).unwrap();
        let slots = slots_of(&template.project);
        let summary: Vec<(u32, SlotKind)> = slots.iter().map(|slot| (slot.slot.index, slot.slot.kind)).collect();
        assert_eq!(summary, vec![(1, SlotKind::Media), (2, SlotKind::Media), (3, SlotKind::Audio), (4, SlotKind::Media)]);
        let corner = &template.project.tracks[1].clips[0];
        assert!(corner.is_empty_slot() && corner.slot.as_ref().unwrap().aspect == Some(1.0) && corner.placement == source.tracks[1].clips[0].placement);
        assert!(template.project.tracks[2].clips[0].source.ends_with("song.mp3") && Path::new(&template.project.tracks[2].clips[0].source).is_file(), "the song plays from the template");

        let mut fills = crate::template_apply::preset_fills(&slots);
        let mine = MediaChoice { path: dir.join("mine.png"), facts: MediaFacts { image: true, has_video: true, has_audio: false, aspect: Some(16.0 / 9.0) } };
        fills.insert(2, SlotFill::Media(mine));
        let made = apply(&template.project, &fills);
        let corner = &made.tracks[1].clips[0];
        assert!(corner.source.ends_with("mine.png"));
        assert!(corner.crop.is_some(), "the picture is cut to the corner box");
        assert!(made.tracks[0].clips[0].is_empty_slot(), "a slot left empty stays empty");
        assert_eq!(made.template.as_deref(), Some("my-vlog"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_preview_renders_on_the_gpu_with_its_placeholders() {
        if !matches!(d3d12_backend::Gpu::create_hardware(), Ok(Some(_))) {
            eprintln!("skipping: no D3D12 hardware adapter is available");
            return;
        }
        let dir = scratch("preview");
        let mut choices = slot_choices(&project(&dir), |_| None);
        choices.iter_mut().for_each(|choice| choice.marked = choice.kind != SlotKind::Audio);
        let mut made = template_project(&project(&dir), &choices, |_| None).unwrap();
        made.tracks.truncate(2);
        made.output.audio = None;
        let preview = render_preview(&made, Arc::new(ProjectPaths::new(&dir.join("t.json"), crate::project_file::package_roots()))).unwrap();
        assert!(preview.webp.starts_with(b"RIFF"), "a WebP");
        assert!(preview.cpu.is_none(), "a graphics card drew it");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_preview_renders_on_the_cpu_too() {
        let dir = scratch("preview-cpu");
        let mut choices = slot_choices(&project(&dir), |_| None);
        choices.iter_mut().for_each(|choice| choice.marked = choice.kind != SlotKind::Audio);
        let mut made = template_project(&project(&dir), &choices, |_| None).unwrap();
        made.tracks.truncate(2);
        made.output.audio = None;
        let gpu = d3d12_backend::Gpu::create_software().expect("WARP comes with Windows");
        assert!(gpu.is_software());
        let bytes = render_preview_on(Arc::new(gpu), &made, Arc::new(ProjectPaths::new(&dir.join("t.json"), crate::project_file::package_roots()))).unwrap();
        assert!(bytes.starts_with(b"RIFF"), "a WebP");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn placeholders_show_their_number() {
        let dir = scratch("placeholders");
        let mut choices = slot_choices(&project(&dir), |_| None);
        choices.iter_mut().for_each(|choice| choice.marked = choice.kind != SlotKind::Audio);
        let mut made = template_project(&project(&dir), &choices, |_| None).unwrap();
        made.output.width = 90;
        made.output.height = 160;
        let mut rgba = vec![0; 90 * 160 * 4];
        draw_placeholders(&mut rgba, 90, 160, &made, Time::ZERO);
        let white = rgba.chunks(4).filter(|pixel| pixel[..3] == [255, 255, 255]).count();
        let dark = rgba.chunks(4).filter(|pixel| pixel[..3] == [24, 24, 24]).count();
        assert!(white > 0 && dark > 1000, "{white} white, {dark} dark");
        assert_eq!(preview_time(&made), Time::from_ticks(180_000 / 24));
        assert_eq!(template_id("  Em tập làm bác sĩ  "), "em-t-p-l-m-b-c-s");
        assert_eq!(template_id("!!!"), "template");
        let _ = fs::remove_dir_all(&dir);
    }
}
