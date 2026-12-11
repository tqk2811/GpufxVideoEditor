//! The projects opened or saved lately, kept in `%LOCALAPPDATA%\gpufx-editor\recent.json` for the
//! launcher and File > Open recent (see `docs/plans/spec-launcher-vi.md`).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The most projects the history keeps.
pub const MAX_ENTRIES: usize = 100;
/// How many the File menu lists.
pub const MENU_ENTRIES: usize = 10;
const FILE: &str = "recent.json";

/// One project of the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub path: PathBuf,
    /// Seconds since the Unix epoch.
    pub last_opened: u64,
    /// The thumbnail picture, once there is one (not made yet).
    #[serde(default)]
    pub thumbnail: Option<PathBuf>,
}

impl RecentEntry {
    /// The name shown: the file name without the project extensions.
    pub fn name(&self) -> String {
        project_name(&self.path)
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }
}

/// The name of the project in `path`: its file name without `.json.gpufxproj`, `.zip.gpufxproj`
/// or `.json`.
pub fn project_name(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = name.to_lowercase();
    for suffix in [crate::project_zip::PROJECT_EXTENSION, crate::project_zip::ARCHIVE_EXTENSION, ".json"] {
        if lower.ends_with(suffix) && lower.len() > suffix.len() {
            if let Some(stem) = name.get(..name.len() - suffix.len()) {
                return stem.to_owned();
            }
        }
    }
    name
}

/// `%LOCALAPPDATA%\gpufx-editor\recent.json`, when the variable is set.
pub fn default_file() -> Option<PathBuf> {
    crate::project_file::user_package_root().map(|root| root.join(FILE))
}

/// `path` made absolute, with `\` separators and without `.` parts, for storing and comparing.
pub fn normalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(absolute.to_string_lossy().replace('/', "\\"))
}

/// The key two paths of one file share: Windows file names do not tell case apart.
fn key(path: &Path) -> String {
    normalize(path).to_string_lossy().to_lowercase()
}

/// The history, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentList {
    entries: Vec<RecentEntry>,
}

impl RecentList {
    pub fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }

    /// Reads `file`; a missing or unreadable one is an empty history. What it holds is put in
    /// order again, so a file edited by hand still has no doubles and no more than the limit.
    pub fn load(file: &Path) -> Self {
        let entries: Vec<RecentEntry> = std::fs::read(file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let mut list = Self::default();
        let mut sorted = entries;
        sorted.sort_by_key(|entry| entry.last_opened);
        for entry in sorted {
            list.insert(entry);
        }
        list
    }

    /// Writes the history to `file`, through a temporary file so a crash never leaves half of it.
    pub fn save(&self, file: &Path) -> Result<(), String> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(|e| format!("creating {} failed: {e}", folder.display()))?;
        }
        let text = serde_json::to_string_pretty(&self.entries).map_err(|e| e.to_string())?;
        let temporary = file.with_extension("json.tmp");
        std::fs::write(&temporary, text).map_err(|e| format!("writing {} failed: {e}", temporary.display()))?;
        std::fs::rename(&temporary, file).map_err(|e| format!("replacing {} failed: {e}", file.display()))
    }

    /// Puts `path` first, opened at `now`: a path already listed (in any case or spelling) moves up,
    /// and the oldest beyond [`MAX_ENTRIES`] drop out.
    pub fn touch(&mut self, path: &Path, now: u64) {
        let thumbnail = self.position(path).and_then(|index| self.entries[index].thumbnail.clone());
        self.insert(RecentEntry { path: normalize(path), last_opened: now, thumbnail });
    }

    fn insert(&mut self, entry: RecentEntry) {
        let entry = RecentEntry { path: normalize(&entry.path), ..entry };
        if let Some(index) = self.position(&entry.path) {
            self.entries.remove(index);
        }
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_ENTRIES);
    }

    /// Takes `path` off the history; the file stays.
    pub fn remove(&mut self, path: &Path) -> bool {
        match self.position(path) {
            Some(index) => {
                self.entries.remove(index);
                true
            }
            None => false,
        }
    }

    fn position(&self, path: &Path) -> Option<usize> {
        let wanted = key(path);
        self.entries.iter().position(|entry| key(&entry.path) == wanted)
    }
}

/// Reads the history in `file`, records `path` as opened now and writes it back.
pub fn record(file: &Path, path: &Path, now: u64) -> Result<RecentList, String> {
    let mut list = RecentList::load(file);
    list.touch(path, now);
    list.save(file)?;
    Ok(list)
}

/// Reads the history in `file`, takes `path` off it and writes it back.
pub fn forget(file: &Path, path: &Path) -> Result<RecentList, String> {
    let mut list = RecentList::load(file);
    if list.remove(path) {
        list.save(file)?;
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("gpufx-recent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn touching_puts_the_project_first_and_keeps_one_entry_per_file() {
        let mut list = RecentList::default();
        list.touch(Path::new(r"D:\work\a.json.gpufxproj"), 1);
        list.touch(Path::new(r"D:\work\b.json.gpufxproj"), 2);
        list.touch(Path::new(r"d:/WORK/./A.json.gpufxproj"), 3);
        let paths: Vec<_> = list.entries().iter().map(|entry| entry.path.clone()).collect();
        assert_eq!(paths, vec![PathBuf::from(r"d:\WORK\A.json.gpufxproj"), PathBuf::from(r"D:\work\b.json.gpufxproj")], "same file in another case or spelling is one entry");
        assert_eq!(list.entries()[0].last_opened, 3);
    }

    #[test]
    fn the_history_keeps_the_newest_hundred() {
        let mut list = RecentList::default();
        for index in 0..(MAX_ENTRIES as u64 + 5) {
            list.touch(&PathBuf::from(format!(r"D:\p\{index}.json.gpufxproj")), index);
        }
        assert_eq!(list.entries().len(), MAX_ENTRIES);
        assert_eq!(list.entries()[0].path, PathBuf::from(r"D:\p\104.json.gpufxproj"));
        assert_eq!(list.entries().last().unwrap().path, PathBuf::from(r"D:\p\5.json.gpufxproj"));
    }

    #[test]
    fn the_history_survives_a_save_and_a_hand_edited_file_is_put_in_order() {
        let folder = folder("roundtrip");
        let file = folder.join(FILE);
        assert!(RecentList::load(&file).entries().is_empty(), "no file: empty history");
        let list = record(&file, Path::new(r"D:\a.json.gpufxproj"), 10).unwrap();
        assert_eq!(RecentList::load(&file), list);
        std::fs::write(&file, r#"[{"path":"D:\\a.json.gpufxproj","last_opened":1},{"path":"d:\\A.json.gpufxproj","last_opened":5},{"path":"D:\\b.json.gpufxproj","last_opened":3}]"#).unwrap();
        let loaded = RecentList::load(&file);
        let found: Vec<_> = loaded.entries().iter().map(|entry| (entry.path.clone(), entry.last_opened)).collect();
        assert_eq!(found, vec![(PathBuf::from(r"d:\A.json.gpufxproj"), 5), (PathBuf::from(r"D:\b.json.gpufxproj"), 3)]);
        std::fs::write(&file, "not json").unwrap();
        assert!(RecentList::load(&file).entries().is_empty(), "a broken file is an empty history");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_missing_file_stays_listed_until_forgotten() {
        let folder = folder("missing");
        let file = folder.join(FILE);
        let project = folder.join("gone.json.gpufxproj");
        std::fs::write(&project, "{}").unwrap();
        let list = record(&file, &project, 1).unwrap();
        assert!(list.entries()[0].exists());
        std::fs::remove_file(&project).unwrap();
        let list = RecentList::load(&file);
        assert_eq!(list.entries().len(), 1, "a file that is gone stays in the list, shown as not found");
        assert!(!list.entries()[0].exists());
        assert!(forget(&file, &project).unwrap().entries().is_empty());
        assert!(RecentList::load(&file).entries().is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_name_drops_the_project_extensions() {
        assert_eq!(project_name(Path::new(r"D:\a\My film.json.gpufxproj")), "My film");
        assert_eq!(project_name(Path::new(r"D:\a\Packed.ZIP.gpufxproj")), "Packed");
        assert_eq!(project_name(Path::new(r"D:\a\old.json")), "old");
    }
}
