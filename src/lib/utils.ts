/**
 * @file A collection of generic, pure utility functions that can be used across
 * the entire frontend application. These functions are self-contained and do not
 * depend on Svelte stores or component lifecycle.
 */

import type { FileNode } from "./bindings";
import { resolveResource } from "@tauri-apps/api/path";
import { readTextFile } from "@tauri-apps/plugin-fs";
import { getImageSource } from "./commands";
import { log } from "./logger";

/**
 * Generates a unique ID for use as a UI list key (drag-drop, keyed each blocks).
 *
 * Why not call `crypto.randomUUID()` directly: on older WKWebView (e.g. macOS
 * Big Sur) the Tauri custom URL scheme is not treated as a secure context, so
 * `crypto.randomUUID` is undefined and calling it throws — silently breaking
 * any handler that constructs editor rows.
 */
export function uuid(): string {
    if (
        typeof crypto !== "undefined" &&
        typeof crypto.randomUUID === "function"
    ) {
        return crypto.randomUUID();
    }
    return `id-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/** A list of common image file extensions. */
const IMAGE_EXTENSIONS = ["png", "jpg", "jpeg", "gif", "webp", "svg"];

/** A list of image extensions that support transparency. */
const TRANSPARENT_EXTENSIONS = ["png", "webp", "svg", "gif", "avif"];

/**
 * A helper function to check if a FileNode is a directory.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'Directory'.
 */
export function isDirectory(node: FileNode): boolean {
    return node.file_type === "Directory";
}

/**
 * A helper function to check if a FileNode is a Markdown file.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'Markdown'.
 */
export function isMarkdown(node: FileNode): boolean {
    return node.file_type === "Markdown";
}

/**
 * A helper function to check if a FileNode is an image file.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'Image'.
 */
export function isImage(node: FileNode): boolean {
    return node.file_type === "Image";
}

/**
 * A helper function to check if a FileNode is a Map file.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'Map'
 */
export function isMap(node: FileNode): boolean {
    return node.file_type === "Map";
}

/**
 * A helper function to check if a FileNode is a Canvas file.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'Canvas'
 */
export function isCanvas(node: FileNode): boolean {
    return node.file_type === "Canvas";
}

/**
 * A helper function to check if a FileNode is a Timeline file.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'Timeline'
 */
export function isTimeline(node: FileNode): boolean {
    return node.file_type === "Timeline";
}

/**
 * A helper function to check if a FileNode is an external file
 * (e.g. PDF, spreadsheet) that should be opened in the OS default app.
 * @param node The FileNode to check.
 * @returns True if the node's file_type is 'External'
 */
export function isExternal(node: FileNode): boolean {
    return node.file_type === "External";
}

/**
 * Returns the formatted display name for a file node.
 * This handles stripping specific extensions (like .cmap) for UI presentation.
 * @param node The FileNode to process.
 * @returns The cleaned name string.
 */
export function getDisplayName(node: FileNode): string {
    if (isMap(node)) {
        return node.name.replace(".cmap", "");
    }
    if (isCanvas(node)) {
        return node.name.replace(/\.canvas$/i, "");
    }
    if (isTimeline(node)) {
        return node.name.replace(/\.timeline$/i, "");
    }
    return node.name;
}

/**
 * Checks if a given path string points to a Markdown file based on its extension.
 * This is useful for client-side logic where we only have the path string.
 * @param path The file path string.
 * @returns True if the path ends with .md (case-insensitive).
 */
export function isMarkdownFile(path: string): boolean {
    return path.toLowerCase().endsWith(".md");
}

/**
 * Checks if a given path string points to a supported image file based on its extension.
 * @param path The file path string.
 * @returns True if the path has a recognized image extension.
 */
export function isImageFile(path: string): boolean {
    const extension = path.split(".").pop()?.toLowerCase();
    return extension ? IMAGE_EXTENSIONS.includes(extension) : false;
}

/**
 * Checks if a given path string points to a Map file.
 * @param path The file path or filename string.
 * @returns True if the path ends with .cmap
 */
export function isMapFile(path: string): boolean {
    return path.toLowerCase().endsWith(".cmap");
}

/**
 * Checks if a given path string points to a canvas file.
 * @returns True if the path ends with .canvas (case-insensitive)
 */
export function isCanvasFile(path: string): boolean {
    return path.toLowerCase().endsWith(".canvas");
}

/**
 * Checks if a given path string points to a timeline file.
 * @returns True if the path ends with .timeline (case-insensitive)
 */
export function isTimelineFile(path: string): boolean {
    return path.toLowerCase().endsWith(".timeline");
}

/**
 * Checks if a given path string points to an image format that supports transparency.
 * @param path The file path or URL string.
 * @returns True if the extension is known to support transparency.
 */
export function supportsTransparency(path: string): boolean {
    const extension = path.split(".").pop()?.toLowerCase();
    return extension ? TRANSPARENT_EXTENSIONS.includes(extension) : false;
}

/**
 * Determines the best way to load an image based on its location.
 *
 * This function delegates to the backend command `get_image_source`, which:
 * 1. Checks if the file physically exists inside the vault.
 * 2. Returns a fast `asset://` URL if safe.
 * 3. Returns a Base64 `data:` URI if the file is a symlink pointing outside the vault.
 *
 * @param path The absolute path to the image file.
 * @param vaultPath (Unused) The vault path is now handled by the backend state.
 * @returns A Promise resolving to a string URL (either `asset://...` or `data:image/...`).
 */
export async function resolveImageSource(
    path: string,
    _vaultPath: string | null,
): Promise<string> {
    // We ignore `vaultPath` here because the backend already knows it and manages the logic.
    return await getImageSource(path);
}

/**
 * Extracts a display-friendly title from a path or filename.
 * It strictly removes extensions only if they are known (.md, .cmap,
 * .canvas, .timeline or images).
 * This safely handles cases like:
 * - "My Note.md" -> "My Note" (Stripped)
 * - "My Note" -> "My Note" (Passthrough)
 * - "Mr. Husk" -> "Mr. Husk" (Passthrough, dot is preserved)
 * - "image.png" -> "image" (Stripped)
 * @param path The full path or filename.
 * @returns A clean title string.
 */
export function fileStemString(path: string): string {
    const fileName = path.split(/[\\/]/).pop() || "";

    // 1. Handle Map Files
    // Check this first to handle the double extension ".cmap"
    if (fileName.toLowerCase().endsWith(".cmap")) {
        return fileName.slice(0, -5); // Remove ".cmap"
    }

    // 2. Handle Markdown, canvas and timeline files (Case-insensitive)
    // The Rename dialog pre-fills with this stem and the backend re-appends
    // the original extension, so a tracked extension missed here gets doubled.
    for (const ext of [".md", ".canvas", ".timeline"]) {
        if (fileName.toLowerCase().endsWith(ext)) {
            return fileName.slice(0, -ext.length);
        }
    }

    // 3. Handle Images
    // We check against our known list. If it matches, we strip it.
    const lastDotIndex = fileName.lastIndexOf(".");
    if (lastDotIndex > 0) {
        const ext = fileName.slice(lastDotIndex + 1).toLowerCase();
        if (IMAGE_EXTENSIONS.includes(ext)) {
            return fileName.slice(0, lastDotIndex);
        }
    }

    // 4. Fallback: Return as-is.
    // This correctly handles "Mr. Husk" (folder) or "Chapter 1.5" (file without visible extension)
    return fileName;
}

/**
 * Names the folder a file sits in, for the page-bar breadcrumb.
 *
 * Only the immediate parent is returned — the breadcrumb is an orientation cue,
 * not a full path. Files directly inside the vault root return "" so the
 * breadcrumb shows just the title rather than repeating the vault name, which
 * the sidebar's vault chip already displays.
 *
 * @param path The file's absolute path.
 * @param vaultPath The absolute path of the open vault, if known.
 * @returns The parent folder's name, or "" at the vault root.
 */
export function parentFolderName(
    path: string,
    vaultPath: string | null,
): string {
    const segments = normalizePath(path).split("/").filter(Boolean);
    // Drop the filename; whatever precedes it is the parent.
    const parent = segments[segments.length - 2];
    if (!parent) return "";

    if (vaultPath) {
        const vaultSegments = normalizePath(vaultPath)
            .split("/")
            .filter(Boolean);
        // The file is a direct child of the vault root when removing its name
        // leaves exactly the vault's own path.
        if (segments.length - 1 === vaultSegments.length) return "";
    }

    return parent;
}

/**
 * Names a vault by its folder — what the user calls it, as opposed to the
 * absolute path they never chose.
 *
 * Trailing separators are tolerated so a path stored as `/vaults/Aetheria/`
 * doesn't come back empty. A path with no segments at all (a drive root) falls
 * back to the raw path, since something is better than a blank chip.
 *
 * @param path The vault's absolute path.
 * @returns The vault folder's name, or the raw path if it has no segments.
 */
export function vaultDisplayName(path: string): string {
    const segments = normalizePath(path).split("/").filter(Boolean);
    return segments[segments.length - 1] ?? path;
}

/**
 * Recursively searches the file tree for a node with a matching path.
 * @param node The root FileNode to start searching from.
 * @param path The file path to search for.
 * @returns True if a matching file node is found, false otherwise.
 */
export function findFileInTree(node: FileNode | null, path: string): boolean {
    if (!node) return false;
    if (node.path === path) return true;
    if (node.children) {
        for (const child of node.children) {
            if (findFileInTree(child, path)) {
                return true;
            }
        }
    }
    return false;
}

/**
 * Recursively searches the file tree for a node whose path ends with a specific target string.
 * This is useful for finding nodes when absolute paths might vary but the relative structure is known.
 *
 * @param root The root FileNode to start searching from.
 * @param targetPath The path segment to match at the end of a node's full path (e.g. "_system/templates").
 * @returns The matching FileNode if found, otherwise undefined.
 */
export function findNodeByPath(
    root: FileNode | null,
    targetPath: string,
): FileNode | undefined {
    if (!root) return undefined;
    // Normalize paths to ensure consistent comparison (handling forward/backslashes)
    if (normalizePath(root.path).endsWith(targetPath)) return root;

    if (root.children) {
        for (const child of root.children) {
            const found = findNodeByPath(child, targetPath);
            if (found) return found;
        }
    }
    return undefined;
}

/**
 * Recursively filters the file tree based on a search term, preserving directory structure.
 * @param node The root FileNode to start filtering from.
 * @param term The search term to filter by.
 * @param showImages Whether to include image files in the result.
 * @param showExternalFiles Whether to include external files (PDF, spreadsheets) in the result.
 * @returns A new FileNode representing the filtered tree, or null if no matches are found.
 */
export function filterFileTree(
    node: FileNode | null,
    term: string,
    showImages: boolean = true,
    showExternalFiles: boolean = false,
): FileNode | null {
    if (!node) return null;

    // Filter out images if the setting is disabled
    if (!showImages && isImage(node)) {
        return null;
    }
    // Filter out external files if the setting is disabled
    if (!showExternalFiles && isExternal(node)) {
        return null;
    }

    // If no search term and images/externals are allowed (or handled above),
    // return the original node reference to avoid re-renders.
    // However, if we need to filter *children* (recursion), we must proceed.
    if (!term && !isDirectory(node)) {
        return node;
    }
    // If it's a directory and there is no search term, we still need to recurse
    // because some children might be hidden by visibility toggles.

    const lowerCaseTerm = term.toLowerCase();

    if (isDirectory(node)) {
        // It's a directory. Filter its children.
        // node.children will be an array (possibly empty)
        const filteredChildren = (node.children || [])
            .map((child) =>
                filterFileTree(child, term, showImages, showExternalFiles),
            )
            .filter((child): child is FileNode => child !== null);

        // Keep the directory if:
        // 1. Its name matches the search term
        // 2. OR it has children that match (or are visible)
        // 3. AND if there is NO search term, we generally keep directories unless empty?
        //    Actually, if term is empty, we just want to show the structure minus hidden files.
        //    If term is present, we only show matching branches.

        if (!term) {
            // No search term: keep directory, just update children
            // We return a new object to ensure Svelte reactivity triggers if children changed
            return { ...node, children: filteredChildren };
        }

        // Search term present:
        if (
            node.name.toLowerCase().includes(lowerCaseTerm) ||
            filteredChildren.length > 0
        ) {
            return { ...node, children: filteredChildren };
        }
    } else {
        // It's a file. Visibility toggles already handled above.
        // Now check if its name matches the search term.
        if (node.name.toLowerCase().includes(lowerCaseTerm)) {
            return node;
        }
    }

    // If we get here, it's a directory that doesn't match and has no matching children,
    // or a file that doesn't match.
    return null;
}

/**
 * Reads the content of a bundled application resource file.
 * @param filename The identifier of the resource (e.g., "help.md").
 */
export async function readBundledResource(filename: string): Promise<string> {
    try {
        const resourcePath = await resolveResource(filename);
        if (!resourcePath) {
            throw new Error(`Could not resolve path for resource: ${filename}`);
        }
        return await readTextFile(resourcePath);
    } catch (e) {
        log.error("Error in readBundledResource", e, "utils");
        throw new Error(`Failed to read resource '${filename}': ${e}`);
    }
}

/**
 * Normalizes a path to use forward slashes, ensuring cross-platform consistency.
 * @param path The file path string.
 * @returns The normalized path string.
 */
export function normalizePath(path: string): string {
    return path.replace(/\\/g, "/");
}

/**
 * Capitalizes the first letter of a string, leaving the rest of the string unchanged.
 * Handles empty strings gracefully.
 * @param text The string to capitalize.
 * @returns The capitalized string, or an empty string if the input was empty.
 */
export function capitalizeFirstLetter(text: string): string {
    if (!text) {
        return "";
    }
    return text.charAt(0).toUpperCase() + text.slice(1);
}

/**
 * Calculates if a given hex color is considered "dark" based on HSP luminance.
 * @param color The hex color string (e.g., "#ffffff" or "000000").
 * @returns True if the color is considered dark, false otherwise.
 */
export function isColorDark(color: string): boolean {
    // Basic hex parsing/cleanup
    let hex = color.replace("#", "");
    if (hex.length === 3) {
        hex = hex
            .split("")
            .map((c) => c + c)
            .join("");
    }
    // Fallback for invalid colors or rgba (assume light for safety)
    if (hex.length !== 6) return false;

    const r = parseInt(hex.substring(0, 2), 16);
    const g = parseInt(hex.substring(2, 4), 16);
    const b = parseInt(hex.substring(4, 6), 16);

    // HSP equation from http://alienryderflex.com/hsp.html
    const hsp = Math.sqrt(0.299 * (r * r) + 0.587 * (g * g) + 0.114 * (b * b));

    // Threshold of 127.5 is the mathematical midpoint, but 140 gives a better
    // "feel" for interfaces, defaulting to Dark Mode slightly earlier.
    return hsp < 140;
}

/**
 * Calculates the optimal position for a side-anchored popup.
 * It biases towards the right, centers vertically, and clamps to the viewport.
 * It specifically aims to maximize available vertical height.
 *
 * @param anchorRect The bounding client rect of the anchor element.
 * @param popupWidth The desired width of the popup.
 * @param popupHeight The current actual height of the popup content.
 * @param viewport The dimensions of the viewport (w, h).
 */
export function calculatePopupPosition(
    anchorRect: DOMRect,
    popupWidth: number,
    popupHeight: number,
    viewport: { w: number; h: number },
) {
    const GAP = 14; // Space between link and popup
    const PADDING = 15; // Minimum distance from screen edges

    // --- 1. Horizontal Positioning (Left vs Right) ---
    const spaceRight = viewport.w - anchorRect.right;
    const spaceLeft = anchorRect.left;

    // Default to right. Flip to left ONLY if right is tight AND left has more room.
    const requiredWidth = popupWidth + GAP + PADDING;
    const side =
        spaceRight < requiredWidth && spaceLeft > spaceRight ? "left" : "right";

    const left =
        side === "right"
            ? anchorRect.right + GAP
            : anchorRect.left - popupWidth - GAP;

    // --- 2. Vertical Positioning (Sliding) ---
    // Goal: Center popup on the link, but slide up/down to fit screen.

    // Start by centering
    let top = anchorRect.top + anchorRect.height / 2 - popupHeight / 2;

    // Constraint A: Don't go off the top
    if (top < PADDING) {
        top = PADDING;
    }

    // Constraint B: Don't go off the bottom
    // We check the bottom edge (top + height) against the viewport
    if (top + popupHeight > viewport.h - PADDING) {
        top = viewport.h - PADDING - popupHeight;

        // Double check top again (in case the popup is taller than the entire screen)
        if (top < PADDING) top = PADDING;
    }

    // --- 3. Maximize Height ---
    // If the content is massive, cap it at the full screen height minus padding
    const maxAvailableHeight = viewport.h - PADDING * 2;

    return {
        left,
        top,
        side,
        maxHeight: maxAvailableHeight,
    };
}

/**
 * A simple LRU (Least Recently Used) cache.
 * Evicts the oldest entry when the cache exceeds `maxSize`.
 * Accessing or setting a key promotes it to the most-recently-used position.
 */
export class LRUCache<K, V> {
    private cache = new Map<K, V>();
    private readonly maxSize: number;

    constructor(maxSize: number) {
        if (maxSize < 1) throw new Error("LRU maxSize must be >= 1");
        this.maxSize = maxSize;
    }

    get(key: K): V | undefined {
        if (!this.cache.has(key)) return undefined;
        // Promote to most-recently-used by re-inserting
        const value = this.cache.get(key)!;
        this.cache.delete(key);
        this.cache.set(key, value);
        return value;
    }

    set(key: K, value: V): void {
        // If key exists, delete first so re-insert puts it at the end
        if (this.cache.has(key)) {
            this.cache.delete(key);
        } else if (this.cache.size >= this.maxSize) {
            // Evict oldest (first key in Map iteration order)
            const oldest = this.cache.keys().next().value;
            if (oldest !== undefined) this.cache.delete(oldest);
        }
        this.cache.set(key, value);
    }

    has(key: K): boolean {
        return this.cache.has(key);
    }

    delete(key: K): boolean {
        return this.cache.delete(key);
    }

    get size(): number {
        return this.cache.size;
    }

    /** Iterates values in insertion order (oldest first). */
    values(): IterableIterator<V> {
        return this.cache.values();
    }

    /** Iterates entries in insertion order (oldest first). */
    entries(): IterableIterator<[K, V]> {
        return this.cache.entries();
    }

    clear(): void {
        this.cache.clear();
    }
}

/**
 * A simple debounce function to prevent "machine-gun" calls.
 * It ensures the function is only called once after the 'wait' period has elapsed
 * since the last time it was invoked.
 *
 * @param func The function to debounce.
 * @param wait The wait time in milliseconds.
 */
export function debounce<T extends (...args: any[]) => any>(
    func: T,
    wait: number,
): (...args: Parameters<T>) => void {
    let timeout: ReturnType<typeof setTimeout> | null = null;
    return (...args: Parameters<T>) => {
        if (timeout !== null) {
            clearTimeout(timeout);
        }
        timeout = setTimeout(() => {
            func(...args);
        }, wait);
    };
}

/**
 * Creates a throttled version of a function that fires at most once per `ms` milliseconds.
 * Uses trailing-edge invocation so the last call within a window is always executed.
 *
 * @param fn The function to throttle.
 * @param ms The minimum interval between invocations in milliseconds.
 */
export function throttle<T extends (...args: any[]) => void>(
    fn: T,
    ms: number,
): T {
    let lastCall = 0;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const throttled = (...args: any[]) => {
        const now = Date.now();
        const remaining = ms - (now - lastCall);

        if (remaining <= 0) {
            if (timer) {
                clearTimeout(timer);
                timer = null;
            }
            lastCall = now;
            fn(...args);
        } else if (!timer) {
            timer = setTimeout(() => {
                lastCall = Date.now();
                timer = null;
                fn(...args);
            }, remaining);
        }
    };

    return throttled as unknown as T;
}
