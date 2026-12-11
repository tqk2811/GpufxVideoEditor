//! What the launcher decides without a window: whether the editor starts on it, and the frame
//! sizes a new project offers (see `docs/plans/spec-launcher-vi.md`). It is drawn by
//! `ui::launcher`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// How the editor window starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Startup {
    /// No project given: the launcher.
    Launcher,
    /// A project given on the command line, opened at once.
    Open(PathBuf),
}

/// How the editor starts with `arguments` (those after the program). The first one that is not a
/// switch is the project: a file is opened, a folder opens its newest project file. Anything else
/// (no argument, a folder with no project, a path that is not there) starts on the launcher;
/// opening a file that is there but is no project says why in the editor.
pub fn startup(arguments: &[OsString]) -> Startup {
    let Some(argument) = arguments.iter().find(|argument| !argument.to_string_lossy().starts_with("--")) else { return Startup::Launcher };
    let path = PathBuf::from(argument);
    if path.is_file() {
        return Startup::Open(path);
    }
    if path.is_dir() {
        return newest_project_in(&path).map_or(Startup::Launcher, Startup::Open);
    }
    Startup::Launcher
}

/// Whether `path` names a project file by its extension.
pub fn is_project_file(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    name.ends_with(crate::project_zip::PROJECT_EXTENSION) || name.ends_with(crate::project_zip::ARCHIVE_EXTENSION)
}

/// The project file in `folder` (not below it) changed last.
fn newest_project_in(folder: &Path) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()) && is_project_file(&entry.path()))
        .max_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).ok())
        .map(|entry| entry.path())
}

/// The frame shapes Project new offers, as (width, height) at 1080 lines on the short side.
pub const FRAME_CHOICES: [(&str, u32, u32); 4] = [("9:16", 1080, 1920), ("16:9", 1920, 1080), ("1:1", 1080, 1080), ("4:5", 1080, 1350)];

/// A custom frame size made even, as the encoders need, and kept to 16..=8192.
pub fn custom_frame(width: u32, height: u32) -> (u32, u32) {
    let fit = |value: u32| (value.clamp(16, 8192) / 2) * 2;
    (fit(width), fit(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("gpufx-launcher-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn no_project_starts_on_the_launcher() {
        assert_eq!(startup(&[]), Startup::Launcher);
        assert_eq!(startup(&["--some-switch".into()]), Startup::Launcher);
        assert_eq!(startup(&[r"Z:\surely\not\here.json.gpufxproj".into()]), Startup::Launcher, "a path that is not there");
    }

    #[test]
    fn a_project_file_or_folder_skips_the_launcher() {
        let folder = folder("args");
        let older = folder.join("old.json.gpufxproj");
        let newer = folder.join("new.zip.gpufxproj");
        std::fs::write(&older, "{}").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&newer, "{}").unwrap();
        std::fs::write(folder.join("notes.txt"), "x").unwrap();
        assert_eq!(startup(&[older.clone().into()]), Startup::Open(older.clone()));
        assert_eq!(startup(&["--flag".into(), older.clone().into()]), Startup::Open(older), "switches are skipped");
        assert_eq!(startup(&[folder.clone().into()]), Startup::Open(newer), "a folder opens its newest project");
        let empty = folder.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(startup(&[empty.into()]), Startup::Launcher, "a folder with no project");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_custom_frame_is_even_and_bounded() {
        assert_eq!(custom_frame(1081, 3), (1080, 16));
        assert_eq!(custom_frame(100_000, 720), (8192, 720));
    }
}
