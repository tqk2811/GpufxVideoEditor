//! Motion paths: a clip moves along a curve written as two equations, `x = f(t)` and `y = g(t)`,
//! with an optional third for its rotation.
//!
//! The expressions are those of the `expr` parameters of the effects (crate `gpufx-expr`): numbers,
//! the variables below, `+ - * / ^`, parentheses and a fixed list of math functions.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `t` | seconds since the start of the path: the start of the clip plus [`MotionPath::origin`] |
//! | `d` | the span of the path in seconds: [`MotionPath::span`], else the length of the clip |
//! | `p` | `t / d`, from 0 to 1 over the span |
//! | `dir` | rotation only: the heading of the path at `t` on screen (the frame's aspect counted), in clockwise degrees like the Rotation property (0 is to the right) |
//!
//! `x` and `y` are offsets in parts of the frame width and height. They are not part of the
//! clip's own place ([`crate::Clip::transform_at`]): like the pose of a preset animation they are
//! laid on top of it where the clip is drawn ([`crate::Clip::path_pose_at`]), so dragging the
//! picture moves the place the path starts from. The rotation is added to the Rotation property.
//! A value that is not finite counts as 0.
//!
//! A split or a trim of the start moves `origin` and sets `span` to the length the path had, so
//! the motion goes on where it was rather than starting again.

use std::sync::OnceLock;

use gpufx_expr::Expr;
/// The names of the functions and constants an expression may use.
pub use gpufx_expr::{constant_names, function_names};
use serde::{Deserialize, Serialize};

/// Step of the finite difference that gives `dir`, in seconds.
const DIR_STEP: f64 = 1e-3;

/// A curve a clip moves along. Empty `x` or `y` is 0.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MotionPath {
    #[serde(default)]
    pub x: String,
    #[serde(default)]
    pub y: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<String>,
    /// Seconds added to the time since the start of the clip to give `t`: what a split or a start
    /// trim cut off the front.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub origin: f64,
    /// The `d` of the path in seconds. Absent: the length of the clip. Set by a split or a trim so
    /// the shorter piece keeps the motion of the whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<f64>,
    /// Layer model: the point the frame turns, scales and skews around, in the 0..1 space of the
    /// frame, in place of the static anchor while present. Not drawn before layer model phase 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_y: Option<String>,
    /// Layer model: factors on the width and the height of the frame, times its scale (empty: 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_y: Option<String>,
    /// Layer model: degrees of skew added to those of the layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skew_x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skew_y: Option<String>,
    /// The parsed expressions, made on first use. They are of the texts above as they were then:
    /// a path whose texts changed afterwards is parsed again on each use (build a new path instead).
    #[serde(skip)]
    compiled: OnceLock<(Texts, Option<Compiled>)>,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl PartialEq for MotionPath {
    fn eq(&self, other: &Self) -> bool {
        self.x == other.x && self.y == other.y && self.rotation == other.rotation && self.origin == other.origin && self.span == other.span && self.frame_equations() == other.frame_equations()
    }
}

type Texts = (String, String, Option<String>);

#[derive(Debug, Clone)]
struct Compiled {
    x: Option<Expr>,
    y: Option<Expr>,
    rotation: Option<Expr>,
}

/// Which expression of a path a problem is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathField {
    X,
    Y,
    Rotation,
    AnchorX,
    AnchorY,
    ScaleX,
    ScaleY,
    SkewX,
    SkewY,
}

impl PathField {
    pub fn name(self) -> &'static str {
        match self {
            PathField::X => "x",
            PathField::Y => "y",
            PathField::Rotation => "rotation",
            PathField::AnchorX => "anchor_x",
            PathField::AnchorY => "anchor_y",
            PathField::ScaleX => "scale_x",
            PathField::ScaleY => "scale_y",
            PathField::SkewX => "skew_x",
            PathField::SkewY => "skew_y",
        }
    }
}

/// The variables of `x` and `y`.
pub fn position_vars() -> Vec<String> {
    ["t", "d", "p"].map(String::from).to_vec()
}

/// The variables of the rotation: those of the position and `dir`.
pub fn rotation_vars() -> Vec<String> {
    ["t", "d", "p", "dir"].map(String::from).to_vec()
}

fn parse_optional(text: &str, vars: &[String]) -> Result<Option<Expr>, String> {
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Expr::parse(text, vars).map(Some).map_err(|e| e.to_string())
    }
}

fn finite(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// Ready-made paths offered by the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPreset {
    Circle,
    FigureEight,
    SineWave,
    Spiral,
}

impl PathPreset {
    pub const ALL: [PathPreset; 4] = [PathPreset::Circle, PathPreset::FigureEight, PathPreset::SineWave, PathPreset::Spiral];

    pub fn path(self) -> MotionPath {
        let (x, y) = match self {
            PathPreset::Circle => ("0.2*cos(tau*p)", "0.2*sin(tau*p)"),
            PathPreset::FigureEight => ("0.25*sin(tau*p)", "0.15*sin(2*tau*p)"),
            PathPreset::SineWave => ("0.6*(p-0.5)", "0.1*sin(2*tau*p)"),
            PathPreset::Spiral => ("0.3*p*cos(2*tau*p)", "0.3*p*sin(2*tau*p)"),
        };
        MotionPath::new(x, y, None)
    }
}

impl MotionPath {
    pub fn new(x: impl Into<String>, y: impl Into<String>, rotation: Option<String>) -> Self {
        Self { x: x.into(), y: y.into(), rotation, origin: 0.0, span: None, anchor_x: None, anchor_y: None, scale_x: None, scale_y: None, skew_x: None, skew_y: None, compiled: OnceLock::new() }
    }

    /// The same path with an empty cache of parsed expressions, its time base kept.
    pub fn fresh(&self) -> Self {
        let [anchor_x, anchor_y, scale_x, scale_y, skew_x, skew_y] = self.frame_equations().map(|(_, text)| text.cloned());
        Self { origin: self.origin, span: self.span, anchor_x, anchor_y, scale_x, scale_y, skew_x, skew_y, ..Self::new(self.x.clone(), self.y.clone(), self.rotation.clone()) }
    }

    /// The equations of the frame a layer path adds (anchor, scale and skew), with their fields.
    pub fn frame_equations(&self) -> [(PathField, Option<&String>); 6] {
        [
            (PathField::AnchorX, self.anchor_x.as_ref()),
            (PathField::AnchorY, self.anchor_y.as_ref()),
            (PathField::ScaleX, self.scale_x.as_ref()),
            (PathField::ScaleY, self.scale_y.as_ref()),
            (PathField::SkewX, self.skew_x.as_ref()),
            (PathField::SkewY, self.skew_y.as_ref()),
        ]
    }

    /// Whether the path has an equation of the frame (anchor, scale or skew) that is not empty.
    pub fn has_frame_equations(&self) -> bool {
        self.frame_equations().iter().any(|(_, text)| text.is_some_and(|text| !text.trim().is_empty()))
    }

    /// Whether `texts` are the texts of the path now, compared in place (no copy per sample).
    fn same_texts(&self, texts: &Texts) -> bool {
        texts.0 == self.x && texts.1 == self.y && texts.2 == self.rotation
    }

    /// The parsed expressions, `None` when one does not parse.
    fn compile(&self) -> (Texts, Option<Compiled>) {
        let position = position_vars();
        let parsed = (|| {
            Some(Compiled {
                x: parse_optional(&self.x, &position).ok()?,
                y: parse_optional(&self.y, &position).ok()?,
                rotation: match &self.rotation {
                    Some(text) => parse_optional(text, &rotation_vars()).ok()?,
                    None => None,
                },
            })
        })();
        ((self.x.clone(), self.y.clone(), self.rotation.clone()), parsed)
    }

    fn with_compiled<R>(&self, f: impl FnOnce(Option<&Compiled>) -> R) -> R {
        let cached = self.compiled.get_or_init(|| self.compile());
        if self.same_texts(&cached.0) {
            f(cached.1.as_ref())
        } else {
            f(self.compile().1.as_ref())
        }
    }

    /// Every expression that does not parse, with why, the equations of the frame included. The
    /// frame equations take the variables of `x` and `y`.
    pub fn problems(&self) -> Vec<(PathField, String)> {
        let position = position_vars();
        let mut problems: Vec<(PathField, String)> = self.problem().into_iter().collect();
        for (field, text) in self.frame_equations() {
            if let Some(Err(e)) = text.map(|text| parse_optional(text, &position)) {
                problems.push((field, e));
            }
        }
        problems
    }

    /// The first expression of the position or the rotation that does not parse, and why.
    pub fn problem(&self) -> Option<(PathField, String)> {
        let position = position_vars();
        if let Err(e) = parse_optional(&self.x, &position) {
            return Some((PathField::X, e));
        }
        if let Err(e) = parse_optional(&self.y, &position) {
            return Some((PathField::Y, e));
        }
        if let Some(text) = &self.rotation {
            if let Err(e) = parse_optional(text, &rotation_vars()) {
                return Some((PathField::Rotation, e));
            }
        }
        None
    }

    /// Whether the path has a rotation expression (that is not empty).
    pub fn rotates(&self) -> bool {
        self.rotation.as_deref().is_some_and(|text| !text.trim().is_empty())
    }

    /// The `t` and `d` of the path `elapsed` seconds after the start of a clip `length` seconds
    /// long: with [`Self::origin`] added and [`Self::span`] in place of the length. An origin or a
    /// span that is not finite (or a span not above 0) is left out.
    pub fn local_time(&self, elapsed: f64, length: f64) -> (f64, f64) {
        let origin = if self.origin.is_finite() { self.origin } else { 0.0 };
        let span = self.span.filter(|span| span.is_finite() && *span > 0.0).unwrap_or(length);
        (elapsed + origin, span)
    }

    /// The offset `[x, y]` at path time `t` of a path of span `d`, in parts of the frame. 0 when
    /// an expression does not parse.
    pub fn offset_at(&self, t: f64, d: f64) -> [f64; 2] {
        self.with_compiled(|c| c.map_or([0.0, 0.0], |c| offset(c, t, d)))
    }

    /// The added rotation at path time `t` of a path of span `d`, in clockwise degrees, for a
    /// frame of `output_aspect` (width over height), which `dir` needs.
    pub fn rotation_at(&self, t: f64, d: f64, output_aspect: f64) -> f64 {
        self.with_compiled(|c| c.map_or(0.0, |c| rotation(c, t, d, output_aspect)))
    }

    /// The offset and the added rotation at once, at path time `t`.
    pub fn sample(&self, t: f64, d: f64, output_aspect: f64) -> ([f64; 2], f64) {
        self.with_compiled(|c| c.map_or(([0.0, 0.0], 0.0), |c| (offset(c, t, d), rotation(c, t, d, output_aspect))))
    }
}

fn eval(expr: &Option<Expr>, vars: &[f64]) -> f64 {
    expr.as_ref().map_or(0.0, |e| finite(e.eval(vars)))
}

fn position_values(t: f64, d: f64) -> [f64; 3] {
    let p = if d > 0.0 { t / d } else { 0.0 };
    [t, d, p]
}

fn offset(c: &Compiled, t: f64, d: f64) -> [f64; 2] {
    let vars = position_values(t, d);
    [eval(&c.x, &vars), eval(&c.y, &vars)]
}

/// The heading of the path at `t` on screen in clockwise degrees (y goes down), from a central
/// difference. `x` counts in frame widths and `y` in frame heights, so the step of `x` is scaled
/// by `output_aspect` to compare the two in the same unit. 0 where the path stands still.
fn heading(c: &Compiled, t: f64, d: f64, output_aspect: f64) -> f64 {
    let ([x0, y0], [x1, y1]) = (offset(c, t - DIR_STEP, d), offset(c, t + DIR_STEP, d));
    let aspect = if output_aspect.is_finite() && output_aspect > 0.0 { output_aspect } else { 1.0 };
    let (dx, dy) = ((x1 - x0) * aspect, y1 - y0);
    if dx.abs() < 1e-12 && dy.abs() < 1e-12 {
        0.0
    } else {
        finite(dy.atan2(dx).to_degrees())
    }
}

fn rotation(c: &Compiled, t: f64, d: f64, output_aspect: f64) -> f64 {
    let Some(expr) = &c.rotation else { return 0.0 };
    let [t, d, p] = position_values(t, d);
    finite(expr.eval(&[t, d, p, heading(c, t, d, output_aspect)]))
}

/// One sample of the path of a layer (layer model), every equation read as it is: nothing that is
/// not finite is turned into 0 (see [`MotionPath::layer_sample`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerPathSample {
    /// Offset of the frame, in parts of the parent frame.
    pub offset: [f64; 2],
    /// Degrees added to the rotation of the layer.
    pub rotation: f64,
    /// The pivot in the 0..1 space of the frame, per axis, when the path has an equation for it.
    pub anchor: [Option<f64>; 2],
    /// Factors on the width and the height of the frame (1 without an equation).
    pub scale: [f64; 2],
    /// Degrees of skew added to those of the layer.
    pub skew: [f64; 2],
}

impl MotionPath {
    /// Every equation of the path of a layer at path time `t` of a path of span `d`, for a parent
    /// frame of `aspect` (which `dir` needs). Fails with the field and why when an equation does
    /// not parse or gives a value that is not finite: a layer path never counts such a value as 0
    /// (user chốt 2026-12-12).
    pub fn layer_sample(&self, t: f64, d: f64, aspect: f64) -> Result<LayerPathSample, (PathField, String)> {
        let position = position_vars();
        let vars = position_values(t, d);
        let read = |field: PathField, text: Option<&String>| -> Result<Option<f64>, (PathField, String)> {
            let Some(expr) = text.map(|text| parse_optional(text, &position)).transpose().map_err(|e| (field, e))?.flatten() else { return Ok(None) };
            let value = expr.eval_raw(&vars);
            if value.is_finite() {
                Ok(Some(value))
            } else {
                Err((field, format!("the value is {value}, not a finite number")))
            }
        };
        let x = read(PathField::X, Some(&self.x))?.unwrap_or(0.0);
        let y = read(PathField::Y, Some(&self.y))?.unwrap_or(0.0);
        let rotation = match self.rotation.as_ref().filter(|text| !text.trim().is_empty()) {
            None => 0.0,
            Some(text) => {
                let expr = parse_optional(text, &rotation_vars()).map_err(|e| (PathField::Rotation, e))?.expect("not empty");
                // The heading reads `x` and `y` around `t`; they were finite at `t` itself.
                let compiled = Compiled { x: parse_optional(&self.x, &position).ok().flatten(), y: parse_optional(&self.y, &position).ok().flatten(), rotation: None };
                let ([x0, y0], [x1, y1]) = (offset_raw(&compiled, t - DIR_STEP, d), offset_raw(&compiled, t + DIR_STEP, d));
                let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.0 };
                let (dx, dy) = ((x1 - x0) * aspect, y1 - y0);
                let dir = if dx.abs() < 1e-12 && dy.abs() < 1e-12 { 0.0 } else { dy.atan2(dx).to_degrees() };
                let value = expr.eval_raw(&[vars[0], vars[1], vars[2], dir]);
                if !value.is_finite() {
                    return Err((PathField::Rotation, format!("the value is {value}, not a finite number")));
                }
                value
            }
        };
        let anchor = [read(PathField::AnchorX, self.anchor_x.as_ref())?, read(PathField::AnchorY, self.anchor_y.as_ref())?];
        let scale = [read(PathField::ScaleX, self.scale_x.as_ref())?.unwrap_or(1.0), read(PathField::ScaleY, self.scale_y.as_ref())?.unwrap_or(1.0)];
        let skew = [read(PathField::SkewX, self.skew_x.as_ref())?.unwrap_or(0.0), read(PathField::SkewY, self.skew_y.as_ref())?.unwrap_or(0.0)];
        Ok(LayerPathSample { offset: [x, y], rotation, anchor, scale, skew })
    }
}

/// [`offset`] with no value turned into 0.
fn offset_raw(c: &Compiled, t: f64, d: f64) -> [f64; 2] {
    let vars = position_values(t, d);
    [c.x.as_ref().map_or(0.0, |e| e.eval_raw(&vars)), c.y.as_ref().map_or(0.0, |e| e.eval_raw(&vars))]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }

    #[test]
    fn empty_is_zero_and_vars_work() {
        let path = MotionPath::new("", "p", None);
        assert_eq!(path.offset_at(1.0, 4.0), [0.0, 0.25]);
        let path = MotionPath::new("t", "d", None);
        assert_eq!(path.offset_at(1.5, 3.0), [1.5, 3.0]);
        assert_eq!(MotionPath::new("p", "", None).offset_at(1.0, 0.0), [0.0, 0.0], "p of a clip of no length is 0");
    }

    #[test]
    fn non_finite_counts_as_zero() {
        let path = MotionPath::new("1/0", "log(0-1)", Some("1/0".into()));
        assert_eq!(path.sample(1.0, 2.0, 1.0), ([0.0, 0.0], 0.0));
    }

    #[test]
    fn dir_follows_the_heading() {
        let right = MotionPath::new("t", "", Some("dir".into()));
        close(right.rotation_at(0.5, 1.0, 1.0), 0.0);
        let down = MotionPath::new("", "t", Some("dir".into()));
        close(down.rotation_at(0.5, 1.0, 1.0), 90.0);
        let up = MotionPath::new("", "0-t", Some("dir+10".into()));
        close(up.rotation_at(0.5, 1.0, 1.0), -80.0);
        let still = MotionPath::new("", "", Some("dir".into()));
        assert_eq!(still.rotation_at(0.5, 1.0, 1.0), 0.0);
    }

    #[test]
    fn dir_is_the_heading_on_screen_in_a_wide_frame() {
        // Equal parts of the width and the height: on a 2:1 frame the step sideways is twice as
        // long on screen, so the heading is atan(1/2), not 45 degrees.
        let diagonal = MotionPath::new("t", "t", Some("dir".into()));
        close(diagonal.rotation_at(0.5, 1.0, 2.0), 0.5f64.atan().to_degrees());
        close(diagonal.rotation_at(0.5, 1.0, 1.0), 45.0);
    }

    #[test]
    fn origin_and_span_set_the_path_time() {
        let mut path = MotionPath::new("p", "", None);
        assert_eq!(path.local_time(1.0, 4.0), (1.0, 4.0));
        path.origin = 2.0;
        path.span = Some(8.0);
        assert_eq!(path.local_time(1.0, 4.0), (3.0, 8.0));
        assert_eq!(path.fresh(), path, "a fresh copy keeps the time base");
        path.origin = f64::NAN;
        path.span = Some(0.0);
        assert_eq!(path.local_time(1.0, 4.0), (1.0, 4.0), "broken numbers are left out");
    }

    #[test]
    fn problems_name_the_field() {
        assert_eq!(MotionPath::new("t", "q", None).problem().map(|p| p.0), Some(PathField::Y));
        assert_eq!(MotionPath::new("dir", "", None).problem().map(|p| p.0), Some(PathField::X), "dir is only for the rotation");
        assert_eq!(MotionPath::new("", "", Some("dir*2".into())).problem(), None);
        assert_eq!(MotionPath::new("", "", Some("sin(".into())).problem().map(|p| p.0), Some(PathField::Rotation));
        assert_eq!(MotionPath::new("sin(", "", None).offset_at(1.0, 2.0), [0.0, 0.0]);
    }

    #[test]
    fn changed_texts_are_parsed_again() {
        let mut path = MotionPath::new("1", "", None);
        assert_eq!(path.offset_at(0.0, 1.0)[0], 1.0);
        path.x = "2".into();
        assert_eq!(path.offset_at(0.0, 1.0)[0], 2.0, "the cache is of the old text");
        let cloned = path.clone();
        assert_eq!(cloned, path);
    }

    #[test]
    fn presets_parse() {
        for preset in PathPreset::ALL {
            assert_eq!(preset.path().problem(), None, "{preset:?}");
        }
        let circle = PathPreset::Circle.path().offset_at(0.0, 2.0);
        close(circle[0], 0.2);
        close(circle[1], 0.0);
    }

    #[test]
    fn serde_skips_the_cache_and_an_absent_rotation() {
        let path = MotionPath::new("t", "", None);
        path.offset_at(0.0, 1.0);
        let json = serde_json::to_string(&path).unwrap();
        assert_eq!(json, r#"{"x":"t","y":""}"#);
        let back: MotionPath = serde_json::from_str(&json).unwrap();
        assert_eq!(back, path);
    }
}
