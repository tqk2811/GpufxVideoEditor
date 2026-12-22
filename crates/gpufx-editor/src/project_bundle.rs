//! The bundle of a project: `<folder>/<project stem>.bundle`, holding a copy of every pack the
//! project uses (`packages/<key>`, see [`crate::package_manager::backup_used_packs`]) and of every
//! file it reads (`media/<kind>/<file name>`), so the folder can move to another machine whole.
//!
//! ```text
//! <stem>.json
//! <stem>.bundle/
//!   packages/<pack key>/...
//!   media/video/  media/audio/  media/images/  media/fonts/  media/subtitles/  media/other/
//! ```
//!
//! A file is hard linked into the bundle when it is on the same volume, and copied otherwise.
//! The project is then pointed at the files in the bundle; since they are under the project's
//! folder, the project file stores them relative.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use d3d12_backend::{is_asset_source, ProjectPaths};
use engine::layer::LayerProject;
use engine::{FontRef, Project};

use crate::package_manager::{backup_folder, next_unique};
use crate::project_file::{same_source, texture_files};

/// The folder under the bundle holding the media.
pub const MEDIA_FOLDER: &str = "media";

/// The subfolder of [`MEDIA_FOLDER`] a file goes to, by its extension.
pub fn media_subfolder(path: &Path) -> &'static str {
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" | "ts" | "mts" | "m2ts" | "3gp" => "video",
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wma" | "aif" | "aiff" => "audio",
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff" | "tga" | "dds" | "heic" | "avif" | "svg" | "ico" | "exr" | "hdr" => "images",
        "ttf" | "otf" | "ttc" | "woff" | "woff2" => "fonts",
        "srt" | "ass" | "ssa" | "vtt" | "sub" | "sbv" => "subtitles",
        _ => "other",
    }
}

/// Calls `visit` with every file path `project` holds: the sources of media clips, the font files
/// and the texture files of text clips, and the media of the motion tracks. An `asset:` source,
/// a text or a censor clip names no file and is left out.
fn for_each_path(project: &mut Project, mut visit: impl FnMut(&mut String)) {
    for clip in project.all_clips_mut() {
        clip_paths(clip, &mut visit);
    }
    motion_paths(&mut project.motion_tracks, &mut visit);
}

/// [`for_each_path`] on a layer project: the same paths of every clip at any depth and of the
/// motion tracks.
fn for_each_layer_path(project: &mut LayerProject, mut visit: impl FnMut(&mut String)) {
    project.for_each_clip_mut(|clip| clip_paths(clip, &mut visit));
    motion_paths(&mut project.motion_tracks, &mut visit);
}

fn clip_paths(clip: &mut engine::Clip, visit: &mut impl FnMut(&mut String)) {
    if let Some(FontRef::File { path }) = clip.text.as_mut().map(|text| &mut text.font) {
        visit(path);
    }
    for path in texture_files(clip) {
        visit(path);
    }
    if !is_asset_source(&clip.source) && clip.names_file() {
        visit(&mut clip.source);
    }
}

fn motion_paths(tracks: &mut [engine::MotionTrack], visit: &mut impl FnMut(&mut String)) {
    for motion in tracks {
        if !is_asset_source(&motion.media_path) {
            visit(&mut motion.media_path);
        }
    }
}

/// The file paths of `project` (see [`for_each_path`]), each once: read from the layer project
/// behind it ([`for_each_layer_path`]), which holds every clip at any depth.
pub fn referenced_files(project: &Project) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let note = |path: &mut String| {
        if !path.is_empty() && !found.iter().any(|known| same_source(known, path)) {
            found.push(path.clone());
        }
    };
    match project.layer_project() {
        Ok(layers) => for_each_layer_path(&mut layers.into_owned(), note),
        // Only read, never written back: the view shows every clip and motion track of its
        // layers, so it names the same files. Saving such a project reports why it cannot be.
        Err(_) => for_each_path(&mut project.clone(), note),
    }
    found
}

/// What bundling the media of a project did.
#[derive(Debug, Default, PartialEq)]
pub struct BundleReport {
    /// Each file moved into the bundle: its old path and the path of its copy.
    pub relocated: BTreeMap<String, String>,
    /// Files copied or linked this time; files whose copy was up to date are not counted.
    pub written: usize,
    /// Files the project names that are not there.
    pub missing: Vec<String>,
    /// Files that could not be copied, with the reason.
    pub failed: Vec<String>,
}

/// Whether `copy` is an up to date copy of `source`: the same size and modified time, as a hard
/// link to it always is.
fn up_to_date(source: &fs::Metadata, copy: &Path) -> bool {
    let Ok(copy) = fs::metadata(copy) else { return false };
    copy.is_file() && copy.len() == source.len() && matches!((copy.modified(), source.modified()), (Ok(a), Ok(b)) if a == b)
}

/// `name` with ` (n)` before its extension.
fn numbered(name: &Path, n: usize) -> String {
    let stem = name.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    match name.extension() {
        Some(extension) => format!("{stem} ({n}).{}", extension.to_string_lossy()),
        None => format!("{stem} ({n})"),
    }
}

/// Copies every file `project` reads into the bundle beside `project_file`, by kind and under its
/// own name (` (2)`, ` (3)`… when another file took it), and says where each went. A file already
/// in the bundle stays where it is; a copy that is up to date is kept; a missing file or one on the
/// network or a device is left out. A failure on one file does not stop the others.
pub fn bundle_media(project: &Project, project_file: &Path) -> BundleReport {
    bundle_media_with(project, project_file, &BundleProgress::default(), &AtomicBool::new(false), &|| {}).expect("nothing cancels it")
}

/// [`bundle_media`], counting the files in `progress` (and calling `step` after each) and stopping
/// before the next file once `cancel` is set (`None` then; the files placed so far stay in the
/// bundle, unused).
pub fn bundle_media_with(project: &Project, project_file: &Path, progress: &BundleProgress, cancel: &AtomicBool, step: &dyn Fn()) -> Option<BundleReport> {
    let bundle = backup_folder(project_file);
    let media = bundle.join(MEDIA_FOLDER);
    let working = bundle.join(".copying");
    let mut report = BundleReport::default();
    // The copies given out this time, so two files never share one.
    let mut taken: Vec<PathBuf> = Vec::new();
    let sources = referenced_files(project);
    progress.total.store(sources.len(), Ordering::Relaxed);
    for (index, source) in sources.into_iter().enumerate() {
        progress.done.store(index, Ordering::Relaxed);
        if index > 0 {
            step();
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_dir(&working);
            return None;
        }
        if gpufx_text::is_network_or_device_path(&source) || crate::project_file::relative_under(&bundle, Path::new(&source)).is_some() {
            continue;
        }
        let from = Path::new(&source);
        let meta = match fs::metadata(from) {
            Ok(meta) if meta.is_file() => meta,
            _ => {
                report.missing.push(source.clone());
                continue;
            }
        };
        let Some(name) = from.file_name().map(PathBuf::from) else {
            report.missing.push(source.clone());
            continue;
        };
        let folder = media.join(media_subfolder(from));
        let mut n = 1;
        let to = loop {
            let candidate = folder.join(if n == 1 { name.to_string_lossy().into_owned() } else { numbered(&name, n) });
            let claimed = taken.iter().any(|other| same_source(&other.to_string_lossy(), &candidate.to_string_lossy()));
            if !claimed && (fs::symlink_metadata(&candidate).is_err() || up_to_date(&meta, &candidate)) {
                break candidate;
            }
            n += 1;
        };
        taken.push(to.clone());
        if !up_to_date(&meta, &to) {
            if let Err(e) = place(from, &to, &working, cancel) {
                if cancel.load(Ordering::Relaxed) {
                    let _ = fs::remove_dir(&working);
                    return None;
                }
                report.failed.push(format!("{source}: {e}"));
                continue;
            }
            report.written += 1;
        }
        report.relocated.insert(source, std::path::absolute(&to).unwrap_or(to).to_string_lossy().into_owned());
    }
    progress.done.store(progress.total.load(Ordering::Relaxed), Ordering::Relaxed);
    let _ = fs::remove_dir(&working);
    Some(report)
}

/// The files `project` reads that are not in the bundle beside `project_file` and could be:
/// files added while the bundle was copied for an older copy of the project. Network and device
/// paths, which the bundle leaves out, and missing files (reported by the copy) are not counted.
pub fn files_outside_bundle(project: &Project, project_file: &Path) -> Vec<String> {
    let bundle = backup_folder(project_file);
    referenced_files(project).into_iter().filter(|source| !gpufx_text::is_network_or_device_path(source) && Path::new(source).is_file() && crate::project_file::relative_under(&bundle, Path::new(source)).is_none()).collect()
}

/// How many of the files of a bundle copy are done, of how many.
#[derive(Debug, Default)]
pub struct BundleProgress {
    done: AtomicUsize,
    total: AtomicUsize,
}

impl BundleProgress {
    /// `(done, total)`.
    pub fn counts(&self) -> (usize, usize) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

/// What a finished [`BundleJob`] did: the media copied, and the packs copied or why not.
#[derive(Debug)]
pub struct BundleOutcome {
    pub report: BundleReport,
    pub packs: Result<usize, String>,
}

/// The copying of a save with its bundle, on a thread of its own so a copy to another volume does
/// not stop the window: the media into the bundle, then the packs (see
/// [`crate::package_manager::backup_used_packs`]). The window then points the project at the
/// copies and writes it. The thread is never joined, like the other tasks of the window.
pub struct BundleJob {
    cancel: Arc<AtomicBool>,
    progress: Arc<BundleProgress>,
    result: Receiver<Option<BundleOutcome>>,
}

impl BundleJob {
    /// Starts copying for `project` saved as `project_file`; `wake` is called on the thread after
    /// each file and once the result is in (to redraw the window).
    pub fn start(project: Project, paths: ProjectPaths, project_file: PathBuf, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let (cancel, progress) = (Arc::new(AtomicBool::new(false)), Arc::new(BundleProgress::default()));
        let (sender, result) = channel();
        let (thread_cancel, thread_progress) = (cancel.clone(), progress.clone());
        std::thread::Builder::new()
            .name("bundle".to_owned())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let report = bundle_media_with(&project, &project_file, &thread_progress, &thread_cancel, &wake)?;
                    if thread_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let packs = crate::package_manager::backup_used_packs(&project, &paths, &project_file);
                    Some(BundleOutcome { report, packs })
                }));
                let outcome = outcome.unwrap_or_else(|_| Some(BundleOutcome { report: BundleReport { failed: vec!["the bundle copy stopped unexpectedly".to_owned()], ..BundleReport::default() }, packs: Ok(0) }));
                let _ = sender.send(outcome);
                wake();
            })
            .map_err(|e| format!("starting the bundle thread failed: {e}"))?;
        Ok(Self { cancel, progress, result })
    }

    /// Stops before the next file; the job then finishes with `None`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// `(done, total)` files of the media.
    pub fn progress(&self) -> (usize, usize) {
        self.progress.counts()
    }

    /// The outcome once the job ended: `Some(None)` when it was cancelled. `None` while it runs.
    pub fn poll(&self) -> Option<Option<BundleOutcome>> {
        match self.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            // The thread is gone without a word: nothing was finished.
            Err(TryRecvError::Disconnected) => Some(None),
        }
    }
}

/// Links or copies `from` to `to`, which does not exist, through `working` so `to` is never half
/// written. A copy stops between two blocks once `cancel` is set.
fn place(from: &Path, to: &Path, working: &Path, cancel: &AtomicBool) -> std::io::Result<()> {
    fs::create_dir_all(working)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = working.join(next_unique());
    let result = link_or_copy_stoppable(from, &temporary, cancel).and_then(|()| fs::rename(&temporary, to));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// The size of a block of [`link_or_copy_stoppable`]: a cancel waits for one block at most.
const COPY_BLOCK: usize = 4 << 20;

/// [`crate::package_manager::link_or_copy`], copying in blocks of [`COPY_BLOCK`] and stopping with `Interrupted` once
/// `cancel` is set, so a large file to another volume does not hold a cancel up.
fn link_or_copy_stoppable(from: &Path, to: &Path, cancel: &AtomicBool) -> std::io::Result<()> {
    if fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    copy_stoppable(from, to, cancel)
}

/// Copies `from` to `to` block by block, stopping with `Interrupted` once `cancel` is set; the copy
/// gets the modification time of `from`, as [`crate::package_manager::link_or_copy`] gives it.
fn copy_stoppable(from: &Path, to: &Path, cancel: &AtomicBool) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut source = fs::File::open(from)?;
    let mut target = fs::File::create(to)?;
    let mut block = vec![0u8; COPY_BLOCK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
        }
        let read = source.read(&mut block)?;
        if read == 0 {
            break;
        }
        target.write_all(&block[..read])?;
    }
    if let Ok(modified) = source.metadata().and_then(|meta| meta.modified()) {
        let _ = target.set_modified(modified);
    }
    Ok(())
}

/// Points every path of `project` found in `relocated` at its new place.
pub fn relocate_layers(project: &mut LayerProject, relocated: &BTreeMap<String, String>) {
    if relocated.is_empty() {
        return;
    }
    for_each_layer_path(project, |path| {
        if let Some((_, to)) = relocated.iter().find(|(from, _)| same_source(from, path)) {
            *path = to.clone();
        }
    });
}

/// [`relocate_layers`] on a view, on the layer project behind it
/// ([`Project::with_layers_changed`]). A view whose layers cannot be had, or do not validate once
/// moved, is the error and is left as it was, rather than moved on its flat view alone (which
/// would leave the layers behind).
pub fn relocate(project: &mut Project, relocated: &BTreeMap<String, String>) -> Result<(), engine::EditError> {
    if relocated.is_empty() {
        return Ok(());
    }
    *project = project.with_layers_changed(|layers| {
        relocate_layers(layers, relocated);
        Ok(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{Clip, MotionTrack, Output, Time, Track, TrackKind};
    use std::sync::mpsc::channel;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-project-bundle-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn clip(source: &str) -> Clip {
        Clip { origin: Default::default(), source: source.to_owned(), start: Time::ZERO, source_in: Time::ZERO, duration: Time::from_ticks(900), effects: Vec::new(), gain_db: 0.0, muted: false, fade_in: Time::ZERO, fade_out: Time::ZERO, speed: 1.0, placement: None, motion: Default::default(), text: None, animation: Default::default(), denoise: Default::default(), voice: Default::default(), audio_filter: None, audio_filter_params: Default::default(), reverse: false, matte: Default::default(), follow: None, lock: None, censor: None, slot: None, crop: None, ramp: None, freeze: false, stabilize: None }
    }

    /// One video track holding `clips` one after another.
    fn project(clips: Vec<Clip>) -> Project {
        let clips: Vec<Clip> = clips.into_iter().enumerate().map(|(i, clip)| Clip { start: Time::from_ticks(i as i64 * 900), ..clip }).collect();
        let track = Track { origin: Default::default(), kind: TrackKind::Video, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: None };
        Project { version: engine::SUPPORTED_VERSION, output: Output { width: 16, height: 16, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![track], markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), layer_origin: Default::default(), template: None }
    }

    fn write(path: &Path, bytes: &[u8]) -> String {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_view_whose_layers_cannot_be_had_is_not_relocated_on_its_flat_view_alone() {
        let layers = LayerProject::from_flat(&project(vec![clip("a.mp4")])).unwrap();
        let mut view = layers.view();
        // A clip of no length: the layers behind the view cannot hold it.
        view.tracks[0].clips[0].duration = Time::ZERO;
        let before = view.clone();
        let relocated = BTreeMap::from([("a.mp4".to_owned(), "b.mp4".to_owned())]);
        assert!(relocate(&mut view, &relocated).is_err(), "the error is told, not hidden");
        assert_eq!(view, before, "the view is left as it was");
    }

    #[test]
    fn files_are_sorted_into_folders_by_extension() {
        assert_eq!(media_subfolder(Path::new("a.MP4")), "video");
        assert_eq!(media_subfolder(Path::new("a.wav")), "audio");
        assert_eq!(media_subfolder(Path::new("a.jpeg")), "images");
        assert_eq!(media_subfolder(Path::new("a.otf")), "fonts");
        assert_eq!(media_subfolder(Path::new("a.srt")), "subtitles");
        assert_eq!(media_subfolder(Path::new("a.cube")), "other");
        assert_eq!(media_subfolder(Path::new("noextension")), "other");
    }

    #[test]
    fn media_is_copied_once_with_names_kept_and_collisions_numbered() {
        let dir = scratch("copy");
        let a = write(&dir.join("in/one/clip.mp4"), b"first");
        let b = write(&dir.join("in/two/clip.mp4"), b"second file");
        let font = write(&dir.join("in/f.ttf"), b"font");
        let mut text = clip(engine::TEXT_SOURCE);
        let mut content = engine::TextContent::new("Hi", 0.1);
        content.font = FontRef::File { path: font.clone() };
        text.text = Some(content);
        let mut project = project(vec![clip(&a), clip(&a), clip(&b), text, clip("asset:sticker/mine/a.png"), clip(&dir.join("in/gone.mp4").to_string_lossy())]);
        project.motion_tracks.push(MotionTrack { kind: Default::default(), id: 1, media_path: a.clone(), aspect: 1.0, samples: Vec::new() });
        let mut project = project.layered();
        let file = dir.join("work/film.json");
        let report = bundle_media(&project, &file);
        let media = dir.join("work/film.bundle/media");
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.written, 3, "one copy for the clip used twice");
        assert_eq!(report.missing, vec![dir.join("in/gone.mp4").to_string_lossy().into_owned()]);
        assert_eq!(fs::read(media.join("video/clip.mp4")).unwrap(), b"first");
        assert_eq!(fs::read(media.join("video/clip (2).mp4")).unwrap(), b"second file");
        assert_eq!(fs::read(media.join("fonts/f.ttf")).unwrap(), b"font");
        assert!(!report.relocated.keys().any(|from| from.starts_with("asset:")));

        relocate(&mut project, &report.relocated).unwrap();
        let clips = &project.tracks[0].clips;
        assert_eq!(Path::new(&clips[0].source), std::path::absolute(media.join("video/clip.mp4")).unwrap());
        assert_eq!(clips[0].source, clips[1].source);
        assert_eq!(project.motion_tracks[0].media_path, clips[0].source, "the motion track follows its clip");
        assert!(clips[2].source.ends_with("clip (2).mp4"));
        assert!(matches!(&clips[3].text.as_ref().unwrap().font, FontRef::File { path } if path.ends_with("f.ttf") && path.contains("film.bundle")));
        assert_eq!(clips[4].source, "asset:sticker/mine/a.png");

        // Saved again: everything is in the bundle already, so nothing moves.
        let again = bundle_media(&project, &file);
        assert_eq!((again.written, again.relocated.len()), (0, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_up_to_date_copy_is_kept_and_a_changed_file_gets_a_new_name() {
        let dir = scratch("unchanged");
        let a = write(&dir.join("in/clip.mp4"), b"first");
        let file = dir.join("film.json");
        let project = project(vec![clip(&a)]);
        assert_eq!(bundle_media(&project, &file).written, 1);
        let second = bundle_media(&project, &file);
        assert_eq!(second.written, 0, "the copy is up to date");
        assert!(second.relocated[&a].ends_with("clip.mp4"));

        // A different file of the same name, not a hard link of the copy.
        fs::remove_file(&a).unwrap();
        write(&dir.join("in/clip.mp4"), b"another one");
        let third = bundle_media(&project, &file);
        assert_eq!(third.written, 1);
        assert!(third.relocated[&a].ends_with("clip (2).mp4"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Waits for `job` to end.
    fn finished(job: &BundleJob) -> Option<BundleOutcome> {
        let started = std::time::Instant::now();
        loop {
            if let Some(outcome) = job.poll() {
                return outcome;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "the job did not end");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn a_bundle_job_copies_on_its_own_thread_and_reports_its_files() {
        let dir = scratch("job");
        let a = write(&dir.join("in/a.mp4"), b"first");
        let b = write(&dir.join("in/b.wav"), b"second");
        let file = dir.join("work/film.json");
        let (woken, wake) = channel();
        let caller = std::thread::current().id();
        // Woken after the first file, then once done.
        let job = BundleJob::start(project(vec![clip(&a), clip(&b)]).layered(), ProjectPaths::new(&file, Vec::new()), file.clone(), move || {
            let _ = woken.send(std::thread::current().id());
        })
        .expect("a job");
        let outcome = finished(&job).expect("not cancelled");
        assert_ne!(wake.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), caller, "the copy ran on another thread");
        assert!(wake.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "and woke the window again at the end");
        assert!(outcome.report.failed.is_empty(), "{:?}", outcome.report.failed);
        assert_eq!(outcome.report.written, 2);
        assert_eq!(outcome.packs, Ok(0));
        assert_eq!(job.progress(), (2, 2));
        assert!(dir.join("work/film.bundle/media/video/a.mp4").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_bundle_job_stops_before_the_next_file_and_reports_nothing() {
        let dir = scratch("job-cancel");
        let a = write(&dir.join("in/a.mp4"), b"first");
        let file = dir.join("work/film.json");
        let progress = BundleProgress::default();
        assert!(bundle_media_with(&project(vec![clip(&a)]), &file, &progress, &AtomicBool::new(true), &|| {}).is_none());
        assert!(!dir.join("work/film.bundle/media/video/a.mp4").exists(), "nothing was placed");
        assert_eq!(progress.counts(), (0, 1));
        let (woken, _wake) = channel();
        let job = BundleJob::start(project(vec![clip(&a)]), ProjectPaths::new(&file, Vec::new()), file.clone(), move || {
            let _ = woken.send(());
        })
        .expect("a job");
        job.cancel();
        // Cancelled at once or finished first: either way the job ends.
        let _ = finished(&job);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_added_after_the_copy_is_found_outside_the_bundle() {
        let dir = scratch("outside");
        let a = write(&dir.join("in/a.mp4"), b"first");
        let file = dir.join("work/film.json");
        let mut project = project(vec![clip(&a)]).layered();
        let report = bundle_media(&project, &file);
        relocate(&mut project, &report.relocated).unwrap();
        assert!(files_outside_bundle(&project, &file).is_empty(), "everything is in the bundle");
        let late = write(&dir.join("in/late.wav"), b"added meanwhile");
        project.tracks[0].clips.push(clip(&late));
        assert_eq!(files_outside_bundle(&project, &file), vec![late]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_block_copy_stops_when_cancelled_and_keeps_the_time_otherwise() {
        let dir = scratch("stoppable");
        let from = dir.join("big.bin");
        let bytes: Vec<u8> = (0..COPY_BLOCK + 10).map(|i| i as u8).collect();
        fs::write(&from, &bytes).unwrap();
        let error = copy_stoppable(&from, &dir.join("stopped.bin"), &AtomicBool::new(true)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        let to = dir.join("copy.bin");
        copy_stoppable(&from, &to, &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::read(&to).unwrap(), bytes);
        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), fs::metadata(&from).unwrap().modified().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_on_the_same_volume_is_hard_linked() {
        let dir = scratch("link");
        let a = write(&dir.join("in/song.mp3"), b"la la");
        let file = dir.join("film.json");
        let report = bundle_media(&project(vec![clip(&a)]), &file);
        assert_eq!(report.written, 1);
        let copy = PathBuf::from(&report.relocated[&a]);
        // Writing through one name shows through the other only when both name one file.
        use std::io::Write;
        fs::OpenOptions::new().append(true).open(&a).unwrap().write_all(b"!").unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"la la!", "the copy is a hard link of the source");
        let _ = fs::remove_dir_all(&dir);
    }
}
