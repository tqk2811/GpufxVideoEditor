//! The layer side of the editor state: the selected layer, edits of a layer or of the content of a
//! clip (each one undo step, or a live preview while a control or a handle of the player is held),
//! the values the inspector and the player overlay read, grouping, and the math of the overlay
//! drags. See `docs/designs/LayerRules-vi.md`, sections "Inspector" and "Overlay player".

use super::{EditorState, LiveEdit, Status};
use engine::layer::{ClipContent, ContentProperty, Layer, LayerFrame, LayerId, LayerProject, LayerProperty};
use engine::layer_edit::{self as edit, EditError as LayerError};
use engine::layer_render::SourceAspects;
use engine::{ClipKey, Time};
use std::borrow::Cow;

impl EditorState {
    /// The picture sources of `layers` measured with the paths of the project, as the renderer
    /// measures them with its own, so the overlay, the inspector and the MCP tools get the frame
    /// the render draws (a frame pushed out by its picture). A source that cannot be measured keeps
    /// why ([`engine::layer_render::frame_problem`]).
    pub fn source_aspects(&self, layers: &LayerProject) -> SourceAspects {
        let visuals = self.visuals.borrow();
        SourceAspects::gather(layers, |source| match visuals.paths() {
            Some(paths) => d3d12_backend::measure_source_aspect(paths, source),
            None => d3d12_backend::measure_picture_aspect(std::path::Path::new(source), engine::is_image_source(source)),
        })
    }

    /// The layer project as shown: during a live edit, its preview.
    pub fn layers_shown(&self) -> Cow<'_, LayerProject> {
        Cow::Borrowed(self.live.as_ref().map_or_else(|| self.history.layers(), |live| &live.layers))
    }

    /// The selected layer when exactly one layer is selected and it is still in the project: the
    /// inspector shows its Layer tab and the player its frame. Selecting a layer drops the clip
    /// selection and the other way round. Ctrl + click on timeline blocks selects several
    /// ([`Self::toggle_layer_in_selection`]); then no single layer is shown.
    pub fn selected_layer(&self) -> Option<LayerId> {
        match self.layer_selection[..] {
            [id] => Some(id).filter(|id| edit::find_layer(self.history.layers(), *id).is_some()),
            _ => None,
        }
    }

    /// Selects layer `id` alone, or no layer. A layer selection drops the clip selection.
    pub fn select_layer(&mut self, id: Option<LayerId>) {
        self.select(None);
        self.layer_selection = id.into_iter().collect();
    }

    /// Whether layer `id` sits on a locked track (its own or one of a group above it).
    pub fn is_layer_locked(&self, id: LayerId) -> bool {
        edit::layer_place(self.history.layers(), id).is_some_and(|place| place.is_locked())
    }

    /// The layer clip `key` of the view shows, and its index in the layer.
    pub fn layer_of(&self, key: ClipKey) -> Option<(LayerId, usize)> {
        self.project().tracks.get(key.track)?.clips.get(key.clip)?.origin.0
    }

    /// The clip of the layer project clip `key` of the view shows.
    pub fn layer_clip_key(&self, key: ClipKey) -> Option<edit::ClipKey> {
        self.layer_of(key).map(|(layer, clip)| edit::ClipKey { layer, clip })
    }

    /// A refusal of an edit of clip `key` of the view on a locked row, named by that row as the
    /// flat timeline named it (a layer edit names the track of the layer).
    pub(crate) fn locked_row(&self, key: ClipKey) -> Option<engine::EditError> {
        self.is_track_locked(key.track).then_some(engine::EditError::TrackLocked { track: key.track })
    }

    /// How many clips layer `id` holds, `None` when there is no such layer.
    pub(crate) fn layer_clip_count(&self, id: engine::layer::LayerId) -> Option<usize> {
        edit::find_layer(self.history.layers(), id).map(|layer| layer.clips.len())
    }

    /// The command that runs `change`, a flat edit of one clip, straight on the layer project for
    /// clip `key` of the view: on the clips of its layer ([`edit::change_clip_flat`]), or on its
    /// sound track ([`edit::change_audio_clip_flat`]). `None` when the view has no such clip.
    pub(crate) fn clip_command<F>(&self, key: ClipKey, change: F) -> Option<impl FnOnce(&LayerProject) -> Result<LayerProject, LayerError>>
    where
        F: FnOnce(&engine::Project, ClipKey) -> Result<engine::Project, engine::EditError>,
    {
        let track = self.project().tracks.get(key.track)?;
        track.clips.get(key.clip)?;
        let target = match (track.origin.0, track.clips[key.clip].origin.0) {
            (_, Some((layer, clip))) => Ok(edit::ClipKey { layer, clip }),
            (Some(engine::TrackRef::Audio(a)), None) => Err(edit::AudioClipKey { track: a, clip: key.clip }),
            _ => return None,
        };
        Some(move |layers: &LayerProject| match target {
            Ok(clip) => edit::change_clip_flat(layers, clip, change),
            Err(audio) => edit::change_audio_clip_flat(layers, audio, change),
        }
        .map_err(|error| on_view_row(error, key)))
    }

    /// Runs `change`, a flat edit of clip `key` of the view, on the layer project as one undo step
    /// (see [`Self::clip_command`]). A refusal goes to the status line and the result is false.
    pub(crate) fn run_clip<F>(&mut self, key: ClipKey, change: F) -> bool
    where
        F: FnOnce(&engine::Project, ClipKey) -> Result<engine::Project, engine::EditError>,
    {
        if let Some(error) = self.locked_row(key) {
            self.refuse(&error);
            return false;
        }
        match self.clip_command(key, change) {
            Some(command) => self.run_layers(command),
            None => {
                self.refuse(&engine::EditError::ClipNotFound { key });
                false
            }
        }
    }

    /// The command that runs `change`, a flat edit of the transition after clip `after_clip` of row
    /// `track` of the view (given the project, the track and the clip before the transition),
    /// straight on the layer project: on the clips of the layer of that clip, with the transitions
    /// of its row ([`Self::clip_command`]). The flat edit runs on the view first, so the refusals
    /// stay those of the flat timeline.
    pub(crate) fn transition_command<F>(&self, track: usize, after_clip: usize, change: F) -> Result<LayerCommand, engine::EditError>
    where
        F: Fn(&engine::Project, usize, usize) -> Result<engine::Project, engine::EditError> + 'static,
    {
        let key = ClipKey { track, clip: after_clip };
        if let Some(error) = self.locked_row(key) {
            return Err(error);
        }
        let after = change(self.project(), track, after_clip)?;
        // The flat edit may release a hold of the clip after the transition (a transition takes
        // the place of a hold on the cut); in another layer it is not among the clips the edit runs
        // on, so its new animation goes onto it first.
        let right = ClipKey { track, clip: after_clip + 1 };
        let shown = |project: &engine::Project| project.tracks.get(track).and_then(|row| row.clips.get(right.clip)).map(|clip| clip.animation.clone());
        let other_layer = matches!((self.layer_of(key), self.layer_of(right)), (Some((a, _)), Some((b, _))) if a != b);
        let release = match (shown(self.project()), shown(&after)) {
            (Some(old), Some(new)) if other_layer && old != new => Some(self.clip_command(right, move |project, key| engine::set_animation(project, key, new)).ok_or(engine::EditError::ClipNotFound { key: right })?),
            _ => None,
        };
        let command = self.clip_command(key, move |project, key| change(project, key.track, key.clip)).ok_or(engine::EditError::ClipNotFound { key })?;
        Ok(Box::new(move |layers: &LayerProject| match release {
            Some(release) => command(&release(layers)?),
            None => command(layers),
        }))
    }

    /// [`Self::run_clip`] shown live while a control is dragged; the release makes it one step.
    pub(crate) fn live_clip<F>(&mut self, key: ClipKey, change: F)
    where
        F: FnOnce(&engine::Project, ClipKey) -> Result<engine::Project, engine::EditError>,
    {
        if let Some(error) = self.locked_row(key) {
            self.refuse(&error);
            return;
        }
        match self.clip_command(key, change) {
            Some(command) => self.live_layers(command),
            None => self.refuse(&engine::EditError::ClipNotFound { key }),
        }
    }

    /// [`Self::run_clip`] for an agent, like [`EditorState::apply_agent_layers`].
    pub fn apply_agent_clip<F>(&mut self, key: ClipKey, change: F) -> Result<(), engine::EditError>
    where
        F: FnOnce(&engine::Project, ClipKey) -> Result<engine::Project, engine::EditError>,
    {
        if let Some(error) = self.locked_row(key) {
            return Err(error);
        }
        let command = self.clip_command(key, change).ok_or(engine::EditError::ClipNotFound { key })?;
        self.apply_agent_layers(command)
    }

    /// The command that runs a timeline command of clip `key` of the view on the layer project. On
    /// its own row it runs on the clips of its layer or sound track ([`Self::clip_command`]): a
    /// layer of one clip that fills it follows its clip. A move to another row lands at `landing`,
    /// where the flat timeline puts it: a layer of one clip moves there whole
    /// ([`edit::move_layer_to`]), a clip of a layer of several clips leaves it for a layer of its
    /// own there ([`crate::editor::timeline_layers::clip_to_own_layer`]), a sound clip goes to that sound
    /// track.
    pub(crate) fn timeline_command(&self, command: crate::timeline::drag::EditCommand, landing: Option<crate::timeline::drag::ClipSpan>) -> Result<LayerCommand, engine::EditError> {
        let key = command.key();
        let view = self.project();
        if let Some(error) = self.locked_row(key) {
            return Err(error);
        }
        // On its own row (every command but a move to another row) it runs on the clips of its layer.
        if !matches!(command, crate::timeline::drag::EditCommand::Move { track, .. } if track != key.track) {
            return self.clip_command(key, move |project, key| command.for_clip(key).apply(project)).map(|command| Box::new(command) as LayerCommand).ok_or(engine::EditError::ClipNotFound { key });
        }
        let crate::timeline::drag::EditCommand::Move { track, .. } = command else { unreachable!("a move to another row") };
        // The flat command says why a move cannot land.
        let Some(span) = landing else {
            return Err(command.apply(view).err().unwrap_or(engine::EditError::ClipNotFound { key }));
        };
        let row = view.tracks.get(key.track).ok_or(engine::EditError::TrackNotFound { track: key.track })?;
        let clip = row.clips.get(key.clip).ok_or(engine::EditError::ClipNotFound { key })?;
        let target = view.tracks.get(track).ok_or(engine::EditError::TrackNotFound { track })?.origin.0;
        match (row.origin.0, clip.origin.0, target) {
            (Some(engine::TrackRef::Audio(from)), None, Some(engine::TrackRef::Audio(to))) => {
                let moved = engine::Clip { start: span.start, origin: Default::default(), ..clip.clone() };
                Ok(Box::new(move |layers: &LayerProject| {
                    let next = edit::remove_audio_clip(layers, edit::AudioClipKey { track: from, clip: key.clip })?;
                    edit::add_audio_clip(&next, to, moved)
                }))
            }
            (_, Some((id, index)), Some(engine::TrackRef::Picture { parent, index: to })) => {
                let layers = self.history.layers();
                let layer = edit::find_layer(layers, id).ok_or(engine::EditError::ClipNotFound { key })?;
                let start = span.start.saturating_sub(crate::timeline::layers::parent_start(layers, parent));
                if layer.clips.len() != 1 {
                    return Ok(Box::new(move |layers: &LayerProject| crate::editor::timeline_layers::clip_to_own_layer(layers, id, index, parent, to, start).map(|(next, _)| next)));
                }
                // The layer keeps where its clip sits in it.
                let start = start.saturating_sub(layer.clips[0].clip.start);
                Ok(Box::new(move |layers: &LayerProject| edit::move_layer_to(layers, id, parent, to, start)))
            }
            _ => Err(engine::EditError::TrackKindMismatch { from: row.kind, to: view.tracks[track].kind }),
        }
    }

    /// The command that adds `clip` (times of the project) to row `track` of the view, or with
    /// `new_row` to a new row of that kind on top (`track` is then the index the row gets), straight
    /// on the layer project: a new layer wrapping the clip ([`edit::add_flat_clip`]) or a clip of
    /// the sound track. The flat edit is tried on the view first, so the refusals stay those of
    /// the flat timeline. A text clip added to a subtitle row becomes a cue of its subtitle layer
    /// ([`Self::add_cues_command`]).
    pub(crate) fn add_clip_command(&self, track: usize, new_row: Option<engine::TrackKind>, clip: engine::Clip) -> Result<LayerCommand, engine::EditError> {
        let view = self.project();
        let with_row = match new_row {
            Some(kind) => engine::add_track(view, kind)?,
            None => view.clone(),
        };
        engine::add_clip(&with_row, track, clip.clone())?;
        let row = &with_row.tracks[track];
        if new_row.is_none() && row.subtitle.is_some() && clip.is_text() {
            return self.add_cues_command(track, vec![clip]);
        }
        let kind = row.kind;
        let aspect = (kind == engine::TrackKind::Sticker && !clip.is_text() && !clip.is_censor() && !clip.is_adjustment()).then(|| self.picture_aspect(&clip.source));
        match (new_row, row.origin.0) {
            (Some(engine::TrackKind::Audio), _) => Ok(Box::new(move |layers: &LayerProject| {
                let (next, index) = edit::add_audio_track(layers)?;
                edit::add_audio_clip(&next, index, clip)
            })),
            (Some(kind), _) => {
                let rows = self.view_rows();
                Ok(Box::new(move |layers: &LayerProject| {
                    let (next, index) = edit::add_view_track(&edit::pin_view_order(layers, &rows), kind, track)?;
                    edit::add_flat_clip(&next, None, index, clip, kind, aspect).map(|(next, _)| next)
                }))
            }
            (None, Some(engine::TrackRef::Audio(index))) => Ok(Box::new(move |layers: &LayerProject| edit::add_audio_clip(layers, index, clip))),
            (None, Some(engine::TrackRef::Picture { parent, index })) => {
                let start = clip.start.saturating_sub(crate::timeline::layers::parent_start(self.history.layers(), parent));
                Ok(Box::new(move |layers: &LayerProject| edit::add_flat_clip(layers, parent, index, engine::Clip { start, ..clip }, kind, aspect).map(|(next, _)| next)))
            }
            (None, None) => Err(engine::EditError::TrackNotFound { track }),
        }
    }

    /// The command that adds the texts `clips` (times of the project) to subtitle row `track` of the
    /// view as cues of its subtitle layer ([`edit::add_subtitle_cues`]), refused as the flat timeline
    /// refuses them.
    pub(crate) fn add_cues_command(&self, track: usize, clips: Vec<engine::Clip>) -> Result<LayerCommand, engine::EditError> {
        clips.iter().try_fold(self.project().clone(), |next, clip| engine::add_clip(&next, track, clip.clone()))?;
        let row = &self.project().tracks[track];
        // A new subtitle layer of the row sits where the style of the row puts it.
        let style = row.subtitle.as_ref().and_then(|subtitle| subtitle.style.as_deref()).and_then(|reference| self.text_style_library.find(reference));
        let anchor_y = style.and_then(|style| style.layout).unwrap_or(crate::subtitle_track::DEFAULT_SUBTITLE_LAYOUT).anchor_y;
        match row.origin.0 {
            Some(engine::TrackRef::Picture { parent, index }) => {
                let offset = crate::timeline::layers::parent_start(self.history.layers(), parent);
                let clips: Vec<engine::Clip> = clips.into_iter().map(|clip| engine::Clip { start: clip.start.saturating_sub(offset), ..clip }).collect();
                Ok(Box::new(move |layers: &LayerProject| edit::add_subtitle_cues(layers, parent, index, clips, anchor_y).map(|(next, _)| next)))
            }
            _ => Err(engine::EditError::TrackNotFound { track }),
        }
    }

    /// The command that adds an empty row of `kind` on top of the view (a sound row after the
    /// others) straight on the layer project.
    pub(crate) fn add_row_command(&self, kind: engine::TrackKind) -> LayerCommand {
        let position = self.project().tracks.len();
        let rows = self.view_rows();
        Box::new(move |layers: &LayerProject| match kind {
            engine::TrackKind::Audio => edit::add_audio_track(layers).map(|(next, _)| next),
            _ => edit::add_view_track(&edit::pin_view_order(layers, &rows), kind, position).map(|(next, _)| next),
        })
    }

    /// The origins of the rows of the view, in order (see [`edit::pin_view_order`]).
    pub(crate) fn view_rows(&self) -> Vec<Option<engine::TrackRef>> {
        self.project().tracks.iter().map(|track| track.origin.0).collect()
    }

    /// The command that runs `picture` on the layer track row `track` of the view shows (its
    /// parent and index), or `audio` on its sound track.
    pub(crate) fn row_command(
        &self,
        track: usize,
        picture: impl FnOnce(&LayerProject, Option<LayerId>, usize) -> Result<LayerProject, LayerError> + 'static,
        audio: impl FnOnce(&LayerProject, usize) -> Result<LayerProject, LayerError> + 'static,
    ) -> Result<LayerCommand, engine::EditError> {
        match self.project().tracks.get(track).ok_or(engine::EditError::TrackNotFound { track })?.origin.0 {
            Some(engine::TrackRef::Picture { parent, index }) => Ok(Box::new(move |layers: &LayerProject| picture(layers, parent, index))),
            Some(engine::TrackRef::Audio(index)) => Ok(Box::new(move |layers: &LayerProject| audio(layers, index))),
            None => Err(engine::EditError::TrackNotFound { track }),
        }
    }

    /// The command that removes row `track` of the view with what it holds, refused as the flat
    /// timeline refuses it (a locked row) and when the track holds a group.
    pub(crate) fn remove_row_command(&self, track: usize) -> Result<LayerCommand, engine::EditError> {
        engine::remove_track(self.project(), track)?;
        self.row_command(
            track,
            |layers, parent, index| {
                let holds_group = edit::find_parent_tracks(layers, parent).and_then(|tracks| tracks.get(index)).is_some_and(|row| row.layers.iter().any(Layer::is_group));
                if holds_group {
                    return Err(LayerError::ViewEdit { problem: "a removed track holds a group".to_owned() });
                }
                edit::remove_track(layers, parent, index)
            },
            |layers, index| edit::remove_audio_track(layers, index),
        )
    }

    /// The command that hides or shows row `track` of the view.
    pub(crate) fn hide_row_command(&self, track: usize, hidden: bool) -> Result<LayerCommand, engine::EditError> {
        self.row_command(track, move |layers, parent, index| edit::set_track_hidden(layers, parent, index, hidden), move |layers, index| edit::set_audio_track_muted(layers, index, hidden))
    }

    /// The command that sets the output to `output`, checked as the flat commands check it.
    pub(crate) fn output_command(&self, output: engine::Output) -> Result<LayerCommand, engine::EditError> {
        let view = self.project();
        let sized = engine::set_output_size(view, output.width, output.height)?;
        let checked = engine::set_frame_rate(&sized, output.frame_rate)?;
        let output = engine::Output { width: checked.output.width, height: checked.output.height, frame_rate: checked.output.frame_rate, ..view.output.clone() };
        Ok(Box::new(move |layers: &LayerProject| edit::set_output(layers, engine::Output { audio: layers.output.audio.clone(), ..output })))
    }

    /// [`Self::add_clip_command`] run as one undo step, the new clip selected; a refusal goes to
    /// the status line.
    pub(crate) fn run_add_clip(&mut self, track: usize, new_row: Option<engine::TrackKind>, clip: engine::Clip) -> bool {
        if self.edits_blocked() {
            return false;
        }
        let (id, start) = (edit::next_layer_id(self.history.layers()), clip.start);
        match self.add_clip_command(track, new_row, clip) {
            Ok(command) => {
                let added = self.run_layers(command);
                if added {
                    self.selection = self.added_clip_key(id, track, start);
                }
                added
            }
            Err(error) => {
                self.refuse(&error);
                false
            }
        }
    }

    /// The clip of the view a clip added at `start` of row `track` shows as: the clip of the new
    /// layer `id`, wherever its row lands in the view, else (a sound clip, a subtitle cue) the clip
    /// at `start` of that row.
    pub(crate) fn added_clip_key(&self, id: LayerId, track: usize, start: Time) -> Option<ClipKey> {
        let view = self.project();
        view.tracks.iter().enumerate().find_map(|(row, lane)| lane.clips.iter().position(|clip| clip.origin.0 == Some((id, 0))).map(|clip| ClipKey { track: row, clip })).or_else(|| engine::clip_at(view, track, start))
    }

    /// [`Self::live_clip`] on the layers shown, so an edit not committed yet (a text being typed)
    /// stays under this one.
    pub(crate) fn live_clip_shown<F>(&mut self, key: ClipKey, change: F)
    where
        F: FnOnce(&engine::Project, ClipKey) -> Result<engine::Project, engine::EditError>,
    {
        if let Some(error) = self.locked_row(key) {
            self.refuse(&error);
            return;
        }
        let Some(command) = self.clip_command(key, change) else {
            self.refuse(&engine::EditError::ClipNotFound { key });
            return;
        };
        let shown = self.layers_shown().into_owned();
        self.live_layers(move |_| command(&shown));
    }

    /// The command that gives row `track` of the view the subtitle style `subtitle` and restyles
    /// its clips `restyled` (by their index in the row) on the layers: the style goes on the
    /// subtitle layers of the layer track ([`edit::set_track_subtitle`]), each clip changes
    /// through [`edit::change_clip_flat`].
    pub(crate) fn restyle_command(&self, track: usize, subtitle: Option<engine::SubtitleTrack>, restyled: Vec<engine::ClipRestyle>) -> Result<impl FnOnce(&LayerProject) -> Result<LayerProject, LayerError>, engine::EditError> {
        if self.is_track_locked(track) {
            return Err(engine::EditError::TrackLocked { track });
        }
        let row = self.project().tracks.get(track).ok_or(engine::EditError::TrackNotFound { track })?;
        // Only a picture row holds text to restyle.
        let Some(engine::TrackRef::Picture { parent, index }) = row.origin.0 else {
            return Err(engine::EditError::TrackKindMismatch { from: row.kind, to: engine::TrackKind::Text });
        };
        let mut changes = Vec::new();
        for change in restyled {
            let key = ClipKey { track, clip: change.clip };
            let (layer, clip) = row.clips.get(change.clip).and_then(|clip| clip.origin.0).ok_or(engine::EditError::ClipNotFound { key })?;
            changes.push((edit::ClipKey { layer, clip }, change));
        }
        Ok(move |layers: &LayerProject| {
            let mut next = edit::set_track_subtitle(layers, parent, index, subtitle)?;
            for (key, change) in changes {
                next = edit::change_clip_flat(&next, key, |project, flat| {
                    let style = project.tracks[flat.track].subtitle.clone();
                    engine::restyle_track(project, flat.track, style, vec![engine::ClipRestyle { clip: flat.clip, ..change }])
                })?;
            }
            Ok(next)
        })
    }

    /// The shortcut of a clip to the Layer tab of the layer holding it.
    pub fn select_layer_of_selection(&mut self) {
        if let Some((id, _)) = self.selection.and_then(|key| self.layer_of(key)) {
            self.select_layer(Some(id));
        }
    }

    /// Runs `change`, a flat edit of the markers, beats or motion tracks only, on the layer project
    /// as one undo step ([`edit::change_extras_flat`]), as [`Self::run_layers`].
    pub(crate) fn run_extras(&mut self, change: impl FnOnce(&engine::Project) -> Result<engine::Project, engine::EditError>) -> bool {
        self.run_layers(|layers| edit::change_extras_flat(layers, change))
    }

    /// Runs `command`, an edit of the layer project, as one undo step. A refusal goes to the
    /// status line and the result is false.
    pub(crate) fn run_layers(&mut self, command: impl FnOnce(&LayerProject) -> Result<LayerProject, LayerError>) -> bool {
        if self.edits_blocked() {
            return false;
        }
        let before = self.history.layers().clone();
        let origins: Vec<_> = self.selected_clips().into_iter().map(|key| self.layer_of(key)).collect();
        match self.history.apply_layers(command) {
            Ok(_) => {
                if *self.history.layers() != before {
                    self.revision += 1;
                    self.audio_revision = self.revision;
                    // Clip keys name clips of one view: a layer edit may move them, so the clip
                    // selection stays only when every key still shows the same clip.
                    let kept = self.selected_clips().into_iter().zip(&origins).all(|(key, origin)| origin.is_some() && self.layer_of(key) == *origin);
                    if !kept {
                        self.selection = None;
                        self.extra_selection.clear();
                        self.transition_selection = None;
                    }
                }
                self.status = Status::Idle;
                self.keep_existing_layers();
                true
            }
            Err(error) => {
                self.refuse(&error);
                false
            }
        }
    }

    /// Shows the result of `command` on the layer project before the drag; the release makes it one
    /// undo step.
    pub fn live_layers(&mut self, command: impl FnOnce(&LayerProject) -> Result<LayerProject, LayerError>) {
        if self.hold_cancelled {
            return;
        }
        if self.live.is_none() && (self.export.is_some() || self.drag.is_some()) {
            self.edits_blocked();
            return;
        }
        match command(self.history.layers()) {
            Ok(next) => {
                // A change the view does not show (a skew, a layer effect) still has to redraw.
                let changed = *self.layers_shown() != next;
                let was_clean = self.live.as_ref().map_or(!self.is_dirty(), |live| live.was_clean);
                self.live = Some(LiveEdit { shown: next.view(), layers: next, was_clean });
                if changed {
                    self.revision += 1;
                }
                if !self.shows_hold_refusal() {
                    self.status = Status::Idle;
                }
            }
            Err(error) => self.refuse(&error.into()),
        }
    }

    /// Ticks from the start of layer `id` to the playhead, when the playhead is on it.
    pub fn layer_playhead_offset(&self, id: LayerId) -> Option<Time> {
        let layers = self.layers_shown();
        let start = layer_start(&layers, id)?;
        let layer = edit::find_layer(&layers, id)?;
        (self.playhead >= start && self.playhead < start.saturating_add(layer.duration)).then(|| self.playhead.saturating_sub(start))
    }

    /// The value of `property` of layer `id` at the playhead (its static value off the layer).
    pub fn layer_value(&self, id: LayerId, property: LayerProperty) -> Option<f64> {
        let layers = self.layers_shown();
        let layer = edit::find_layer(&layers, id)?;
        Some(edit::layer_value_at(&layer.motion, property, self.layer_playhead_offset(id).unwrap_or(Time::ZERO)))
    }

    /// Ticks from the start of the clip `key` of the layers to the playhead, when it is on it.
    pub fn content_playhead_offset(&self, key: edit::ClipKey) -> Option<Time> {
        let offset = self.layer_playhead_offset(key.layer)?;
        let layers = self.layers_shown();
        let clip = &edit::find_layer(&layers, key.layer)?.clips.get(key.clip)?.clip;
        (offset >= clip.start && offset < clip.start.saturating_add(clip.duration)).then(|| offset.saturating_sub(clip.start))
    }

    /// Sets `value` of `property` of layer `id` as the inspector and the overlay do: at the
    /// playhead when the property has keyframes, else its static value. Live while held.
    pub fn live_layer_value(&mut self, id: LayerId, property: LayerProperty, value: f64) {
        let at = self.layer_playhead_offset(id);
        self.live_layers(|p| with_layer_value(p, id, property, at, value));
    }

    /// Adds a keyframe of `property` at the playhead with the value shown, or removes the one there.
    pub fn toggle_layer_keyframe(&mut self, id: LayerId, property: LayerProperty) {
        let (Some(at), Some(value)) = (self.layer_playhead_offset(id), self.layer_value(id, property)) else { return };
        self.run_layers(|p| toggle_layer_keyframe(p, id, property, at, value));
    }

    /// Sets the frame of layer `id`. Live while held.
    pub fn live_layer_frame(&mut self, id: LayerId, frame: LayerFrame) {
        self.live_layers(|p| edit::set_layer_frame(p, id, frame));
    }

    /// Sets the whole motion of layer `id` with `change` made to it, as one undo step.
    pub fn change_layer_motion(&mut self, id: LayerId, change: impl FnOnce(&mut engine::layer::LayerMotion)) {
        let Some(mut motion) = edit::find_layer(self.history.layers(), id).map(|layer| layer.motion.clone()) else { return };
        change(&mut motion);
        self.run_layers(|p| edit::set_layer_motion(p, id, motion));
    }

    /// Like [`Self::change_layer_motion`], live while held.
    pub fn live_layer_motion(&mut self, id: LayerId, change: impl FnOnce(&mut engine::layer::LayerMotion)) {
        let Some(mut motion) = edit::find_layer(self.history.layers(), id).map(|layer| layer.motion.clone()) else { return };
        change(&mut motion);
        self.live_layers(|p| edit::set_layer_motion(p, id, motion));
    }

    /// Makes the frame of layer `id` follow motion track `track_id`, seen through the clip of its
    /// file at the playhead (or the nearest), anchored at the playhead, position only; a lock it
    /// had goes. One undo step. Refused when that clip is in the layer itself.
    pub fn follow_layer_motion_track(&mut self, id: LayerId, track_id: u32) {
        let Some(media) = self.project().motion_track(track_id).map(|track| track.media_path.clone()) else { return };
        let at = self.playhead();
        let Some(reference) = crate::track_edit::reference_clip(self.project(), &media, at, None) else {
            self.status = Status::Info(crate::i18n::Message::FollowNoReference);
            return;
        };
        let Some(follow) = crate::track_edit::follow_at(self.project(), track_id, reference, at, false, false) else { return };
        let Some((ref_layer, ref_clip)) = self.layer_of(reference) else { return };
        let inside = ancestry(self.history.layers(), ref_layer).is_some_and(|chain| chain.iter().any(|layer| layer.id == id));
        if inside {
            self.status = Status::Refused(crate::i18n::Message::FollowRefInSameLayer);
            return;
        }
        let follow = engine::layer::LayerFollow { link: follow.link, ref_layer, ref_clip, offset: [0.0, 0.0], follow_distance_scale: false, perspective: false };
        self.change_layer_motion(id, |motion| {
            motion.follow = Some(follow);
            motion.lock = None;
        });
    }

    /// Sets or clears the path of layer `id`, as one undo step.
    pub fn set_layer_path(&mut self, id: LayerId, path: Option<engine::MotionPath>) {
        self.run_layers(|p| edit::set_layer_path(p, id, path));
    }

    /// Sets the effects of layer `id`, as one undo step.
    pub fn set_layer_effects(&mut self, id: LayerId, effects: Vec<engine::Effect>) {
        self.run_layers(|p| edit::set_layer_effects(p, id, effects));
    }

    /// The content of clip `key` of the layers, as shown.
    pub fn content_of(&self, key: edit::ClipKey) -> Option<ClipContent> {
        Some(edit::find_layer(&self.layers_shown(), key.layer)?.clips.get(key.clip)?.content.clone())
    }

    /// The value of `property` of the content of `key` at the playhead.
    pub fn content_value(&self, key: edit::ClipKey, property: ContentProperty) -> Option<f64> {
        let content = self.content_of(key)?;
        Some(content_value_at(&content, property, self.content_playhead_offset(key).unwrap_or(Time::ZERO)))
    }

    /// Sets `value` of `property` of the content of `key`, at the playhead when it has keyframes.
    /// Live while held.
    pub fn live_content_value(&mut self, key: edit::ClipKey, property: ContentProperty, value: f64) {
        let at = self.content_playhead_offset(key);
        self.live_layers(|p| with_content_value(p, key, property, at, value));
    }

    /// Adds a keyframe of the content of `key` at the playhead, or removes the one there.
    pub fn toggle_content_keyframe(&mut self, key: edit::ClipKey, property: ContentProperty) {
        let (Some(at), Some(value)) = (self.content_playhead_offset(key), self.content_value(key, property)) else { return };
        self.run_layers(|p| toggle_content_keyframe(p, key, property, at, value));
    }

    /// Sets the whole content of `key`. Live while held.
    pub fn live_content(&mut self, key: edit::ClipKey, content: ClipContent) {
        self.live_layers(|p| edit::set_clip_content(p, key, content));
    }

    /// Sets the whole content of `key`, as one undo step.
    pub fn set_content(&mut self, key: edit::ClipKey, content: ClipContent) {
        self.run_layers(|p| edit::set_clip_content(p, key, content));
    }

    /// Gives the content of the selected still image a slow zoom or pan (in the Content tab), as
    /// one undo step; see [`edit::set_content_ken_burns`].
    pub fn content_ken_burns(&mut self, key: edit::ClipKey, preset: engine::KenBurnsPreset, strength: f64) {
        let Some(clip) = edit::find_layer(self.history.layers(), key.layer).and_then(|layer| layer.clips.get(key.clip)).map(|held| held.clip.clone()) else { return };
        let seed = engine::ken_burns_clip_seed(&clip.source, clip.start.ticks());
        let source_aspect = self.clip_aspect(&clip);
        self.run_layers(|p| edit::set_content_ken_burns(p, key, preset, strength, seed, source_aspect));
    }

    /// Takes group `id` apart (decision 10: its opacity goes into its layers; what cannot is
    /// refused) and selects what it held.
    pub fn ungroup(&mut self, id: LayerId) {
        let children: Vec<LayerId> = edit::find_layer(self.history.layers(), id).map(|layer| layer.tracks.iter().flat_map(|track| &track.layers).map(|child| child.id).collect()).unwrap_or_default();
        if self.run_layers(|p| edit::ungroup(p, id)) {
            self.select(None);
            self.layer_selection = children;
        }
    }

    // The effects of a layer (the Layer tab). Their keyframe times count from the start of the
    // layer.

    fn layer_effects_now(&self, id: LayerId) -> Option<(Vec<engine::Effect>, Time)> {
        let layers = self.layers_shown();
        let layer = edit::find_layer(&layers, id)?;
        Some((layer.effects.clone(), layer.duration))
    }

    /// Adds effect `package` with its default parameters at the end of the effects of layer `id`,
    /// as one undo step.
    pub fn add_layer_effect(&mut self, id: LayerId, package: &str) {
        let Some((mut effects, _)) = self.layer_effects_now(id) else { return };
        effects.push(engine::Effect { package: package.to_owned(), params: Default::default(), keyframes: Default::default(), region: None });
        self.set_layer_effects(id, effects);
    }

    /// Moves effect `index` of layer `id` one place earlier (`up`) or later, as one undo step.
    pub fn move_layer_effect(&mut self, id: LayerId, index: usize, up: bool) {
        let Some((effects, _)) = self.layer_effects_now(id) else { return };
        if let Some(effects) = moved_effect(effects, index, up) {
            self.set_layer_effects(id, effects);
        }
    }

    /// Puts effect `index` of layer `id` back to its defaults, keyframes included.
    pub fn reset_layer_effect(&mut self, id: LayerId, index: usize) {
        let Some((mut effects, _)) = self.layer_effects_now(id) else { return };
        let Some(effect) = effects.get_mut(index) else { return };
        effect.params.clear();
        effect.keyframes.clear();
        self.set_layer_effects(id, effects);
    }

    /// The parameters of effect `index` of layer `id` shown in the Layer tab: those at the
    /// playhead, a parameter on a keyframe showing that keyframe's value.
    pub fn layer_effect_params_shown(&self, id: LayerId, index: usize) -> Option<serde_json::Map<String, serde_json::Value>> {
        let (effects, duration) = self.layer_effects_now(id)?;
        Some(effect_params_shown(effects.get(index)?, self.layer_playhead_offset(id), self.keyframe_tolerance(), duration))
    }

    /// Sets effect `index` of layer `id` from the parameters shown at the playhead: a parameter
    /// with keyframes gets a keyframe there. Live while held.
    pub fn live_layer_effect_params(&mut self, id: LayerId, index: usize, params: serde_json::Map<String, serde_json::Value>) {
        let Some((mut effects, duration)) = self.layer_effects_now(id) else { return };
        let at = self.layer_playhead_offset(id).unwrap_or(Time::ZERO);
        let Some(effect) = effects.get(index) else { return };
        match effect_with_params_at(effect, params, at, self.keyframe_tolerance(), duration) {
            Some(next) => effects[index] = next,
            None => {
                self.status = Status::Refused(crate::i18n::Message::KeyframeOutsideLayer);
                return;
            }
        }
        self.live_layers(|p| edit::set_layer_effects(p, id, effects));
    }

    /// Adds a keyframe of parameter `param` of effect `index` of layer `id` at the playhead with
    /// `value`, or removes the one there; one undo step.
    pub fn toggle_layer_effect_keyframe(&mut self, id: LayerId, index: usize, param: &str, value: f64) {
        let Some(at) = self.layer_playhead_offset(id) else { return };
        let Some((mut effects, duration)) = self.layer_effects_now(id) else { return };
        let Some(effect) = effects.get_mut(index) else { return };
        toggle_effect_keyframe(effect, param, at, value, self.keyframe_tolerance(), duration);
        self.set_layer_effects(id, effects);
    }

    /// Moves the playhead onto the keyframe at `at` ticks from the start of layer `id`.
    pub fn jump_to_layer_keyframe(&mut self, id: LayerId, at: Time) {
        let Some(start) = layer_start(&self.layers_shown(), id) else { return };
        self.scrub_to(start.saturating_add(at));
        self.end_scrub();
    }
}

/// `effects` with effect `index` moved one place earlier (`up`) or later; `None` at an end.
pub fn moved_effect(mut effects: Vec<engine::Effect>, index: usize, up: bool) -> Option<Vec<engine::Effect>> {
    let other = if up { index.checked_sub(1)? } else { index + 1 };
    if index >= effects.len() || other >= effects.len() {
        return None;
    }
    effects.swap(index, other);
    Some(effects)
}

/// The parameters of `effect` shown at `offset` (ticks into a span of `duration`, `None` off it):
/// those at that time, a parameter on a keyframe showing that keyframe's value.
pub fn effect_params_shown(effect: &engine::Effect, offset: Option<Time>, tolerance: Time, duration: Time) -> serde_json::Map<String, serde_json::Value> {
    let at = offset.unwrap_or(Time::ZERO);
    let mut params = engine::effects_at(std::slice::from_ref(effect), at).first().map(|now| now.params.clone()).unwrap_or_default();
    if offset.is_some() {
        for (name, keys) in &effect.keyframes {
            let Some(near) = engine::nearest_keyframe_inside(keys, at, tolerance, duration) else { continue };
            if let Some(number) = engine::sample_keyframes(keys, near).and_then(serde_json::Number::from_f64) {
                params.insert(name.clone(), serde_json::Value::Number(number));
            }
        }
    }
    params
}

/// `effect` set from `params` shown at `at` (ticks into a span of `duration`), as the effect of a
/// clip is ([`engine::set_effect_params_at`]): a changed parameter with keyframes gets a keyframe
/// at `at` (or the keyframe under it), the others take the value. `None` when that keyframe would
/// fall outside the span.
pub fn effect_with_params_at(effect: &engine::Effect, params: serde_json::Map<String, serde_json::Value>, at: Time, tolerance: Time, duration: Time) -> Option<engine::Effect> {
    let mut next = effect.clone();
    let mut merged = params;
    for (name, keys) in &mut next.keyframes {
        if let Some(value) = merged.get(name).and_then(serde_json::Value::as_f64) {
            let near = engine::nearest_keyframe_inside(keys, at, tolerance, duration).unwrap_or(at);
            let unchanged = [at, near].iter().any(|time| engine::sample_keyframes(keys, *time) == Some(value));
            if !unchanged {
                if near < Time::ZERO || near >= duration {
                    return None;
                }
                engine::upsert_keyframe(keys, near, value, None);
            }
        }
        match effect.params.get(name) {
            Some(value) => merged.insert(name.clone(), value.clone()),
            None => merged.remove(name),
        };
    }
    next.params = merged;
    Some(next)
}

/// Adds a keyframe of `param` of `effect` at `at` with `value`, or removes the one there.
pub fn toggle_effect_keyframe(effect: &mut engine::Effect, param: &str, at: Time, value: f64, tolerance: Time, duration: Time) {
    let keys = effect.keyframes.entry(param.to_owned()).or_default();
    match engine::nearest_keyframe_inside(keys, at, tolerance, duration) {
        Some(near) => keys.retain(|key| key.at != near),
        None => engine::upsert_keyframe(keys, at, value, None),
    }
    if keys.is_empty() {
        effect.keyframes.remove(param);
    }
}

/// Where layer `id` starts on the timeline of the project (its start plus those of its groups).
pub fn layer_start(project: &LayerProject, id: LayerId) -> Option<Time> {
    Some(ancestry(project, id)?.iter().fold(Time::ZERO, |at, layer| at.saturating_add(layer.start)))
}

/// The groups holding layer `id`, outermost first, then the layer itself.
pub fn ancestry(project: &LayerProject, id: LayerId) -> Option<Vec<&Layer>> {
    fn walk<'a>(tracks: &'a [engine::layer::Track], id: LayerId, path: &mut Vec<&'a Layer>) -> bool {
        for layer in tracks.iter().flat_map(|track| &track.layers) {
            path.push(layer);
            if layer.id == id || walk(&layer.tracks, id, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    walk(&project.tracks, id, &mut path).then_some(path)
}

/// Whether layer `id` holds a censor or an adjustment clip while it sits in no group, so it acts
/// on nothing (user chốt 2026-12-12): the inspector warns and offers to group it.
pub fn acts_on_nothing(project: &LayerProject, id: LayerId) -> bool {
    let Some(place) = edit::layer_place(project, id) else { return false };
    place.parent.is_none() && edit::find_layer(project, id).is_some_and(|layer| layer.clips.iter().any(|held| held.clip.is_censor() || held.clip.is_adjustment()))
}

/// The value of `property` of `content` at `at` from the start of its clip.
pub fn content_value_at(content: &ClipContent, property: ContentProperty, at: Time) -> f64 {
    if let Some(value) = content.keyframes.get(&property).and_then(|keys| engine::sample_keyframes(keys, at)) {
        return value;
    }
    match property {
        ContentProperty::PanX => content.pan[0],
        ContentProperty::PanY => content.pan[1],
        ContentProperty::Zoom => content.zoom,
        ContentProperty::Rotation => content.rotation,
        ContentProperty::Opacity => content.opacity,
    }
}

/// `project` with `value` for `property` of layer `id`: a keyframe at `at` when the property has
/// keyframes (refused without a time, off the layer), else the static value.
pub fn with_layer_value(project: &LayerProject, id: LayerId, property: LayerProperty, at: Option<Time>, value: f64) -> Result<LayerProject, LayerError> {
    let layer = edit::find_layer(project, id).ok_or(LayerError::LayerNotFound { id })?;
    if layer.motion.keyframes.get(&property).is_some_and(|keys| !keys.is_empty()) {
        let at = at.ok_or(LayerError::OutsideLayer { id, at: Time::ZERO })?;
        return edit::set_layer_keyframe(project, id, property, at, value, None);
    }
    if !property.accepts(value) {
        return Err(LayerError::BadValue { id, field: format!("motion.{}", property.name()), problem: format!("{value} is out of its limits") });
    }
    let mut motion = layer.motion.clone();
    *match property {
        LayerProperty::X => &mut motion.x,
        LayerProperty::Y => &mut motion.y,
        LayerProperty::Scale => &mut motion.scale,
        LayerProperty::Rotation => &mut motion.rotation,
        LayerProperty::SkewX => &mut motion.skew_x,
        LayerProperty::SkewY => &mut motion.skew_y,
        LayerProperty::Opacity => &mut motion.opacity,
    } = value;
    edit::set_layer_motion(project, id, motion)
}

/// Removes the keyframe of `property` of layer `id` at `at`, or adds one with `value`.
pub fn toggle_layer_keyframe(project: &LayerProject, id: LayerId, property: LayerProperty, at: Time, value: f64) -> Result<LayerProject, LayerError> {
    let layer = edit::find_layer(project, id).ok_or(LayerError::LayerNotFound { id })?;
    if layer.motion.keyframes.get(&property).is_some_and(|keys| keys.iter().any(|key| key.at == at)) {
        edit::remove_layer_keyframe(project, id, property, at)
    } else {
        edit::set_layer_keyframe(project, id, property, at, value, None)
    }
}

/// `project` with `value` for `property` of the content of `key`, as [`with_layer_value`].
pub fn with_content_value(project: &LayerProject, key: edit::ClipKey, property: ContentProperty, at: Option<Time>, value: f64) -> Result<LayerProject, LayerError> {
    let content = edit::find_layer(project, key.layer).and_then(|layer| layer.clips.get(key.clip)).ok_or(LayerError::ClipNotFound { key })?.content.clone();
    if content.keyframes.get(&property).is_some_and(|keys| !keys.is_empty()) {
        let at = at.ok_or(LayerError::OutsideClip { key, at: Time::ZERO })?;
        return edit::set_content_keyframe(project, key, property, at, value, None);
    }
    if !property.accepts(value) {
        return Err(LayerError::BadValue { id: key.layer, field: format!("clips[{}].content.{}", key.clip, property.name()), problem: format!("{value} is out of its limits") });
    }
    let mut next = content;
    *match property {
        ContentProperty::PanX => &mut next.pan[0],
        ContentProperty::PanY => &mut next.pan[1],
        ContentProperty::Zoom => &mut next.zoom,
        ContentProperty::Rotation => &mut next.rotation,
        ContentProperty::Opacity => &mut next.opacity,
    } = value;
    edit::set_clip_content(project, key, next)
}

/// Removes the keyframe of `property` of the content of `key` at `at`, or adds one with `value`.
pub fn toggle_content_keyframe(project: &LayerProject, key: edit::ClipKey, property: ContentProperty, at: Time, value: f64) -> Result<LayerProject, LayerError> {
    let content = &edit::find_layer(project, key.layer).and_then(|layer| layer.clips.get(key.clip)).ok_or(LayerError::ClipNotFound { key })?.content;
    if content.keyframes.get(&property).is_some_and(|keys| keys.iter().any(|k| k.at == at)) {
        edit::remove_content_keyframe(project, key, property, at)
    } else {
        edit::set_content_keyframe(project, key, property, at, value, None)
    }
}

/// `frame` sized by hand: a width or an aspect typed or dragged turns `auto_size` off (user chốt
/// 2026-12-12).
pub fn sized_by_hand(frame: &LayerFrame, width: f64, aspect: Option<f64>) -> LayerFrame {
    LayerFrame { width, aspect, auto_size: false, ..frame.clone() }
}

/// Whether `layer` may have its frame pushed out by its content (see
/// [`engine::layer_render::takes_auto_size`]).
pub fn takes_auto_size(layer: &Layer) -> bool {
    engine::layer_render::takes_auto_size(layer)
}

/// The anchor of a frame at one of the nine points of the picker: `column` and `row` 0, 1 or 2
/// (left/top, middle, right/bottom).
pub fn anchor_point(column: usize, row: usize) -> [f64; 2] {
    [column.min(2) as f64 / 2.0, row.min(2) as f64 / 2.0]
}

// ---------------------------------------------------------------------------------------------
// The geometry of the overlay.

/// The corners of the frame of layer `id` on the output (0..1), at `at` on the timeline of the
/// project, through the frames of its groups. Follow and lock are left out: the overlay edits the
/// place they start from.
pub fn layer_corners(project: &LayerProject, id: LayerId, at: Time, sources: &SourceAspects) -> Option<[[f64; 2]; 4]> {
    layer_place_on_output(project, None, id, at, sources).map(|(corners, _)| corners)
}

/// The corners of the frame of layer `id` on the output (0..1) at `at`, as the picture shows it:
/// through the frames of its groups, skew included, and moved by the follow or lock of the layer
/// and of its groups ([`engine::layer_render::LayerScene::tracked_corners`]). With
/// `without_lock`, a lock of the layer itself is left out, so a box on the motion track it reads
/// is not drawn through itself.
pub fn tracked_layer_corners(project: &LayerProject, id: LayerId, at: Time, without_lock: bool, sources: &SourceAspects) -> Option<[[f64; 2]; 4]> {
    tracked_layer_place(project, id, at, without_lock, sources).map(|(corners, _)| corners)
}

/// The shape (width / height) of the frame of the parent of layer `id`, in pixels: what a frame
/// with no aspect of its own takes, so unticking "aspect of parent" keeps the frame's shape.
/// `None` when the layer is not in the project or its frame has an aspect of its own.
pub fn parent_frame_aspect(project: &LayerProject, id: LayerId, sources: &SourceAspects) -> Option<f64> {
    let layer = edit::find_layer(project, id)?;
    if layer.frame.aspect.is_some() {
        return None;
    }
    let (_, [w, h]) = layer_place_on_output(project, None, id, layer_start(project, id)?, sources)?;
    let aspect = w / h;
    (aspect.is_finite() && aspect > 0.0).then_some(aspect)
}

/// [`tracked_layer_corners`] with the size of the frame in pixels at scale 1.
pub fn tracked_layer_place(project: &LayerProject, id: LayerId, at: Time, without_lock: bool, sources: &SourceAspects) -> Option<([[f64; 2]; 4], [f64; 2])> {
    let tracked = ancestry(project, id)?.iter().any(|layer| layer.motion.follow.is_some() || layer.motion.lock.is_some());
    if !tracked {
        return layer_place_on_output(project, None, id, at, sources);
    }
    let mut project = project.clone();
    if without_lock {
        if let Some(layer) = edit::walk_mut(&mut project.tracks, id) {
            layer.motion.lock = None;
        }
    }
    let scene = engine::layer_render::LayerScene::new(project, sources.clone());
    layer_place_on_output(scene.project(), Some(&scene), id, at, sources)
}

/// The corners on the output of the frame of layer `id` at `at` and its size in pixels at scale 1,
/// moved by follow and lock through `scene` when given.
fn layer_place_on_output(project: &LayerProject, scene: Option<&engine::layer_render::LayerScene>, id: LayerId, at: Time, sources: &SourceAspects) -> Option<([[f64; 2]; 4], [f64; 2])> {
    const UNIT: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let chain = ancestry(project, id)?;
    let output = [f64::from(project.output.width), f64::from(project.output.height)];
    let mut parent = output;
    let mut start = Time::ZERO;
    let mut map = engine::layer_render::frame_map(&UNIT)?;
    let mut corners = UNIT;
    for layer in chain {
        start = start.saturating_add(layer.start);
        let offset = at.saturating_sub(start).clamp(Time::ZERO, layer.duration.saturating_sub(Time::from_ticks(1)).max(Time::ZERO));
        let place = engine::layer_render::layer_place(layer, offset, parent, sources).ok()?;
        let mut local = place.corners;
        if let Some(scene) = scene {
            let shown = (!layer.is_group()).then(|| layer.clips.iter().rposition(|held| held.clip.start <= offset)).flatten();
            local = scene.tracked_corners(layer, shown, local, &map, at).ok()?;
        }
        let mut out = [[0.0; 2]; 4];
        for (o, c) in out.iter_mut().zip(local) {
            *o = map.apply(c)?;
        }
        corners = out;
        map = engine::layer_render::frame_map(&corners)?;
        parent = place.frame;
    }
    Some((corners, parent))
}

/// The corners on the output of the picture of clip `key` (its whole source, before the frame
/// cuts it) at `at` on the project, through the frame of its layer as
/// [`tracked_layer_place`] gives it and the content's place in that frame. For an overlay that
/// draws points of the source, such as the boxes of a motion track.
pub fn clip_picture_corners(project: &LayerProject, key: edit::ClipKey, at: Time, source_aspect: f64, without_lock: bool, sources: &SourceAspects) -> Option<[[f64; 2]; 4]> {
    let layer = edit::find_layer(project, key.layer)?;
    let held = layer.clips.get(key.clip)?;
    let (frame_corners, frame) = tracked_layer_place(project, key.layer, at, without_lock, sources)?;
    let start = crate::timeline::layers::parent_start(project, edit::layer_place(project, key.layer).and_then(|place| place.parent)).saturating_add(layer.start).saturating_add(held.clip.start);
    let parent = edit::parent_pixels(project, key.layer, sources)?;
    let content = content_corners(layer, key.clip, at.saturating_sub(start), frame, parent, source_aspect, sources)?;
    let map = engine::layer_render::frame_map(&frame_corners)?;
    let mut out = [[0.0; 2]; 4];
    for (o, c) in out.iter_mut().zip(content) {
        *o = map.apply(c)?;
    }
    Some(out)
}

/// Where the content of clip `index` of `layer` lies, as corners in the 0..1 space of the frame,
/// at `offset` from the start of the clip, for a source of `source_aspect`, in a frame of `frame`
/// pixels in a parent of `parent` pixels; content drawn at its natural size (a frame pushed out by
/// its content) as the render lays it.
pub fn content_corners(layer: &Layer, index: usize, offset: Time, frame: [f64; 2], parent: [f64; 2], source_aspect: f64, sources: &SourceAspects) -> Option<[[f64; 2]; 4]> {
    let held = layer.clips.get(index)?;
    let (mut placement, _) = engine::layer_render::content_placement(layer, index, &held.content, offset, frame).ok()?;
    engine::layer_render::natural_layout(layer, held, &mut placement, parent, sources);
    Some(placement.box_corners(source_aspect, &engine::ClipTransform::default()))
}

/// `delta` (in the space the corners are in) in the axes of the frame on `corners`: how far it
/// goes along the top side and along the left side, in parts of each.
pub fn in_frame_axes(corners: &[[f64; 2]; 4], delta: [f64; 2]) -> Option<[f64; 2]> {
    let u = [corners[1][0] - corners[0][0], corners[1][1] - corners[0][1]];
    let v = [corners[3][0] - corners[0][0], corners[3][1] - corners[0][1]];
    let det = u[0] * v[1] - u[1] * v[0];
    if det.abs() < 1.0e-12 {
        return None;
    }
    Some([(delta[0] * v[1] - delta[1] * v[0]) / det, (u[0] * delta[1] - u[1] * delta[0]) / det])
}

/// The position of a frame dragged by `delta` (parts of the output) from `start`, its parent
/// frame on `parent` (corners on the output; the unit square for the project).
pub fn moved_position(start: [f64; 2], parent: &[[f64; 2]; 4], delta: [f64; 2]) -> Option<[f64; 2]> {
    let [dx, dy] = in_frame_axes(parent, delta)?;
    Some([start[0] + dx, start[1] + dy])
}

/// How far a side grip stretched the frame: the ratio of how far `now` and `press` lie from
/// `centre` along `axis` (all in points on screen), at least [`MIN_SIDE_STRETCH`]. `None` when
/// the press lies on the line through the centre across the axis.
pub fn side_stretch(centre: [f64; 2], axis: [f64; 2], press: [f64; 2], now: [f64; 2]) -> Option<f64> {
    let along = |point: [f64; 2]| (point[0] - centre[0]) * axis[0] + (point[1] - centre[1]) * axis[1];
    let from = along(press);
    (from.abs() > 1.0e-9).then(|| (along(now) / from).max(MIN_SIDE_STRETCH))
}

/// The least a side grip stretches a frame by, so it never folds over.
pub const MIN_SIDE_STRETCH: f64 = 0.01;

/// The `width` and `aspect` of a frame of `width` and width over height `aspect`, stretched by
/// `factor` across (`horizontal`) or up and down. The other side keeps its length.
pub fn stretched_frame(width: f64, aspect: f64, horizontal: bool, factor: f64) -> (f64, f64) {
    if horizontal {
        (width * factor, aspect * factor)
    } else {
        (width, aspect / factor)
    }
}

/// The scale after a corner grip went from `press` to `now`, around `centre` (all in pixels on
/// screen): the ratio of their distances from the centre.
pub fn scaled_by_grip(start: f64, centre: [f64; 2], press: [f64; 2], now: [f64; 2]) -> f64 {
    let from = (press[0] - centre[0]).hypot(press[1] - centre[1]);
    let to = (now[0] - centre[0]).hypot(now[1] - centre[1]);
    if from < 1.0e-9 {
        return start;
    }
    (start * to / from).clamp(*engine::layer::SCALE_RANGE.start(), *engine::layer::SCALE_RANGE.end())
}

/// The turn after the turn handle went from `press` to `now` around `centre` (pixels on screen,
/// y down, so clockwise degrees grow).
pub fn turned_by_handle(start: f64, centre: [f64; 2], press: [f64; 2], now: [f64; 2]) -> f64 {
    let angle = |p: [f64; 2]| (p[1] - centre[1]).atan2(p[0] - centre[0]).to_degrees();
    let mut turn = angle(now) - angle(press);
    if turn > 180.0 {
        turn -= 360.0;
    } else if turn < -180.0 {
        turn += 360.0;
    }
    start + turn
}

/// The turn after the turn handle went from `press` to `now` around `pivot` (all in parts of the
/// output) for a layer whose parent frame lies on `parent` (its corners on the output; the unit
/// square for the project) and is `pixels` pixels at scale 1. The angles are measured in the
/// parent's own pixel axes, as the turn of the layer is (like [`in_frame_axes`] for a drag), so
/// the handle follows the pointer under a parent that is skewed, stretched or flipped: under a
/// mirrored parent the frame turns the other way. `None` when the parent is flat.
pub fn turned_in_parent(start: f64, parent: &[[f64; 2]; 4], pixels: [f64; 2], pivot: [f64; 2], press: [f64; 2], now: [f64; 2]) -> Option<f64> {
    let back = engine::layer_render::frame_map(parent)?.inverse()?;
    let into = |point: [f64; 2]| back.apply(point).map(|[u, v]| [u * pixels[0], v * pixels[1]]);
    Some(turned_by_handle(start, into(pivot)?, into(press)?, into(now)?))
}

/// The pan of content dragged by `delta` (parts of the output) inside the frame on `frame` (its
/// corners on the output): the drag measured in the axes of the frame, so it follows a turned or
/// skewed frame.
pub fn panned(start: [f64; 2], frame: &[[f64; 2]; 4], delta: [f64; 2]) -> Option<[f64; 2]> {
    let [dx, dy] = in_frame_axes(frame, delta)?;
    let limit = engine::layer::MAX_LAYER_OFFSET;
    Some([(start[0] + dx).clamp(-limit, limit), (start[1] + dy).clamp(-limit, limit)])
}

/// How much one notch of the wheel zooms the content.
pub const WHEEL_ZOOM_STEP: f64 = 1.1;

/// The zoom of content after `notches` of the wheel (up zooms in).
pub fn wheel_zoomed(start: f64, notches: f64) -> f64 {
    (start * WHEEL_ZOOM_STEP.powf(notches)).clamp(*engine::layer::SCALE_RANGE.start(), *engine::layer::SCALE_RANGE.end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::layer::{LayerKind, Track};
    use engine::{Output, SUPPORTED_VERSION};

    #[test]
    fn a_side_grip_stretches_one_side_of_the_frame() {
        // A right grip 50 points right of the centre dragged to 100 doubles the width.
        let factor = side_stretch([0.0, 0.0], [10.0, 0.0], [50.0, 7.0], [100.0, -3.0]).unwrap();
        assert!((factor - 2.0).abs() < 1e-9);
        assert_eq!(stretched_frame(0.5, 1.0, true, factor), (1.0, 2.0));
        // Up and down keeps the width; twice as tall halves width over height.
        assert_eq!(stretched_frame(0.5, 1.0, false, 2.0), (0.5, 0.5));
        // Dragged past the centre, the frame does not fold over.
        assert_eq!(side_stretch([0.0, 0.0], [0.0, 1.0], [0.0, 40.0], [0.0, -40.0]), Some(MIN_SIDE_STRETCH));
        assert_eq!(side_stretch([0.0, 0.0], [1.0, 0.0], [0.0, 40.0], [10.0, 40.0]), None);
    }

    fn clip(source: &str, start: i64, duration: i64) -> engine::Clip {
        crate::editor::new_clip(source, Time::from_ticks(start), Time::from_ticks(duration))
    }

    fn empty() -> LayerProject {
        LayerProject { version: SUPPORTED_VERSION, output: Output { width: 1920, height: 1080, frame_rate: engine::FrameRate::whole(30), audio: None }, tracks: vec![Track::default(), Track::default()], audio_tracks: Vec::new(), markers: Vec::new(), beats: Default::default(), motion_tracks: Vec::new(), template: None, pack_versions: Default::default() }
    }

    /// A state holding one video layer of 4 s at 1 s, selected.
    fn state() -> (EditorState, LayerId) {
        let (p, id) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", engine::TICKS_PER_SECOND, 4 * engine::TICKS_PER_SECOND), None).unwrap();
        let mut state = EditorState::default();
        state.history = crate::layer_doc::DocHistory::from_layers(p, 10);
        state.select_layer(Some(id));
        (state, id)
    }

    #[test]
    fn picking_an_anchor_keeps_the_frame_on_screen_as_one_undo_step() {
        let (mut state, id) = state();
        let p = edit::set_layer_frame(state.history.layers(), id, LayerFrame { width: 0.5, ..LayerFrame::default() }).unwrap();
        state.history = crate::layer_doc::DocHistory::from_layers(p, 10);
        let at = Time::from_ticks(engine::TICKS_PER_SECOND);
        let before = layer_corners(state.history.layers(), id, at, &engine::layer_render::SourceAspects::default()).unwrap();
        state.run_layers(|p| edit::set_layer_anchor(p, id, anchor_point(2, 2), &engine::layer_render::SourceAspects::default()));
        let after = layer_corners(state.history.layers(), id, at, &engine::layer_render::SourceAspects::default()).unwrap();
        for (a, b) in before.iter().zip(after) {
            assert!(close(*a, b), "{before:?} {after:?}");
        }
        let motion = &edit::find_layer(state.history.layers(), id).unwrap().motion;
        assert!(motion.anchor == [1.0, 1.0] && close([motion.x, motion.y], [0.75, 0.75]), "the anchor is the bottom-right corner: {motion:?}");
        state.undo();
        assert_eq!(edit::find_layer(state.history.layers(), id).unwrap().motion.anchor, [0.5, 0.5], "one undo step");
    }

    /// Backlog 8(c): the turn handle under a flipped or skewed parent group is measured in the
    /// parent's axes, as the layer turns in them, not on screen.
    #[test]
    fn the_turn_handle_measures_in_the_axes_of_the_parent() {
        let pixels = [100.0, 100.0];
        // A parent flipped left to right: a pointer going clockwise on screen turns the layer the
        // other way in its parent.
        let flipped = [[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let (pivot, press, now) = ([0.5, 0.5], [0.75, 0.5], [0.5, 0.75]);
        assert!((turned_by_handle(0.0, pivot, press, now) - 90.0).abs() < 1e-9, "on screen it is a clockwise quarter");
        let turn = turned_in_parent(0.0, &flipped, pixels, pivot, press, now).unwrap();
        assert!((turn + 90.0).abs() < 1e-9, "{turn}");
        // A parent skewed along x: from the right of the pivot to below it in the parent is a
        // quarter turn, though on screen the angle between them is about 63 degrees.
        let skewed = [[0.0, 0.0], [1.0, 0.0], [1.5, 1.0], [0.5, 1.0]];
        let (pivot, press, now) = ([0.75, 0.5], [1.25, 0.5], [1.0, 1.0]);
        assert!((turned_by_handle(0.0, pivot, press, now) - 90.0).abs() > 20.0, "the screen angle is not the turn");
        let turn = turned_in_parent(10.0, &skewed, pixels, pivot, press, now).unwrap();
        assert!((turn - 100.0).abs() < 1e-9, "{turn}");
        // A parent stretched to twice its width on screen: the pixels of the parent count.
        let turn = turned_in_parent(0.0, &[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], [200.0, 100.0], [0.5, 0.5], [0.75, 0.5], [0.75, 1.0]).unwrap();
        assert!((turn - 45.0).abs() < 1e-9, "{turn}");
        assert_eq!(turned_in_parent(0.0, &[[0.0, 0.0]; 4], pixels, pivot, press, now), None, "a flat parent");
    }

    #[test]
    fn content_pushing_the_frame_is_offered_by_kind_and_content() {
        let (state, id) = state();
        assert!(takes_auto_size(edit::find_layer(state.history.layers(), id).unwrap()), "a video layer");
        let mut censor = edit::find_layer(state.history.layers(), id).unwrap().clone();
        censor.clips[0].clip.censor = Some(Default::default());
        assert!(!takes_auto_size(&censor), "a censor layer: its frame is its region");
        censor.kind = engine::layer::LayerKind::Group;
        censor.clips.clear();
        assert!(!takes_auto_size(&censor), "a group (tạm, chờ user duyệt)");
    }

    /// A layer in a square group takes the group's shape, not the output's.
    #[test]
    fn the_aspect_of_the_parent_is_that_of_the_group_frame() {
        let (p, id) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, engine::TICKS_PER_SECOND), None).unwrap();
        assert!((parent_frame_aspect(&p, id, &engine::layer_render::SourceAspects::default()).unwrap() - 16.0 / 9.0).abs() < 1e-9, "a top layer takes the output's");
        let (p, group) = edit::group_layers(&p, &[id]).unwrap();
        let p = edit::set_layer_frame(&p, group, engine::layer::LayerFrame { width: 0.5, aspect: Some(1.0), ..engine::layer::LayerFrame::default() }).unwrap();
        let aspect = parent_frame_aspect(&p, id, &engine::layer_render::SourceAspects::default()).unwrap();
        assert!((aspect - 1.0).abs() < 1e-9, "{aspect}");
        assert_eq!(parent_frame_aspect(&p, group, &engine::layer_render::SourceAspects::default()), None, "a frame with an aspect of its own");
    }

    fn motion(state: &EditorState, id: LayerId) -> engine::layer::LayerMotion {
        edit::find_layer(state.layers(), id).unwrap().motion.clone()
    }

    #[test]
    fn a_layer_value_without_keyframes_sets_the_static_value_as_one_step() {
        let (mut state, id) = state();
        state.live_layer_value(id, LayerProperty::Rotation, 30.0);
        state.live_layer_value(id, LayerProperty::Rotation, 45.0);
        assert_eq!(motion(&state, id).rotation, 0.0, "nothing is recorded while held");
        assert_eq!(edit::find_layer(&state.layers_shown(), id).unwrap().motion.rotation, 45.0, "the preview shows it");
        state.commit_live();
        assert_eq!(motion(&state, id).rotation, 45.0);
        assert!(state.history.undo());
        assert_eq!(motion(&state, id).rotation, 0.0, "one undo step");
    }

    #[test]
    fn a_keyed_layer_value_sets_the_keyframe_at_the_playhead_from_the_layer_start() {
        let (mut state, id) = state();
        state.set_playhead(Time::from_ticks(2 * engine::TICKS_PER_SECOND));
        state.toggle_layer_keyframe(id, LayerProperty::Scale);
        let keys = motion(&state, id).keyframes[&LayerProperty::Scale].clone();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].at, Time::from_ticks(engine::TICKS_PER_SECOND), "one second into the layer");
        state.live_layer_value(id, LayerProperty::Scale, 2.0);
        state.commit_live();
        assert_eq!(motion(&state, id).keyframes[&LayerProperty::Scale][0].value, 2.0);
        assert_eq!(motion(&state, id).scale, 1.0, "the static value stays");
        state.toggle_layer_keyframe(id, LayerProperty::Scale);
        assert!(!motion(&state, id).keyframes.contains_key(&LayerProperty::Scale), "the second press removes it");
    }

    #[test]
    fn a_value_out_of_its_limits_is_refused_with_a_status() {
        let (mut state, id) = state();
        state.live_layer_value(id, LayerProperty::Opacity, 3.0);
        assert!(matches!(state.status(), Status::Refused(_)));
    }

    #[test]
    fn the_frame_set_by_hand_turns_auto_size_off() {
        let frame = LayerFrame { auto_size: true, ..LayerFrame::default() };
        let next = sized_by_hand(&frame, 0.5, Some(2.0));
        assert_eq!((next.width, next.aspect, next.auto_size), (0.5, Some(2.0), false));
        let (mut state, id) = state();
        state.live_layer_frame(id, next.clone());
        state.commit_live();
        assert_eq!(edit::find_layer(state.layers(), id).unwrap().frame, next);
    }

    /// A clip field set from the inspector (gain, effects, live sliders) runs on the clips of the
    /// layer, not through the flat view: what the view leaves out (skew, a layer effect) stays,
    /// and a slider drag is one undo step.
    #[test]
    fn clip_fields_are_set_on_the_layer_and_keep_what_the_view_leaves_out() {
        let (state, id) = state();
        let mut motion = edit::find_layer(state.layers(), id).unwrap().motion.clone();
        motion.skew_x = 12.0;
        let p = edit::set_layer_motion(state.layers(), id, motion).unwrap();
        let p = edit::set_layer_effects(&p, id, vec![engine::Effect { package: "blur".into(), params: Default::default(), keyframes: Default::default(), region: None }]).unwrap();
        let mut state = EditorState::default();
        state.history = crate::layer_doc::DocHistory::from_layers(p, 10);
        let key = ClipKey { track: state.project().tracks.iter().position(|t| !t.clips.is_empty()).unwrap(), clip: 0 };
        state.select(Some(key));
        state.live_gain(-6.0);
        state.live_gain(-3.0);
        state.commit_live();
        state.add_effect_package("sharpen");
        let layer = edit::find_layer(state.layers(), id).unwrap();
        assert_eq!(layer.clips[0].clip.gain_db, -3.0);
        assert_eq!(layer.clips[0].clip.effects.iter().map(|e| e.package.as_str()).collect::<Vec<_>>(), vec!["sharpen"]);
        assert_eq!((layer.motion.skew_x, layer.effects.len()), (12.0, 1), "the skew and the layer effect stay");
        state.undo();
        assert_eq!(edit::find_layer(state.layers(), id).unwrap().clips[0].clip.gain_db, -3.0, "the effect was one step");
        state.undo();
        assert_eq!(edit::find_layer(state.layers(), id).unwrap().clips[0].clip.gain_db, 0.0, "the drag was one step");
    }

    /// The timeline edits of a clip (drag, trim, split, delete) run on its layer, not through the
    /// flat view: what the view leaves out (a skew) stays on every layer they make, and each is
    /// one undo step.
    #[test]
    fn timeline_edits_of_a_clip_run_on_its_layer() {
        let (state, id) = state();
        let mut motion = edit::find_layer(state.layers(), id).unwrap().motion.clone();
        motion.skew_x = 12.0;
        let p = edit::set_layer_motion(state.layers(), id, motion).unwrap();
        let mut state = EditorState::default();
        state.history = crate::layer_doc::DocHistory::from_layers(p, 10);
        let s = |n: i64| Time::from_ticks(n * engine::TICKS_PER_SECOND);
        let row = state.project().tracks.iter().position(|t| !t.clips.is_empty()).unwrap();
        let key = ClipKey { track: row, clip: 0 };
        state.finish_drag(crate::timeline::drag::EditCommand::Move { key, track: row, desired_start: s(3) });
        let moved = edit::find_layer(state.layers(), id).unwrap();
        assert_eq!((moved.start, moved.motion.skew_x), (s(3), 12.0), "the layer moves with its clip and keeps its skew");
        state.finish_drag(crate::timeline::drag::EditCommand::TrimEnd { key, new_end: s(6) });
        assert_eq!(edit::find_layer(state.layers(), id).unwrap().duration, s(3));
        state.playhead = s(4);
        state.select(Some(key));
        state.split_selected();
        let layers: Vec<&engine::layer::Layer> = state.layers().tracks[0].layers.iter().collect();
        assert_eq!(layers.len(), 2, "the cut makes a layer");
        assert!(layers.iter().all(|layer| layer.motion.skew_x == 12.0), "both keep the skew");
        state.select(Some(ClipKey { track: row, clip: 1 }));
        state.delete_selected();
        assert_eq!(state.layers().tracks[0].layers.len(), 1, "deleting the clip deletes its layer");
        state.undo();
        state.undo();
        assert_eq!(state.layers().tracks[0].layers.len(), 1, "the cut was one step");
        state.undo();
        assert_eq!(edit::find_layer(state.layers(), id).unwrap().duration, s(4), "the trim was one step");
    }

    /// Text, placement and keyframes of a clip set from the inspector run on its layer: a text layer
    /// keeps its layer effect through them, the placement goes to the layer motion, and each is one
    /// undo step.
    #[test]
    fn text_placement_and_keyframes_of_a_clip_run_on_its_layer() {
        let text = engine::edit::text_clip(Time::ZERO, Time::from_ticks(4 * engine::TICKS_PER_SECOND), engine::TextContent::new("hi", 40.0));
        let (p, id) = edit::add_clip_layer(&empty(), LayerKind::Text, None, 0, text, None).unwrap();
        let p = edit::set_layer_effects(&p, id, vec![engine::Effect { package: "blur".into(), params: Default::default(), keyframes: Default::default(), region: None }]).unwrap();
        let mut state = EditorState::default();
        state.history = crate::layer_doc::DocHistory::from_layers(p, 10);
        let key = ClipKey { track: state.project().tracks.iter().position(|t| !t.clips.is_empty()).unwrap(), clip: 0 };
        state.select(Some(key));
        state.live_text(engine::TextContent::new("hello", 40.0));
        state.commit_live();
        let layer = edit::find_layer(state.layers(), id).unwrap();
        assert_eq!(layer.clips[0].clip.text.as_ref().map(|t| t.content.as_str()), Some("hello"));
        assert_eq!(layer.effects.len(), 1, "the layer effect stays");
        state.toggle_keyframe(key, engine::KeyframeTarget::Property(engine::ClipProperty::Rotation), 30.0);
        assert!(edit::find_layer(state.layers(), id).unwrap().motion.keyframes.contains_key(&engine::layer::LayerProperty::Rotation), "the keyframe is the layer's");
        state.undo();
        assert!(edit::find_layer(state.layers(), id).unwrap().motion.keyframes.is_empty(), "the keyframe was one step");
        assert_eq!(edit::find_layer(state.layers(), id).unwrap().clips[0].clip.text.as_ref().map(|t| t.content.as_str()), Some("hello"));
    }

    #[test]
    fn the_content_of_a_clip_is_set_through_its_layer_key() {
        let (mut state, id) = state();
        let view_key = ClipKey { track: state.project().tracks.iter().position(|t| !t.clips.is_empty()).unwrap(), clip: 0 };
        let key = state.layer_clip_key(view_key).expect("the clip names its layer");
        assert_eq!(key, edit::ClipKey { layer: id, clip: 0 });
        state.live_content_value(key, ContentProperty::Zoom, 1.5);
        state.live_content_value(key, ContentProperty::PanX, 0.25);
        state.commit_live();
        let content = state.content_of(key).unwrap();
        assert_eq!((content.zoom, content.pan[0]), (1.0, 0.25), "each live value starts from the project before the drag");
        state.set_content(key, ClipContent { zoom: 2.0, ..content });
        assert_eq!(state.content_of(key).unwrap().zoom, 2.0);
    }

    #[test]
    fn the_shortcut_from_a_clip_selects_its_layer() {
        let (mut state, id) = state();
        let track = state.project().tracks.iter().position(|t| !t.clips.is_empty()).unwrap();
        state.select(Some(ClipKey { track, clip: 0 }));
        assert_eq!(state.selected_layer(), None, "a clip selection drops the layer one");
        state.select_layer_of_selection();
        assert_eq!((state.selected_layer(), state.selection()), (Some(id), None));
    }

    #[test]
    fn the_timeline_and_the_inspector_share_one_layer_selection() {
        let (mut state, a) = state();
        let (p, b) = edit::add_clip_layer(state.layers(), LayerKind::Video, None, 0, clip("b.mp4", 6 * engine::TICKS_PER_SECOND, engine::TICKS_PER_SECOND), None).unwrap();
        state.history = crate::layer_doc::DocHistory::from_layers(p, 10);
        state.select_layer(Some(a));
        assert_eq!(state.selected_layer(), Some(a));
        state.toggle_layer_in_selection(b);
        assert_eq!(state.selected_layers(), &[a, b]);
        assert_eq!(state.selected_layer(), None, "several layers show no Layer tab");
        state.group_selected();
        let group = state.selected_layer().expect("the group is selected");
        state.ungroup(group);
        assert_eq!(state.selected_layers(), &[a, b], "ungrouping selects what the group held");
    }

    #[test]
    fn grouping_selects_the_group_and_ungrouping_takes_it_apart() {
        let (mut state, id) = state();
        state.group_selected();
        let group = state.selected_layer().expect("the group is selected");
        assert_ne!(group, id);
        assert!(edit::find_layer(state.layers(), group).unwrap().is_group());
        state.ungroup(group);
        assert!(edit::find_layer(state.layers(), group).is_none());
        assert!(edit::find_layer(state.layers(), id).is_some());
    }

    #[test]
    fn a_censor_outside_any_group_acts_on_nothing_and_one_inside_does() {
        let mut censor = clip(engine::CENSOR_SOURCE, 0, engine::TICKS_PER_SECOND);
        censor.censor = Some(engine::CensorContent::default());
        let (p, id) = edit::add_clip_layer(&empty(), LayerKind::Sticker, None, 1, censor, None).unwrap();
        assert!(acts_on_nothing(&p, id));
        let (p, _) = edit::group_layers(&p, &[id]).unwrap();
        assert!(!acts_on_nothing(&p, id));
    }

    #[test]
    fn the_frame_corners_go_through_the_group() {
        let (p, id) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, 90_000), None).unwrap();
        let mut frame = edit::find_layer(&p, id).unwrap().frame.clone();
        frame.width = 0.5;
        let p = edit::set_layer_frame(&p, id, frame).unwrap();
        let corners = layer_corners(&p, id, Time::ZERO, &engine::layer_render::SourceAspects::default()).unwrap();
        assert!(close(corners[0], [0.25, 0.25]) && close(corners[2], [0.75, 0.75]), "{corners:?}");
        let (p, group) = edit::group_layers(&p, &[id]).unwrap();
        let mut motion = edit::find_layer(&p, group).unwrap().motion.clone();
        motion.x = 0.25;
        let p = edit::set_layer_motion(&p, group, motion).unwrap();
        let corners = layer_corners(&p, id, Time::ZERO, &engine::layer_render::SourceAspects::default()).unwrap();
        assert!(close(corners[0], [0.0, 0.25]) && close(corners[2], [0.5, 0.75]), "the group moved it a quarter left: {corners:?}");
    }

    #[test]
    fn the_picture_of_a_clip_lies_in_the_frame_of_its_layer_through_a_skewed_group() {
        let (p, id) = edit::add_clip_layer(&empty(), LayerKind::Video, None, 0, clip("a.mp4", 0, 90_000), None).unwrap();
        let mut frame = edit::find_layer(&p, id).unwrap().frame.clone();
        frame.width = 0.5;
        let p = edit::set_layer_frame(&p, id, frame).unwrap();
        let (p, group) = edit::group_layers(&p, &[id]).unwrap();
        let mut motion = edit::find_layer(&p, group).unwrap().motion.clone();
        (motion.x, motion.skew_x) = (0.25, 20.0);
        let p = edit::set_layer_motion(&p, group, motion).unwrap();
        let frame = layer_corners(&p, id, Time::ZERO, &engine::layer_render::SourceAspects::default()).unwrap();
        assert!(!close(frame[0], [0.0, 0.25]), "the skew of the group shears the frame: {frame:?}");
        // No follow or lock: the frame the picture shows is the frame the overlay edits.
        let tracked = tracked_layer_corners(&p, id, Time::ZERO, false, &engine::layer_render::SourceAspects::default()).unwrap();
        assert!(tracked.iter().zip(&frame).all(|(a, b)| close(*a, *b)), "{tracked:?}");
        // A source of the frame's shape covers the frame exactly.
        let picture = clip_picture_corners(&p, edit::ClipKey { layer: id, clip: 0 }, Time::ZERO, 16.0 / 9.0, false, &engine::layer_render::SourceAspects::default()).unwrap();
        assert!(picture.iter().zip(&frame).all(|(a, b)| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6), "{picture:?} {frame:?}");
    }

    fn layer_effects(state: &EditorState, id: LayerId) -> Vec<engine::Effect> {
        edit::find_layer(state.layers(), id).unwrap().effects.clone()
    }

    #[test]
    fn layer_effects_are_added_reordered_reset_and_removed_one_undo_step_each() {
        let (mut state, id) = state();
        state.add_layer_effect(id, "fx/a");
        state.add_layer_effect(id, "fx/b");
        let packages = |state: &EditorState| layer_effects(state, id).iter().map(|effect| effect.package.clone()).collect::<Vec<_>>();
        assert_eq!(packages(&state), ["fx/a", "fx/b"]);
        state.move_layer_effect(id, 1, true);
        assert_eq!(packages(&state), ["fx/b", "fx/a"]);
        state.move_layer_effect(id, 0, true);
        assert_eq!(packages(&state), ["fx/b", "fx/a"], "the first cannot go up");
        state.undo();
        assert_eq!(packages(&state), ["fx/a", "fx/b"], "one undo step undoes the move");
        assert_eq!(moved_effect(layer_effects(&state, id), 1, false), None, "the last cannot go down");
    }

    #[test]
    fn a_layer_effect_parameter_takes_a_keyframe_at_the_playhead_counted_from_the_layer() {
        let (mut state, id) = state();
        state.add_layer_effect(id, "fx/a");
        // The layer starts at 1 s; the playhead at 2 s is 1 s into it.
        state.set_playhead(Time::from_ticks(2 * engine::TICKS_PER_SECOND));
        let one = Time::from_ticks(engine::TICKS_PER_SECOND);
        state.toggle_layer_effect_keyframe(id, 0, "amount", 0.25);
        let keys = layer_effects(&state, id)[0].keyframes["amount"].clone();
        assert_eq!((keys.len(), keys[0].at, keys[0].value), (1, one, 0.25));
        // A value shown there moves that keyframe instead of the plain value.
        let mut params = serde_json::Map::new();
        params.insert("amount".to_owned(), serde_json::json!(0.75));
        params.insert("other".to_owned(), serde_json::json!(3));
        state.live_layer_effect_params(id, 0, params);
        state.commit_live();
        let effect = layer_effects(&state, id)[0].clone();
        assert_eq!(effect.keyframes["amount"][0].value, 0.75);
        assert_eq!(effect.params.get("other"), Some(&serde_json::json!(3)), "a parameter without keyframes takes the value");
        assert!(!effect.params.contains_key("amount"), "a keyed parameter keeps no plain value");
        assert_eq!(state.layer_effect_params_shown(id, 0).unwrap()["amount"], serde_json::json!(0.75));
        // The diamond again takes the keyframe away.
        state.toggle_layer_effect_keyframe(id, 0, "amount", 0.75);
        assert!(layer_effects(&state, id)[0].keyframes.is_empty());
        state.reset_layer_effect(id, 0);
        assert!(layer_effects(&state, id)[0].params.is_empty());
    }

    #[test]
    fn a_keyed_value_outside_the_layer_is_refused() {
        let effect = engine::Effect { package: "fx".to_owned(), params: Default::default(), keyframes: [("amount".to_owned(), vec![engine::Keyframe { at: Time::ZERO, value: 1.0, easing: Default::default() }])].into_iter().collect(), region: None };
        let mut params = serde_json::Map::new();
        params.insert("amount".to_owned(), serde_json::json!(2.0));
        let ten = Time::from_ticks(10 * engine::TICKS_PER_SECOND);
        assert!(effect_with_params_at(&effect, params, ten, Time::from_ticks(1), ten).is_none());
    }

    fn close(a: [f64; 2], b: [f64; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9
    }

    #[test]
    fn a_frame_drag_moves_the_position_in_the_axes_of_its_parent() {
        let unit = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        assert!(close(moved_position([0.5, 0.5], &unit, [0.1, -0.2]).unwrap(), [0.6, 0.3]));
        // A parent half as wide on the output: the same drag is twice as far in its own parts.
        let half = [[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]];
        assert!(close(moved_position([0.5, 0.5], &half, [0.1, 0.0]).unwrap(), [0.7, 0.5]));
    }

    #[test]
    fn a_corner_grip_scales_by_the_distance_from_the_centre() {
        assert!((scaled_by_grip(1.0, [0.0, 0.0], [10.0, 0.0], [20.0, 0.0]) - 2.0).abs() < 1e-9);
        assert!((scaled_by_grip(2.0, [0.0, 0.0], [10.0, 10.0], [5.0, 5.0]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_turn_handle_turns_clockwise_with_y_down() {
        let turned = turned_by_handle(10.0, [0.0, 0.0], [0.0, -10.0], [10.0, 0.0]);
        assert!((turned - 100.0).abs() < 1e-9, "{turned}");
        let back = turned_by_handle(0.0, [0.0, 0.0], [-10.0, 0.1], [-10.0, -0.1]);
        assert!(back.abs() < 2.0, "no jump across the back: {back}");
    }

    #[test]
    fn a_drag_inside_the_frame_pans_in_the_axes_of_the_frame() {
        // A frame of half the output turned a quarter clockwise: its top side runs down.
        let frame = [[0.75, 0.25], [0.75, 0.75], [0.25, 0.75], [0.25, 0.25]];
        let pan = panned([0.5, 0.5], &frame, [0.0, 0.25]).unwrap();
        assert!(close(pan, [1.0, 0.5]), "down the output is along the top side: {pan:?}");
    }

    #[test]
    fn the_wheel_zooms_the_content_by_steps() {
        assert!((wheel_zoomed(1.0, 1.0) - WHEEL_ZOOM_STEP).abs() < 1e-12);
        assert!((wheel_zoomed(1.0, -2.0) - 1.0 / (WHEEL_ZOOM_STEP * WHEEL_ZOOM_STEP)).abs() < 1e-12);
    }
}

/// A layer edit as the editor runs it (one undo step).
pub(crate) type LayerCommand = Box<dyn FnOnce(&LayerProject) -> Result<LayerProject, LayerError>>;

/// `error` of a clip edit run on the layers ([`edit::change_clip_flat`]) naming the clip `key` of
/// the view: the flat edit ran on a one-track project (track 0, its clips counted on that row), so
/// the clip and the track it names become those of the row on screen.
pub(crate) fn on_view_row(error: LayerError, key: ClipKey) -> LayerError {
    match error {
        LayerError::Clip { layer, mut error } => {
            name_view_row(&mut error, key);
            LayerError::Clip { layer, error }
        }
        LayerError::AudioClip { track, mut error } => {
            name_view_row(&mut error, key);
            LayerError::AudioClip { track, error }
        }
        error => error,
    }
}

fn name_view_row(error: &mut engine::EditError, view: ClipKey) {
    use engine::EditError::*;
    match error {
        TrackNotFound { track } | TransitionNotFound { track, .. } | NoRoom { track } | Overlap { track, .. } | TrackLocked { track } => *track = view.track,
        ClipNotFound { key }
        | EffectNotFound { key, .. }
        | TimeOverflow { key }
        | TransitionOnEdge { key, .. }
        | BeforeSourceStart { key, .. }
        | SplitOutsideClip { key, .. }
        | SplitInsideFade { key, .. }
        | SplitInsideTransition { key, .. }
        | SplitInsideHold { key, .. }
        | SpeedOverlap { key, .. }
        | SpeedOfImage { key }
        | RampedClip { key }
        | FreezeOfStill { key }
        | FreezeLength { key, .. }
        | ReverseOfStill { key }
        | KeyframeOutsideClip { key, .. }
        | KeyframeNotFound { key, .. }
        | NoPlacement { key }
        | NotText { key }
        | NotCensor { key }
        | NotFollowing { key }
        | BakePerspective { key }
        | NotLocked { key }
        | NotImage { key }
        | AudioFilterParams { key, .. } => *key = view,
        TrackKindMismatch { .. } | MarkerNotFound { .. } | MotionTrackNotFound { .. } | TrackRunStale { .. } | KenBurnsStrength { .. } | Invalid(_) | Layer(_) => {}
    }
}
