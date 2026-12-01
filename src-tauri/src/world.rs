//! Central application state manager.
//!
//! This module defines the `World` struct, which acts as the single source of
//! truth and coordinator for all backend subsystems. It manages the `Indexer`,
//! the file `Watcher`, the `Renderer`, and the file system `Writer`.
//!
//! The `World` is responsible for:
//! - Initializing the application state when a vault is opened.
//! - Spawning and managing the asynchronous task that listens for file changes.
//! - Handling the distinction between synchronous UI-driven actions and
//!   asynchronous file system events to ensure both responsiveness and performance.
//! - Providing a unified API for Tauri commands to interact with the backend.

use crate::{
    config::{self, DEBOUNCE_INTERVAL, MAX_DEBOUNCE_DELAY, VAULT_CACHE_DIR_NAME},
    error::{ChroniclerError, Result},
    events::FileEvent,
    importer,
    indexer::Indexer,
    mediawiki_importer,
    models::{
        BrokenImage, BrokenLink, DatedPageInfo, FileNode, FullPageData, PageHeader, ParseError,
        RenderedPage, VaultAsset,
    },
    renderer::Renderer,
    snippets::{start_snippet_watcher, SnippetWatcher},
    utils::{
        is_canvas_file, is_image_file, is_map_file, is_markdown_file, is_timeline_file,
        serialize_pathbufs_as_web_strs,
    },
    watcher::{is_tracked_path, Watcher},
    writer::{RenameRefs, Writer},
};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::broadcast, time::sleep};
use tracing::{error, info, instrument, warn};

/// Registers `vault_path` and its vault cache subdirectory with Tauri's
/// asset-protocol scope, so generated tiles and thumbnails inside the
/// cache can load via `asset://` URLs.
///
/// The cache directory is **created first**, since `allow_directory`
/// does not retroactively pick up later-created paths.
pub fn configure_vault_scope(app_handle: &AppHandle, vault_path: &Path) {
    let cache_path = vault_path.join(VAULT_CACHE_DIR_NAME);
    if let Err(e) = fs::create_dir_all(&cache_path) {
        warn!(
            "Could not pre-create cache dir {}: {}. Tiles and thumbnails \
             may be forbidden by the asset protocol until restart.",
            cache_path.display(),
            e
        );
    }

    let scope = app_handle.asset_protocol_scope();
    if let Err(e) = scope.allow_directory(vault_path, true) {
        error!(
            "Failed to register vault scope for {}: {}",
            vault_path.display(),
            e
        );
    }
    if let Err(e) = scope.allow_directory(&cache_path, true) {
        error!(
            "Failed to register cache scope for {}: {}",
            cache_path.display(),
            e
        );
    }
}

/// Payload sent to the frontend when the index changes.
///
/// Each flag lets the frontend skip an otherwise-expensive refetch when the
/// underlying data can't have changed.
#[derive(Debug, Clone, Default, Serialize)]
pub struct IndexUpdatePayload {
    /// File tree structure changed (file/folder added, removed, or renamed).
    /// Gates `getFileTree`.
    pub structure_changed: bool,
    /// One or more markdown pages were created, modified, or removed.
    /// Gates `getAllTags`, `getAllBrokenLinks`, `getAllParseErrors`,
    /// and `getAllBrokenImages` (page image references may have changed).
    pub pages_changed: bool,
    /// One or more image files were created, renamed, or deleted (pure
    /// content modifications don't count - the filename key is unchanged).
    /// Gates `getAllBrokenImages`.
    pub media_changed: bool,
    /// Timeline, canvas, map and image files created, modified, or renamed in
    /// this batch — consumed by the frontend stores for live refresh of open
    /// views. Images are the only signal of an in-place image edit, which
    /// sets none of the flags above.
    #[serde(serialize_with = "serialize_pathbufs_as_web_strs")]
    pub changed_files: Vec<PathBuf>,
}

/// What a rename or move of `path` may have to rewrite, gathered from the
/// index before it changes. None before a vault is open.
fn rename_refs(index: &Indexer, path: &Path) -> Option<RenameRefs> {
    let mut backlinks = index
        .assets
        .get(path)
        .and_then(|asset| match asset {
            VaultAsset::Page(p) => Some(p.backlinks.clone()),
            _ => None,
        })
        .unwrap_or_default();
    // Timelines that reference the page must be rewritten too, and maps
    // whose pins or regions open it. For a map: the pages and timelines that
    // link to it with `[[map:Name]]`, and maps whose pins or regions open it.
    for linkers in [
        &index.timeline_backlinks,
        &index.map_backlinks,
        &index.map_link_backlinks,
    ] {
        if let Some(paths) = linkers.get(path) {
            backlinks.extend(paths.iter().cloned());
        }
    }
    // Canvases point at files by vault-relative path rather than by link, so
    // they aren't in the backlink graph: every one is checked.
    let canvases = index
        .assets
        .iter()
        .filter(|(_, asset)| matches!(asset, VaultAsset::Canvas))
        .map(|(path, _)| path.clone())
        .collect();
    Some(RenameRefs {
        backlinks,
        canvases,
        vault_root: index.root_path.clone()?,
    })
}

/// Inspects a batch of file events and returns a payload describing which
/// frontend data needs refreshing. Computed once per batch so `process_file_events`
/// can emit a single precisely-scoped `index-updated` event.
fn compute_update_payload(events: &[FileEvent]) -> IndexUpdatePayload {
    /// Folds a single path into the running payload, given whether the
    /// path is structurally changing (create/delete/rename) vs. being
    /// content-modified in place.
    fn visit(payload: &mut IndexUpdatePayload, path: &Path, is_structural: bool) {
        if is_markdown_file(path) {
            payload.pages_changed = true;
        } else if is_image_file(path) {
            // Content-only modifications don't change the media_resolver key,
            // and images never have tags/links, so broken_images can't shift.
            if is_structural {
                payload.media_changed = true;
            }
        } else if is_map_file(path) {
            // Map config changes can break pin/shape targets, which feed
            // broken-link checks via the page graph.
            payload.pages_changed = true;
        }
        // Timeline and canvas files don't set `pages_changed`: their links
        // never reach tags, broken-link or parse-error reports, and the
        // timeline's own viewport save would otherwise trigger a vault-wide
        // refresh after every pan. They're tracked here instead, so the
        // frontend stores live-refresh exactly the open files that changed.
        // Maps are too (a rename rewrites the pins and regions that open
        // the renamed file), and images, so the views showing an edited one
        // can fetch it again.
        if (is_timeline_file(path)
            || is_canvas_file(path)
            || is_map_file(path)
            || is_image_file(path))
            && !payload.changed_files.iter().any(|p| p == path)
        {
            payload.changed_files.push(path.to_path_buf());
        }
        if is_structural {
            payload.structure_changed = true;
        }
    }

    let mut payload = IndexUpdatePayload::default();

    // Judge each path by the whole batch, not event by event: whether it
    // existed before the batch's first event for it, against whether it exists
    // after the last. An atomic save arrives on Windows as delete + create +
    // modify of the same page, which event by event looks like the page going
    // away and coming back; netted, it's an in-place edit.
    let mut seen: Vec<&PathBuf> = Vec::new();
    let mut existence: HashMap<&PathBuf, (bool, bool)> = HashMap::new();
    let mut note = |path, existed_before: bool, exists_after: bool| {
        existence
            .entry(path)
            .and_modify(|(_, after)| *after = exists_after)
            .or_insert_with(|| {
                seen.push(path);
                (existed_before, exists_after)
            });
    };
    for event in events {
        match event {
            FileEvent::Created(p) => note(p, false, true),
            FileEvent::Modified(p) => note(p, true, true),
            FileEvent::Deleted(p) => note(p, true, false),
            FileEvent::Renamed { from, to } => {
                note(from, true, false);
                note(to, false, true);
            }
            FileEvent::FolderCreated(_) | FileEvent::FolderDeleted(_) => {
                payload.structure_changed = true;
            }
        }
    }
    for path in seen {
        let (existed_before, exists_after) = existence[path];
        visit(&mut payload, path, existed_before != exists_after);
    }
    payload
}

/// The main `World` struct containing all application subsystems and state.
///
/// This struct acts as the single source of truth for the backend. It is managed
/// directly by `tauri::State`. Its fields are wrapped in thread-safe containers
/// like `Arc<RwLock<T>>` to allow for granular locking, preventing performance
/// bottlenecks where a long write operation would block unrelated read operations.
#[derive(Debug, Clone)]
pub struct World {
    /// The root directory of the worldbuilding vault, protected for concurrent access.
    pub root_path: Arc<RwLock<Option<PathBuf>>>,
    /// Thread-safe, shared access to the vault indexer.
    pub indexer: Arc<RwLock<Indexer>>,
    /// The application's file system watcher. Wrapped in a Mutex to allow safe swapping
    /// when the vault path changes.
    watcher: Arc<Mutex<Option<Watcher>>>,
    /// The application's Markdown renderer. It is created when a vault is initialized.
    pub renderer: Arc<RwLock<Option<Renderer>>>,
    /// A component for handling all file system write operations.
    writer: Arc<RwLock<Option<Writer>>>,
    /// Held by every write made through `with_writer` (saves, creates,
    /// renames, moves, deletes) while it touches the disk, so they take turns.
    write_gate: Arc<Mutex<()>>,
    /// Dedicated watcher for the vault's CSS snippets dir. Emits
    /// `snippets-changed` so the frontend can live-reload enabled snippets.
    /// Wrapped in a Mutex so it can be swapped when the vault changes.
    snippet_watcher: Arc<Mutex<Option<SnippetWatcher>>>,
}

impl World {
    /// Creates a new, uninitialized `World` instance.
    ///
    /// This constructor sets up the shared, thread-safe state containers. The actual
    /// vault data is not loaded until `initialize_vault` is called.
    pub fn new() -> Self {
        // The indexer is created empty and wrapped for concurrent access.
        let indexer = Arc::new(RwLock::new(Indexer::default()));

        Self {
            root_path: Arc::new(RwLock::new(None)),
            indexer,
            renderer: Arc::new(RwLock::new(None)),
            // The watcher starts as None and is created when a vault is initialized.
            watcher: Arc::new(Mutex::new(None)),
            writer: Arc::new(RwLock::new(None)),
            write_gate: Arc::new(Mutex::new(())),
            snippet_watcher: Arc::new(Mutex::new(None)),
        }
    }

    /// A world with `root` open: scanned, with a writer and a renderer, but no
    /// watchers. For tests that drive commands without a running app.
    #[cfg(test)]
    pub(crate) fn for_vault(root: &Path) -> Self {
        let world = Self::new();
        let mut indexer = Indexer::new(root);
        indexer.scan_vault(root).unwrap();
        *world.indexer.write() = indexer;
        *world.root_path.write() = Some(root.to_path_buf());
        *world.writer.write() = Some(Writer::new());
        *world.renderer.write() = Some(Renderer::new(world.indexer.clone(), root.to_path_buf()));
        world
    }

    /// Returns the current vault root, or `VaultNotInitialized` if no vault is open.
    fn vault_root(&self) -> Result<PathBuf> {
        self.root_path
            .read()
            .clone()
            .ok_or(ChroniclerError::VaultNotInitialized)
    }

    /// Runs `f` against the active renderer, or returns `VaultNotInitialized`.
    fn with_renderer<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Renderer) -> Result<R>,
    {
        self.renderer
            .read()
            .as_ref()
            .ok_or(ChroniclerError::VaultNotInitialized)
            .and_then(f)
    }

    /// Runs `f` against the active writer, or returns `VaultNotInitialized`.
    ///
    /// `f` holds the write gate, so writes to the vault take turns: saves run
    /// on the main thread, but renames, moves and deletes don't, and a save
    /// landing midway through one could be lost or undone. Never take an index
    /// lock inside `f`: a save waiting at the gate would wait for it too.
    fn with_writer<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Writer) -> Result<R>,
    {
        let writer = self.writer.read();
        let writer = writer
            .as_ref()
            .ok_or(ChroniclerError::VaultNotInitialized)?;
        let _turn = self.write_gate.lock();
        f(writer)
    }

    /// Registers a batch of newly-imported files in the index and refreshes
    /// link relations. No-op for an empty batch (avoids a needless write lock
    /// and the full relation rebuild).
    fn ingest_imported_files(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let mut indexer = self.indexer.write();
        for path in paths {
            indexer.update_file(path);
        }
        indexer.rebuild_relations();
    }

    /// Initializes the world by performing a full scan of the vault directory and starting
    /// the file watcher. This is an internal method called by `change_vault`.
    /// This function modifies the interior state via locks.
    fn initialize(&self, root_path: &Path, app_handle: AppHandle) -> Result<()> {
        info!(path = %root_path.display(), "Initializing or changing vault.");

        // --- 1. Explicitly update the asset protocol scope ---
        // Covers both the vault and the hidden cache dir so generated
        // tiles/thumbnails load without requiring an app restart.
        configure_vault_scope(&app_handle, root_path);

        // --- 2. Perform Initial Scan on a new Indexer instance ---
        // This is done outside of any locks to avoid blocking other operations during the scan.
        let mut new_indexer_instance = Indexer::new(root_path);
        new_indexer_instance.scan_vault(root_path)?;

        // --- 3. Start File Watcher ---
        let mut new_watcher = Watcher::new();
        new_watcher.start(root_path)?;

        // --- 3b. Start the dedicated snippets watcher (live reload) ---
        // The main watcher ignores hidden subdirs and `.css`, so snippet edits
        // need their own watcher. Clone the handle since `app_handle` is later
        // moved into the file-event task.
        let new_snippet_watcher = start_snippet_watcher(root_path, app_handle.clone());

        // --- 4. Subscribe to File Events ---
        let event_receiver = new_watcher.subscribe();

        // --- 5. Create File System Writer and Renderer ---
        let new_writer = Writer::new();
        // The Renderer is created here, now that we have the vault path.
        let new_renderer = Renderer::new(self.indexer.clone(), root_path.to_path_buf());

        // --- 6. Lock and Update Shared State ---
        // The lock scope is kept as short as possible.
        {
            // The watcher is replaced. The old watcher is dropped, automatically stopping its thread.
            *self.watcher.lock() = Some(new_watcher);
            // Likewise swap in the new snippets watcher; the old one stops on drop.
            *self.snippet_watcher.lock() = new_snippet_watcher;
            *self.root_path.write() = Some(root_path.to_path_buf());
            // The fully scanned indexer replaces the old one.
            *self.indexer.write() = new_indexer_instance;
            *self.writer.write() = Some(new_writer);
            // Set the newly created renderer.
            *self.renderer.write() = Some(new_renderer);
        }

        // --- 7. Spawn Background Event Processing Task ---
        // The task is given its own handle to the world's state.
        let indexer_clone = self.indexer.clone();
        let writer_clone = self.writer.clone();
        // Use Tauri's async runtime instead of tokio::spawn
        tauri::async_runtime::spawn(async move {
            Self::process_file_events(app_handle, indexer_clone, writer_clone, event_receiver)
                .await;
        });

        info!(
            "World initialized successfully for path: {}",
            root_path.display()
        );
        Ok(())
    }

    /// Changes the vault path, saves the configuration, and re-initializes the world.
    pub fn change_vault(&self, path: String, app_handle: AppHandle) -> Result<()> {
        // 1. Save the new path to the configuration file.
        config::set_vault_path(path.clone(), &app_handle)?;

        // 2. Initialize the world with the new path.
        self.initialize(Path::new(&path), app_handle)
    }

    /// Background task that collects and processes file events from the watcher.
    ///
    /// This task implements a "sliding window" debouncing strategy.
    /// It collects events and only triggers processing when the stream of events
    /// pauses for `DEBOUNCE_INTERVAL`. This is crucial for performance during
    /// bulk operations (like unzip, git checkout, or batch renames).
    #[instrument(level = "debug", skip(app_handle, indexer, writer, event_receiver))]
    async fn process_file_events(
        app_handle: AppHandle,
        indexer: Arc<RwLock<Indexer>>,
        writer: Arc<RwLock<Option<Writer>>>,
        mut event_receiver: broadcast::Receiver<FileEvent>,
    ) {
        loop {
            // --- 1. Wait for the first event ---
            let first_event = match event_receiver.recv().await {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Closed) => {
                    info!("Event channel closed, stopping file event processing");
                    break;
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!("Event channel lagged, skipped {} events", skipped);
                    continue;
                }
            };

            let mut events_batch = vec![first_event];
            let batch_start_time = std::time::Instant::now();

            // --- 2. Sliding Window Collection ---
            // Keep collecting events until we get a quiet period OR we hit the max delay.
            loop {
                // Calculate how much longer we can theoretically wait before force-processing
                let elapsed = batch_start_time.elapsed();
                if elapsed >= MAX_DEBOUNCE_DELAY {
                    info!(
                        "Max batch delay reached, forcing process of {} events",
                        events_batch.len()
                    );
                    break;
                }

                // Wait for either the debounce interval to pass (silence) OR a new event
                tokio::select! {
                    // Case A: The silence timer expires. No new events came in.
                    _ = sleep(DEBOUNCE_INTERVAL) => {
                        // The stream has paused, time to process.
                        break;
                    }
                    // Case B: A new event arrived before the timer expired.
                    res = event_receiver.recv() => {
                        match res {
                            Ok(event) => {
                                events_batch.push(event);
                                // Loop continues, which effectively resets the sleep timer
                                // because `tokio::select!` cancels the `sleep` future and
                                // we create a new one in the next iteration.
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                // Channel closed, process what we have then exit outer loop
                                break;
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                // If we lag, just continue collecting what we can
                                continue;
                            }
                        }
                    }
                }
            }

            // If we have events, process them.
            if !events_batch.is_empty() {
                // Remove duplicate events for the same path to save processing time
                // (e.g., keeping only the last event for a specific file if appropriate,
                // though for now we just process the batch as is to be safe).

                info!("Processing batch of {} file events", events_batch.len());

                // --- 3. Transactional Backlink Updates (for renames) ---
                for event in &events_batch {
                    if let FileEvent::Renamed { from, to } = &event {
                        if let Some(writer) = writer.read().clone() {
                            // Gathered from the index *before* it's updated. A
                            // path the index doesn't know has nothing referring
                            // to it: a temp file, or the echo of an in-app
                            // rename, which updated the index already.
                            let refs = {
                                let index = indexer.read();
                                if index.assets.contains_key(from) {
                                    rename_refs(&index, from)
                                } else {
                                    None
                                }
                            };
                            let Some(refs) = refs else { continue };
                            // Renamed out of the vault (an editor backup, the
                            // trash): references must not follow it there.
                            if !is_tracked_path(to, &refs.vault_root) || refs.is_empty() {
                                continue;
                            }
                            info!(
                                "External rename detected; checking {} backlinks and {} canvases...",
                                refs.backlinks.len(),
                                refs.canvases.len()
                            );
                            if let Err(e) = writer.update_backlinks_for_rename(from, to, &refs) {
                                error!(
                                    "Failed to update backlinks for external rename from {:?} to {:?}: {}",
                                    from, to, e
                                );
                            }
                        }
                    }
                }

                // --- 4. Batch Index Update ---
                {
                    let mut index = indexer.write();
                    index.handle_event_batch(&events_batch);
                }

                // --- 5. Determine Update Scope ---
                // Compute a precisely-scoped payload so the frontend only
                // refetches the views that could have changed.
                let payload = compute_update_payload(&events_batch);

                // --- 6. Notify Frontend ---
                if let Err(e) = app_handle.emit("index-updated", payload) {
                    error!("Failed to emit index-updated event: {}", e);
                }
            }
        }
        info!("File event processing task stopped");
    }

    // --- Data Accessors ---

    /// Returns all tags and the pages that reference them, sorted alphabetically.
    pub fn get_all_tags(&self) -> Result<Vec<(String, Vec<PageHeader>)>> {
        self.indexer.read().get_all_tags()
    }

    /// Returns the file tree structure of the vault for frontend display.
    pub fn get_file_tree(&self) -> Result<FileNode> {
        self.indexer.read().get_file_tree()
    }

    /// Processes raw markdown content and returns the fully rendered page data.
    pub fn render_page_preview(&self, content: &str) -> Result<RenderedPage> {
        self.with_renderer(|r| r.render_page_preview(content))
    }

    /// Renders a string of pure Markdown to a `RenderedPage` object.
    /// This bypasses all wikilink and frontmatter processing.
    pub fn render_markdown(&self, markdown: &str) -> Result<RenderedPage> {
        self.with_renderer(|r| r.render_markdown(markdown))
    }

    /// Fetches and renders all data required for the main file view.
    pub fn build_page_view(&self, path: &str) -> Result<FullPageData> {
        self.with_renderer(|r| r.build_page_view(path))
    }

    /// Returns a list of all directory paths in the vault.
    pub fn get_all_directory_paths(&self) -> Result<Vec<PathBuf>> {
        self.indexer.read().get_all_directory_paths()
    }

    /// Converts a relative or absolute image path to a Base64 Data URL string.
    pub fn get_image_as_base64(&self, path: &str) -> Result<String> {
        self.with_renderer(|r| Ok(r.convert_image_path_to_data_url(path)))
    }

    /// Returns the best source string (Asset URL or Base64) for a given image path.
    pub fn get_image_source(&self, path: &str) -> Result<String> {
        self.with_renderer(|r| Ok(r.get_image_source(path)))
    }

    /// Returns a URL for a cached thumbnail of the given image, generating
    /// it on first request. On any generation failure (unsupported format,
    /// decode error, missing file), falls back to the full-size source so
    /// the gallery tile still displays something.
    pub async fn get_image_thumbnail(&self, path: &str) -> Result<String> {
        let root = self.vault_root()?;
        let image_path = PathBuf::from(path);

        match crate::thumbnailer::get_image_thumbnail_async(root, image_path).await {
            Ok(thumb_path) => self.get_image_source(&thumb_path.to_string_lossy()),
            Err(_) => self.get_image_source(path),
        }
    }

    /// Reads a `.cmap` file from the vault and returns its raw JSON content.
    pub fn get_map_config(&self, path: &str) -> Result<String> {
        self.indexer.read().get_map_config(path)
    }

    /// Reads a `.canvas` file from the vault and returns its raw JSON content.
    pub fn get_canvas_data(&self, path: &str) -> Result<String> {
        self.indexer.read().get_canvas_data(path)
    }

    /// Returns the raw JSON of a `.timeline` file. The frontend parses once.
    pub fn get_timeline_data(&self, path: &str) -> Result<String> {
        self.indexer.read().get_timeline_data(path)
    }

    /// Every page with a `date:` frontmatter field, for timeline ingestion.
    pub fn get_dated_pages(&self) -> Vec<DatedPageInfo> {
        self.indexer.read().get_dated_pages()
    }

    /// Returns cached tile info for a map layer image, or `None` if no
    /// pyramid is on disk. Pure read — never triggers generation.
    ///
    /// The frontend awaits this before mounting a layer so a pre-cached
    /// pyramid skips the full-resolution image fallback entirely.
    pub fn lookup_layer_tile_info(
        &self,
        image_filename: &str,
    ) -> Result<Option<crate::tiler::TileSetInfo>> {
        let root = self.vault_root()?;

        let image_path = {
            let indexer = self.indexer.read();
            indexer
                .media_resolver
                .get(&image_filename.to_lowercase())
                .cloned()
        };

        Ok(image_path.and_then(|p| crate::tiler::lookup_tile_info(&root, &p)))
    }

    /// Generates (or returns cached) tile pyramid data for a map layer image.
    ///
    /// Delegates to `tiler::generate_tiles_async` which runs the
    /// CPU-bound work on a blocking thread so progress events can be
    /// delivered to the frontend in real-time.
    pub async fn ensure_layer_tiles(
        &self,
        image_filename: &str,
        app_handle: AppHandle,
    ) -> Result<crate::tiler::TileSetInfo> {
        let root = self.vault_root()?;

        // Resolve the image filename → absolute path via the indexer's media resolver.
        let image_path = {
            let indexer = self.indexer.read();
            indexer
                .media_resolver
                .get(&image_filename.to_lowercase())
                .cloned()
                .ok_or_else(|| ChroniclerError::FileNotFound(PathBuf::from(image_filename)))?
        };

        // 3. Generate tiles on a blocking thread (or return cached result).
        crate::tiler::generate_tiles_async(root, image_path, app_handle).await
    }

    /// Returns a list of all broken links in the vault.
    pub fn get_all_broken_links(&self) -> Result<Vec<BrokenLink>> {
        self.indexer.read().get_all_broken_links()
    }

    /// Returns a list of all broken image references in the vault.
    pub fn get_all_broken_images(&self) -> Result<Vec<BrokenImage>> {
        self.indexer.read().get_all_broken_images()
    }

    /// Returns a list of all pages with parsing errors.
    pub fn get_all_parse_errors(&self) -> Result<Vec<ParseError>> {
        self.indexer.read().get_all_parse_errors()
    }

    // --- Synchronous File System Operations (from UI) ---

    /// Writes content to a page on disk.
    /// This method doesn't need to modify the index directly, as the file watcher
    /// will detect the change and send an event.
    pub fn write_page_content(&self, path: &str, content: &str) -> Result<()> {
        self.with_writer(|w| w.write_page_content(Path::new(path), content))
    }

    /// Creates a new markdown file, optionally using a template.
    pub fn create_new_file(
        &self,
        parent_dir: String,
        file_name: String,
        template_path: Option<String>,
    ) -> Result<PageHeader> {
        // Read the template content if a path is provided.
        let template_content = template_path
            .map(|p| fs::read_to_string(Path::new(&p)))
            .transpose()?;

        let page_header =
            self.with_writer(|w| w.create_new_file(&parent_dir, &file_name, template_content))?;

        // A brand-new page has no backlinks pointing at it yet and its own
        // outgoing links (from the template, if any) become visible as soon
        // as the watcher picks up the create and runs a proper batch rebuild.
        // We only need the asset registered so the next command (e.g.
        // `build_page_view`) can find it.
        self.indexer
            .write()
            .apply_event(&FileEvent::Created(page_header.path.clone()));

        Ok(page_header)
    }

    /// Creates a new, empty folder.
    pub fn create_new_folder(&self, parent_dir: String, folder_name: String) -> Result<()> {
        let new_path = self.with_writer(|w| w.create_new_folder(&parent_dir, &folder_name))?;

        // Folders don't participate in the relation graph, so registering
        // the directory asset is sufficient; skip the rebuild.
        self.indexer
            .write()
            .apply_event(&FileEvent::FolderCreated(new_path));

        Ok(())
    }

    /// Renames a file or folder in-place and synchronously updates the index.
    /// Returns the new path of the renamed item.
    pub fn rename_path(&self, path: PathBuf, new_name: String) -> Result<PathBuf> {
        // Get necessary info from the indexer before performing the operation.
        let refs =
            rename_refs(&self.indexer.read(), &path).ok_or(ChroniclerError::VaultNotInitialized)?;

        let new_path = self.with_writer(|w| w.rename_path(&path, &new_name, &refs))?;

        // After the transaction succeeds, update the indexer's in-memory state.
        self.indexer
            .write()
            .handle_event_and_rebuild(&FileEvent::Renamed {
                from: path,
                to: new_path.clone(), // Clone the new path for the event
            });

        // Return the new path to the caller (and ultimately the frontend).
        Ok(new_path)
    }

    /// Moves a file or folder to a new directory, updating links and the index.
    /// Returns the new path of the moved item.
    pub fn move_path(&self, source_path: PathBuf, dest_dir: PathBuf) -> Result<PathBuf> {
        // Get backlinks from the indexer *before* the move.
        let refs = rename_refs(&self.indexer.read(), &source_path)
            .ok_or(ChroniclerError::VaultNotInitialized)?;

        // The writer performs the transactional move on the file system.
        let new_path = self.with_writer(|w| w.move_path(&source_path, &dest_dir, &refs))?;

        // After the move succeeds, notify the indexer of the rename event.
        self.indexer
            .write()
            .handle_event_and_rebuild(&FileEvent::Renamed {
                from: source_path,
                to: new_path.clone(), // Clone the new path for the event
            });

        // Return the new path to the caller.
        Ok(new_path)
    }

    /// Deletes a file or folder (by moving to OS trash) and synchronously updates the index.
    ///
    /// Includes a safety guard that prevents deletion of the vault root or its
    /// direct children, protecting against catastrophic data loss.
    pub fn delete_path(&self, path: PathBuf) -> Result<()> {
        let vault_root = self.vault_root()?;

        let event = if path.is_dir() {
            FileEvent::FolderDeleted(path.clone())
        } else {
            FileEvent::Deleted(path.clone())
        };

        self.with_writer(|w| w.delete_path(&path, &vault_root))?;
        self.indexer.write().handle_event_and_rebuild(&event);
        Ok(())
    }

    /// Duplicates a page and synchronously updates the index.
    pub fn duplicate_page(&self, path: String) -> Result<PageHeader> {
        let new_page_header = self.with_writer(|w| w.duplicate_page(&PathBuf::from(path)))?;

        // The duplicate may have outgoing links copied from the source, but
        // the backlinks on its targets will be refreshed when the watcher
        // processes the create event. All we need synchronously is for the
        // new asset to exist in the index.
        self.indexer
            .write()
            .apply_event(&FileEvent::Created(new_page_header.path.clone()));

        Ok(new_page_header)
    }

    // --- Document Import Operations ---

    /// Converts individual docx files and adds them to the vault, then updates the index.
    pub fn import_docx_files(
        &self,
        app_handle: &AppHandle,
        docx_paths: Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>> {
        let output_dir = self.vault_root()?;
        let converted_paths =
            importer::convert_docx_to_markdown(app_handle, docx_paths, output_dir)?;
        self.ingest_imported_files(&converted_paths);
        Ok(converted_paths)
    }

    /// Scans a directory for .docx files, imports them, and updates the index.
    ///
    /// This method acts as a coordinator. It determines the output directory,
    /// delegates the scanning and conversion logic to the `importer` module,
    /// and then performs its primary responsibility: updating the application index
    /// with the newly created files.
    pub fn import_docx_from_folder(
        &self,
        app_handle: &AppHandle,
        folder_path: PathBuf,
    ) -> Result<Vec<PathBuf>> {
        let output_dir = self.vault_root()?;
        let converted_paths =
            importer::convert_docx_in_folder(app_handle, &folder_path, output_dir)?;
        self.ingest_imported_files(&converted_paths);
        Ok(converted_paths)
    }

    /// Imports a MediaWiki XML dump, converting pages to Markdown.
    pub async fn import_mediawiki_dump(
        &self,
        app_handle: AppHandle,
        xml_path: PathBuf,
    ) -> Result<Vec<PathBuf>> {
        let output_dir = self.vault_root()?;
        let imported_paths =
            mediawiki_importer::import_mediawiki_dump(app_handle, xml_path, output_dir).await?;
        self.ingest_imported_files(&imported_paths);

        Ok(imported_paths)
    }
}

/// Provides a default, empty `World` instance.
///
/// This implementation allows for the creation of a `World` using `World::default()`.
impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn payload_collects_changed_timeline_and_canvas_paths() {
        let events = vec![
            FileEvent::Modified(PathBuf::from("/v/history.timeline")),
            FileEvent::Modified(PathBuf::from("/v/notes.md")),
            FileEvent::Renamed {
                from: PathBuf::from("/v/a.canvas"),
                to: PathBuf::from("/v/b.canvas"),
            },
            FileEvent::Modified(PathBuf::from("/v/history.timeline")), // duplicate
        ];
        let payload = compute_update_payload(&events);
        assert_eq!(
            payload.changed_files,
            vec![
                PathBuf::from("/v/history.timeline"),
                PathBuf::from("/v/a.canvas"),
                PathBuf::from("/v/b.canvas"),
            ]
        );
        // Markdown files don't enter changed_files (no store consumes them).
        assert!(payload.pages_changed);
    }

    #[test]
    fn timeline_edit_refreshes_only_that_file() {
        let path = PathBuf::from("/v/history.timeline");
        let payload = compute_update_payload(&[FileEvent::Modified(path.clone())]);
        assert_eq!(payload.changed_files, vec![path]);
        assert!(!payload.pages_changed);
        assert!(!payload.structure_changed);
        assert!(!payload.media_changed);
    }

    /// Windows reports an atomic save (write a temp file, rename it over the
    /// page) as the page being deleted, created and modified. The page was
    /// there before and is there after, so the tree hasn't changed: treating
    /// it as structural refetched the whole file tree after every save.
    #[test]
    fn atomic_save_is_a_content_change_not_a_structural_one() {
        let page = PathBuf::from("/v/Gavana.md");
        let payload = compute_update_payload(&[
            FileEvent::Deleted(page.clone()),
            FileEvent::Created(page.clone()),
            FileEvent::Modified(page),
        ]);
        assert!(payload.pages_changed);
        assert!(!payload.structure_changed);

        let image = PathBuf::from("/v/map.png");
        let payload =
            compute_update_payload(&[FileEvent::Deleted(image.clone()), FileEvent::Created(image)]);
        assert!(!payload.structure_changed);
        assert!(!payload.media_changed);
    }

    #[test]
    fn files_appearing_or_disappearing_are_still_structural() {
        let page = || PathBuf::from("/v/New.md");
        let image = || PathBuf::from("/v/new.png");
        let structural = |events: &[FileEvent]| compute_update_payload(events).structure_changed;

        assert!(structural(&[FileEvent::Created(page())]));
        assert!(structural(&[
            FileEvent::Created(page()),
            FileEvent::Modified(page())
        ]));
        assert!(structural(&[FileEvent::Deleted(page())]));
        assert!(structural(&[
            FileEvent::Modified(page()),
            FileEvent::Deleted(page())
        ]));
        assert!(structural(&[FileEvent::Renamed {
            from: page(),
            to: PathBuf::from("/v/Renamed.md"),
        }]));
        assert!(compute_update_payload(&[FileEvent::Created(image())]).media_changed);
        assert!(compute_update_payload(&[FileEvent::Deleted(image())]).media_changed);
    }

    #[test]
    fn rename_map_updates_linking_page() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Old.cmap"), r#"{"title":"Old"}"#).unwrap();
        std::fs::write(root.join("Page.md"), "See [[map:Old#Gate]].").unwrap();
        let mut index = Indexer::new(root);
        index.scan_vault(root).unwrap();
        let map = std::fs::canonicalize(root.join("Old.cmap")).unwrap();
        let page = std::fs::canonicalize(root.join("Page.md")).unwrap();

        let refs = rename_refs(&index, &map).unwrap();
        assert!(refs.backlinks.contains(&page));

        Writer::new().rename_path(&map, "New", &refs).unwrap();
        assert_eq!(
            std::fs::read_to_string(&page).unwrap(),
            "See [[map:New#Gate]]."
        );
    }

    #[test]
    fn rename_refs_include_maps_whose_pins_or_regions_open_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Old.cmap"), r#"{"title":"Old"}"#).unwrap();
        std::fs::write(root.join("Capital.md"), "# Capital").unwrap();
        std::fs::write(
            root.join("World.cmap"),
            r#"{"title":"World","pins":[{"id":"p","targetMap":"old"}]}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("Region.cmap"),
            r#"{"title":"Region","shapes":[{"id":"s","targetPage":"Capital"}]}"#,
        )
        .unwrap();
        let mut index = Indexer::new(root);
        index.scan_vault(root).unwrap();
        let canon = |name: &str| std::fs::canonicalize(root.join(name)).unwrap();

        let map_refs = rename_refs(&index, &canon("Old.cmap")).unwrap();
        assert!(map_refs.backlinks.contains(&canon("World.cmap")));
        assert!(!map_refs.backlinks.contains(&canon("Region.cmap")));

        let page_refs = rename_refs(&index, &canon("Capital.md")).unwrap();
        assert!(page_refs.backlinks.contains(&canon("Region.cmap")));
        assert!(!page_refs.backlinks.contains(&canon("World.cmap")));
    }

    /// Editing an image in place leaves the tree and the broken-image report
    /// alone, but the views showing it still need to know.
    #[test]
    fn image_edit_names_the_image() {
        let image = PathBuf::from("/v/portrait.png");
        let payload = compute_update_payload(&[FileEvent::Modified(image.clone())]);
        assert_eq!(payload.changed_files, vec![image.clone()]);
        assert!(!payload.media_changed);
        assert!(!payload.structure_changed);

        // Editors that save atomically arrive as delete + create.
        let payload = compute_update_payload(&[
            FileEvent::Deleted(image.clone()),
            FileEvent::Created(image.clone()),
        ]);
        assert_eq!(payload.changed_files, vec![image]);
    }

    #[test]
    fn map_edit_refreshes_that_map() {
        let path = PathBuf::from("/v/world.cmap");
        let payload = compute_update_payload(&[FileEvent::Modified(path.clone())]);
        assert_eq!(payload.changed_files, vec![path]);
    }

    /// Renames, moves and deletes run off the main thread, so a save could
    /// otherwise land in the middle of one: between a rename reading a page
    /// whose links it updates and writing it back, say, which loses the save.
    #[test]
    fn a_save_waits_while_another_write_is_under_way() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let page = root.join("Page.md");
        let world = World::for_vault(&root);

        let under_way = world.write_gate.lock();
        let saving = {
            let (world, page) = (world.clone(), page.clone());
            std::thread::spawn(move || world.write_page_content(page.to_str().unwrap(), "saved"))
        };
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !page.exists(),
            "the save landed while another write was under way"
        );

        drop(under_way);
        saving.join().unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "saved");
    }

    /// Saves run on the main thread. One that waited for a delete (or a
    /// rename or move) to update the index would wait out the rebuild that
    /// update has to queue behind, freezing the window as before.
    #[test]
    fn a_save_does_not_wait_for_a_delete_to_update_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let gone = root.join("Gone.md");
        std::fs::write(&gone, "# Gone").unwrap();
        let world = World::for_vault(&root);

        let rebuild = world.indexer.write();
        let deleting = {
            let (world, gone) = (world.clone(), gone.clone());
            // To the trash of the temp dir's filesystem.
            std::thread::spawn(move || world.delete_path(gone))
        };
        // Trashed, so it's on to the index, which the rebuild holds.
        let deadline = Instant::now() + Duration::from_secs(5);
        while gone.exists() {
            assert!(
                Instant::now() < deadline,
                "the delete never trashed the page"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let (saved_tx, saved_rx) = std::sync::mpsc::channel();
        {
            let (world, page) = (world.clone(), root.join("Page.md"));
            std::thread::spawn(move || {
                let _ = saved_tx.send(world.write_page_content(page.to_str().unwrap(), "saved"));
            });
        }
        let saved = saved_rx.recv_timeout(Duration::from_secs(2));
        drop(rebuild);
        deleting.join().unwrap().unwrap();
        saved
            .expect("the save waited for the delete to update the index")
            .unwrap();
    }
}
