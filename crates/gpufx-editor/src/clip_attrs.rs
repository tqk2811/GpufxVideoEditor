//! Copying the attributes of one clip and pasting them onto others.
//!
//! The attributes come in five groups, see [`AttrGroup`]. A paste replaces the chosen groups of
//! every target, as one edit. A group that does not apply to a target (a picture group on an audio
//! track, effects on a censor region) and a target on a locked track are left out and reported
//! ([`Pasted::skipped`]), never silently (user decision 22 of 2026-12-13).

use engine::layer::LayerProject;
use engine::layer_edit::EditError as LayerError;
use engine::{edit::EditError, Clip, ClipAnimation, ClipKey, ClipPlacement, ClipProperty, Effect, Keyframe, MotionPath, Project, TrackKind};
use std::collections::BTreeMap;

/// One group of attributes copied and pasted together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttrGroup {
    /// The effects that are not colour adjustments, with their parameters, keyframes and regions.
    Effects,
    /// The colour adjustment effects (see [`is_color_effect`]), with their parameters and keyframes.
    Color,
    /// The static place, opacity and rotation; on layers, the content of the clip (fit, pan, zoom,
    /// turn, crop, opacity and their keyframes, user decision 22 of 2026-12-13).
    Transform,
    /// The in, out and loop animations, the keyframes of the place, opacity and rotation, and the
    /// motion path (on layers only the animations: the rest is the layer's motion).
    Animation,
    /// "Layer motion": the frame, motion and effects of the layer holding the clip, pasted onto
    /// the layers of the targets (user decision 22 of 2026-12-13).
    LayerMotion,
}

impl AttrGroup {
    pub const ALL: [AttrGroup; 5] = [AttrGroup::Effects, AttrGroup::Color, AttrGroup::Transform, AttrGroup::Animation, AttrGroup::LayerMotion];

    /// The name an agent gives.
    pub fn name(self) -> &'static str {
        match self {
            AttrGroup::Effects => "effects",
            AttrGroup::Color => "color",
            AttrGroup::Transform => "transform",
            AttrGroup::Animation => "animation",
            AttrGroup::LayerMotion => "layer_motion",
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
    pub layer_motion: bool,
}

impl Default for AttrGroups {
    fn default() -> Self {
        Self::all()
    }
}

impl AttrGroups {
    pub const fn all() -> Self {
        Self { effects: true, color: true, transform: true, animation: true, layer_motion: true }
    }

    pub const fn none() -> Self {
        Self { effects: false, color: false, transform: false, animation: false, layer_motion: false }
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
            AttrGroup::LayerMotion => self.layer_motion,
        }
    }

    pub fn flag_mut(&mut self, group: AttrGroup) -> &mut bool {
        match group {
            AttrGroup::Effects => &mut self.effects,
            AttrGroup::Color => &mut self.color,
            AttrGroup::Transform => &mut self.transform,
            AttrGroup::Animation => &mut self.animation,
            AttrGroup::LayerMotion => &mut self.layer_motion,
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
    /// The layer holding the clip and the content of the clip in it, when it was copied from a
    /// layer project: what the Transform and Layer motion groups paste there.
    pub layer: Option<(engine::layer::Layer, engine::layer::ClipContent)>,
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
            layer: None,
        }
    }

    /// The attributes of `clip` of the view, with its layer and content in `layers`.
    pub fn of_layered(clip: &Clip, layers: &LayerProject) -> Self {
        let layer = clip.origin.0.and_then(|(id, index)| {
            let layer = engine::layer_edit::find_layer(layers, id)?;
            Some((layer.clone(), layer.clips.get(index)?.content.clone()))
        });
        Self { layer, ..Self::of(clip) }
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
        // Pasted by [`paste_onto_layers`].
        AttrGroup::LayerMotion => false,
    }
}

/// The outcome of a paste: the new project, how many targets took at least one group, and what
/// was left out and why.
#[derive(Debug, Clone)]
pub struct Pasted {
    pub project: Project,
    pub changed: usize,
    pub skipped: Vec<String>,
}

/// How a target of the view is named in a skip report.
fn target_name(key: ClipKey) -> String {
    format!("track {} clip {}", key.track + 1, key.clip + 1)
}

/// Pastes the `groups` of `copied` onto every clip of `targets`, replacing what they had in those
/// groups. Targets that are missing, on a locked track, or take none of the groups are skipped.
/// The whole paste is checked as one project, so it is all or nothing.
pub fn paste_attributes(project: &Project, copied: &CopiedAttributes, targets: &[ClipKey], groups: AttrGroups) -> Result<Pasted, EditError> {
    let mut next = project.clone();
    let mut changed = 0;
    let mut skipped = Vec::new();
    let mut seen = Vec::new();
    for &key in targets {
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let Some(track) = next.tracks.get(key.track) else {
            skipped.push(format!("{}: not found", target_name(key)));
            continue;
        };
        if track.locked {
            skipped.push(format!("{}: its track is locked", target_name(key)));
            continue;
        }
        let kind = track.kind;
        let Some(clip) = track.clips.get(key.clip) else {
            skipped.push(format!("{}: not found", target_name(key)));
            continue;
        };
        for group in AttrGroup::ALL.into_iter().filter(|&group| group != AttrGroup::LayerMotion && groups.has(group) && !group_applies(group, kind, clip)) {
            let why = if kind == TrackKind::Audio { "a sound clip has no picture" } else { "a censor region takes no effects" };
            skipped.push(format!("{}: {} ({why})", target_name(key), group.name()));
        }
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
        // On layers the keyframes and the path are the layer's motion (the Layer motion group).
        if chosen.animation && copied.layer.is_none() {
            clip.motion.keyframes = copied.keyframes.clone();
            clip.motion.path = copied.path.as_ref().map(|path| path.clone().fresh());
        }
        changed += 1;
    }
    let errors = engine::validate::validate(&next, &engine::validate::AcceptAll);
    if !errors.is_empty() {
        return Err(EditError::Invalid(errors));
    }
    Ok(Pasted { project: next, changed, skipped })
}

/// Pastes `copied` onto the clips `targets` of `view` (the flat view of `layers`), in one step on
/// the layer project (user decision 22 of 2026-12-13): effects, colour and animations through the
/// view; Transform as the content of each target clip; Layer motion as the frame, motion and
/// effects of each target's layer ([`engine::layer_edit::paste_layer_attributes`] rules: no
/// `auto_size` on a layer that is no text layer, no follow of the layer itself). Everything left
/// out is reported.
pub fn paste_onto_layers(layers: &LayerProject, view: &Project, copied: &CopiedAttributes, targets: &[ClipKey], groups: AttrGroups) -> Result<(LayerProject, Pasted), LayerError> {
    use engine::layer_edit as edit;
    let flat_groups = AttrGroups { transform: groups.transform && copied.layer.is_none(), layer_motion: false, ..groups };
    let mut pasted = if flat_groups.is_empty() { Pasted { project: view.clone(), changed: 0, skipped: Vec::new() } } else { paste_attributes(view, copied, targets, flat_groups).map_err(layer_error)? };
    // The flat groups go clip by clip onto the clips of each target's layer or sound track, as the
    // flat paste on the view (which gave the counts and the refusals) did them.
    let mut next = layers.clone();
    if !flat_groups.is_empty() {
        let mut seen = Vec::new();
        for &key in targets {
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let Some(track) = view.tracks.get(key.track).filter(|track| !track.locked) else { continue };
            let Some(clip) = track.clips.get(key.clip) else { continue };
            let change = |project: &Project, key: ClipKey| paste_attributes(project, copied, &[key], flat_groups).map(|pasted| pasted.project);
            next = match (track.origin.0, clip.origin.0) {
                (_, Some((layer, clip))) => edit::change_clip_flat(&next, edit::ClipKey { layer, clip }, change)?,
                (Some(engine::TrackRef::Audio(audio)), None) => edit::change_audio_clip_flat(&next, edit::AudioClipKey { track: audio, clip: key.clip }, change)?,
                _ => return Err(LayerError::ViewEdit { problem: format!("{}: the clip shows no layer or sound track", target_name(key)) }),
            };
        }
    }
    let Some((source, content)) = &copied.layer else {
        if groups.layer_motion {
            pasted.skipped.push("layer_motion: the clip copied is in no layer".to_owned());
        }
        return Ok((next, pasted));
    };
    let mut touched: Vec<ClipKey> = Vec::new();
    let mut done_layers = Vec::new();
    for &key in targets {
        let Some((id, index)) = view.tracks.get(key.track).and_then(|track| track.clips.get(key.clip)).and_then(|clip| clip.origin.0) else { continue };
        if view.tracks[key.track].locked {
            continue;
        }
        if groups.transform {
            next = edit::set_clip_content(&next, edit::ClipKey { layer: id, clip: index }, content.clone())?;
            touched.push(key);
        }
        if groups.layer_motion && !done_layers.contains(&id) {
            done_layers.push(id);
            if id == source.id {
                pasted.skipped.push(format!("{}: layer_motion (its layer is the one copied from)", target_name(key)));
                continue;
            }
            let takes = engine::layer_render::takes_auto_size(edit::find_layer(&next, id).ok_or(LayerError::LayerNotFound { id })?);
            let mut frame = source.frame.clone();
            if frame.auto_size && !takes {
                frame.auto_size = false;
                pasted.skipped.push(format!("{}: frame.auto_size (only a text, subtitle, video or sticker layer has its frame pushed out by its content)", target_name(key)));
            }
            let mut motion = source.motion.clone();
            if motion.follow.is_some_and(|follow| follow.ref_layer == id) {
                motion.follow = None;
                pasted.skipped.push(format!("{}: motion.follow (a layer cannot follow an object of its own clip)", target_name(key)));
            }
            next = edit::set_layer_frame(&next, id, frame)?;
            next = edit::set_layer_motion(&next, id, motion)?;
            next = edit::set_layer_effects(&next, id, source.effects.clone())?;
            touched.push(key);
        }
    }
    touched.dedup();
    if pasted.changed == 0 {
        pasted.changed = touched.len();
    } else {
        pasted.changed = pasted.changed.max(touched.len());
    }
    Ok((next, pasted))
}

fn layer_error(error: EditError) -> LayerError {
    match error {
        EditError::Layer(error) => *error,
        other => LayerError::ViewEdit { problem: other.to_string() },
    }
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
        let skipped = pasted.skipped.join("\n");
        assert!(skipped.contains("track 2 clip 1: effects (a sound clip has no picture)"), "{skipped}");
        assert!(skipped.contains("track 3 clip 1: effects (a censor region takes no effects)"), "{skipped}");
        assert!(skipped.contains("track 4 clip 1: its track is locked"), "{skipped}");
        assert!(skipped.contains("track 10 clip 10: not found"), "{skipped}");
        assert_eq!(pasted.skipped.iter().filter(|line| line.starts_with("track 1 ")).count(), 0, "the video clip takes everything; its repeat is no skip");
    }

    /// A layer project of a text layer (the source, its frame fitted to its text, turned) and a
    /// video layer, with the view of it and the keys of the two clips in the view.
    fn layered() -> (LayerProject, Project, ClipKey, ClipKey) {
        use engine::layer::{LayerKind, Track as LayerTrack};
        use engine::layer_edit as edit;
        let empty = LayerProject { version: engine::SUPPORTED_VERSION, output: engine::Output { width: 1920, height: 1080, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![LayerTrack::default(), LayerTrack::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() };
        let mut text = clip(engine::TEXT_SOURCE, 0);
        text.text = Some(crate::text_clip::default_text("Hi"));
        let (p, a) = edit::add_clip_layer(&empty, LayerKind::Text, None, 1, text, None).unwrap();
        let (p, b) = edit::add_clip_layer(&p, LayerKind::Video, None, 0, clip("b.mp4", 0), None).unwrap();
        let layer = edit::find_layer(&p, a).unwrap();
        let p = edit::set_layer_frame(&p, a, engine::layer::LayerFrame { auto_size: true, padding: 0.02, ..layer.frame.clone() }).unwrap();
        let mut motion = edit::find_layer(&p, a).unwrap().motion.clone();
        motion.rotation = 15.0;
        motion.skew_x = 5.0;
        let p = edit::set_layer_motion(&p, a, motion).unwrap();
        let content = engine::layer::ClipContent { zoom: 1.5, pan: [0.4, 0.5], ..Default::default() };
        let p = edit::set_clip_content(&p, edit::ClipKey { layer: a, clip: 0 }, content).unwrap();
        let view = p.view();
        let find = |id| view.tracks.iter().enumerate().find_map(|(track, t)| t.clips.iter().position(|c| c.origin.0.is_some_and(|(l, _)| l == id)).map(|clip| ClipKey { track, clip })).unwrap();
        let (ka, kb) = (find(a), find(b));
        (p, view, ka, kb)
    }

    #[test]
    fn a_layered_paste_copies_the_content_and_the_layer_motion_and_reports_what_it_left_out() {
        use engine::layer_edit as edit;
        let (layers, view, source, target) = layered();
        let copied = CopiedAttributes::of_layered(&view.tracks[source.track].clips[source.clip], &layers);
        let (next, pasted) = paste_onto_layers(&layers, &view, &copied, &[target, source], AttrGroups::of([AttrGroup::Transform, AttrGroup::LayerMotion])).unwrap();
        let b = view.tracks[target.track].clips[target.clip].origin.0.unwrap().0;
        let layer = edit::find_layer(&next, b).unwrap();
        assert_eq!((layer.clips[0].content.zoom, layer.clips[0].content.pan), (1.5, [0.4, 0.5]), "Transform is the content");
        assert_eq!((layer.motion.rotation, layer.motion.skew_x), (15.0, 5.0), "the layer motion with its skew");
        assert!(layer.frame.auto_size && layer.frame.padding == 0.02, "a video layer takes a frame pushed out by its content (user chốt 2026-12-19)");
        let skipped = pasted.skipped.join("\n");
        assert!(!skipped.contains("frame.auto_size"), "{skipped}");
        assert!(skipped.contains("layer_motion (its layer is the one copied from)"), "{skipped}");
        assert_eq!(pasted.changed, 2);
        assert_eq!(crate::editor::paste_report(pasted.changed, &pasted.skipped), crate::i18n::Message::AttributesPastedSkipped { changed: 2, skipped: pasted.skipped.join("; ") });
    }

    #[test]
    fn a_paste_with_nothing_left_out_says_only_how_many() {
        assert_eq!(crate::editor::paste_report(3, &[]), crate::i18n::Message::AttributesPasted(3));
        let many: Vec<String> = (0..6).map(|i| format!("s{i}")).collect();
        assert_eq!(crate::editor::paste_report(1, &many), crate::i18n::Message::AttributesPastedSkipped { changed: 1, skipped: "s0; s1; s2; s3; +2".to_owned() });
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
