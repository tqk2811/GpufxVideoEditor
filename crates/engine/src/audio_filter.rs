//! Audio filters of clips: a pitch shift and a chain of sound processing stages run over the
//! audio of a clip after its time stretch and before its gain.
//!
//! # Where a chain comes from
//!
//! A clip names its effect in [`crate::ClipVoice::effect`]: a built-in id ([`BUILTIN_AUDIO_FILTERS`],
//! only `robot` for now) or `"<pack id>/<item id>"`, an item of a `audio-filter` pack. The engine
//! never reads a pack: the editor (and an export) reads the installed packs and hands their chains
//! over with [`set_audio_filters`], one table for the whole process, as for the clip animation
//! packs. A pack effect that is not in the table is left out (the clip plays without it), so a
//! project opens and renders where its pack is missing.
//!
//! The `pitch` of a chain is added to the clip's own pitch shift and done by the time stretcher
//! (the sum is limited to an octave either way); the stages run in their order on the stretched
//! stereo audio.
//!
//! # Determinism
//!
//! A sample of the output depends only on the project and the source audio, and on where the
//! read that reached it began:
//!
//! * Stages without memory (ring modulation, drive, stereo width, gain) run sample by sample. The
//!   oscillators of ring modulation and chorus follow the timeline sample, not the start of the
//!   clip, so the two halves of a split clip go on in phase. They agree from any seek point.
//! * A chain with memory (filters, reverb, delay, chorus, whisper) runs once over the clip's audio
//!   while it is read in order: each block goes on from the memory the block before left. A read
//!   that does not follow on (a seek) starts a fresh chain the preroll of the chain
//!   ([`FilterChain::preroll`], at most [`MAX_FILTER_PREROLL`]) before it, or at the start of the
//!   clip's audio when that is later. So an export, read in order from the start, gives one run
//!   over the whole clip, and playback after a seek differs from it only by the echoes and tails
//!   older than the preroll, which the preroll is sized to let die down by 60 dB (a reverb with a
//!   room size near 1 rings longer than [`MAX_FILTER_PREROLL`]). Before 2026-12 every second was
//!   a fresh run with its own preroll, so that any seek gave the same samples, at up to four
//!   seconds of work per second of audio.
//!
//! # Tail
//!
//! The chain runs over the clip's audio only, and its output stops where the clip's audio stops
//! (its last sample, or the end of a crossfade into the next clip): a reverb or echo tail is cut
//! at the end of the clip, faded by the clip's fade out like the rest. A tail that rings past the
//! clip would need the clip to sound where the timeline has no clip; that is left for later.

use std::collections::{BTreeMap, VecDeque};
use std::f64::consts::{PI, TAU};
use std::sync::{Arc, OnceLock, RwLock};

use serde::{Deserialize, Serialize};

use crate::audio_schedule::{MIX_CHANNELS, MIX_SAMPLE_RATE};
use crate::audio_wasm::{check_control_fields, is_wasm_module_name, WasmControl, WasmRunner, WasmSlot};
use crate::project::{MAX_PITCH_SEMITONES, ROBOT_HZ};
use crate::render::RenderError;

/// What parts a pack audio filter: `"<pack id>/<item id>"`. A built-in id never holds it.
pub const AUDIO_FILTER_SEPARATOR: char = '/';
/// The id of the built-in ring modulation at [`ROBOT_HZ`].
pub const ROBOT_AUDIO_FILTER: &str = "robot";
/// Every built-in audio filter id.
pub const BUILTIN_AUDIO_FILTERS: [&str; 1] = [ROBOT_AUDIO_FILTER];
/// The most stages a chain may have.
pub const MAX_FILTER_STAGES: usize = 16;
/// The longest preroll of a chain: three seconds.
pub const MAX_FILTER_PREROLL: i64 = 3 * 48_000;

const SAMPLE_RATE: f64 = MIX_SAMPLE_RATE as f64;
const NYQUIST_LIMIT: f64 = SAMPLE_RATE * 0.45;

fn default_q() -> f64 {
    std::f64::consts::FRAC_1_SQRT_2
}

fn one() -> f64 {
    1.0
}

fn default_chorus_delay() -> f64 {
    15.0
}

/// One stage of a chain. Frequencies are in Hz, times in milliseconds, levels from 0 to 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FilterStage {
    /// Low-pass filter (12 dB per octave): `hz` 20 to 20000, `q` 0.1 to 18 (0.707 when absent).
    LowPass { hz: f64, #[serde(default = "default_q")] q: f64 },
    /// High-pass filter, as the low-pass.
    HighPass { hz: f64, #[serde(default = "default_q")] q: f64 },
    /// Band-pass filter with 0 dB at `hz`; the band narrows as `q` grows.
    BandPass { hz: f64, #[serde(default = "default_q")] q: f64 },
    /// Peaking equaliser: `gain_db` -24 to 24 around `hz`.
    Peaking { hz: f64, #[serde(default = "default_q")] q: f64, gain_db: f64 },
    /// Low shelf: `gain_db` -24 to 24 below `hz`.
    LowShelf { hz: f64, gain_db: f64 },
    /// High shelf: `gain_db` -24 to 24 above `hz`.
    HighShelf { hz: f64, gain_db: f64 },
    /// Reverb (Freeverb, without the `scalewet` factor 3 of the original: `wet` is the level of the
    /// reverb output itself, so a `wet` of 1 is one third as loud as in Freeverb with its wet at 1):
    /// `room_size` and `damping` 0 to 1, `wet` and `dry` levels 0 to 1 (`dry` 1
    /// when absent), `pre_delay_ms` 0 to 500, `width` of the wet sound 0 (mono) to 1 (1 when absent).
    Reverb {
        room_size: f64,
        damping: f64,
        wet: f64,
        #[serde(default = "one")]
        dry: f64,
        #[serde(default)]
        pre_delay_ms: f64,
        #[serde(default = "one")]
        width: f64,
    },
    /// Echo: the sound again after `time_ms` (1 to 2000) at level `mix` (0 to 1), each echo
    /// `feedback` (0 to 0.95) times the one before, darkened by a low-pass at `tone_hz` (200 to
    /// 20000) when given.
    Delay {
        time_ms: f64,
        feedback: f64,
        mix: f64,
        #[serde(default)]
        tone_hz: Option<f64>,
    },
    /// Chorus: a copy delayed by `delay_ms` (1 to 50, 15 when absent) swinging `depth_ms` (0 to 20)
    /// at `rate_hz` (0.05 to 10), added at level `mix` (0 to 1); the right channel swings a quarter
    /// cycle later.
    Chorus {
        rate_hz: f64,
        depth_ms: f64,
        #[serde(default = "default_chorus_delay")]
        delay_ms: f64,
        mix: f64,
    },
    /// Ring modulation by a sine of `hz` (1 to 5000), `mix` of it 0 to 1 (1 when absent).
    RingMod { hz: f64, #[serde(default = "one")] mix: f64 },
    /// Soft saturation, `amount` 0 (none) to 1 (hard): the sound is raised by `1 + 19 * amount`
    /// into a tanh curve scaled so that full scale stays full scale. Below `amount` 0.2 the curve
    /// is faded in against the sound as it is (`amount / 0.2` of it), so 0 leaves the sound
    /// unchanged instead of raising quiet parts by 2.4 dB; from 0.2 up it is the curve alone.
    /// Quiet parts get louder, so a `gain` stage usually follows it.
    Drive { amount: f64 },
    /// Breath: the sound turned into noise that follows its loudness, `amount` 0 to 1.
    Whisper { amount: f64 },
    /// Stereo width: 0 is mono, 1 leaves it, up to 2 widens.
    Stereo { width: f64 },
    /// Gain, `db` -48 to 24.
    Gain { db: f64 },
    /// A WASM plugin of the pack (see [`crate::audio_wasm`]): `module` is a file of the pack's
    /// `wasm` folder, `params` sets some of the parameters the module declares (the others keep
    /// their defaults). The reader of packs loads the module into `plugin`; a stage without one
    /// passes its input through. `controls` declares the module's parameters for the inspector
    /// (the reader of packs checks them against the module); a clip may set other values
    /// ([`crate::project::Clip::audio_filter_params`]).
    Wasm {
        module: String,
        #[serde(default)]
        params: BTreeMap<String, f64>,
        #[serde(default)]
        controls: Vec<WasmControl>,
        #[serde(skip)]
        plugin: WasmSlot,
    },
}

/// The most parameters a `wasm` stage may set.
const MAX_STAGE_PARAMS: usize = crate::audio_wasm::MAX_WASM_PARAMS;

/// An audio filter: a pitch shift and the stages run after it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterChain {
    /// Semitones added to the clip's own pitch shift, -12 to 12.
    #[serde(default)]
    pub pitch: f64,
    /// The stages, in the order they run; at most [`MAX_FILTER_STAGES`].
    #[serde(default)]
    pub stages: Vec<FilterStage>,
}

fn check_range(what: &str, value: f64, low: f64, high: f64) -> Result<(), String> {
    if value.is_finite() && (low..=high).contains(&value) {
        Ok(())
    } else {
        Err(format!("{what} must be from {low} to {high}, not {value}"))
    }
}

/// Checks a `wasm` stage: the module's name and the values set.
fn check_wasm_stage(stage: &FilterStage) -> Result<(), String> {
    let FilterStage::Wasm { module, params, controls, plugin } = stage else { return Ok(()) };
    check_control_fields(controls)?;
    for (id, value) in params {
        if let Some(control) = controls.iter().find(|control| control.id == *id) {
            check_range(&format!("wasm.params.{id}"), *value, control.min, control.max)?;
        } else if !controls.is_empty() {
            return Err(format!("wasm.params \"{id}\" is not in wasm.controls"));
        }
    }
    if !is_wasm_module_name(module) {
        return Err(format!("wasm.module \"{module}\" is not a plain file name ending in .wasm"));
    }
    if params.len() > MAX_STAGE_PARAMS {
        return Err(format!("wasm.params sets {} parameters, more than the {MAX_STAGE_PARAMS} allowed", params.len()));
    }
    if let Some((id, value)) = params.iter().find(|(id, value)| id.is_empty() || !value.is_finite()) {
        return Err(format!("wasm.params \"{id}\" is {value}"));
    }
    // Loaded: the values must be the module's (the reader checks them against its ranges).
    match &plugin.0 {
        Some(loaded) => loaded.module.resolve(params).and_then(|values| if values == loaded.values { Ok(()) } else { Err("wasm.params do not match the loaded plugin".to_owned()) }),
        None => Ok(()),
    }
}

/// Checks one stage: every value finite and in its range.
pub fn check_filter_stage(stage: &FilterStage) -> Result<(), String> {
    let hz = |name: &str, value: f64| check_range(&format!("{name}.hz"), value, 20.0, 20_000.0);
    let q = |name: &str, value: f64| check_range(&format!("{name}.q"), value, 0.1, 18.0);
    let eq_gain = |name: &str, value: f64| check_range(&format!("{name}.gain_db"), value, -24.0, 24.0);
    match *stage {
        FilterStage::LowPass { hz: f, q: k } => hz("low_pass", f).and(q("low_pass", k)),
        FilterStage::HighPass { hz: f, q: k } => hz("high_pass", f).and(q("high_pass", k)),
        FilterStage::BandPass { hz: f, q: k } => hz("band_pass", f).and(q("band_pass", k)),
        FilterStage::Peaking { hz: f, q: k, gain_db } => hz("peaking", f).and(q("peaking", k)).and(eq_gain("peaking", gain_db)),
        FilterStage::LowShelf { hz: f, gain_db } => hz("low_shelf", f).and(eq_gain("low_shelf", gain_db)),
        FilterStage::HighShelf { hz: f, gain_db } => hz("high_shelf", f).and(eq_gain("high_shelf", gain_db)),
        FilterStage::Reverb { room_size, damping, wet, dry, pre_delay_ms, width } => check_range("reverb.room_size", room_size, 0.0, 1.0)
            .and(check_range("reverb.damping", damping, 0.0, 1.0))
            .and(check_range("reverb.wet", wet, 0.0, 1.0))
            .and(check_range("reverb.dry", dry, 0.0, 1.0))
            .and(check_range("reverb.pre_delay_ms", pre_delay_ms, 0.0, 500.0))
            .and(check_range("reverb.width", width, 0.0, 1.0)),
        FilterStage::Delay { time_ms, feedback, mix, tone_hz } => check_range("delay.time_ms", time_ms, 1.0, 2000.0)
            .and(check_range("delay.feedback", feedback, 0.0, 0.95))
            .and(check_range("delay.mix", mix, 0.0, 1.0))
            .and(tone_hz.map_or(Ok(()), |tone| check_range("delay.tone_hz", tone, 200.0, 20_000.0))),
        FilterStage::Chorus { rate_hz, depth_ms, delay_ms, mix } => check_range("chorus.rate_hz", rate_hz, 0.05, 10.0)
            .and(check_range("chorus.depth_ms", depth_ms, 0.0, 20.0))
            .and(check_range("chorus.delay_ms", delay_ms, 1.0, 50.0))
            .and(check_range("chorus.mix", mix, 0.0, 1.0)),
        FilterStage::RingMod { hz, mix } => check_range("ring_mod.hz", hz, 1.0, 5000.0).and(check_range("ring_mod.mix", mix, 0.0, 1.0)),
        FilterStage::Drive { amount } => check_range("drive.amount", amount, 0.0, 1.0),
        FilterStage::Whisper { amount } => check_range("whisper.amount", amount, 0.0, 1.0),
        FilterStage::Stereo { width } => check_range("stereo.width", width, 0.0, 2.0),
        FilterStage::Gain { db } => check_range("gain.db", db, -48.0, 24.0),
        FilterStage::Wasm { .. } => check_wasm_stage(stage),
    }
}

/// Checks a whole chain: its pitch, the number of stages and each stage.
pub fn check_filter_chain(chain: &FilterChain) -> Result<(), String> {
    check_range("pitch", chain.pitch, -MAX_PITCH_SEMITONES, MAX_PITCH_SEMITONES)?;
    if chain.stages.len() > MAX_FILTER_STAGES {
        return Err(format!("the chain has {} stages, more than the {MAX_FILTER_STAGES} allowed", chain.stages.len()));
    }
    chain.stages.iter().enumerate().try_for_each(|(index, stage)| check_filter_stage(stage).map_err(|message| format!("stage {}: {message}", index + 1)))
}

fn ms(value: f64) -> f64 {
    value * SAMPLE_RATE / 1000.0
}

/// The comb delays of Freeverb at 44.1 kHz, scaled to the mix rate when used.
const COMB_TUNING: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNING: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;

fn scaled(samples: usize) -> usize {
    (samples as f64 * SAMPLE_RATE / 44_100.0).round() as usize
}

fn reverb_feedback(room_size: f64) -> f64 {
    0.7 + 0.28 * room_size
}

impl FilterChain {
    /// Whether no stage keeps anything from one sample to the next.
    pub fn is_stateless(&self) -> bool {
        self.stages.iter().all(|stage| matches!(stage, FilterStage::RingMod { .. } | FilterStage::Drive { .. } | FilterStage::Stereo { .. } | FilterStage::Gain { .. }))
    }

    /// Checks the plugin parameters a clip sets: every id must be a parameter of a `wasm` stage of
    /// the chain and every value a finite number in its range. Nothing is clamped or dropped quietly:
    /// a clip whose values fail this is an error the user sees (user chốt 2026-12-11).
    pub fn check_clip_params(&self, given: &BTreeMap<String, f64>) -> Result<(), String> {
        let plugins: Vec<&Arc<crate::audio_wasm::WasmPlugin>> = self.plugins().collect();
        for id in given.keys() {
            if !plugins.iter().any(|plugin| plugin.has_param(id)) {
                return Err(format!("the audio filter has no plugin parameter \"{id}\""));
            }
        }
        plugins.iter().try_for_each(|plugin| plugin.check_values(given))
    }

    /// The loaded plugins of the chain's `wasm` stages, in order.
    pub fn plugins(&self) -> impl Iterator<Item = &Arc<crate::audio_wasm::WasmPlugin>> {
        self.stages.iter().filter_map(|stage| match stage {
            FilterStage::Wasm { plugin, .. } => plugin.0.as_ref(),
            _ => None,
        })
    }

    /// The first plugin of the chain that failed in this process, with why
    /// ([`crate::audio_wasm::audio_plugin_failure`]).
    pub fn plugin_failure(&self) -> Option<(String, String)> {
        self.plugins().find_map(|plugin| crate::audio_wasm::audio_plugin_failure(plugin).map(|why| (plugin.name.clone(), why)))
    }

    /// The chain with the plugin parameters a clip sets (`id -> value`) over those of the preset
    /// (check them first with [`FilterChain::check_clip_params`]). Every `wasm` stage with a
    /// parameter of that id takes it.
    pub fn with_clip_params(&self, given: &BTreeMap<String, f64>) -> FilterChain {
        let mut chain = self.clone();
        if given.is_empty() {
            return chain;
        }
        for stage in &mut chain.stages {
            if let FilterStage::Wasm { plugin, .. } = stage {
                if let Some(loaded) = &plugin.0 {
                    *plugin = WasmSlot(Some(Arc::new(loaded.with_values(given))));
                }
            }
        }
        chain
    }

    /// The pitch shift in whole cents.
    pub fn pitch_cents(&self) -> i32 {
        if self.pitch.is_finite() {
            (self.pitch.clamp(-MAX_PITCH_SEMITONES, MAX_PITCH_SEMITONES) * 100.0).round() as i32
        } else {
            0
        }
    }

    /// How many samples a chain runs before a chunk for its memory to fill: about how long its
    /// echoes and tails take to fall by 60 dB, at most [`MAX_FILTER_PREROLL`]; 0 without memory.
    pub fn preroll(&self) -> i64 {
        let decay = |per_pass: f64| (0.001f64.ln() / per_pass.clamp(1e-6, 0.999_999).ln()).ceil();
        let mut total = 0.0f64;
        for stage in &self.stages {
            total += match *stage {
                FilterStage::LowPass { hz, q } | FilterStage::HighPass { hz, q } | FilterStage::BandPass { hz, q } | FilterStage::Peaking { hz, q, .. } => 6.91 * q.max(0.5) / (PI * hz.max(1.0)) * SAMPLE_RATE,
                FilterStage::LowShelf { hz, .. } | FilterStage::HighShelf { hz, .. } => 6.91 / (PI * hz.max(1.0)) * SAMPLE_RATE,
                FilterStage::Reverb { room_size, pre_delay_ms, .. } => {
                    let comb = scaled(COMB_TUNING.iter().sum::<usize>() / COMB_TUNING.len()) as f64;
                    ms(pre_delay_ms) + decay(reverb_feedback(room_size)) * comb + scaled(ALLPASS_TUNING.iter().sum()) as f64
                }
                FilterStage::Delay { time_ms, feedback, .. } => (decay(feedback) + 1.0) * ms(time_ms),
                FilterStage::Chorus { depth_ms, delay_ms, .. } => ms(depth_ms + delay_ms) + 1.0,
                FilterStage::Whisper { .. } => 0.3 * SAMPLE_RATE,
                FilterStage::RingMod { .. } | FilterStage::Drive { .. } | FilterStage::Stereo { .. } | FilterStage::Gain { .. } => 0.0,
                FilterStage::Wasm { ref plugin, .. } => plugin.0.as_ref().map_or(0.0, |loaded| loaded.module.preroll_samples()),
            };
        }
        (total.ceil() as i64).clamp(0, MAX_FILTER_PREROLL)
    }
}

/// The built-in robot: ring modulation at [`ROBOT_HZ`].
pub fn robot_chain() -> Arc<FilterChain> {
    static ROBOT: OnceLock<Arc<FilterChain>> = OnceLock::new();
    ROBOT.get_or_init(|| Arc::new(FilterChain { pitch: 0.0, stages: vec![FilterStage::RingMod { hz: ROBOT_HZ, mix: 1.0 }] })).clone()
}

/// The audio filters of the installed packs, by `"<pack id>/<item id>"`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioFilters {
    chains: BTreeMap<String, Arc<FilterChain>>,
}

impl AudioFilters {
    pub fn new(chains: impl IntoIterator<Item = (String, FilterChain)>) -> Self {
        AudioFilters { chains: chains.into_iter().map(|(reference, chain)| (reference, Arc::new(chain))).collect() }
    }

    pub fn get(&self, reference: &str) -> Option<&Arc<FilterChain>> {
        self.chains.get(reference)
    }

    pub fn len(&self) -> usize {
        self.chains.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chains.is_empty()
    }
}

fn voice_table() -> &'static RwLock<Arc<AudioFilters>> {
    static TABLE: OnceLock<RwLock<Arc<AudioFilters>>> = OnceLock::new();
    TABLE.get_or_init(Default::default)
}

/// Replaces the audio filters of packs every clip of the process can name.
pub fn set_audio_filters(effects: AudioFilters) {
    *voice_table().write().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(effects);
}

/// A clip whose audio filter cannot play ([`crate::project::Clip::audio_filter_problem_in`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFilterProblem {
    pub track: usize,
    pub clip: usize,
    pub filter: Option<String>,
    pub reason: String,
}

impl std::fmt::Display for AudioFilterProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "track {}, clip {}", self.track, self.clip)?;
        if let Some(filter) = &self.filter {
            write!(f, ", audio filter {filter}")?;
        }
        write!(f, ": {}", self.reason)
    }
}

/// Every clip of `project` whose audio filter cannot play, in `table`. With
/// `probe`, each plugin used is started once first, so a plugin whose `gpufx_init` fails shows here
/// before any sound is mixed; an export does that and refuses the project when this is not empty.
pub fn audio_filter_problems(project: &crate::project::Project, table: &AudioFilters, probe: bool) -> Vec<AudioFilterProblem> {
    let mut problems = Vec::new();
    {
        let tracks = &project.tracks;
        for (t, track) in tracks.iter().enumerate() {
            for (c, clip) in track.clips.iter().enumerate() {
                if clip.audio_filter.is_none() && clip.audio_filter_params.is_empty() {
                    continue;
                }
                if probe && clip.audio_filter_problem_in(table).is_none() {
                    if let Some(chain) = clip.audio_filter_chain_in(table) {
                        for plugin in chain.plugins() {
                            let _ = crate::audio_wasm::probe_audio_plugin(plugin);
                        }
                    }
                }
                if let Some(reason) = clip.audio_filter_problem_in(table) {
                    problems.push(AudioFilterProblem { track: t, clip: c, filter: clip.audio_filter.clone(), reason });
                }
            }
        }
    }
    problems
}

/// The audio filters of packs now set.
pub fn audio_filters() -> Arc<AudioFilters> {
    voice_table().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Whether `id` names an audio filter of a pack rather than a built-in one.
pub fn is_pack_audio_filter(id: &str) -> bool {
    id.contains(AUDIO_FILTER_SEPARATOR)
}

/// Whether `id` is a valid audio filter id for a clip: a built-in id or a pack reference.
pub fn is_known_audio_filter_id(id: &str) -> bool {
    BUILTIN_AUDIO_FILTERS.contains(&id) || id.split_once(AUDIO_FILTER_SEPARATOR).is_some_and(|(pack, item)| !pack.is_empty() && !item.is_empty())
}

/// The chain of effect `id`, if it is built in or in the table of packs.
pub fn resolve_audio_filter(id: &str) -> Option<Arc<FilterChain>> {
    resolve_audio_filter_in(&audio_filters(), id)
}

/// Like [`resolve_audio_filter`], in `table`, a snapshot from [`audio_filters`] that a caller
/// keeps for one piece of work so that every lookup of it sees the same packs.
pub fn resolve_audio_filter_in(table: &AudioFilters, id: &str) -> Option<Arc<FilterChain>> {
    if id == ROBOT_AUDIO_FILTER {
        return Some(robot_chain());
    }
    table.get(id).cloned()
}

/// A second-order filter (direct form I), one per channel.
#[derive(Debug, Clone, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [[f64; 2]; 2],
    y: [[f64; 2]; 2],
}

impl Biquad {
    fn new(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Biquad { b: [b0 / a0, b1 / a0, b2 / a0], a: [a1 / a0, a2 / a0], ..Default::default() }
    }

    fn of(stage: &FilterStage) -> Self {
        let omega = |hz: f64| TAU * hz.min(NYQUIST_LIMIT) / SAMPLE_RATE;
        match *stage {
            FilterStage::LowPass { hz, q } => {
                let w = omega(hz);
                let (cos, alpha) = (w.cos(), w.sin() / (2.0 * q));
                Self::new((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            FilterStage::HighPass { hz, q } => {
                let w = omega(hz);
                let (cos, alpha) = (w.cos(), w.sin() / (2.0 * q));
                Self::new((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            FilterStage::BandPass { hz, q } => {
                let w = omega(hz);
                let (cos, alpha) = (w.cos(), w.sin() / (2.0 * q));
                Self::new(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            FilterStage::Peaking { hz, q, gain_db } => {
                let w = omega(hz);
                let (cos, alpha, a) = (w.cos(), w.sin() / (2.0 * q), 10f64.powf(gain_db / 40.0));
                Self::new(1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a)
            }
            FilterStage::LowShelf { hz, gain_db } => {
                let w = omega(hz);
                let (cos, a) = (w.cos(), 10f64.powf(gain_db / 40.0));
                let beta = 2.0 * a.sqrt() * w.sin() / 2.0 * std::f64::consts::SQRT_2;
                Self::new(
                    a * ((a + 1.0) - (a - 1.0) * cos + beta),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - beta),
                    (a + 1.0) + (a - 1.0) * cos + beta,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - beta,
                )
            }
            FilterStage::HighShelf { hz, gain_db } => {
                let w = omega(hz);
                let (cos, a) = (w.cos(), 10f64.powf(gain_db / 40.0));
                let beta = 2.0 * a.sqrt() * w.sin() / 2.0 * std::f64::consts::SQRT_2;
                Self::new(
                    a * ((a + 1.0) + (a - 1.0) * cos + beta),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - beta),
                    (a + 1.0) - (a - 1.0) * cos + beta,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - beta,
                )
            }
            _ => Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
        }
    }

    fn run(&mut self, channel: usize, input: f64) -> f64 {
        let [x1, x2] = self.x[channel];
        let [y1, y2] = self.y[channel];
        let out = self.b[0] * input + self.b[1] * x1 + self.b[2] * x2 - self.a[0] * y1 - self.a[1] * y2;
        // Flush values too small to hear, so a tail decaying into denormals stays fast.
        let out = if out.abs() < 1e-30 { 0.0 } else { out };
        self.x[channel] = [input, x1];
        self.y[channel] = [out, y1];
        out
    }
}

#[derive(Debug, Clone)]
struct Comb {
    buffer: Vec<f64>,
    index: usize,
    store: f64,
}

impl Comb {
    fn new(len: usize) -> Self {
        Comb { buffer: vec![0.0; len.max(1)], index: 0, store: 0.0 }
    }

    fn run(&mut self, input: f64, feedback: f64, damp: f64) -> f64 {
        let out = self.buffer[self.index];
        self.store = out * (1.0 - damp) + self.store * damp;
        if self.store.abs() < 1e-30 {
            self.store = 0.0;
        }
        self.buffer[self.index] = input + self.store * feedback;
        self.index = (self.index + 1) % self.buffer.len();
        out
    }
}

#[derive(Debug, Clone)]
struct Allpass {
    buffer: Vec<f64>,
    index: usize,
}

impl Allpass {
    fn new(len: usize) -> Self {
        Allpass { buffer: vec![0.0; len.max(1)], index: 0 }
    }

    fn run(&mut self, input: f64) -> f64 {
        let delayed = self.buffer[self.index];
        let out = delayed - input;
        self.buffer[self.index] = input + delayed * 0.5;
        self.index = (self.index + 1) % self.buffer.len();
        out
    }
}

/// Freeverb with `wet` applied as given: the original multiplies it by `scalewet` (3), which this
/// does not, so the same `wet` is quieter than in other Freeverb ports.
#[derive(Debug, Clone)]
struct Reverb {
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
    pre_delay: VecDeque<f64>,
    feedback: f64,
    damp: f64,
    wet_same: f64,
    wet_cross: f64,
    dry: f64,
}

impl Reverb {
    fn new(room_size: f64, damping: f64, wet: f64, dry: f64, pre_delay_ms: f64, width: f64) -> Self {
        let channel = |spread: usize| {
            (
                COMB_TUNING.iter().map(|len| Comb::new(scaled(len + spread))).collect::<Vec<_>>(),
                ALLPASS_TUNING.iter().map(|len| Allpass::new(scaled(len + spread))).collect::<Vec<_>>(),
            )
        };
        let (left_combs, left_allpasses) = channel(0);
        let (right_combs, right_allpasses) = channel(STEREO_SPREAD);
        let delay = ms(pre_delay_ms).round() as usize;
        Reverb {
            combs: [left_combs, right_combs],
            allpasses: [left_allpasses, right_allpasses],
            pre_delay: std::iter::repeat(0.0).take(delay).collect(),
            feedback: reverb_feedback(room_size),
            damp: damping * 0.4,
            wet_same: wet * (width / 2.0 + 0.5),
            wet_cross: wet * ((1.0 - width) / 2.0),
            dry,
        }
    }

    fn run(&mut self, frame: [f64; 2]) -> [f64; 2] {
        let mut input = (frame[0] + frame[1]) * 0.015;
        if !self.pre_delay.is_empty() {
            self.pre_delay.push_back(input);
            input = self.pre_delay.pop_front().unwrap_or(0.0);
        }
        let mut wet = [0.0; 2];
        for (channel, out) in wet.iter_mut().enumerate() {
            let mut sum = 0.0;
            for comb in &mut self.combs[channel] {
                sum += comb.run(input, self.feedback, self.damp);
            }
            for allpass in &mut self.allpasses[channel] {
                sum = allpass.run(sum);
            }
            *out = sum;
        }
        [
            frame[0] * self.dry + wet[0] * self.wet_same + wet[1] * self.wet_cross,
            frame[1] * self.dry + wet[1] * self.wet_same + wet[0] * self.wet_cross,
        ]
    }
}

#[derive(Debug, Clone)]
struct Delay {
    buffers: [Vec<f64>; 2],
    index: usize,
    feedback: f64,
    mix: f64,
    tone: Option<f64>,
    tone_state: [f64; 2],
}

impl Delay {
    fn new(time_ms: f64, feedback: f64, mix: f64, tone_hz: Option<f64>) -> Self {
        let len = (ms(time_ms).round() as usize).max(1);
        Delay {
            buffers: [vec![0.0; len], vec![0.0; len]],
            index: 0,
            feedback,
            mix,
            tone: tone_hz.map(|hz| 1.0 - (-TAU * hz.min(NYQUIST_LIMIT) / SAMPLE_RATE).exp()),
            tone_state: [0.0; 2],
        }
    }

    fn run(&mut self, frame: [f64; 2]) -> [f64; 2] {
        let mut out = [0.0; 2];
        for channel in 0..2 {
            let mut delayed = self.buffers[channel][self.index];
            if let Some(coefficient) = self.tone {
                self.tone_state[channel] += coefficient * (delayed - self.tone_state[channel]);
                delayed = self.tone_state[channel];
            }
            let write = frame[channel] + delayed * self.feedback;
            self.buffers[channel][self.index] = if write.abs() < 1e-30 { 0.0 } else { write };
            out[channel] = frame[channel] + delayed * self.mix;
        }
        self.index = (self.index + 1) % self.buffers[0].len();
        out
    }
}

#[derive(Debug, Clone)]
struct Chorus {
    buffers: [Vec<f64>; 2],
    index: usize,
    rate: f64,
    depth: f64,
    delay: f64,
    mix: f64,
}

impl Chorus {
    fn new(rate_hz: f64, depth_ms: f64, delay_ms: f64, mix: f64) -> Self {
        let len = (ms(delay_ms + depth_ms).ceil() as usize) + 4;
        Chorus { buffers: [vec![0.0; len], vec![0.0; len]], index: 0, rate: rate_hz, depth: ms(depth_ms), delay: ms(delay_ms), mix }
    }

    fn run(&mut self, sample: i64, frame: [f64; 2]) -> [f64; 2] {
        let len = self.buffers[0].len();
        let phase = (sample as f64 * self.rate / SAMPLE_RATE).fract();
        let mut out = [0.0; 2];
        for channel in 0..2 {
            self.buffers[channel][self.index] = frame[channel];
            let swing = ((phase + channel as f64 * 0.25) * TAU).sin();
            let back = (self.delay + self.depth * swing).clamp(1.0, (len - 2) as f64);
            let whole = back.floor();
            let fraction = back - whole;
            let at = |offset: usize| self.buffers[channel][(self.index + len - offset) % len];
            let delayed = at(whole as usize) * (1.0 - fraction) + at(whole as usize + 1) * fraction;
            out[channel] = frame[channel] + delayed * self.mix;
        }
        self.index = (self.index + 1) % len;
        out
    }
}

/// White noise from the timeline sample and channel alone, from -1 to 1.
fn noise(sample: i64, channel: usize) -> f64 {
    let mut x = (sample as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (channel as u64 + 1).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^= x >> 33;
    (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0
}

#[derive(Debug, Clone)]
struct Whisper {
    amount: f64,
    envelope: f64,
    attack: f64,
    release: f64,
}

impl Whisper {
    fn new(amount: f64) -> Self {
        Whisper { amount, envelope: 0.0, attack: 1.0 - (-1.0 / ms(5.0)).exp(), release: 1.0 - (-1.0 / ms(60.0)).exp() }
    }

    fn run(&mut self, sample: i64, frame: [f64; 2]) -> [f64; 2] {
        let level = (frame[0].abs() + frame[1].abs()) * 0.5;
        let coefficient = if level > self.envelope { self.attack } else { self.release };
        self.envelope += coefficient * (level - self.envelope);
        if self.envelope < 1e-30 {
            self.envelope = 0.0;
        }
        let mut out = [0.0; 2];
        for channel in 0..2 {
            out[channel] = frame[channel] * (1.0 - self.amount) + noise(sample, channel) * self.envelope * 2.0 * self.amount;
        }
        out
    }
}

#[derive(Debug)]
enum Stage {
    Filter(Biquad),
    Reverb(Box<Reverb>),
    Delay(Delay),
    Chorus(Chorus),
    RingMod { hz: f64, mix: f64 },
    Drive { fade: f64, k: f64, norm: f64 },
    Whisper(Whisper),
    Stereo(f64),
    Gain(f64),
    Wasm(WasmRunner),
}

/// A chain ready to run, with its memory.
#[derive(Debug)]
pub struct VoiceProcessor {
    stages: Vec<Stage>,
}

impl VoiceProcessor {
    /// A fresh processor of `chain`, all its memory silent, for a clip whose audio starts at
    /// timeline sample 0 (see [`VoiceProcessor::for_clip`]).
    pub fn new(chain: &FilterChain) -> Self {
        Self::for_clip(chain, 0)
    }

    /// A fresh processor of `chain` for a clip whose audio starts at timeline sample `clip_start`,
    /// which the `wasm` stages count their `clip_frame` from. Their instances are reset.
    pub fn for_clip(chain: &FilterChain, clip_start: i64) -> Self {
        let stages = chain
            .stages
            .iter()
            .map(|stage| match *stage {
                FilterStage::LowPass { .. } | FilterStage::HighPass { .. } | FilterStage::BandPass { .. } | FilterStage::Peaking { .. } | FilterStage::LowShelf { .. } | FilterStage::HighShelf { .. } => Stage::Filter(Biquad::of(stage)),
                FilterStage::Reverb { room_size, damping, wet, dry, pre_delay_ms, width } => Stage::Reverb(Box::new(Reverb::new(room_size, damping, wet, dry, pre_delay_ms, width))),
                FilterStage::Delay { time_ms, feedback, mix, tone_hz } => Stage::Delay(Delay::new(time_ms, feedback, mix, tone_hz)),
                FilterStage::Chorus { rate_hz, depth_ms, delay_ms, mix } => Stage::Chorus(Chorus::new(rate_hz, depth_ms, delay_ms, mix)),
                FilterStage::RingMod { hz, mix } => Stage::RingMod { hz, mix },
                FilterStage::Drive { amount } => {
                    let k = 1.0 + amount * 19.0;
                    Stage::Drive { fade: (amount / DRIVE_FULL_FROM).min(1.0), k, norm: 1.0 / k.tanh() }
                }
                FilterStage::Whisper { amount } => Stage::Whisper(Whisper::new(amount)),
                FilterStage::Stereo { width } => Stage::Stereo(width),
                FilterStage::Gain { db } => Stage::Gain(10f64.powf(db / 20.0)),
                FilterStage::Wasm { ref plugin, .. } => Stage::Wasm(WasmRunner::new(plugin, clip_start)),
            })
            .collect();
        VoiceProcessor { stages }
    }

    /// Runs one stereo frame, timeline sample `sample`, through every stage.
    pub fn run(&mut self, sample: i64, frame: [f32; 2]) -> [f32; 2] {
        let mut x = [[f64::from(frame[0]), f64::from(frame[1])]];
        self.run_frames(sample, &mut x);
        [x[0][0] as f32, x[0][1] as f32]
    }

    /// Runs the interleaved stereo `frames`, whose first frame is timeline sample `start`.
    pub fn run_block(&mut self, start: i64, frames: &mut [f32]) {
        let mut x: Vec<[f64; 2]> = frames.chunks_exact(MIX_CHANNELS).map(|frame| [f64::from(frame[0]), f64::from(frame[1])]).collect();
        self.run_frames(start, &mut x);
        for (frame, out) in frames.chunks_exact_mut(MIX_CHANNELS).zip(&x) {
            frame[0] = out[0] as f32;
            frame[1] = out[1] as f32;
        }
    }

    /// Runs `frames`, whose first frame is timeline sample `start`, stage after stage. Each stage
    /// keeps its own memory only, so this gives what running frame after frame gives.
    pub fn run_frames(&mut self, start: i64, frames: &mut [[f64; 2]]) {
        for stage in &mut self.stages {
            if let Stage::Wasm(runner) = stage {
                runner.run(start, frames);
                continue;
            }
            for (i, x) in frames.iter_mut().enumerate() {
                let sample = start + i as i64;
                *x = match stage {
                    Stage::Filter(filter) => [filter.run(0, x[0]), filter.run(1, x[1])],
                    Stage::Reverb(reverb) => reverb.run(*x),
                    Stage::Delay(delay) => delay.run(*x),
                    Stage::Chorus(chorus) => chorus.run(sample, *x),
                    Stage::RingMod { hz, mix } => {
                        let carrier = ((sample as f64 * *hz / SAMPLE_RATE).fract() * TAU).sin();
                        let factor = 1.0 - *mix + *mix * carrier;
                        [x[0] * factor, x[1] * factor]
                    }
                    Stage::Drive { fade, k, norm } => {
                        let shaped = |v: f64| (v * *k).tanh() * *norm * *fade + v * (1.0 - *fade);
                        [shaped(x[0]), shaped(x[1])]
                    }
                    Stage::Whisper(whisper) => whisper.run(sample, *x),
                    Stage::Stereo(width) => {
                        let mid = (x[0] + x[1]) * 0.5;
                        let side = (x[0] - x[1]) * 0.5 * *width;
                        [mid + side, mid - side]
                    }
                    Stage::Gain(gain) => [x[0] * *gain, x[1] * *gain],
                    Stage::Wasm(_) => *x,
                };
            }
        }
    }
}

/// The `amount` of a drive stage from which its curve is used alone; below it the curve fades in.
const DRIVE_FULL_FROM: f64 = 0.2;

/// The run of a chain with memory over one clip (see the module documentation): a processor that
/// goes on where the last read stopped, and the samples of that read, so that reading it again
/// gives them back. The owner makes a new one when the chain, the clip's audio or `span` changes;
/// `source` is whatever the owner compares to tell that the clip's audio is the same.
///
/// It is made for one reader reading in order: each read goes on from the last one, or from a
/// little before it. A seek, or a second reader taking turns with the first, starts the run afresh
/// with a preroll each time, which costs that much more work and is not bit for bit the
/// continuous run.
pub struct FilterCache {
    chain: Arc<FilterChain>,
    span: (i64, i64),
    source: Option<crate::project::Clip>,
    preroll: i64,
    /// The processor and the timeline sample it runs next; `None` before the first read.
    live: Option<(VoiceProcessor, i64)>,
    /// The output of the last read, interleaved stereo, from its first timeline sample.
    last: (i64, Vec<f32>),
}

impl FilterCache {
    /// A cache for `chain` over a clip whose audio sounds in timeline samples `span.0..span.1`.
    pub fn new(chain: Arc<FilterChain>, span: (i64, i64)) -> Self {
        let preroll = chain.preroll().max(1);
        FilterCache { chain, span, source: None, preroll, live: None, last: (0, Vec::new()) }
    }

    /// The same, remembering `source`, what the clip's audio comes from.
    pub fn with_source(mut self, source: crate::project::Clip) -> Self {
        self.source = Some(source);
        self
    }

    /// Whether it was made for `chain` over `span`, from the audio of `source`. The gain and fades
    /// of a clip apply after the chain, so `source` may differ from the remembered clip in them;
    /// the comparison copies them over instead of cloning the clip.
    pub fn matches(&mut self, chain: &FilterChain, span: (i64, i64), source: &crate::project::Clip) -> bool {
        if self.span != span || *self.chain != *chain {
            return false;
        }
        let Some(kept) = self.source.as_mut() else { return false };
        kept.gain_db = source.gain_db;
        kept.fade_in = source.fade_in;
        kept.fade_out = source.fade_out;
        *kept == *source
    }

    /// Fills `out` (interleaved stereo) with the chain's output from timeline sample `start`.
    /// `read_input(at, frames)` fills `frames` with the clip's audio before the chain from
    /// timeline sample `at`, zeros where the clip has none.
    pub fn read(&mut self, start: i64, out: &mut [f32], read_input: &mut dyn FnMut(i64, &mut [f32]) -> Result<(), RenderError>) -> Result<(), RenderError> {
        let frames = (out.len() / MIX_CHANNELS) as i64;
        let end = start + frames;
        // The same samples again (a mix of the same block after an edit of the gain).
        let (last_start, last) = &self.last;
        let last_end = last_start + (last.len() / MIX_CHANNELS) as i64;
        if start >= *last_start && end <= last_end && !last.is_empty() {
            let from = (start - last_start) as usize * MIX_CHANNELS;
            out[..frames as usize * MIX_CHANNELS].copy_from_slice(&self.last.1[from..from + frames as usize * MIX_CHANNELS]);
            return Ok(());
        }
        out.fill(0.0);
        // The chain sounds over the clip's audio only.
        let first = start.max(self.span.0);
        let until = end.min(self.span.1);
        if first < until {
            // Go on from the last read when it ended at most a preroll before, or when this read
            // starts inside the last one (a reader that steps back a little): the samples up to
            // where the processor stands come from the last read. Else start afresh, and as the
            // run before would have started: with its preroll.
            let (last_start, last_len) = (self.last.0, (self.last.1.len() / MIX_CHANNELS) as i64);
            let from = match self.live.take() {
                Some((processor, next)) if next <= first && first - next <= self.preroll => Some((processor, next)),
                Some((processor, next)) if next > first && first >= last_start && next <= last_start + last_len && next <= until => Some((processor, next)),
                _ => None,
            };
            let (mut processor, next) = from.unwrap_or_else(|| (VoiceProcessor::for_clip(&self.chain, self.span.0), (first - self.preroll).max(self.span.0)));
            if next > first {
                let to = (first - start) as usize * MIX_CHANNELS;
                let from = (first - last_start) as usize * MIX_CHANNELS;
                let count = (next - first) as usize * MIX_CHANNELS;
                out[to..to + count].copy_from_slice(&self.last.1[from..from + count]);
            }
            let mut input = vec![0.0f32; (until - next) as usize * MIX_CHANNELS];
            read_input(next, &mut input)?;
            let mut x: Vec<[f64; 2]> = input.chunks_exact(MIX_CHANNELS).map(|frame| [f64::from(frame[0]), f64::from(frame[1])]).collect();
            processor.run_frames(next, &mut x);
            let skip = (first - next).max(0) as usize;
            let to = (first.max(next) - start) as usize * MIX_CHANNELS;
            for (frame, sample) in out[to..].chunks_exact_mut(MIX_CHANNELS).zip(&x[skip..]) {
                frame[0] = sample[0] as f32;
                frame[1] = sample[1] as f32;
            }
            self.live = Some((processor, until));
        }
        self.last.0 = start;
        self.last.1.clear();
        self.last.1.extend_from_slice(&out[..frames as usize * MIX_CHANNELS]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| {
            let v = ((i as f64 * hz / SAMPLE_RATE) * TAU).sin() as f32 * 0.5;
            [v, v]
        }).collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|v| v * v).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    fn run(chain: &FilterChain, input: &[f32]) -> Vec<f32> {
        let mut out = input.to_vec();
        VoiceProcessor::new(chain).run_block(0, &mut out);
        out
    }

    #[test]
    fn a_drive_of_zero_leaves_the_sound_as_it_is_and_a_harder_one_raises_quiet_parts() {
        let quiet: Vec<f32> = sine(300.0, 4800).iter().map(|v| v * 0.1).collect();
        let drive = |amount: f64| FilterChain { pitch: 0.0, stages: vec![FilterStage::Drive { amount }] };
        assert_eq!(run(&drive(0.0), &quiet), quiet);
        let (soft, hard) = (rms(&run(&drive(0.1), &quiet)), rms(&run(&drive(0.5), &quiet)));
        assert!(soft > rms(&quiet) && hard > soft, "{} {soft} {hard}", rms(&quiet));
    }

    #[test]
    fn an_empty_chain_leaves_the_sound_as_it_is() {
        let input = sine(440.0, 4800);
        assert_eq!(run(&FilterChain::default(), &input), input);
    }

    #[test]
    fn a_low_pass_takes_away_high_frequencies_and_keeps_low_ones() {
        let chain = FilterChain { pitch: 0.0, stages: vec![FilterStage::LowPass { hz: 500.0, q: default_q() }] };
        let high = run(&chain, &sine(8000.0, 48_000));
        let low = run(&chain, &sine(100.0, 48_000));
        assert!(rms(&high[48_000..]) < 0.01, "8 kHz left: {}", rms(&high[48_000..]));
        assert!((rms(&low[48_000..]) - rms(&sine(100.0, 24_000))).abs() < 0.02);
    }

    #[test]
    fn a_reverb_and_a_delay_leave_a_tail_after_the_sound_stops() {
        for stage in [
            FilterStage::Reverb { room_size: 0.6, damping: 0.4, wet: 0.5, dry: 1.0, pre_delay_ms: 10.0, width: 1.0 },
            FilterStage::Delay { time_ms: 120.0, feedback: 0.5, mix: 0.6, tone_hz: Some(3000.0) },
        ] {
            let chain = FilterChain { pitch: 0.0, stages: vec![stage.clone()] };
            let mut input = sine(440.0, 9600);
            input.resize(48_000 * 2, 0.0);
            let out = run(&chain, &input);
            assert!(rms(&out[2 * 14_400..2 * 24_000]) > 0.005, "{stage:?}: no tail");
        }
    }

    #[test]
    fn the_same_input_gives_the_same_output() {
        let chain = FilterChain {
            pitch: 0.0,
            stages: vec![
                FilterStage::Chorus { rate_hz: 0.7, depth_ms: 3.0, delay_ms: 15.0, mix: 0.5 },
                FilterStage::Whisper { amount: 0.4 },
                FilterStage::Reverb { room_size: 0.5, damping: 0.5, wet: 0.3, dry: 1.0, pre_delay_ms: 0.0, width: 0.5 },
            ],
        };
        let input = sine(300.0, 9600);
        assert_eq!(run(&chain, &input), run(&chain, &input));
    }

    #[test]
    fn a_sequential_read_is_one_run_and_a_seek_comes_close_to_it() {
        let chain = Arc::new(FilterChain { pitch: 0.0, stages: vec![FilterStage::HighPass { hz: 200.0, q: 0.7 }, FilterStage::Delay { time_ms: 50.0, feedback: 0.3, mix: 0.5, tone_hz: None }] });
        let span = (1000, 150_000);
        let source = |at: i64, frames: &mut [f32]| -> Result<(), RenderError> {
            for (i, frame) in frames.chunks_exact_mut(2).enumerate() {
                let t = at + i as i64;
                let v = if (span.0..span.1).contains(&t) { ((t as f64 * 330.0 / SAMPLE_RATE) * TAU).sin() as f32 * 0.4 } else { 0.0 };
                frame[0] = v;
                frame[1] = -v;
            }
            Ok(())
        };
        // Read in order in blocks of an odd size, as playback does.
        let mut whole = vec![0.0; 2 * 150_000];
        let mut cache = FilterCache::new(chain.clone(), span);
        for (n, block) in whole.chunks_mut(2 * 1111).enumerate() {
            cache.read(n as i64 * 1111, block, &mut { source }).unwrap();
        }
        // Reading the last block again gives it back.
        let last = 150_000 / 1111 * 1111;
        let mut again = vec![0.0; 2 * (150_000 - last)];
        cache.read(last as i64, &mut again, &mut { source }).unwrap();
        assert!(again == whole[2 * last..]);
        // It is one run over the clip: bit for bit what one processor gives.
        let mut reference = vec![0.0; 2 * 150_000];
        source(0, &mut reference).unwrap();
        VoiceProcessor::for_clip(&chain, span.0).run_block(0, &mut reference);
        reference[..2 * span.0 as usize].fill(0.0);
        assert!(whole == reference, "the blocks differ from one run");
        // A reader that steps back half a block (but not to the last block's start) goes on
        // without starting afresh: still bit for bit the one run.
        let mut stepped = vec![0.0; 2 * 150_000];
        let mut cache = FilterCache::new(chain.clone(), span);
        let (block, mut at) = (1111usize, 0usize);
        while at < 150_000 {
            let len = block.min(150_000 - at);
            cache.read(at as i64, &mut stepped[2 * at..2 * (at + len)], &mut { source }).unwrap();
            if at + len >= 150_000 { break; }
            at += len;
            // Read the second half of the last block again together with the next one.
            let back = at - block / 2;
            let len = (block + block / 2).min(150_000 - back);
            let mut part = vec![0.0; 2 * len];
            cache.read(back as i64, &mut part, &mut { source }).unwrap();
            stepped[2 * back..2 * (back + len)].copy_from_slice(&part);
            at = back + len;
        }
        assert!(stepped == reference, "stepping back started the run afresh");
        // A seek starts afresh a preroll before: what rings on longer than that is left out.
        for start in [47_000, 96_100, 1000, 1500] {
            let mut block = vec![0.0; 2 * 3000];
            FilterCache::new(chain.clone(), span).read(start, &mut block, &mut { source }).unwrap();
            let part = &whole[2 * start as usize..2 * (start as usize + 3000)];
            let worst = block.iter().zip(part).fold(0.0f32, |worst, (a, b)| worst.max((a - b).abs()));
            assert!(worst < 1e-3, "seek to {start} differs by {worst}");
        }
    }

    #[test]
    fn chains_are_read_strictly() {
        let good: FilterChain = serde_json::from_str(r#"{"pitch":-1,"stages":[{"kind":"low_pass","hz":3000},{"kind":"reverb","room_size":0.3,"damping":0.5,"wet":0.3}]}"#).unwrap();
        assert!(check_filter_chain(&good).is_ok());
        assert_eq!(good.stages[0], FilterStage::LowPass { hz: 3000.0, q: default_q() });
        for bad in [
            r#"{"stages":[{"kind":"low_pass","hz":3000,"gain":1}]}"#,
            r#"{"stages":[{"kind":"flanger","rate":1}]}"#,
            r#"{"stages":[],"speed":1}"#,
        ] {
            assert!(serde_json::from_str::<FilterChain>(bad).is_err(), "{bad}");
        }
        for bad in [
            r#"{"pitch":13}"#,
            r#"{"stages":[{"kind":"low_pass","hz":10}]}"#,
            r#"{"stages":[{"kind":"delay","time_ms":100,"feedback":0.99,"mix":0.5}]}"#,
            r#"{"stages":[{"kind":"reverb","room_size":1.5,"damping":0.5,"wet":0.3}]}"#,
            r#"{"stages":[{"kind":"gain","db":30}]}"#,
        ] {
            let chain: FilterChain = serde_json::from_str(bad).unwrap();
            assert!(check_filter_chain(&chain).is_err(), "{bad}");
        }
        let long = FilterChain { pitch: 0.0, stages: vec![FilterStage::Gain { db: 0.0 }; MAX_FILTER_STAGES + 1] };
        assert!(check_filter_chain(&long).is_err());
    }

    #[test]
    fn the_robot_is_built_in_and_pack_effects_come_from_the_table() {
        assert!(resolve_audio_filter(ROBOT_AUDIO_FILTER).is_some_and(|chain| chain.is_stateless()));
        assert!(is_known_audio_filter_id("robot") && is_known_audio_filter_id("pack/item"));
        assert!(!is_known_audio_filter_id("helium") && !is_known_audio_filter_id("/item") && !is_known_audio_filter_id("pack/"));
    }
}
