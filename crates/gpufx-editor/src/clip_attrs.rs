//! Copying the attributes of one clip and pasting them onto others.
//!
//! The attributes come in four groups, see [`AttrGroup`]. A paste replaces the chosen groups of
//! every target, as one edit. A group that does not apply to a target (a picture group on an audio
//! track, effects on a censor region) and a target on a locked track are skipped quietly.

use engine::{edit::EditError, Clip, ClipAnimation, ClipKey, ClipPlacement, ClipProperty, Effect, Keyframe, MotionPath, Project, TrackKind};
use std::collections::BTreeMap;

/// One group of attributes copied and pasted together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttrGroup {
    /// The effects that are not colour adjustments, with their parameters, keyframes and regions.
    Effects,
    /// The colour adjustment effects (see [`is_color_effect`]), with their parameters and keyframes.
    Color,
    /// The static place, opacity and rotation.
    Transform,
    /// The in, out and loop animations, the keyframes of the place, opacity and rotation, and the
    /// motion path.
    Animation,
}

impl AttrGroup {
    pub const ALL: [AttrGroup; 4] = [AttrGroup::Effects, AttrGroup::Color, AttrGroup::Transform, AttrGroup::Animation];

    /// The name an agent gives.
    pub fn name(self) -> &'static str {
        match self {
            AttrGroup::Effects => "effects",
            AttrGroup::Color => "color",
            AttrGroup::Transform => "transform",
            AttrGroup::Animation => "animation",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }
}

/// Which groups a paste replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrGroups {
    pub effects: bool,
    pub color: bool,
    pub transform: bool,
    pub animation: bool,
}

impl Default for AttrGroups {
    fn default() -> Self {
        Self::all()
    }
}

impl AttrGroups {
    pub const fn all() -> Self {
        Self { effects: true, color: true, transform: true, animation: true }
    }

    pub const fn none() -> Self {
        Self { effects: false, color: false, transform: false, animation: false }
    }

    pub fn of(groups: impl IntoIterator<Item = AttrGroup>) -> Self {
        let mut chosen = Self::none();
        for group in groups {
            *chosen.flag_mut(group) = true;
        }
        chosen
    }

    pub fn has(self, group: AttrGroup) -> bool {
        match group {
            AttrGroup::Effects => self.effects,
            AttrGroup::Color => self.color,
            AttrGroup::Transform => self.transform,
            AttrGroup::Animation => self.animation,
        }
    }

    pub fn flag_mut(&mut self, group: AttrGroup) -> &mut bool {
        match group {
            AttrGroup::Effects => &mut self.effects,
            AttrGroup::Color => &mut self.color,
            AttrGroup::Transform => &mut self.transform,
            AttrGroup::Animation => &mut self.animation,
        }
    }

    pub fn is_empty(self) -> bool {
        AttrGroup::ALL.into_iter().all(|group| !self.has(group))
    }
}

/// The last part of the package names of the colour adjustment effects. Packages carry no
/// category, so the colour group is told apart by name.
const COLOR_EFFECTS: &[&str] = &[
    "curves", "eq", "exposure", "grayscale", "greyscale", "hue", "huesaturation", "haldclut", "lut", "lut1d", "lut3d", "vibrance", "selectivecolor", "monochrome", "levels", "brightness", "contrast", "saturation", "white-balance", "whitebalance", "tonemap", "grayworld", "greyedge", "tint", "sepia",
];

/// Whether the effect of `package` adjusts colour: its name, after the last `.` or `/`, starts
/// with `color`/`colour` or is one of a short list.
pub fn is_color_effect(package: &str) -> bool {
    let name = package.rsplit(['.', '/', '\\']).next().unwrap_or(package).to_ascii_lowercase();
    name.starts_with("color") || name.starts_with("colour") || COLOR_EFFECTS.contains(&name.as_str())
}

/// What "Copy attributes" took from a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct CopiedAttributes {
    /// The source file of the clip copied, to tell whether an effect region linked to one of its
    /// motion tracks still means anything on a target.
    pub source: String,
    pub effects: Vec<Effect>,
    pub placement: Option<ClipPlacement>,
    pub opacity: f64,
    pub rotation: f64,
    pub keyframes: BTreeMap<ClipProperty, Vec<Keyframe>>,
    pub path: Option<MotionPath>,
    pub animation: ClipAnimation,
}

impl CopiedAttributes {
    pub fn of(clip: &Clip) -> Self {
        Self {
            source: clip.source.clone(),
            effects: clip.effects.clone(),
            placement: clip.placement,
            opacity: clip.motion.opacity,
            rotation: clip.motion.rotation,
            keyframes: clip.motion.keyframes.clone(),
            path: clip.motion.path.clone(),
            animation: clip.animation.clone(),
        }
    }
}

/// Whether `group` can be pasted on `clip` of a track of `kind`.
pub fn group_applies(group: AttrGroup, kind: TrackKind, clip: &Clip) -> bool {
    if kind == TrackKind::Audio {
        return false;
    }
    match group {
        AttrGroup::Effects | AttrGroup::Color => !clip.is_censor(),
        AttrGroup::Transform | AttrGroup::Animation => true,
    }
}

/// The outcome of a paste: the new project and how many targets took at least one group.
#[derive(Debug, Clone)]
pub struct Pasted {
    pub project: Project,
    pub changed: usize,
}

/// Pastes the `groups` of `copied` onto every clip of `targets`, replacing what they had in those
/// groups. Targets that are missing, on a locked track, or take none of the groups are skipped.
/// The whole paste is checked as one project, so it is all or nothing.
pub fn paste_attributes(project: &Project, copied: &CopiedAttributes, targets: &[ClipKey], groups: AttrGroups) -> Result<Pasted, EditError> {
    let mut next = project.clone();
    let mut changed = 0;
    let mut seen = Vec::new();
    for &key in targets {
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let Some(track) = next.tracks.get(key.track) else { continue };
        if track.locked {
            continue;
        }
        let kind = track.kind;
        let Some(clip) = track.clips.get(key.clip) else { continue };
        let applies = |group: AttrGroup| groups.has(group) && group_applies(group, kind, clip);
        let chosen = AttrGroups::of(AttrGroup::ALL.into_iter().filter(|&group| applies(group)));
        if chosen.is_empty() {
            continue;
        }
        let same_source = clip.source == copied.source;
        // The animations first: a hold changes the clip length and moves its keyframes, which
        // the keyframes pasted below then replace.
        if chosen.animation {
            next = engine::set_animation(&next, key, copied.animation.clone())?;
        }
        let clip = &mut next.tracks[key.track].clips[key.clip];
        if chosen.effects || chosen.color {
            let keep = |effect: &Effect| {
                let color = is_color_effect(&effect.package);
                if color { !chosen.color } else { !chosen.effects }
            };
            let mut effects: Vec<Effect> = clip.effects.iter().filter(|effect| keep(effect)).cloned().collect();
            effects.extend(copied.effects.iter().filter(|effect| !keep(effect)).cloned().map(|mut effect| {
                // A motion track belongs to the source it was made on.
                if !same_source {
                    if let Some(region) = &mut effect.region {
                        region.link = None;
                    }
                }
                effect
            }));
            clip.effects = effects;
        }
        if chosen.transform {
            clip.placement = copied.placement;
            clip.motion.opacity = copied.opacity;
            clip.motion.rotation = copied.rotation;
            if copied.placement.is_none() {
                // As `set_placement`: keyframes of a place there is no more would pull it away.
                clip.motion.keyframes.retain(|property, _| !property.is_placement());
            }
        }
        if chosen.animation {
            clip.motion.keyframes = copied.keyframes.clone();
            clip.motion.path = copied.path.as_ref().map(|path| path.clone().fresh());
        }
        changed += 1;
    }
    let errors = engine::validate::validate(&next, &engine::validate::AcceptAll);
    if !errors.is_empty() {
        return Err(EditError::Invalid(errors));
    }
    Ok(Pasted { project: next, changed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{AnimationRef, EditHistory, Time, Track};
    use serde_json::{json, Map};

    fn effect(package: &str, value: f64) -> Effect {
        let mut params = Map::new();
        params.insert("v".to_owned(), json!(value));
        Effect { package: package.to_owned(), params, keyframes: BTreeMap::new(), region: None }
    }

    fn clip(source: &str, start: i64) -> Clip {
        crate::editor::new_clip(source, Time::from_ticks(start), Time::from_ticks(1_000_000))
    }

    fn project(tracks: Vec<Track>) -> Project {
        let mut project = crate::editor::default_project();
        project.tracks = tracks;
        project
    }

    fn track(kind: TrackKind, clips: Vec<Clip>) -> Track {
        Track { origin: Default::default(), kind, clips, transitions: Vec::new(), locked: false, hidden: false, subtitle: None }
    }

    fn source_clip() -> Clip {
        let mut source = clip("a.mp4", 0);
        source.effects = vec![effect("io.github.tqk2811.gaussian-blur", 3.0), effect("io.github.tqk2811.color-adjust", 0.5)];
        source.placement = Some(ClipPlacement { x: 0.1, y: 0.2, width: 0.5 });
        source.motion.opacity = 0.5;
        source.motion.rotation = 30.0;
        source.motion.keyframes.insert(ClipProperty::Opacity, vec![Keyframe { at: Time::ZERO, value: 0.2, easing: Default::default() }]);
        source.animation.enter = Some(AnimationRef { preset: "fade".to_owned(), duration: Time::from_ticks(100_000) });
        source
    }

    fn key(track: usize, clip: usize) -> ClipKey {
        ClipKey { track, clip }
    }

    #[test]
    fn colour_effects_are_told_apart_by_name() {
        assert!(is_color_effect("io.github.tqk2811.color-adjust"));
        assert!(is_color_effect("ffmpeg/curves"));
        assert!(is_color_effect("Colorbalance"));
        assert!(!is_color_effect("io.github.tqk2811.gaussian-blur"));
        assert!(!is_color_effect("chroma-key"));
    }

    #[test]
    fn paste_replaces_only_the_chosen_groups() {
        let mut target = clip("b.mp4", 2_000_000);
        target.effects = vec![effect("vignette", 1.0), effect("exposure", 2.0)];
        target.motion.rotation = 90.0;
        let p = project(vec![track(TrackKind::Video, vec![source_clip(), target])]);
        let copied = CopiedAttributes::of(&p.tracks[0].clips[0]);

        let pasted = paste_attributes(&p, &copied, &[key(0, 1)], AttrGroups::of([AttrGroup::Effects])).unwrap();
        let got = &pasted.project.tracks[0].clips[1];
        let names: Vec<&str> = got.effects.iter().map(|e| e.package.as_str()).collect();
        assert_eq!(names, ["exposure", "io.github.tqk2811.gaussian-blur"], "the colour effect of the target stays, the others are replaced");
        assert_eq!(got.motion.rotation, 90.0, "transform not chosen");
        assert!(got.animation.is_empty(), "animation not chosen");
        assert_eq!(pasted.changed, 1);

        let pasted = paste_attributes(&p, &copied, &[key(0, 1)], AttrGroups::of([AttrGroup::Color, AttrGroup::Transform])).unwrap();
        let got = &pasted.project.tracks[0].clips[1];
        let names: Vec<&str> = got.effects.iter().map(|e| e.package.as_str()).collect();
        assert_eq!(names, ["vignette", "io.github.tqk2811.color-adjust"]);
        assert_eq!(got.placement, copied.placement);
        assert_eq!((got.motion.opacity, got.motion.rotation), (0.5, 30.0));
        assert!(got.motion.keyframes.is_empty(), "keyframes belong to the animation group");

        let pasted = paste_attributes(&p, &copied, &[key(0, 1)], AttrGroups::of([AttrGroup::Animation])).unwrap();
        let got = &pasted.project.tracks[0].clips[1];
        assert_eq!(got.animation, copied.animation);
        assert_eq!(got.motion.keyframes, copied.keyframes);
        assert_eq!(got.motion.rotation, 90.0);
    }

    #[test]
    fn paste_reaches_every_target_and_skips_what_does_not_apply() {
        let p = project(vec![
            track(TrackKind::Video, vec![source_clip(), clip("b.mp4", 2_000_000)]),
            track(TrackKind::Audio, vec![clip("c.mp3", 0)]),
            track(TrackKind::Sticker, vec![engine::censor_clip(Time::ZERO, Time::from_ticks(1_000_000), Default::default(), None)]),
            track(TrackKind::Video, vec![clip("d.mp4", 0)]),
        ]);
        let mut p = p;
        p.tracks[3].locked = true;
        let copied = CopiedAttributes::of(&p.tracks[0].clips[0]);
        let targets = [key(0, 1), key(1, 0), key(2, 0), key(3, 0), key(9, 9), key(0, 1)];
        let pasted = paste_attributes(&p, &copied, &targets, AttrGroups::all()).unwrap();
        assert_eq!(pasted.changed, 2, "the video clip and the censor region");
        assert_eq!(pasted.project.tracks[0].clips[1].effects.len(), 2);
        assert_eq!(pasted.project.tracks[1], p.tracks[1], "audio takes no picture groups");
        let censor = &pasted.project.tracks[2].clips[0];
        assert!(censor.effects.is_empty(), "a censor region takes no effects");
        assert_eq!(censor.motion.rotation, 30.0, "but takes the transform");
        assert_eq!(pasted.project.tracks[3], p.tracks[3], "a locked track is left alone");
    }

    #[test]
    fn a_paste_is_one_undo_step() {
        let p = project(vec![track(TrackKind::Video, vec![source_clip(), clip("b.mp4", 2_000_000), clip("c.mp4", 4_000_000)])]);
        let copied = CopiedAttributes::of(&p.tracks[0].clips[0]);
        let mut history = EditHistory::new(p.clone(), 10);
        history.apply(|project| paste_attributes(project, &copied, &[key(0, 1), key(0, 2)], AttrGroups::all()).map(|pasted| pasted.project)).unwrap();
        assert_eq!(history.current().tracks[0].clips[2].effects.len(), 2);
        assert!(history.undo());
        assert_eq!(history.current(), &p, "one undo takes back every target");
        assert!(!history.can_undo());
    }

    #[test]
    fn a_hold_ripples_the_clips_after() {
        let mut source = source_clip();
        source.animation.enter = Some(AnimationRef { preset: "fade".to_owned(), duration: Time::from_ticks(-100_000) });
        source.motion.keyframes.clear();
        let copied = CopiedAttributes::of(&source);
        let p = project(vec![track(TrackKind::Video, vec![clip("b.mp4", 0), clip("c.mp4", 1_000_000)])]);
        let pasted = paste_attributes(&p, &copied, &[key(0, 0)], AttrGroups::of([AttrGroup::Animation])).unwrap();
        let clips = &pasted.project.tracks[0].clips;
        assert_eq!(clips[0].duration, Time::from_ticks(1_100_000));
        assert_eq!(clips[1].start, Time::from_ticks(1_100_000));
    }
}
