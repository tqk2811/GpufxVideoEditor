//! The preview: a worker thread composites the frame the UI wants most recently, and the UI shows
//! the latest finished one. `slot`, `plan` and `worker` are pure and tested without a GPU.

pub mod backend;
pub mod plan;
pub mod slot;
pub mod worker;

/// The before/after comparison of the preview. Only the preview: the export never sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareMode {
    #[default]
    Off,
    /// The picture without the effects of the clips.
    Bypass,
    /// The picture without the effects left of a divider, with them right of it.
    Split,
}

impl CompareMode {
    /// The mode after this one, for the button that steps through them.
    pub fn next(self) -> Self {
        match self {
            CompareMode::Off => CompareMode::Bypass,
            CompareMode::Bypass => CompareMode::Split,
            CompareMode::Split => CompareMode::Off,
        }
    }

    /// A number told apart from every other mode, to keep frames of one mode from being taken
    /// for those of another.
    pub fn tag(self) -> u64 {
        match self {
            CompareMode::Off => 0,
            CompareMode::Bypass => 1,
            CompareMode::Split => 2,
        }
    }
}

/// `project` with the effects of every clip left out, the "before" of [`CompareMode`]. The
/// animations, transitions, text styles and the rest stay: they are not effects the user added.
/// The effects of layers and groups stay too (an open question, see `docs/Backlog-vi.md`).
/// Changed on the layer project behind `project`; a project the layers cannot be had from is the
/// error, for the caller to show.
pub fn without_clip_effects(project: &engine::Project) -> Result<engine::Project, engine::EditError> {
    project.with_layers_changed(|layers| {
        layers.for_each_clip_mut(|clip| clip.effects.clear());
        Ok(())
    })
}

/// The revision a preview request of `mode` goes out with: distinct for each mode of one project
/// state, so a frame of one mode is stale for another.
pub fn compare_revision(revision: u64, mode: CompareMode) -> u64 {
    revision.wrapping_mul(3).wrapping_add(mode.tag())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bare_project_keeps_everything_but_the_effects() {
        let mut clip = crate::editor::new_clip("a.mp4", engine::Time::ZERO, engine::Time::from_ticks(1000));
        clip.effects.push(engine::Effect { package: "blur".to_owned(), params: Default::default(), keyframes: Default::default(), region: None });
        clip.motion.rotation = 10.0;
        let mut project = crate::editor::default_project();
        project.tracks.push(engine::Track { origin: Default::default(), kind: engine::TrackKind::Video, clips: vec![clip], transitions: Vec::new(), locked: false, hidden: false, subtitle: None });
        let project = project.layered();
        let bare = without_clip_effects(&project).unwrap();
        assert!(bare.tracks[0].clips[0].effects.is_empty());
        assert_eq!(bare.tracks[0].clips[0].motion.rotation, 10.0);
        assert_eq!(project.tracks[0].clips[0].effects.len(), 1, "the project itself is untouched");
        // A view edited by hand has no layers to strip: the error is told, not hidden.
        let mut edited = project.clone();
        edited.tracks[0].clips[0].gain_db = -3.0;
        assert!(without_clip_effects(&edited).is_err());
    }

    #[test]
    fn each_mode_has_its_own_revision() {
        let all = [CompareMode::Off, CompareMode::Bypass, CompareMode::Split];
        for revision in [0, 1, 7] {
            for a in all {
                for b in all {
                    assert_eq!(compare_revision(revision, a) == compare_revision(revision, b), a == b);
                }
            }
            assert_ne!(compare_revision(revision, CompareMode::Split), compare_revision(revision + 1, CompareMode::Off));
        }
        assert_eq!(CompareMode::Off.next().next().next(), CompareMode::Off);
    }
}
