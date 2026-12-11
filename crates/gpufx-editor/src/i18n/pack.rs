//! The translations a package brings: `i18n/<code>.json` at the root of its folder. For a gpufx
//! effect package, that folder is the editor's wrapper around it, never the gpufx package itself.
//!
//! ```json
//! {"name": "...", "description": "...", "tags": ["..."],
//!  "params": {"<param name>": {"label": "...", "description": "..."}},
//!  "items": {"<item id>": {"name": "...", "description": "...", "category": "...", "tags": ["..."]}}}
//! ```
//!
//! Every field is optional. What a file lacks, or a language with no file, shows the English text of
//! the manifest, field by field. Item ids are those of the manifest (an animation's id is also the
//! stem of `items/<id>.json`); an effect package has only `params`, keyed by the manifest's
//! parameter name. Searches match every language a pack brings, so a pack is found by its English
//! name and by any translation of it. A file that cannot be read is skipped: a translation never
//! stops a pack from loading.
//!
//! A content pack may also carry `"collection_name": "..."`, the translated name of the collection
//! its manifest names (see [`PackCollection`]).
//!
//! A pack's `i18n/en.json` is ignored: the manifest is its English text.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use crate::search::SearchFields;

/// The folder of a package that holds its language files.
pub const PACK_LANGUAGE_FOLDER: &str = "i18n";
/// A language file of a pack is a few KiB; anything larger is not read.
const MAX_FILE_BYTES: u64 = 1 << 20;
/// More language files than this in one pack are not read.
const MAX_FILES: usize = 64;

/// The translated texts of a pack or of one item, in one language. A missing field is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextSet {
    pub name: Option<String>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub tags: Vec<String>,
}

/// The translated label and description of one parameter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamText {
    pub label: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PackFile {
    pack: TextSet,
    /// The translated `collection_name` of the manifest.
    collection_name: Option<String>,
    params: HashMap<String, ParamText>,
    items: HashMap<String, TextSet>,
}

/// Every language file of one pack, by code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackTranslations {
    files: Vec<(String, PackFile)>,
}

/// The translations of one thing (a pack or an item), by language code, sorted by code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Localized {
    texts: Vec<(String, TextSet)>,
}

/// The translated parameters of an effect package, by language code. Shared: the inspector takes a
/// copy each frame, which copies no text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamTranslations {
    files: Arc<Vec<(String, HashMap<String, ParamText>)>>,
}

fn text_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn tags_of(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|tags| tags.iter().filter_map(|tag| text_of(Some(tag))).collect()).unwrap_or_default()
}

fn text_set(value: &Value) -> TextSet {
    TextSet { name: text_of(value.get("name")), description: text_of(value.get("description")), category: text_of(value.get("category")), tags: tags_of(value.get("tags")) }
}

fn usable_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 32 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn parse_file(text: &str) -> Option<PackFile> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let root = value.as_object()?;
    let params = root
        .get("params")
        .and_then(Value::as_object)
        .map(|params| params.iter().map(|(name, value)| (name.clone(), ParamText { label: text_of(value.get("label")), description: text_of(value.get("description")) })).collect())
        .unwrap_or_default();
    let items = root.get("items").and_then(Value::as_object).map(|items| items.iter().map(|(id, value)| (id.clone(), text_set(value))).collect()).unwrap_or_default();
    Some(PackFile { pack: text_set(&value), collection_name: text_of(value.get("collection_name")), params, items })
}

/// The language code a path inside a pack names, when it is `i18n/<code>.json`.
pub fn language_file_code(path: &str) -> Option<&str> {
    let path = path.strip_prefix("./").unwrap_or(path);
    let (folder, file) = path.split_once(['/', '\\'])?;
    if !folder.eq_ignore_ascii_case(PACK_LANGUAGE_FOLDER) {
        return None;
    }
    let dot = file.len().checked_sub(".json".len()).filter(|&at| file.is_char_boundary(at) && file[at..].eq_ignore_ascii_case(".json"))?;
    let code = &file[..dot];
    usable_code(code).then_some(code)
}

impl PackTranslations {
    /// The language files of `(code, text)`; a file that is not a JSON object is skipped. Codes are
    /// lower-cased, and of two files whose codes differ only in case the first is kept.
    /// `en.json` is skipped: the manifest is the English, so the editor and the agent show the same.
    pub fn from_files(files: impl IntoIterator<Item = (String, String)>) -> Self {
        Self::from_files_with(files, false)
    }

    fn from_files_with(files: impl IntoIterator<Item = (String, String)>, english: bool) -> Self {
        let mut files: Vec<(String, PackFile)> = files.into_iter().filter(|(code, _)| usable_code(code) && (english || !code.eq_ignore_ascii_case(crate::i18n::catalog::ENGLISH_CODE))).filter_map(|(code, text)| parse_file(&text).map(|file| (code.to_ascii_lowercase(), file))).take(MAX_FILES).collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files.dedup_by(|a, b| a.0 == b.0);
        Self { files }
    }

    /// The files of `<folder>/i18n`.
    pub fn read_folder(folder: &Path) -> Self {
        Self::read_folder_with(folder, false)
    }

    /// The `params` of every file of `<folder>/i18n`, `en.json` included: the labels of the
    /// controls of an audio filter's WASM plugins are keys there, with no English text in the
    /// manifest (spec-audio-wasm-plugin-vi.md).
    pub fn read_folder_params_with_english(folder: &Path) -> ParamTranslations {
        Self::read_folder_with(folder, true).params()
    }

    fn read_folder_with(folder: &Path, english: bool) -> Self {
        let Ok(entries) = std::fs::read_dir(folder.join(PACK_LANGUAGE_FOLDER)) else { return Self::default() };
        let files: Vec<(String, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_name()?.to_str()?.to_owned();
                let code = language_file_code(&format!("{PACK_LANGUAGE_FOLDER}/{name}"))?.to_owned();
                if entry.metadata().ok()?.len() > MAX_FILE_BYTES {
                    return None;
                }
                Some((code, std::fs::read_to_string(&path).ok()?))
            })
            .take(MAX_FILES)
            .collect();
        Self::from_files_with(files, english)
    }

    /// The files of the pack at `path`. A gpufx effect package brings its translations only through
    /// the editor's wrapper folder around it (see [`d3d12_backend::gpufx_wrapper`]): the `i18n/` of
    /// a bare gpufx package, a folder or a `.zip`, is never read.
    pub fn read_package(path: &Path) -> Self {
        if !path.is_dir() || d3d12_backend::classify_folder(path) == d3d12_backend::ManifestKind::BareGpufx {
            return Self::default();
        }
        Self::read_folder(path)
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The codes of the languages the pack brings.
    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|(code, _)| code.as_str())
    }

    /// The pack's own texts.
    pub fn pack(&self) -> Localized {
        Localized { texts: self.files.iter().filter(|(_, file)| file.pack != TextSet::default()).map(|(code, file)| (code.clone(), file.pack.clone())).collect() }
    }

    /// The translated `collection_name`, as the names of a [`Localized`].
    pub fn collection(&self) -> Localized {
        Localized { texts: self.files.iter().filter_map(|(code, file)| file.collection_name.clone().map(|name| (code.clone(), TextSet { name: Some(name), ..TextSet::default() }))).collect() }
    }

    /// The texts of item `id`; an id differing only in case is used when there is no exact one.
    pub fn item(&self, id: &str) -> Localized {
        let texts = self
            .files
            .iter()
            .filter_map(|(code, file)| file.items.get(id).or_else(|| file.items.iter().find(|(key, _)| key.eq_ignore_ascii_case(id)).map(|(_, texts)| texts)).map(|texts| (code.clone(), texts.clone())))
            .collect();
        Localized { texts }
    }

    /// The parameters' texts.
    pub fn params(&self) -> ParamTranslations {
        ParamTranslations { files: Arc::new(self.files.iter().filter(|(_, file)| !file.params.is_empty()).map(|(code, file)| (code.clone(), file.params.clone())).collect()) }
    }
}

impl Localized {
    pub fn is_empty(&self) -> bool {
        self.texts.is_empty()
    }

    /// The codes of the languages translated, by code.
    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.texts.iter().map(|(code, _)| code.as_str())
    }

    /// The texts in language `code`, if the pack brings that language.
    pub fn get(&self, code: &str) -> Option<&TextSet> {
        self.texts.iter().find(|(language, _)| language.eq_ignore_ascii_case(code)).map(|(_, texts)| texts)
    }

    /// The name in `code`, else `english`.
    pub fn name<'a>(&'a self, code: &str, english: &'a str) -> &'a str {
        self.get(code).and_then(|texts| texts.name.as_deref()).unwrap_or(english)
    }

    /// The description in `code`, else `english`.
    pub fn description<'a>(&'a self, code: &str, english: &'a str) -> &'a str {
        self.get(code).and_then(|texts| texts.description.as_deref()).unwrap_or(english)
    }

    /// The category in `code`, else `english`.
    pub fn category<'a>(&'a self, code: &str, english: &'a str) -> &'a str {
        self.get(code).and_then(|texts| texts.category.as_deref()).unwrap_or(english)
    }

    /// The tags in `code`, else `english` when the language has none.
    pub fn tags<'a>(&'a self, code: &str, english: &'a [String]) -> &'a [String] {
        self.get(code).map(|texts| texts.tags.as_slice()).filter(|tags| !tags.is_empty()).unwrap_or(english)
    }

    /// What the agent's list tools add to an item for the editor's language `code`: `{"language",
    /// "name", "description", "category", "tags"}` with only the fields the pack translates, or
    /// `None` for English or a language the pack does not bring. The English fields stay as they are.
    pub fn translation_json(&self, code: &str) -> Option<Value> {
        if code == crate::i18n::catalog::ENGLISH_CODE {
            return None;
        }
        let texts = self.get(code)?;
        let mut json = serde_json::Map::new();
        json.insert("language".to_owned(), Value::from(code));
        for (key, value) in [("name", &texts.name), ("description", &texts.description), ("category", &texts.category)] {
            if let Some(value) = value {
                json.insert(key.to_owned(), Value::from(value.as_str()));
            }
        }
        if !texts.tags.is_empty() {
            json.insert("tags".to_owned(), Value::from(texts.tags.clone()));
        }
        Some(Value::Object(json))
    }

    /// `fields` with every language's names as more names, tags and categories as tags, and
    /// descriptions as the other fields.
    pub fn search<'a>(&'a self, mut fields: SearchFields<'a>) -> SearchFields<'a> {
        for (_, texts) in &self.texts {
            fields.names.extend(texts.name.as_deref());
            fields.tags.extend(texts.category.as_deref().into_iter().chain(texts.tags.iter().map(String::as_str)));
            fields.other.extend(texts.description.as_deref());
        }
        fields
    }
}

impl ParamTranslations {
    fn get(&self, code: &str, param: &str) -> Option<&ParamText> {
        self.files.iter().find(|(language, _)| language.eq_ignore_ascii_case(code)).and_then(|(_, params)| params.get(param))
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The codes of the languages with translated parameters.
    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|(code, _)| code.as_str())
    }

    /// The label of `param` in `code`, if translated.
    pub fn label(&self, code: &str, param: &str) -> Option<&str> {
        self.get(code, param).and_then(|text| text.label.as_deref())
    }

    /// The label of key `key` in `code`, else in English, else `fallback` (the control's id).
    pub fn label_or<'a>(&'a self, code: &str, key: &str, fallback: &'a str) -> &'a str {
        self.label(code, key).or_else(|| self.label(crate::i18n::catalog::ENGLISH_CODE, key)).unwrap_or(fallback)
    }

    /// The translated parameters in `code`, as `{"<param>": {"label", "description"}}` with only the
    /// fields translated, or `None` when there are none.
    pub fn json_for(&self, code: &str) -> Option<Value> {
        let (_, params) = self.files.iter().find(|(language, _)| language.eq_ignore_ascii_case(code))?;
        let mut json = serde_json::Map::new();
        for (name, text) in params {
            let mut entry = serde_json::Map::new();
            if let Some(label) = &text.label {
                entry.insert("label".to_owned(), Value::from(label.as_str()));
            }
            if let Some(description) = &text.description {
                entry.insert("description".to_owned(), Value::from(description.as_str()));
            }
            if !entry.is_empty() {
                json.insert(name.clone(), Value::Object(entry));
            }
        }
        (!json.is_empty()).then_some(Value::Object(json))
    }

    /// The description of `param` in `code`, else `english`.
    pub fn description<'a>(&'a self, code: &str, param: &str, english: &'a str) -> &'a str {
        self.get(code, param).and_then(|text| text.description.as_deref()).unwrap_or(english)
    }
}

/// The collection a content pack belongs to. Each music, sound, sticker, clip animation, text
/// style and subtitle style pack holds one item; the manifest's optional `collection` (an id) and
/// `collection_name` gather the packs cut from one set back together for the lists. A pack without
/// `collection` is a collection of its own, under its id and name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackCollection {
    /// Lower-cased.
    pub id: String,
    pub name: String,
    /// The translated names, from `collection_name` in the pack's language files, or the pack's
    /// own names when it has no collection.
    pub i18n: Localized,
}

impl PackCollection {
    /// The collection of the pack whose manifest is `manifest`, of id `pack_id` and name
    /// `pack_name`. A manifest that is not JSON, or has no usable `collection`, gives the pack's own.
    pub fn from_manifest(manifest: &[u8], pack_id: &str, pack_name: &str, translations: &PackTranslations) -> Self {
        let value: Option<Value> = std::str::from_utf8(manifest).ok().and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok());
        match value.as_ref().and_then(|value| text_of(value.get("collection"))) {
            Some(id) => {
                let name = value.as_ref().and_then(|value| text_of(value.get("collection_name"))).unwrap_or_else(|| id.clone());
                Self { id: id.to_ascii_lowercase(), name, i18n: translations.collection() }
            }
            // The ':' never occurs in a pack id, so a pack alone never joins a collection named like it.
            None => Self { id: format!("pack:{}", pack_id.to_ascii_lowercase()), name: pack_name.to_owned(), i18n: translations.pack() },
        }
    }

    /// [`Self::from_manifest`] with the `manifest.json` of `folder`.
    pub fn read_folder(folder: &Path, pack_id: &str, pack_name: &str, translations: &PackTranslations) -> Self {
        Self::from_manifest(&std::fs::read(folder.join("manifest.json")).unwrap_or_default(), pack_id, pack_name, translations)
    }

    /// The name in language `code`, else the manifest's.
    pub fn display_name(&self, code: &str) -> &str {
        self.i18n.name(code, &self.name)
    }
}

/// `entries` gathered by collection, collections sorted by their name in language `code` (then by
/// id), entries in the order given.
pub fn group_by_collection<'a, T>(entries: impl IntoIterator<Item = (&'a PackCollection, T)>, code: &str) -> Vec<(&'a PackCollection, Vec<T>)> {
    let mut groups: Vec<(&'a PackCollection, Vec<T>)> = Vec::new();
    let mut index: HashMap<&'a str, usize> = HashMap::new();
    for (collection, entry) in entries {
        match index.get(collection.id.as_str()) {
            Some(&at) => groups[at].1.push(entry),
            None => {
                index.insert(collection.id.as_str(), groups.len());
                groups.push((collection, vec![entry]));
            }
        }
    }
    groups.sort_by_cached_key(|(collection, _)| (collection.display_name(code).to_lowercase(), collection.id.clone()));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    const VI: &str = r#"{"name": "Mờ hộp", "tags": ["làm mờ"], "params": {"radius": {"label": "Bán kính"}}, "items": {"Pop": {"name": "Bật ra", "tags": ["bật"]}, "fade": {"description": "Hiện dần"}}}"#;

    fn translations() -> PackTranslations {
        PackTranslations::from_files([("vi".to_owned(), VI.to_owned()), ("fr".to_owned(), r#"{"name": "Flou"}"#.to_owned()), ("xx".to_owned(), "not json".to_owned())])
    }

    #[test]
    fn each_field_falls_back_to_the_english_one_by_one() {
        let translations = translations();
        assert_eq!(translations.codes().collect::<Vec<_>>(), ["fr", "vi"], "a broken file is skipped");
        let pack = translations.pack();
        assert_eq!(pack.name("vi", "Box Blur"), "Mờ hộp");
        assert_eq!(pack.description("vi", "Blurs a box"), "Blurs a box", "no description in vi");
        assert_eq!(pack.name("de", "Box Blur"), "Box Blur", "no file for de");
        assert_eq!(pack.tags("fr", &["blur".to_owned()]), ["blur"], "fr has no tags");
        let pop = translations.item("pop");
        assert_eq!(pop.name("vi", "Pop"), "Bật ra", "the id is matched ignoring case");
        let fade = translations.item("fade");
        assert_eq!((fade.name("vi", "Fade"), fade.description("vi", "")), ("Fade", "Hiện dần"));
        assert!(translations.item("missing").is_empty());
        let params = translations.params();
        assert_eq!(params.label("vi", "radius"), Some("Bán kính"));
        assert_eq!(params.label("vi", "other"), None);
        assert_eq!(params.description("vi", "radius", "Radius in pixels"), "Radius in pixels");
    }

    #[test]
    fn language_codes_ignore_case_in_files_and_lookups() {
        let translations = PackTranslations::from_files([("VI".to_owned(), r#"{"name": "Một", "params": {"a": {"label": "Nhãn"}}}"#.to_owned()), ("vi".to_owned(), r#"{"name": "Hai"}"#.to_owned()), ("pt-BR".to_owned(), r#"{"name": "Três"}"#.to_owned())]);
        assert_eq!(translations.codes().collect::<Vec<_>>(), ["pt-br", "vi"], "codes are lower-cased and a code is kept once");
        let pack = translations.pack();
        assert_eq!(pack.name("pt-br", ""), "Três");
        assert_eq!(pack.name("PT-BR", ""), "Três");
        assert_eq!(pack.name("Vi", ""), "Một");
        assert_eq!(translations.params().label("VI", "a"), Some("Nhãn"));
        assert!(translations.params().json_for("Vi").is_some());
    }

    #[test]
    fn a_copy_of_the_parameter_texts_shares_them_as_the_inspector_takes_one_each_frame() {
        let params = translations().params();
        let copy = params.clone();
        assert!(std::sync::Arc::ptr_eq(&params.files, &copy.files), "a clone copies no text");
        assert_eq!(copy.label("vi", "radius"), Some("Bán kính"));
    }

    #[test]
    fn an_english_file_of_a_pack_is_ignored_as_the_manifest_is_the_english() {
        let translations = PackTranslations::from_files([("EN".to_owned(), r#"{"name": "Other English", "params": {"a": {"label": "A"}}}"#.to_owned()), ("vi".to_owned(), r#"{"name": "Việt"}"#.to_owned())]);
        assert_eq!(translations.codes().collect::<Vec<_>>(), ["vi"]);
        assert_eq!(translations.pack().name("en", "Manifest"), "Manifest", "the editor and the agent both show the manifest's English");
        assert_eq!(translations.params().label("en", "a"), None);
    }

    #[test]
    fn only_files_of_the_language_folder_are_language_files() {
        assert_eq!(language_file_code("i18n/vi.json"), Some("vi"));
        assert_eq!(language_file_code("I18N/pt-BR.JSON"), Some("pt-BR"));
        assert_eq!(language_file_code("i18n/sub/vi.json"), None);
        assert_eq!(language_file_code("items/vi.json"), None);
        assert_eq!(language_file_code("i18n/bad name.json"), None);
    }

    #[test]
    fn a_gpufx_package_is_translated_by_its_wrapper_and_never_by_its_own_language_files() {
        let dir = std::env::temp_dir().join(format!("gpufx-pack-i18n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["wrapper", "bare", "bare-bom", "sticker"] {
            std::fs::create_dir_all(dir.join(folder).join("i18n")).unwrap();
            std::fs::write(dir.join(folder).join("i18n/vi.json"), VI).unwrap();
        }
        std::fs::write(dir.join("wrapper/manifest.json"), r#"{"format":1,"type":"gpufx","id":"a","version":"1","package":"a.zip"}"#).unwrap();
        std::fs::write(dir.join("bare/manifest.json"), r#"{"id":"a","used_for":["gpufx"]}"#).unwrap();
        std::fs::write(dir.join("bare-bom/manifest.json"), "\u{feff}{\"id\":\"a\",\"used_for\":[\"gpufx\"]}").unwrap();
        std::fs::write(dir.join("sticker/manifest.json"), r#"{"type":"sticker","id":"s"}"#).unwrap();
        let zip_path = dir.join("pack.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        zip.start_file("manifest.json", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, br#"{"id":"a","used_for":["gpufx"]}"#).unwrap();
        zip.start_file("i18n/vi.json", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, VI.as_bytes()).unwrap();
        zip.finish().unwrap();
        let read = |name: &str| PackTranslations::read_package(&dir.join(name));
        let (wrapper, bare, bare_bom, sticker, zipped) = (read("wrapper"), read("bare"), read("bare-bom"), read("sticker"), read("pack.zip"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(wrapper.pack().name("vi", ""), "Mờ hộp");
        assert_eq!(sticker, wrapper, "another pack type reads its own folder");
        assert!(bare.is_empty(), "the i18n of a bare gpufx folder is not read");
        assert!(bare_bom.is_empty(), "nor when its manifest starts with a UTF-8 BOM");
        assert!(zipped.is_empty(), "the i18n inside a gpufx zip is not read");
    }

    #[test]
    fn a_search_finds_a_translated_name_tag_or_description() {
        let translations = translations();
        let pop = translations.item("pop");
        let fields = pop.search(SearchFields::new("Pop"));
        assert!(crate::search::Query::new("bat ra").score(&fields).is_some());
        assert!(crate::search::Query::new("bật").score(&fields).is_some());
        assert!(crate::search::Query::new("pop").score(&fields).is_some());
        assert!(crate::search::Query::new("mờ").score(&fields).is_none());
    }

    #[test]
    fn a_pack_joins_the_collection_its_manifest_names_or_is_its_own() {
        let translations = PackTranslations::from_files([("vi".to_owned(), r#"{"name": "Một", "collection_name": "Bộ vui"}"#.to_owned())]);
        let joined = PackCollection::from_manifest(br#"{"id":"fun-a","name":"A","collection":"Fun","collection_name":"Fun Set"}"#, "fun-a", "A", &translations);
        assert_eq!((joined.id.as_str(), joined.name.as_str(), joined.display_name("vi")), ("fun", "Fun Set", "Bộ vui"));
        let unnamed = PackCollection::from_manifest(br#"{"collection":"fun"}"#, "fun-b", "B", &PackTranslations::default());
        assert_eq!((unnamed.id.as_str(), unnamed.name.as_str()), ("fun", "fun"));
        let alone = PackCollection::from_manifest(br#"{"id":"Solo"}"#, "Solo", "Solo Pack", &translations);
        assert_eq!((alone.id.as_str(), alone.name.as_str(), alone.display_name("vi")), ("pack:solo", "Solo Pack", "Một"));
    }

    #[test]
    fn a_pack_named_like_another_packs_collection_stays_alone() {
        let member = PackCollection::from_manifest(br#"{"collection":"fun"}"#, "fun-a", "A", &PackTranslations::default());
        let alone = PackCollection::from_manifest(br#"{"id":"fun"}"#, "fun", "Fun", &PackTranslations::default());
        let groups = group_by_collection([(&member, 1), (&alone, 2)], "en");
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn packs_are_grouped_by_collection_sorted_by_its_translated_name() {
        let zeta = PackCollection { id: "z".to_owned(), name: "Zeta".to_owned(), i18n: PackTranslations::from_files([("vi".to_owned(), r#"{"collection_name": "Anh"}"#.to_owned())]).collection() };
        let beta = PackCollection { id: "b".to_owned(), name: "Beta".to_owned(), i18n: Localized::default() };
        let groups = group_by_collection([(&zeta, 1), (&beta, 2), (&zeta, 3)], "en");
        assert_eq!(groups.iter().map(|(c, items)| (c.id.as_str(), items.clone())).collect::<Vec<_>>(), vec![("b", vec![2]), ("z", vec![1, 3])]);
        let groups = group_by_collection([(&zeta, 1), (&beta, 2)], "vi");
        assert_eq!(groups[0].0.id, "z", "the Vietnamese name sorts first");
    }
}
