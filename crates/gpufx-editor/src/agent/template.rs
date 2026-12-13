//! The template tools of an agent: `template_list` and `template_apply` (see
//! `docs/plans/spec-template-vi.md`, "MCP"). A template is made into a project the way the template
//! dialog makes it ([`crate::template_apply`]): media cut hard to the slot from the start of the
//! file, a short video holding its last frame, a picture filling the slot's box.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use engine::SlotKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::protocol::{AgentError, AgentRequest};
use super::run::{replaceable, AgentHost};
use crate::package_manager::{InstalledPack, PackTab};
use crate::template_apply::{apply, load_template, preset_fills, probe_choice, slots_of, LoadedTemplate, SlotFill, SlotInfo};

/// What an agent gives one slot: a file for a media slot, a text for a text slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotGiven {
    /// The slot's index, as template_list gives it.
    pub index: u32,
    /// A video, picture or sound file for a video, image, media or audio slot.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// The text of a text slot.
    #[serde(default)]
    pub text: Option<String>,
}

/// What `template_save` makes a slot: a layer of one clip (`{layer}`, a picture or text slot whose
/// box is the layer's frame) or a sound clip (`{audio_track, clip}`, an audio slot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotMark {
    /// The id of the layer.
    #[serde(default)]
    pub layer: Option<u64>,
    /// The sound track of the clip, from 0.
    #[serde(default)]
    pub audio_track: Option<usize>,
    /// The clip on that sound track, from 0.
    #[serde(default)]
    pub clip: Option<usize>,
    /// The slot's number; clips of one number share one media. By default the number the Save as
    /// template dialog offers (one per file).
    #[serde(default)]
    pub index: Option<u32>,
    /// The slot's English label.
    #[serde(default)]
    pub label: Option<String>,
}

/// What a template tool read from disk, before the editor's state is at hand.
#[derive(Debug)]
pub enum Read {
    List(Vec<(InstalledPack, Result<LoadedTemplate, String>)>),
    Apply(Result<Filled, AgentError>),
}

/// A template with the fills an agent gave it.
#[derive(Debug)]
pub struct Filled {
    template: LoadedTemplate,
    slots: Vec<SlotInfo>,
    fills: BTreeMap<u32, SlotFill>,
    /// `{index, code, message}` of each slot given something it cannot take; it keeps its fill.
    errors: Vec<Value>,
}

/// The installed templates, as the package manager lists them, the one in use of each key.
fn installed(package_roots: &[PathBuf]) -> Vec<InstalledPack> {
    let user_root = crate::project_file::user_package_root();
    crate::package_manager::list_installed(package_roots, user_root.as_deref()).into_iter().filter(|pack| pack.tab == PackTab::Template && !pack.shadowed).collect()
}

/// Reads what `request` needs: every template, or the one to apply and the files given to it.
pub fn read(request: &AgentRequest, package_roots: &[PathBuf]) -> Read {
    match request {
        AgentRequest::TemplateApply { id, slots, .. } => Read::Apply(read_apply(id, slots, package_roots)),
        _ => Read::List(installed(package_roots).into_iter().map(|pack| {
            let loaded = match &pack.problem {
                Some(problem) => Err(problem.clone()),
                None => load_template(&pack.path),
            };
            (pack, loaded)
        }).collect()),
    }
}

fn kind_name(kind: SlotKind) -> &'static str {
    match kind {
        SlotKind::Video => "video",
        SlotKind::Image => "image",
        SlotKind::Media => "media",
        SlotKind::Audio => "audio",
        SlotKind::Text => "text",
    }
}

fn slot_error(index: u32, code: &str, message: impl Into<String>) -> Value {
    json!({"index": index, "code": code, "message": message.into()})
}

fn read_apply(id: &str, given: &[SlotGiven], package_roots: &[PathBuf]) -> Result<Filled, AgentError> {
    let pack = installed(package_roots).into_iter().find(|pack| pack.id.eq_ignore_ascii_case(id)).ok_or_else(|| AgentError::new("not_found", format!("no installed template has the id {id}; template_list gives the ids")))?;
    if !pack.enabled {
        return Err(AgentError::new("template_disabled", format!("the template {id} is turned off")));
    }
    if let Some(problem) = &pack.problem {
        return Err(AgentError::new("invalid_template", problem.clone()));
    }
    let template = load_template(&pack.path).map_err(|message| AgentError::new("invalid_template", message))?;
    let slots = slots_of(&template.project);
    let mut fills = preset_fills(&slots);
    let mut errors = Vec::new();
    for slot in given {
        match fill_of(&slots, slot) {
            Ok(fill) => {
                fills.insert(slot.index, fill);
            }
            Err(error) => errors.push(error),
        }
    }
    Ok(Filled { template, slots, fills, errors })
}

/// The fill `given` makes for its slot, or why the slot cannot take it.
fn fill_of(slots: &[SlotInfo], given: &SlotGiven) -> Result<SlotFill, Value> {
    let index = given.index;
    let slot = slots.iter().find(|slot| slot.slot.index == index).ok_or_else(|| slot_error(index, "no_slot", format!("the template has no slot {index}")))?;
    let kind = slot.slot.kind;
    match (&given.path, &given.text) {
        (Some(_), Some(_)) | (None, None) => Err(slot_error(index, "invalid_params", "give exactly one of path and text")),
        (None, Some(text)) if kind == SlotKind::Text => Ok(SlotFill::Text(text.clone())),
        (None, Some(_)) => Err(slot_error(index, "wrong_kind", format!("slot {index} is a {} slot: give it a path, not a text", kind_name(kind)))),
        (Some(_), None) if kind == SlotKind::Text => Err(slot_error(index, "wrong_kind", format!("slot {index} is a text slot: give it a text, not a path"))),
        (Some(path), None) => {
            let file = std::path::absolute(path).map_err(|e| slot_error(index, "invalid_path", e.to_string()))?;
            if !file.is_file() {
                return Err(slot_error(index, "source_not_found", format!("{} does not exist", file.display())));
            }
            let choice = probe_choice(&file).map_err(|message| slot_error(index, "invalid_source", message))?;
            if !choice.facts.fits(kind) {
                return Err(slot_error(index, "wrong_kind", format!("{} does not fit slot {index}, a {} slot", file.display(), kind_name(kind))));
            }
            Ok(SlotFill::Media(choice))
        }
    }
}

/// Answers a template tool with what [`read`] gave.
pub fn execute<H: AgentHost>(host: &mut H, request: &AgentRequest, read: Option<Read>) -> Result<Value, AgentError> {
    match (request, read) {
        (AgentRequest::TemplateList, Some(Read::List(templates))) => Ok(list(&templates, host.state().language().code())),
        (AgentRequest::TemplateApply { expected_revision, discard_changes, .. }, Some(Read::Apply(filled))) => {
            replaceable(host, *discard_changes)?;
            let state = host.state();
            if let Some(expected) = *expected_revision {
                if state.revision() != expected {
                    return Err(AgentError::stale(state.revision(), expected));
                }
            }
            let filled = filled?;
            let answer = applied(&filled, state.language().code());
            state.replace_project(apply(&filled.template.project, &filled.fills), None);
            state.release_project_lock();
            // A project made from a template has no file yet: it is unsaved, as File > New from template leaves it.
            state.mark_unsaved();
            host.project_replaced();
            Ok(answer)
        }
        _ => Err(AgentError::new("internal", "the template was not read")),
    }
}

/// A `template_save` on its way: the pack is written off the UI thread (after the user picked
/// where, when the agent gave no `out`), and [`PendingTemplate::finish`] waits for it.
#[derive(Debug)]
pub struct PendingTemplate {
    outcome: std::sync::mpsc::Receiver<Result<crate::template_save::SaveOutcome, AgentError>>,
    /// How many slots the template has.
    slots: usize,
    errors: Vec<Value>,
    revision: u64,
}

impl PendingTemplate {
    /// Waits until the pack is written, or the save failed or was cancelled.
    pub fn finish(self) -> Result<Value, AgentError> {
        let outcome = self.outcome.recv().map_err(|_| AgentError::new("no_app", "the editor window closed before the template was saved"))??;
        let errors = self.errors;
        let mut warnings = Vec::new();
        if let Some(reason) = &outcome.cpu_preview {
            warnings.push(json!({"code": "cpu_preview", "message": format!("no graphics card could render the preview, so the CPU (WARP) did: {reason}")}));
        }
        Ok(json!({"id": outcome.manifest.id, "path": path_text(&outcome.out), "slots": self.slots, "installed": outcome.installed.is_some(), "errors": errors, "warnings": warnings, "revision": self.revision}))
    }
}

/// Where an agent's `out` goes: absolute, with the template extension, and refused with `exists`
/// when a file is there and `overwrite` is false.
pub fn template_out(out: &Path, overwrite: bool) -> Result<PathBuf, AgentError> {
    let out = crate::template_save::with_template_extension(std::path::absolute(out).map_err(|e| AgentError::new("invalid_path", e.to_string()))?);
    if out.is_dir() {
        return Err(AgentError::new("invalid_path", format!("{} is a folder", out.display())));
    }
    if out.exists() && !overwrite {
        return Err(AgentError::new("exists", format!("{} already exists; pass overwrite: true to replace it", out.display())));
    }
    Ok(out)
}

/// `template_save`: the open project made a template pack as File > Save as template does
/// ([`crate::template_save`]), written to `out` (or where the user picks in the window's Save
/// dialog, see [`AgentHost::save_template`]) and installed in the user's root unless `install` is
/// false. The answer comes once the pack is written.
pub fn save<H: AgentHost>(host: &mut H, request: &AgentRequest) -> Result<PendingTemplate, AgentError> {
    let AgentRequest::TemplateSave { name, description, tags, slots, out, overwrite, install, expected_revision } = request else {
        return Err(AgentError::new("internal", "not a template_save"));
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(AgentError::new("invalid_params", "name must not be empty"));
    }
    let user_root = if *install { Some(host.user_root().ok_or_else(|| AgentError::new("no_user_folder", "the user's package folder is unknown (LOCALAPPDATA is not set)"))?) } else { None };
    let paths = host.paths();
    let state = host.state();
    if let Some(expected) = *expected_revision {
        if state.revision() != expected {
            return Err(AgentError::stale(state.revision(), expected));
        }
    }
    let project = state.project().clone();
    let mut choices = crate::template_save::slot_choices(&project, |slot| slot.label_key.clone()).map_err(|message| AgentError::new("internal", message))?;
    let mut errors = Vec::new();
    if let Some(marks) = slots {
        choices.iter_mut().for_each(|choice| choice.marked = false);
        for mark in marks {
            let found = match (mark.layer, mark.audio_track, mark.clip) {
                (Some(layer), None, None) => choices.iter_mut().find(|choice| choice.layer == Some(engine::layer::LayerId(layer))),
                (None, Some(audio), Some(clip)) => choices.iter_mut().find(|choice| choice.layer.is_none() && choice.key.clip == clip && project.tracks.get(choice.key.track).is_some_and(|track| track.origin.0 == Some(engine::TrackRef::Audio(audio)))),
                _ => return Err(AgentError::new("invalid_params", "a slot is {layer} or {audio_track, clip}")),
            };
            let Some(choice) = found else {
                let (mut error, what) = match mark.layer {
                    Some(layer) => (json!({"layer": layer}), format!("layer {layer} cannot be a slot: it is not a layer of one media or text clip")),
                    None => (json!({"audio_track": mark.audio_track, "clip": mark.clip}), format!("clip {:?} of sound track {:?} cannot be a slot: no such clip", mark.clip, mark.audio_track)),
                };
                error["code"] = json!("not_slottable");
                error["message"] = json!(what);
                errors.push(error);
                continue;
            };
            choice.marked = true;
            if let Some(index) = mark.index {
                if index == 0 || index > engine::MAX_SLOT_INDEX {
                    return Err(AgentError::new("invalid_params", format!("a slot index is from 1 to {}", engine::MAX_SLOT_INDEX)));
                }
                choice.index = index;
            }
            if let Some(label) = &mark.label {
                choice.label = label.trim().to_owned();
            }
        }
    }
    // Clips of one number make one slot.
    let marked = choices.iter().filter(|choice| choice.marked).map(|choice| choice.index).collect::<std::collections::BTreeSet<_>>().len();
    if marked == 0 {
        return Err(AgentError::new("no_slots", "no clip is marked as a slot; give slots"));
    }
    let revision = state.revision();
    let info = crate::template_save::TemplateInfo { name: name.to_owned(), description: description.clone().unwrap_or_default(), tags: crate::template_save::parse_tags(&tags.join(",")) };
    let out = out.as_deref().map(|out| template_out(out, *overwrite)).transpose()?;
    // `out` is filled in by the host once it is known.
    let request = crate::template_save::SaveRequest { project, paths, info, choices, out: PathBuf::new(), user_root, work: std::env::temp_dir().join("gpufx-template-save"), preview: true };
    let outcome = host.save_template(request, out)?;
    Ok(PendingTemplate { outcome, slots: marked, errors, revision })
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn slot_json(template: &LoadedTemplate, slot: &SlotInfo, code: &str) -> Value {
    let mut json = json!({
        "index": slot.slot.index,
        "kind": kind_name(slot.slot.kind),
        "label": template.label(&slot.slot, code),
        "duration": slot.duration,
        "spans": slot.spans.iter().map(|(start, end)| json!({"start": start, "end": end})).collect::<Vec<_>>(),
    });
    if slot.slot.kind == SlotKind::Audio {
        if let Some(SlotFill::Media(choice)) = &slot.preset {
            json["default_media"] = json!(path_text(&choice.path));
        }
    }
    json
}

fn list(templates: &[(InstalledPack, Result<LoadedTemplate, String>)], code: &str) -> Value {
    let items: Vec<Value> = templates
        .iter()
        .map(|(pack, loaded)| match loaded {
            Ok(template) => {
                let manifest = &template.manifest;
                let localized = template.translations.pack();
                json!({
                    "id": pack.id,
                    "name": template.name(code),
                    "description": manifest.description.as_deref().map(|english| localized.description(code, english).to_owned()),
                    "tags": manifest.tags,
                    "aspect": manifest.aspect,
                    "duration_ms": manifest.duration_ms,
                    "enabled": pack.enabled,
                    "slots": slots_of(&template.project).iter().map(|slot| slot_json(template, slot, code)).collect::<Vec<_>>(),
                })
            }
            Err(problem) => json!({"id": pack.id, "name": pack.name, "enabled": pack.enabled, "problem": problem}),
        })
        .collect();
    json!({"templates": items})
}

fn applied(filled: &Filled, code: &str) -> Value {
    let slots: Vec<Value> = filled
        .slots
        .iter()
        .map(|slot| {
            let mut json = slot_json(&filled.template, slot, code);
            match filled.fills.get(&slot.slot.index) {
                Some(SlotFill::Media(choice)) => json["path"] = json!(path_text(&choice.path)),
                Some(SlotFill::Text(text)) => json["text"] = json!(text),
                None => {}
            }
            json
        })
        .collect();
    let empty: Vec<u32> = filled.slots.iter().filter(|slot| slot.slot.kind != SlotKind::Text && !filled.fills.contains_key(&slot.slot.index)).map(|slot| slot.slot.index).collect();
    json!({"template": filled.template.manifest.id, "slots": slots, "empty_slots": empty, "errors": filled.errors})
}
