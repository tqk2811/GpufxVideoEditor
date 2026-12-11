//! The files of a project on disk, for the launcher's Rename, Duplicate and Delete (see
//! `docs/plans/spec-launcher-vi.md`): beside the project file, under its stem, the project file
//! `<stem>.json.gpufxproj` and its `.bak`, the packed copy `<stem>.zip.gpufxproj` and the bundle
//! `<stem>.bundle`. Media the project reads from outside its bundle is never touched.

use std::fs;
use std::path::{Path, PathBuf};

use crate::project_file::{backup_path, write_file_atomically};
use crate::project_zip::{is_packed, project_stem, ARCHIVE_EXTENSION, PROJECT_EXTENSION};

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// The files of the project in `file` that exist: itself, then beside it under its stem the
/// project file and its `.bak`, the packed copy and the bundle.
pub fn companions(file: &Path) -> Vec<PathBuf> {
    let stem = project_stem(file);
    let project = file.with_file_name(format!("{stem}{PROJECT_EXTENSION}"));
    let candidates = [file.to_path_buf(), backup_path(file), project.clone(), backup_path(&project), file.with_file_name(format!("{stem}{ARCHIVE_EXTENSION}")), d3d12_backend::bundle_folder(&project)];
    let mut found: Vec<PathBuf> = Vec::new();
    for path in candidates {
        if fs::symlink_metadata(&path).is_ok() && !found.iter().any(|known| same(known, &path)) {
            found.push(path);
        }
    }
    found
}

/// The bytes of `path`, a file or a folder counted whole; links are not followed.
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if meta.is_dir() {
        fs::read_dir(path).map(|entries| entries.filter_map(Result::ok).map(|entry| size_of(&entry.path())).sum()).unwrap_or(0)
    } else if meta.is_file() {
        meta.len()
    } else {
        0
    }
}

/// What the project in `file` takes on disk: every file of [`companions`] but the `.bak`.
pub fn disk_size(file: &Path) -> u64 {
    companions(file).iter().filter(|path| !path.to_string_lossy().to_lowercase().ends_with(".bak")).map(|path| size_of(path)).sum()
}

/// Why a name typed for a project cannot be used, or the name trimmed.
pub fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.ends_with('.') || name.chars().any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c)) {
        return Err(format!("\"{name}\" cannot be a file name"));
    }
    Ok(name.to_owned())
}

/// `path`, a companion of a project of stem `old`, named for stem `new`.
fn renamed(path: &Path, old: &str, new: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let rest = name.get(old.len()..).unwrap_or_default();
    path.with_file_name(format!("{new}{rest}"))
}

/// Whether `path` holds a project as JSON (not packed), whose paths into the bundle name it.
fn is_json_project(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_lowercase();
    path.is_file() && (lower.ends_with(PROJECT_EXTENSION) || lower.ends_with(".json")) && !is_packed(path)
}

/// The project text `text` with every path into the bundle `old` (`old/...` or `old\...`, as a
/// project stores them relative to its folder) pointed into `new`. `None` when none does.
pub fn with_bundle_renamed(text: &str, old: &str, new: &str) -> Option<String> {
    fn walk(value: &mut serde_json::Value, old: &str, new: &str, changed: &mut bool) {
        match value {
            serde_json::Value::String(text) => {
                let head = text.get(..old.len()).filter(|head| head.to_lowercase() == old.to_lowercase());
                if head.is_some() && matches!(text.as_bytes().get(old.len()), Some(b'/' | b'\\')) {
                    *text = format!("{new}{}", &text[old.len()..]);
                    *changed = true;
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|item| walk(item, old, new, changed)),
            serde_json::Value::Object(map) => map.values_mut().for_each(|item| walk(item, old, new, changed)),
            _ => {}
        }
    }
    let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut changed = false;
    walk(&mut value, old, new, &mut changed);
    if changed { serde_json::to_string_pretty(&value).ok() } else { None }
}

fn bundle_name(stem: &str) -> String {
    format!("{stem}{}", d3d12_backend::BUNDLE_SUFFIX)
}

/// Points the JSON project `file` at the bundle of stem `new` instead of `old`.
fn repoint(file: &Path, old: &str, new: &str) -> Result<(), String> {
    if !is_json_project(file) {
        return Ok(());
    }
    let text = fs::read_to_string(file).map_err(|e| format!("reading {} failed: {e}", file.display()))?;
    match with_bundle_renamed(&text, &bundle_name(old), &bundle_name(new)) {
        Some(text) => write_file_atomically(file, text.as_bytes()),
        None => Ok(()),
    }
}

/// The files of the project in `file` and where they go for stem `new`. Fails when one of those
/// places is taken by another file.
fn plan(file: &Path, new: &str) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let old = project_stem(file);
    let moves: Vec<(PathBuf, PathBuf)> = companions(file).into_iter().map(|path| {
        let target = renamed(&path, &old, new);
        (path, target)
    }).collect();
    if let Some((_, taken)) = moves.iter().find(|(from, to)| !same(from, to) && fs::symlink_metadata(to).is_ok()) {
        return Err(format!("{} already exists", taken.display()));
    }
    Ok(moves)
}

/// Renames the project in `file` and the files that go with it to `name`, and points the project
/// at its renamed bundle. Returns the new path of `file`. A failure puts back what was renamed.
pub fn rename(file: &Path, name: &str) -> Result<PathBuf, String> {
    let new = check_name(name)?;
    let old = project_stem(file);
    if !file.exists() {
        return Err(format!("{} is not there", file.display()));
    }
    let moves = plan(file, &new)?;
    let mut done: Vec<&(PathBuf, PathBuf)> = Vec::new();
    for pair in &moves {
        if let Err(e) = fs::rename(&pair.0, &pair.1) {
            for (from, to) in done.into_iter().rev() {
                let _ = fs::rename(to, from);
            }
            return Err(format!("renaming {} failed: {e}", pair.0.display()));
        }
        done.push(pair);
    }
    let renamed_file = renamed(file, &old, &new);
    for (_, to) in &moves {
        if !to.to_string_lossy().to_lowercase().ends_with(".bak") {
            repoint(to, &old, &new)?;
        }
    }
    Ok(renamed_file)
}

/// Copies `from`, a file or a folder, to `to`, hard linking the files when on one volume. Links
/// are skipped.
fn link_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            link_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        crate::package_manager::link_or_copy(from, to)
    } else {
        Ok(())
    }
}

/// Copies the project in `file` as `<stem> (2)` (or the first number free), with its bundle (hard
/// linked when on one volume) and packed copy; the `.bak` stays behind. Returns the path of the copy.
pub fn duplicate(file: &Path) -> Result<PathBuf, String> {
    let old = project_stem(file);
    if !file.exists() {
        return Err(format!("{} is not there", file.display()));
    }
    let (new, moves) = (2..1000).find_map(|n| {
        let new = format!("{old} ({n})");
        plan(file, &new).ok().filter(|moves| moves.iter().all(|(_, to)| fs::symlink_metadata(to).is_err())).map(|moves| (new, moves))
    }).ok_or_else(|| format!("no free name for a copy of {}", file.display()))?;
    let mut made: Vec<PathBuf> = Vec::new();
    let result = (|| {
        for (from, to) in &moves {
            if from.to_string_lossy().to_lowercase().ends_with(".bak") {
                continue;
            }
            made.push(to.clone());
            link_tree(from, to).map_err(|e| format!("copying {} failed: {e}", from.display()))?;
            repoint(to, &old, &new)?;
        }
        Ok(renamed(file, &old, &new))
    })();
    if result.is_err() {
        for path in made {
            let _ = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
        }
    }
    result
}

/// Sends the project in `file` and the files that go with it away through `remove` (the Recycle
/// Bin in the editor, see [`to_recycle_bin`]). Returns what was sent.
pub fn delete_project(file: &Path, remove: impl FnOnce(&[PathBuf]) -> Result<(), String>) -> Result<Vec<PathBuf>, String> {
    let files = companions(file);
    if files.is_empty() {
        return Ok(files);
    }
    remove(&files)?;
    Ok(files)
}

/// Moves `paths` to the Recycle Bin. Windows asks before deleting for good what cannot go there
/// (a network drive), and nothing else.
pub fn to_recycle_bin(paths: &[PathBuf]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW};
    if paths.is_empty() {
        return Ok(());
    }
    // A list of paths, each ended by a 0, and the list by another.
    let mut from: Vec<u16> = Vec::new();
    for path in paths {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        from.extend(absolute.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    let mut operation = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: from.as_ptr(), fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING) as u16, ..Default::default() };
    // SAFETY: `operation` points at `from`, a double-0-ended list that outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 {
        return Err(format!("moving to the Recycle Bin failed (code {code:#x})"));
    }
    if operation.fAnyOperationsAborted != 0 {
        return Err("moving to the Recycle Bin was cancelled".to_owned());
    }
    Ok(())
}

/// Opens Explorer on the folder of `file`, with `file` selected.
pub fn reveal(file: &Path) -> Result<(), String> {
    let mut argument = std::ffi::OsString::from("/select,");
    argument.push(file.as_os_str());
    std::process::Command::new("explorer.exe").arg(argument).spawn().map(|_| ()).map_err(|e| format!("opening Explorer failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("gpufx-project-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A project `p` with a bundle holding a clip, a packed copy and a `.bak`, reading one more
    /// file from outside its bundle.
    fn project(folder: &Path) -> (PathBuf, PathBuf) {
        let outside = folder.join("outside.mp4");
        fs::write(&outside, b"outside").unwrap();
        fs::create_dir_all(folder.join("p.bundle/media/video")).unwrap();
        fs::write(folder.join("p.bundle/media/video/a.mp4"), b"inside").unwrap();
        let file = folder.join("p.json.gpufxproj");
        let text = format!(r#"{{"tracks":[{{"clips":[{{"source":"p.bundle/media/video/a.mp4"}},{{"source":"P.bundle\\media\\video\\a.mp4"}},{{"source":{:?}}},{{"source":"p.bundles/x.mp4"}}]}}]}}"#, outside.to_string_lossy());
        fs::write(&file, text).unwrap();
        fs::write(backup_path(&file), b"{}").unwrap();
        fs::write(folder.join("p.zip.gpufxproj"), b"PK\x05\x06").unwrap();
        (file, outside)
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn the_files_of_a_project_and_their_size() {
        let folder = folder("size");
        let (file, _) = project(&folder);
        let found: Vec<String> = companions(&file).iter().map(|path| path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(found, ["p.json.gpufxproj", "p.json.gpufxproj.bak", "p.zip.gpufxproj", "p.bundle"]);
        let json = fs::metadata(&file).unwrap().len();
        assert_eq!(disk_size(&file), json + 4 + 6, "the project, its packed copy and its bundle, not the .bak nor the media outside");
        assert_eq!(companions(&folder.join("p.zip.gpufxproj")).len(), 4, "the packed copy finds the same files");
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_rename_moves_every_file_and_points_the_project_at_the_renamed_bundle() {
        let folder = folder("rename");
        let (file, outside) = project(&folder);
        assert!(rename(&file, "  a/b ").is_err(), "a name with a separator is refused");
        let renamed = rename(&file, " Trip ").unwrap();
        assert_eq!(renamed, folder.join("Trip.json.gpufxproj"));
        assert_eq!(names(&folder), ["Trip.bundle", "Trip.json.gpufxproj", "Trip.json.gpufxproj.bak", "Trip.zip.gpufxproj", "outside.mp4"]);
        let text = fs::read_to_string(&renamed).unwrap();
        assert!(text.contains("Trip.bundle/media/video/a.mp4") && text.contains(r"Trip.bundle\\media\\video\\a.mp4"), "{text}");
        assert!(text.contains("p.bundles/x.mp4"), "only the bundle folder itself is renamed: {text}");
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        fs::write(folder.join("Other.zip.gpufxproj"), b"x").unwrap();
        assert!(rename(&renamed, "Other").unwrap_err().contains("already exists"));
        assert!(renamed.is_file() && folder.join("Trip.bundle").is_dir(), "a refused rename moves nothing");
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_duplicate_copies_the_project_and_its_bundle_under_the_next_free_number() {
        let folder = folder("duplicate");
        let (file, _) = project(&folder);
        let copy = duplicate(&file).unwrap();
        assert_eq!(copy, folder.join("p (2).json.gpufxproj"));
        assert_eq!(fs::read(folder.join("p (2).bundle/media/video/a.mp4")).unwrap(), b"inside");
        assert!(folder.join("p (2).zip.gpufxproj").is_file() && !folder.join("p (2).json.gpufxproj.bak").exists());
        assert!(fs::read_to_string(&copy).unwrap().contains("p (2).bundle/media/video/a.mp4"));
        assert!(fs::read_to_string(&file).unwrap().contains("\"p.bundle/media/video/a.mp4\""), "the original is left alone");
        assert_eq!(duplicate(&file).unwrap(), folder.join("p (3).json.gpufxproj"));
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn deleting_a_project_sends_its_own_files_and_never_the_media_outside_its_bundle() {
        let folder = folder("delete");
        let (file, outside) = project(&folder);
        let mut sent = Vec::new();
        delete_project(&file, |paths| {
            sent = paths.to_vec();
            paths.iter().try_for_each(|path| if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }).map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(sent.len(), 4);
        assert!(!sent.contains(&outside));
        assert_eq!(names(&folder), ["outside.mp4"]);
        assert!(delete_project(&file, |_| Err("not called".to_owned())).unwrap().is_empty(), "nothing left to send");
        let _ = fs::remove_dir_all(&folder);
    }
}
