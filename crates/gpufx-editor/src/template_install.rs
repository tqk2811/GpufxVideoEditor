//! Installing a template pack (see `docs/plans/spec-template-vi.md` and
//! [`d3d12_backend::template_pack`]) from a `.gpufxpack` zip or from a folder. No window here.
//!
//! A template is unpacked once to `<user root>/packages/template/<id lower-cased>/` through the
//! working folders of the other packs, with the same checks on its entries. It holds:
//!
//! - `manifest.json`, strict, `"type": "template"`;
//! - `project.json`, the project, with its paths relative to the pack;
//! - `preview.webp` or `preview.mp4`;
//! - `i18n/<code>.json`, the translations, slot labels as `items.<label key>.name`;
//! - `media/...`, the template's own media (music, background, stickers of its own);
//! - `packages/<key>/...`, copies of the packs the project uses, laid out as a package root;
//! - text files (`.txt`, `.md`) at the root, such as a licence.
//!
//! The packs of its `packages/` stay there and are not copied to the user's root: a project made
//! from the template looks for them there first, before the installed roots (see
//! [`d3d12_backend::ProjectPaths::with_template`]; user chose 2026-12-11). So the template does
//! not depend on what is installed, and removing it leaves nothing behind.
//!
//! Merging this module with the other `*_install` modules was considered: the user chose one
//! module per type (see [`crate::package_manager`]).

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use d3d12_backend::{classify_folder, parse_template_manifest, ManifestKind, TemplateManifest};
use zip::ZipArchive;

use crate::asset_install::{clean_leftovers, list_pack_folders, lock_installs, place_pack, rename_with_retries, unpack_into_place, ExtractLimits, ListedPack, PackSummary, Unpacked, DOCUMENT_EXTENSIONS, MANIFEST, MAX_COMPRESSION_RATIO};
use crate::package_import::{entries_of, name_parts, read_manifest, validate_entries, EntryKind, ImportOutcome, ImportProblem, Limits, ZipEntry, MIB};

pub use d3d12_backend::TEMPLATE_TYPE;

/// The project of a template.
pub const PROJECT_FILE: &str = "project.json";
/// The preview a template may hold, one of them.
pub const PREVIEW_FILES: [&str; 2] = ["preview.webp", "preview.mp4"];
/// The folder of the template's own media.
pub const MEDIA_FOLDER: &str = "media";
/// The folder of the copies of the packs the template uses, laid out as a package root.
pub const PACKAGES_FOLDER: &str = "packages";
/// The type folders a template may bring packs of. Not `template`: a template brings no other.
pub const BUNDLED_TYPES: [&str; 9] = ["gpufx", crate::sticker_install::STICKER_TYPE, "sfx", "music", crate::text_style_install::TEXT_STYLE_TYPE, crate::subtitle_style_install::SUBTITLE_STYLE_TYPE, crate::clip_animation_install::CLIP_ANIMATION_TYPE, crate::audio_filter_install::AUDIO_FILTER_TYPE, crate::font_install::FONT_TYPE];
/// What a template may hold: its media and the packs it brings.
pub const TEMPLATE_LIMITS: Limits = Limits { files: 16_384, total_bytes: 1024 * MIB, file_bytes: 1024 * MIB };
const TEMPLATE_EXTRACT: ExtractLimits = ExtractLimits { limits: TEMPLATE_LIMITS, max_ratio: MAX_COMPRESSION_RATIO };
/// A project file is text; this only keeps a bad one from filling the memory.
const MAX_PROJECT_BYTES: u64 = 64 * MIB;

/// A template that was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledTemplatePack {
    pub id: String,
    pub name: String,
    pub replaced: bool,
    /// The keys of the packs it brings, kept inside it.
    pub packs: Vec<String>,
}

/// Parses and checks a template manifest.
pub fn parse_manifest(bytes: &[u8]) -> Result<TemplateManifest, ImportProblem> {
    parse_template_manifest(bytes).map_err(ImportProblem::BadManifest)
}

/// Checks the names of the files of a template, with forward slashes: what may be where.
pub fn check_template_files<'a>(files: impl IntoIterator<Item = &'a str>) -> Result<(), ImportProblem> {
    let mut has_project = false;
    let mut previews = 0;
    for name in files {
        let parts: Vec<&str> = name.split('/').collect();
        let lower = name.to_ascii_lowercase();
        let allowed = match parts.as_slice() {
            [file] if *file == MANIFEST => true,
            [file] if *file == PROJECT_FILE => {
                has_project = true;
                true
            }
            [file] if PREVIEW_FILES.contains(file) => {
                previews += 1;
                true
            }
            [file] => DOCUMENT_EXTENSIONS.contains(&crate::asset_install::extension(file).as_str()),
            [folder, ..] if *folder == MEDIA_FOLDER => crate::project_bundle::media_subfolder(Path::new(&lower)) != "other",
            // `packages/<type>/<id>/...`, or for gpufx `packages/gpufx/<group>/<name>/...` and a bare
            // package, a zip of its own: `packages/gpufx/<group>/<name>.zip`.
            [folder, kind, rest @ ..] if *folder == PACKAGES_FOLDER => {
                BUNDLED_TYPES.contains(kind) && if *kind == "gpufx" { rest.len() >= 3 || (rest.len() == 2 && rest[1].to_ascii_lowercase().ends_with(".zip")) } else { rest.len() >= 2 }
            }
            _ => crate::i18n::pack::language_file_code(name).is_some() && parts.len() == 2,
        };
        if !allowed {
            return Err(ImportProblem::TemplateStrayFile(name.to_owned()));
        }
    }
    if previews > 1 {
        return Err(ImportProblem::TemplateStrayFile(PREVIEW_FILES[1].to_owned()));
    }
    if !has_project {
        return Err(ImportProblem::TemplateMissingProject);
    }
    Ok(())
}

/// Checks the project of a template: it reads as a project and its structure holds. Its files are
/// not looked for, as the slots have none.
pub fn check_project(bytes: &[u8]) -> Result<engine::Project, ImportProblem> {
    let text = std::str::from_utf8(d3d12_backend::strip_bom(bytes)).map_err(|e| ImportProblem::TemplateBadProject(e.to_string()))?;
    let project = engine::Project::from_json(text).map_err(|e| ImportProblem::TemplateBadProject(e.to_string()))?;
    if let Some(first) = engine::validate(&project, &engine::validate::AcceptAll).first() {
        return Err(ImportProblem::TemplateBadProject(first.to_string()));
    }
    Ok(project)
}

/// The templates installed under `root`, as the package manager lists them. A template counts as
/// one item.
pub fn list_installed(root: &Path) -> Vec<ListedPack> {
    list_pack_folders(root, TEMPLATE_TYPE, |bytes| {
        let manifest = parse_manifest(bytes)?;
        Ok(PackSummary { id: manifest.id, name: manifest.name, version: manifest.version, items: 1 })
    })
}

/// The English search tags of the template in `folder`; empty when it cannot be read.
pub fn tags_of(folder: &Path) -> Vec<String> {
    fs::read(folder.join(MANIFEST)).ok().and_then(|bytes| parse_template_manifest(&bytes).ok()).map(|manifest| manifest.tags).unwrap_or_default()
}

/// Checks what was written to `temporary`: the manifest is `manifest` and the project reads.
fn check_unpacked(temporary: &Path, manifest: &TemplateManifest) -> Result<(), ImportProblem> {
    let written = parse_manifest(&fs::read(temporary.join(MANIFEST)).map_err(|e| ImportProblem::WriteFailed(e.to_string()))?)?;
    if written != *manifest {
        return Err(ImportProblem::BadManifest("it changed while the pack was being read".to_owned()));
    }
    check_project(&fs::read(temporary.join(PROJECT_FILE)).map_err(|e| ImportProblem::WriteFailed(e.to_string()))?)?;
    Ok(())
}

/// Reads entry `name` of `zip`, at most `limit` bytes.
fn read_entry<R: Read + std::io::Seek>(zip: &mut ZipArchive<R>, name: &str, limit: u64) -> Result<Vec<u8>, ImportProblem> {
    let entry = zip.by_name(name).map_err(|_| ImportProblem::TemplateMissingProject)?;
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes).map_err(|e| ImportProblem::NotAZip(e.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(ImportProblem::TooLarge { entry: Some(name.to_owned()), limit_mib: limit / MIB });
    }
    Ok(bytes)
}

fn file_names(entries: &[ZipEntry]) -> Vec<String> {
    entries.iter().filter(|entry| entry.kind == EntryKind::File).map(|entry| entry.name.replace('\\', "/")).collect()
}

/// Checks the template zip at `source` and installs it under `user_root`, with the packs it brings
/// inside it. An installed template of the same id is replaced only when
/// `overwrite` allows it.
pub fn install_template_pack(source: &Path, user_root: &Path, overwrite: bool) -> Result<ImportOutcome, ImportProblem> {
    let packages = user_root.join("packages");
    fs::create_dir_all(&packages).map_err(|e| ImportProblem::WriteFailed(e.to_string()))?;
    let _lock = lock_installs(&packages).map_err(|e| ImportProblem::WriteFailed(format!("another install is running ({e})")))?;
    clean_leftovers(&packages);

    let file = File::open(source).map_err(|e| ImportProblem::Unreadable(e.to_string()))?;
    let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|e| ImportProblem::NotAZip(e.to_string()))?;
    let entries = entries_of(&mut zip, TEMPLATE_LIMITS)?;
    validate_entries(&entries, TEMPLATE_LIMITS)?;
    check_template_files(file_names(&entries).iter().map(String::as_str))?;
    let manifest = parse_manifest(&read_manifest(&mut zip)?)?;
    check_project(&read_entry(&mut zip, PROJECT_FILE, MAX_PROJECT_BYTES)?)?;

    let id = manifest.id.to_ascii_lowercase();
    let unpacked = unpack_into_place(&mut zip, &entries, &packages, TEMPLATE_TYPE, &id, &manifest.name, overwrite, TEMPLATE_EXTRACT, &mut rename_with_retries, |temporary| check_unpacked(temporary, &manifest))?;
    finish(unpacked, &packages, id, manifest.name)
}

/// Checks the template folder `source` and installs a copy of it under `user_root`, as
/// [`install_template_pack`] does a zip.
pub fn install_template_folder(source: &Path, user_root: &Path, overwrite: bool) -> Result<ImportOutcome, ImportProblem> {
    let mut found = Vec::new();
    crate::gpufx_wrapper_install::walk(source, "", &mut found, TEMPLATE_LIMITS.files)?;
    let entries: Vec<ZipEntry> = found.iter().map(|(entry, _)| entry.clone()).collect();
    validate_entries(&entries, TEMPLATE_LIMITS)?;
    check_template_files(file_names(&entries).iter().map(String::as_str))?;
    let manifest = parse_manifest(&fs::read(source.join(MANIFEST)).map_err(|_| ImportProblem::NoManifest)?)?;

    let packages = user_root.join("packages");
    fs::create_dir_all(&packages).map_err(|e| ImportProblem::WriteFailed(e.to_string()))?;
    let _lock = lock_installs(&packages).map_err(|e| ImportProblem::WriteFailed(format!("another install is running ({e})")))?;
    clean_leftovers(&packages);
    let id = manifest.id.to_ascii_lowercase();
    let copy = |temporary: &Path| copy_files(&found, temporary);
    let unpacked = place_pack(&packages, TEMPLATE_TYPE, &id, &manifest.name, overwrite, &mut rename_with_retries, copy, |temporary| check_unpacked(temporary, &manifest))?;
    finish(unpacked, &packages, id, manifest.name)
}

/// Copies the files of `found` (from [`crate::gpufx_wrapper_install::walk`]) under `folder`,
/// counting the bytes as they are read: a file that grew since it was listed is refused.
fn copy_files(found: &[(ZipEntry, PathBuf)], folder: &Path) -> Result<(), ImportProblem> {
    let write_failed = |e: std::io::Error| ImportProblem::WriteFailed(e.to_string());
    let mut total = 0u64;
    for (entry, path) in found.iter().filter(|(entry, _)| entry.kind == EntryKind::File) {
        let parts = name_parts(&entry.name).map_err(|problem| ImportProblem::Entry { entry: entry.name.clone(), problem })?;
        let target = parts.iter().fold(folder.to_path_buf(), |path, part| path.join(part));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(write_failed)?;
        }
        let input = File::open(path).map_err(|e| ImportProblem::Unreadable(e.to_string()))?;
        let mut output = File::create_new(&target).map_err(write_failed)?;
        let copied = std::io::copy(&mut input.take(TEMPLATE_LIMITS.file_bytes + 1), &mut output).map_err(write_failed)?;
        total = total.saturating_add(copied);
        if copied != entry.size {
            return Err(ImportProblem::SizeMismatch { entry: entry.name.clone() });
        }
        if total > TEMPLATE_LIMITS.total_bytes {
            return Err(ImportProblem::TooLarge { entry: None, limit_mib: TEMPLATE_LIMITS.total_bytes / MIB });
        }
        output.sync_all().map_err(write_failed)?;
    }
    Ok(())
}

/// Says what came of placing a template.
fn finish(unpacked: Unpacked, packages: &Path, id: String, name: String) -> Result<ImportOutcome, ImportProblem> {
    let replaced = match unpacked {
        Unpacked::AlreadyThere { name } => return Ok(ImportOutcome::AlreadyInstalled { name }),
        Unpacked::Done { replaced } => replaced,
    };
    let packs = bundled_keys(&packages.join(TEMPLATE_TYPE).join(&id).join(PACKAGES_FOLDER));
    Ok(ImportOutcome::TemplateInstalled(InstalledTemplatePack { id, name, replaced, packs }))
}

/// The keys of the packs under `folder`, laid out as a package root: `<type>/<id>` folders, and
/// `gpufx/<group>/<name>` folders or zips. Lower-cased, sorted.
pub fn bundled_keys(folder: &Path) -> Vec<String> {
    let children = |path: &Path| -> Vec<(String, PathBuf)> {
        let Ok(entries) = fs::read_dir(path) else { return Vec::new() };
        entries.flatten().filter(|entry| !entry.file_name().to_string_lossy().starts_with('.')).map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path())).collect()
    };
    let mut keys = Vec::new();
    for (kind, kind_path) in children(folder) {
        if !BUNDLED_TYPES.contains(&kind.to_ascii_lowercase().as_str()) || !kind_path.is_dir() {
            continue;
        }
        if kind.eq_ignore_ascii_case("gpufx") {
            for (group, group_path) in children(&kind_path).into_iter().filter(|(_, path)| path.is_dir()) {
                keys.extend(children(&group_path).into_iter().map(|(name, _)| d3d12_backend::pack_key(&format!("gpufx/{group}/{name}"))));
            }
        } else {
            keys.extend(children(&kind_path).into_iter().filter(|(_, path)| path.is_dir()).map(|(id, _)| d3d12_backend::pack_key(&format!("{kind}/{id}"))));
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

/// Whether the folder `source` is a template, by its manifest.
pub fn is_template_folder(source: &Path) -> bool {
    matches!(classify_folder(source), ManifestKind::Template(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package_import::install_package;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    const MANIFEST_JSON: &str = r#"{"format":1,"type":"template","id":"Vlog-Camera","name":"Vlog camera","version":"1.0.0","aspect":"9:16","duration_ms":2000,"tags":["vlog"],"requires":["sticker/t-tpl-rec"],"labels":{"opening":"Opening shot"}}"#;
    const PROJECT_JSON: &str = r#"{"version":1,"output":{"width":1080,"height":1920,"frame_rate":{"num":30,"den":1}},"tracks":[{"clips":[{"source":"","start":0,"source_in":0,"duration":180000,"slot":{"index":1,"kind":"video","label_key":"opening"}}]}]}"#;
    const STICKER_MANIFEST: &str = r#"{"format":1,"type":"sticker","id":"t-tpl-rec","name":"Rec","version":"1.0.0","license":{"spdx":"MIT","files":["LICENSE.txt"]},"items":[{"id":"rec","file":"rec.webp","name":"Rec","tags":[],"category":"frames"}]}"#;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-template-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files(extra: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<(String, Vec<u8>)> = vec![
            ("manifest.json".to_owned(), MANIFEST_JSON.as_bytes().to_vec()),
            ("project.json".to_owned(), engine::Project::from_flat_json(&PROJECT_JSON).expect("a flat test project").layered().to_json().unwrap().into_bytes()),
            ("preview.webp".to_owned(), b"RIFF".to_vec()),
            ("i18n/vi.json".to_owned(), r#"{"name":"Vlog máy quay","items":{"opening":{"name":"Cảnh mở đầu"}}}"#.as_bytes().to_vec()),
            ("media/audio/song.mp3".to_owned(), b"mp3".to_vec()),
            ("packages/sticker/t-tpl-rec/manifest.json".to_owned(), STICKER_MANIFEST.as_bytes().to_vec()),
            ("packages/sticker/t-tpl-rec/LICENSE.txt".to_owned(), b"mit".to_vec()),
            ("packages/sticker/t-tpl-rec/rec.webp".to_owned(), b"webp".to_vec()),
        ];
        files.extend(extra.iter().map(|(name, bytes)| ((*name).to_owned(), bytes.to_vec())));
        files
    }

    fn zip_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            writer.start_file(name.as_str(), SimpleFileOptions::default()).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn as_zip(dir: &Path, files: &[(String, Vec<u8>)]) -> PathBuf {
        let path = dir.join("vlog.zip.gpufxpack");
        fs::write(&path, zip_of(files)).unwrap();
        path
    }

    fn as_folder(dir: &Path, files: &[(String, Vec<u8>)]) -> PathBuf {
        let folder = dir.join("source").join("vlog");
        let _ = fs::remove_dir_all(&folder);
        for (name, bytes) in files {
            let path = folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        folder
    }

    fn install(dir: &Path, files: &[(String, Vec<u8>)], from_folder: bool, overwrite: bool) -> Result<ImportOutcome, ImportProblem> {
        let root = dir.join("root");
        if from_folder {
            install_template_folder(&as_folder(dir, files), &root, overwrite)
        } else {
            install_template_pack(&as_zip(dir, files), &root, overwrite)
        }
    }

    #[test]
    fn a_template_installs_with_the_packs_it_brings_kept_inside_it_from_a_zip_or_a_folder() {
        for from_folder in [false, true] {
            let dir = scratch(if from_folder { "folder" } else { "zip" });
            let root = dir.join("root");
            let outcome = install(&dir, &files(&[]), from_folder, false).unwrap();
            assert_eq!(outcome, ImportOutcome::TemplateInstalled(InstalledTemplatePack { id: "vlog-camera".to_owned(), name: "Vlog camera".to_owned(), replaced: false, packs: vec!["sticker/t-tpl-rec".to_owned()] }));
            let folder = root.join("packages/template/vlog-camera");
            assert!(folder.join("project.json").is_file() && folder.join("media/audio/song.mp3").is_file() && folder.join("preview.webp").is_file(), "{from_folder}");
            assert_eq!(fs::read(folder.join("packages/sticker/t-tpl-rec/rec.webp")).unwrap(), b"webp", "the pack it brings stays inside it");
            assert!(!root.join("packages/sticker").exists(), "nothing is copied to the user's root");
            assert!(!root.join("packages/.install-tmp").exists() && !root.join("packages/.restore-tmp").exists(), "no working folder stays");

            let packs = crate::package_manager::list_installed(std::slice::from_ref(&root), Some(&root));
            let template = packs.iter().find(|pack| pack.key == "template/vlog-camera").expect("listed under its tab");
            assert_eq!(template.tab, crate::package_manager::PackTab::Template);
            assert_eq!((template.display_name("vi"), template.display_name("en"), template.version.as_str()), ("Vlog máy quay", "Vlog camera", "1.0.0"));
            assert_eq!(template.tags, vec!["vlog".to_owned()]);
            assert!(template.problem.is_none() && template.removable());
            assert!(!packs.iter().any(|pack| pack.key == "sticker/t-tpl-rec"), "the packs it brings are not listed as installed");

            assert_eq!(install(&dir, &files(&[]), from_folder, false), Ok(ImportOutcome::AlreadyInstalled { name: "Vlog camera".to_owned() }));
            assert!(matches!(install(&dir, &files(&[]), from_folder, true), Ok(ImportOutcome::TemplateInstalled(InstalledTemplatePack { replaced: true, ref packs, .. })) if packs.len() == 1));

            crate::package_manager::set_enabled(&root, &template.key, false).unwrap();
            let off = crate::package_manager::list_installed(std::slice::from_ref(&root), Some(&root));
            assert!(!off.iter().find(|pack| pack.key == "template/vlog-camera").unwrap().enabled, "turned off");
            crate::package_manager::uninstall(std::slice::from_ref(&root), &root, template).unwrap();
            assert!(!folder.exists(), "the template is gone, with the packs it brought");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_project_of_the_template_uses_the_packs_it_brings_before_installed_ones_of_the_same_key() {
        let dir = scratch("first");
        let root = dir.join("root");
        install(&dir, &files(&[]), false, false).unwrap();
        // The user and the app have their own pack of the same key.
        for other in [root.clone(), dir.join("shipped")] {
            fs::create_dir_all(other.join("packages/sticker/t-tpl-rec")).unwrap();
            fs::write(other.join("packages/sticker/t-tpl-rec/manifest.json"), STICKER_MANIFEST).unwrap();
            fs::write(other.join("packages/sticker/t-tpl-rec/rec.webp"), b"installed").unwrap();
        }
        let roots = vec![dir.join("shipped"), root.clone()];
        let source = "asset:sticker/t-tpl-rec/rec.webp";
        let plain = d3d12_backend::ProjectPaths::new(&dir.join("work/film.json"), roots.clone());
        assert_eq!(fs::read(plain.asset_path(source).unwrap()).unwrap(), b"installed", "a project not made from the template");
        for paths in [d3d12_backend::ProjectPaths::new(&dir.join("work/film.json"), roots.clone()), d3d12_backend::ProjectPaths::roots_only(&dir.join("work/film.json"), roots.clone())] {
            let paths = paths.with_template(Some("Vlog-Camera"));
            assert_eq!(paths.bundled_roots(), [root.join("packages/template/vlog-camera")]);
            assert_eq!(fs::read(paths.asset_path(source).unwrap()).unwrap(), b"webp", "the template's copy wins");
        }
        // Turned off by the user, it stays off even in the template (the user's switch wins).
        crate::package_manager::set_enabled(&root, "sticker/t-tpl-rec", false).unwrap();
        let paths = d3d12_backend::ProjectPaths::new(&dir.join("work/film.json"), roots.clone()).with_template(Some("vlog-camera"));
        assert!(matches!(paths.asset_path(source), Err(d3d12_backend::AssetProblem::PackDisabled { .. })));
        // A template that is not installed, or an id climbing out, adds nothing.
        for id in ["missing", "..", "a/b"] {
            assert!(d3d12_backend::ProjectPaths::new(&dir.join("work/film.json"), roots.clone()).with_template(Some(id)).bundled_roots().is_empty(), "{id}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_made_from_the_template_names_it_and_uses_its_packs_first() {
        let dir = scratch("made");
        let root = dir.join("root");
        install(&dir, &files(&[]), false, false).unwrap();
        fs::create_dir_all(root.join("packages/sticker/t-tpl-rec")).unwrap();
        fs::write(root.join("packages/sticker/t-tpl-rec/manifest.json"), STICKER_MANIFEST).unwrap();
        fs::write(root.join("packages/sticker/t-tpl-rec/rec.webp"), b"installed").unwrap();
        let template = crate::template_apply::load_template(&root.join("packages/template/vlog-camera")).unwrap();
        let fills = crate::template_apply::preset_fills(&crate::template_apply::slots_of(&template.project));
        let made = crate::template_apply::apply(&template.project, &fills);
        assert_eq!(made.template.as_deref(), Some("Vlog-Camera"), "the project names (the manifest id, matched without case) the template it came from");
        let made = engine::Project::from_flat_json(&serde_json::to_string(&made).unwrap()).unwrap();
        assert_eq!(made.template.as_deref(), Some("Vlog-Camera"), "and keeps it once saved");
        let paths = crate::project_file::project_paths(None, made.template.as_deref(), std::slice::from_ref(&root));
        assert_eq!(fs::read(paths.asset_path("asset:sticker/t-tpl-rec/rec.webp").unwrap()).unwrap(), b"webp", "the template's copy wins over the installed one");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stray_file_a_missing_project_or_a_bad_one_installs_nothing() {
        for from_folder in [false, true] {
            let dir = scratch(if from_folder { "bad-folder" } else { "bad-zip" });
            for (what, extra, wanted) in [
                ("a program", vec![("run.exe", b"MZ".as_slice())], "TemplateStrayFile"),
                ("a program in media", vec![("media/run.exe", b"MZ".as_slice())], "TemplateStrayFile"),
                ("a nested template", vec![("packages/template/x/manifest.json", b"{}".as_slice())], "TemplateStrayFile"),
                ("an unknown pack type", vec![("packages/other/x/a.txt", b"x".as_slice())], "TemplateStrayFile"),
                ("a file loose in packages", vec![("packages/sticker/a.png", b"x".as_slice())], "TemplateStrayFile"),
                ("two previews", vec![("preview.mp4", b"x".as_slice())], "TemplateStrayFile"),
                ("a language file in a subfolder", vec![("i18n/a/vi.json", b"{}".as_slice())], "TemplateStrayFile"),
            ] {
                let error = install(&dir, &files(&extra), from_folder, false).unwrap_err();
                assert!(format!("{error:?}").starts_with(wanted), "{what}: {error:?}");
            }
            let mut no_project = files(&[]);
            no_project.retain(|(name, _)| name != "project.json");
            assert_eq!(install(&dir, &no_project, from_folder, false), Err(ImportProblem::TemplateMissingProject));
            let mut bad_project = files(&[]);
            bad_project[1].1 = br#"{"tracks":[]}"#.to_vec();
            assert!(matches!(install(&dir, &bad_project, from_folder, false), Err(ImportProblem::TemplateBadProject(_))));
            let mut slot_on_audio = files(&[]);
            slot_on_audio[1].1 = engine::Project::from_flat_json(&PROJECT_JSON.replace(r#""kind":"video""#, r#""kind":"audio""#)).expect("a flat test project").layered().to_json().unwrap().into_bytes();
            assert!(matches!(install(&dir, &slot_on_audio, from_folder, false), Err(ImportProblem::TemplateBadProject(_))), "a slot that cannot go on its track");
            let mut loose = files(&[]);
            loose[0].1 = MANIFEST_JSON.replace(r#""tags""#, r#""extra":1,"tags""#).into_bytes();
            assert!(matches!(install(&dir, &loose, from_folder, false), Err(ImportProblem::BadManifest(_))));
            assert!(!dir.join("root/packages/template").exists() || fs::read_dir(dir.join("root/packages/template")).unwrap().next().is_none(), "{from_folder}: nothing installed");
            assert!(!dir.join("root/packages/sticker").exists());
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn install_package_tells_a_template_by_its_manifest() {
        let dir = scratch("dispatch");
        let root = dir.join("root");
        let zip = as_zip(&dir, &files(&[]));
        assert!(matches!(install_package(&zip, &root, false), Ok(ImportOutcome::TemplateInstalled(_))), "a .gpufxpack template");
        let renamed = dir.join("named.zip");
        fs::copy(&zip, &renamed).unwrap();
        assert!(matches!(install_package(&renamed, &root, true), Ok(ImportOutcome::TemplateInstalled(InstalledTemplatePack { replaced: true, .. }))), "named .zip, still a template");
        let folder = as_folder(&dir, &files(&[]));
        assert!(is_template_folder(&folder));
        assert!(matches!(install_package(&folder, &root, true), Ok(ImportOutcome::TemplateInstalled(_))), "a template folder");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_keys_of_bundled_packs_are_read_as_a_package_root() {
        let dir = scratch("keys");
        for path in ["sticker/A/manifest.json", "gpufx/capcut/tilt-slide/manifest.json", "gpufx/user/io.x.zip", "template/t/manifest.json", ".hidden/x/y", "font/f/manifest.json"] {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"{}").unwrap();
        }
        assert_eq!(bundled_keys(&dir), vec!["font/f", "gpufx/capcut/tilt-slide", "gpufx/user/io.x.zip", "sticker/a"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
