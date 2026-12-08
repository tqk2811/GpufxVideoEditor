//! Scene cut detection of a part of a video file, each run on a thread of its own. The pictures are
//! read small and about [`SAMPLE_RATE`] times a second; each is reduced to a luma histogram and a
//! cut is where the histogram jumps far above the usual change around it. Nothing here touches the
//! project: the caller splits the clip or adds markers at the cuts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use d3d12_backend::FrameSampler;
use engine::{Time, TICKS_PER_SECOND};

/// Height of the pictures read: enough for a histogram, cheap to scale to.
const ANALYSIS_HEIGHT: u32 = 72;
/// Pictures looked at per second of source.
pub const SAMPLE_RATE: i64 = 10;
/// Bins of the luma histogram.
const BINS: usize = 32;
/// The shortest scene: a jump closer than this to the previous cut (or to either end of the range)
/// is not a cut.
pub const MIN_SCENE: Time = Time::from_ticks(TICKS_PER_SECOND / 2);
/// A cut changes at least this part of the histogram (0 to 1).
const MIN_CHANGE: f32 = 0.3;
/// A cut changes at least this many times the mean change of the pictures around it, plus
/// [`MARGIN`]; this keeps fast motion and flashes of a busy scene from counting.
const RATIO: f32 = 3.0;
const MARGIN: f32 = 0.05;
/// Pictures on each side whose change makes the local mean.
const WINDOW: usize = 6;

/// The luma histogram of an RGBA picture, its bins summing to 1.
pub fn luma_histogram(rgba: &[u8]) -> [f32; BINS] {
    let mut bins = [0u32; BINS];
    let mut total = 0u32;
    for pixel in rgba.chunks_exact(4) {
        let luma = (u32::from(pixel[0]) * 54 + u32::from(pixel[1]) * 183 + u32::from(pixel[2]) * 19) >> 8;
        bins[(luma as usize * BINS / 256).min(BINS - 1)] += 1;
        total += 1;
    }
    let mut out = [0.0; BINS];
    if total > 0 {
        for (slot, count) in out.iter_mut().zip(bins) {
            *slot = count as f32 / total as f32;
        }
    }
    out
}

/// How far apart two histograms are, from 0 (the same) to 1 (no common bin).
pub fn histogram_distance(a: &[f32; BINS], b: &[f32; BINS]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() * 0.5
}

/// The cuts among `changes`: each entry is a picture's source time and how far it is from the one
/// before. A cut is a local peak of change of at least [`MIN_CHANGE`] and [`RATIO`] times the mean
/// change of the [`WINDOW`] pictures on each side (plus [`MARGIN`]), at least `min_scene` after
/// `from` and the previous cut and before `to`. Gives the times of the first pictures of the new
/// scenes, in order.
pub fn detect_cuts(changes: &[(Time, f32)], from: Time, to: Time, min_scene: Time) -> Vec<Time> {
    let mut cuts = Vec::new();
    let mut last = from;
    for (index, &(at, change)) in changes.iter().enumerate() {
        if change < MIN_CHANGE {
            continue;
        }
        let low = index.saturating_sub(WINDOW);
        let high = (index + WINDOW + 1).min(changes.len());
        let around: Vec<f32> = (low..high).filter(|&other| other != index).map(|other| changes[other].1).collect();
        let mean = if around.is_empty() { 0.0 } else { around.iter().sum::<f32>() / around.len() as f32 };
        let peak = index.checked_sub(1).is_none_or(|before| changes[before].1 <= change) && changes.get(index + 1).is_none_or(|after| after.1 < change);
        let spaced = at.checked_sub(last).is_some_and(|gap| gap >= min_scene) && to.checked_sub(at).is_some_and(|rest| rest >= min_scene);
        if peak && spaced && change >= mean * RATIO + MARGIN {
            cuts.push(at);
            last = at;
        }
    }
    cuts
}

/// Reads source `from` to `to` of the video of `path` and finds its cuts, see [`detect_cuts`].
/// `None` when cancelled.
pub fn analyze_file(path: &Path, from: Time, to: Time, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Option<Result<Vec<Time>, String>> {
    let mut sampler = match FrameSampler::open(path, ANALYSIS_HEIGHT) {
        Ok(sampler) => sampler,
        Err(error) => return Some(Err(error)),
    };
    let step = TICKS_PER_SECOND / SAMPLE_RATE;
    let span = to.ticks().saturating_sub(from.ticks()).max(1) as f32;
    let cancelled = || cancel.load(Ordering::Relaxed);
    let mut changes = Vec::new();
    let mut previous: Option<(Time, [f32; BINS])> = None;
    let mut at = from;
    while at < to {
        if cancelled() {
            return None;
        }
        let (picture, shown) = match sampler.timed_picture_at(at, &cancelled) {
            Ok(found) => found,
            Err(_) if cancelled() => return None,
            // Past the last frame the stream has nothing new to show.
            Err(_) if previous.is_some() => break,
            Err(error) => return Some(Err(format!("{error:?}"))),
        };
        if shown >= to {
            break;
        }
        // The same frame again (a rate below SAMPLE_RATE) adds nothing.
        if previous.is_none_or(|(time, _)| shown > time) {
            let histogram = luma_histogram(&picture.rgba);
            if let Some((_, before)) = &previous {
                changes.push((shown, histogram_distance(before, &histogram)));
            }
            previous = Some((shown, histogram));
        }
        progress((shown.ticks().saturating_sub(from.ticks()) as f32 / span).clamp(0.0, 1.0));
        at = Time::from_ticks(at.ticks().saturating_add(step).max(shown.ticks().saturating_add(1)));
    }
    Some(Ok(detect_cuts(&changes, from, to, MIN_SCENE)))
}

/// The timeline times at which `clip` shows the source times `cuts`, strictly inside the clip, in
/// order.
pub fn timeline_cuts(clip: &engine::Clip, cuts: &[Time]) -> Vec<Time> {
    let end = clip.end().unwrap_or(Time::MAX);
    let mut times: Vec<Time> = cuts.iter().filter(|&&cut| clip.plays_source(cut)).map(|&cut| clip.timeline_time_of(cut)).filter(|&at| at > clip.start && at < end).collect();
    times.sort_unstable();
    times.dedup();
    times
}

/// Where the detection of a range stands.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneStatus {
    Idle,
    /// Running, this far from 0 to 1.
    Running(f32),
    /// The source times of the cuts.
    Ready(Arc<Vec<Time>>),
    Failed(String),
}

/// What is detected: source `from` to `to` of the file at `path`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SceneRange {
    pub path: PathBuf,
    pub from: Time,
    pub to: Time,
}

#[derive(Default)]
struct Shared {
    progress: AtomicU32,
    cancel: AtomicBool,
    /// `None` while it runs; `Some(None)` when it was cancelled.
    result: Mutex<Option<Option<Result<Vec<Time>, String>>>>,
    done: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The scene detections of this session, by range. A finished one stays known until the range is
/// started again after a failure or cancelled.
#[derive(Default)]
pub struct SceneDetector {
    jobs: HashMap<SceneRange, Arc<Shared>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SceneDetector {
    /// Called from a detection thread when it has finished, so a window repaints.
    pub fn set_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.waker = Some(waker);
    }

    pub fn status(&self, range: &SceneRange) -> SceneStatus {
        let Some(shared) = self.jobs.get(range) else { return SceneStatus::Idle };
        match &*lock(&shared.result) {
            None => SceneStatus::Running(f32::from_bits(shared.progress.load(Ordering::Relaxed))),
            Some(None) => SceneStatus::Idle,
            Some(Some(Ok(cuts))) => SceneStatus::Ready(Arc::new(cuts.clone())),
            Some(Some(Err(message))) => SceneStatus::Failed(message.clone()),
        }
    }

    /// Starts detecting `range` unless it runs or is known already; a failed or cancelled one starts
    /// again. Gives the status after that.
    pub fn start(&mut self, range: &SceneRange) -> SceneStatus {
        if matches!(self.status(range), SceneStatus::Running(_) | SceneStatus::Ready(_)) {
            return self.status(range);
        }
        let shared = Arc::new(Shared::default());
        self.jobs.insert(range.clone(), shared.clone());
        let (path, from, to) = (range.path.clone(), range.from, range.to);
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                analyze_file(&path, from, to, &shared.cancel, &mut |value| shared.progress.store(value.to_bits(), Ordering::Relaxed))
            }))
            .unwrap_or_else(|_| Some(Err("the detection stopped on an internal error".to_owned())));
            *lock(&shared.result) = Some(result);
            shared.done.notify_all();
            if let Some(waker) = waker {
                waker();
            }
        });
        self.status(range)
    }

    /// [`SceneDetector::start`] and waits for the end.
    pub fn wait(&mut self, range: &SceneRange) -> SceneStatus {
        self.start(range);
        if let Some(shared) = self.jobs.get(range) {
            let mut result = lock(&shared.result);
            while result.is_none() {
                result = shared.done.wait(result).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
        self.status(range)
    }

    /// Stops the detection of `range` and forgets it.
    pub fn cancel(&mut self, range: &SceneRange) {
        if let Some(shared) = self.jobs.remove(range) {
            shared.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Whether any detection runs.
    pub fn running(&self) -> bool {
        self.jobs.values().any(|shared| lock(&shared.result).is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(tenths: i64) -> Time {
        Time::from_ticks(tenths * TICKS_PER_SECOND / 10)
    }

    /// Changes of pictures every 0.1 s from 0.1 s: small noise, with `jumps` at the given tenths.
    fn changes(count: i64, jumps: &[(i64, f32)]) -> Vec<(Time, f32)> {
        (1..=count).map(|i| (s(i), jumps.iter().find(|(at, _)| *at == i).map_or(0.02 + (i % 3) as f32 * 0.01, |(_, change)| *change))).collect()
    }

    #[test]
    fn histograms_of_flat_pictures_are_far_apart_and_the_same_one_is_not() {
        let black = luma_histogram(&[0, 0, 0, 255].repeat(16));
        let white = luma_histogram(&[255, 255, 255, 255].repeat(16));
        assert!((black.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert_eq!(histogram_distance(&black, &white), 1.0);
        assert_eq!(histogram_distance(&black, &black), 0.0);
    }

    #[test]
    fn clear_jumps_are_cuts_and_noise_is_not() {
        let found = detect_cuts(&changes(100, &[(30, 0.8), (70, 0.6)]), Time::ZERO, s(101), MIN_SCENE);
        assert_eq!(found, vec![s(30), s(70)]);
    }

    #[test]
    fn a_jump_in_a_busy_scene_or_below_the_floor_is_no_cut() {
        // Changes around 0.3 everywhere: a jump to 0.7 is not three times the usual change.
        let busy: Vec<(Time, f32)> = (1..=60).map(|i| (s(i), if i == 30 { 0.7 } else { 0.3 })).collect();
        assert!(detect_cuts(&busy, Time::ZERO, s(61), MIN_SCENE).is_empty());
        assert!(detect_cuts(&changes(60, &[(30, 0.25)]), Time::ZERO, s(61), MIN_SCENE).is_empty());
    }

    #[test]
    fn cuts_keep_the_shortest_scene_apart_and_away_from_the_ends() {
        // 3.0 s and 3.3 s are closer than 0.5 s: the first stays. 0.2 s is too near the start and
        // 9.8 s too near the end.
        let found = detect_cuts(&changes(99, &[(2, 0.9), (30, 0.9), (33, 0.9), (60, 0.9), (98, 0.9)]), Time::ZERO, s(100), MIN_SCENE);
        assert_eq!(found, vec![s(30), s(60)]);
    }

    #[test]
    fn cuts_land_on_the_timeline_through_the_trim_and_position_of_the_clip() {
        // At 10 s on the timeline, playing its source from 2 s for 5 s.
        let clip = engine::Clip { start: s(100), source_in: s(20), duration: s(50), ..serde_json::from_str(r#"{"source":"a.mp4","start":0,"source_in":0,"duration":1}"#).unwrap() };
        assert_eq!(timeline_cuts(&clip, &[s(10), s(40), s(30), s(80)]), vec![s(110), s(120)]);
    }

    #[test]
    fn of_two_jumps_side_by_side_the_higher_one_is_the_cut() {
        let found = detect_cuts(&changes(60, &[(30, 0.5), (31, 0.9)]), Time::ZERO, s(61), MIN_SCENE);
        assert_eq!(found, vec![s(31)]);
    }
}
