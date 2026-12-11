//! The pictures of the launcher's project cards: one frame of the project, rendered when it is
//! saved, kept as `%LOCALAPPDATA%\gpufx-editor\thumbnails\<hash of the path>.webp` (see
//! `docs/plans/spec-launcher-vi.md`).

use std::path::{Path, PathBuf};

const FOLDER: &str = "thumbnails";
/// The widest a thumbnail is kept.
pub const MAX_WIDTH: u32 = 360;

/// `%LOCALAPPDATA%\gpufx-editor\thumbnails`, when the variable is set.
pub fn default_folder() -> Option<PathBuf> {
    crate::project_file::user_package_root().map(|root| root.join(FOLDER))
}

/// FNV-1a: a hash that stays the same from one build to the next, unlike the standard one.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

/// Where the thumbnail of the project in `project` goes in `folder`: the same for every spelling
/// of the path the history takes as one.
pub fn path_in(folder: &Path, project: &Path) -> PathBuf {
    folder.join(format!("{:016x}.webp", fnv1a(&crate::recent::key(project))))
}

/// Whether `thumbnail` is a file of `folder`, so a history edited by hand can never make the
/// editor delete or move another file.
fn is_ours(folder: &Path, thumbnail: &Path) -> bool {
    thumbnail.parent().is_some_and(|parent| crate::recent::key(parent) == crate::recent::key(folder)) && thumbnail.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("webp"))
}

/// The RGBA picture `width` by `height` no wider than [`MAX_WIDTH`], as a lossless WebP.
pub fn encode(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
        return Err(format!("a {width}x{height} picture needs {} bytes, not {}", width as usize * height as usize * 4, rgba.len()));
    }
    let (target_width, target_height) = if width > MAX_WIDTH { (MAX_WIDTH, (u64::from(height) * u64::from(MAX_WIDTH) / u64::from(width)).max(1) as u32) } else { (width, height) };
    let shrunk;
    let pixels = if target_width == width {
        rgba
    } else {
        shrunk = crate::agent::image::shrink(rgba, width, height, target_width, target_height);
        &shrunk
    };
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes).encode(pixels, target_width, target_height, image::ExtendedColorType::Rgba8).map_err(|e| format!("encoding the thumbnail failed: {e}"))?;
    Ok(bytes)
}

/// The picture in the WebP `bytes`, as RGBA with its size.
pub fn decode(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let picture = image::load_from_memory_with_format(bytes, image::ImageFormat::WebP).map_err(|e| format!("reading the thumbnail failed: {e}"))?.to_rgba8();
    Ok((picture.width(), picture.height(), picture.into_raw()))
}

/// Writes the thumbnail of `project` in `folder` from the RGBA picture, and returns its path.
pub fn write(folder: &Path, project: &Path, rgba: &[u8], width: u32, height: u32) -> Result<PathBuf, String> {
    let bytes = encode(rgba, width, height)?;
    std::fs::create_dir_all(folder).map_err(|e| format!("creating {} failed: {e}", folder.display()))?;
    let path = path_in(folder, project);
    crate::project_file::write_file_atomically(&path, &bytes)?;
    Ok(path)
}

/// Deletes `thumbnail` when it is one of `folder`.
pub fn remove(folder: &Path, thumbnail: &Path) {
    if is_ours(folder, thumbnail) {
        let _ = std::fs::remove_file(thumbnail);
    }
}

/// Moves `thumbnail`, of a project that moved to `project`, where that path keeps its thumbnail.
/// Returns where it is now, or `None` when there was none to move.
pub fn follow(folder: &Path, thumbnail: Option<&Path>, project: &Path) -> Option<PathBuf> {
    let thumbnail = thumbnail.filter(|thumbnail| is_ours(folder, thumbnail) && thumbnail.is_file())?;
    let target = path_in(folder, project);
    if crate::recent::key(thumbnail) == crate::recent::key(&target) {
        return Some(target);
    }
    std::fs::rename(thumbnail, &target).ok().map(|()| target)
}

/// Copies `thumbnail` for the copy of its project at `project`.
pub fn copy_for(folder: &Path, thumbnail: Option<&Path>, project: &Path) -> Option<PathBuf> {
    let thumbnail = thumbnail.filter(|thumbnail| is_ours(folder, thumbnail) && thumbnail.is_file())?;
    let target = path_in(folder, project);
    std::fs::copy(thumbnail, &target).ok().map(|_| target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_has_one_thumbnail_path_for_every_spelling_of_its_path() {
        let folder = Path::new(r"C:\t");
        let a = path_in(folder, Path::new(r"D:\Work\a.json.gpufxproj"));
        assert_eq!(a, path_in(folder, Path::new(r"d:/work/./A.json.gpufxproj")));
        assert_ne!(a, path_in(folder, Path::new(r"D:\Work\b.json.gpufxproj")));
        assert_eq!(a.parent(), Some(folder));
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".webp") && name.len() == 16 + 5, "{name}");
        assert_eq!(fnv1a("a"), 0xaf63_dc4c_8601_ec8c, "the hash must not change between builds");
    }

    #[test]
    fn a_thumbnail_is_written_small_read_back_moved_and_removed_only_in_its_folder() {
        let folder = std::env::temp_dir().join(format!("gpufx-thumbnails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let (width, height) = (720u32, 1280u32);
        let rgba: Vec<u8> = (0..width * height).flat_map(|_| [200, 10, 30, 255]).collect();
        let project = Path::new(r"D:\a.json.gpufxproj");
        let path = write(&folder, project, &rgba, width, height).unwrap();
        let (w, h, pixels) = decode(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((w, h), (MAX_WIDTH, 640));
        assert_eq!(&pixels[..4], &[200, 10, 30, 255]);
        let moved = follow(&folder, Some(&path), Path::new(r"D:\b.json.gpufxproj")).unwrap();
        assert!(moved.is_file() && !path.exists());
        let copy = copy_for(&folder, Some(&moved), Path::new(r"D:\c.json.gpufxproj")).unwrap();
        assert!(copy.is_file() && moved.is_file());
        let stranger = folder.join("keep.txt");
        std::fs::write(&stranger, b"x").unwrap();
        remove(&folder, &stranger);
        assert!(stranger.is_file(), "only thumbnails are deleted");
        remove(&folder, &moved);
        assert!(!moved.exists());
        assert!(encode(&rgba[..8], 2, 2).is_err());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
