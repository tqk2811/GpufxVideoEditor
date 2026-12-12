//! Export in a child process: `gpufx-render --progress json` renders the project, so a crash there
//! does not take the editor down. A lost device is not proven isolated: an adapter reset can hit
//! several processes. [`child`] runs it; this module holds what the UI needs and the thread that
//! follows the child. The render path itself is `d3d12_backend::ExportJob`.
//!
//! The preview and playback still stop during an export: the child needs the GPU memory and video
//! decoders too, and editing stays off because the export shows the project it started with.

pub mod child;
pub mod machine;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use d3d12_backend::{needs_gpl, EncoderChoice, ExportJob, ExportReport, VideoCodec};
use engine::{frame_count, Project};

use crate::i18n::Message;

pub use child::sibling_render_exe;
pub use machine::ExportOutcome;

/// How long closing the app waits for a cancelled export to stop.
const DROP_WAIT: Duration = Duration::from_secs(2);

/// Frames written so far, of the frames in the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportProgress {
    pub done: i64,
    pub total: i64,
}

impl ExportProgress {
    pub fn fraction(&self) -> f32 {
        if self.total <= 0 {
            return 0.0;
        }
        (self.done.clamp(0, self.total) as f64 / self.total as f64) as f32
    }
}

/// Why the project cannot be exported as it is, if so: nothing to export, or a clip whose audio
/// filter cannot play (a missing pack, plugin values the plugin does not take, or a plugin that
/// failed; each plugin is started once here so a failing init shows before the export). The user
/// must remove or fix those filters first (user chốt 2026-12-11).
pub fn export_blocker(project: &Project) -> Option<Message> {
    if frame_count(project) <= 0 {
        return Some(Message::NothingToExport);
    }
    let problems = engine::audio_filter_problems(project, &engine::audio_filters(), true);
    (!problems.is_empty()).then(|| Message::ExportAudioFilterBlocked(problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderOption {
    pub label: Message,
    pub choice: EncoderChoice,
    pub codec: VideoCodec,
    pub available: bool,
}

/// What is known about one encoder of this FFmpeg build on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderStatus {
    /// It opened in a test (`d3d12_backend::encoder_available`).
    Available,
    /// The build has it; the test has not finished yet.
    Probing,
    /// The build has it but it does not open here: no such GPU, or its driver refused.
    Unavailable,
    /// The build does not have it.
    Missing,
}

/// For each codec, Auto and every encoder it tries, in that order, each marked with `status`.
/// Only Auto and the available encoders can be picked.
pub fn encoder_options(status: impl Fn(&str) -> EncoderStatus, gpl: bool) -> Vec<EncoderOption> {
    let mut options = Vec::new();
    for codec in VideoCodec::ALL {
        options.push(EncoderOption { label: Message::EncoderAuto, choice: EncoderChoice::Auto(codec), codec, available: true });
        for &name in codec.auto_order() {
            let state = status(name);
            let label = match state {
                EncoderStatus::Available => Message::Technical(name.to_owned()),
                EncoderStatus::Probing => Message::EncoderProbing(name.to_owned()),
                EncoderStatus::Unavailable => Message::EncoderUnavailable(name.to_owned()),
                EncoderStatus::Missing if needs_gpl(name) && !gpl => Message::EncoderNeedsGpl(name.to_owned()),
                EncoderStatus::Missing => Message::EncoderMissing(name.to_owned()),
            };
            options.push(EncoderOption { label, choice: EncoderChoice::Named(name.to_owned()), codec, available: state == EncoderStatus::Available });
        }
    }
    options
}

/// The display name of a codec.
pub fn codec_label(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::Hevc => "HEVC (H.265)",
    }
}

/// The index in `options` of the same choice as `options_before[selected]`, else of the Auto of
/// its codec, else 0: the selection survives a new list, such as the one after the probes.
pub fn reselect(options: &[EncoderOption], options_before: &[EncoderOption], selected: usize) -> usize {
    let Some(before) = options_before.get(selected) else { return 0 };
    let same = options.iter().position(|option| option.choice == before.choice && option.available);
    same.or_else(|| options.iter().position(|option| option.choice == EncoderChoice::Auto(before.codec))).unwrap_or(0)
}

/// The status line after a finished export. A project without an audio output has no audio stream,
/// exactly as the CLI writes it.
pub fn finished_message(report: &ExportReport, out: &Path, has_audio: bool) -> Message {
    let (frames, path, encoder) = (report.frames, out.display().to_string(), report.encoder.clone());
    if has_audio {
        Message::ExportFinished { frames, path, encoder }
    } else {
        Message::ExportFinishedSilent { frames, path, encoder }
    }
}

/// What the status line says once an export of `project` to `out` finished with `finished`: a
/// warning instead when template slots with no media were left out of it.
/// A template slot with no media that an export leaves out, as an agent is told of it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EmptySlot {
    /// The number of the slot, shown on its placeholder.
    pub index: u32,
    /// The key of its label in the template's language files, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_key: Option<String>,
    pub track: usize,
    pub clip: usize,
    /// Where the clip starts on the timeline, and how long it lasts, in ticks.
    pub start: engine::Time,
    pub duration: engine::Time,
}

/// The template slots with no media an export of `project` leaves out (see [`engine::empty_slots`]).
pub fn empty_slot_list(project: &Project) -> Vec<EmptySlot> {
    engine::empty_slots(project)
        .into_iter()
        .filter_map(|key| {
            let clip = project.tracks.get(key.track)?.clips.get(key.clip)?;
            let slot = clip.slot.as_ref()?;
            Some(EmptySlot { index: slot.index, label_key: slot.label_key.clone(), track: key.track, clip: key.clip, start: clip.start, duration: clip.duration })
        })
        .collect()
}

pub fn finished_status(finished: Message, out: &Path, project: &Project) -> crate::editor::Status {
    match engine::empty_slots(project).len() {
        0 => crate::editor::Status::Info(finished),
        count => crate::editor::Status::Warning(Message::ExportLeftEmptySlots { count, path: out.display().to_string() }),
    }
}

pub struct ExportWorker {
    done: Arc<AtomicI64>,
    total: i64,
    cancel: Arc<AtomicBool>,
    outcome: Arc<Mutex<Option<ExportOutcome>>>,
    handle: Option<JoinHandle<()>>,
}

impl ExportWorker {
    /// Runs `job` through the renderer at `tool` once `preview_released` has fired, so the child
    /// and the preview do not hold GPU memory at the same time. `wake` is called when it ends.
    pub fn start(job: ExportJob, package_roots: Vec<PathBuf>, tool: PathBuf, preview_released: Receiver<()>, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::spawn(job, package_roots, tool, preview_released, wake, child::run_child)
    }

    /// Like [`Self::start`] for a server with no window: see [`child::run_child_headless`].
    pub fn start_headless(job: ExportJob, package_roots: Vec<PathBuf>, tool: PathBuf, preview_released: Receiver<()>, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::spawn(job, package_roots, tool, preview_released, wake, child::run_child_headless)
    }

    fn spawn(job: ExportJob, package_roots: Vec<PathBuf>, tool: PathBuf, preview_released: Receiver<()>, wake: impl Fn() + Send + 'static, run: fn(&ExportJob, &[PathBuf], &Path, &AtomicBool, &AtomicI64, Duration) -> ExportOutcome) -> Result<Self, String> {
        let total = frame_count(&job.project);
        let done: Arc<AtomicI64> = Arc::default();
        let cancel: Arc<AtomicBool> = Arc::default();
        let outcome: Arc<Mutex<Option<ExportOutcome>>> = Arc::default();
        let (thread_done, thread_cancel, thread_outcome) = (done.clone(), cancel.clone(), outcome.clone());
        let handle = thread::Builder::new().name("export".to_owned()).spawn(move || {
            // Waits for the preview to drop its decoders and images; an error only means it is gone.
            let _ = preview_released.recv();
            let outcome_of = catch_unwind(AssertUnwindSafe(|| run(&job, &package_roots, &tool, &thread_cancel, &thread_done, child::CANCEL_GRACE)));
            let result = outcome_of.unwrap_or_else(|_| ExportOutcome::Failed(Message::ExportFailed("the export thread hit an internal error".to_owned())));
            *thread_outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
            wake();
        });
        let handle = handle.map_err(|e| format!("the export thread could not start: {e}"))?;
        Ok(Self { done, total, cancel, outcome, handle: Some(handle) })
    }

    pub fn progress(&self) -> ExportProgress {
        ExportProgress { done: self.done.load(Ordering::SeqCst), total: self.total }
    }

    /// Asks the export to stop; [`Self::poll`] reports when it has.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// The outcome, once the child and the thread have finished.
    pub fn poll(&mut self) -> Option<ExportOutcome> {
        let outcome = self.outcome.lock().unwrap_or_else(|p| p.into_inner()).take()?;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        Some(outcome)
    }
}

impl Drop for ExportWorker {
    /// Runs on the UI thread as the app closes, so the wait is bounded. A thread still following a
    /// stuck child is left behind; the job object stops that child when the app exits.
    fn drop(&mut self) {
        self.cancel();
        let Some(handle) = self.handle.take() else { return };
        let started = Instant::now();
        while !handle.is_finished() {
            if started.elapsed() >= DROP_WAIT {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = handle.join();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use engine::{Clip, Output, Time, Track, TrackKind, SUPPORTED_VERSION};

    #[test]
    fn progress_is_a_fraction_even_with_no_frames() {
        assert_eq!(ExportProgress { done: 45, total: 90 }.fraction(), 0.5);
        assert_eq!(ExportProgress { done: 0, total: 0 }.fraction(), 0.0);
        assert_eq!(ExportProgress { done: 91, total: 90 }.fraction(), 1.0);
    }

    fn project(video: bool) -> Project {
        let clip = Clip { origin: Default::default(), source: "a.mp4".into(), start: Time::ZERO, source_in: Time::ZERO, duration: Time::from_ticks(9000), effects: Vec::new(), gain_db: 0.0, muted: false, fade_in: Time::ZERO, fade_out: Time::ZERO, speed: 1.0, placement: None, motion: Default::default(), text: None, animation: Default::default(), denoise: Default::default(), voice: Default::default(), audio_filter: None, audio_filter_params: Default::default(), reverse: false, matte: Default::default(), follow: None, lock: None, censor: None, slot: None, crop: None, ramp: None, freeze: false };
        let kind = if video { TrackKind::Video } else { TrackKind::Audio };
        Project { version: SUPPORTED_VERSION, output: Output { width: 16, height: 16, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![Track { origin: Default::default(), kind, clips: vec![clip], transitions: Vec::new(), locked: false, hidden: false, subtitle: None }], markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), layer_origin: Default::default(), template: None }
    }

    /// A video clip, then slot 3 (label `intro`) with no media from 0.3 s, then a filled slot.
    pub(crate) fn project_with_empty_slot() -> Project {
        let mut project = project(true);
        let filled = project.tracks[0].clips[0].clone();
        let mut empty = filled.clone();
        empty.source.clear();
        empty.start = Time::from_ticks(9000);
        empty.slot = Some(engine::ClipSlot { index: 3, kind: engine::SlotKind::Media, label_key: Some("intro".to_owned()), aspect: None });
        let mut full = filled;
        full.start = Time::from_ticks(18000);
        full.slot = Some(engine::ClipSlot { index: 4, kind: engine::SlotKind::Video, label_key: None, aspect: None });
        project.tracks[0].clips.extend([empty, full]);
        project
    }

    #[test]
    fn an_export_that_left_empty_slots_out_warns() {
        let finished = Message::ExportCancelled;
        let mut with_slot = project(true);
        assert_eq!(finished_status(finished.clone(), Path::new("o.mp4"), &with_slot), crate::editor::Status::Info(finished.clone()));
        assert!(empty_slot_list(&with_slot).is_empty());
        let clip = &mut with_slot.tracks[0].clips[0];
        clip.source.clear();
        clip.slot = Some(engine::ClipSlot { index: 1, kind: engine::SlotKind::Video, label_key: None, aspect: None });
        assert_eq!(finished_status(finished, Path::new("o.mp4"), &with_slot), crate::editor::Status::Warning(Message::ExportLeftEmptySlots { count: 1, path: "o.mp4".to_owned() }));
        let listed = empty_slot_list(&project_with_empty_slot());
        assert_eq!(listed, vec![EmptySlot { index: 3, label_key: Some("intro".to_owned()), track: 0, clip: 1, start: Time::from_ticks(9000), duration: Time::from_ticks(9000) }], "a filled slot is not listed");
    }

    #[test]
    fn a_clip_whose_audio_filter_cannot_play_blocks_the_export_naming_it() {
        let mut broken = project(true);
        broken.tracks[0].clips[0].audio_filter = Some("gone-pack/item".to_owned());
        let Some(Message::ExportAudioFilterBlocked(detail)) = export_blocker(&broken) else { panic!("blocked") };
        assert!(detail.contains("track 0, clip 0, audio filter gone-pack/item") && detail.contains("not installed"), "{detail}");
        broken.tracks[0].clips[0].audio_filter = None;
        broken.tracks[0].clips[0].audio_filter_params.insert("gain".to_owned(), 1.0);
        assert!(matches!(export_blocker(&broken), Some(Message::ExportAudioFilterBlocked(_))), "values without a filter");
    }

    #[test]
    fn a_timeline_without_frames_cannot_be_exported() {
        let mut empty = project(true);
        empty.tracks[0].clips.clear();
        assert_eq!(export_blocker(&empty), Some(Message::NothingToExport));
        assert_eq!(export_blocker(&project(true)), None);
        assert_eq!(export_blocker(&project(false)), None, "audio alone exports over a black picture");
    }

    fn status_except(missing: &'static [&'static str]) -> impl Fn(&str) -> EncoderStatus {
        move |name| if missing.contains(&name) { EncoderStatus::Missing } else { EncoderStatus::Available }
    }

    #[test]
    fn the_lgpl_build_says_libx264_and_libx265_need_gpl() {
        let options = encoder_options(status_except(&["libx264", "libx265"]), false);
        for name in ["libx264", "libx265"] {
            let option = options.iter().find(|o| o.choice == EncoderChoice::Named(name.into())).unwrap();
            assert!(!option.available);
            assert_eq!(option.label, Message::EncoderNeedsGpl(name.to_owned()));
        }
        assert!(options[0].available, "Auto is always offered");
    }

    #[test]
    fn a_missing_encoder_in_the_gpl_build_is_not_blamed_on_the_license() {
        let options = encoder_options(|_| EncoderStatus::Missing, true);
        let x264 = options.iter().find(|o| o.choice == EncoderChoice::Named("libx264".into())).unwrap();
        assert_eq!(x264.label, Message::EncoderMissing("libx264".to_owned()));
    }

    #[test]
    fn each_codec_lists_auto_first_then_its_encoders_and_only_available_ones_can_be_picked() {
        let options = encoder_options(|name| if name.ends_with("_amf") { EncoderStatus::Unavailable } else if name.ends_with("_qsv") { EncoderStatus::Probing } else { EncoderStatus::Available }, true);
        let hevc: Vec<&EncoderOption> = options.iter().filter(|o| o.codec == VideoCodec::Hevc).collect();
        assert_eq!(hevc[0].choice, EncoderChoice::Auto(VideoCodec::Hevc));
        assert_eq!(hevc[1].choice, EncoderChoice::Named("hevc_nvenc".into()));
        assert!(hevc.iter().all(|o| o.choice == EncoderChoice::Auto(VideoCodec::Hevc) || VideoCodec::of_encoder(match &o.choice { EncoderChoice::Named(n) => n, _ => "" }) == Some(VideoCodec::Hevc)));
        let amf = options.iter().find(|o| o.choice == EncoderChoice::Named("h264_amf".into())).unwrap();
        assert_eq!((amf.available, &amf.label), (false, &Message::EncoderUnavailable("h264_amf".into())));
        let qsv = options.iter().find(|o| o.choice == EncoderChoice::Named("hevc_qsv".into())).unwrap();
        assert_eq!((qsv.available, &qsv.label), (false, &Message::EncoderProbing("hevc_qsv".into())));
    }

    #[test]
    fn the_selection_survives_the_probe_results_or_falls_back_to_auto_of_its_codec() {
        let probing = encoder_options(|_| EncoderStatus::Probing, true);
        let probed = encoder_options(|name| if name == "hevc_nvenc" { EncoderStatus::Unavailable } else { EncoderStatus::Available }, true);
        let auto_hevc = probing.iter().position(|o| o.choice == EncoderChoice::Auto(VideoCodec::Hevc)).unwrap();
        assert_eq!(reselect(&probed, &probing, auto_hevc), auto_hevc);
        let nvenc = probed.iter().position(|o| o.choice == EncoderChoice::Named("hevc_nvenc".into())).unwrap();
        assert_eq!(reselect(&probed, &probed, nvenc), auto_hevc, "an encoder that does not open falls back to Auto");
        let x264 = probed.iter().position(|o| o.choice == EncoderChoice::Named("libx264".into())).unwrap();
        assert_eq!(reselect(&probed, &probed, x264), x264);
        assert_eq!(reselect(&probed, &[], 3), 0);
    }

    #[test]
    fn a_project_without_audio_output_says_so_after_export() {
        let report = ExportReport { encoder: "h264_nvenc".into(), frames: 3, audio_samples: 0, clamped_samples: 0, pcm_sha256: None };
        assert!(matches!(finished_message(&report, Path::new("a.mp4"), false), Message::ExportFinishedSilent { .. }));
        assert!(matches!(finished_message(&report, Path::new("a.mp4"), true), Message::ExportFinished { .. }));
    }
}
