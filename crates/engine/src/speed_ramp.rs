//! Speed ramps: a clip whose speed changes along a curve instead of staying fixed.
//!
//! The curve is given over the moving part of the clip, from 0 (its first frame) to 1 (its end),
//! so it stretches with the clip when the clip is trimmed or retimed. The source position played
//! `u` of the way through is `duration * F(u)`, where `F` is the integral of the speed over the
//! curve; `F(1)` is the mean speed, so the clip lasts `source range / F(1)`. `F` is tabulated once
//! per curve with positive weights, so it is strictly increasing and the mapping is monotonic and
//! the same on every run (preview and export pick the same source frames).

use crate::clip_animation::Ease;
use crate::project::{MAX_SPEED, MIN_SPEED};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

/// Cells of the table of the integral; each cell is integrated with Simpson's rule.
const TABLE_CELLS: usize = 4096;
/// The most points of a ramp.
pub const MAX_RAMP_POINTS: usize = 64;

/// One point of a speed curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RampPoint {
    /// Where on the moving part of the clip, 0 at its first frame and 1 at its end.
    pub at: f64,
    /// The speed there, [`MIN_SPEED`] to [`MAX_SPEED`].
    pub speed: f64,
    /// How the speed goes from this point to the next; ignored on the last point. An ease that
    /// overshoots is held inside the speed range.
    #[serde(default)]
    pub ease: Ease,
}

/// A speed curve that replaces the fixed speed of a clip. See the module docs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedRamp {
    /// At least two points, the first at 0 and the last at 1, in strictly increasing order.
    pub points: Vec<RampPoint>,
    /// The integral at the edges of the cells, built on first use.
    #[serde(skip)]
    table: OnceLock<Arc<[f64]>>,
}

impl PartialEq for SpeedRamp {
    fn eq(&self, other: &Self) -> bool {
        self.points == other.points
    }
}

/// The ready-made ramps of the inspector and of the MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RampPreset {
    /// Slow at the start, fast at the end.
    RampUp,
    /// Fast at the start, slow at the end.
    RampDown,
    /// Normal speed, slow in the middle ("bullet time"), normal again.
    SlowMiddle,
    /// Normal speed, fast in the middle, normal again.
    FastMiddle,
}

impl RampPreset {
    pub const ALL: [RampPreset; 4] = [RampPreset::RampUp, RampPreset::RampDown, RampPreset::SlowMiddle, RampPreset::FastMiddle];

    /// The curve of the preset.
    pub fn ramp(self) -> SpeedRamp {
        let point = |at, speed, ease| RampPoint { at, speed, ease };
        let points = match self {
            RampPreset::RampUp => vec![point(0.0, 0.5, Ease::InOutSine), point(1.0, 3.0, Ease::Linear)],
            RampPreset::RampDown => vec![point(0.0, 3.0, Ease::InOutSine), point(1.0, 0.5, Ease::Linear)],
            RampPreset::SlowMiddle => vec![
                point(0.0, 1.0, Ease::InOutSine),
                point(0.35, 0.2, Ease::Linear),
                point(0.65, 0.2, Ease::InOutSine),
                point(1.0, 1.0, Ease::Linear),
            ],
            RampPreset::FastMiddle => vec![
                point(0.0, 1.0, Ease::InOutSine),
                point(0.35, 4.0, Ease::Linear),
                point(0.65, 4.0, Ease::InOutSine),
                point(1.0, 1.0, Ease::Linear),
            ],
        };
        SpeedRamp::new(points)
    }

    /// The name used in the MCP tools.
    pub fn name(self) -> &'static str {
        match self {
            RampPreset::RampUp => "rampUp",
            RampPreset::RampDown => "rampDown",
            RampPreset::SlowMiddle => "slowMiddle",
            RampPreset::FastMiddle => "fastMiddle",
        }
    }

    /// The preset named `name` (see [`RampPreset::name`]).
    pub fn from_name(name: &str) -> Option<RampPreset> {
        RampPreset::ALL.into_iter().find(|preset| preset.name() == name)
    }
}

impl SpeedRamp {
    pub fn new(points: Vec<RampPoint>) -> SpeedRamp {
        SpeedRamp { points, table: OnceLock::new() }
    }

    /// What is wrong with the curve, or `None` when it can be used.
    pub fn problem(&self) -> Option<String> {
        let points = &self.points;
        if points.len() < 2 || points.len() > MAX_RAMP_POINTS {
            return Some(format!("a speed ramp needs 2 to {MAX_RAMP_POINTS} points"));
        }
        if points[0].at != 0.0 || points[points.len() - 1].at != 1.0 {
            return Some("a speed ramp starts at 0 and ends at 1".to_owned());
        }
        if points.windows(2).any(|pair| !(pair[0].at < pair[1].at)) {
            return Some("the points of a speed ramp must be in increasing order".to_owned());
        }
        if let Some(point) = points.iter().find(|point| !crate::project::speed_in_range(point.speed)) {
            return Some(format!("speed {} is outside {MIN_SPEED} to {MAX_SPEED}", point.speed));
        }
        None
    }

    /// The speed `u` of the way through the moving part, inside the speed range. Before 0 it is
    /// the speed of the first point, past 1 that of the last.
    pub fn speed_at(&self, u: f64) -> f64 {
        let points = &self.points;
        let Some(first) = points.first() else { return 1.0 };
        if points.len() < 2 || u <= first.at {
            return clamp_speed(first.speed);
        }
        let last = points[points.len() - 1];
        if u >= last.at {
            return clamp_speed(last.speed);
        }
        let i = points.partition_point(|point| point.at <= u).saturating_sub(1).min(points.len() - 2);
        let (a, b) = (points[i], points[i + 1]);
        let span = b.at - a.at;
        let p = if span > 0.0 { (u - a.at) / span } else { 1.0 };
        clamp_speed(a.speed + (b.speed - a.speed) * a.ease.apply(p))
    }

    fn table(&self) -> &[f64] {
        self.table.get_or_init(|| {
            let mut table = Vec::with_capacity(TABLE_CELLS + 1);
            let mut sum = 0.0;
            table.push(0.0);
            let h = 1.0 / TABLE_CELLS as f64;
            for k in 0..TABLE_CELLS {
                let a = k as f64 * h;
                sum += h / 6.0 * (self.speed_at(a) + 4.0 * self.speed_at(a + h / 2.0) + self.speed_at(a + h));
                table.push(sum);
            }
            table.into()
        })
    }

    /// The mean speed over the curve: the source played by the whole moving part per timeline tick.
    pub fn mean_speed(&self) -> f64 {
        self.table()[TABLE_CELLS]
    }

    /// The integral of the speed from 0 to `u`: the source played `u` of the way through, as a
    /// fraction of the moving part's length. Linear with the end speeds outside 0..1.
    pub fn integral(&self, u: f64) -> f64 {
        let table = self.table();
        if u <= 0.0 {
            return u * self.speed_at(0.0);
        }
        if u >= 1.0 {
            return table[TABLE_CELLS] + (u - 1.0) * self.speed_at(1.0);
        }
        let x = u * TABLE_CELLS as f64;
        let k = (x as usize).min(TABLE_CELLS - 1);
        let frac = x - k as f64;
        table[k] + (table[k + 1] - table[k]) * frac
    }

    /// The source ticks played `offset` timeline ticks into a moving part `length` ticks long,
    /// rounded down. Monotonic in `offset`.
    pub fn source_offset(&self, offset: i64, length: i64) -> i64 {
        if length <= 0 {
            return 0;
        }
        let u = offset as f64 / length as f64;
        (self.integral(u) * length as f64).floor() as i64
    }

    /// The largest `offset` whose [`SpeedRamp::source_offset`] is at most `source`: the inverse,
    /// rounded down.
    pub fn timeline_offset(&self, source: i64, length: i64) -> i64 {
        if length <= 0 {
            return 0;
        }
        // The speed is at least MIN_SPEED, so the answer is within source / MIN_SPEED of 0.
        let reach = ((source.unsigned_abs() as f64 / MIN_SPEED).ceil() as i64).saturating_add(2);
        let (mut low, mut high) = (-reach, reach);
        while low < high {
            let mid = low + (high - low + 1) / 2;
            if self.source_offset(mid, length) <= source {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        low
    }

    /// The timeline length of a moving part that plays `source` ticks: `source / mean speed`,
    /// rounded, at least 1.
    pub fn duration_for(&self, source: i64) -> i64 {
        ((source as f64 / self.mean_speed()).round() as i64).max(1)
    }
}

fn clamp_speed(speed: f64) -> f64 {
    if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_curve_is_a_fixed_speed() {
        let ramp = SpeedRamp::new(vec![RampPoint { at: 0.0, speed: 2.0, ease: Ease::Linear }, RampPoint { at: 1.0, speed: 2.0, ease: Ease::Linear }]);
        assert!((ramp.mean_speed() - 2.0).abs() < 1e-12);
        assert_eq!(ramp.source_offset(45_000, 90_000), 90_000);
        assert_eq!(ramp.duration_for(180_000), 90_000);
    }

    #[test]
    fn linear_ramp_integral_is_exact() {
        // speed 1 -> 3: F(u) = u + u^2, mean 2.
        let ramp = SpeedRamp::new(vec![RampPoint { at: 0.0, speed: 1.0, ease: Ease::Linear }, RampPoint { at: 1.0, speed: 3.0, ease: Ease::Linear }]);
        assert!((ramp.mean_speed() - 2.0).abs() < 1e-9);
        for u in [0.1, 0.25, 0.5, 0.9] {
            assert!((ramp.integral(u) - (u + u * u)).abs() < 1e-7, "{u}");
        }
    }

    #[test]
    fn presets_are_valid_and_monotonic_with_an_inverse() {
        for preset in RampPreset::ALL {
            let ramp = preset.ramp();
            assert_eq!(ramp.problem(), None, "{preset:?}");
            assert_eq!(RampPreset::from_name(preset.name()), Some(preset));
            let length = 5 * 90_000;
            let mut previous = -1;
            for offset in (0..=length).step_by(997) {
                let source = ramp.source_offset(offset, length);
                assert!(source >= previous, "{preset:?} not monotonic at {offset}");
                previous = source;
                let back = ramp.timeline_offset(source, length);
                assert!(ramp.source_offset(back, length) <= source && ramp.source_offset(back + 1, length) > source, "{preset:?} inverse at {offset}");
                assert!(back >= offset, "the inverse is the largest offset playing that source");
            }
        }
        // The shapes: slow-middle plays the middle slower than the edges, ramp-up ends faster.
        let slow = RampPreset::SlowMiddle.ramp();
        assert!(slow.speed_at(0.5) < slow.speed_at(0.0));
        let up = RampPreset::RampUp.ramp();
        assert!(up.speed_at(0.9) > up.speed_at(0.1));
    }

    #[test]
    fn overshooting_ease_stays_in_range() {
        let ramp = SpeedRamp::new(vec![RampPoint { at: 0.0, speed: 0.1, ease: Ease::BackIn { amplitude: 3.0 } }, RampPoint { at: 1.0, speed: 10.0, ease: Ease::Linear }]);
        for k in 0..=100 {
            let speed = ramp.speed_at(k as f64 / 100.0);
            assert!((MIN_SPEED..=MAX_SPEED).contains(&speed));
        }
    }

    #[test]
    fn bad_curves_are_refused() {
        let p = |at, speed| RampPoint { at, speed, ease: Ease::Linear };
        assert!(SpeedRamp::new(vec![p(0.0, 1.0)]).problem().is_some());
        assert!(SpeedRamp::new(vec![p(0.0, 1.0), p(0.9, 1.0)]).problem().is_some());
        assert!(SpeedRamp::new(vec![p(0.0, 1.0), p(0.5, 1.0), p(0.5, 2.0), p(1.0, 1.0)]).problem().is_some());
        assert!(SpeedRamp::new(vec![p(0.0, 0.0), p(1.0, 1.0)]).problem().is_some());
    }

    #[test]
    fn serde_skips_the_table() {
        let ramp = RampPreset::RampUp.ramp();
        ramp.mean_speed();
        let text = serde_json::to_string(&ramp).unwrap();
        assert!(!text.contains("table"));
        let back: SpeedRamp = serde_json::from_str(&text).unwrap();
        assert_eq!(back, ramp);
    }
}
