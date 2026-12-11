//! Audio mixer: sums the segments of [`crate::audio_schedule`] into interleaved stereo.
//!
//! This module holds no FFmpeg or device code. A backend implements [`AudioSource`].

use crate::audio_schedule::{audio_segments_in, MIX_CHANNELS};
use crate::project::Project;
use crate::render::{ClipKey, RenderError};
use crate::stretch::StretchStates;
use crate::audio_filter::{FilterCache, VoiceProcessor};

/// Decoded audio of the sources, as interleaved stereo `f32` at 48 kHz.
pub trait AudioSource {
    /// Fills `out` with `out.len() / 2` stereo frames of clip `key`, whose file is `source`,
    /// beginning at source sample `position`, which is never negative.
    ///
    /// Missing audio is not an error: `out` arrives zeroed, and whatever the source does not write
    /// (no audio stream, or the audio ended early) stays silent.
    fn read(
        &mut self,
        key: ClipKey,
        source: &str,
        position: i64,
        out: &mut [f32],
    ) -> Result<(), RenderError>;

    /// Like [`AudioSource::read`], and also says how many frames from the start of `out` the file
    /// covers. Fewer than asked means the source ended there; the time stretcher uses it to tell
    /// the end of a file from audio that is merely silent. A source without that knowledge claims
    /// them all.
    fn read_counted(
        &mut self,
        key: ClipKey,
        source: &str,
        position: i64,
        out: &mut [f32],
    ) -> Result<usize, RenderError> {
        self.read(key, source, position, out)?;
        Ok(out.len() / MIX_CHANNELS)
    }

    /// Like [`AudioSource::read`], with samples that depend on `position` only. A source whose
    /// output carries state over from the read before (a decoder and resampler continuing where
    /// they stopped, instead of starting again from a seek) starts afresh for it. Reads that must
    /// match whatever order they come in, as the chunks of a reversed clip, use it.
    /// How many source samples the file of clip `key` holds: positions `0..n` have audio. `None`
    /// when the source cannot tell, which is taken as audio everywhere. The scheduler uses it to
    /// fit a crossfade to the audio both clips have (see [`crate::audio_schedule`]). Preview and
    /// export must answer alike, as they mix through the same source type.
    fn source_len(&mut self, _key: ClipKey, _source: &str) -> Option<i64> {
        None
    }

    fn read_fresh(
        &mut self,
        key: ClipKey,
        source: &str,
        position: i64,
        out: &mut [f32],
    ) -> Result<(), RenderError> {
        self.read(key, source, position, out)
    }
}

/// What happened during one mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MixReport {
    /// Channel samples that were outside `[-1, 1]` and were clamped; a stereo frame can count twice.
    pub clamped_samples: u64,
    /// Clip segments that played silence because their audio filter cannot play (a missing pack,
    /// bad plugin values or a failed plugin; see [`crate::project::Clip::audio_filter_problem_in`]).
    /// An export refuses the project then.
    pub silenced_segments: u64,
}

/// Mixes the timeline from sample `start` into `out`, interleaved stereo: `out.len() / 2` frames,
/// and a trailing odd element is set to zero. Sums every segment, then clamps to `[-1, 1]`.
pub fn mix_audio<S: AudioSource + ?Sized>(
    project: &Project,
    source: &mut S,
    start: i64,
    out: &mut [f32],
) -> Result<MixReport, RenderError> {
    mix_audio_with(project, source, &mut StretchStates::default(), start, out)
}

/// Like [`mix_audio`], for a caller that mixes more blocks: `stretch` carries the work of the time
/// stretcher over to the next block, so sequential mixing stays cheap. The result does not depend
/// on it.
pub fn mix_audio_with<S: AudioSource + ?Sized>(
    project: &Project,
    source: &mut S,
    stretch: &mut StretchStates,
    start: i64,
    out: &mut [f32],
) -> Result<MixReport, RenderError> {
    out.fill(0.0);
    let frames = out.len() / MIX_CHANNELS;
    let mut scratch: Vec<f32> = Vec::new();
    // One snapshot of the audio filters for the whole mix: the schedule's pitch and the chains
    // below must come from the same table even if `set_audio_filters` runs meanwhile.
    let table = crate::audio_filter::audio_filters();
    let mut silenced = 0u64;
    let segments = audio_segments_in(project, &table, start, frames as i64, &mut |key, path| source.source_len(key, path));
    stretch.retain(&segments);
    for segment in segments {
        let len = segment.len as usize;
        scratch.clear();
        scratch.resize(len * MIX_CHANNELS, 0.0);
        let clip = project.tracks.get(segment.key.track).and_then(|track| track.clips.get(segment.key.clip));
        // A clip whose audio filter cannot play is silent, never dry (user chốt 2026-12-11).
        if clip.is_some_and(|clip| (clip.audio_filter.is_some() || !clip.audio_filter_params.is_empty()) && clip.audio_filter_problem_in(&table).is_some()) {
            // What its filter computed before is dropped too (user chốt 2026-12-12).
            drop(stretch.take_voice(segment.key));
            silenced += 1;
            continue;
        }
        let chain = segment.audio_filter.and_then(|fx| Some((fx, clip?.audio_filter_chain_in(&table)?)));
        let plugins = chain.as_ref().is_some_and(|(_, chain)| chain.plugins().next().is_some());
        match chain {
            None => stretch.read(source, &segment, &mut scratch)?,
            Some((_, chain)) if chain.is_stateless() => {
                stretch.read(source, &segment, &mut scratch)?;
                VoiceProcessor::new(&chain).run_block(segment.start, &mut scratch);
            }
            Some((fx, chain)) => {
                let key = segment.key;
                let audio = audio_identity(&project.tracks[key.track].clips[key.clip]);
                let mut cache = stretch.take_voice(key).filter(|cache| cache.matches(&chain, fx.span, &audio)).unwrap_or_else(|| FilterCache::new(chain, fx.span).with_source(audio));
                let result = cache.read(segment.start, &mut scratch, &mut |at, frames| read_clip_audio(project, &table, source, stretch, key, at, frames));
                stretch.put_voice(key, cache);
                result?;
            }
        }
        // A plugin that failed during this block: the whole segment goes silent.
        if plugins && clip.is_some_and(|clip| clip.audio_filter_problem_in(&table).is_some()) {
            drop(stretch.take_voice(segment.key));
            silenced += 1;
            continue;
        }
        let offset = (segment.start - start) as usize * MIX_CHANNELS;
        let target = &mut out[offset..offset + len * MIX_CHANNELS];
        for (i, (from, to)) in scratch
            .chunks_exact(MIX_CHANNELS)
            .zip(target.chunks_exact_mut(MIX_CHANNELS))
            .enumerate()
        {
            let gain = segment.gain.gain_at(segment.start + i as i64);
            to[0] += from[0] * gain;
            to[1] += from[1] * gain;
        }
    }

    let mut report = MixReport { silenced_segments: silenced, ..MixReport::default() };
    for sample in &mut out[..frames * MIX_CHANNELS] {
        // A NaN compares unequal to everything, so it is both silenced and counted.
        let clamped = if sample.is_nan() { 0.0 } else { sample.clamp(-1.0, 1.0) };
        if clamped != *sample {
            report.clamped_samples += 1;
        }
        *sample = clamped;
    }
    Ok(report)
}

/// What the audio of `clip` before its audio filter depends on: the clip without its gain and fades,
/// which apply after the effect, so that moving them keeps the runs of the effect.
fn audio_identity(clip: &crate::project::Clip) -> crate::project::Clip {
    let mut identity = clip.clone();
    identity.gain_db = 0.0;
    identity.fade_in = crate::time::Time::ZERO;
    identity.fade_out = crate::time::Time::ZERO;
    identity
}

/// The audio of clip `key` before its audio filter from timeline sample `at` into `frames`
/// (interleaved stereo): what the scheduler gives the clip there, zeros where it is silent.
fn read_clip_audio<S: AudioSource + ?Sized>(project: &Project, table: &crate::audio_filter::AudioFilters, source: &mut S, stretch: &mut StretchStates, key: crate::render::ClipKey, at: i64, frames: &mut [f32]) -> Result<(), RenderError> {
    frames.fill(0.0);
    let len = (frames.len() / MIX_CHANNELS) as i64;
    let segments = audio_segments_in(project, table, at, len, &mut |key, path| source.source_len(key, path));
    for segment in segments.into_iter().filter(|segment| segment.key == key) {
        let offset = (segment.start - at) as usize * MIX_CHANNELS;
        stretch.read(source, &segment, &mut frames[offset..offset + segment.len as usize * MIX_CHANNELS])?;
    }
    Ok(())
}
