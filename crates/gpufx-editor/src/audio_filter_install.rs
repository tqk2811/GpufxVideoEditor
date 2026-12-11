//! Installing an audio filter pack from a `.zip`. No window here.
//!
//! A zip with `"type": "audio-filter"` is unpacked once to
//! `<user root>/packages/audio-filter/<id lower-cased>/`. It holds no media: only the manifest,
//! whose items are the chains (see [`d3d12_backend::read_audio_filter_pack`] for the format), its
//! licence files and its language files. A clip names an item as `"<pack id>/<item id>"` (see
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
/// A pack is a manifest, a few licence files and language files.
pub const AUDIO_FILTER_LIMITS: Limits = Limits { files: 256, total_bytes: 16 * MIB, file_bytes: 4 * MIB };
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

/// An audio filter pack holds no media file.
fn no_media(_: &str) -> bool {
    false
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
    check_entry_extensions(&entries, no_media)?;
    let manifest = checked_audio_filter_manifest(&read_manifest(&mut zip)?)?;
    check_named_files(&manifest.license.files, std::iter::empty(), &entries, no_media, "a file")?;

    let id = manifest.id.to_ascii_lowercase();
    let check_unpacked = |temporary: &Path| {
        let unpacked = d3d12_backend::read_audio_filter_pack(temporary).map_err(ImportProblem::BadManifest)?;
        if unpacked == manifest {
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
mod tests {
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
        ] {
            let dir = scratch("bad");
            let error = install_zip(&written(&dir, &bytes), &dir.join("root"), false).unwrap_err();
            assert!(format!("{error:?}").starts_with(wanted), "{name}: {error:?}");
            assert!(!dir.join("root/packages/audio-filter").exists(), "{name}: nothing installed");
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
