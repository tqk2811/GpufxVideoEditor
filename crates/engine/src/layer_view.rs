//! The flat view of a [`LayerProject`] (layer model phase 6).
//!
//! The editor holds the layer project ([`LayerProject`]) as its state, saves it, renders it and
//! keeps it in its undo history. Most of its screens still read the flat view
//! ([`LayerProject::view`]: tracks of clips, see [`LayerProject::flat_view`]). Each clip and track
//! of the view remembers which layer clip and layer track it shows ([`ClipOrigin`],
//! [`crate::project::TrackOrigin`]), so the commands of [`crate::layer_edit`] find what to change.
//! A view edited by hand is refused ([`crate::layer_edit::EditError::ViewEdit`], see
//! [`Project::layer_project`]), never written back.
//!
//! This is the one boundary between the two models (see `docs/designs/LayerRules-vi.md`, section
//! "Khung nhìn phẳng của editor").

use crate::keyframe::{ClipProperty, Keyframe};
use crate::layer::{ContentCrop, ContentProperty, Layer, LayerId, LayerProject, LayerProperty};
use crate::project::{Clip, LayerOrigin, Project};

impl LayerProject {
    /// The flat view of the project for the editor: [`LayerProject::to_flat`] whose clips and
    /// tracks name what they show, and which keeps this project as its origin, so
    /// [`Project::layer_project`] gives this project back (whole) while the view is unchanged.
    pub fn view(&self) -> Project {
        let mut view = self.to_flat();
        view.layer_origin = LayerOrigin::new(&view, self.clone());
        view
    }
}

/// Writes the change of the place of a clip in the view (`before` to `after`) onto its layer and
/// content: only what changed, so what the view leaves out (skew, anchor, the frame equations of
/// a path, frame aspect...) stays. The inverse of how [`LayerProject::flat_view`] shows them.
pub(crate) fn write_place(layer: &mut Layer, content: &mut crate::layer::ClipContent, before: &Clip, after: &Clip, follows: &mut Vec<(LayerId, Option<crate::tracking::Follow>)>) {
    let motion = &mut layer.motion;
    let frame_width = layer.frame.width.max(f64::MIN_POSITIVE);
    let width = after.placement.map_or(frame_width * motion.scale, |placement| placement.width);
    // x, y are where the anchor is (user chốt 2026-12-19), the placement the top left corner.
    let [ax, ay] = motion.anchor;
    if before.placement != after.placement {
        match after.placement {
            Some(placement) => {
                motion.x = placement.x + placement.width * ax;
                motion.y = placement.y + placement.width * ay;
                motion.scale = placement.width / frame_width;
            }
            None => {
                (motion.x, motion.y) = (ax, ay);
                motion.scale = 1.0 / frame_width;
            }
        }
    }
    if before.motion.rotation != after.motion.rotation {
        motion.rotation = after.motion.rotation;
    }
    let shifted = |keys: &[Keyframe], offset: f64, factor: f64| keys.iter().map(|key| Keyframe { value: key.value * factor + offset, ..key.clone() }).collect::<Vec<_>>();
    for (flat, property) in [(ClipProperty::X, LayerProperty::X), (ClipProperty::Y, LayerProperty::Y), (ClipProperty::Width, LayerProperty::Scale), (ClipProperty::Rotation, LayerProperty::Rotation)] {
        let (old, new) = (before.motion.keyframes.get(&flat), after.motion.keyframes.get(&flat));
        if old == new {
            continue;
        }
        match new {
            None => {
                motion.keyframes.remove(&property);
            }
            Some(keys) => {
                let keys = match flat {
                    ClipProperty::X => shifted(keys, width * ax, 1.0),
                    ClipProperty::Y => shifted(keys, width * ay, 1.0),
                    ClipProperty::Width => shifted(keys, 0.0, 1.0 / frame_width),
                    _ => keys.clone(),
                };
                motion.keyframes.insert(property, keys);
            }
        }
    }
    if before.motion.path != after.motion.path {
        motion.path = after.motion.path.as_ref().map(|path| {
            let mut path = path.clone();
            if let Some(old) = &motion.path {
                (path.anchor_x, path.anchor_y, path.scale_x, path.scale_y, path.skew_x, path.skew_y) = (old.anchor_x.clone(), old.anchor_y.clone(), old.scale_x.clone(), old.scale_y.clone(), old.skew_x.clone(), old.skew_y.clone());
            }
            path
        });
    }
    if before.lock != after.lock {
        motion.lock = after.lock;
        if after.lock.is_some() {
            motion.follow = None;
        }
    }
    if before.follow != after.follow {
        follows.push((layer.id, after.follow));
    }
    if before.motion.opacity != after.motion.opacity {
        content.opacity = after.motion.opacity;
    }
    let (old, new) = (before.motion.keyframes.get(&ClipProperty::Opacity), after.motion.keyframes.get(&ClipProperty::Opacity));
    if old != new {
        match new {
            None => {
                content.keyframes.remove(&ContentProperty::Opacity);
            }
            Some(keys) => {
                content.keyframes.insert(ContentProperty::Opacity, keys.clone());
            }
        }
    }
    if before.crop != after.crop {
        content.crop = after.crop.map_or(ContentCrop::default(), |crop| ContentCrop { left: crop.x, top: crop.y, right: crop.x + crop.width, bottom: crop.y + crop.height });
    }
}
