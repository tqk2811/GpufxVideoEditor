//! The Ken Burns effect for a still image: a slow zoom or pan, written as keyframes of the place.
//!
//! The picture starts from the size that covers the whole frame (a source of another shape than
//! the output would leave bars at the fit size), is scaled up by at most the strength, and moves
//! between two poses. Each pose keeps the frame covered, and the motion between two keyframes
//! blends the numbers of the two with one easing, so every frame in between is covered too.

use crate::project::ClipPlacement;
use serde::{Deserialize, Serialize};

/// The most the picture may be scaled up from the size that covers the frame: 100%.
pub const MAX_KEN_BURNS_STRENGTH: f64 = 1.0;
/// The strength an editor starts from: 15% more than the size that covers the frame.
pub const DEFAULT_KEN_BURNS_STRENGTH: f64 = 0.15;

/// How the picture moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KenBurnsPreset {
    ZoomIn,
    ZoomOut,
    /// The picture moves to the left: the view goes from its left edge to its right edge.
    PanLeft,
    PanRight,
    /// The picture moves up.
    PanUp,
    PanDown,
    /// A zoom in or out towards or from a place chosen by the seed.
    Random,
}

impl KenBurnsPreset {
    pub const ALL: [KenBurnsPreset; 7] = [KenBurnsPreset::ZoomIn, KenBurnsPreset::ZoomOut, KenBurnsPreset::PanLeft, KenBurnsPreset::PanRight, KenBurnsPreset::PanUp, KenBurnsPreset::PanDown, KenBurnsPreset::Random];
}

/// The place of the picture at the first and at the last frame of the clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KenBurnsPlan {
    pub start: ClipPlacement,
    pub end: ClipPlacement,
}

/// A view: how much the picture is scaled up from covering the frame, and where it sits in the
/// room that leaves, from 0 (the left or top edges meet) to 1 (the right or bottom edges meet).
#[derive(Clone, Copy)]
struct View {
    zoom: f64,
    u: f64,
    v: f64,
}

/// SplitMix64: a small generator that gives the same numbers for the same seed anywhere.
fn next_unit(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// Where the picture goes for `preset`, for a frame and a source of the given shapes (width over
/// height) and a `strength` from 0 to [`MAX_KEN_BURNS_STRENGTH`]. `seed` only matters to
/// [`KenBurnsPreset::Random`].
pub fn plan(preset: KenBurnsPreset, strength: f64, seed: u64, output_aspect: f64, source_aspect: f64) -> KenBurnsPlan {
    let big = 1.0 + strength;
    let mut state = seed;
    let (from, to) = match preset {
        KenBurnsPreset::ZoomIn => (View { zoom: 1.0, u: 0.5, v: 0.5 }, View { zoom: big, u: 0.5, v: 0.5 }),
        KenBurnsPreset::ZoomOut => (View { zoom: big, u: 0.5, v: 0.5 }, View { zoom: 1.0, u: 0.5, v: 0.5 }),
        KenBurnsPreset::PanLeft => (View { zoom: big, u: 0.0, v: 0.5 }, View { zoom: big, u: 1.0, v: 0.5 }),
        KenBurnsPreset::PanRight => (View { zoom: big, u: 1.0, v: 0.5 }, View { zoom: big, u: 0.0, v: 0.5 }),
        KenBurnsPreset::PanUp => (View { zoom: big, u: 0.5, v: 0.0 }, View { zoom: big, u: 0.5, v: 1.0 }),
        KenBurnsPreset::PanDown => (View { zoom: big, u: 0.5, v: 1.0 }, View { zoom: big, u: 0.5, v: 0.0 }),
        KenBurnsPreset::Random => {
            let zoom_in = next_unit(&mut state) < 0.5;
            let (small_view, big_view) = (View { zoom: 1.0, u: next_unit(&mut state), v: next_unit(&mut state) }, View { zoom: big, u: next_unit(&mut state), v: next_unit(&mut state) });
            if zoom_in {
                (small_view, big_view)
            } else {
                (big_view, small_view)
            }
        }
    };
    // The width that covers the frame, in parts of the frame width, and the height per width.
    let relative = output_aspect / source_aspect;
    let cover = if relative <= 1.0 { 1.0 / relative } else { 1.0 };
    let place = |view: View| {
        let width = cover * view.zoom;
        let height = width * relative;
        ClipPlacement { x: (1.0 - width) * view.u, y: (1.0 - height) * view.v, width }
    };
    KenBurnsPlan { start: place(from), end: place(to) }
}

/// The seed of the clip at `start` ticks that plays `source`: the same for the same clip, so
/// "random" gives a clip the same move each time, and another one to another clip.
pub fn clip_seed(source: &str, start_ticks: i64) -> u64 {
    // FNV-1a over the name and the start.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in source.bytes().chain(start_ticks.to_le_bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
