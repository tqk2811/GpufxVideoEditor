//! Pitch-preserving time stretch for clips at another speed: WSOLA over decoded stereo.
//!
//! # Why this is not a filter
//!
//! FFmpeg's `atempo` would need libavfilter in both builds, a chain of stages below 0.5x, and a
//! graph restart after every seek. The result is also the only state the mixer would keep across
//! blocks. Here the output is a function of the source audio and the clip alone, with no history:
//! a block mixed after a seek, or split differently, is bit for bit what a sequential export
//! writes, as long as the source gives the same samples for a position however it is reached. The
//! file decoder does for 48 kHz sources; after a seek it restarts the resampler for the others, so
//! those can differ slightly from a sequential read.
//!
//! # Method
//!
//! A grain of [`GRAIN`] samples is laid down every [`HOP`] timeline samples of the clip, under a
//! Hann window, so the windows add up to one. Grain `m` is centred at timeline sample `m * HOP` of
//! the clip and reads the source around its nominal position `floor(m * HOP * speed)`; picture
//! and sound therefore share one mapping and cannot drift. Within [`SEARCH`] samples of that
//! position, the grain starts where it best continues the previous grain.
//!
//! A grain reaching outside the source adds nothing, and the samples it would have covered are
//! scaled back up by the window weights of the grains that do reach them, so the level holds up
//! to the very first and last sample of the file.
//!
//! Every [`KEY_INTERVAL`] grains the position is the nominal one, so the alignment of any grain
//! depends on at most [`KEY_INTERVAL`] grains before it, and a seek replays only those. Grain
//! positions are kept between blocks, which is only memoisation: rebuilding them gives the same
//! numbers. A clip cut in two starts a new grid at each half. A key grain is not in phase with
//! the grain before it, and where the two overlap the level is held by dividing out what their
//! correlation says they cancel, so the join is a phase jump and no dip.
//!
//! # Pitch shift
//!
//! A clip with a voice pitch shift of ratio `r` goes through the same stretcher once: the grains
//! build a signal `r` times longer than the clip, at the clip speed divided by `r`, and timeline
//! sample `k` reads that signal at `k * r` with a cubic. Speed and pitch therefore cost one pass,
//! and the result is still a function of the source and the clip alone. The cubic does not filter
//! before it drops samples, so a shift upward folds content above `24 kHz / r` back down; for
//! voices, whose energy lies far lower, that is not audible.

use std::collections::{HashMap, VecDeque};
use std::f32::consts::PI;

use crate::audio_mix::AudioSource;
use crate::denoise::DenoiseCache;
use crate::audio_schedule::{AudioSegment, MIX_CHANNELS};
use crate::project::SPEED_SCALE;
use crate::render::{ClipKey, RenderError};

/// Length of a grain: about 43 ms.
const GRAIN: i64 = 2048;
/// Distance between grains: half a grain, so the Hann windows add up to one.
const HOP: i64 = GRAIN / 2;
/// How far from its nominal position a grain may start: about ±10 ms, half the period of 47 Hz.
const SEARCH: i64 = 512;
/// A grain that is not aligned to the previous one, every 64 grains (1.4 s).
const KEY_INTERVAL: i64 = 64;
/// The search compares this one sample out of [`DECIMATE`], and refines at full rate.
const DECIMATE: i64 = 4;
/// Grain positions kept between blocks: the last ones a following block may still need.
const KEPT_POSITIONS: usize = 3;
/// Below this sum of window weights a sample is not boosted further, only tapered: there the only
/// valid grain is itself nearly silent.
const MIN_WEIGHT: f32 = 0.01;
/// From this sum of window weights the sample is complete.
const FULL_WEIGHT: f32 = 0.999;
/// The strongest correction of the join at a key grain. One gain serves every frequency, so a high
/// limit undoing a cancelled bass would burst the treble and the side signal that did not cancel.
const MAX_JOIN_GAIN: f32 = 2.0;

/// Where a stretched segment reads from. Equal specs produce equal audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stretch {
    /// Timeline sample of the first sample of the clip.
    pub clip_start: i64,
    /// Source sample of the first sample of the clip.
    pub source_base: i64,
    /// The speed, in [`SPEED_SCALE`] parts.
    pub speed_milli: i64,
    /// Pitch shift in cents; 0 keeps the pitch.
    pub pitch_cents: i32,
}

impl Stretch {
    /// The nominal source sample of timeline sample `k` of the clip.
    pub fn nominal(&self, k: i64) -> i64 {
        let product = i128::from(k) * i128::from(self.speed_milli);
        self.source_base.saturating_add(product.div_euclid(i128::from(SPEED_SCALE)) as i64)
    }

    /// How many times higher the clip sounds: `2^(cents / 1200)`.
    pub fn pitch_ratio(&self) -> f64 {
        (f64::from(self.pitch_cents) / 1200.0).exp2()
    }

    /// The nominal source sample of sample `v` of the stretched signal. Without a pitch shift that
    /// signal is the clip itself. With one it runs `pitch_ratio` times longer than the clip, at the
    /// speed divided by the ratio, and is resampled back to the clip's length, which raises the
    /// pitch by the ratio: timeline sample `k` still reads around source sample `nominal(k)`.
    fn grain_source(&self, v: i64) -> i64 {
        if self.pitch_cents == 0 {
            return self.nominal(v);
        }
        let speed = self.speed_milli as f64 / SPEED_SCALE as f64;
        self.source_base.saturating_add((v as f64 * speed / self.pitch_ratio()).floor() as i64)
    }
}

/// The audio a clip has decoded and the grain positions found so far.
struct ClipStretch {
    spec: Stretch,
    source: String,
    /// Stereo samples of the source from `window_start`. Reads only go forward from its end.
    window: Vec<f32>,
    window_start: i64,
    /// Positions of the latest grains, ascending: `(grain, centre in the source)`.
    positions: VecDeque<(i64, i64)>,
    /// The first frame past the end of the source, once a read has reached it.
    source_end: Option<i64>,
    reference: Vec<f32>,
    candidates: Vec<f32>,
    /// The window weights that went into each output sample.
    weights: Vec<f32>,
    /// The key grains of this block with what came before them: `(grain, correlation)`.
    joins: Vec<(i64, f32)>,
    /// The stretched signal of a block with a pitch shift, before it is resampled.
    stretched: Vec<f32>,
}

/// The per-clip work of the mixer kept between blocks: the stretchers and the noise reduction of
/// the clips being mixed. Keep one for a whole render or playback. It is only memoisation: the
/// mixed samples do not depend on it, up to the filter chains: those run on from block to block
/// only for one reader reading in order (see `FilterCache`), so give each reader its own. Calling
/// `mix_audio` block by block, which makes a new `default()` each time, pays a preroll for every
/// block.
#[derive(Default)]
pub struct StretchStates {
    clips: HashMap<ClipKey, ClipStretch>,
    denoise: HashMap<ClipKey, DenoiseCache>,
    reversed: HashMap<ClipKey, ReverseReader>,
    voice: HashMap<ClipKey, crate::audio_filter::FilterCache>,
}

impl StretchStates {
    /// Forgets the clips that are not sounding in `segments`.
    pub(crate) fn retain(&mut self, segments: &[AudioSegment<'_>]) {
        self.clips.retain(|key, _| segments.iter().any(|segment| segment.key == *key && segment.stretch.is_some()));
        self.denoise.retain(|key, _| segments.iter().any(|segment| segment.key == *key && segment.denoise.is_some()));
        self.reversed.retain(|key, _| segments.iter().any(|segment| segment.key == *key && segment.reverse.is_some()));
        self.voice.retain(|key, _| segments.iter().any(|segment| segment.key == *key && segment.audio_filter.is_some()));
    }

    /// Takes out the runs of the audio filter of clip `key`, to be put back with
    /// [`StretchStates::put_voice`].
    pub(crate) fn take_voice(&mut self, key: ClipKey) -> Option<crate::audio_filter::FilterCache> {
        self.voice.remove(&key)
    }

    pub(crate) fn put_voice(&mut self, key: ClipKey, cache: crate::audio_filter::FilterCache) {
        self.voice.insert(key, cache);
    }

    /// Forgets the audio filter runs of every clip (a plugin failed: none of what they hold may
    /// be heard again).
    pub(crate) fn clear_voices(&mut self) {
        self.voice.clear();
    }

    /// Writes the `segment.len` frames of `segment` to `out`, interleaved and zeroed: its source
    /// audio, reversed, denoised and then stretched when the segment asks for it.
    pub(crate) fn read<S: AudioSource + ?Sized>(&mut self, source: &mut S, segment: &AudioSegment<'_>, out: &mut [f32]) -> Result<(), RenderError> {
        let Some(mirror) = segment.reverse else {
            return read_forward(&mut self.clips, &mut self.denoise, source, segment, out);
        };
        let reader = self.reversed.entry(segment.key).or_insert_with(|| ReverseReader::new(segment.source, mirror));
        if reader.source != segment.source || reader.mirror != mirror {
            *reader = ReverseReader::new(segment.source, mirror);
        }
        // The caches below know a source by its name: the mirrored one gets its own, so a clip
        // switched between directions never reuses audio of the other one.
        let identity = format!("{}\u{0}reverse {mirror}", segment.source);
        let mirrored = AudioSegment { source: &identity, ..*segment };
        read_forward(&mut self.clips, &mut self.denoise, &mut Reversed { inner: source, reader }, &mirrored, out)
    }
}

fn read_forward<S: AudioSource + ?Sized>(clips: &mut HashMap<ClipKey, ClipStretch>, denoise: &mut HashMap<ClipKey, DenoiseCache>, source: &mut S, segment: &AudioSegment<'_>, out: &mut [f32]) -> Result<(), RenderError> {
    match segment.denoise {
        Some(spec) => {
            let cache = denoise.entry(segment.key).or_insert_with(|| DenoiseCache::new(spec, segment.source));
            if !cache.matches(spec, segment.source) {
                *cache = DenoiseCache::new(spec, segment.source);
            }
            // Only the mode and the file are in the runs; a new strength keeps them.
            cache.set_strength(spec.strength);
            read_plain_or_stretched(clips, &mut Denoised { inner: source, cache }, segment, out)
        }
        None => read_plain_or_stretched(clips, source, segment, out),
    }
}

/// Frames of a reversed clip's file read per chunk: about a third of a second. The chunks sit on a
/// grid of absolute file positions, so the audio of a position does not depend on the order of
/// the reads, and a reversed clip, read backwards through the file, seeks once per chunk.
const REVERSE_CHUNK: i64 = 16_384;
/// Chunks kept: the one being read and the next one down, with room for a read across both.
const REVERSE_CHUNKS_KEPT: usize = 3;

/// The file audio a reversed clip has read, by chunk.
struct ReverseReader {
    source: String,
    mirror: i64,
    /// `(first file frame, interleaved frames)`, the latest used first.
    chunks: VecDeque<(i64, Vec<f32>)>,
}

impl ReverseReader {
    fn new(source: &str, mirror: i64) -> Self {
        Self { source: source.to_owned(), mirror, chunks: VecDeque::new() }
    }

    /// The chunk that starts at file frame `start`, read when it is not kept.
    fn chunk<S: AudioSource + ?Sized>(&mut self, inner: &mut S, key: ClipKey, start: i64) -> Result<&[f32], RenderError> {
        if let Some(index) = self.chunks.iter().position(|(at, _)| *at == start) {
            let chunk = self.chunks.remove(index).expect("the index was just found");
            self.chunks.push_front(chunk);
        } else {
            let mut frames = vec![0.0; REVERSE_CHUNK as usize * MIX_CHANNELS];
            // Fresh: a chunk read right after the one below it would otherwise continue the
            // decoder, and differ from the same chunk read after a seek, as an export reads it.
            inner.read_fresh(key, &self.source, start, &mut frames)?;
            self.chunks.push_front((start, frames));
            self.chunks.truncate(REVERSE_CHUNKS_KEPT);
        }
        Ok(&self.chunks[0].1)
    }
}

/// A source that plays the file of a reversed clip backwards: mirrored position `v` is file
/// frame `mirror - v`. It ends where the file begins; past the end of the file it is silent.
struct Reversed<'a, S: AudioSource + ?Sized> {
    inner: &'a mut S,
    reader: &'a mut ReverseReader,
}

impl<S: AudioSource + ?Sized> AudioSource for Reversed<'_, S> {
    fn read(&mut self, key: ClipKey, source: &str, position: i64, out: &mut [f32]) -> Result<(), RenderError> {
        self.read_counted(key, source, position, out).map(|_| ())
    }

    fn read_counted(&mut self, key: ClipKey, _source: &str, position: i64, out: &mut [f32]) -> Result<usize, RenderError> {
        let frames = (out.len() / MIX_CHANNELS) as i64;
        // Frames from the first one down to the start of the file.
        let covered = (self.reader.mirror - position + 1).clamp(0, frames);
        let mut i = 0;
        while i < covered {
            let file = self.reader.mirror - position - i;
            let start = file.div_euclid(REVERSE_CHUNK) * REVERSE_CHUNK;
            let chunk = self.reader.chunk(self.inner, key, start)?;
            // From `file` down to the start of the chunk, or as far as this read goes.
            let run = (file - start + 1).min(covered - i);
            for k in 0..run {
                let from = (file - start - k) as usize * MIX_CHANNELS;
                let to = (i + k) as usize * MIX_CHANNELS;
                out[to..to + MIX_CHANNELS].copy_from_slice(&chunk[from..from + MIX_CHANNELS]);
            }
            i += run;
        }
        Ok(covered as usize)
    }
}

fn read_plain_or_stretched<S: AudioSource + ?Sized>(clips: &mut HashMap<ClipKey, ClipStretch>, source: &mut S, segment: &AudioSegment<'_>, out: &mut [f32]) -> Result<(), RenderError> {
    let len = segment.len;
    if let Some(spec) = segment.stretch {
        let state = clips.entry(segment.key).or_insert_with(|| ClipStretch::new(spec, segment.source));
        if state.spec != spec || state.source != segment.source {
            *state = ClipStretch::new(spec, segment.source);
        }
        return state.render(source, segment.key, segment.start, len, out);
    }
    // Samples before the beginning of the source stay silent.
    let skip = segment.source_start.saturating_neg().clamp(0, len) as usize;
    if skip < len as usize {
        source.read(segment.key, segment.source, segment.source_start.max(0), &mut out[skip * MIX_CHANNELS..])?;
    }
    Ok(())
}

/// A source whose audio passes through the noise reduction of one clip first.
struct Denoised<'a, S: AudioSource + ?Sized> {
    inner: &'a mut S,
    cache: &'a mut DenoiseCache,
}

impl<S: AudioSource + ?Sized> AudioSource for Denoised<'_, S> {
    fn read(&mut self, key: ClipKey, _source: &str, position: i64, out: &mut [f32]) -> Result<(), RenderError> {
        self.cache.read(self.inner, key, position, out).map(|_| ())
    }

    fn read_counted(&mut self, key: ClipKey, _source: &str, position: i64, out: &mut [f32]) -> Result<usize, RenderError> {
        self.cache.read(self.inner, key, position, out)
    }
}

/// The Catmull-Rom cubic through `b` at `t = 0` and `c` at `t = 1`.
fn catmull_rom(a: f32, b: f32, c: f32, d: f32, t: f32) -> f32 {
    let (t2, t3) = (t * t, t * t * t);
    0.5 * (2.0 * b + (c - a) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2 + (3.0 * b - a - 3.0 * c + d) * t3)
}

impl ClipStretch {
    fn new(spec: Stretch, source: &str) -> Self {
        Self { spec, source: source.to_owned(), window: Vec::new(), window_start: 0, positions: VecDeque::new(), source_end: None, reference: Vec::new(), candidates: Vec::new(), weights: Vec::new(), joins: Vec::new(), stretched: Vec::new() }
    }

    fn nominal(&self, grain: i64) -> i64 {
        self.spec.grain_source(grain.saturating_mul(HOP))
    }

    fn render<S: AudioSource + ?Sized>(&mut self, source: &mut S, key: ClipKey, timeline_start: i64, frames: i64, out: &mut [f32]) -> Result<(), RenderError> {
        let begin = timeline_start.saturating_sub(self.spec.clip_start);
        if self.spec.pitch_cents == 0 {
            return self.render_range(source, key, begin, frames, out);
        }
        // Clip sample `k` lies at `k * ratio` of the stretched signal, read with a cubic through
        // the samples around it. Each output sample depends only on its own position, so the
        // result does not depend on how a render is split.
        let ratio = self.spec.pitch_ratio();
        let position = |k: i64| k as f64 * ratio;
        let from = position(begin).floor() as i64 - 1;
        let to = position(begin + frames - 1).floor() as i64 + 3;
        let mut stretched = std::mem::take(&mut self.stretched);
        stretched.clear();
        stretched.resize((to - from) as usize * MIX_CHANNELS, 0.0);
        let result = self.render_range(source, key, from, to - from, &mut stretched);
        if result.is_ok() {
            for (n, frame) in out.chunks_exact_mut(MIX_CHANNELS).enumerate() {
                let at = position(begin + n as i64);
                let whole = at.floor();
                let t = (at - whole) as f32;
                let index = (whole as i64 - from) as usize;
                for (c, sample) in frame.iter_mut().enumerate() {
                    let tap = |i: usize| stretched[i * MIX_CHANNELS + c];
                    *sample = catmull_rom(tap(index - 1), tap(index), tap(index + 1), tap(index + 2), t);
                }
            }
        }
        self.stretched = stretched;
        result
    }

    /// Renders `frames` samples of the stretched signal from its sample `begin` into `out`.
    fn render_range<S: AudioSource + ?Sized>(&mut self, source: &mut S, key: ClipKey, begin: i64, frames: i64, out: &mut [f32]) -> Result<(), RenderError> {
        let end = begin.saturating_add(frames);
        // The first grain reaching past `begin`, and the last one starting before `end`.
        let first = (begin - GRAIN / 2).div_euclid(HOP) + 1;
        let last = (end + GRAIN / 2 - 1).div_euclid(HOP);
        let mut weights = std::mem::take(&mut self.weights);
        weights.clear();
        weights.resize(frames as usize, 0.0);
        let mut joins = std::mem::take(&mut self.joins);
        joins.clear();
        let mut before = None;
        for grain in first..=last {
            let centre = self.position_of(source, key, grain)?;
            let from = centre - GRAIN / 2;
            self.ensure(source, key, from, from + GRAIN)?;
            if let (0, Some(previous)) = (grain.rem_euclid(KEY_INTERVAL), before) {
                joins.push((grain, self.join_correlation(previous, centre)));
            }
            before = Some(centre);
            let output_from = grain * HOP - GRAIN / 2;
            for i in 0..GRAIN {
                let timeline = output_from + i;
                if timeline < begin || timeline >= end {
                    continue;
                }
                let Some((left, right)) = self.valid_frame(from + i) else { continue };
                let weight = hann(i);
                let index = (timeline - begin) as usize;
                let at = index * MIX_CHANNELS;
                out[at] += left * weight;
                out[at + 1] += right * weight;
                weights[index] += weight;
            }
        }
        // A grain reaching outside the source adds nothing, so the windows of the others no longer
        // add up to one. Silence stays silence: with no valid grain the sum is zero.
        for (frame, &total) in out.chunks_exact_mut(MIX_CHANNELS).zip(&weights) {
            if total < FULL_WEIGHT {
                let scale = 1.0 / total.max(MIN_WEIGHT);
                frame[0] *= scale;
                frame[1] *= scale;
            }
        }
        for &(grain, correlation) in &joins {
            apply_join_gain(out, begin, grain, correlation);
        }
        self.weights = weights;
        self.joins = joins;
        self.trim();
        Ok(())
    }

    /// The source centre of `grain`, replaying from the last known position at or after its key.
    fn position_of<S: AudioSource + ?Sized>(&mut self, source: &mut S, key: ClipKey, grain: i64) -> Result<i64, RenderError> {
        if let Some(&(_, centre)) = self.positions.iter().find(|&&(known, _)| known == grain) {
            return Ok(centre);
        }
        let start = grain - grain.rem_euclid(KEY_INTERVAL);
        let resume = self.positions.back().copied().filter(|&(known, _)| known >= start && known < grain);
        let (mut next, mut previous) = match resume {
            Some((known, centre)) => (known + 1, centre),
            // A key right after the grain held last: that grain may be asked for again by the next
            // block, so its audio and position stay. Reading up to the key here keeps the reads
            // contiguous instead of jumping over what the grain before it does not need.
            None if grain == start && self.positions.back().is_some_and(|&(known, _)| known == grain - 1) => {
                let centre = self.nominal(start);
                if let Some(&(_, held)) = self.positions.back() {
                    self.ensure(source, key, held - GRAIN / 2, centre + GRAIN / 2)?;
                }
                self.remember(start, centre);
                return Ok(centre);
            }
            None => {
                self.positions.clear();
                let centre = self.nominal(start);
                self.remember(start, centre);
                (start + 1, centre)
            }
        };
        while next <= grain {
            previous = self.aligned(source, key, next, previous)?;
            self.remember(next, previous);
            next += 1;
            self.trim();
        }
        Ok(previous)
    }

    fn remember(&mut self, grain: i64, centre: i64) {
        self.positions.push_back((grain, centre));
        while self.positions.len() > KEPT_POSITIONS {
            self.positions.pop_front();
        }
    }

    /// The centre of `grain` near its nominal position that best continues the grain `previous`.
    fn aligned<S: AudioSource + ?Sized>(&mut self, source: &mut S, key: ClipKey, grain: i64, previous: i64) -> Result<i64, RenderError> {
        let nominal = self.nominal(grain);
        let reference_start = previous + HOP - GRAIN / 2;
        let search_start = nominal - SEARCH - GRAIN / 2;
        self.ensure(source, key, reference_start.min(search_start), (reference_start + GRAIN).max(search_start + GRAIN + 2 * SEARCH))?;
        let points = GRAIN / DECIMATE;
        let mut reference = std::mem::take(&mut self.reference);
        let mut candidates = std::mem::take(&mut self.candidates);
        self.mono(reference_start, points, &mut reference);
        self.mono(search_start, points + 2 * SEARCH / DECIMATE, &mut candidates);
        // Near an end of the source the search only moves the grain further into it, so that
        // aligning never trades away audio the grain could have read.
        let low = (GRAIN / 2 + SEARCH - nominal).clamp(0, SEARCH);
        let high = self.source_end.map_or(2 * SEARCH, |end| (end - GRAIN / 2 + SEARCH - nominal).clamp(SEARCH, 2 * SEARCH));
        let energy: f32 = reference.iter().map(|sample| sample * sample).sum();
        let mut best = (f32::MIN, SEARCH);
        if energy > 1e-9 {
            for lag in (low + DECIMATE - 1) / DECIMATE..=high / DECIMATE {
                let score = correlation(&reference, &candidates[lag as usize..(lag + points) as usize]);
                if score > best.0 {
                    best = (score, lag * DECIMATE);
                }
            }
            // A sample of the search grid is four of the mix, so look a little around it.
            let (coarse, mut refined) = (best.1, best.1);
            let mut top = f32::MIN;
            for fine in (coarse - DECIMATE + 1).max(low)..=(coarse + DECIMATE - 1).min(high) {
                let score = self.full_rate_correlation(reference_start, search_start + fine);
                if score > top {
                    top = score;
                    refined = fine;
                }
            }
            best.1 = refined;
        }
        self.reference = reference;
        self.candidates = candidates;
        Ok(nominal - SEARCH + best.1)
    }

    /// How alike grain `centre` and the grain before it, at `previous`, sound where they overlap,
    /// from -1 to 1. Silence counts as alike, so that it is left alone.
    fn join_correlation(&self, previous: i64, centre: i64) -> f32 {
        let (mut dot, mut before_energy, mut after_energy) = (0.0, 0.0, 0.0);
        for offset in (0..HOP).step_by(2) {
            let (before, after) = (self.mono_sample(previous + offset), self.mono_sample(centre - HOP + offset));
            dot += before * after;
            before_energy += before * before;
            after_energy += after * after;
        }
        if before_energy < 1e-9 || after_energy < 1e-9 {
            return 1.0;
        }
        dot / (before_energy * after_energy).sqrt()
    }

    fn full_rate_correlation(&self, reference_start: i64, candidate_start: i64) -> f32 {
        let mut dot = 0.0;
        let mut energy = 1e-12;
        for i in (0..GRAIN).step_by(2) {
            let candidate = self.mono_sample(candidate_start + i);
            dot += self.mono_sample(reference_start + i) * candidate;
            energy += candidate * candidate;
        }
        dot / energy.sqrt()
    }

    /// Mono decimated by [`DECIMATE`], from `start`.
    fn mono(&self, start: i64, points: i64, out: &mut Vec<f32>) {
        out.clear();
        for point in 0..points {
            let from = start + point * DECIMATE;
            let total: f32 = (from..from + DECIMATE).map(|at| self.mono_sample(at)).sum();
            out.push(total / DECIMATE as f32);
        }
    }

    fn mono_sample(&self, at: i64) -> f32 {
        let (left, right) = self.frame(at);
        (left + right) * 0.5
    }

    /// The stereo source frame at `at`, or silence outside what the source has.
    fn frame(&self, at: i64) -> (f32, f32) {
        self.valid_frame(at).unwrap_or((0.0, 0.0))
    }

    /// The stereo source frame at `at`, if the source has one there.
    fn valid_frame(&self, at: i64) -> Option<(f32, f32)> {
        let index = at.saturating_sub(self.window_start).saturating_mul(MIX_CHANNELS as i64);
        if index < 0 || index as usize + 1 >= self.window.len() || self.source_end.is_some_and(|end| at >= end) {
            return None;
        }
        Some((self.window[index as usize], self.window[index as usize + 1]))
    }

    /// Makes source frames `[from, to)` available, reading forward only.
    fn ensure<S: AudioSource + ?Sized>(&mut self, source: &mut S, key: ClipKey, from: i64, to: i64) -> Result<(), RenderError> {
        let (from, to) = (from.max(0), to.max(0));
        let window_end = self.window_start + (self.window.len() / MIX_CHANNELS) as i64;
        if self.window.is_empty() || from < self.window_start || from > window_end {
            self.window.clear();
            self.window_start = from;
            return self.read_forward(source, key, from, to);
        }
        self.read_forward(source, key, window_end, to)
    }

    fn read_forward<S: AudioSource + ?Sized>(&mut self, source: &mut S, key: ClipKey, from: i64, to: i64) -> Result<(), RenderError> {
        if to <= from {
            return Ok(());
        }
        let at = self.window.len();
        self.window.resize(at + (to - from) as usize * MIX_CHANNELS, 0.0);
        let written = source.read_counted(key, &self.source, from, &mut self.window[at..])? as i64;
        if written < to - from {
            let end = from + written;
            self.source_end = Some(self.source_end.map_or(end, |known| known.min(end)));
        }
        Ok(())
    }

    /// Drops source audio no retained grain needs.
    fn trim(&mut self) {
        let Some(&(_, oldest)) = self.positions.front() else { return };
        let keep_from = (oldest - GRAIN / 2 - 2 * SEARCH).max(self.window_start);
        let drop_frames = (keep_from - self.window_start) as usize;
        let drop_samples = (drop_frames * MIX_CHANNELS).min(self.window.len());
        self.window.drain(..drop_samples);
        self.window_start = keep_from;
    }
}

/// The periodic Hann window at sample `i` of a grain.
fn hann(i: i64) -> f32 {
    0.5 - 0.5 * (2.0 * PI * i as f32 / GRAIN as f32).cos()
}

/// Keeps the level through the join at key grain `grain`, whose alignment does not depend on the
/// grain before it. Two grains that are not in phase cancel in their overlap: with correlation `c`
/// their windows `a` and `b` sum to a power of `a * a + b * b + 2 * a * b * c`, which this divides
/// back out. A phase jump remains, but no dip in the level.
fn apply_join_gain(out: &mut [f32], begin: i64, grain: i64, correlation: f32) {
    let overlap_start = grain * HOP - GRAIN / 2;
    let frames = (out.len() / MIX_CHANNELS) as i64;
    for timeline in overlap_start.max(begin)..(overlap_start + HOP).min(begin + frames) {
        let offset = timeline - overlap_start;
        let (before, after) = (hann(offset + HOP), hann(offset));
        let power = before * before + after * after + 2.0 * before * after * correlation;
        let gain = (1.0 / power.max(0.0).sqrt()).min(MAX_JOIN_GAIN);
        let at = (timeline - begin) as usize * MIX_CHANNELS;
        out[at] *= gain;
        out[at + 1] *= gain;
    }
}

/// How alike two blocks are, not caring about the level of `candidate`.
fn correlation(reference: &[f32], candidate: &[f32]) -> f32 {
    let mut dot = 0.0;
    let mut energy = 1e-12;
    for (a, b) in reference.iter().zip(candidate) {
        dot += a * b;
        energy += b * b;
    }
    dot / energy.sqrt()
}
