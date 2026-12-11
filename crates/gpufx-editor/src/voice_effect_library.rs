//! The voice effect packs installed on this machine. No window here.
//!
//! Each item of a pack is a voice effect a clip names as `"<pack id>/<item id>"`, the pack id
//! lower-cased (see [`engine::voice_fx`]). The scan reads the packs with the reader an export uses
//! ([`d3d12_backend::scan_voice_effect_folders`]), so the editor and an export hear the same
//! effects; the engine gets the chains as a table ([`VoiceEffectLibrary::table`]).

use std::path::PathBuf;

use d3d12_backend::{scan_voice_effect_folders, voice_effect_reference, VoiceEffectManifest};
use engine::{VoiceChain, VoiceEffects};

use crate::audio_library::LibraryProblem;
use crate::i18n::pack::{Localized, PackCollection, PackTranslations};

/// One voice effect of a pack.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryVoiceEffect {
    /// What a clip stores as its effect: `"<pack id>/<item id>"`.
    pub reference: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags: Vec<String>,
    pub chain: VoiceChain,
    /// The name, description and tags in the languages its pack brings.
    pub i18n: Localized,
}

impl LibraryVoiceEffect {
    /// The name in language `code`, else the manifest's.
    pub fn display_name(&self, code: &str) -> &str {
        self.i18n.name(code, &self.name)
    }
}

/// One installed pack.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceEffectPack {
    pub id: String,
    pub name: String,
    pub effects: Vec<LibraryVoiceEffect>,
    /// The pack's name, description and tags in the languages it brings.
    pub i18n: Localized,
    /// The collection the lists show it under.
    pub collection: PackCollection,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceEffectLibrary {
    pub packs: Vec<VoiceEffectPack>,
    pub problems: Vec<LibraryProblem>,
    /// The first scan has finished.
    pub loaded: bool,
}

impl VoiceEffectLibrary {
    /// Every effect with its pack, packs in the order of the library.
    pub fn effects(&self) -> impl Iterator<Item = (&VoiceEffectPack, &LibraryVoiceEffect)> {
        self.packs.iter().flat_map(|pack| pack.effects.iter().map(move |effect| (pack, effect)))
    }

    /// The effect a clip names as `reference`.
    pub fn find(&self, reference: &str) -> Option<(&VoiceEffectPack, &LibraryVoiceEffect)> {
        self.effects().find(|(_, effect)| effect.reference == reference)
    }

    /// The chains of every effect, for [`engine::set_voice_effects`].
    pub fn table(&self) -> VoiceEffects {
        VoiceEffects::new(self.effects().map(|(_, effect)| (effect.reference.clone(), effect.chain.clone())))
    }
}

fn library_pack(manifest: VoiceEffectManifest, folder: &std::path::Path, translations: &PackTranslations) -> VoiceEffectPack {
    let id = manifest.id.to_ascii_lowercase();
    let effects = manifest
        .items
        .iter()
        .map(|item| LibraryVoiceEffect {
            reference: voice_effect_reference(&id, &item.id),
            name: item.name.clone(),
            description: item.description.clone().or_else(|| manifest.description.clone()).unwrap_or_default(),
            category: item.category.clone().or_else(|| manifest.category.clone()).unwrap_or_default(),
            tags: if item.tags.is_empty() { manifest.tags.clone() } else { item.tags.clone() },
            chain: item.voice_chain(),
            i18n: translations.item(&item.id),
        })
        .collect();
    let collection = PackCollection::read_folder(folder, &id, &manifest.name, translations);
    VoiceEffectPack { i18n: translations.pack(), collection, id, name: manifest.name, effects }
}

/// Reads the packs under every root: a pack is accepted whole or reported, and a pack in an earlier
/// root hides one of the same id in a later one only when it is accepted.
pub fn scan_voice_effect_packs(roots: &[PathBuf]) -> VoiceEffectLibrary {
    let scan = scan_voice_effect_folders(roots);
    let problems = scan.problems.into_iter().map(|problem| LibraryProblem { pack: problem.pack, message: problem.message }).collect();
    let mut packs: Vec<VoiceEffectPack> = scan.packs.into_iter().zip(&scan.folders).map(|(manifest, folder)| library_pack(manifest, folder, &PackTranslations::read_folder(folder))).collect();
    packs.sort_by_key(|pack| (pack.collection.name.to_lowercase(), pack.name.to_lowercase()));
    VoiceEffectLibrary { packs, problems, loaded: true }
}

/// Reads the packs under every root and gives their chains to the engine, for every clip of the
/// process. The packs are a few small manifests, so this reads them at once, on the caller's thread.
pub fn load_voice_effects(roots: &[PathBuf]) -> VoiceEffectLibrary {
    let library = scan_voice_effect_packs(roots);
    engine::set_voice_effects(library.table());
    library
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::Path;

    pub(crate) const ITEM: &str = r#"{"id":"inner-voice","name":"Inner Voice","pitch":-0.5,"chain":[{"kind":"high_pass","hz":160},{"kind":"reverb","room_size":0.3,"damping":0.6,"wet":0.3},{"kind":"stereo","width":0}]}"#;

    pub(crate) fn manifest_json(id: &str) -> String {
        format!(r#"{{"format":1,"type":"voice-effect","id":"{id}","name":"Voice: Inner Voice","version":"0.1.0","license":{{"spdx":"MIT","files":["LICENSE.txt"]}},"items":[{ITEM}],"collection":"avs-voice-mind","collection_name":"Voice: Mind","description":"d","category":"Mind","tags":["inner"]}}"#)
    }

    pub(crate) fn write_pack(root: &Path, folder: &str) -> PathBuf {
        let path = root.join("packages/voice-effect").join(folder);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("manifest.json"), manifest_json(folder)).unwrap();
        std::fs::write(path.join("LICENSE.txt"), "MIT").unwrap();
        path
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-voice-effect-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_scan_gives_each_item_by_reference_with_its_translations_and_reports_what_is_broken() {
        let dir = scratch("scan");
        let folder = write_pack(&dir, "Avs-Voice-Mind-Inner-Voice");
        std::fs::create_dir_all(folder.join("i18n")).unwrap();
        std::fs::write(folder.join("i18n/vi.json"), r#"{"collection_name":"Giọng: Tâm trí","items":{"inner-voice":{"name":"Giọng trong đầu"}}}"#).unwrap();
        let broken = dir.join("packages/voice-effect/broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("manifest.json"), "{").unwrap();

        let library = scan_voice_effect_packs(std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(library.loaded);
        assert_eq!(library.problems.len(), 1, "{:?}", library.problems);
        let (pack, effect) = library.find("avs-voice-mind-inner-voice/inner-voice").expect("found by its lower-cased reference");
        assert_eq!((effect.display_name("vi"), effect.display_name("en")), ("Giọng trong đầu", "Inner Voice"));
        assert_eq!((effect.category.as_str(), effect.tags.as_slice()), ("Mind", &["inner".to_owned()][..]), "from the pack when the item has none");
        assert_eq!(pack.collection.display_name("vi"), "Giọng: Tâm trí");
        let table = library.table();
        assert_eq!(table.get("avs-voice-mind-inner-voice/inner-voice").map(|chain| chain.stages.len()), Some(3));
    }

    #[test]
    fn the_editor_and_an_export_read_the_same_packs() {
        let dir = scratch("same");
        write_pack(&dir, "a");
        write_pack(&dir, "b");
        let roots = [dir.clone()];
        let from_library = scan_voice_effect_packs(&roots).table();
        let from_export = d3d12_backend::read_voice_effects(&roots);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_library, from_export);
        assert_eq!(from_library.len(), 2);
    }
}
