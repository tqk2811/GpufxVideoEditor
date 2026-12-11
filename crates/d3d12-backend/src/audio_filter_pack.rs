//! The one strict reader of the audio filter packs installed on a machine, for the editor and for
//! an export alike.
//!
//! A pack is a folder `<root>/packages/audio-filter/<id lower-cased>/` (or a zip of the same files):
//!
//! ```text
//! manifest.json   {"format":1,"type":"audio-filter","id","name","version",
//!                  "license":{"spdx","files"},"items":[{"id","name","pitch"?,"chain":[...]}],
//!                  "collection"?,"collection_name"?,"description"?,"category"?,"tags"?}
//! LICENSE.txt     the files license.files names
//! i18n/<code>.json  the translated names (see the editor's pack translations)
//! wasm/<name>.wasm  the WASM plugins the `wasm` stages name (see [`engine::audio_wasm`])
//! ```
//!
//! Reading a pack loads each module a `wasm` stage names (compiled once per process) and checks the
//! stage's `params` against what the module declares; a module that is missing, too large or
//! breaks the ABI refuses the pack.
//!
//! An item is a [`engine::FilterChain`]: `pitch` in semitones (-12 to 12, 0 when absent) and
//! `chain`, the stages in their order (see [`engine::FilterStage`] for each kind and its ranges), at
//! most [`engine::MAX_FILTER_STAGES`]. An item may carry its own `description`, `category` and
//! `tags`, which only the libraries read. A clip names an item as `"<pack id>/<item id>"`, the pack
//! id lower-cased.
//!
//! A pack is taken whole or not at all: any field the format does not allow, a value out of its
//! range, an id that is not the folder name, and the pack is refused. Only an accepted pack takes
//! its id, so a refused pack in an earlier root lets a pack of the same id in a later root be used,
//! the same in the editor and in an export.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine::{check_controls, check_filter_chain, load_wasm_module, FilterChain, AudioFilters, FilterStage, WasmPlugin, WasmSlot, AUDIO_FILTER_SEPARATOR, MAX_WASM_MODULE_BYTES};
use serde::Deserialize;

use crate::clip_animation_pack::{ManifestProblem, PackLicense, PackReadProblem};
use crate::paths::{is_safe_id, is_safe_pack_file};

/// What the `type` of an audio filter pack says, and the folder under `packages` it goes to.
pub const AUDIO_FILTER_FOLDER: &str = "audio-filter";
/// The format of a manifest this build reads.
pub const AUDIO_FILTER_FORMAT: u32 = 1;
/// The most items a manifest may list.
pub const MAX_AUDIO_FILTER_ITEMS: usize = 4096;

/// Whether `kind` is the type of an audio filter pack.
pub fn is_audio_filter_type(kind: &str) -> bool {
    kind == AUDIO_FILTER_FOLDER
}

/// What `manifest.json` of a pack holds.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioFilterManifest {
    pub format: u32,
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub license: PackLicense,
    pub items: Vec<AudioFilterItem>,
    /// The set the pack was cut from (each content pack holds one item) and its English name, read
    /// by the libraries; the description, category and tags are what the scripts copy from it.
    #[serde(default)]
    pub collection: Option<String>,
    #[serde(default)]
    pub collection_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// One audio filter of a pack.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioFilterItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Semitones added to the clip's pitch shift.
    #[serde(default)]
    pub pitch: f64,
    /// The stages, in the order they run.
    pub chain: Vec<FilterStage>,
}

impl AudioFilterManifest {
    /// The same manifest without the plugins loaded into its `wasm` stages, as it is parsed.
    pub fn without_plugins(&self) -> Self {
        let mut manifest = self.clone();
        for stage in manifest.items.iter_mut().flat_map(|item| item.chain.iter_mut()) {
            if let FilterStage::Wasm { plugin, .. } = stage {
                *plugin = WasmSlot::default();
            }
        }
        manifest
    }
}

/// The path of module `name` in a pack.
pub fn wasm_module_path(name: &str) -> String {
    format!("wasm/{name}")
}

/// Loads the module of every `wasm` stage of `manifest` from `folder`.
fn load_plugins(folder: &Path, manifest: &mut AudioFilterManifest) -> Result<(), String> {
    let pack_id = manifest.id.clone();
    for item in &mut manifest.items {
        let mut control_ids = HashSet::new();
        for stage in &mut item.chain {
            let FilterStage::Wasm { module, params, controls, plugin } = stage else { continue };
            let file = wasm_module_path(module);
            let problem = |message: String| format!("the item \"{}\": the module \"{file}\": {message}", item.id);
            if !is_safe_pack_file(&pack_id, &file) {
                return Err(problem("not a plain path inside the pack".to_owned()));
            }
            let path = folder.join(&file);
            let size = std::fs::metadata(&path).map_err(|e| problem(format!("cannot be read ({e})")))?.len();
            if size > MAX_WASM_MODULE_BYTES as u64 {
                return Err(problem(format!("{size} bytes, more than the {MAX_WASM_MODULE_BYTES} allowed")));
            }
            let bytes = std::fs::read(&path).map_err(|e| problem(format!("cannot be read ({e})")))?;
            let loaded = load_wasm_module(&bytes).map_err(problem)?;
            check_controls(&loaded, controls).map_err(problem)?;
            if let Some(control) = controls.iter().find(|control| !control_ids.insert(control.id.clone())) {
                return Err(problem(format!("the parameter \"{}\" is declared by another wasm stage of the item too", control.id)));
            }
            let values = loaded.resolve(params).map_err(problem)?;
            *plugin = WasmSlot(Some(Arc::new(WasmPlugin { name: format!("{pack_id}/{file}"), module: loaded, values })));
        }
    }
    Ok(())
}

impl AudioFilterItem {
    /// What the engine runs for the item.
    pub fn voice_chain(&self) -> FilterChain {
        FilterChain { pitch: self.pitch, stages: self.chain.clone() }
    }
}

/// Parses `manifest.json`, with or without a byte order mark. The fields are exactly those of the
/// format.
pub fn parse_audio_filter_manifest(bytes: &[u8]) -> Result<AudioFilterManifest, ManifestProblem> {
    serde_json::from_slice(crate::strip_bom(bytes)).map_err(|e| ManifestProblem::BadManifest(e.to_string()))
}

/// Checks what a manifest says, apart from its files: the type, format, id, names, licence and
/// every item with its chain. The installer makes the same check, so a pack that installs reads.
pub fn check_audio_filter_fields(manifest: &AudioFilterManifest) -> Result<(), ManifestProblem> {
    let bad = |message: String| Err(ManifestProblem::BadManifest(message));
    if !is_audio_filter_type(&manifest.kind) {
        return Err(ManifestProblem::UnknownType(manifest.kind.clone()));
    }
    if manifest.format != AUDIO_FILTER_FORMAT {
        return bad(format!("format {} is not supported", manifest.format));
    }
    if !is_safe_id(&manifest.id) {
        return Err(ManifestProblem::BadId(manifest.id.clone()));
    }
    if manifest.name.trim().is_empty() || manifest.version.trim().is_empty() || manifest.license.spdx.trim().is_empty() {
        return bad("name, version and license.spdx must not be empty".to_owned());
    }
    if manifest.license.files.is_empty() {
        return bad("license.files is empty".to_owned());
    }
    if manifest.items.is_empty() {
        return bad("items is empty".to_owned());
    }
    if manifest.items.len() > MAX_AUDIO_FILTER_ITEMS {
        return bad(format!("items lists {} effects, more than the {MAX_AUDIO_FILTER_ITEMS} allowed", manifest.items.len()));
    }
    let mut ids = HashSet::new();
    for item in &manifest.items {
        if !is_safe_id(&item.id) || item.id.contains(AUDIO_FILTER_SEPARATOR) {
            return bad(format!("the item id \"{}\" is not a safe id", item.id));
        }
        if item.name.trim().is_empty() {
            return bad(format!("the item \"{}\" has an empty name", item.id));
        }
        if !ids.insert(item.id.to_lowercase()) {
            return bad(format!("the item id \"{}\" is used twice", item.id));
        }
        check_filter_chain(&item.voice_chain()).map_err(|message| ManifestProblem::BadManifest(format!("the item \"{}\": {message}", item.id)))?;
    }
    Ok(())
}

/// Reads and checks the pack in `folder`: its manifest, that its licence files are there, and its
/// WASM plugins.
pub fn read_audio_filter_pack(folder: &Path) -> Result<AudioFilterManifest, String> {
    let bytes = std::fs::read(folder.join("manifest.json")).map_err(|e| format!("its manifest cannot be read ({e})"))?;
    let mut manifest = parse_audio_filter_manifest(&bytes).map_err(|e| e.to_string())?;
    check_audio_filter_fields(&manifest).map_err(|e| e.to_string())?;
    for file in &manifest.license.files {
        if !is_safe_pack_file(&manifest.id, file) {
            return Err(format!("the licence file name \"{file}\" is not a plain path inside the pack"));
        }
        if !folder.join(file).is_file() {
            return Err(format!("the licence file \"{file}\" is missing"));
        }
    }
    load_plugins(folder, &mut manifest)?;
    Ok(manifest)
}

/// Every accepted pack under the roots, and every pack refused.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioFilterScan {
    /// The manifests in the order they were read; the `id` of each is the folder name, any case.
    pub packs: Vec<AudioFilterManifest>,
    /// The folder of each pack of `packs`, in the same order.
    pub folders: Vec<PathBuf>,
    pub problems: Vec<PackReadProblem>,
}

/// Reads the packs under every root. A pack in an earlier root hides one of the same id in a later
/// one, but only when it is accepted; a pack turned off in the package manager is skipped.
pub fn scan_audio_filter_folders(roots: &[PathBuf]) -> AudioFilterScan {
    let mut scan = AudioFilterScan::default();
    let mut taken: HashSet<String> = HashSet::new();
    let disabled = crate::paths::read_disabled_packs(roots);
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root.join("packages").join(AUDIO_FILTER_FOLDER)) else { continue };
        let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
        folders.sort();
        for folder in folders {
            let label = folder.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            if label.starts_with('.') {
                continue;
            }
            let id = label.to_ascii_lowercase();
            if taken.contains(&id) || disabled.contains(&crate::paths::pack_key(&format!("{AUDIO_FILTER_FOLDER}/{label}"))) {
                continue;
            }
            match read_audio_filter_pack(&folder).and_then(|manifest| {
                if manifest.id.eq_ignore_ascii_case(&label) {
                    Ok(manifest)
                } else {
                    Err(format!("its manifest does not match the folder ({})", manifest.id))
                }
            }) {
                Ok(manifest) => {
                    taken.insert(id);
                    scan.packs.push(manifest);
                    scan.folders.push(folder);
                }
                Err(message) => scan.problems.push(PackReadProblem { pack: label, message }),
            }
        }
    }
    scan
}

/// What a clip stores to name `item` of the pack `pack_id`.
pub fn audio_filter_reference(pack_id: &str, item_id: &str) -> String {
    format!("{}{AUDIO_FILTER_SEPARATOR}{item_id}", pack_id.to_ascii_lowercase())
}

/// The chains of the accepted packs under every root, for [`engine::set_audio_filters`].
pub fn audio_filters_of(packs: &[AudioFilterManifest]) -> AudioFilters {
    AudioFilters::new(packs.iter().flat_map(|manifest| manifest.items.iter().map(|item| (audio_filter_reference(&manifest.id, &item.id), item.voice_chain()))))
}

/// The audio filters of the packs under every root, for a process that renders without the editor.
pub fn read_audio_filters(roots: &[PathBuf]) -> AudioFilters {
    audio_filters_of(&scan_audio_filter_folders(roots).packs)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const ITEM: &str = r#"{"id":"inner-voice","name":"Inner Voice","pitch":-0.5,"chain":[{"kind":"high_pass","hz":160},{"kind":"low_pass","hz":5500,"q":0.7},{"kind":"reverb","room_size":0.3,"damping":0.6,"wet":0.3,"dry":0.9,"pre_delay_ms":6,"width":0.2},{"kind":"stereo","width":0}]}"#;

    pub(crate) fn manifest_json(id: &str, item: &str) -> String {
        format!(r#"{{"format":1,"type":"audio-filter","id":"{id}","name":"Mind","version":"0.1.0","license":{{"spdx":"MIT","files":["LICENSE.txt"]}},"items":[{item}],"collection":"avs-filter-mind","collection_name":"Voice: Mind"}}"#)
    }

    fn write(root: &Path, folder: &str, text: &str) {
        let dir = root.join("packages").join(AUDIO_FILTER_FOLDER).join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), text).unwrap();
        std::fs::write(dir.join("LICENSE.txt"), "MIT").unwrap();
    }

    fn check(text: &str) -> Result<(), ManifestProblem> {
        check_audio_filter_fields(&parse_audio_filter_manifest(text.as_bytes())?)
    }

    #[test]
    fn a_good_manifest_is_read_and_its_item_is_a_chain() {
        let manifest = parse_audio_filter_manifest(manifest_json("Mind", ITEM).as_bytes()).unwrap();
        check_audio_filter_fields(&manifest).unwrap();
        let chain = manifest.items[0].voice_chain();
        assert_eq!((chain.pitch, chain.stages.len()), (-0.5, 4));
        assert_eq!(audio_filter_reference(&manifest.id, &manifest.items[0].id), "mind/inner-voice");
        // A byte order mark is allowed.
        assert!(parse_audio_filter_manifest(format!("\u{feff}{}", manifest_json("Mind", ITEM)).as_bytes()).is_ok());
    }

    #[test]
    fn a_manifest_that_is_not_exactly_the_format_is_refused() {
        let good = manifest_json("mind", ITEM);
        for (name, text) in [
            ("an unknown top field", good.replacen(r#""format":1"#, r#""format":1,"extra":1"#, 1)),
            ("an unknown item field", good.replace(r#""pitch":-0.5"#, r#""pitch":-0.5,"speed":1"#)),
            ("an unknown stage field", good.replace(r#""hz":160"#, r#""hz":160,"slope":24"#)),
            ("an unknown stage kind", good.replace(r#""kind":"high_pass""#, r#""kind":"phaser""#)),
            ("another type", good.replace(r#""type":"audio-filter""#, r#""type":"clip-animation""#)),
            ("format 2", good.replace(r#""format":1"#, r#""format":2"#)),
            ("an unsafe id", manifest_json("../mind", ITEM)),
            ("no items", good.replace(&format!("[{ITEM}]"), "[]")),
            ("a pitch beyond an octave", good.replace(r#""pitch":-0.5"#, r#""pitch":-13"#)),
            ("a cutoff below hearing", good.replace(r#""hz":160"#, r#""hz":5"#)),
            ("a room size above 1", good.replace(r#""room_size":0.3"#, r#""room_size":1.2"#)),
            ("a negative wet level", good.replace(r#""wet":0.3"#, r#""wet":-0.1"#)),
            ("an empty name", good.replace(r#""name":"Inner Voice""#, r#""name":" ""#)),
            ("an item id with a slash", good.replace(r#""id":"inner-voice""#, r#""id":"a/b""#)),
            ("no licence file", good.replace(r#""files":["LICENSE.txt"]"#, r#""files":[]"#)),
            ("an item twice", good.replace(&format!("[{ITEM}]"), &format!("[{ITEM},{}]", ITEM.replace("Inner Voice", "Again")))),
            ("too many stages", good.replace(r#""chain":["#, &format!(r#""chain":[{}"#, r#"{"kind":"gain","db":0},"#.repeat(engine::MAX_FILTER_STAGES)))),
        ] {
            assert!(check(&text).is_err(), "{name} was accepted");
        }
        assert!(check(&good).is_ok());
    }

    #[test]
    fn a_licence_file_name_that_leaves_the_pack_is_refused() {
        let dir = std::env::temp_dir().join(format!("gpufx-audio-filter-licence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x"), "outside").unwrap();
        let pack = dir.join("mind");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join("LICENSE.txt"), "MIT").unwrap();
        for name in ["../x", "/x", "C:/x", "a\\..\\x", "./x", "a//x", "bad|name"] {
            let text = manifest_json("mind", ITEM).replace(r#""files":["LICENSE.txt"]"#, &format!(r#""files":["{}"]"#, name.replace('\\', "\\\\")));
            std::fs::write(pack.join("manifest.json"), text).unwrap();
            assert!(read_audio_filter_pack(&pack).is_err(), "{name} was accepted");
        }
        std::fs::write(pack.join("manifest.json"), manifest_json("mind", ITEM)).unwrap();
        assert!(read_audio_filter_pack(&pack).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_first_accepted_pack_wins_and_a_broken_or_disabled_pack_is_left_out() {
        let dir = std::env::temp_dir().join(format!("gpufx-audio-filter-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("a"), dir.join("b"));
        // Root a: "mind" is broken, so root b's "mind" is used; "Fx" hides b's "fx".
        write(&a, "mind", &manifest_json("mind", &ITEM.replace(r#""hz":160"#, r#""hz":1"#)));
        write(&a, "Fx", &manifest_json("Fx", &ITEM.replace("inner-voice", "phone")));
        write(&b, "mind", &manifest_json("mind", ITEM));
        write(&b, "fx", &manifest_json("fx", &ITEM.replace("inner-voice", "radio")));
        write(&b, "elsewhere", &manifest_json("mismatch", ITEM));
        write(&b, "off", &manifest_json("off", ITEM));
        std::fs::write(b.join("packages").join(crate::paths::DISABLED_PACKS_FILE), r#"["audio-filter/off"]"#).unwrap();
        let roots = [a.clone(), b.clone()];
        let scan = scan_audio_filter_folders(&roots);
        assert_eq!(scan.problems.iter().map(|problem| problem.pack.as_str()).collect::<Vec<_>>(), vec!["mind", "elsewhere"]);
        let effects = read_audio_filters(&roots);
        assert!(effects.get("mind/inner-voice").is_some() && effects.get("fx/phone").is_some());
        assert!(effects.get("fx/radio").is_none() && effects.get("off/inner-voice").is_none());
        assert_eq!(effects.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pack_whose_wasm_module_is_missing_or_broken_is_refused() {
        let dir = std::env::temp_dir().join(format!("gpufx-audio-filter-wasm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let item = r#"{"id":"shock","name":"Shock","chain":[{"kind":"wasm","module":"shock.wasm"}]}"#;
        write(&dir, "shock", &manifest_json("shock", item));
        let folder = dir.join("packages").join(AUDIO_FILTER_FOLDER).join("shock");
        assert!(read_audio_filter_pack(&folder).unwrap_err().contains("wasm/shock.wasm"));
        std::fs::create_dir_all(folder.join("wasm")).unwrap();
        std::fs::write(folder.join("wasm/shock.wasm"), b"\0asm\x01\0\0\0").unwrap();
        assert!(read_audio_filter_pack(&folder).unwrap_err().contains("does not export"), "an empty module");
        assert!(read_audio_filters(&[dir.clone()]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
