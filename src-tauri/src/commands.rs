//! Tauri command handlers for the worldbuilding application.
//!
//! These commands bridge the frontend (Svelte/JavaScript) and backend (Rust) functionality.
//! All commands are async-capable and automatically manage thread safety via Tauri's State system.

use crate::licensing;
use crate::licensing::License;
use crate::models::{
    BrokenImage, BrokenLink, DatedPageInfo, FullPageData, ImportedImage, PageHeader, ParseError,
    Snippet,
};
use crate::{
    calendars, config,
    error::{ChroniclerError, Result},
    fonts, importer,
    models::{FileNode, RenderedPage},
    snippets, themes,
    world::World,
};
use chrono::{Local, NaiveDate};
use std::path::{Path, PathBuf};
use tauri::{command, AppHandle, Manager, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_opener::OpenerExt;
use tracing::instrument;

// --- Vault and Initialization ---

/// Returns the active vault path for this session, falling back to the
/// on-disk config when no vault is yet open.
///
/// Reading from the World's in-memory `root_path` keeps the running session
/// stable when a second instance rewrites the shared config (e.g. by
/// switching its own vault) — otherwise a later `world.initialize()` refresh
/// would surface the *other* instance's vault as ours and any UI that builds
/// paths from `$vaultPath` would target the wrong directory.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn get_vault_path(world: State<World>, app_handle: AppHandle) -> Result<Option<String>> {
    if let Some(p) = world.root_path.read().clone() {
        return Ok(Some(p.to_string_lossy().into_owned()));
    }
    config::get_vault_path(&app_handle)
}

/// Retrieves the list of recently opened vaults.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn get_recent_vaults(app_handle: AppHandle) -> Result<Vec<String>> {
    let config = config::load(&app_handle)?;
    Ok(config.recent_vaults)
}

/// Removes a vault from the recent vaults history.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn remove_recent_vault(path: String, app_handle: AppHandle) -> Result<()> {
    config::remove_recent_vault(path, &app_handle)
}

/// Sets the vault path, saves it to config, and initializes the world state.
/// This uses fine-grained locking internally instead of a single write lock on the world.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn initialize_vault(path: String, world: State<World>, app_handle: AppHandle) -> Result<()> {
    world.change_vault(path, app_handle)
}

// --- Image Insertion ---

/// The active vault's root directory, or `VaultNotInitialized` if none is open.
fn vault_root(world: &State<World>) -> Result<PathBuf> {
    world
        .root_path
        .read()
        .clone()
        .ok_or(ChroniclerError::VaultNotInitialized)
}

/// Copies an image file from disk (chosen via the OS picker) into `dir` (a
/// vault-relative directory) and returns the resulting reference. `name_override`
/// replaces the source filename when the "prompt for name" flow supplies one.
#[command]
#[instrument(skip(world), err(Debug))]
pub fn import_image_file(
    world: State<World>,
    source_path: String,
    dir: String,
    name_override: Option<String>,
) -> Result<ImportedImage> {
    crate::images::import_image_from_path(
        &vault_root(&world)?,
        Path::new(&source_path),
        &dir,
        name_override.as_deref(),
    )
}

/// Everything the paste path needs from the OS clipboard, read in one pass.
struct ClipboardContents {
    /// Raw RGBA pixels and their dimensions: a screenshot or "Copy Image".
    bitmap: Option<(Vec<u8>, u32, u32)>,
    /// Plain text; for a copy made in a file manager this is a `file://` list.
    text: Option<String>,
}

/// Reads both clipboard forms, copying out owned data and nothing more.
///
/// Must only be called via [`read_clipboard`], which puts it on the thread the
/// platform requires. Decoding, encoding and disk writes stay out of here so
/// they never land on macOS's main thread.
fn read_clipboard_contents(app: &AppHandle) -> ClipboardContents {
    let clipboard = app.clipboard();
    ClipboardContents {
        // The `Image` borrows the clipboard, so the pixels must be copied out
        // before this returns.
        bitmap: clipboard
            .read_image()
            .ok()
            .map(|image| (image.rgba().to_vec(), image.width(), image.height())),
        text: clipboard.read_text().ok(),
    }
}

/// Reads the OS clipboard on whichever thread the current platform requires.
///
/// The two desktop platforms have *opposite* requirements here, and violating
/// either is fatal rather than merely wrong - so both halves are deliberately
/// kept side by side. Deleting one of them reintroduces a shipped bug:
///
///   * GTK/WebKitGTK (Linux): the read must **not** run on the main thread.
///     Reading the OS clipboard blocks until the clipboard's owner responds,
///     and after a copy made inside Chronicler the owner is our own webview,
///     which answers selection requests from that same (now blocked) main loop
///     - a self-deadlock that froze the whole app on paste.
///   * AppKit (macOS): the read must run **only** on the main thread.
///     `NSPasteboard` is not thread-safe, but `arboard` asserts `Send`/`Sync`
///     on it regardless, so nothing stops a worker thread from racing WebKit's
///     own main-thread pasteboard access during the same Cmd+V. The loser
///     corrupts the pasteboard's internal type cache and the next `objc_msgSend`
///     dereferences garbage, segfaulting the app on every paste.
///
/// Note that the plugin's own docs state only the Linux half, so following them
/// is what produced the macOS crash.
///
/// Callers stay `async` on both paths, so awaiting the result never blocks the
/// main thread and the Linux freeze cannot return through the macOS branch.
async fn read_clipboard(app_handle: AppHandle) -> Result<ClipboardContents> {
    // `cfg!` rather than `#[cfg]`: both APIs exist on every platform, so this
    // keeps the two rules in one place where the contrast is visible.
    if cfg!(target_os = "macos") {
        // `run_on_main_thread` hands the closure to the event loop and returns
        // immediately, so a one-shot channel carries the result back.
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = app_handle.clone();
        app_handle.run_on_main_thread(move || {
            // A send error only means the command future was dropped.
            let _ = tx.send(read_clipboard_contents(&handle));
        })?;
        rx.await.map_err(|_| {
            ChroniclerError::ImageImport("Clipboard read did not complete".to_string())
        })
    } else {
        tokio::task::spawn_blocking(move || read_clipboard_contents(&app_handle))
            .await
            .map_err(|e| ChroniclerError::ImageImport(format!("Task join error: {e}")))
    }
}

/// Whether the OS clipboard currently holds raw image data (a bitmap). Lets the
/// editor decide whether to prompt for a filename before pasting, without
/// prompting on ordinary text pastes.
#[command]
#[instrument(skip(app_handle))]
pub async fn clipboard_has_image(app_handle: AppHandle) -> bool {
    read_clipboard(app_handle)
        .await
        // This returns `bool`, so `err(Debug)` can't apply; log the failure
        // here instead of letting it vanish into `false`.
        .inspect_err(|error| tracing::error!(?error))
        .is_ok_and(|contents| contents.bitmap.is_some())
}

/// Imports image(s) from the OS clipboard into `dir` (a vault-relative
/// directory), returning a reference per image — an empty list when the
/// clipboard holds no image, so the editor can let a normal text paste proceed.
/// Backs Ctrl/Cmd+V image paste; reading the clipboard at the OS layer works
/// where the webview's own clipboard does not (notably WebKitGTK on Linux).
///
/// Two cases are covered:
///   * raw image data (a screenshot or "Copy Image") arrives as a bitmap, is
///     encoded to PNG, and is named from `name_override` if given, else
///     `<page_name>-<timestamp>.png`;
///   * file(s) copied in a file manager arrive as a `file://` path list and are
///     imported from disk under their original names.
///
/// The clipboard is read once up front, on the thread [`read_clipboard`] picks
/// for the platform; the rest runs in `spawn_blocking` because encoding a
/// full-screen screenshot to PNG would otherwise stall an async worker for
/// hundreds of milliseconds.
#[command]
#[instrument(skip(app_handle, world), err(Debug))]
pub async fn import_image_from_clipboard(
    app_handle: AppHandle,
    world: State<'_, World>,
    page_name: String,
    dir: String,
    name_override: Option<String>,
) -> Result<Vec<ImportedImage>> {
    // Snapshot before the clipboard read. A missing vault only matters once the
    // clipboard actually yields an image, so the error is deferred to the point
    // of use and a plain text paste still returns Ok.
    let root = world.root_path.read().clone();
    let contents = read_clipboard(app_handle).await?;

    tokio::task::spawn_blocking(move || {
        let vault_root = || root.clone().ok_or(ChroniclerError::VaultNotInitialized);

        // Case 1: a raw bitmap (screenshot, "Copy Image" from a browser/viewer).
        if let Some((rgba, width, height)) = contents.bitmap {
            let vault_root = vault_root()?;
            let png = crate::images::encode_rgba_png(width, height, &rgba)?;
            // A user-supplied name (from the prompt) is authoritative; otherwise
            // fall back to `<page>-<timestamp>.png`.
            let name = name_override.unwrap_or_else(|| {
                let base = match page_name.trim() {
                    "" => "image",
                    s => s,
                };
                format!("{base}-{}.png", Local::now().format("%Y%m%d-%H%M%S"))
            });
            let imported = crate::images::write_image_into_vault(&vault_root, &png, &name, &dir)?;
            return Ok(vec![imported]);
        }

        // Case 2: file(s) copied in a file manager arrive as a `file://` path list.
        if let Some(text) = contents.text {
            let paths = crate::images::image_paths_from_clipboard_text(&text);
            if !paths.is_empty() {
                let vault_root = vault_root()?;
                return paths
                    .iter()
                    .map(|p| crate::images::import_image_from_path(&vault_root, p, &dir, None))
                    .collect();
            }
        }

        Ok(Vec::new())
    })
    .await
    .map_err(|e| ChroniclerError::ImageImport(format!("Task join error: {e}")))?
}

// --- Data Retrieval ---

/// Runs `work` against the world on Tokio's blocking pool.
///
/// A synchronous command runs on the thread that dispatched it: in the app,
/// the main thread, which also feeds the webview its input. Any command that
/// takes the indexer's lock may wait for it there, as every save's rebuild
/// holds it for as long as it takes (~1s in a vault of ~13k pages), and that
/// froze the whole window, typing included. Waiting here costs the UI nothing.
async fn off_main_thread<T, F>(world: State<'_, World>, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&World) -> Result<T> + Send + 'static,
{
    let world = world.inner().clone();
    // Keeps whatever the work logs nested under the command's span.
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || span.in_scope(|| work(&world)))
        .await
        .map_err(std::io::Error::from)?
}

/// Runs a read of the vault index off the main thread: see `off_main_thread`.
///
/// Saves stay synchronous on purpose: the main thread runs them one at a
/// time in the order they were sent, so two quick saves of a page can't land
/// out of order, and a save always finishes before any later read starts.
async fn read_index<T, F>(world: State<'_, World>, read: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&World) -> Result<T> + Send + 'static,
{
    off_main_thread(world, read).await
}

/// Returns the tag index, mapping tags to lists of pages that contain them.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_all_tags(world: State<'_, World>) -> Result<Vec<(String, Vec<PageHeader>)>> {
    read_index(world, |w| w.get_all_tags()).await
}

/// Returns the hierarchical file tree structure of the vault.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_file_tree(world: State<'_, World>) -> Result<FileNode> {
    read_index(world, |w| w.get_file_tree()).await
}

/// Returns a list of all directory paths in the vault.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_all_directory_paths(world: State<'_, World>) -> Result<Vec<PathBuf>> {
    read_index(world, |w| w.get_all_directory_paths()).await
}

/// Returns a list of all broken links in the vault.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_all_broken_links(world: State<'_, World>) -> Result<Vec<BrokenLink>> {
    read_index(world, |w| w.get_all_broken_links()).await
}

/// Returns a list of all broken image references in the vault.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_all_broken_images(world: State<'_, World>) -> Result<Vec<BrokenImage>> {
    read_index(world, |w| w.get_all_broken_images()).await
}

/// Returns a list of all pages with YAML parsing errors.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_all_parse_errors(world: State<'_, World>) -> Result<Vec<ParseError>> {
    read_index(world, |w| w.get_all_parse_errors()).await
}

// --- Page Rendering and Content ---

/// Processes raw markdown content, renders it to HTML with wikilinks resolved,
/// and returns a structured object for the frontend preview.
#[command]
#[instrument(skip(content, world), err(Debug))]
pub async fn render_page_preview(content: String, world: State<'_, World>) -> Result<RenderedPage> {
    read_index(world, move |w| w.render_page_preview(&content)).await
}

/// Parses the file on disk, renders the markdown to HTML, and returns a composed
/// object containing the raw content, and the rendered preview.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn build_page_view(path: String, world: State<'_, World>) -> Result<FullPageData> {
    read_index(world, move |w| w.build_page_view(&path)).await
}

/// Renders a string of pure Markdown to a `RenderedPage` object containing only HTML.
/// This command does not process wikilinks or frontmatter.
#[command]
#[instrument(skip(content, world), err(Debug))]
pub fn render_markdown(content: String, world: State<World>) -> Result<RenderedPage> {
    world.render_markdown(&content)
}

/// Converts a relative or absolute image path to a Base64 Data URL string.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_image_as_base64(path: String, world: State<'_, World>) -> Result<String> {
    read_index(world, move |w| w.get_image_as_base64(&path)).await
}

/// Returns the best source string (Asset URL or Base64) for a given image path.
/// Handles symlinks by checking if they are safe for the Asset Protocol.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_image_source(path: String, world: State<'_, World>) -> Result<String> {
    read_index(world, move |w| w.get_image_source(&path)).await
}

/// Returns a source URL for a small cached thumbnail of the given image,
/// generating the thumbnail on first request. Falls back to the full-size
/// source if the image can't be decoded.
#[command]
#[instrument(skip(world), level = "debug", err(Debug))]
pub async fn get_image_thumbnail(path: String, world: State<'_, World>) -> Result<String> {
    world.get_image_thumbnail(&path).await
}

// --- File and Folder Operations ---

/// Writes content to a page on disk. The file watcher will pick up the change.
#[command]
#[instrument(skip(world, content), err(Debug))]
pub fn write_page_content(world: State<World>, path: String, content: String) -> Result<()> {
    world.write_page_content(&path, &content)
}

/// Creates a new, empty markdown file and synchronously updates the index.
#[command]
#[instrument(skip(world), err(Debug))]
pub fn create_new_file(
    world: State<World>,
    parent_dir: String,
    file_name: String,
    template_path: Option<String>,
) -> Result<PageHeader> {
    world.create_new_file(parent_dir, file_name, template_path)
}

/// Creates a new, empty folder.
#[command]
#[instrument(skip(world), err(Debug))]
pub fn create_new_folder(
    world: State<World>,
    parent_dir: String,
    folder_name: String,
) -> Result<()> {
    world.create_new_folder(parent_dir, folder_name)
}

// Renames, moves and deletes update the index, rebuilding it as they do, so
// they run off the main thread like the index reads. On disk they take turns
// with saves and every other write, at the world's write gate.

/// Renames a file or folder on disk, updates backlinks, and returns the new path.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn rename_path(
    world: State<'_, World>,
    path: String,
    new_name: String,
) -> Result<PathBuf> {
    off_main_thread(world, move |w| w.rename_path(PathBuf::from(path), new_name)).await
}

/// Deletes a file or folder from disk and updates the index.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn delete_path(world: State<'_, World>, path: String) -> Result<()> {
    off_main_thread(world, move |w| w.delete_path(PathBuf::from(path))).await
}

/// Moves a file or folder to a new directory, updates backlinks, and returns the new path.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn move_path(
    world: State<'_, World>,
    source_path: String,
    dest_dir: String,
) -> Result<PathBuf> {
    off_main_thread(world, move |w| {
        w.move_path(PathBuf::from(source_path), PathBuf::from(dest_dir))
    })
    .await
}

/// Duplicates a page, creating a new file with a numerical suffix.
#[command]
#[instrument(skip(world), err(Debug))]
pub fn duplicate_page(path: String, world: State<World>) -> Result<PageHeader> {
    world.duplicate_page(path)
}

/// Hands a path to the OS's default handler (file manager for directories).
fn reveal_path(app_handle: &AppHandle, path: &Path) -> Result<()> {
    app_handle
        .opener()
        .open_path(path.to_string_lossy(), None::<&str>)?;
    Ok(())
}

/// Opens the specified path in the OS's default file explorer.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn open_in_explorer(app_handle: AppHandle, path: String) -> Result<()> {
    reveal_path(&app_handle, Path::new(&path))
}

/// Reads a `.cmap` file from within the vault and returns its raw JSON.
/// Frontend parses once — see `Indexer::get_map_config` for the rationale.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_map_config(path: String, world: State<'_, World>) -> Result<String> {
    read_index(world, move |w| w.get_map_config(&path)).await
}

/// Reads a `.canvas` file and returns its raw JSON. Frontend parses once.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_canvas_data(path: String, world: State<'_, World>) -> Result<String> {
    read_index(world, move |w| w.get_canvas_data(&path)).await
}

/// Reads a `.timeline` file and returns its raw JSON. Frontend parses once.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_timeline_data(path: String, world: State<'_, World>) -> Result<String> {
    read_index(world, move |w| w.get_timeline_data(&path)).await
}

/// Every page carrying a `date:` frontmatter field. Raw strings — the
/// frontend calendar engine parses and validates them per timeline.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn get_dated_pages(world: State<'_, World>) -> Result<Vec<DatedPageInfo>> {
    read_index(world, |w| Ok(w.get_dated_pages())).await
}

/// Returns cached tile info for a map layer image, or `None` if no pyramid
/// is on disk. Pure read — never triggers generation. Frontend awaits this
/// before mounting a layer to avoid loading the original image when tiles
/// are already cached.
#[command]
#[instrument(skip(world), err(Debug))]
pub async fn lookup_layer_tile_info(
    image_filename: String,
    world: State<'_, World>,
) -> Result<Option<crate::tiler::TileSetInfo>> {
    read_index(world, move |w| w.lookup_layer_tile_info(&image_filename)).await
}

/// Generates (or returns cached) tile pyramid data for a map layer image.
///
/// Called by the frontend before rendering a map layer. If tiles already exist
/// and are up-to-date, returns immediately. Otherwise generates the full tile
/// pyramid on a background thread, emitting `tile-progress` events so the
/// frontend can display a progress bar.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub async fn ensure_layer_tiles(
    image_filename: String,
    world: State<'_, World>,
    app_handle: AppHandle,
) -> Result<crate::tiler::TileSetInfo> {
    world.ensure_layer_tiles(&image_filename, app_handle).await
}

// --- Importer ---

/// Imports a list of .docx files, converting them to Markdown.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn import_docx_files(
    world: State<World>,
    app_handle: AppHandle,
    docx_paths: Vec<PathBuf>,
) -> Result<Vec<PathBuf>> {
    world.import_docx_files(&app_handle, docx_paths)
}

/// Scans a directory for .docx files and imports them.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn import_docx_from_folder(
    world: State<World>,
    app_handle: AppHandle,
    folder_path: PathBuf,
) -> Result<Vec<PathBuf>> {
    world.import_docx_from_folder(&app_handle, folder_path)
}

/// Imports a MediaWiki XML dump file.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub async fn import_mediawiki_dump(
    world: State<'_, World>,
    app_handle: AppHandle,
    xml_path: PathBuf,
) -> Result<Vec<PathBuf>> {
    world.import_mediawiki_dump(app_handle, xml_path).await
}

/// Checks if Pandoc is installed in the application's config directory.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn is_pandoc_installed(app_handle: AppHandle) -> Result<bool> {
    importer::is_pandoc_installed(&app_handle)
}

/// Downloads and extracts Pandoc to the application's config directory.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub async fn download_pandoc(app_handle: AppHandle) -> Result<()> {
    importer::download_pandoc(app_handle).await
}

// --- Licensing ---

/// Retrieves the current license status from the stored license file.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn get_license_status(app_handle: AppHandle) -> Result<Option<License>> {
    licensing::load_and_verify_license(&app_handle)
}

/// Verifies a license key, and if valid, saves it to the config directory.
#[command]
#[instrument(skip(app_handle, license_key), err(Debug))]
pub async fn verify_and_store_license(
    app_handle: AppHandle,
    license_key: String,
) -> Result<License> {
    let validated = licensing::validate_license(&license_key).await?;
    licensing::save_license(&app_handle, &validated)?;
    Ok(validated.license)
}

// --- System ---

/// Detects how the running binary was installed on Linux. Used by the
/// updater to decide whether the in-app installer is allowed (AppImage) or
/// whether the user has to update via their package manager / `flatpak update`.
///
/// Returns one of: "appimage", "flatpak", or "other" (.deb, .rpm, AUR, etc.).
#[command]
#[instrument]
pub fn get_linux_install_type() -> String {
    // /.flatpak-info is created inside every Flatpak sandbox and is the
    // canonical signal.
    if std::path::Path::new("/.flatpak-info").exists() {
        return "flatpak".to_string();
    }
    // The APPIMAGE env var is set by the AppImage runtime.
    if std::env::var("APPIMAGE").is_ok() {
        return "appimage".to_string();
    }
    // .deb, .rpm, AUR, or anything else system-managed.
    "other".to_string()
}

/// Checks the number of days the application has been in use.
/// If it's the first time this check is run, it records the current date.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn get_app_usage_days(app_handle: AppHandle) -> Result<i64> {
    let mut config = config::load(&app_handle)?;

    match config.first_launch_date {
        Some(date_str) => {
            // If a date is already stored, calculate the difference.
            let first_launch_date = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d")
                .unwrap_or_else(|_| Local::now().date_naive());
            let current_date = Local::now().date_naive();
            let duration = current_date.signed_duration_since(first_launch_date);
            Ok(duration.num_days())
        }
        None => {
            // If no date is stored, this is the first launch.
            // Record today's date and return 0 days.
            let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
            config.first_launch_date = Some(today);
            config::save(&app_handle, &config)?;
            Ok(0)
        }
    }
}

/// Records a log line emitted by the frontend into the same rolling log file
/// the backend writes to, so user bug reports contain a single unified log.
///
/// `level` is matched against `tracing` levels; unknown values fall through as
/// `info` with the original level preserved in the message. The
/// `chronicler::frontend` target nests under the existing crate-level
/// `EnvFilter` (so `chronicler=info` already includes these) while still
/// being trivially greppable.
#[command]
pub fn log_from_frontend(level: String, message: String, context: Option<String>) {
    let ctx = context.as_deref().unwrap_or("-");
    match level.as_str() {
        "error" => tracing::error!(target: "chronicler::frontend", "[{ctx}] {message}"),
        "warn" => tracing::warn!(target: "chronicler::frontend", "[{ctx}] {message}"),
        "info" => tracing::info!(target: "chronicler::frontend", "[{ctx}] {message}"),
        "debug" => tracing::debug!(target: "chronicler::frontend", "[{ctx}] {message}"),
        _ => tracing::info!(target: "chronicler::frontend", "[{ctx}] [{level}] {message}"),
    }
}

/// Opens the application's log directory in the default file explorer.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn open_log_directory(app_handle: AppHandle) -> Result<()> {
    let log_dir = app_handle.path().app_log_dir()?;
    reveal_path(&app_handle, &log_dir)
}

// --- Custom Fonts ---

/// Scans the application's config directory for user-provided font files.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn get_user_fonts(app_handle: AppHandle) -> Result<Vec<fonts::UserFont>> {
    fonts::get_user_fonts(&app_handle)
}

/// Copies a user-picked font file into the app's managed fonts directory.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn install_user_font(app_handle: AppHandle, source: String) -> Result<fonts::UserFont> {
    fonts::install_user_font(&app_handle, std::path::Path::new(&source))
}

// --- Telemetry / Privacy ---

/// Returns the user's telemetry choice. `None` means they haven't been asked
/// yet - the frontend uses this to decide whether to show the consent modal.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn get_telemetry_enabled(app_handle: AppHandle) -> Result<Option<bool>> {
    Ok(config::load(&app_handle)?.telemetry_enabled)
}

/// Persists the user's telemetry choice. Called from both the consent modal
/// and the Settings toggle.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn set_telemetry_enabled(enabled: bool, app_handle: AppHandle) -> Result<()> {
    config::set_telemetry_enabled(enabled, &app_handle)
}

// --- Themes ---

/// Returns every custom theme currently stored under `<app_config_dir>/themes/`.
/// Themes are returned as opaque JSON values — the frontend owns the shape.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn list_themes_on_disk(app_handle: AppHandle) -> Result<Vec<serde_json::Value>> {
    themes::list_themes(&app_handle)
}

/// Writes a theme JSON to disk.
///
/// With no `path`, the theme is saved into the app's managed themes
/// directory (this is the normal Save flow — slug computed from `name`,
/// overwriting any existing file with the same theme name).
///
/// With a `path`, the theme is written verbatim to that path. The path
/// originates from the OS save dialog on the frontend, so routing the
/// write through Rust avoids the scoped restrictions on
/// `@tauri-apps/plugin-fs` (the Export flow).
#[command]
#[instrument(skip(app_handle, theme), err(Debug))]
pub fn save_theme_to_disk(
    theme: serde_json::Value,
    path: Option<String>,
    app_handle: AppHandle,
) -> Result<()> {
    let target = path.as_deref().map(std::path::Path::new);
    themes::save_theme(&app_handle, theme, target)
}

/// Deletes the theme file whose `name` matches.
#[command]
#[instrument(skip(app_handle), err(Debug))]
pub fn delete_theme_from_disk(name: String, app_handle: AppHandle) -> Result<()> {
    themes::delete_theme(&app_handle, &name)
}

/// Reads a theme JSON from a user-supplied path (Import). Returns the raw
/// JSON for the frontend to validate against its `CustomTheme` shape.
#[command]
#[instrument(err(Debug))]
pub fn import_theme_from_path(path: String) -> Result<serde_json::Value> {
    themes::import_theme_from_path(std::path::Path::new(&path))
}

// --- CSS Snippets ---

/// Lists the active vault's `.css` snippet files, each paired with whether it
/// is currently enabled. The enabled state is read from the app config (keyed
/// by vault path), so it reflects this user's local opt-in choices only.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn list_snippets(world: State<World>, app_handle: AppHandle) -> Result<Vec<Snippet>> {
    let root = vault_root(&world)?;

    let files = snippets::list_snippet_files(&root)?;
    let enabled = config::get_enabled_snippets(&app_handle, &root)?;

    Ok(files
        .into_iter()
        .map(|filename| Snippet {
            enabled: enabled.contains(&filename),
            filename,
        })
        .collect())
}

/// Reads a single snippet's raw CSS text (path-traversal guarded). The frontend
/// applies it via a `<style>` element's `textContent`, never as HTML.
#[command]
#[instrument(skip(world), err(Debug))]
pub fn read_snippet(world: State<World>, filename: String) -> Result<String> {
    let root = vault_root(&world)?;
    snippets::read_snippet_css(&root, &filename)
}

/// Enables or disables a snippet for the active vault. The choice is persisted
/// app-side (keyed by vault path), never inside the vault, keeping snippets
/// opt-in even when a vault is shared or synced.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn set_snippet_enabled(
    world: State<World>,
    app_handle: AppHandle,
    filename: String,
    enabled: bool,
) -> Result<()> {
    let root = vault_root(&world)?;
    // Reject a traversal name before it ever reaches the persisted config.
    snippets::validate_snippet_filename(&filename)?;
    config::set_snippet_enabled(&app_handle, &root, &filename, enabled)
}

/// Opens the active vault's snippets folder in the OS file manager, creating it
/// first so the user always lands somewhere valid.
#[command]
#[instrument(skip(world, app_handle), err(Debug))]
pub fn open_snippets_dir(world: State<World>, app_handle: AppHandle) -> Result<()> {
    let root = vault_root(&world)?;
    let dir = snippets::ensure_snippets_dir(&root)?;
    reveal_path(&app_handle, &dir)
}

/// Lists the raw JSON of every calendar in the vault's
/// `.chronicler/calendars/` directory. The frontend parses and validates.
#[command]
#[instrument(skip(world), err(Debug))]
pub fn list_calendars(world: State<World>) -> Result<Vec<String>> {
    let root = vault_root(&world)?;
    calendars::list_calendar_jsons(&root)
}

/// Saves one calendar's JSON under its id (path-traversal guarded).
#[command]
#[instrument(skip(world, json), err(Debug))]
pub fn save_calendar(world: State<World>, id: String, json: String) -> Result<()> {
    let root = vault_root(&world)?;
    calendars::save_calendar_json(&root, &id, &json)
}

/// Deletes a calendar by id. Timelines referencing it fall back to the
/// built-in Gregorian preset with a visible warning (frontend behavior).
#[command]
#[instrument(skip(world), err(Debug))]
pub fn delete_calendar(world: State<World>, id: String) -> Result<()> {
    let root = vault_root(&world)?;
    calendars::delete_calendar_file(&root, &id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::Indexer;
    use crate::renderer::Renderer;
    use parking_lot::RwLock;
    use serde_json::json;
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};
    use tauri::ipc::{CallbackFn, Invoke, InvokeBody, InvokeResponse};
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY};
    use tauri::webview::InvokeRequest;
    use tauri::{App, WebviewWindow};

    /// How long the simulated rebuild holds the index's write lock. A real one
    /// took ~0.9s per save in a reported vault of ~13k pages and 354k links.
    const REBUILD: Duration = Duration::from_millis(600);

    fn request(cmd: &str, body: serde_json::Value) -> InvokeRequest {
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        }
    }

    /// Stands in for `handle_event_batch`'s rebuild_relations: holds the
    /// index's write lock for `REBUILD` on another thread. Returns once held.
    fn start_rebuild(indexer: &Arc<RwLock<Indexer>>) -> std::thread::JoinHandle<()> {
        let indexer = indexer.clone();
        let (locked_tx, locked_rx) = mpsc::channel();
        let rebuild = std::thread::spawn(move || {
            let _held = indexer.write();
            locked_tx.send(()).unwrap();
            std::thread::sleep(REBUILD);
        });
        locked_rx.recv().unwrap();
        rebuild
    }

    /// An app managing `world` that answers with `handler`, and its window.
    fn mock_window(
        world: World,
        handler: impl Fn(Invoke<MockRuntime>) -> bool + Send + Sync + 'static,
    ) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
        let app = mock_builder()
            .manage(world)
            .invoke_handler(handler)
            .build(mock_context(noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        (app, window)
    }

    /// Sends each request while a rebuild holds the index's write lock, and
    /// fails naming every command that waited for it on the dispatching
    /// thread. Returns each command's answer once the rebuild is over.
    fn dispatch_during_a_rebuild(
        window: &WebviewWindow<MockRuntime>,
        indexer: &Arc<RwLock<Indexer>>,
        requests: impl IntoIterator<Item = (&'static str, serde_json::Value)>,
    ) -> Vec<(&'static str, InvokeResponse)> {
        let mut rebuild = start_rebuild(indexer);
        let mut held = Vec::new();
        let mut pending = Vec::new();
        for (cmd, body) in requests {
            let (tx, rx) = mpsc::sync_channel(1);
            let dispatched = Instant::now();
            window.as_ref().clone().on_message(
                request(cmd, body),
                Box::new(move |_, _, response, _, _| {
                    let _ = tx.send(response);
                }),
            );
            let held_for = dispatched.elapsed();
            if held_for >= REBUILD / 4 {
                held.push(format!("`{cmd}` for {held_for:?}"));
                // It waited this rebuild out; the next command gets a fresh one.
                rebuild.join().unwrap();
                rebuild = start_rebuild(indexer);
            }
            pending.push((cmd, rx));
        }
        assert!(
            held.is_empty(),
            "held the dispatching thread waiting on the rebuild: {}",
            held.join(", ")
        );

        rebuild.join().unwrap();
        pending
            .into_iter()
            .map(|(cmd, rx)| {
                let answer = rx
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap_or_else(|_| panic!("`{cmd}` never answered once the rebuild finished"));
                (cmd, answer)
            })
            .collect()
    }

    /// Tauri runs a synchronous command on the thread that dispatched it: the
    /// main thread, which also feeds the webview its input. An index read that
    /// queued there behind a rebuild froze the whole window, typing included,
    /// for as long as the rebuild ran. Each read must do its waiting on another
    /// thread, and still answer once the rebuild is done.
    #[test]
    fn index_reads_wait_out_a_rebuild_off_the_dispatching_thread() {
        let vault = tempfile::tempdir().unwrap();
        let page = vault.path().join("Page.md");
        std::fs::write(&page, "See [[Elsewhere]].").unwrap();

        let world = World::new();
        // `lookup_layer_tile_info` gives up before reading the index without one.
        *world.root_path.write() = Some(vault.path().to_path_buf());
        *world.renderer.write() = Some(Renderer::new(
            world.indexer.clone(),
            vault.path().to_path_buf(),
        ));
        let indexer = world.indexer.clone();

        let (_app, window) = mock_window(
            world,
            tauri::generate_handler![
                get_all_tags,
                get_file_tree,
                get_all_directory_paths,
                get_all_broken_links,
                get_all_broken_images,
                get_all_parse_errors,
                render_page_preview,
                build_page_view,
                get_image_as_base64,
                get_image_source,
                get_map_config,
                get_canvas_data,
                get_timeline_data,
                get_dated_pages,
                lookup_layer_tile_info,
            ],
        );

        let in_vault = |name: &str| vault.path().join(name).to_string_lossy().into_owned();
        let requests = [
            ("get_all_tags", json!({})),
            ("get_file_tree", json!({})),
            ("get_all_directory_paths", json!({})),
            ("get_all_broken_links", json!({})),
            ("get_all_broken_images", json!({})),
            ("get_all_parse_errors", json!({})),
            (
                "render_page_preview",
                json!({ "content": "See [[Elsewhere]]." }),
            ),
            ("build_page_view", json!({ "path": page.to_string_lossy() })),
            // A bare file name is looked up in the index; a full path isn't.
            ("get_image_as_base64", json!({ "path": "Picture.png" })),
            ("get_image_source", json!({ "path": "Picture.png" })),
            ("get_map_config", json!({ "path": in_vault("World.cmap") })),
            (
                "get_canvas_data",
                json!({ "path": in_vault("Board.canvas") }),
            ),
            (
                "get_timeline_data",
                json!({ "path": in_vault("Ages.timeline") }),
            ),
            ("get_dated_pages", json!({})),
            (
                "lookup_layer_tile_info",
                json!({ "imageFilename": "Picture.png" }),
            ),
        ];

        dispatch_during_a_rebuild(&window, &indexer, requests);
    }

    /// Renames, moves and deletes update the index as well, so they wait out a
    /// rebuild just as the reads do, and must likewise wait off the
    /// dispatching thread. Each must still make its change once it's over.
    #[test]
    fn structural_changes_wait_out_a_rebuild_off_the_dispatching_thread() {
        let vault = tempfile::tempdir().unwrap();
        // The index holds canonical paths, and the frontend sends those.
        let root = vault.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("Folder")).unwrap();
        for page in ["Renamed.md", "Moved.md", "Deleted.md"] {
            std::fs::write(root.join(page), "# Page").unwrap();
        }
        let world = World::for_vault(&root);
        let indexer = world.indexer.clone();
        let (_app, window) = mock_window(
            world,
            tauri::generate_handler![rename_path, move_path, delete_path],
        );

        let in_vault = |name: &str| root.join(name).to_string_lossy().into_owned();
        let answers = dispatch_during_a_rebuild(
            &window,
            &indexer,
            [
                (
                    "rename_path",
                    json!({ "path": in_vault("Renamed.md"), "newName": "Retitled" }),
                ),
                (
                    "move_path",
                    json!({ "sourcePath": in_vault("Moved.md"), "destDir": in_vault("Folder") }),
                ),
                // To the trash of the temp dir's filesystem.
                ("delete_path", json!({ "path": in_vault("Deleted.md") })),
            ],
        );

        for (cmd, answer) in answers {
            assert!(
                matches!(answer, InvokeResponse::Ok(_)),
                "`{cmd}` failed: {answer:?}"
            );
        }
        assert!(root.join("Retitled.md").is_file());
        assert!(root.join("Folder").join("Moved.md").is_file());
        assert!(!root.join("Deleted.md").exists());
    }
}
