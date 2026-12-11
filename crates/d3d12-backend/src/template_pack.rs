//! The manifest of a template pack (see `docs/plans/spec-template-vi.md`): a project with slots the
//! user fills with their own media, shipped with the packs it uses.
//!
//! `manifest.json`: `{"format":1,"type":"template","id":"...","name":"...","version":"...",
//! "aspect":"9:16","duration_ms":15000,"tags":[...],"requires":["gpufx/capcut/tilt-slide", ...],
//! "labels":{"<label key>":"<English label>"}}`. Strict: an unknown field is an error. `name`,
//! `description` and `labels` are the English text; `i18n/<code>.json` translates them, the slot
//! labels as `items.<label key>.name`.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The `format` of a template manifest this editor reads.
pub const TEMPLATE_FORMAT: u32 = 1;
/// The `type` of a template manifest, and the folder of templates under `packages`.
pub const TEMPLATE_TYPE: &str = "template";
/// The longest a template may last: an hour.
pub const MAX_TEMPLATE_DURATION_MS: u64 = 60 * 60 * 1000;
/// The most packs a template may name in `requires`.
pub const MAX_TEMPLATE_REQUIRES: usize = 1024;

/// The manifest of a template pack.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateManifest {
    pub format: u32,
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    /// The English name.
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub version: String,
    /// The shape of the frame, `"<width>:<height>"` in whole numbers, such as `"9:16"`.
    pub aspect: String,
    /// How long the template lasts.
    pub duration_ms: u64,
    /// English search tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The keys of the packs the project uses (`gpufx/capcut/tilt-slide`, `sticker/my-pack`).
    #[serde(default)]
    pub requires: Vec<String>,
    /// The English label of each slot label key the project names.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl TemplateManifest {
    /// The frame shape as width and height, when [`Self::aspect`] reads as one.
    pub fn aspect_ratio(&self) -> Option<(u32, u32)> {
        parse_aspect(&self.aspect)
    }
}

/// `"<width>:<height>"` in whole numbers above 0.
pub fn parse_aspect(text: &str) -> Option<(u32, u32)> {
    let (width, height) = text.split_once(':')?;
    let number = |part: &str| part.parse::<u32>().ok().filter(|n| *n > 0 && part.chars().all(|c| c.is_ascii_digit()));
    Some((number(width)?, number(height)?))
}

/// Whether `key` is a pack key a template may name: two or more plain parts with forward slashes,
/// each a valid file name, no `.` or `..`.
fn is_pack_key(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    parts.len() >= 2 && parts.iter().all(|part| !part.is_empty() && *part != "." && *part != ".." && crate::check_path_part(part).is_ok())
}

/// Parses and checks a template manifest.
pub fn parse_template_manifest(bytes: &[u8]) -> Result<TemplateManifest, String> {
    let manifest: TemplateManifest = serde_json::from_slice(crate::strip_bom(bytes)).map_err(|e| e.to_string())?;
    if manifest.format != TEMPLATE_FORMAT {
        return Err(format!("format {} is not {TEMPLATE_FORMAT}", manifest.format));
    }
    if manifest.kind != TEMPLATE_TYPE {
        return Err(format!("type \"{}\" is not \"{TEMPLATE_TYPE}\"", manifest.kind));
    }
    if !crate::is_safe_id(&manifest.id) {
        return Err(format!("\"{}\" cannot be the id of a pack", manifest.id));
    }
    if manifest.name.trim().is_empty() || manifest.version.trim().is_empty() {
        return Err("name and version must not be empty".to_owned());
    }
    if manifest.aspect_ratio().is_none() {
        return Err(format!("aspect \"{}\" is not <width>:<height>", manifest.aspect));
    }
    if manifest.duration_ms == 0 || manifest.duration_ms > MAX_TEMPLATE_DURATION_MS {
        return Err(format!("duration_ms {} is not from 1 to {MAX_TEMPLATE_DURATION_MS}", manifest.duration_ms));
    }
    if manifest.tags.iter().any(|tag| tag.trim().is_empty()) {
        return Err("a tag is empty".to_owned());
    }
    if manifest.requires.len() > MAX_TEMPLATE_REQUIRES {
        return Err(format!("requires names more than {MAX_TEMPLATE_REQUIRES} packs"));
    }
    if let Some(key) = manifest.requires.iter().find(|key| !is_pack_key(key)) {
        return Err(format!("\"{key}\" in requires is not a pack key"));
    }
    if let Some((key, _)) = manifest.labels.iter().find(|(key, label)| key.trim().is_empty() || label.trim().is_empty()) {
        return Err(format!("the label \"{key}\" is empty"));
    }
    Ok(manifest)
}

/// `rgba` (`width` x `height`, tightly packed RGBA8) as a lossless WebP no larger than `max_side`
/// on its longer side, for the `preview.webp` of a template.
pub fn encode_preview_webp(rgba: &[u8], width: u32, height: u32, max_side: u32) -> Result<Vec<u8>, String> {
    let picture = image::RgbaImage::from_raw(width, height, rgba.to_vec()).ok_or_else(|| "the preview has the wrong size".to_owned())?;
    let longer = width.max(height).max(1);
    let picture = if longer > max_side {
        let scale = f64::from(max_side) / f64::from(longer);
        let size = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
        image::imageops::resize(&picture, size(width), size(height), image::imageops::FilterType::Triangle)
    } else {
        picture
    };
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes).encode(picture.as_raw(), picture.width(), picture.height(), image::ExtendedColorType::Rgba8).map_err(|e| format!("encoding the preview failed: {e}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_is_a_smaller_webp() {
        let bytes = encode_preview_webp(&vec![200; 64 * 36 * 4], 64, 36, 32).unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (32, 18));
    }

    const GOOD: &str = r#"{"format":1,"type":"template","id":"vlog-camera","name":"Vlog camera","version":"1.0.0","aspect":"9:16","duration_ms":15000,"tags":["vlog"],"requires":["gpufx/capcut/tilt-slide","sticker/tqk2811-stickers"],"labels":{"clip1":"Opening shot"}}"#;

    #[test]
    fn a_good_manifest_reads_and_names_its_frame() {
        let manifest = parse_template_manifest(GOOD.as_bytes()).unwrap();
        assert_eq!(manifest.aspect_ratio(), Some((9, 16)));
        assert_eq!(manifest.requires.len(), 2);
        assert_eq!(manifest.labels.get("clip1").map(String::as_str), Some("Opening shot"));
        let bom = [b"\xef\xbb\xbf".as_slice(), GOOD.as_bytes()].concat();
        assert!(parse_template_manifest(&bom).is_ok(), "a BOM is ignored");
        let minimal = r#"{"format":1,"type":"template","id":"a","name":"A","version":"1","aspect":"16:9","duration_ms":1}"#;
        assert!(parse_template_manifest(minimal.as_bytes()).is_ok());
    }

    #[test]
    fn the_template_manifest_is_strict() {
        for (what, from, to) in [
            ("an unknown field", r#""id":"vlog-camera""#, r#""id":"vlog-camera","extra":1"#),
            ("another format", r#""format":1"#, r#""format":2"#),
            ("an unsafe id", r#""id":"vlog-camera""#, r#""id":"../x""#),
            ("an empty name", r#""name":"Vlog camera""#, r#""name":" ""#),
            ("no version", r#""version":"1.0.0","#, ""),
            ("a bad aspect", r#""aspect":"9:16""#, r#""aspect":"9x16""#),
            ("a zero aspect", r#""aspect":"9:16""#, r#""aspect":"0:16""#),
            ("a negative aspect", r#""aspect":"9:16""#, r#""aspect":"-9:16""#),
            ("no duration", r#""duration_ms":15000"#, r#""duration_ms":0"#),
            ("too long", r#""duration_ms":15000"#, r#""duration_ms":3600001"#),
            ("a key with one part", r#""gpufx/capcut/tilt-slide""#, r#""tilt-slide""#),
            ("a key that escapes", r#""gpufx/capcut/tilt-slide""#, r#""gpufx/../x""#),
            ("a key with a backslash", r#""gpufx/capcut/tilt-slide""#, r#""gpufx\\capcut""#),
            ("an empty tag", r#""tags":["vlog"]"#, r#""tags":[""]"#),
            ("an empty label", r#""Opening shot""#, r#""""#),
        ] {
            let text = GOOD.replacen(from, to, 1);
            assert_ne!(text, GOOD, "{what}: the replacement applies");
            assert!(parse_template_manifest(text.as_bytes()).is_err(), "{what}");
        }
    }
}
