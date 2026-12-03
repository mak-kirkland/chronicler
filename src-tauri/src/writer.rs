//! File System Writer
//!
//! This module is responsible for all direct, stateful write operations on the vault's
//! file system. It provides a safe, transactional API for creating, renaming, and
//! deleting files and folders, ensuring data integrity through atomic writes.

use crate::{
    error::{ChroniclerError, Result},
    models::PageHeader,
    utils::{file_stem_string, is_map_file, is_markdown_file, is_timeline_file},
    wikilink::{map_link_name, MAP_LINK_PREFIX, WIKILINK_RE},
};
use regex::{Captures, Regex};
use same_file::Handle;
use std::sync::LazyLock;
use std::time::Duration;
use std::{
    collections::HashSet,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    thread,
};
use tempfile::NamedTempFile;
use tracing::{error, instrument, warn};

/// Represents a required change to a single backlink file, including its original content for rollback.
struct BacklinkUpdate {
    path: PathBuf,
    old_content: String,
    new_content: String,
}

/// Files other than the renamed one that a rename or move may have to rewrite.
pub struct RenameRefs {
    /// Files that reach the renamed file by name: pages and timelines with
    /// `[[Name]]` for a page or `[[map:Name]]` for a map, and maps whose
    /// pins or regions open it (`targetPage` / `targetMap`).
    pub backlinks: HashSet<PathBuf>,
    /// Every canvas in the vault. They point at files by vault-relative path
    /// rather than by link, so any of them may reference the renamed file, or
    /// something inside a renamed folder.
    pub canvases: Vec<PathBuf>,
    /// The root those canvas paths are relative to.
    pub vault_root: PathBuf,
}

impl RenameRefs {
    /// True when no file could refer to the renamed one, so a rename needs
    /// no rewrites at all.
    pub fn is_empty(&self) -> bool {
        self.backlinks.is_empty() && self.canvases.is_empty()
    }
}

/// A component responsible for performing safe, transactional file system
/// write operations within the vault.
#[derive(Debug, Clone)]
pub struct Writer;

/// Four attempts with 25/50/100ms backoffs buys ~175ms total — enough to ride
/// out a cloud-sync agent or AV scanner holding the target file briefly open,
/// without making genuine permission errors painfully slow.
const MAX_PERSIST_ATTEMPTS: u32 = 4;
const INITIAL_BACKOFF_MS: u64 = 25;
const MAX_BACKOFF_MS: u64 = 100;

/// I/O error kinds that typically clear within a few hundred ms. Cloud-sync
/// agents (Dropbox / OneDrive / iCloud) and AV scanners briefly open files
/// in the vault.
fn is_transient_persist_error(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    // 32 = ERROR_SHARING_VIOLATION, 33 = ERROR_LOCK_VIOLATION (Win), 16 = EBUSY (Unix)
    matches!(e.raw_os_error(), Some(32 | 33 | 16))
}

/// Writes `content` to `path` atomically and durably via temp-file + rename
/// + fsync. Survives both process crashes (readers never see a half-written
/// file) and power loss (data is flushed to disk before the rename commits).
///
/// Accepts anything byte-shaped (`&str`, `&[u8]`, `Vec<u8>`, `String`), so
/// the same primitive serves both text writers and binary cache writers.
///
/// Not an absolute guarantee: some drives ack FLUSH without honoring it.
/// This is the strongest primitive portably available from userspace.
#[instrument(skip(content), fields(path = %path.display()))]
pub fn atomic_write(path: &Path, content: impl AsRef<[u8]>) -> Result<()> {
    let parent_dir = path
        .parent()
        .ok_or_else(|| ChroniclerError::InvalidPath(path.to_path_buf()))?;

    // Temp file in the target's directory (rename is only atomic within a
    // single filesystem). Write, fsync before rename so the data is durable
    // before the directory entry points at it, then persist.
    let mut temp_file = NamedTempFile::new_in(parent_dir)?;
    temp_file.write_all(content.as_ref())?;
    temp_file.as_file().sync_all()?;

    // `persist` is the contention point with cloud-sync agents — retry on
    // transient errors with short exponential backoff. `PersistError` hands
    // the temp file back so we can reuse the already-written data.
    for attempt in 1..=MAX_PERSIST_ATTEMPTS {
        match temp_file.persist(path) {
            Ok(_) => break,
            Err(persist_err) => {
                let io_err = persist_err.error;
                if attempt >= MAX_PERSIST_ATTEMPTS || !is_transient_persist_error(&io_err) {
                    error!(
                        attempt,
                        kind = ?io_err.kind(),
                        os_error = ?io_err.raw_os_error(),
                        "atomic_write persist failed: {}",
                        io_err
                    );
                    return Err(io_err.into());
                }
                let backoff_ms = (INITIAL_BACKOFF_MS << (attempt - 1)).min(MAX_BACKOFF_MS);
                warn!(
                    attempt,
                    kind = ?io_err.kind(),
                    os_error = ?io_err.raw_os_error(),
                    backoff_ms,
                    "atomic_write persist hit transient error (cloud sync/AV?); retrying"
                );
                temp_file = persist_err.file;
                thread::sleep(Duration::from_millis(backoff_ms));
            }
        }
    }

    // On POSIX filesystems (ext4/APFS/etc), the directory entry is a
    // separate piece of state and needs its own fsync for the rename to
    // be durable. On NTFS this is handled by the file-level sync above
    // via the MFT journal, and opening a directory as a File isn't
    // supported anyway — so this step is Unix-only.
    #[cfg(unix)]
    {
        let dir = fs::File::open(parent_dir)?;
        dir.sync_all()?;
    }

    Ok(())
}

/// Rewrites the target of each wikilink for which `new_target` (given the
/// raw target as written) returns one, keeping its `#section` and `|alias`
/// as written.
///
/// # Returns
/// - `Some(String)` if the content was changed.
/// - `None` if no links needed to be updated.
fn rewrite_wikilink_targets(
    content: &str,
    new_target: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let new_content = WIKILINK_RE.replace_all(content, |caps: &Captures| {
        let raw = caps.get(1).map_or("", |m| m.as_str());
        // In a table the alias pipe is escaped (`[[Old\|alias]]`), which
        // leaves the backslash on the target. Match the name without it, as
        // the index does (`extract_links`), and keep the escape.
        let (raw, escape) = match raw.strip_suffix('\\') {
            Some(name) => (name, "\\"),
            None => (raw, ""),
        };
        match new_target(raw) {
            Some(target) => {
                // The capture groups exclude the `#` and `|` separators.
                let section = caps
                    .get(2)
                    .map_or(String::new(), |m| format!("#{}", m.as_str()));
                let alias = caps
                    .get(3)
                    .map_or(String::new(), |m| format!("|{}", m.as_str()));
                format!("[[{target}{escape}{section}{alias}]]")
            }
            None => caps[0].to_string(),
        }
    });
    (new_content != content).then(|| new_content.into_owned())
}

/// Points `[[Old…]]` links (case-insensitive) at a renamed page. This is a
/// core part of the rename transaction. Returns None when nothing changed.
fn replace_wikilink_in_content(content: &str, old_stem: &str, new_stem: &str) -> Option<String> {
    let old_lower = old_stem.to_lowercase();
    rewrite_wikilink_targets(content, |raw| {
        (raw.to_lowercase() == old_lower).then(|| new_stem.to_string())
    })
}

/// Regex for matching `{{insert: Page Name | attrs}}` syntax, capturing the page name.
static INSERT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        \{\{\s*insert:\s*
        (?P<path>.*?\S)
        (?P<rest>\s*(?:\|.*?)?)
        \s*\}\}
        "#,
    )
    .unwrap()
});

/// Replaces all instances of a given insert target within a string.
///
/// Preserves any attributes (title, hidden, etc.) after the page name.
///
/// # Returns
/// - `Some(String)` if the content was changed.
/// - `None` if no inserts needed to be updated.
fn replace_insert_in_content(content: &str, old_stem: &str, new_stem: &str) -> Option<String> {
    let old_stem_lower = old_stem.to_lowercase();

    let new_content = INSERT_RE.replace_all(content, |caps: &Captures| {
        let path = caps.name("path").map_or("", |m| m.as_str());
        if path.trim().to_lowercase() == old_stem_lower {
            let rest = caps.name("rest").map_or("", |m| m.as_str());
            format!("{{{{insert: {new_stem}{rest}}}}}")
        } else {
            caps.get(0).unwrap().as_str().to_string()
        }
    });

    if new_content != content {
        Some(new_content.into_owned())
    } else {
        None
    }
}

/// Rewrites page references inside a `.timeline` file's JSON when a page is
/// renamed: `events[].pageLink` matching the old page stem (case-insensitive,
/// same folding as the link resolver) and `[[wikilinks]]` inside
/// `events[].description`. Value-based so unknown fields round-trip
/// untouched. Returns None when nothing changed or the JSON is malformed
/// (a malformed timeline must not abort the rename transaction).
///
/// For a renamed map (`RefKind::Map`) only `[[map:…]]` links in descriptions
/// change; `pageLink` always names a page.
fn rewrite_timeline_links(
    content: &str,
    old_stem: &str,
    new_stem: &str,
    kind: RefKind,
) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(content).ok()?;
    let mut changed = false;
    let old_lower = old_stem.to_lowercase();

    if let Some(events) = value.get_mut("events").and_then(|e| e.as_array_mut()) {
        for event in events {
            if let Some(link) = event.get("pageLink").and_then(|l| l.as_str()) {
                if kind == RefKind::Page && link.to_lowercase() == old_lower {
                    event["pageLink"] = serde_json::Value::String(new_stem.to_string());
                    changed = true;
                }
            }
            if let Some(desc) = event.get("description").and_then(|d| d.as_str()) {
                let new_desc = match kind {
                    RefKind::Page => replace_wikilink_in_content(desc, old_stem, new_stem),
                    RefKind::Map => replace_map_link_in_content(desc, old_stem, new_stem),
                };
                if let Some(new_desc) = new_desc {
                    event["description"] = serde_json::Value::String(new_desc);
                    changed = true;
                }
            }
        }
    }
    if changed {
        serde_json::to_string_pretty(&value).ok()
    } else {
        None
    }
}

/// Points a map's pins and regions at a renamed page (`targetPage`) or map
/// (`targetMap`). Value-based, like `rewrite_timeline_links`, so unknown
/// fields round-trip untouched. Returns None when nothing changed or the
/// JSON is malformed.
fn rewrite_map_targets(
    content: &str,
    old_stem: &str,
    new_stem: &str,
    kind: RefKind,
) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(content).ok()?;
    let field = match kind {
        RefKind::Page => "targetPage",
        RefKind::Map => "targetMap",
    };
    let old_lower = old_stem.to_lowercase();
    let mut changed = false;

    for list in ["pins", "shapes"] {
        let Some(items) = value.get_mut(list).and_then(|l| l.as_array_mut()) else {
            continue;
        };
        for item in items {
            let opens_old = item
                .get(field)
                .and_then(|t| t.as_str())
                .is_some_and(|t| t.to_lowercase() == old_lower);
            if opens_old {
                item[field] = serde_json::Value::String(new_stem.to_string());
                changed = true;
            }
        }
    }
    if changed {
        serde_json::to_string_pretty(&value).ok()
    } else {
        None
    }
}

/// Points `[[map:Old…]]` links at a renamed map, keeping each link's prefix
/// as typed (`map:`, `Map:`), place and alias. Page links are left alone.
/// Returns None when nothing changed.
fn replace_map_link_in_content(content: &str, old_stem: &str, new_stem: &str) -> Option<String> {
    let old_lower = old_stem.to_lowercase();
    rewrite_wikilink_targets(content, |raw| {
        let name = map_link_name(raw)?;
        let prefix = &raw.trim_start()[..MAP_LINK_PREFIX.len()];
        (name.to_lowercase() == old_lower).then(|| format!("{prefix}{new_stem}"))
    })
}

/// How a renamed file is reached by name from text: `[[Page]]` for a page,
/// `[[map:Map]]` for a map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Page,
    Map,
}

impl RefKind {
    /// The kind of name-based links that reach `path`, if any do.
    fn of(path: &Path) -> Option<RefKind> {
        if is_markdown_file(path) {
            Some(RefKind::Page)
        } else if is_map_file(path) {
            Some(RefKind::Map)
        } else {
            None
        }
    }
}

/// Points name-based links of `kind` in plain text at the renamed file.
fn rewrite_text_refs(text: &str, old_stem: &str, new_stem: &str, kind: RefKind) -> Option<String> {
    match kind {
        RefKind::Page => rewrite_page_refs(text, old_stem, new_stem),
        RefKind::Map => replace_map_link_in_content(text, old_stem, new_stem),
    }
}

/// Points `[[wikilinks]]` and `{{insert:}}`s at a renamed page. Returns None
/// when nothing changed.
fn rewrite_page_refs(text: &str, old_stem: &str, new_stem: &str) -> Option<String> {
    let after_wikilinks = replace_wikilink_in_content(text, old_stem, new_stem);
    let base = after_wikilinks.as_deref().unwrap_or(text);
    replace_insert_in_content(base, old_stem, new_stem).or(after_wikilinks)
}

/// `path` relative to `root`, with `/` separators — the form JSON Canvas
/// file nodes store. None when `path` isn't strictly inside `root`.
fn vault_relative(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The new vault-relative path for `path` if a rename from `old_rel` to
/// `new_rel` covers it: the renamed file itself, or anything inside a
/// renamed folder.
fn moved_path(path: &str, old_rel: &str, new_rel: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    if path == old_rel {
        return Some(new_rel.to_string());
    }
    let rest = path.strip_prefix(old_rel)?;
    rest.starts_with('/').then(|| format!("{new_rel}{rest}"))
}

/// Rewrites a `.canvas` file (JSON Canvas) after a rename or move. File
/// nodes (and group backgrounds) that point at the renamed file, or into a
/// renamed folder, get the new vault-relative path; when a page's or map's
/// name changed (`stems`), the links to it in text nodes follow it.
/// Value-based so unknown fields round-trip untouched. Returns None when
/// nothing changed or the JSON is malformed (a malformed canvas must not
/// abort the rename transaction).
fn rewrite_canvas_refs(
    content: &str,
    old_rel: &str,
    new_rel: &str,
    stems: Option<(&str, &str, RefKind)>,
) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(content).ok()?;
    let mut changed = false;

    for node in value.get_mut("nodes")?.as_array_mut()? {
        for key in ["file", "background"] {
            let moved = node
                .get(key)
                .and_then(|v| v.as_str())
                .and_then(|p| moved_path(p, old_rel, new_rel));
            if let Some(moved) = moved {
                node[key] = serde_json::Value::String(moved);
                changed = true;
            }
        }
        let Some((old_stem, new_stem, kind)) = stems else {
            continue;
        };
        if node.get("type").and_then(|t| t.as_str()) != Some("text") {
            continue;
        }
        let new_text = node
            .get("text")
            .and_then(|t| t.as_str())
            .and_then(|text| rewrite_text_refs(text, old_stem, new_stem, kind));
        if let Some(new_text) = new_text {
            node["text"] = serde_json::Value::String(new_text);
            changed = true;
        }
    }
    if changed {
        serde_json::to_string_pretty(&value).ok()
    } else {
        None
    }
}

/// Reads `path` and applies `rewrite`, giving the update to make if it changed
/// anything. An unreadable file is skipped with a warning.
fn prepare_update(
    path: PathBuf,
    rewrite: impl FnOnce(&str) -> Option<String>,
) -> Option<BacklinkUpdate> {
    let old_content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) => {
            warn!("Failed to read {:?}, skipping update: {}", path, e);
            return None;
        }
    };
    let new_content = rewrite(&old_content)?;
    Some(BacklinkUpdate {
        path,
        old_content,
        new_content,
    })
}

/// Link rewrites for a renamed page or map (`kind`): text rewrites in markdown
/// backlinks, value-based rewrites in timeline and map backlinks.
fn prepare_link_updates(
    old_path: &Path,
    new_path: &Path,
    backlinks: &HashSet<PathBuf>,
    kind: RefKind,
) -> Vec<BacklinkUpdate> {
    let old_stem = file_stem_string(old_path);
    let new_stem = file_stem_string(new_path);
    backlinks
        .iter()
        .filter_map(|path| {
            prepare_update(path.clone(), |content| {
                // Timeline and map backlinks are JSON files: rewrite them
                // value-based.
                if is_timeline_file(path) {
                    rewrite_timeline_links(content, &old_stem, &new_stem, kind)
                } else if is_map_file(path) {
                    rewrite_map_targets(content, &old_stem, &new_stem, kind)
                } else {
                    rewrite_text_refs(content, &old_stem, &new_stem, kind)
                }
            })
        })
        .collect()
}

/// Canvas rewrites for a rename or move of `old_path` (file or folder) to
/// `new_path`, which has already happened on disk.
fn prepare_canvas_updates(
    old_path: &Path,
    new_path: &Path,
    canvases: &[PathBuf],
    vault_root: &Path,
) -> Vec<BacklinkUpdate> {
    let (Some(old_rel), Some(new_rel)) = (
        vault_relative(old_path, vault_root),
        vault_relative(new_path, vault_root),
    ) else {
        return Vec::new();
    };
    // Text cards link to pages and maps by name, so only renaming one of
    // those, to a new name, touches them.
    let old_stem = file_stem_string(old_path);
    let new_stem = file_stem_string(new_path);
    let stems = RefKind::of(old_path)
        .filter(|_| old_stem != new_stem)
        .map(|kind| (old_stem.as_str(), new_stem.as_str(), kind));

    canvases
        .iter()
        .filter_map(|canvas| {
            // A canvas inside a renamed folder has already moved with it.
            let path = match canvas.strip_prefix(old_path) {
                Ok(rest) if rest.as_os_str().is_empty() => new_path.to_path_buf(),
                Ok(rest) => new_path.join(rest),
                Err(_) => canvas.clone(),
            };
            prepare_update(path, |content| {
                rewrite_canvas_refs(content, &old_rel, &new_rel, stems)
            })
        })
        .collect()
}

/// Writes every update atomically, restoring the already-written ones if any
/// write fails.
fn commit_updates(updates: &[BacklinkUpdate]) -> Result<()> {
    let mut successfully_updated: Vec<&BacklinkUpdate> = Vec::new();
    for update in updates {
        if let Err(e) = atomic_write(&update.path, &update.new_content) {
            // --- ROLLBACK ---
            warn!(
                "Failed to write backlink file {:?}, rolling back changes. Error: {}",
                &update.path, e
            );

            // Roll back the already updated backlinks by writing their old content back.
            for change_to_revert in successfully_updated.iter().rev() {
                if let Err(rollback_err) =
                    atomic_write(&change_to_revert.path, &change_to_revert.old_content)
                {
                    error!(
                        "CRITICAL: FAILED TO ROLL BACK BACKLINK FILE {:?}: {}. Vault may be inconsistent.",
                        &change_to_revert.path,
                        rollback_err
                    );
                    // Continue trying to roll back the rest of the transaction.
                }
            }
            return Err(e); // Return the original error
        } else {
            // On success, add the update to our list for potential rollback.
            successfully_updated.push(update);
        }
    }

    Ok(())
}

/// Returns `true` when both paths refer to the same underlying file.
fn is_same_file(a: &Path, b: &Path) -> bool {
    match (Handle::from_path(a), Handle::from_path(b)) {
        (Ok(ha), Ok(hb)) => ha == hb,
        _ => false,
    }
}

/// Moves a path to the OS trash/recycle bin.
///
/// Flatpak redirects $XDG_DATA_HOME to the app's private data dir
/// (~/.var/app/<id>/data/). The trash crate's first decision is whether
/// $XDG_DATA_HOME/Trash and the file being trashed share an st_dev —
/// they don't, because the sandbox setup gives the app-private dir a
/// different device id from the rest of the user's home even though both
/// sit on the same physical filesystem. So the crate falls into its
/// second code path: walk up from the file to its mount-point root and
/// `mkdir .Trash-$UID/` there. For a file under /home/<user>/, that root
/// is /home (or /), both root-owned mode 755 — the mkdir fails with
/// PermissionDenied. Pointing XDG_DATA_HOME at the user's own
/// $HOME/.local/share for the call keeps the device ids matching and
/// puts trashed files where the user's file manager actually shows them.
fn move_to_trash(path: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    let _xdg_guard = if Path::new("/.flatpak-info").exists() {
        Some(XdgDataHomeOverride::redirect_to_real_home()?)
    } else {
        None
    };

    trash::delete(path).map_err(|e| {
        ChroniclerError::TrashError(format!(
            "Failed to move '{}' to trash: {}",
            path.display(),
            e
        ))
    })
}

/// Scoped override of `XDG_DATA_HOME`, restored on drop.
///
/// `std::env::set_var` is process-global and racy with concurrent env reads
/// from other threads (UB on some platforms; `unsafe` from Rust 2024
/// onwards). Deletes run off the main thread but take turns with every other
/// vault write at the world's write gate, so two overrides never overlap (one
/// restoring the other's value would leave it in place), and no other code
/// path mutates env vars during a delete.
#[cfg(target_os = "linux")]
struct XdgDataHomeOverride {
    previous: Option<std::ffi::OsString>,
}

#[cfg(target_os = "linux")]
impl XdgDataHomeOverride {
    fn redirect_to_real_home() -> Result<Self> {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            ChroniclerError::TrashError(
                "HOME is unset; can't locate the user's trash directory".into(),
            )
        })?;
        let previous = std::env::var_os("XDG_DATA_HOME");
        std::env::set_var("XDG_DATA_HOME", PathBuf::from(home).join(".local/share"));
        Ok(Self { previous })
    }
}

#[cfg(target_os = "linux")]
impl Drop for XdgDataHomeOverride {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(v) => std::env::set_var("XDG_DATA_HOME", v),
            None => std::env::remove_var("XDG_DATA_HOME"),
        }
    }
}

impl Writer {
    /// Creates a new Writer.
    pub fn new() -> Self {
        Self
    }

    /// Writes content to a page on disk using an atomic, durable operation.
    #[instrument(skip(self, content))]
    pub fn write_page_content(&self, path: &Path, content: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            // Ensure the directory exists before writing.
            fs::create_dir_all(parent)?;
        }
        atomic_write(path, content)
    }

    /// Creates a new markdown file, optionally from a template.
    ///
    /// # Arguments
    /// * `parent_dir` - The directory where the new file will be created.
    /// * `file_name` - The name of the new file (without extension).
    /// * `template_content` - Optional content from a template file.
    #[instrument(skip(self, template_content))]
    pub fn create_new_file(
        &self,
        parent_dir: &str,
        file_name: &str,
        template_content: Option<String>,
    ) -> Result<PageHeader> {
        let path = PathBuf::from(parent_dir).join(format!("{}.md", file_name.trim()));

        if path.exists() {
            return Err(ChroniclerError::FileAlreadyExists(path));
        }

        // Use the template content if provided, otherwise use the default.
        let final_content = template_content.unwrap_or_else(|| {
            r#"---
tags: [add, your, tags]
---

"#
            .to_string()
        });

        atomic_write(&path, &final_content)?;
        let title = file_stem_string(&path);
        Ok(PageHeader { title, path })
    }

    /// Creates a new, empty folder.
    #[instrument(skip(self))]
    pub fn create_new_folder(&self, parent_dir: &str, folder_name: &str) -> Result<PathBuf> {
        let path = Path::new(parent_dir).join(folder_name.trim());
        if path.exists() {
            return Err(ChroniclerError::FileAlreadyExists(path));
        }
        fs::create_dir_all(&path)?;
        Ok(path)
    }

    /// Deletes a file or folder by moving it to the OS trash/recycle bin.
    ///
    /// Includes a safety guard that prevents deletion of the vault root itself.
    ///
    /// # Arguments
    /// * `path` - The path to the file or folder to delete.
    /// * `vault_root` - The root path of the current vault, used for safety validation.
    #[instrument(skip(self))]
    pub fn delete_path(&self, path: &Path, vault_root: &Path) -> Result<()> {
        // --- Safety Guard: Never delete the vault root itself ---
        if path == vault_root {
            return Err(ChroniclerError::DangerousDelete(format!(
                "Refusing to delete the vault root directory: {}",
                path.display()
            )));
        }

        // --- Move to OS trash instead of permanent deletion ---
        move_to_trash(path)?;

        Ok(())
    }

    /// Renames a file or folder in-place and transactionally updates `refs`,
    /// the files that may refer to it.
    ///
    /// # Returns
    /// The new path of the renamed file or folder.
    #[instrument(skip(self, refs))]
    pub fn rename_path(
        &self,
        old_path: &Path,
        new_name: &str,
        refs: &RenameRefs,
    ) -> Result<PathBuf> {
        let parent = old_path
            .parent()
            .ok_or_else(|| ChroniclerError::InvalidPath(old_path.to_path_buf()))?;

        let new_path = if old_path.is_file() {
            // Treat the `new_name` as the full stem and manually append the extension.
            let new_filename = if let Some(ext) = old_path.extension().and_then(|s| s.to_str()) {
                // If the original file has an extension, append it.
                format!("{}.{}", new_name.trim(), ext)
            } else {
                // If there's no original extension, the new name is the whole thing.
                new_name.trim().to_string()
            };
            parent.join(new_filename)
        } else {
            // For directories, the name is just the name.
            parent.join(new_name.trim())
        };

        self.execute_rename_or_move(old_path, new_path, refs)
    }

    /// Moves a file or folder to a new directory and transactionally updates
    /// `refs`, the files that may refer to it.
    /// This function contains the platform-aware path construction logic.
    ///
    /// # Returns
    /// The new path of the moved file or folder.
    #[instrument(skip(self, refs))]
    pub fn move_path(
        &self,
        old_path: &Path,
        dest_dir: &Path,
        refs: &RenameRefs,
    ) -> Result<PathBuf> {
        let file_name = old_path
            .file_name()
            .ok_or_else(|| ChroniclerError::InvalidPath(old_path.to_path_buf()))?;

        let new_path = dest_dir.join(file_name);

        self.execute_rename_or_move(old_path, new_path, refs)
    }

    /// Common logic for executing a transactional rename or move operation.
    ///
    /// This internal function is called by both `rename_path` and `move_path`. It prepares
    /// the operation and invokes the transactional process.
    fn execute_rename_or_move(
        &self,
        old_path: &Path,
        new_path: PathBuf,
        refs: &RenameRefs,
    ) -> Result<PathBuf> {
        // Only reject when the destination is a *genuinely different*
        // file.  Comparing file identity lets a self-rename through
        // while still catching real collisions.
        if new_path.exists() && !is_same_file(old_path, &new_path) {
            return Err(ChroniclerError::FileAlreadyExists(new_path.clone()));
        }

        // --- 1. Perform the primary atomic rename ---
        fs::rename(old_path, &new_path)?;

        // --- 2. Atomically update all backlink files ---
        if let Err(e) = self.update_backlinks_for_rename(old_path, &new_path, refs) {
            warn!(
                "Backlink update failed after rename, rolling back primary rename: {}",
                e
            );

            // --- ROLLBACK the primary rename ---
            if let Err(rollback_err) = fs::rename(&new_path, old_path) {
                error!(
                    "CRITICAL: FAILED TO ROLL BACK RENAME from {:?} to {:?}: {}. Vault is now inconsistent.",
                    new_path,
                    old_path,
                    rollback_err
                );
            }
            // Return the error from the backlink update
            return Err(e);
        }

        Ok(new_path)
    }

    /// Transactionally updates `refs`, the files that may refer to a renamed or
    /// moved file or folder.
    ///
    /// This function reads each referring file, rewrites the reference, and writes the
    /// file back atomically. If any write fails, it attempts to roll back all
    /// previous writes in the transaction. This is the core reusable logic.
    #[instrument(skip(self, refs))]
    pub fn update_backlinks_for_rename(
        &self,
        old_path: &Path,
        new_path: &Path,
        refs: &RenameRefs,
    ) -> Result<()> {
        // --- 1. Prepare Phase: Read files and calculate changes in memory ---
        let mut updates = Vec::new();
        // Links go by name, so only pages and maps are linked to.
        if let Some(kind) = RefKind::of(old_path) {
            updates.extend(prepare_link_updates(
                old_path,
                new_path,
                &refs.backlinks,
                kind,
            ));
        }
        updates.extend(prepare_canvas_updates(
            old_path,
            new_path,
            &refs.canvases,
            &refs.vault_root,
        ));

        // --- 2. Transaction Phase ---
        commit_updates(&updates)
    }

    /// Creates a duplicate of a page, finding a unique name for the new file.
    ///
    /// # Arguments
    /// * `path` - The path to the file to duplicate.
    ///
    /// # Returns
    /// A `PageHeader` for the newly created duplicate file.
    #[instrument(skip(self))]
    pub fn duplicate_page(&self, path: &Path) -> Result<PageHeader> {
        let content = fs::read_to_string(path)?;

        let parent_dir = path
            .parent()
            .ok_or_else(|| ChroniclerError::InvalidPath(path.to_path_buf()))?;
        let original_stem = file_stem_string(path);
        let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("md");

        let mut new_path;
        let mut counter = 1;
        loop {
            let new_stem = format!("{} {}", original_stem, counter);
            new_path = parent_dir.join(format!("{}.{}", new_stem, extension));
            if !new_path.exists() {
                break;
            }
            counter += 1;
        }

        atomic_write(&new_path, &content)?;

        let title = file_stem_string(&new_path);
        Ok(PageHeader {
            title,
            path: new_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};
    use tempfile::tempdir;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// Helper function to set up a temporary vault with some files for writer tests
    /// Refs for a rename with these backlinks and no canvases.
    fn link_refs(backlinks: HashSet<PathBuf>) -> RenameRefs {
        RenameRefs {
            backlinks,
            canvases: Vec::new(),
            vault_root: PathBuf::new(),
        }
    }

    /// Refs for a rename with one canvas to check and no backlinks.
    fn canvas_refs(canvas: &Path, root: &Path) -> RenameRefs {
        RenameRefs {
            backlinks: HashSet::new(),
            canvases: vec![canvas.to_path_buf()],
            vault_root: root.to_path_buf(),
        }
    }

    fn setup_writer_test_vault() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempdir().unwrap();
        let root = dir.path();

        let page1_path = root.join("Page One.md");
        fs::write(&page1_path, "This page links to [[Page Two]].").unwrap();

        let page2_path = root.join("Page Two.md");
        fs::write(&page2_path, "This page links back to [[Page One]].").unwrap();

        (dir, page1_path, page2_path)
    }

    /// Helper for the improved rollback test.
    #[cfg(unix)]
    fn setup_multi_backlink_test_vault() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let subdir = root.join("subdir");
        fs::create_dir(&subdir).unwrap();

        let page1_path = root.join("Page One.md");
        fs::write(&page1_path, "content").unwrap();

        let backlink1_path = root.join("Backlink One.md");
        fs::write(&backlink1_path, "This page links to [[Page One]].").unwrap();

        let backlink2_path = subdir.join("Backlink Two.md");
        fs::write(&backlink2_path, "This page also links to [[Page One]].").unwrap();

        (dir, page1_path, backlink1_path, backlink2_path)
    }

    #[test]
    fn test_atomic_write_produces_correct_content() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("out.txt");
        atomic_write(&path, "hello world").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello world");
    }

    #[test]
    fn test_atomic_write_overwrites_existing_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("out.txt");
        fs::write(&path, "old content that is long").unwrap();
        atomic_write(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn test_rename_path_updates_links() {
        let (_dir, page1_path, page2_path) = setup_writer_test_vault();
        let writer = Writer::new();

        // In a real scenario, this would be fetched from the indexer.
        let backlinks = HashSet::from([page2_path.clone()]);
        let new_path = writer
            .rename_path(&page1_path, "First Chapter", &link_refs(backlinks))
            .unwrap();

        // Assertions
        assert_eq!(new_path, _dir.path().join("First Chapter.md"));
        assert!(new_path.exists());
        assert!(!page1_path.exists());

        let page2_content = fs::read_to_string(&page2_path).unwrap();
        assert!(page2_content.contains("[[First Chapter]]"));
        assert!(!page2_content.contains("[[Page One]]"));
    }

    #[test]
    fn rewrite_timeline_links_updates_pagelink_and_description() {
        let content = r#"{
  "version": 1,
  "title": "History",
  "futureField": {"keep": "me"},
  "events": [
    {"id": "e1", "pageLink": "Old Name", "description": "See [[Old Name]] and [[Other]]."},
    {"id": "e2", "pageLink": "other page", "description": ""}
  ]
}"#;
        let result =
            rewrite_timeline_links(content, "Old Name", "New Name", RefKind::Page).unwrap();
        let value: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(value["events"][0]["pageLink"], "New Name");
        assert!(value["events"][0]["description"]
            .as_str()
            .unwrap()
            .contains("[[New Name]]"));
        assert!(value["events"][0]["description"]
            .as_str()
            .unwrap()
            .contains("[[Other]]"));
        // Unknown fields survive a rewrite untouched.
        assert_eq!(value["futureField"]["keep"], "me");
        // Unrelated links untouched.
        assert_eq!(value["events"][1]["pageLink"], "other page");
    }

    #[test]
    fn rewrite_timeline_links_matches_pagelink_case_insensitively() {
        let content = r#"{"events":[{"pageLink":"old name"}]}"#;
        let result = rewrite_timeline_links(content, "Old Name", "New", RefKind::Page).unwrap();
        let value: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(value["events"][0]["pageLink"], "New");
    }

    #[test]
    fn rewrite_timeline_links_returns_none_when_nothing_matches() {
        let content = r#"{"events":[{"pageLink":"Unrelated"}]}"#;
        assert!(rewrite_timeline_links(content, "Old Name", "New", RefKind::Page).is_none());
    }

    #[test]
    fn rewrite_timeline_links_returns_none_on_malformed_json() {
        assert!(rewrite_timeline_links("{ nope", "Old", "New", RefKind::Page).is_none());
    }

    #[test]
    fn rename_updates_timeline_backlink_files() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let old_page = root.join("Old Name.md");
        let new_page = root.join("New Name.md");
        fs::write(&old_page, "# Old").unwrap();
        let timeline = root.join("H.timeline");
        fs::write(
            &timeline,
            r#"{"events":[{"pageLink":"Old Name","description":"[[Old Name]]"}]}"#,
        )
        .unwrap();

        let writer = Writer::new();
        let backlinks = HashSet::from([timeline.clone()]);
        writer
            .update_backlinks_for_rename(&old_page, &new_page, &link_refs(backlinks))
            .unwrap();

        let rewritten = fs::read_to_string(&timeline).unwrap();
        assert!(rewritten.contains("\"New Name\""));
        assert!(rewritten.contains("[[New Name]]"));
    }

    #[test]
    fn test_rename_to_same_name_is_allowed() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("Note.md");
        fs::write(&path, "content").unwrap();
        let writer = Writer::new();

        let result = writer.rename_path(&path, "Note", &link_refs(HashSet::new()));

        assert!(
            result.is_ok(),
            "renaming a file to its own name should succeed, got {:?}",
            result
        );
        assert!(path.exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), "content");
    }

    #[cfg(unix)]
    #[test]
    fn test_case_only_rename_when_destination_is_same_file_is_allowed() {
        let dir = tempdir().unwrap();
        let upper = dir.path().join("Filename.md");
        let lower = dir.path().join("filename.md");
        fs::write(&upper, "content").unwrap();
        fs::hard_link(&upper, &lower).unwrap();
        let writer = Writer::new();

        let result = writer.rename_path(&upper, "filename", &link_refs(HashSet::new()));

        assert!(
            result.is_ok(),
            "case-only rename onto the same underlying file should succeed, got {:?}",
            result
        );
    }

    #[test]
    fn test_rename_onto_different_existing_file_is_rejected() {
        let (_dir, page1_path, _page2_path) = setup_writer_test_vault();
        let writer = Writer::new();

        // `Page Two.md` already exists in the test vault.
        let result = writer.rename_path(&page1_path, "Page Two", &link_refs(HashSet::new()));

        assert!(
            matches!(result, Err(ChroniclerError::FileAlreadyExists(_))),
            "renaming onto a different existing file should be rejected, got {:?}",
            result
        );
    }

    #[test]
    fn test_replace_insert_in_content_basic() {
        let content = "Some text\n{{insert: Old Page}}\nmore text";
        let result = replace_insert_in_content(content, "Old Page", "New Page");
        assert_eq!(
            result.unwrap(),
            "Some text\n{{insert: New Page}}\nmore text"
        );
    }

    #[test]
    fn test_replace_insert_in_content_with_attrs() {
        let content = r#"{{insert: Old Page | title="Custom" | hidden}}"#;
        let result = replace_insert_in_content(content, "Old Page", "New Page");
        assert_eq!(
            result.unwrap(),
            r#"{{insert: New Page | title="Custom" | hidden}}"#
        );
    }

    #[test]
    fn test_replace_insert_in_content_case_insensitive() {
        let content = "{{insert: old page}}";
        let result = replace_insert_in_content(content, "Old Page", "New Page");
        assert_eq!(result.unwrap(), "{{insert: New Page}}");
    }

    #[test]
    fn test_replace_insert_in_content_no_match() {
        let content = "{{insert: Other Page}}";
        let result = replace_insert_in_content(content, "Old Page", "New Page");
        assert!(result.is_none());
    }

    #[test]
    fn test_rename_path_updates_inserts() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        let page1_path = root.join("Page One.md");
        fs::write(&page1_path, "content").unwrap();

        let page2_path = root.join("Page Two.md");
        fs::write(
            &page2_path,
            "Links: [[Page One]]\nInserts: {{insert: Page One | hidden}}",
        )
        .unwrap();

        let writer = Writer::new();
        let backlinks = HashSet::from([page2_path.clone()]);
        let new_path = writer
            .rename_path(&page1_path, "First Chapter", &link_refs(backlinks))
            .unwrap();

        assert_eq!(new_path, root.join("First Chapter.md"));

        let page2_content = fs::read_to_string(&page2_path).unwrap();
        assert!(page2_content.contains("[[First Chapter]]"));
        assert!(page2_content.contains("{{insert: First Chapter | hidden}}"));
        assert!(!page2_content.contains("Page One"));
    }

    #[test]
    #[cfg(unix)]
    fn test_rename_path_full_transaction_rollback() {
        // This test ensures that if a backlink update fails mid-transaction,
        // both the main rename AND any previously successful backlink updates are reverted.
        let (_dir, page1_path, backlink1_path, backlink2_path) = setup_multi_backlink_test_vault();
        let writer = Writer::new();

        let original_content_b1 = fs::read_to_string(&backlink1_path).unwrap();
        let original_content_b2 = fs::read_to_string(&backlink2_path).unwrap();

        // Make the subdirectory for backlink2 read-only to cause atomic_write to fail there.
        // This makes it likely that the write for backlink1 will succeed first, testing the rollback.
        let subdir = backlink2_path.parent().unwrap();
        let readonly_perms = fs::Permissions::from_mode(0o555); // r-x
        fs::set_permissions(subdir, readonly_perms).unwrap();

        let backlinks = HashSet::from([backlink1_path.clone(), backlink2_path.clone()]);
        let result = writer.rename_path(&page1_path, "New Name", &link_refs(backlinks));

        // Restore permissions for cleanup
        let writable_perms = fs::Permissions::from_mode(0o755); // rwx
        fs::set_permissions(subdir, writable_perms).unwrap();

        // --- Assertions ---
        assert!(result.is_err(), "Expected the rename operation to fail");

        // Assert main rename was rolled back
        assert!(
            page1_path.exists(),
            "Original file should exist after rollback"
        );
        assert!(
            !_dir.path().join("New Name.md").exists(),
            "New file should not exist after rollback"
        );

        // The backlink update function should handle its own rollback.
        // Since the primary rename is rolled back, we only need to check that the
        // backlink files are in their original state.
        let final_content_b1 = fs::read_to_string(&backlink1_path).unwrap();
        assert_eq!(
            original_content_b1, final_content_b1,
            "The first backlink's content should be in its original state."
        );

        // Assert that the backlink that was never touched remains unchanged
        let final_content_b2 = fs::read_to_string(&backlink2_path).unwrap();
        assert_eq!(
            original_content_b2, final_content_b2,
            "The second backlink's content should be unchanged."
        );
    }

    #[test]
    fn test_replace_wikilink_preserves_sections_and_aliases() {
        // 1. Test Section Preservation (The specific fix)
        // expected: # separator is retained
        let content_section = "See [[Old Page#Heading]] for details.";
        let res_section = replace_wikilink_in_content(content_section, "Old Page", "New Page")
            .expect("Should return Some(String) when content changes");
        assert_eq!(res_section, "See [[New Page#Heading]] for details.");

        // 2. Test Alias Preservation
        // expected: | alias is retained
        let content_alias = "See [[Old Page|custom label]].";
        let res_alias = replace_wikilink_in_content(content_alias, "Old Page", "New Page")
            .expect("Should update content");
        assert_eq!(res_alias, "See [[New Page|custom label]].");

        // 3. Test Both (Section + Alias)
        // expected: # and | are both retained in the correct order
        let content_both = "See [[Old Page#Heading|custom label]].";
        let res_both = replace_wikilink_in_content(content_both, "Old Page", "New Page")
            .expect("Should update content");
        assert_eq!(res_both, "See [[New Page#Heading|custom label]].");

        // 4. Test Case Insensitivity
        // expected: Target matches despite casing, but replaced with New Stem (cased)
        let content_case = "See [[old page#Heading]].";
        let res_case = replace_wikilink_in_content(content_case, "Old Page", "New Page")
            .expect("Should update content");
        assert_eq!(res_case, "See [[New Page#Heading]].");
    }

    // --- Canvas references ---

    /// Parses a canvas and returns its nodes, for assertions.
    fn canvas_nodes(content: &str) -> Vec<serde_json::Value> {
        let v: serde_json::Value = serde_json::from_str(content).unwrap();
        v["nodes"].as_array().unwrap().clone()
    }

    #[test]
    fn moved_path_matches_file_and_folder_contents_only() {
        assert_eq!(
            moved_path("Notes/A.md", "Notes/A.md", "Notes/B.md").as_deref(),
            Some("Notes/B.md")
        );
        assert_eq!(
            moved_path("Notes/A.md", "Notes", "Lore").as_deref(),
            Some("Lore/A.md")
        );
        assert_eq!(
            moved_path("Notes\\A.md", "Notes", "Lore").as_deref(),
            Some("Lore/A.md")
        );
        // A sibling that merely shares the prefix is not inside the folder.
        assert_eq!(moved_path("Notes Old/A.md", "Notes", "Lore"), None);
        assert_eq!(moved_path("Other/A.md", "Notes", "Lore"), None);
    }

    #[test]
    fn rewrite_canvas_refs_updates_file_nodes_and_keeps_other_fields() {
        let content = r#"{"nodes":[
            {"id":"a","type":"file","file":"People/Aria.md","x":1,"y":2,"width":340,"height":749,"color":"3","custom":{"k":true}},
            {"id":"b","type":"file","file":"People/Other.md","x":0,"y":0,"width":10,"height":10},
            {"id":"g","type":"group","background":"People/Aria.md","x":0,"y":0,"width":10,"height":10}
        ],"edges":[{"id":"e","fromNode":"a","toNode":"b","label":"knows"}],"chronicler":{"v":1}}"#;
        let out =
            rewrite_canvas_refs(content, "People/Aria.md", "People/Aria Vex.md", None).unwrap();
        let nodes = canvas_nodes(&out);
        assert_eq!(nodes[0]["file"], "People/Aria Vex.md");
        assert_eq!(nodes[0]["color"], "3");
        assert_eq!(nodes[0]["custom"]["k"], true);
        assert_eq!(nodes[0]["height"], 749);
        assert_eq!(nodes[1]["file"], "People/Other.md");
        assert_eq!(nodes[2]["background"], "People/Aria Vex.md");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["edges"][0]["label"], "knows");
        assert_eq!(v["chronicler"]["v"], 1);
        // Field order survives (preserve_order), so diffs stay small.
        assert!(out.find("\"id\"").unwrap() < out.find("\"type\"").unwrap());
        assert!(out.find("\"type\"").unwrap() < out.find("\"file\"").unwrap());
    }

    #[test]
    fn rewrite_canvas_refs_follows_page_name_in_text_nodes() {
        let content = r#"{"nodes":[
            {"id":"t","type":"text","text":"See [[Aria#Past|her past]] and {{insert: Aria}}","x":0,"y":0,"width":10,"height":10}
        ],"edges":[]}"#;
        let out = rewrite_canvas_refs(
            content,
            "Aria.md",
            "Aria Vex.md",
            Some(("Aria", "Aria Vex", RefKind::Page)),
        )
        .unwrap();
        assert_eq!(
            canvas_nodes(&out)[0]["text"],
            "See [[Aria Vex#Past|her past]] and {{insert: Aria Vex}}"
        );
        // A move keeps the name, so text is left alone.
        assert!(rewrite_canvas_refs(content, "Aria.md", "People/Aria.md", None).is_none());
    }

    #[test]
    fn rewrite_canvas_refs_returns_none_when_nothing_matches_or_malformed() {
        let content = r#"{"nodes":[{"id":"a","type":"file","file":"B.md","x":0,"y":0,"width":1,"height":1}],"edges":[]}"#;
        assert!(rewrite_canvas_refs(content, "A.md", "C.md", None).is_none());
        assert!(rewrite_canvas_refs("{ nope", "A.md", "C.md", None).is_none());
        assert!(rewrite_canvas_refs(r#"{"edges":[]}"#, "A.md", "C.md", None).is_none());
    }

    #[test]
    fn replace_map_link_in_content_variants() {
        assert_eq!(
            replace_map_link_in_content(
                "[[map:Old]] [[Map:old#Gate|g]] [[Old]] [[map:Other]]",
                "Old",
                "New"
            )
            .as_deref(),
            Some("[[map:New]] [[Map:New#Gate|g]] [[Old]] [[map:Other]]")
        );
        assert!(replace_map_link_in_content("[[Old]] [[map:Other]]", "Old", "New").is_none());
    }

    #[test]
    fn page_rename_leaves_map_links_alone() {
        assert_eq!(
            rewrite_page_refs("[[Old]] [[map:Old]]", "Old", "New").as_deref(),
            Some("[[New]] [[map:Old]]")
        );
    }

    #[test]
    fn rename_rewrites_links_whose_alias_pipe_is_escaped_for_a_table() {
        assert_eq!(
            replace_map_link_in_content("| [[map:Old\\|the realm]] |", "Old", "New").as_deref(),
            Some("| [[map:New\\|the realm]] |")
        );
        assert_eq!(
            replace_wikilink_in_content("| [[Old\\|the page]] |", "Old", "New").as_deref(),
            Some("| [[New\\|the page]] |")
        );
        // With a place or section, the escape ends that part instead.
        assert_eq!(
            replace_map_link_in_content("| [[map:Old#Gate\\|g]] |", "Old", "New").as_deref(),
            Some("| [[map:New#Gate\\|g]] |")
        );
    }

    /// A map whose pin and region open the page `Old` and the map `Old`,
    /// plus one of each that opens something else.
    const LINKING_MAP: &str = r#"{
  "title": "World",
  "futureField": {"keep": "me"},
  "pins": [
    {"id": "p1", "x": 1, "y": 2, "targetPage": "old", "targetMap": "Old"},
    {"id": "p2", "x": 3, "y": 4, "targetPage": "Other", "targetMap": "Other"}
  ],
  "shapes": [
    {"id": "s1", "type": "polygon", "targetPage": "Old", "targetMap": "OLD"},
    {"id": "s2", "type": "polygon"}
  ]
}"#;

    #[test]
    fn rewrite_map_targets_follows_a_renamed_page_or_map() {
        let value = |s: String| serde_json::from_str::<serde_json::Value>(&s).unwrap();

        let page = value(rewrite_map_targets(LINKING_MAP, "Old", "New", RefKind::Page).unwrap());
        assert_eq!(page["pins"][0]["targetPage"], "New");
        assert_eq!(page["shapes"][0]["targetPage"], "New");
        // A page rename leaves map targets alone, and the reverse.
        assert_eq!(page["pins"][0]["targetMap"], "Old");
        assert_eq!(page["pins"][1]["targetPage"], "Other");
        assert_eq!(page["futureField"]["keep"], "me");

        let map = value(rewrite_map_targets(LINKING_MAP, "Old", "New", RefKind::Map).unwrap());
        assert_eq!(map["pins"][0]["targetMap"], "New");
        assert_eq!(map["shapes"][0]["targetMap"], "New");
        assert_eq!(map["pins"][0]["targetPage"], "old");
        assert_eq!(map["pins"][1]["targetMap"], "Other");
        assert!(map["shapes"][1].get("targetMap").is_none());
    }

    #[test]
    fn rewrite_map_targets_returns_none_when_nothing_matches_or_malformed() {
        assert!(rewrite_map_targets(LINKING_MAP, "Nope", "New", RefKind::Map).is_none());
        assert!(rewrite_map_targets("{ nope", "Old", "New", RefKind::Map).is_none());
        assert!(rewrite_map_targets(r#"{"title":"T"}"#, "Old", "New", RefKind::Page).is_none());
    }

    #[test]
    fn rename_rewrites_the_maps_that_open_the_renamed_file() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let world = root.join("World.cmap");
        fs::write(&world, LINKING_MAP).unwrap();
        let map = root.join("Old.cmap");
        fs::write(&map, r#"{"title":"Old"}"#).unwrap();
        let page = root.join("Old.md");
        fs::write(&page, "# Old").unwrap();
        let refs = || link_refs(HashSet::from([world.clone()]));

        Writer::new().rename_path(&map, "Kingdom", &refs()).unwrap();
        Writer::new()
            .rename_path(&page, "Capital", &refs())
            .unwrap();

        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&world).unwrap()).unwrap();
        assert_eq!(v["pins"][0]["targetMap"], "Kingdom");
        assert_eq!(v["shapes"][0]["targetMap"], "Kingdom");
        assert_eq!(v["pins"][0]["targetPage"], "Capital");
        assert_eq!(v["shapes"][0]["targetPage"], "Capital");
    }

    /// A vault where a page, a timeline and a canvas text card all link to
    /// `Old.cmap`. Returns (dir, map, page, timeline, canvas).
    fn map_link_vault() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, PathBuf) {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let map = root.join("Old.cmap");
        fs::write(&map, r#"{"title":"Old"}"#).unwrap();
        let page = root.join("Page.md");
        fs::write(&page, "Go to [[map:Old#Gate]].").unwrap();
        let timeline = root.join("History.timeline");
        fs::write(
            &timeline,
            r#"{"events":[{"id":"e1","pageLink":"Old","description":"[[map:Old]]"}]}"#,
        )
        .unwrap();
        let canvas = root.join("Ideas.canvas");
        fs::write(
            &canvas,
            r#"{"nodes":[{"id":"t","type":"text","text":"[[map:Old]] [[Old]]","x":0,"y":0,"width":1,"height":1}],"edges":[]}"#,
        )
        .unwrap();
        (dir, map, page, timeline, canvas)
    }

    fn map_link_refs(page: &Path, timeline: &Path, canvas: &Path, root: &Path) -> RenameRefs {
        RenameRefs {
            backlinks: HashSet::from([page.to_path_buf(), timeline.to_path_buf()]),
            canvases: vec![canvas.to_path_buf()],
            vault_root: root.to_path_buf(),
        }
    }

    #[test]
    fn map_rename_rewrites_pages_timelines_and_canvas_text() {
        let (dir, map, page, timeline, canvas) = map_link_vault();
        let refs = map_link_refs(&page, &timeline, &canvas, dir.path());

        Writer::new().rename_path(&map, "New", &refs).unwrap();

        assert_eq!(
            fs::read_to_string(&page).unwrap(),
            "Go to [[map:New#Gate]]."
        );
        let tl: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&timeline).unwrap()).unwrap();
        assert_eq!(tl["events"][0]["pageLink"], "Old");
        assert_eq!(tl["events"][0]["description"], "[[map:New]]");
        let nodes = canvas_nodes(&fs::read_to_string(&canvas).unwrap());
        assert_eq!(nodes[0]["text"], "[[map:New]] [[Old]]");
    }

    #[test]
    fn map_move_without_stem_change_rewrites_nothing() {
        let (dir, map, page, timeline, canvas) = map_link_vault();
        let refs = map_link_refs(&page, &timeline, &canvas, dir.path());
        let dest = dir.path().join("Maps");
        fs::create_dir(&dest).unwrap();

        Writer::new().move_path(&map, &dest, &refs).unwrap();

        assert_eq!(
            fs::read_to_string(&page).unwrap(),
            "Go to [[map:Old#Gate]]."
        );
        let nodes = canvas_nodes(&fs::read_to_string(&canvas).unwrap());
        assert_eq!(nodes[0]["text"], "[[map:Old]] [[Old]]");
    }

    #[test]
    fn rename_page_updates_canvas_cards() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("People")).unwrap();
        let page = root.join("People").join("Aria.md");
        fs::write(&page, "# Aria").unwrap();
        let canvas = root.join("Ideas.canvas");
        fs::write(
            &canvas,
            r#"{"nodes":[{"id":"a","type":"file","file":"People/Aria.md","x":0,"y":0,"width":340,"height":260},{"id":"t","type":"text","text":"[[Aria]]","x":0,"y":0,"width":1,"height":1}],"edges":[]}"#,
        )
        .unwrap();

        Writer::new()
            .rename_path(&page, "Aria Vex", &canvas_refs(&canvas, root))
            .unwrap();

        let nodes = canvas_nodes(&fs::read_to_string(&canvas).unwrap());
        assert_eq!(nodes[0]["file"], "People/Aria Vex.md");
        assert_eq!(nodes[1]["text"], "[[Aria Vex]]");
    }

    #[test]
    fn rename_folder_updates_canvas_inside_it() {
        // The canvas lives in the renamed folder and points at a sibling:
        // it must be found at its new location, and its path rewritten.
        let dir = tempdir().unwrap();
        let root = dir.path();
        let folder = root.join("Lore");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Map.png"), b"png").unwrap();
        let canvas = folder.join("Board.canvas");
        fs::write(
            &canvas,
            r#"{"nodes":[{"id":"a","type":"file","file":"Lore/Map.png","x":0,"y":0,"width":1,"height":1}],"edges":[]}"#,
        )
        .unwrap();

        let new_folder = Writer::new()
            .rename_path(&folder, "World", &canvas_refs(&canvas, root))
            .unwrap();

        let moved_canvas = new_folder.join("Board.canvas");
        let nodes = canvas_nodes(&fs::read_to_string(moved_canvas).unwrap());
        assert_eq!(nodes[0]["file"], "World/Map.png");
    }

    #[test]
    fn move_file_updates_canvas_cards() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let page = root.join("Aria.md");
        fs::write(&page, "# Aria").unwrap();
        let dest = root.join("People");
        fs::create_dir(&dest).unwrap();
        let canvas = root.join("Ideas.canvas");
        let original = r#"{"nodes":[{"id":"a","type":"file","file":"Aria.md","x":0,"y":0,"width":1,"height":1}],"edges":[]}"#;
        fs::write(&canvas, original).unwrap();

        Writer::new()
            .move_path(&page, &dest, &canvas_refs(&canvas, root))
            .unwrap();

        let nodes = canvas_nodes(&fs::read_to_string(&canvas).unwrap());
        assert_eq!(nodes[0]["file"], "People/Aria.md");
    }
}
