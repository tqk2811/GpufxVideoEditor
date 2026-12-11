//! The package tools: install, remove, turn on or off a pack of the user, as the package manager
//! window does. An install runs the same checks as File > Import package (.zip).

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agent::{AgentError, AgentResult};
use crate::i18n::{Language, Message};
use crate::package_import::{install_package, ImportOutcome};
use crate::package_manager::{list_installed, set_enabled, InstalledPack, PackSource};

/// What a package tool asks of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageOp {
    /// Installs the zip at `file`; with `remove_after`, deletes `file` afterwards, installed or not.
    Install { file: PathBuf, remove_after: bool },
    Remove { key: String },
    SetEnabled { key: String, enabled: bool },
    /// Every installed pack, turned off or not.
    List,
}

/// Where the package tools act.
pub trait PackageHost {
    /// Every root packs are read from, the user's among them.
    fn roots(&self) -> &[PathBuf];
    /// Where packs are installed and removed.
    fn user_root(&self) -> Option<PathBuf>;
    /// Reads every library again after packs changed.
    fn reload(&mut self);
    /// Removes a pack of the user once nothing holds its files.
    fn uninstall(&mut self, pack: &InstalledPack) -> Result<(), String>;
}

fn no_user_root() -> AgentError {
    AgentError::new("no_user_folder", "the user's package folder is unknown (LOCALAPPDATA is not set)")
}

/// Runs `op` on `host`.
pub fn run(host: &mut dyn PackageHost, op: PackageOp) -> AgentResult {
    match op {
        PackageOp::Install { file, remove_after } => {
            let result = install(host, &file);
            if remove_after {
                let _ = std::fs::remove_file(&file);
            }
            result
        }
        PackageOp::Remove { key } => remove(host, &key),
        PackageOp::SetEnabled { key, enabled } => set_pack_enabled(host, &key, enabled),
        PackageOp::List => Ok(list(host)),
    }
}

fn install(host: &mut dyn PackageHost, file: &Path) -> AgentResult {
    let user_root = host.user_root().ok_or_else(no_user_root)?;
    let outcome = install_package(file, &user_root, false).map_err(|problem| AgentError::new("package_invalid", Language::ENGLISH.t(Message::PackageImportRefused(problem))))?;
    let (kind, id, name) = match outcome {
        ImportOutcome::AlreadyInstalled { name } => return Err(AgentError::new("package_exists", format!("a package {name} is installed already; remove it first with package_remove"))),
        ImportOutcome::Installed(pack) => ("gpufx", pack.package, pack.name),
        ImportOutcome::AudioInstalled(pack) => ("audio", pack.id, pack.name),
        ImportOutcome::StickerInstalled(pack) => ("sticker", pack.id, pack.name),
        ImportOutcome::ClipAnimationInstalled(pack) => ("clip_animation", pack.id, pack.name),
        ImportOutcome::TextStyleInstalled(pack) => ("text_style", pack.id, pack.name),
        ImportOutcome::SubtitleStyleInstalled(pack) => ("subtitle_style", pack.id, pack.name),
        ImportOutcome::AudioFilterInstalled(pack) => ("audio_filter", pack.id, pack.name),
        ImportOutcome::FontInstalled(pack) => ("font", pack.id, pack.name),
        ImportOutcome::TemplateInstalled(pack) => ("template", pack.id, pack.name),
    };
    host.reload();
    Ok(json!({ "installed": true, "type": kind, "id": id, "name": name }))
}

/// The packs of `key` in every root, the user's first.
fn packs_of(host: &dyn PackageHost, key: &str) -> Result<Vec<InstalledPack>, AgentError> {
    let wanted = d3d12_backend::pack_key(key);
    let user_root = host.user_root();
    let mut packs: Vec<InstalledPack> = list_installed(host.roots(), user_root.as_deref()).into_iter().filter(|pack| pack.key == wanted).collect();
    if packs.is_empty() {
        return Err(AgentError::new("not_found", format!("no installed pack has the key {key}; package_list gives the keys")));
    }
    packs.sort_by_key(|pack| pack.source != PackSource::User);
    Ok(packs)
}

fn list(host: &dyn PackageHost) -> Value {
    let user_root = host.user_root();
    let packs: Vec<Value> = list_installed(host.roots(), user_root.as_deref())
        .into_iter()
        .map(|pack| json!({ "key": pack.key, "name": pack.name, "version": pack.version, "tab": pack.tab.code(), "source": if pack.source == PackSource::User { "user" } else { "shipped" }, "enabled": pack.enabled, "shadowed": pack.shadowed, "problem": pack.problem }))
        .collect();
    json!({ "packs": packs })
}

fn read_only(key: &str) -> AgentError {
    AgentError::new("read_only", format!("the pack {key} came with the app and is read only; only packs the user installed can be changed"))
}

fn remove(host: &mut dyn PackageHost, key: &str) -> AgentResult {
    host.user_root().ok_or_else(no_user_root)?;
    let pack = packs_of(host, key)?.into_iter().next().expect("not empty");
    if !pack.removable() {
        return Err(read_only(key));
    }
    host.uninstall(&pack).map_err(|message| AgentError::new("remove_failed", message))?;
    host.reload();
    Ok(json!({ "removed": true, "key": pack.key, "name": pack.name }))
}

fn set_pack_enabled(host: &mut dyn PackageHost, key: &str, enabled: bool) -> AgentResult {
    let user_root = host.user_root().ok_or_else(no_user_root)?;
    let pack = packs_of(host, key)?.into_iter().next().expect("not empty");
    if pack.source != PackSource::User {
        return Err(read_only(key));
    }
    set_enabled(&user_root, &pack.key, enabled).map_err(|message| AgentError::new("write_failed", message))?;
    host.reload();
    Ok(json!({ "key": pack.key, "enabled": enabled }))
}

/// The answer of a package tool whose arguments were wrong.
pub fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::new("invalid_params", message)
}

/// Exactly one of the sources of `package_install`.
pub fn one_source(arguments: &Value) -> Result<(&'static str, String), AgentError> {
    let given: Vec<(&'static str, String)> = ["upload_id", "url", "path", "data_base64"].into_iter().filter_map(|field| arguments.get(field).and_then(Value::as_str).map(|value| (field, value.to_owned()))).collect();
    match given.len() {
        1 => Ok(given.into_iter().next().expect("one")),
        _ => Err(invalid("give exactly one of upload_id, url, path and data_base64")),
    }
}
