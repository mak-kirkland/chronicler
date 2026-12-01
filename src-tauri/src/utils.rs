//! Shared utility functions.
//!
//! Common helpers used across modules.

use serde::{Serialize, Serializer};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A list of common image file extensions.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg"];

/// File extensions that Chronicler shows in the explorer but does not index.
/// Clicking one opens the file in the OS default application.
const EXTERNAL_EXTENSIONS: &[&str] = &["pdf", "xlsx", "xls"];

/// A custom serialization function for `PathBuf` that guarantees forward slashes.
///
/// This function ensures that when a `PathBuf` is sent to the frontend, it's
/// always in a web-standard format with forward slashes (`/`), regardless of the
/// operating system. This creates a consistent and predictable API contract with
/// the TypeScript frontend.
pub fn serialize_pathbuf_as_web_str<S>(path: &Path, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let path_str = path.to_string_lossy().to_string();
    #[cfg(windows)]
    let web_path = path_str.replace('\\', "/");
    #[cfg(not(windows))]
    let web_path = path_str;
    serializer.serialize_str(&web_path)
}

/// Serializes a list of paths with forward slashes, matching
/// `serialize_pathbuf_as_web_str` element-wise.
pub fn serialize_pathbufs_as_web_strs<S>(
    paths: &[PathBuf],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let strs: Vec<String> = paths
        .iter()
        .map(|p| {
            let path_str = p.to_string_lossy().to_string();
            #[cfg(windows)]
            let web_path = path_str.replace('\\', "/");
            #[cfg(not(windows))]
            let web_path = path_str;
            web_path
        })
        .collect();
    strs.serialize(serializer)
}

/// Helper function to check if a path points to a Markdown file.
pub fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// Checks if a path points to a supported image file.
pub fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| IMAGE_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Checks if a path points to a supported "external" file — one we surface in
/// the file tree but hand off to the OS default application on click.
pub fn is_external_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| EXTERNAL_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Checks if a path points to a map configuration file (.cmap).
pub fn is_map_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.ends_with(".cmap"))
}

/// Checks whether `path` carries the given extension, case-insensitively.
/// `ext` is written without the leading dot (e.g. `"css"`).
pub fn has_extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Creates `dir` (and any missing parents) if it is not already there, and
/// returns it. `create_dir_all` is already idempotent, so this is simply the
/// shared spelling used by the vault's on-demand config directories.
pub fn ensure_dir(dir: PathBuf) -> Result<PathBuf, std::io::Error> {
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Lists the files in `dir` carrying `ext`, sorted by path for cross-platform
/// determinism. A missing directory yields an empty list rather than an error,
/// since these directories are created on demand.
///
/// The cheap extension test is applied before the `is_file` stat so only
/// plausible candidates cost a syscall.
pub fn list_files_with_extension(dir: &Path, ext: &str) -> Result<Vec<PathBuf>, std::io::Error> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| has_extension(p, ext) && p.is_file())
        .collect();
    paths.sort();
    Ok(paths)
}

/// Reads a file to a string, refusing anything larger than [`MAX_FILE_SIZE`].
///
/// The size is taken from the already-open handle (an `fstat`, no second path
/// walk) and reused to size the buffer, so a capped read costs one path
/// resolution rather than three.
///
/// [`MAX_FILE_SIZE`]: crate::config::MAX_FILE_SIZE
pub fn read_file_capped(path: &Path) -> crate::error::Result<String> {
    use std::io::Read;

    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    if size > crate::config::MAX_FILE_SIZE {
        return Err(crate::error::ChroniclerError::FileTooLarge {
            path: path.to_path_buf(),
            size,
            max_size: crate::config::MAX_FILE_SIZE,
        });
    }

    let mut contents = String::with_capacity(size as usize);
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

/// Checks if a path points to a canvas file (.canvas).
pub fn is_canvas_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("canvas"))
}

/// Checks if a path points to a timeline file (.timeline).
pub fn is_timeline_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("timeline"))
}

/// Extracts the file stem from a path and returns it as a clean String.
/// Returns an empty string if the path has no file stem.
pub fn file_stem_string(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

/// Checks if a path is hidden (starts with '.').
pub fn is_hidden_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|s| s.starts_with('.'))
}

/// Build a stable, human-readable cache key for a source file.
///
/// Format: `{sanitized_stem}-{len}-{mtime_nanos}`
///
/// Used as a filename stem (thumbnails: `{key}.jpg`) or directory name
/// (tile pyramids: `{key}/`). We use `file_stem` rather than `file_name`
/// so callers that append their own extension don't end up with awkward
/// `photo.jpg-...-.jpg` names. Stem collisions across source extensions
/// (e.g. `cover.jpg` + `cover.png` with the same len and mtime) are
/// theoretically possible but vanishingly rare.
///
/// Any edit to the source file changes `len` or `mtime` (or both), which
/// naturally invalidates the cache. Stable across Rust toolchain upgrades
/// (unlike `DefaultHasher`, whose output is explicitly non-portable).
pub fn compute_cache_key(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "unknown".to_string());

    let sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();

    let version = content_version(path).unwrap_or_else(|| "0-0".to_string());
    format!("{sanitized}-{version}")
}

/// `{len}-{mtime_nanos}` for a file, or `None` if it can't be read.
///
/// Changes whenever the file is rewritten. The length catches edits that land
/// within the filesystem's mtime resolution (2 s on FAT).
pub fn content_version(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!("{}-{mtime_nanos}", meta.len()))
}

/// Returns `true` if `path` lies under a hidden (`.`-prefixed) directory
/// inside `vault_root`.
pub fn is_under_hidden_subdir(path: &Path, vault_root: &Path) -> bool {
    path.strip_prefix(vault_root)
        .ok()
        .map(|rel| {
            rel.components()
                .any(|c| c.as_os_str().to_str().is_some_and(|s| s.starts_with('.')))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_stable_for_same_path() {
        let p = Path::new("/some/test/image.png");
        assert_eq!(compute_cache_key(p), compute_cache_key(p));
    }

    #[test]
    fn cache_key_sanitizes_filename() {
        let p = Path::new("/some/test/My Photo (2).JPG");
        let key = compute_cache_key(p);
        // file_stem strips the final extension, so .JPG is gone before sanitization.
        assert!(key.starts_with("my_photo__2_-"));
    }

    #[test]
    fn cache_key_preserves_inner_extension_dots() {
        // Only the *final* extension is stripped by file_stem, so any earlier
        // dots in the name (e.g. "world.map.png" → stem "world.map") are
        // preserved by the dot-allowing sanitizer.
        let p = Path::new("/x/world.map.png");
        let key = compute_cache_key(p);
        assert!(key.starts_with("world.map-"));
    }

    #[test]
    fn under_hidden_subdir_catches_cache_writes() {
        let root = Path::new("/vault");
        assert!(is_under_hidden_subdir(
            Path::new("/vault/.chronicler-cache/thumbnails/foo.jpg"),
            root,
        ));
        assert!(is_under_hidden_subdir(Path::new("/vault/.git/HEAD"), root,));
    }

    #[test]
    fn under_hidden_subdir_allows_normal_files() {
        let root = Path::new("/vault");
        assert!(!is_under_hidden_subdir(
            Path::new("/vault/notes/page.md"),
            root,
        ));
        assert!(!is_under_hidden_subdir(
            Path::new("/vault/images/cover.jpg"),
            root,
        ));
    }

    #[test]
    fn canvas_file_recognises_extension() {
        assert!(is_canvas_file(Path::new("/v/Ideas.canvas")));
        assert!(is_canvas_file(Path::new("/v/My Board.CANVAS")));
    }

    #[test]
    fn canvas_file_rejects_others() {
        assert!(!is_canvas_file(Path::new("/v/world.cmap")));
        assert!(!is_canvas_file(Path::new("/v/note.md")));
        assert!(!is_canvas_file(Path::new("/v/no_extension")));
    }

    #[test]
    fn timeline_file_recognises_extension() {
        assert!(is_timeline_file(Path::new("/v/History.timeline")));
        assert!(is_timeline_file(Path::new("/v/My Epic.TIMELINE")));
    }

    #[test]
    fn timeline_file_rejects_others() {
        assert!(!is_timeline_file(Path::new("/v/History.md")));
        assert!(!is_timeline_file(Path::new("/v/History.cmap")));
        assert!(!is_timeline_file(Path::new("/v/timeline")));
    }

    #[test]
    fn external_file_recognises_supported_extensions() {
        assert!(is_external_file(Path::new("/v/Report.pdf")));
        assert!(is_external_file(Path::new("/v/Sheet.XLSX")));
        assert!(is_external_file(Path::new("/v/Legacy.xls")));
    }

    #[test]
    fn external_file_rejects_unsupported_extensions() {
        assert!(!is_external_file(Path::new("/v/note.md")));
        assert!(!is_external_file(Path::new("/v/cover.png")));
        assert!(!is_external_file(Path::new("/v/notes.txt")));
        assert!(!is_external_file(Path::new("/v/no_extension")));
    }

    #[test]
    fn under_hidden_subdir_allows_hidden_root() {
        // Vault rooted in a hidden dir is fine; only descendants matter.
        let root = Path::new("/home/me/.notes");
        assert!(!is_under_hidden_subdir(
            Path::new("/home/me/.notes/page.md"),
            root,
        ));
        assert!(is_under_hidden_subdir(
            Path::new("/home/me/.notes/.chronicler-cache/x.jpg"),
            root,
        ));
    }
}
