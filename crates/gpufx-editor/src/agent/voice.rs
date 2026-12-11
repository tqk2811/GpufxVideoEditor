//! What the agent tools of the voice change need beyond the engine: the list of voice effects and
//! the check of an effect a clip is given.

use serde_json::{json, Value};

use super::protocol::AgentError;
use super::run::with_translation;
use crate::search::{rank, take_limit, SearchFields};
use crate::voice_effect_library::VoiceEffectLibrary;

/// Every voice effect a clip can name: the built-in `robot`, then the effects of the installed
/// packs with their reference (`"<pack id>/<item id>"`), name, description, category, tags, pitch,
/// the kinds of their stages, and their pack. Only those matching `filter` (see [`crate::search`])
/// are listed, best first, at most `limit` when given. An effect whose pack brings the editor's
/// language `code` (not English) has its texts in it under `translation`, its pack too.
pub fn voice_effect_list(library: &VoiceEffectLibrary, filter: &str, limit: Option<usize>, code: &str) -> Value {
    let built_in = std::iter::once((
        json!({"id": engine::ROBOT_VOICE_EFFECT, "name": "Robot", "built_in": true, "description": "Ring modulation at 50 Hz"}),
        SearchFields::new("Robot").other([engine::ROBOT_VOICE_EFFECT]),
    ));
    let packs = library.packs.iter().flat_map(|pack| {
        pack.effects.iter().map(move |effect| {
            let stages: Vec<Value> = effect.chain.stages.iter().map(|stage| serde_json::to_value(stage).ok().and_then(|value| value.get("kind").cloned()).unwrap_or(Value::Null)).collect();
            let fields = pack.i18n.search(effect.i18n.search(SearchFields::new(&effect.name).tags(effect.tags.iter().map(String::as_str)).other([effect.reference.as_str(), effect.category.as_str(), effect.description.as_str(), pack.id.as_str(), pack.name.as_str(), pack.collection.name.as_str()])));
            let pack_json = with_translation(json!({"id": pack.id, "name": pack.name, "collection": pack.collection.id}), &pack.i18n, code);
            let entry = json!({"id": effect.reference, "name": effect.name, "built_in": false, "description": effect.description, "category": effect.category, "tags": effect.tags, "pitch": effect.chain.pitch, "stages": stages, "pack": pack_json});
            (with_translation(entry, &effect.i18n, code), fields)
        })
    });
    let effects: Vec<Value> = take_limit(rank(built_in.chain(packs), filter, |(_, fields)| fields.clone()), limit).into_iter().map(|(effect, _)| effect).collect();
    json!({"effects": effects, "state": if library.loaded { "ready" } else { "loading" }})
}

/// Checks the effect an agent gives a clip: `none`, a built-in id, or an installed pack effect.
/// A pack effect that is not installed is refused while the library is read, since the clip would
/// play without it.
pub fn check_voice_effect(library: &VoiceEffectLibrary, effect: &str) -> Result<(), AgentError> {
    if effect.is_empty() || effect == "none" || engine::BUILTIN_VOICE_EFFECTS.contains(&effect) {
        return Ok(());
    }
    if !engine::is_known_voice_effect_id(effect) {
        return Err(AgentError::new("invalid_params", format!("'{effect}' is not a voice effect: give none, robot or \"<pack id>/<item id>\" from voice_effect_list")));
    }
    if library.loaded && library.find(effect).is_none() {
        return Err(AgentError::new("invalid_params", format!("no installed voice effect pack has '{effect}'; voice_effect_list names them")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice_effect_library::tests::write_pack;
    use crate::voice_effect_library::scan_voice_effect_packs;

    #[test]
    fn the_list_names_the_built_in_robot_and_every_pack_effect_and_filters_them() {
        let dir = std::env::temp_dir().join(format!("gpufx-agent-voice-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = write_pack(&dir, "avs-voice-mind-inner-voice");
        std::fs::create_dir_all(folder.join("i18n")).unwrap();
        std::fs::write(folder.join("i18n/vi.json"), r#"{"items":{"inner-voice":{"name":"Giọng trong đầu"}}}"#).unwrap();
        let library = scan_voice_effect_packs(std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);

        let all = voice_effect_list(&library, "", None, "en");
        let ids: Vec<&str> = all["effects"].as_array().unwrap().iter().map(|effect| effect["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["robot", "avs-voice-mind-inner-voice/inner-voice"]);
        let inner = &all["effects"][1];
        assert_eq!(inner["stages"], json!(["high_pass", "reverb", "stereo"]));
        assert_eq!(inner["pitch"], json!(-0.5));
        let found = voice_effect_list(&library, "giong trong dau", None, "vi");
        assert_eq!(found["effects"][0]["translation"]["name"], json!("Giọng trong đầu"));
        assert_eq!(voice_effect_list(&library, "", Some(1), "en")["effects"].as_array().unwrap().len(), 1);

        assert!(check_voice_effect(&library, "avs-voice-mind-inner-voice/inner-voice").is_ok());
        assert!(check_voice_effect(&library, "robot").is_ok() && check_voice_effect(&library, "none").is_ok());
        assert!(check_voice_effect(&library, "avs-voice-mind-inner-voice/whisper").is_err(), "not installed");
        assert!(check_voice_effect(&library, "helium").is_err(), "no such built-in");
        // Before the packs are read, a pack effect is taken on trust.
        assert!(check_voice_effect(&VoiceEffectLibrary::default(), "any/thing").is_ok());
    }
}
