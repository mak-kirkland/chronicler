//! Handles importing documents by converting them with Pandoc.

use crate::config::IMAGES_DIR_NAME;
use crate::error::{ChroniclerError, Result};
use std::env::consts::{ARCH, OS};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use tauri::{AppHandle, Manager};
use tracing::{error, info, instrument, warn};
use walkdir::WalkDir;

/// The Pandoc release to download. Raising it makes users download the new release
/// on their next import, and the old folder is deleted (see [`remove_stale_pandoc_dirs`]).
/// Before raising it, compare the old and new output with the importer's flags.
const PANDOC_VERSION: &str = "3.14";

/// Whether this Mac has an Apple Silicon CPU, whichever Chronicler build is running.
///
/// `std::env::consts::ARCH` is the architecture Chronicler was *compiled* for. The Intel
/// build also runs on Apple Silicon, under Rosetta, and there `ARCH` says `x86_64`.
static APPLE_SILICON: LazyLock<bool> = LazyLock::new(|| {
    if OS != "macos" {
        return false;
    }
    if ARCH == "aarch64" {
        return true;
    }
    // Keys a Mac doesn't have make sysctl exit non-zero, but it still prints the rest.
    match Command::new("/usr/sbin/sysctl")
        .args(["hw.optional.arm64", "sysctl.proc_translated"])
        .output()
    {
        Ok(output) => sysctl_reports_apple_silicon(&String::from_utf8_lossy(&output.stdout)),
        Err(e) => {
            warn!("Could not run sysctl to detect Apple Silicon: {}", e);
            false
        }
    }
});

/// Reads the output of `sysctl hw.optional.arm64 sysctl.proc_translated`.
///
/// Either key set to 1 means Apple Silicon. `hw.optional.arm64` is the CPU flag, and
/// `sysctl.proc_translated` is Apple's documented check for running under Rosetta.
/// Intel Macs lack both keys or report 0.
fn sysctl_reports_apple_silicon(output: &str) -> bool {
    output.lines().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            matches!(key.trim(), "hw.optional.arm64" | "sysctl.proc_translated")
                && value.trim() == "1"
        })
    })
}

/// Names the Pandoc build to use, as in its release asset names (e.g. `arm64-macOS`).
///
/// On Apple Silicon this is always the arm64 build, even for the Intel Chronicler. The
/// Intel Pandoc there only runs while Rosetta is installed, so imports broke for anyone
/// without it.
fn pandoc_target_for(os: &str, arch: &str, apple_silicon: bool) -> Option<&'static str> {
    match (os, arch) {
        ("macos", _) if apple_silicon => Some("arm64-macOS"),
        ("macos", "x86_64") => Some("x86_64-macOS"),
        ("windows", "x86_64") => Some("windows-x86_64"),
        ("linux", "x86_64") => Some("linux-amd64"),
        _ => None,
    }
}

/// The Pandoc build for this machine. See [`pandoc_target_for`].
fn pandoc_target() -> Result<&'static str> {
    pandoc_target_for(OS, ARCH, *APPLE_SILICON)
        .ok_or_else(|| ChroniclerError::UnsupportedPandocArch(format!("{}-{}", OS, ARCH)))
}

/// The folder name for one Pandoc build, e.g. `pandoc-3.14-arm64-macOS`.
///
/// The name includes the build, not just the version. Both Mac builds of Chronicler
/// share one config folder, so a version-only name let the Apple Silicon build pick up
/// the Intel Pandoc an earlier Intel install had downloaded.
fn pandoc_dir_name(target: &str) -> String {
    format!("pandoc-{}-{}", PANDOC_VERSION, target)
}

/// Returns the full path to the Pandoc executable.
pub fn get_pandoc_executable_path(app_handle: &AppHandle) -> Result<PathBuf> {
    find_pandoc_executable(&app_handle.path().app_config_dir()?)
}

/// Finds this machine's Pandoc build inside the app config folder.
fn find_pandoc_executable(config_dir: &Path) -> Result<PathBuf> {
    let pandoc_dir = config_dir.join(pandoc_dir_name(pandoc_target()?));
    let exe_name = if OS == "windows" {
        "pandoc.exe"
    } else {
        "pandoc"
    };

    // The `**` will match any subdirectory structure, like `bin/pandoc` on macOS
    // or a nested versioned folder.
    let pattern = format!("{}/**/{}", pandoc_dir.to_string_lossy(), exe_name);

    match glob::glob(&pattern)?.next() {
        Some(Ok(path)) => Ok(path),
        _ => Err(ChroniclerError::PandocNotFound),
    }
}

/// Checks if Pandoc is installed at the expected path.
#[instrument(skip(app_handle))]
pub fn is_pandoc_installed(app_handle: &AppHandle) -> Result<bool> {
    match get_pandoc_executable_path(app_handle) {
        Ok(path) => Ok(path.exists()),
        // Unsupported platforms report "not installed"; the download then explains why.
        Err(ChroniclerError::PandocNotFound | ChroniclerError::UnsupportedPandocArch(_)) => {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Downloads and extracts Pandoc for the correct architecture.
#[instrument(skip(app_handle))]
pub async fn download_pandoc(app_handle: AppHandle) -> Result<()> {
    install_pandoc(&app_handle.path().app_config_dir()?).await
}

/// Downloads this machine's Pandoc build into `config_dir`, replacing any other.
async fn install_pandoc(config_dir: &Path) -> Result<()> {
    let target = pandoc_target().inspect_err(|e| warn!("{}", e))?;

    let extension = if OS == "linux" { "tar.gz" } else { "zip" };
    let url = format!(
        "https://github.com/jgm/pandoc/releases/download/{0}/pandoc-{0}-{1}.{2}",
        PANDOC_VERSION, target, extension
    );

    info!("Downloading Pandoc from: {}", url);

    // Without `error_for_status`, a 404 page would be unpacked as if it were the archive.
    let response = reqwest::get(&url)
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    let dir_name = pandoc_dir_name(target);
    let target_dir = config_dir.join(&dir_name);
    // Unpack next to the final folder and move it into place only when complete. Quitting
    // mid-extraction used to leave a truncated binary that counted as installed.
    let partial_dir = config_dir.join(format!("{}.partial", dir_name));

    if partial_dir.exists() {
        std::fs::remove_dir_all(&partial_dir)?;
    }
    std::fs::create_dir_all(&partial_dir)?;

    info!("Extracting Pandoc to: {:?}", partial_dir);

    let extraction_result = if extension == "zip" {
        zip_extract::extract(std::io::Cursor::new(response), &partial_dir, true)
            .map_err(|e| ChroniclerError::ArchiveExtractionFailed(e.to_string()))
    } else {
        let tar = flate2::read::GzDecoder::new(std::io::Cursor::new(response));
        let mut archive = tar::Archive::new(tar);
        archive
            .unpack(&partial_dir)
            .map_err(|e| ChroniclerError::ArchiveExtractionFailed(e.to_string()))
    };

    if let Err(e) = extraction_result {
        error!("Failed to extract Pandoc archive: {}", e);
        let _ = std::fs::remove_dir_all(&partial_dir);
        return Err(e);
    }

    if target_dir.exists() {
        std::fs::remove_dir_all(&target_dir)?;
    }
    std::fs::rename(&partial_dir, &target_dir)?;
    info!("Pandoc installed to: {:?}", target_dir);

    remove_stale_pandoc_dirs(config_dir, &dir_name);
    Ok(())
}

/// Deletes every Pandoc folder in `config_dir` except `keep`.
///
/// This covers the version-only `pandoc-3.7.0.2` folder from older releases, other
/// versions or builds, and abandoned `.partial` downloads. Each one is 100-230 MB. A
/// failure here only costs disk space, so it is logged and skipped.
fn remove_stale_pandoc_dirs(config_dir: &Path, keep: &str) {
    let Ok(entries) = std::fs::read_dir(config_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("pandoc-") || name == keep || !entry.path().is_dir() {
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => info!("Removed old Pandoc folder {:?}", entry.path()),
            Err(e) => warn!(
                "Could not remove old Pandoc folder {:?}: {}",
                entry.path(),
                e
            ),
        }
    }
}

/// Moves the temporarily extracted media folder to its final destination in the images directory.
fn move_media_directory(output_dir: &Path, file_stem: &str) -> Result<()> {
    let temp_media_abs_path = output_dir.join(file_stem);
    if temp_media_abs_path.exists() {
        let final_media_dir = output_dir.join(IMAGES_DIR_NAME);
        std::fs::create_dir_all(&final_media_dir)?;
        let final_media_path = final_media_dir.join(file_stem);

        // For cross-platform safety, remove the destination if it exists before renaming.
        if final_media_path.exists() {
            std::fs::remove_dir_all(&final_media_path)?;
        }

        std::fs::rename(&temp_media_abs_path, &final_media_path)?;
        info!(
            "Moved extracted media from {:?} to {:?}",
            temp_media_abs_path, final_media_path
        );
    }
    Ok(())
}

/// Converts a list of individual .docx files to Markdown and extracts images.
/// Media files are extracted into a subdirectory structure `images/<doc_name>/media`.
#[instrument(skip(app_handle, docx_paths))]
pub fn convert_docx_to_markdown(
    app_handle: &AppHandle,
    docx_paths: Vec<PathBuf>,
    output_dir: PathBuf,
) -> Result<Vec<PathBuf>> {
    let pandoc_exe = get_pandoc_executable_path(app_handle)?;
    info!("Using Pandoc executable at: {:?}", pandoc_exe);
    let mut output_files = Vec::new();

    for docx_path in docx_paths {
        let file_stem = docx_path
            .file_stem()
            .ok_or_else(|| ChroniclerError::InvalidPath(docx_path.clone()))?
            .to_string_lossy();

        let md_filename = format!("{}.md", file_stem);
        let output_path = output_dir.join(&md_filename);

        // This path is relative to `output_dir` and is what Pandoc will use to create links.
        let temp_media_rel_path = PathBuf::from(file_stem.as_ref());

        // Clean up any potential leftovers from a previous failed run.
        let temp_media_abs_path = output_dir.join(&temp_media_rel_path);
        if temp_media_abs_path.exists() {
            std::fs::remove_dir_all(&temp_media_abs_path)?;
        }

        info!(
            "Converting {:?} to {:?}, using temp media path {:?}",
            docx_path, output_path, temp_media_abs_path
        );

        // Pandoc creates links relative to the output file. By passing `file_stem` to
        // `--extract-media`, it will create `<output_dir>/<file_stem>/media` and the
        // markdown links will be correctly formed as `<file_stem>/media/image.png`.
        let output = Command::new(&pandoc_exe)
            .current_dir(&output_dir)
            .arg(&docx_path)
            .arg("-f")
            .arg("docx")
            .arg("-t")
            .arg("gfm") // Use GitHub Flavored Markdown for better table/strikethrough support
            .arg("--preserve-tabs")
            .arg("--extract-media")
            .arg(&temp_media_rel_path) // Extract to `<output_dir>/<file_stem>`
            .arg("-o")
            .arg(&md_filename)
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("Pandoc conversion failed for {:?}: {}", docx_path, stderr);
            return Err(ChroniclerError::PandocConversionFailed(
                docx_path.to_string_lossy().to_string(),
            ));
        }

        // Now, move the extracted media directory to its final destination.
        move_media_directory(&output_dir, &file_stem)?;

        output_files.push(output_path);
    }

    Ok(output_files)
}

/// Scans a directory recursively for .docx files and converts them to Markdown.
///
/// This function uses the `walkdir` crate to efficiently traverse the directory
/// tree. It collects all found `.docx` files and then delegates the actual
/// conversion to the `convert_docx_to_markdown` function.
#[instrument(skip(app_handle))]
pub fn convert_docx_in_folder(
    app_handle: &AppHandle,
    folder_path: &Path,
    output_dir: PathBuf,
) -> Result<Vec<PathBuf>> {
    info!("Scanning folder for .docx files: {:?}", folder_path);

    // Use WalkDir to iterate through all files in the given folder and its subdirectories.
    let docx_paths: Vec<PathBuf> = WalkDir::new(folder_path)
        .into_iter()
        .filter_map(|e| e.ok()) // Ignore any directory traversal errors.
        .filter(|e| {
            // Check if the entry is a file and has a ".docx" extension (case-insensitive).
            e.path().is_file()
                && e.path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("docx"))
        })
        .map(|e| e.path().to_path_buf())
        .collect();

    if docx_paths.is_empty() {
        info!("No .docx files found in the specified folder.");
        return Ok(Vec::new());
    }

    info!("Found {} .docx files to import.", docx_paths.len());
    convert_docx_to_markdown(app_handle, docx_paths, output_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_silicon_gets_arm64_pandoc_even_from_the_intel_build() {
        // The user report: the Intel Chronicler on an M2 fetched the Intel Pandoc,
        // which stopped running when Rosetta was missing.
        assert_eq!(
            pandoc_target_for("macos", "x86_64", true),
            Some("arm64-macOS")
        );
        assert_eq!(
            pandoc_target_for("macos", "aarch64", true),
            Some("arm64-macOS")
        );
        assert_eq!(
            pandoc_target_for("macos", "x86_64", false),
            Some("x86_64-macOS")
        );
    }

    #[test]
    fn other_platforms_keep_their_builds() {
        assert_eq!(
            pandoc_target_for("windows", "x86_64", false),
            Some("windows-x86_64")
        );
        assert_eq!(
            pandoc_target_for("linux", "x86_64", false),
            Some("linux-amd64")
        );
        assert_eq!(pandoc_target_for("windows", "aarch64", false), None);
    }

    #[test]
    fn sysctl_output_identifies_apple_silicon() {
        // Native arm64 process on Apple Silicon.
        assert!(sysctl_reports_apple_silicon(
            "hw.optional.arm64: 1\nsysctl.proc_translated: 0\n"
        ));
        // Intel build under Rosetta: translated, whatever the CPU flag says.
        assert!(sysctl_reports_apple_silicon(
            "hw.optional.arm64: 0\nsysctl.proc_translated: 1\n"
        ));
        // Intel Mac: the unknown keys go to stderr, so stdout is empty or zeros.
        assert!(!sysctl_reports_apple_silicon(""));
        assert!(!sysctl_reports_apple_silicon("hw.optional.arm64: 0\n"));
        assert!(!sysctl_reports_apple_silicon("hw.optional.arm64: 10\n"));
    }

    #[test]
    fn pandoc_folders_are_keyed_by_build() {
        assert_eq!(
            pandoc_dir_name("arm64-macOS"),
            format!("pandoc-{}-arm64-macOS", PANDOC_VERSION)
        );
        assert_ne!(
            pandoc_dir_name("arm64-macOS"),
            pandoc_dir_name("x86_64-macOS")
        );
    }

    #[test]
    fn stale_pandoc_folders_are_removed_and_everything_else_kept() {
        let dir = tempfile::tempdir().unwrap();
        let keep = pandoc_dir_name("arm64-macOS");
        let other_build = pandoc_dir_name("x86_64-macOS");
        let partial = format!("{}.partial", keep);
        for name in [
            keep.as_str(),
            "pandoc-3.7.0.2",             // version-only folder from older releases
            "pandoc-3.7.0.2-arm64-macOS", // an older version
            other_build.as_str(),         // the other Mac build
            partial.as_str(),             // abandoned download
            "fonts",
            "templates",
        ] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("config.json"), "{}").unwrap();
        std::fs::write(dir.path().join("pandoc-notes.txt"), "a file, not a folder").unwrap();

        remove_stale_pandoc_dirs(dir.path(), &keep);

        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let mut expected = vec![
            "config.json".to_string(),
            "fonts".to_string(),
            keep.clone(),
            "pandoc-notes.txt".to_string(),
            "templates".to_string(),
        ];
        expected.sort();
        assert_eq!(left, expected);
    }
}
