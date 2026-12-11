//! Installing an audio filter pack from a `.zip`. No window here.
//!
//! A zip with `"type": "audio-filter"` is unpacked once to
//! `<user root>/packages/audio-filter/<id lower-cased>/`. It holds no media: only the manifest,
//! whose items are the chains (see [`d3d12_backend::read_audio_filter_pack`] for the format), its
//! licence files, its language files and the WASM plugins its `wasm` stages name
//! (`wasm/<name>.wasm`, each checked and compiled before the pack is put in place). A clip names an item as `"<pack id>/<item id>"` (see
//! [`crate::audio_filter_library`]).
//!
//! As for the other pack types, this is one install module per type, sharing only the helpers of
//! [`crate::asset_install`].

use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use d3d12_backend::{ManifestProblem, AudioFilterManifest, AUDIO_FILTER_FOLDER};
use zip::ZipArchive;

use crate::asset_install::{check_entry_extensions, check_named_files, clean_leftovers, list_pack_folders, lock_installs, rename_with_retries, unpack_into_place, ExtractLimits, ListedPack, PackSummary, Unpacked, MAX_COMPRESSION_RATIO};
use crate::package_import::{entries_of, read_manifest, validate_entries, ImportOutcome, ImportProblem, Limits, MIB};

/// What the `type` of an audio filter pack says, and the folder it goes to.
pub const AUDIO_FILTER_TYPE: &str = AUDIO_FILTER_FOLDER;
/// A pack is a manifest, a few licence files, language files and WASM plugins of up to
/// [`engine::MAX_WASM_MODULE_BYTES`] each.
pub const AUDIO_FILTER_LIMITS: Limits = Limits { files: 256, total_bytes: 32 * MIB, file_bytes: engine::MAX_WASM_MODULE_BYTES as u64 };
const AUDIO_FILTER_EXTRACT: ExtractLimits = ExtractLimits { limits: AUDIO_FILTER_LIMITS, max_ratio: MAX_COMPRESSION_RATIO };

/// An audio filter pack that was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledAudioFilterPack {
    pub id: String,
    pub name: String,
    pub replaced: bool,
}

fn import_problem(problem: ManifestProblem) -> ImportProblem {
    match problem {
        ManifestProblem::UnknownType(kind) => ImportProblem::UnknownType(kind),
        ManifestProblem::BadId(id) => ImportProblem::BadId(id),
        ManifestProblem::BadManifest(message) => ImportProblem::BadManifest(message),
    }
}

/// Parses and checks `manifest.json` with the rules of the reader of installed packs, so a pack
/// that installs reads.
pub fn checked_audio_filter_manifest(bytes: &[u8]) -> Result<AudioFilterManifest, ImportProblem> {
    let manifest = d3d12_backend::parse_audio_filter_manifest(bytes).map_err(import_problem)?;
    d3d12_backend::check_audio_filter_fields(&manifest).map_err(import_problem)?;
    Ok(manifest)
}

/// The only files of an audio filter pack besides its documents: `wasm/<name>.wasm`.
fn is_wasm_file(name: &str) -> bool {
    name.strip_prefix("wasm/").is_some_and(engine::is_wasm_module_name)
}

/// The module files the `wasm` stages of `manifest` name.
fn wasm_files(manifest: &AudioFilterManifest) -> Vec<String> {
    manifest
        .items
        .iter()
        .flat_map(|item| item.chain.iter())
        .filter_map(|stage| match stage {
            engine::FilterStage::Wasm { module, .. } => Some(d3d12_backend::wasm_module_path(module)),
            _ => None,
        })
        .collect()
}

/// The audio filter packs installed under `root`, as the package manager lists them.
pub fn list_installed(root: &Path) -> Vec<ListedPack> {
    let mut listed = list_pack_folders(root, AUDIO_FILTER_TYPE, |bytes| {
        let manifest = checked_audio_filter_manifest(bytes)?;
        Ok(PackSummary { id: manifest.id, name: manifest.name, version: manifest.version, items: manifest.items.len() })
    });
    // The reader also wants the licence files; a pack it refuses is listed with the reason.
    for pack in &mut listed {
        if pack.read.is_ok() {
            if let Err(message) = d3d12_backend::read_audio_filter_pack(&pack.folder) {
                pack.read = Err(message);
            }
        }
    }
    listed
}

/// Checks the zip at `source` and installs it under `user_root`. An existing pack of the same id is
/// replaced only when `overwrite` allows it.
pub fn install_audio_filter_pack(source: &Path, user_root: &Path, overwrite: bool) -> Result<ImportOutcome, ImportProblem> {
    let packages = user_root.join("packages");
    fs::create_dir_all(&packages).map_err(|e| ImportProblem::WriteFailed(e.to_string()))?;
    // Held for the whole install, as for the other packs: the working folders are shared.
    let _lock = lock_installs(&packages).map_err(|e| ImportProblem::WriteFailed(format!("another install is running ({e})")))?;
    clean_leftovers(&packages);

    let file = File::open(source).map_err(|e| ImportProblem::Unreadable(e.to_string()))?;
    let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|e| ImportProblem::NotAZip(e.to_string()))?;
    let entries = entries_of(&mut zip, AUDIO_FILTER_LIMITS)?;
    validate_entries(&entries, AUDIO_FILTER_LIMITS)?;
    check_entry_extensions(&entries, is_wasm_file)?;
    let manifest = checked_audio_filter_manifest(&read_manifest(&mut zip)?)?;
    let modules = wasm_files(&manifest);
    check_named_files(&manifest.license.files, modules.iter().map(String::as_str), &entries, is_wasm_file, "a WASM module (wasm/<name>.wasm)")?;

    let id = manifest.id.to_ascii_lowercase();
    let check_unpacked = |temporary: &Path| {
        // Reading it loads and checks its plugins, so a module that breaks the ABI installs nothing.
        let unpacked = d3d12_backend::read_audio_filter_pack(temporary).map_err(ImportProblem::BadManifest)?;
        if unpacked.without_plugins() == manifest {
            Ok(())
        } else {
            Err(ImportProblem::BadManifest("it changed while the zip was being read".to_owned()))
        }
    };
    let unpacked = unpack_into_place(&mut zip, &entries, &packages, AUDIO_FILTER_TYPE, &id, &manifest.name, overwrite, AUDIO_FILTER_EXTRACT, &mut rename_with_retries, check_unpacked)?;
    Ok(match unpacked {
        Unpacked::AlreadyThere { name } => ImportOutcome::AlreadyInstalled { name },
        Unpacked::Done { replaced } => ImportOutcome::AudioFilterInstalled(InstalledAudioFilterPack { id, name: manifest.name, replaced }),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::package_import::install_zip;
    use crate::audio_filter_library::tests::{manifest_json, ITEM};
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use zip::write::SimpleFileOptions;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-audio-filter-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            writer.start_file(*name, SimpleFileOptions::default()).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn written(dir: &Path, bytes: &[u8]) -> PathBuf {
        let path = dir.join("input.zip");
        fs::write(&path, bytes).unwrap();
        path
    }

    fn pack(manifest: &str) -> Vec<u8> {
        zip_of(&[("manifest.json", manifest.as_bytes()), ("LICENSE.txt", b"MIT"), ("i18n/vi.json", r#"{"items":{"inner-voice":{"name":"Giọng trong đầu"}}}"#.as_bytes())])
    }

    #[test]
    fn a_pack_goes_through_install_zip_to_its_folder_and_is_listed() {
        let dir = scratch("ok");
        let root = dir.join("root");
        let outcome = install_zip(&written(&dir, &pack(&manifest_json("Avs-Filter-Mind-Inner-Voice"))), &root, false).unwrap();
        assert_eq!(outcome, ImportOutcome::AudioFilterInstalled(InstalledAudioFilterPack { id: "avs-filter-mind-inner-voice".to_owned(), name: "Voice: Inner Voice".to_owned(), replaced: false }));
        let folder = root.join("packages/audio-filter/avs-filter-mind-inner-voice");
        assert!(folder.join("i18n/vi.json").is_file());
        let listed = list_installed(&root);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].read.as_ref().map(|summary| summary.items), Ok(1));
        // Installed again: kept unless overwriting is allowed.
        let again = written(&dir, &pack(&manifest_json("avs-filter-mind-inner-voice").replace("Voice: Inner Voice", "New")));
        assert_eq!(install_zip(&again, &root, false), Ok(ImportOutcome::AlreadyInstalled { name: "Voice: Inner Voice".to_owned() }));
        assert!(matches!(install_zip(&again, &root, true), Ok(ImportOutcome::AudioFilterInstalled(InstalledAudioFilterPack { replaced: true, .. }))));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A module that multiplies by its parameter `gain` (0 to 4, 1 by default).
    pub(crate) fn gain_module() -> Vec<u8> {
        let mut info = b"gain".to_vec();
        info.resize(32, 0);
        for value in [0.0f32, 4.0, 1.0] {
            info.extend(value.to_le_bytes());
        }
        let data: String = info.iter().map(|b| format!("\\{b:02x}")).collect();
        wat::parse_str(format!(
            r#"(module
  (memory (export "memory") 2)
  (global $heap (mut i32) (i32.const 1024))
  (global $gain (mut f32) (f32.const 1))
  (data (i32.const 0) "{data}")
  (func (export "gpufx_abi_version") (result i32) i32.const 1)
  (func (export "gpufx_param_count") (result i32) i32.const 1)
  (func (export "gpufx_param_info") (param i32 i32) (result i32) (memory.copy (local.get 1) (i32.const 0) (i32.const 44)) i32.const 0)
  (func (export "gpufx_alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $heap))
    (global.set $heap (i32.and (i32.add (i32.add (global.get $heap) (local.get $n)) (i32.const 15)) (i32.const -16)))
    local.get $p)
  (func (export "gpufx_init") (param i32 i32 i32 i32) (result i32) (global.set $gain (f32.load (local.get 3))) i32.const 0)
  (func (export "gpufx_reset"))
  (func (export "gpufx_process") (param $in i32) (param $out i32) (param $n i32) (param i64) (result i32) (local $k i32)
    (block $done (loop $next
      (br_if $done (i32.ge_u (local.get $k) (i32.mul (local.get $n) (i32.const 2))))
      (f32.store (i32.add (local.get $out) (i32.shl (local.get $k) (i32.const 2))) (f32.mul (global.get $gain) (f32.load (i32.add (local.get $in) (i32.shl (local.get $k) (i32.const 2))))))
      (local.set $k (i32.add (local.get $k) (i32.const 1)))
      (br $next)))
    i32.const 0))"#
        ))
        .unwrap()
    }

    pub(crate) fn wasm_manifest(id: &str) -> String {
        manifest_json(id).replace(r#"{"kind":"stereo","width":0}"#, r#"{"kind":"wasm","module":"gain.wasm","params":{"gain":2},"controls":[{"id":"gain","label":"gain","min":0,"max":4,"default":1,"step":0.1}]}"#)
    }

    fn wasm_pack(manifest: &str, module: &[u8]) -> Vec<u8> {
        zip_of(&[("manifest.json", manifest.as_bytes()), ("LICENSE.txt", b"MIT"), ("wasm/gain.wasm", module)])
    }

    #[test]
    fn a_pack_with_a_wasm_plugin_installs_and_runs_it() {
        let dir = scratch("wasm");
        let root = dir.join("root");
        let outcome = install_zip(&written(&dir, &wasm_pack(&wasm_manifest("Shock"), &gain_module())), &root, false).unwrap();
        assert!(matches!(outcome, ImportOutcome::AudioFilterInstalled(InstalledAudioFilterPack { replaced: false, .. })), "{outcome:?}");
        assert!(root.join("packages/audio-filter/shock/wasm/gain.wasm").is_file());
        let filters = d3d12_backend::read_audio_filters(&[root.clone()]);
        let chain = filters.get("shock/inner-voice").expect("the item is read");
        let engine::FilterStage::Wasm { plugin, .. } = chain.stages.last().unwrap() else { panic!("the last stage is the plugin") };
        assert_eq!(plugin.0.as_ref().map(|plugin| plugin.values.clone()), Some(vec![2.0]));
        let mut frames = vec![0.25f32, -0.25];
        engine::VoiceProcessor::new(&engine::FilterChain { pitch: 0.0, stages: vec![chain.stages.last().unwrap().clone()] }).run_block(0, &mut frames);
        assert_eq!(frames, vec![0.5, -0.5]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pack_that_is_not_exactly_the_format_installs_nothing() {
        let good = manifest_json("p");
        for (name, bytes, wanted) in [
            ("an unknown stage field", pack(&good.replace(r#""hz":160"#, r#""hz":160,"slope":1"#)), "BadManifest"),
            ("a value out of range", pack(&good.replace(r#""wet":0.3"#, r#""wet":3"#)), "BadManifest"),
            ("an unknown stage", pack(&good.replace(r#""kind":"stereo""#, r#""kind":"flanger""#)), "BadManifest"),
            ("a file that is not allowed", zip_of(&[("manifest.json", good.as_bytes()), ("LICENSE.txt", b"MIT"), ("voice.wav", b"RIFF")]), "Entry"),
            ("a missing licence file", zip_of(&[("manifest.json", good.as_bytes())]), "BadManifest"),
            ("an unsafe id", pack(&manifest_json("..")), "BadId"),
            ("no items", pack(&good.replace(&format!("[{ITEM}]"), "[]")), "BadManifest"),
            ("a wasm module outside wasm/", zip_of(&[("manifest.json", good.as_bytes()), ("LICENSE.txt", b"MIT"), ("plugin.wasm", b"\0asm")]), "Entry"),
            ("a missing wasm module", pack(&wasm_manifest("p")), "BadManifest"),
            ("a wasm module that breaks the ABI", wasm_pack(&wasm_manifest("p"), b"\0asm\x01\0\0\0"), "BadManifest"),
            ("a wasm module with an unknown import", wasm_pack(&wasm_manifest("p"), &wat::parse_str(r#"(module (import "env" "sin" (func)))"#).unwrap()), "BadManifest"),
            ("a parameter the module does not declare", wasm_pack(&wasm_manifest("p").replace(r#""gain":2"#, r#""volume":2"#), &gain_module()), "BadManifest"),
            ("a parameter out of range", wasm_pack(&wasm_manifest("p").replace(r#""gain":2"#, r#""gain":9"#), &gain_module()), "BadManifest"),
            ("controls with another range than the module", wasm_pack(&wasm_manifest("p").replace(r#""max":4"#, r#""max":5"#), &gain_module()), "BadManifest"),
            ("controls with another default than the module", wasm_pack(&wasm_manifest("p").replace(r#""default":1"#, r#""default":2"#), &gain_module()), "BadManifest"),
            ("no controls for the module's parameter", wasm_pack(&wasm_manifest("p").replace(r#","controls":[{"id":"gain","label":"gain","min":0,"max":4,"default":1,"step":0.1}]"#, "").replace(r#""params":{"gain":2}"#, r#""params":{}"#), &gain_module()), "BadManifest"),
            ("a control the module does not have", wasm_pack(&wasm_manifest("p").replace(r#""step":0.1}]"#, r#""step":0.1},{"id":"mix","label":"mix","min":0,"max":1,"default":1}]"#), &gain_module()), "BadManifest"),
        ] {
            let dir = scratch("bad");
            let error = install_zip(&written(&dir, &bytes), &dir.join("root"), false).unwrap_err();
            assert!(format!("{error:?}").starts_with(wanted), "{name}: {error:?}");
            assert!(!dir.join("root/packages/audio-filter").exists(), "{name}: nothing installed");
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
