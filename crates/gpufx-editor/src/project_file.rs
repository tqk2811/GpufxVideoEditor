//! Where the editor finds its files, and saving and opening project JSON. No window here.
//!
//! In memory every source is absolute. The file on disk holds a source under the project's folder
//! relative to it, with forward slashes, so a folder of media and project can be moved as one.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use d3d12_backend::{is_asset_source, reserve_temporary, ProjectPaths};
use engine::{validate, FrameRate, Project, Resolver, ValidationError};

/// Names a directory holding `packages/gpufx`, for an install that keeps them elsewhere.
pub const PACKAGE_ROOT_VARIABLE: &str = "GPUFX_PACKAGE_ROOT";
/// The packages of a checkout, the last place looked in.
const DEV_PACKAGE_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../external/FFmpegGpuFilter");
/// The folder under `%LOCALAPPDATA%` that this editor keeps its data in.
const USER_FOLDER: &str = "gpufx-editor";
/// A project with no file yet: its clips hold absolute paths, which [`ProjectPaths`] keeps as they are.
const UNSAVED_PROJECT_FILE: &str = "unsaved.json";

/// Whether `root` holds effect packages.
pub fn has_packages(root: &Path) -> bool {
    root.join("packages").join("gpufx").is_dir()
}

/// The first of the candidates that holds packages: the variable, next to the executable, the checkout.
pub fn choose_package_root(variable: Option<PathBuf>, exe_dir: Option<PathBuf>, dev: PathBuf, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    [variable, exe_dir, Some(dev)].into_iter().flatten().find(|root| exists(root))
}

/// The value of [`PACKAGE_ROOT_VARIABLE`]; an empty one counts as unset.
fn package_root_variable(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// `<local app data>\gpufx-editor`, which holds what the user installed, when the variable is set.
fn user_root_in(local_app_data: Option<OsString>) -> Option<PathBuf> {
    local_app_data.filter(|value| !value.is_empty()).map(|folder| PathBuf::from(folder).join(USER_FOLDER))
}

/// Where the user's own packages are, under `%LOCALAPPDATA%`, whether or not one is installed yet.
pub fn user_package_root() -> Option<PathBuf> {
    user_root_in(std::env::var_os("LOCALAPPDATA"))
}

/// The packages that come with the app, then the user's. The user's root is listed even while it
/// does not exist, so a package installed later is found without restarting.
pub fn package_roots() -> Vec<PathBuf> {
    let exe_dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    let variable = package_root_variable(std::env::var_os(PACKAGE_ROOT_VARIABLE));
    let shipped = choose_package_root(variable, exe_dir, PathBuf::from(DEV_PACKAGE_ROOT), has_packages);
    shipped.into_iter().chain(user_package_root()).collect()
}

/// The paths of the project stored in `file`, or of an unsaved one, made from the installed
/// template `template` when it names one: the packs of its bundle and of that template are looked
/// for before the installed ones (see [`ProjectPaths::with_template`]).
pub fn project_paths(file: Option<&Path>, template: Option<&str>, package_roots: &[PathBuf]) -> ProjectPaths {
    ProjectPaths::new(file.unwrap_or_else(|| Path::new(UNSAVED_PROJECT_FILE)), package_roots.to_vec()).with_template(template)
}

/// The template the project text `text` was made from, read before the project is checked
/// against the packs: its packs are found only once it is known. `None` when the text names none
/// or does not read.
pub fn template_of(text: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Peek {
        #[serde(default)]
        template: Option<String>,
    }
    serde_json::from_slice::<Peek>(d3d12_backend::strip_bom(text.as_bytes())).ok().and_then(|peek| peek.template)
}

/// The normal parts of `path`, lower-cased as Windows compares them.
fn comparable(path: &Path) -> Vec<String> {
    path.components().map(|part| part.as_os_str().to_string_lossy().to_lowercase()).collect()
}

/// Whether two clip sources name one file as the system compares them: on Windows case and the
/// kind of slash do not matter.
pub(crate) fn same_source(first: &str, second: &str) -> bool {
    first == second || (cfg!(windows) && comparable(Path::new(first)) == comparable(Path::new(second)))
}

/// `source` relative to `folder` with forward slashes, when it is under `folder`.
pub fn relative_under(folder: &Path, source: &Path) -> Option<String> {
    let folder_parts = comparable(&std::path::absolute(folder).ok()?);
    let source_absolute = std::path::absolute(source).ok()?;
    let source_parts = comparable(&source_absolute);
    if source_parts.len() <= folder_parts.len() || source_parts[..folder_parts.len()] != folder_parts[..] {
        return None;
    }
    let tail: Vec<String> = source_absolute.components().skip(folder_parts.len()).map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
    Some(tail.join("/"))
}

fn is_relative_source(source: &str) -> bool {
    !Path::new(source).has_root() && !matches!(Path::new(source).components().next(), Some(Component::Prefix(_)))
}

/// The paths of the texture files the text of `clip` paints with, each as often as a layer names it.
pub(crate) fn texture_files(clip: &mut engine::Clip) -> Vec<&mut String> {
    let Some(text) = clip.text.as_mut() else { return Vec::new() };
    text.paints_mut()
        .into_iter()
        .filter_map(|paint| match paint {
            engine::TextPaint::Texture(engine::TextTexture { image: engine::TextImageRef::File { path }, .. }) => Some(path),
            _ => None,
        })
        .collect()
}

/// `project` as stored in `file`: sources under its folder become relative. An `asset:` source is
/// no path, and is kept as it is both ways, so a project holds no absolute path to a pack. A
/// project whose layers cannot be had ([`Project::layer_project`]) is the error.
pub fn with_relative_sources(project: &Project, file: &Path) -> Result<Project, engine::EditError> {
    let folder = file.parent().unwrap_or_else(|| Path::new("."));
    with_paths_mapped(project, |clip| relative_clip(clip, folder), |motion| relative_motion(motion, folder))
}

/// `project`, read from `file`, with every source absolute. A project whose layers cannot be had
/// ([`Project::layer_project`]) is the error.
pub fn with_absolute_sources(project: Project, file: &Path) -> Result<Project, engine::EditError> {
    let folder = file.parent().unwrap_or_else(|| Path::new("."));
    with_paths_mapped(&project, |clip| absolute_clip(clip, folder), |motion| absolute_motion(motion, folder))
}

/// `project` with `on_clip` run on every clip and `on_motion` on every motion track, on the layer
/// project behind it, so nothing the flat view leaves out is lost
/// ([`Project::with_layers_changed`]).
fn with_paths_mapped(project: &Project, mut on_clip: impl FnMut(&mut engine::Clip), mut on_motion: impl FnMut(&mut engine::MotionTrack)) -> Result<Project, engine::EditError> {
    project.with_layers_changed(|layers| {
        layers.for_each_clip_mut(&mut on_clip);
        layers.motion_tracks.iter_mut().for_each(&mut on_motion);
        Ok(())
    })
}

fn relative_clip(clip: &mut engine::Clip, folder: &Path) {
    if let Some(engine::FontRef::File { path }) = clip.text.as_mut().map(|text| &mut text.font) {
        if let Some(relative) = relative_under(folder, Path::new(path.as_str())) {
            *path = relative;
        }
    }
    for path in texture_files(clip) {
        if let Some(relative) = relative_under(folder, Path::new(path.as_str())) {
            *path = relative;
        }
    }
    if is_asset_source(&clip.source) || !clip.names_file() {
        return;
    }
    if let Some(relative) = relative_under(folder, Path::new(&clip.source)) {
        clip.source = relative;
    }
}

fn relative_motion(motion: &mut engine::MotionTrack, folder: &Path) {
    if !is_asset_source(&motion.media_path) {
        if let Some(relative) = relative_under(folder, Path::new(&motion.media_path)) {
            motion.media_path = relative;
        }
    }
}

fn absolute_clip(clip: &mut engine::Clip, folder: &Path) {
    if let Some(engine::FontRef::File { path }) = clip.text.as_mut().map(|text| &mut text.font) {
        if Path::new(path.as_str()).is_relative() {
            let joined = folder.join(path.as_str());
            *path = std::path::absolute(&joined).unwrap_or(joined).to_string_lossy().into_owned();
        }
    }
    for path in texture_files(clip) {
        if Path::new(path.as_str()).is_relative() && !gpufx_text::is_network_or_device_path(path) {
            let joined = folder.join(path.as_str());
            *path = std::path::absolute(&joined).unwrap_or(joined).to_string_lossy().into_owned();
        }
    }
    // An empty source names no file (a template slot with no media: on a layer the slot is the
    // layer's, so the clip does not know it is one).
    if !clip.source.is_empty() && !is_asset_source(&clip.source) && clip.names_file() && is_relative_source(&clip.source) {
        let joined = folder.join(&clip.source);
        clip.source = std::path::absolute(&joined).unwrap_or(joined).to_string_lossy().into_owned();
    }
}

fn absolute_motion(motion: &mut engine::MotionTrack, folder: &Path) {
    if !is_asset_source(&motion.media_path) && !motion.media_path.is_empty() && is_relative_source(&motion.media_path) {
        let joined = folder.join(&motion.media_path);
        motion.media_path = std::path::absolute(&joined).unwrap_or(joined).to_string_lossy().into_owned();
    }
}

/// Writes `project` to `file` through a temporary file, so a failure leaves any earlier save intact.
/// The previous save, if any, is first copied to `<file>.bak`; a failed copy does not stop the save.
/// The versions the project recorded at its last save stay as they were (see
/// [`save_project_file_with_versions`]).
pub fn save_project_file(project: &Project, file: &Path) -> Result<(), String> {
    let text = with_relative_sources(project, file).and_then(|stored| stored.to_json()).map_err(|e| format!("the project cannot be written: {e}"))?;
    write_project_text(&text, file)
}

/// [`save_project_file`] that records `pack_versions`, the version of each pack the project uses
/// (see [`crate::package_manager::used_pack_versions`]), in the file, in place of what it held.
pub fn save_project_file_with_versions(project: &Project, file: &Path, pack_versions: BTreeMap<String, String>) -> Result<(), String> {
    let relative = with_relative_sources(project, file).map_err(|e| format!("the project cannot be written: {e}"))?;
    let mut layers = relative.layer_project().map_err(|e| format!("the project cannot be written: {e}"))?.into_owned();
    layers.pack_versions = pack_versions;
    write_project_text(&layers.to_json(), file)
}

/// The versions of the packs the project text `text` recorded at its last save, by key; empty
/// when it recorded none or does not read.
pub fn pack_versions_of(text: &str) -> BTreeMap<String, String> {
    #[derive(serde::Deserialize)]
    struct Peek {
        #[serde(default)]
        pack_versions: BTreeMap<String, String>,
    }
    serde_json::from_slice::<Peek>(d3d12_backend::strip_bom(text.as_bytes())).map(|peek| peek.pack_versions).unwrap_or_default()
}

/// The packs the project in `file` recorded in another version than the one in `roots` now (see
/// [`crate::package_manager::pack_version_changes`]), with the installed packs whose version cannot
/// be read. Empty when the project file cannot be read: opening it reports that.
pub fn pack_version_changes_of(file: &Path, roots: &[PathBuf]) -> crate::package_manager::PackVersionReport {
    std::fs::read_to_string(file).map(|text| crate::package_manager::pack_version_changes(&pack_versions_of(&text), roots)).unwrap_or_default()
}

fn write_project_text(text: &str, file: &Path) -> Result<(), String> {
    if file.is_file() {
        if let Err(error) = std::fs::copy(file, backup_path(file)) {
            eprintln!("keeping the previous save of {} as .bak failed: {error}", file.display());
        }
    }
    write_file_atomically(file, text.as_bytes())
}

/// `<file>.bak`, beside `file`: the save before the last one.
pub fn backup_path(file: &Path) -> std::path::PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".bak");
    name.into()
}

/// Writes `bytes` to `file` through a temporary file beside it, synced before it replaces `file`,
/// so a failure or a crash leaves any earlier content intact.
pub fn write_file_atomically(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = reserve_temporary(file).map_err(|e| format!("saving {} failed: {e}", file.display()))?;
    let written = (|| {
        let mut output = std::fs::OpenOptions::new().write(true).open(&temporary)?;
        output.write_all(bytes)?;
        output.sync_all()?;
        drop(output);
        std::fs::rename(&temporary, file)
    })();
    written.map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        format!("saving {} failed: {e}", file.display())
    })
}

/// Reduces the frame rate of the file (60/2 becomes 30/1, so it equals the menu's rates) and brings
/// a rate written by hand outside 1 to 60 fps to the nearer end, so it still opens. The app never
/// wrote one. Times are in ticks, so no clip moves; the file itself changes only if the user saves.
/// Changed on the layer project behind `project` ([`Project::with_layers_changed`]).
fn limit_frame_rate(project: Project, file: &Path) -> Result<Project, engine::EditError> {
    let rate = limited_frame_rate(project.output.frame_rate, file);
    if rate == project.output.frame_rate {
        return Ok(project);
    }
    project.with_layers_changed(|layers| {
        layers.output.frame_rate = rate;
        Ok(())
    })
}

/// The rate [`limit_frame_rate`] gives `rate`, read from `file`.
fn limited_frame_rate(rate: FrameRate, file: &Path) -> FrameRate {
    if !rate.is_valid() {
        return rate;
    }
    let rate = FrameRate::new(rate.num, rate.den);
    let limit = if rate.is_faster_than(FrameRate::MAX) {
        FrameRate::MAX
    } else if FrameRate::MIN.is_faster_than(rate) {
        FrameRate::MIN
    } else {
        return rate;
    };
    eprintln!("{}: frame_rate {} is outside {} to {} fps, using {limit}", file.display(), rate, FrameRate::MIN, FrameRate::MAX);
    limit
}

/// Parses `text` as the project stored in `file` and validates it, reporting at most a few problems.
pub fn parse_project(text: &str, file: &Path, resolver: &dyn Resolver) -> Result<Project, String> {
    let project = Project::from_json(text).map_err(|e| format!("{}: {e}", file.display()))?;
    let project = with_absolute_sources(project, file).and_then(|project| limit_frame_rate(project, file)).map_err(|e| format!("{}: {e}", file.display()))?;
    let errors = validate(&project, resolver);
    // A project that needs sounds of packs which are not installed says which ones, all at once,
    // so they can be installed in one go rather than found one per attempt.
    let unavailable: BTreeSet<&str> = errors.iter().filter_map(|error| if let ValidationError::SourceUnavailable { reason, .. } = error { Some(reason.as_str()) } else { None }).collect();
    if !unavailable.is_empty() {
        return Err(format!("{}: {} ({} problems in all)", file.display(), unavailable.into_iter().collect::<Vec<_>>().join("; "), errors.len()));
    }
    if let Some(first) = errors.first() {
        return Err(format!("{}: {first} ({} problems in all)", file.display(), errors.len()));
    }
    Ok(project)
}

/// Reads and validates the project in `file`. Nothing else changes on failure.
pub fn load_project_file(file: &Path, package_roots: &[PathBuf]) -> Result<Project, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("reading {}: {e}", file.display()))?;
    parse_project(&text, file, &project_paths(Some(file), template_of(&text).as_deref(), package_roots))
}

/// [`load_project_file`] for what an agent opens: packages come only from `package_roots`.
pub fn load_project_file_for_agent(file: &Path, package_roots: &[PathBuf]) -> Result<Project, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("reading {}: {e}", file.display()))?;
    parse_project(&text, file, &ProjectPaths::roots_only(file, package_roots.to_vec()).with_template(template_of(&text).as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{AcceptAll, Clip, Output, Time, Track, TrackKind, SUPPORTED_VERSION};

    fn temp_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn clip(source: String, start: i64) -> Clip {
        Clip { origin: Default::default(), source, start: Time::from_ticks(start), source_in: Time::ZERO, duration: Time::from_ticks(900), effects: Vec::new(), gain_db: 0.0, muted: false, fade_in: Time::ZERO, fade_out: Time::ZERO, speed: 1.0, placement: None, motion: Default::default(), text: None, animation: Default::default(), denoise: Default::default(), voice: Default::default(), audio_filter: None, audio_filter_params: Default::default(), reverse: false, matte: Default::default(), follow: None, lock: None, censor: None, slot: None, crop: None, ramp: None, freeze: false, stabilize: None }
    }

    fn project(sources: Vec<String>) -> Project {
        let clips = sources.into_iter().enumerate().map(|(i, source)| clip(source, i as i64 * 900)).collect();
        Project { version: SUPPORTED_VERSION, output: Output { width: 16, height: 16, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![Track { origin: Default::default(), kind: TrackKind::Video, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: None }], markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), layer_origin: Default::default(), template: None }.layered()
    }

    #[test]
    fn a_source_under_the_folder_becomes_relative_with_forward_slashes() {
        assert_eq!(relative_under(Path::new(r"D:\Work"), Path::new(r"d:\work\clips\a.mp4")), Some("clips/a.mp4".to_owned()));
        assert_eq!(relative_under(Path::new(r"D:\Work"), Path::new(r"D:\Other\a.mp4")), None);
        assert_eq!(relative_under(Path::new(r"D:\Work"), Path::new(r"D:\Work\..\Other\a.mp4")), None);
        assert_eq!(relative_under(Path::new(r"D:\Work"), Path::new(r"D:\Work")), None);
    }

    #[test]
    fn saved_sources_are_relative_inside_the_folder_and_absolute_outside() {
        let file = Path::new(r"D:\Work\p.json");
        let stored = with_relative_sources(&project(vec![r"D:\Work\clips\a.mp4".to_owned(), r"E:\media\b.mp4".to_owned()]), file).unwrap();
        assert_eq!(stored.tracks[0].clips[0].source, "clips/a.mp4");
        assert_eq!(stored.tracks[0].clips[1].source, r"E:\media\b.mp4");
    }

    #[test]
    fn an_opened_project_holds_absolute_sources() {
        let file = Path::new(r"D:\Work\p.json");
        let opened = with_absolute_sources(project(vec!["clips/a.mp4".to_owned(), r"E:\media\b.mp4".to_owned()]), file).unwrap();
        assert_eq!(opened.tracks[0].clips[0].source, r"D:\Work\clips\a.mp4");
        assert_eq!(opened.tracks[0].clips[1].source, r"E:\media\b.mp4");
    }

    #[test]
    fn a_font_file_is_relative_inside_the_folder_when_saved_and_absolute_when_opened() {
        let file = Path::new(r"D:\Work\p.json");
        let with_font = |paths: [&str; 2]| {
            let mut project = project(vec!["text:".to_owned(), "text:".to_owned()]);
            for (clip, path) in project.tracks[0].clips.iter_mut().zip(paths) {
                let mut text = engine::TextContent::new("Hi", 0.1);
                text.font = engine::FontRef::File { path: path.to_owned() };
                clip.text = Some(text);
            }
            project.layered()
        };
        let font = |project: &Project, clip: usize| project.tracks[0].clips[clip].text.as_ref().unwrap().font.clone();
        let file_font = |path: &str| engine::FontRef::File { path: path.to_owned() };
        let stored = with_relative_sources(&with_font([r"D:\Work\fonts\a.ttf", r"E:\fonts\b.ttf"]), file).unwrap();
        assert_eq!(font(&stored, 0), file_font("fonts/a.ttf"));
        assert_eq!(font(&stored, 1), file_font(r"E:\fonts\b.ttf"));
        let opened = with_absolute_sources(with_font(["fonts/a.ttf", r"E:\fonts\b.ttf"]), file).unwrap();
        assert_eq!(font(&opened, 0), file_font(r"D:\Work\fonts\a.ttf"));
        assert_eq!(font(&opened, 1), file_font(r"E:\fonts\b.ttf"));
    }

    #[test]
    fn a_texture_file_is_relative_inside_the_folder_when_saved_and_absolute_when_opened() {
        let file = Path::new(r"D:\Work\p.json");
        let image = |path: &str| engine::TextImageRef::File { path: path.to_owned() };
        let paint = |path: &str| engine::TextPaint::Texture(engine::TextTexture { image: image(path), fit: engine::TextureFit::Tile, scale: 1.0, angle: 0.0, opacity: 1.0, mix: 1.0, cells: 1, flip_x: false, flip_y: false, base: None });
        let with_textures = |fill: &str, outline: &str| {
            let mut project = project(vec!["text:".to_owned()]);
            let mut text = engine::TextContent::new("Hi", 0.1);
            text.fill = paint(fill);
            text.outlines = vec![engine::TextOutline { width: 0.1, paint: paint(outline) }];
            project.tracks[0].clips[0].text = Some(text);
            project.layered()
        };
        let images = |project: &Project| gpufx_text::text_images(project.tracks[0].clips[0].text.as_ref().unwrap()).into_iter().cloned().collect::<Vec<_>>();
        let stored = with_relative_sources(&with_textures(r"D:\Work\pictures\a.png", r"E:\pictures\b.png"), file).unwrap();
        assert_eq!(images(&stored), vec![image("pictures/a.png"), image(r"E:\pictures\b.png")]);
        let opened = with_absolute_sources(with_textures("pictures/a.png", r"\\server\share\c.png"), file).unwrap();
        assert_eq!(images(&opened), vec![image(r"D:\Work\pictures\a.png"), image(r"\\server\share\c.png")]);
    }

    #[test]
    fn an_asset_source_stays_as_it_is_when_saved_and_opened() {
        let file = Path::new(r"D:\Work\p.json");
        let asset = "asset:sfx/avs-sfx-impact/audio/boom.flac".to_owned();
        let stored = with_relative_sources(&project(vec![asset.clone()]), file).unwrap();
        assert_eq!(stored.tracks[0].clips[0].source, asset);
        let opened = with_absolute_sources(project(vec![asset.clone()]), file).unwrap();
        assert_eq!(opened.tracks[0].clips[0].source, asset);
    }

    #[test]
    fn a_project_missing_two_packs_names_each_once_in_one_message() {
        let sources = ["asset:sfx/zeta-pack/audio/a.flac", "asset:music/alpha-pack/audio/b.mp3", "asset:sfx/zeta-pack/audio/c.flac"];
        let text = project(sources.iter().map(|source| (*source).to_owned()).collect()).to_json().unwrap();
        let file = Path::new(r"D:\Work\p.json");
        let error = parse_project(&text, file, &ProjectPaths::roots_only(file, Vec::new())).unwrap_err();
        let (alpha, zeta) = (error.find("'alpha-pack'"), error.find("'zeta-pack'"));
        assert!(alpha.is_some() && zeta.is_some() && alpha < zeta, "both named, sorted: {error}");
        assert_eq!(error.matches("'zeta-pack'").count(), 1, "each once: {error}");
        assert!(error.contains("(3 problems in all)"), "{error}");
    }

    #[test]
    fn other_errors_still_name_the_first_problem_only() {
        let text = project(vec![r"D:\Work\gone.mp4".to_owned()]).to_json().unwrap();
        struct NothingExists;
        impl Resolver for NothingExists {
            fn source_exists(&self, _: &str) -> bool {
                false
            }
            fn package_exists(&self, _: &str) -> bool {
                false
            }
            fn source_has_audio(&self, _: &str) -> bool {
                false
            }
        }
        let error = parse_project(&text, Path::new(r"D:\Work\p.json"), &NothingExists).unwrap_err();
        assert!(error.contains("not found") && error.contains("(1 problems in all)"), "{error}");
    }

    #[test]
    fn save_then_open_gives_an_equal_project() {
        let dir = temp_folder("roundtrip");
        let inside = dir.join("clips").join("a.mp4");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, b"x").unwrap();
        let outside = temp_folder("roundtrip-outside").join("b.mp4");
        std::fs::write(&outside, b"x").unwrap();
        let mut original = project(vec![inside.to_string_lossy().into_owned(), outside.to_string_lossy().into_owned()]);
        original.tracks[0].clips[0].gain_db = -3.5;
        let original = original.layered();
        let file = dir.join("p.json");

        save_project_file(&original, &file).unwrap();

        assert!(std::fs::read_to_string(&file).unwrap().contains("clips/a.mp4"), "kept readable and relative");
        assert_eq!(load_project_file(&file, &package_roots()).unwrap(), original);
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(names.len(), 2, "only the project and its clips folder remain: {names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_pack_versions_a_save_records_are_read_back_and_kept_by_a_plain_save() {
        let dir = temp_folder("pack-versions");
        let clip = dir.join("a.mp4");
        std::fs::write(&clip, b"x").unwrap();
        let file = dir.join("p.json");
        let versions = BTreeMap::from([("sticker/mine".to_owned(), "1.2.0".to_owned()), ("gpufx/g/blur.zip".to_owned(), "2.0".to_owned())]);
        save_project_file_with_versions(&project(vec![clip.to_string_lossy().into_owned()]), &file, versions.clone()).unwrap();
        assert_eq!(pack_versions_of(&std::fs::read_to_string(&file).unwrap()), versions);

        // Opened and saved again without new versions (an autosave, a test), the file keeps them.
        let opened = load_project_file(&file, &package_roots()).unwrap();
        save_project_file(&opened, &file).unwrap();
        assert_eq!(pack_versions_of(&std::fs::read_to_string(&file).unwrap()), versions);
        assert_eq!(pack_version_changes_of(&file, &[]), Default::default(), "a pack not installed is no version change");

        save_project_file_with_versions(&opened, &file, BTreeMap::new()).unwrap();
        assert!(!std::fs::read_to_string(&file).unwrap().contains("pack_versions"), "none recorded: left out of the file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_again_keeps_the_previous_save_as_bak() {
        let dir = temp_folder("bak");
        let clip = dir.join("a.mp4");
        std::fs::write(&clip, b"x").unwrap();
        let mut first = project(vec![clip.to_string_lossy().into_owned()]);
        let file = dir.join("p.json");
        save_project_file(&first, &file).unwrap();
        assert!(!backup_path(&file).exists(), "a first save has nothing to keep");
        let first_text = std::fs::read_to_string(&file).unwrap();

        first.tracks[0].clips[0].gain_db = -6.0;
        save_project_file(&first.layered(), &file).unwrap();

        assert_eq!(backup_path(&file), dir.join("p.json.bak"));
        assert_eq!(std::fs::read_to_string(backup_path(&file)).unwrap(), first_text);
        assert_ne!(std::fs::read_to_string(&file).unwrap(), first_text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_keeps_the_earlier_file() {
        let dir = temp_folder("failed-save");
        let file = dir.join("p.json");
        std::fs::write(&file, b"earlier").unwrap();
        let bystander = dir.join("p.tmp.json");
        std::fs::write(&bystander, b"user data").unwrap();
        // Opened without sharing, so the rename over it fails.
        let lock = std::os::windows::fs::OpenOptionsExt::share_mode(&mut std::fs::OpenOptions::new(), 0).read(true).open(&file).unwrap();
        assert!(save_project_file(&project(Vec::new()), &file).is_err());
        drop(lock);
        assert_eq!(std::fs::read(&file).unwrap(), b"earlier");
        assert_eq!(std::fs::read(&bystander).unwrap(), b"user data");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "the reserved file is removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_leaves_a_file_with_the_temporary_look_alone() {
        let dir = temp_folder("keep-tmp");
        let file = dir.join("p.json");
        let bystander = dir.join("p.tmp.json");
        std::fs::write(&bystander, b"user data").unwrap();
        save_project_file(&project(Vec::new()), &file).unwrap();
        assert_eq!(std::fs::read(&bystander).unwrap(), b"user data");
        assert!(file.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_current_version_opens() {
        let text = r#"{"version":2,"output":{"width":16,"height":16,"frame_rate":{"num":30,"den":1}},"tracks":[{"layers":[]}]}"#;
        let opened = parse_project(text, Path::new(r"D:\p.json"), &AcceptAll).unwrap();
        assert_eq!(opened.version, SUPPORTED_VERSION);
        let old = parse_project(&text.replace(r#""version":2"#, r#""version":1"#), Path::new(r"D:\p.json"), &AcceptAll).expect_err("version 1 is refused");
        assert!(old.contains("no conversion"), "{old}");
    }

    fn project_at(num: u32, den: u32) -> String {
        format!(r#"{{"version":2,"output":{{"width":16,"height":16,"frame_rate":{{"num":{num},"den":{den}}}}},"tracks":[]}}"#)
    }

    #[test]
    fn a_file_above_60_fps_still_opens_at_60() {
        let file = Path::new(r"D:\p.json");
        let opened = parse_project(&project_at(90, 1), file, &AcceptAll).expect("it opens");
        assert_eq!(opened.output.frame_rate, FrameRate::MAX);
        let slow = parse_project(&project_at(1, 2), file, &AcceptAll).expect("it opens");
        assert_eq!(slow.output.frame_rate, FrameRate::MIN, "below 1 fps comes up to 1");
    }

    #[test]
    fn an_unreduced_rate_opens_reduced_so_it_equals_the_presets() {
        let file = Path::new(r"D:\p.json");
        let opened = parse_project(&project_at(60, 2), file, &AcceptAll).unwrap();
        assert_eq!(opened.output.frame_rate, FrameRate::whole(30));
        // Reduced on the layers too, so the project still saves and opens in the editor.
        assert_eq!(opened.layer_project().expect("the layers behind it").output.frame_rate, FrameRate::whole(30));
        assert_eq!(parse_project(&project_at(48000, 2002), file, &AcceptAll).unwrap().output.frame_rate, FrameRate::NTSC_FILM);
    }

    #[test]
    fn a_file_at_or_below_60_fps_keeps_its_rate_and_a_broken_one_is_still_refused() {
        let file = Path::new(r"D:\p.json");
        for rate in [FrameRate::MAX, FrameRate::NTSC, FrameRate::NTSC_FILM, FrameRate::NTSC_DOUBLE] {
            assert_eq!(parse_project(&project_at(rate.num, rate.den), file, &AcceptAll).unwrap().output.frame_rate, rate);
        }
        assert!(parse_project(&project_at(0, 1), file, &AcceptAll).is_err(), "not a rate at all");
        assert!(parse_project(&project_at(30, 0), file, &AcceptAll).is_err(), "no denominator");
    }

    #[test]
    fn broken_or_invalid_projects_are_reported() {
        let file = Path::new(r"D:\p.json");
        assert!(parse_project("not json", file, &AcceptAll).unwrap_err().contains("p.json"));
        let zero_size = r#"{"version":1,"output":{"width":0,"height":16,"frame_rate":{"num":30,"den":1}},"tracks":[]}"#;
        assert!(parse_project(zero_size, file, &AcceptAll).is_err());
        assert!(parse_project(r#"{"version":9,"output":{"width":16,"height":16,"frame_rate":{"num":30,"den":1}},"tracks":[]}"#, file, &AcceptAll).unwrap_err().contains("unsupported"));
    }

    #[test]
    fn a_missing_source_fails_to_open() {
        let dir = temp_folder("missing");
        let file = dir.join("p.json");
        save_project_file(&project(vec![dir.join("gone.mp4").to_string_lossy().into_owned()]), &file).unwrap();
        assert!(load_project_file(&file, &package_roots()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn root(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    #[test]
    fn the_variable_wins() {
        let chosen = choose_package_root(Some(root("var")), Some(root("exe")), root("dev"), |_| true);
        assert_eq!(chosen, Some(root("var")));
    }

    #[test]
    fn next_to_the_executable_comes_before_the_checkout() {
        let chosen = choose_package_root(Some(root("var")), Some(root("exe")), root("dev"), |p| p != Path::new("var"));
        assert_eq!(chosen, Some(root("exe")));
    }

    #[test]
    fn the_checkout_is_the_last_resort_and_may_be_missing() {
        assert_eq!(choose_package_root(None, None, root("dev"), |_| true), Some(root("dev")));
        assert_eq!(choose_package_root(None, Some(root("exe")), root("dev"), |_| false), None);
    }

    #[test]
    fn an_empty_variable_counts_as_unset() {
        assert_eq!(package_root_variable(Some(OsString::new())), None);
        assert_eq!(package_root_variable(None), None);
        assert_eq!(package_root_variable(Some(OsString::from("var"))), Some(root("var")));
    }

    #[test]
    fn the_user_root_is_under_local_app_data_when_it_is_set() {
        assert_eq!(user_root_in(Some(OsString::from(r"C:\Local"))), Some(PathBuf::from(r"C:\Local\gpufx-editor")));
        assert_eq!(user_root_in(Some(OsString::new())), None);
        assert_eq!(user_root_in(None), None);
    }

    #[test]
    fn the_user_root_comes_after_the_shipped_packages() {
        let roots = package_roots();
        let user = user_package_root().expect("LOCALAPPDATA is set on Windows");
        assert_eq!(roots.last(), Some(&user), "{roots:?}");
        assert!(roots.len() >= 2, "the checkout has packages: {roots:?}");
    }

    #[test]
    fn paths_follow_the_project_file() {
        let paths = project_paths(Some(Path::new(r"D:\work\a.json")), None, &[]);
        assert_eq!(paths.source_path("b.mp4"), PathBuf::from(r"D:\work\b.mp4"));
    }
}
