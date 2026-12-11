//! What the user chose for this machine, in a file of their own and never in a project.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::i18n::Language;
use crate::dock::DockLayout;
use crate::proxy::ProxyMode;
use crate::ui::theme::ThemeChoice;

const FOLDER: &str = "gpufx-editor";
const FILE: &str = "settings.json";
const LANGUAGE_KEY: &str = "language";
const DOCK_KEY: &str = "dock_layout";
const THEME_KEY: &str = "theme";
const MCP_KEY: &str = "mcp_server";
const AUTOSAVE_KEY: &str = "autosave_seconds";
const PROXY_KEY: &str = "proxy_preview";
const TRACK_HEIGHT_KEY: &str = "track_height";
const LAUNCHER_LIST_KEY: &str = "launcher_list_view";

/// `%APPDATA%\gpufx-editor\settings.json`, when the variable is set.
pub fn settings_file() -> Option<PathBuf> {
    let folder = std::env::var_os("APPDATA").filter(|value| !value.is_empty())?;
    Some(PathBuf::from(folder).join(FOLDER).join(FILE))
}

/// What is on disk for the settings.
enum Stored {
    Missing,
    Usable(Map<String, Value>),
    /// The file could be read but holds no settings.
    Corrupt,
    Unreadable(std::io::Error),
}

fn stored_settings(file: &Path) -> Stored {
    match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::Missing,
        Err(e) => Stored::Unreadable(e),
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(settings)) => Stored::Usable(settings),
            _ => Stored::Corrupt,
        },
    }
}

/// The settings to go by. Whatever cannot be read counts as nothing chosen.
fn read_settings(file: &Path) -> Map<String, Value> {
    match stored_settings(file) {
        Stored::Usable(settings) => settings,
        Stored::Missing | Stored::Corrupt | Stored::Unreadable(_) => Map::new(),
    }
}

/// Where a corrupt settings file is kept once a save replaces it.
fn set_aside_file(file: &Path) -> PathBuf {
    file.with_extension("json.bad")
}

/// The settings a save starts from. A corrupt file is kept aside, and one that cannot be read
/// stops the save, so nothing the user chose is overwritten by a partial file.
fn settings_to_update(file: &Path) -> Result<Map<String, Value>, String> {
    match stored_settings(file) {
        Stored::Missing => Ok(Map::new()),
        Stored::Usable(settings) => Ok(settings),
        Stored::Unreadable(e) => Err(format!("reading {} failed: {e}", file.display())),
        Stored::Corrupt => {
            let aside = set_aside_file(file);
            std::fs::rename(file, &aside).map_err(|e| format!("keeping the corrupt {} failed: {e}", file.display()))?;
            eprintln!("gpufx-editor: {} was corrupt and is kept as {}", file.display(), aside.display());
            Ok(Map::new())
        }
    }
}

/// The language saved in `file`, if it names one the editor has.
fn saved_language(file: &Path) -> Option<Language> {
    read_settings(file).get(LANGUAGE_KEY).and_then(Value::as_str).and_then(Language::from_code)
}

/// The language saved in `file`, or English when the user has not chosen one.
fn language_or_default(file: Option<&Path>) -> Language {
    file.and_then(saved_language).unwrap_or_default()
}

/// The language to start in: the saved choice, else English.
pub fn startup_language() -> Language {
    language_or_default(settings_file().as_deref())
}

/// The temporary file of this process, so that another editor saving at the same moment has its
/// own and a failure here cannot delete it.
fn temporary_file(file: &Path) -> PathBuf {
    file.with_extension(format!("json.{}.tmp", std::process::id()))
}

/// Records `value` under `key` in `file`, keeping any other setting.
fn write_setting(file: &Path, key: &str, value: Value) -> Result<(), String> {
    let mut settings = settings_to_update(file)?;
    settings.insert(key.to_owned(), value);
    replace_file(file, &serde_json::to_string_pretty(&Value::Object(settings)).map_err(|e| e.to_string())?)
}

/// Writes `text` to `file` through a temporary file.
fn replace_file(file: &Path, text: &str) -> Result<(), String> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    let temporary = temporary_file(file);
    std::fs::write(&temporary, text).and_then(|()| std::fs::rename(&temporary, file)).map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        e.to_string()
    })
}

fn write_language(file: &Path, language: Language) -> Result<(), String> {
    write_setting(file, LANGUAGE_KEY, json!(language.code()))
}

/// Saves the choice in the settings file of this user.
pub fn save_language(language: Language) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_language(&file, language)
}

/// The theme saved in `file`. Missing, or a name the editor does not know, follows the system.
fn saved_theme(file: &Path) -> ThemeChoice {
    read_settings(file).get(THEME_KEY).and_then(Value::as_str).and_then(ThemeChoice::from_code).unwrap_or_default()
}

fn write_theme(file: &Path, choice: ThemeChoice) -> Result<(), String> {
    write_setting(file, THEME_KEY, json!(choice.code()))
}

/// The theme to start with: the saved choice, else the system's.
pub fn startup_theme() -> ThemeChoice {
    settings_file().map_or_else(ThemeChoice::default, |file| saved_theme(&file))
}

/// Saves the choice in the settings file of this user.
pub fn save_theme(choice: ThemeChoice) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_theme(&file, choice)
}

/// The dock layout saved in `file`, if it can be used.
fn saved_dock_layout(file: &Path) -> Option<DockLayout> {
    read_settings(file).get(DOCK_KEY).and_then(DockLayout::from_json)
}

fn write_dock_layout(file: &Path, layout: &DockLayout) -> Result<(), String> {
    write_setting(file, DOCK_KEY, layout.to_json())
}

/// The dock layout to start with: the saved one, else the default.
pub fn startup_dock_layout() -> DockLayout {
    settings_file().and_then(|file| saved_dock_layout(&file)).unwrap_or_default()
}

/// Saves the dock layout in the settings file of this user.
pub fn save_dock_layout(layout: &DockLayout) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_dock_layout(&file, layout)
}

/// The MCP server of the window: off until the user turns it on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSettings {
    pub enabled: bool,
    /// The IP address it listens on, as typed: `127.0.0.1` keeps it on this machine.
    pub bind: String,
    pub port: u16,
    /// Empty: no authentication. Kept in the settings file as plain text.
    pub token: String,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self { enabled: false, bind: "127.0.0.1".to_owned(), port: crate::mcp::DEFAULT_PORT, token: String::new() }
    }
}

impl McpSettings {
    fn from_json(value: &Value) -> Self {
        let default = Self::default();
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            enabled: value.get("enabled").and_then(Value::as_bool).unwrap_or(default.enabled),
            bind: text("bind").filter(|bind| !bind.trim().is_empty()).unwrap_or(default.bind),
            port: value.get("port").and_then(Value::as_u64).and_then(|port| u16::try_from(port).ok()).unwrap_or(default.port),
            token: text("token").unwrap_or(default.token),
        }
    }

    fn to_json(&self) -> Value {
        json!({ "enabled": self.enabled, "bind": self.bind, "port": self.port, "token": self.token })
    }
}

fn saved_mcp(file: &Path) -> McpSettings {
    read_settings(file).get(MCP_KEY).map(McpSettings::from_json).unwrap_or_default()
}

pub fn startup_mcp() -> McpSettings {
    settings_file().map_or_else(McpSettings::default, |file| saved_mcp(&file))
}

pub fn save_mcp(settings: &McpSettings) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_setting(&file, MCP_KEY, settings.to_json())
}

/// How often a changed project is autosaved, in seconds; zero is off. The default until chosen.
fn saved_autosave_seconds(file: &Path) -> u64 {
    read_settings(file).get(AUTOSAVE_KEY).and_then(Value::as_u64).unwrap_or(crate::recovery::DEFAULT_INTERVAL_SECS)
}

pub fn startup_autosave_seconds() -> u64 {
    settings_file().map_or(crate::recovery::DEFAULT_INTERVAL_SECS, |file| saved_autosave_seconds(&file))
}

pub fn save_autosave_seconds(seconds: u64) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_setting(&file, AUTOSAVE_KEY, json!(seconds))
}

/// Which sources the preview decodes from a proxy; Off until chosen.
fn saved_proxy_mode(file: &Path) -> ProxyMode {
    read_settings(file).get(PROXY_KEY).and_then(Value::as_str).and_then(ProxyMode::from_code).unwrap_or_default()
}

pub fn startup_proxy_mode() -> ProxyMode {
    settings_file().map_or_else(ProxyMode::default, |file| saved_proxy_mode(&file))
}

pub fn save_proxy_mode(mode: ProxyMode) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_setting(&file, PROXY_KEY, json!(mode.code()))
}

/// The track row height chosen with Alt + wheel, if one was saved.
fn saved_track_height(file: &Path) -> Option<f64> {
    read_settings(file).get(TRACK_HEIGHT_KEY).and_then(Value::as_f64).filter(|height| height.is_finite() && *height > 0.0)
}

pub fn startup_track_height() -> Option<f64> {
    settings_file().and_then(|file| saved_track_height(&file))
}

pub fn save_track_height(height: f64) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_setting(&file, TRACK_HEIGHT_KEY, json!(height))
}

/// Whether the launcher lists its projects in rows rather than a grid of cards; a grid until chosen.
fn saved_launcher_list(file: &Path) -> bool {
    read_settings(file).get(LAUNCHER_LIST_KEY).and_then(Value::as_bool).unwrap_or(false)
}

pub fn startup_launcher_list() -> bool {
    settings_file().is_some_and(|file| saved_launcher_list(&file))
}

pub fn save_launcher_list(list: bool) -> Result<(), String> {
    let file = settings_file().ok_or("APPDATA is not set")?;
    write_setting(&file, LAUNCHER_LIST_KEY, json!(list))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_shows_a_grid_until_the_list_is_chosen() {
        let file = temp_file("launcher-list");
        assert!(!saved_launcher_list(&file));
        write_setting(&file, LAUNCHER_LIST_KEY, json!(true)).unwrap();
        assert!(saved_launcher_list(&file));
        write_setting(&file, LAUNCHER_LIST_KEY, json!("rows")).unwrap();
        assert!(!saved_launcher_list(&file), "unusable counts as not chosen");
    }

    #[test]
    fn autosave_runs_every_minute_until_chosen_and_zero_turns_it_off() {
        let file = temp_file("autosave");
        assert_eq!(saved_autosave_seconds(&file), 60);
        write_setting(&file, AUTOSAVE_KEY, json!(0)).unwrap();
        assert_eq!(saved_autosave_seconds(&file), 0);
        write_setting(&file, AUTOSAVE_KEY, json!(300)).unwrap();
        assert_eq!(saved_autosave_seconds(&file), 300);
        write_setting(&file, AUTOSAVE_KEY, json!("soon")).unwrap();
        assert_eq!(saved_autosave_seconds(&file), 60, "unusable counts as not chosen");
    }

    #[test]
    fn proxy_preview_is_off_until_chosen_and_a_choice_is_read_back() {
        let file = temp_file("proxy");
        assert_eq!(saved_proxy_mode(&file), ProxyMode::Off);
        write_setting(&file, PROXY_KEY, json!(ProxyMode::Auto.code())).unwrap();
        assert_eq!(saved_proxy_mode(&file), ProxyMode::Auto);
        write_setting(&file, PROXY_KEY, json!("always")).unwrap();
        assert_eq!(saved_proxy_mode(&file), ProxyMode::Off, "unknown counts as not chosen");
    }

    #[test]
    fn the_mcp_server_is_off_on_loopback_until_chosen_and_a_choice_is_read_back() {
        let file = temp_file("mcp");
        assert_eq!(saved_mcp(&file), McpSettings::default());
        assert!(!McpSettings::default().enabled);
        assert_eq!(McpSettings::default().bind, "127.0.0.1");
        let chosen = McpSettings { enabled: true, bind: "0.0.0.0".to_owned(), port: 50123, token: "secret".to_owned() };
        write_setting(&file, MCP_KEY, chosen.to_json()).unwrap();
        write_language(&file, Language::ENGLISH).unwrap();
        assert_eq!(saved_mcp(&file), chosen, "saving another setting keeps it");
        write_setting(&file, MCP_KEY, json!({ "enabled": true, "port": 70000, "bind": "" })).unwrap();
        let partial = saved_mcp(&file);
        assert_eq!((partial.enabled, partial.port, partial.bind.as_str()), (true, crate::mcp::DEFAULT_PORT, "127.0.0.1"), "unusable fields fall back");
    }

    #[test]
    fn the_theme_follows_the_system_until_chosen_and_a_choice_is_read_back() {
        let file = temp_file("theme");
        assert_eq!(saved_theme(&file), ThemeChoice::System, "no file");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"language":"vi"}"#).unwrap();
        assert_eq!(saved_theme(&file), ThemeChoice::System, "missing key");
        for choice in ThemeChoice::ALL {
            write_theme(&file, choice).unwrap();
            assert_eq!(saved_theme(&file), choice);
        }
        assert_eq!(saved_language(&file), Some(Language::from_code("vi").unwrap()), "saving the theme keeps the language");
        write_language(&file, Language::ENGLISH).unwrap();
        assert_eq!(saved_theme(&file), ThemeChoice::Light, "saving the language keeps the theme");
    }

    #[test]
    fn an_unknown_or_mistyped_theme_follows_the_system() {
        let file = temp_file("theme-bad");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for text in [r#"{"theme":"sepia"}"#, r#"{"theme":3}"#, r#"{"theme":null}"#, "not json"] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(saved_theme(&file), ThemeChoice::System, "{text}");
        }
    }

    #[test]
    fn saving_the_theme_keeps_other_settings() {
        let file = temp_file("theme-other");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"other":1,"track_height":90.0}"#).unwrap();
        write_theme(&file, ThemeChoice::Dark).unwrap();
        assert_eq!(read_settings(&file).get("other"), Some(&json!(1)));
        assert_eq!(saved_track_height(&file), Some(90.0));
        assert_eq!(read_settings(&file).get("theme"), Some(&json!("dark")));
    }

    #[test]
    fn a_saved_track_height_is_read_back_and_unusable_counts_as_none() {
        let file = temp_file("track-height");
        assert_eq!(saved_track_height(&file), None);
        write_setting(&file, TRACK_HEIGHT_KEY, json!(100.0)).unwrap();
        assert_eq!(saved_track_height(&file), Some(100.0));
        write_setting(&file, TRACK_HEIGHT_KEY, json!("tall")).unwrap();
        assert_eq!(saved_track_height(&file), None);
    }

    fn temp_file(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("gpufx-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder.join(FILE)
    }

    #[test]
    fn the_first_run_is_english_and_a_saved_choice_wins() {
        let file = temp_file("first-run");
        assert_eq!(language_or_default(Some(&file)), Language::ENGLISH);
        assert_eq!(language_or_default(None), Language::ENGLISH);
        write_language(&file, Language::from_code("vi").unwrap()).unwrap();
        assert_eq!(language_or_default(Some(&file)), Language::from_code("vi").unwrap());
    }

    #[test]
    fn the_dock_layout_is_read_back_and_keeps_other_settings() {
        let file = temp_file("dock");
        assert!(saved_dock_layout(&file).is_none());
        let mut layout = DockLayout::default();
        layout.toggle(crate::dock::Tab::Inspector);
        write_dock_layout(&file, &layout).unwrap();
        assert_eq!(saved_dock_layout(&file).map(|saved| saved.shape()), Some(layout.shape()));
        write_language(&file, Language::from_code("vi").unwrap()).unwrap();
        assert_eq!(saved_dock_layout(&file).map(|saved| saved.shape()), Some(layout.shape()), "saving the language keeps the layout");
        write_dock_layout(&file, &DockLayout::default()).unwrap();
        assert_eq!(saved_language(&file), Some(Language::from_code("vi").unwrap()), "saving the layout keeps the language");
    }

    #[test]
    fn an_unusable_dock_layout_counts_as_none() {
        let file = temp_file("dock-bad");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for text in [r#"{"dock_layout":"wide"}"#, r#"{"dock_layout":3}"#, r#"{"dock_layout":{"surfaces":[]}}"#] {
            std::fs::write(&file, text).unwrap();
            assert!(saved_dock_layout(&file).is_none(), "{text}");
        }
    }

    #[test]
    fn a_saved_language_is_read_back() {
        let file = temp_file("round-trip");
        assert_eq!(saved_language(&file), None);
        write_language(&file, Language::from_code("vi").unwrap()).unwrap();
        assert_eq!(saved_language(&file), Some(Language::from_code("vi").unwrap()));
        write_language(&file, Language::ENGLISH).unwrap();
        assert_eq!(saved_language(&file), Some(Language::ENGLISH));
    }

    #[test]
    fn a_broken_or_unknown_file_counts_as_no_choice() {
        let file = temp_file("broken");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(saved_language(&file), None);
        std::fs::write(&file, r#"{"language":"xx"}"#).unwrap();
        assert_eq!(saved_language(&file), None);
    }

    #[test]
    fn a_failed_save_removes_only_the_temporary_file_of_this_process() {
        let file = temp_file("foreign");
        // A folder at the path of the file makes the final rename fail.
        std::fs::create_dir_all(&file).unwrap();
        let foreign = file.with_extension("json.tmp");
        std::fs::write(&foreign, "another editor").unwrap();
        assert!(replace_file(&file, "{}").is_err());
        assert_eq!(std::fs::read_to_string(&foreign).unwrap(), "another editor");
        assert!(!temporary_file(&file).exists());
    }

    #[test]
    fn a_save_keeps_a_corrupt_file_aside_and_writes_a_new_one() {
        let file = temp_file("corrupt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{ not json").unwrap();
        write_language(&file, Language::from_code("vi").unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(set_aside_file(&file)).unwrap(), "{ not json");
        assert_eq!(saved_language(&file), Some(Language::from_code("vi").unwrap()));
    }

    #[test]
    fn json_that_holds_no_settings_is_corrupt_too() {
        let file = temp_file("not-an-object");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "[1,2]").unwrap();
        write_language(&file, Language::ENGLISH).unwrap();
        assert_eq!(std::fs::read_to_string(set_aside_file(&file)).unwrap(), "[1,2]");
    }

    #[test]
    fn a_save_stops_when_the_file_cannot_be_read_and_leaves_it_alone() {
        let file = temp_file("locked");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"other":1}"#).unwrap();
        // Shared for deletion only: reading fails, but a rename over it would succeed.
        let lock = std::os::windows::fs::OpenOptionsExt::share_mode(&mut std::fs::OpenOptions::new(), 4).read(true).open(&file).unwrap();
        assert!(write_language(&file, Language::from_code("vi").unwrap()).is_err());
        drop(lock);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"other":1}"#);
        assert!(!set_aside_file(&file).exists());
    }

    #[test]
    fn a_missing_file_is_simply_created() {
        let file = temp_file("missing");
        write_language(&file, Language::from_code("vi").unwrap()).unwrap();
        assert_eq!(saved_language(&file), Some(Language::from_code("vi").unwrap()));
        assert!(!set_aside_file(&file).exists());
    }

    #[test]
    fn saving_keeps_other_settings() {
        let file = temp_file("other");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"other":1}"#).unwrap();
        write_language(&file, Language::from_code("vi").unwrap()).unwrap();
        assert_eq!(read_settings(&file).get("other"), Some(&json!(1)));
    }
}
