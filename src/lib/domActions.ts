/**
 * @file This file contains reusable Svelte actions for direct DOM manipulation.
 * Svelte actions provide a way to hook into an element's lifecycle, making them
 * ideal for integrating third-party libraries or implementing custom behaviors
 * like autofocus and drag-and-drop.
 */

import { isDragging } from "$lib/dragStore";
import type { RenderedPage } from "$lib/bindings";
import Carousel from "$lib/components/ui/Carousel.svelte";
import { mount, unmount } from "svelte";
import type { ActionReturn } from "svelte/action";
import { supportsTransparency } from "$lib/utils";
import { log } from "$lib/logger";

// Import Katex for math rendering
import katex from "katex";
import "katex/dist/katex.min.css";

/**
 * A reusable Svelte action to programmatically focus an element when it is mounted to the DOM.
 * This is a more accessible alternative to the `autofocus` attribute.
 *
 * @param node The HTML element to which the action is applied.
 */
export function autofocus(node: HTMLElement) {
    // By wrapping the focus call in a `setTimeout` with a 0ms delay, we push this
    // operation to the end of the browser's event queue. This ensures that all other
    // DOM rendering and component lifecycle events have completed before we try to
    // set the focus, making it much more reliable.
    setTimeout(() => {
        node.focus();
    }, 0);
}

/**
 * Calls `onClose` on any press outside `node`, or on Escape: for small
 * popovers (the canvas card palette, the arrow style bar) that close as soon
 * as the user does anything else. Listens in the capture phase so handlers
 * that stop propagation can't hide a press from it.
 */
export function dismissOnOutside(
    node: HTMLElement,
    onClose: () => void,
): ActionReturn<() => void> {
    let close = onClose;
    const onDown = (e: PointerEvent) => {
        if (!node.contains(e.target as Node)) close();
    };
    const onKey = (e: KeyboardEvent) => {
        if (e.key === "Escape") close();
    };
    window.addEventListener("pointerdown", onDown, true);
    window.addEventListener("keydown", onKey, true);
    return {
        update(next) {
            close = next;
        },
        destroy() {
            window.removeEventListener("pointerdown", onDown, true);
            window.removeEventListener("keydown", onKey, true);
        },
    };
}

// --- Resize Observation ---

/**
 * Watch `node`'s box and call `onResize` whenever it changes, returning the
 * teardown. Not a Svelte action: several callers observe a node they don't
 * render themselves (CodeMirror's `editor.dom`, Leaflet's container), so this
 * is a plain function meant to be returned straight out of an `$effect`:
 *
 *     $effect(() => {
 *         if (!el) return;
 *         return observeSize(el, () => doSomething());
 *     });
 *
 * ResizeObserver fires once on observe, so the initial geometry is covered
 * without a separate measurement on mount.
 *
 * Note the box can legitimately be 0x0: this app keeps every tab mounted and
 * hides the inactive ones with `display: none`. Callers that map size onto
 * visible state should ignore a zero width rather than act on it.
 */
export function observeSize(
    node: Element,
    onResize: (entry: ResizeObserverEntry) => void,
): () => void {
    const ro = new ResizeObserver((entries) => onResize(entries[0]));
    ro.observe(node);
    return () => ro.disconnect();
}

// Scroll-extent checks. The 1px slack absorbs subpixel layout.

/** True when `el` has content scrolled out of view below it. */
export function hasMoreBelow(el: Element): boolean {
    return el.scrollTop + el.clientHeight < el.scrollHeight - 1;
}

/** True when `el` has content scrolled out of view to its right. */
export function hasMoreRight(el: Element): boolean {
    return el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
}

/** True when `el`'s content is taller than its box, however it's scrolled. */
export function overflowsVertically(el: Element): boolean {
    return el.scrollHeight - 1 > el.clientHeight;
}

/**
 * Resolves once every `<img>` under `root` has loaded or failed, or after
 * `timeoutMs` — whichever is first. Use it before measuring content whose
 * height depends on images, which have no size until they load.
 */
export function whenImagesSettled(
    root: Element,
    timeoutMs = 2000,
): Promise<void> {
    const pending = [...root.querySelectorAll("img")].filter(
        (img) => !img.complete,
    );
    if (pending.length === 0) return Promise.resolve();
    const settled = pending.map(
        (img) =>
            new Promise<void>((resolve) => {
                img.addEventListener("load", () => resolve(), { once: true });
                img.addEventListener("error", () => resolve(), { once: true });
            }),
    );
    return Promise.race([
        Promise.all(settled).then(() => {}),
        new Promise<void>((resolve) => setTimeout(resolve, timeoutMs)),
    ]);
}

// --- Infinite Scroll Action ---

interface InfiniteScrollParams {
    callback: () => void;
    dependency: any; // Used to re-trigger checks when data changes
}

/**
 * A Svelte action that triggers a callback when the element intersects with the viewport.
 * * Includes robustness fix: Re-checks intersection whenever the `dependency` changes.
 * This solves the edge case where the loaded content isn't tall enough to push the
 * sentinel out of view, ensuring continuous loading until the screen is full.
 *
 * @param node The sentinel element to observe.
 * @param params Object containing the callback and a dependency to watch.
 */
export function infiniteScroll(node: HTMLElement, params: InfiniteScrollParams | (() => void)) {
    // Handle both simple callback and object with dependency
    let callback = typeof params === 'function' ? params : params.callback;

    const observer = new IntersectionObserver(
        (entries) => {
            if (entries[0].isIntersecting) {
                callback();
            }
        },
        {
            // Trigger loading when the user is within 400px of the bottom
            rootMargin: "400px",
        },
    );

    observer.observe(node);

    return {
        update(newParams: InfiniteScrollParams | (() => void)) {
            // Update local callback reference
            callback = typeof newParams === 'function' ? newParams : newParams.callback;

            // If passed as an object, we can use the dependency to re-check
            if (typeof newParams !== 'function') {
                // Unobserving and Re-observing forces the IntersectionObserver
                // to immediately check the state of the element again.
                // If the sentinel is STILL visible after the last load, this
                // ensures the callback fires again immediately.
                observer.unobserve(node);
                observer.observe(node);
            }
        },
        destroy() {
            observer.disconnect();
        },
    };
}

// --- Drag and Drop Actions ---

/**
 * Action to make an element draggable.
 * @param node The HTML element.
 * @param path The unique identifier string (e.g., file path).
 */
export function draggable(node: HTMLElement, path: string) {
    // We keep a local reference to the current path
    let currentPath = path;

    function handleDragStart(e: DragEvent) {
        // Use the currentPath, which matches the latest update
        e.dataTransfer!.setData("text/plain", currentPath);
        e.dataTransfer!.effectAllowed = "move";
        // Set the global store to true
        isDragging.set(true);
    }

    function handleDragEnd() {
        // Always set the global store to false when the drag ends
        isDragging.set(false);
    }

    node.draggable = true;
    node.addEventListener("dragstart", handleDragStart);
    node.addEventListener("dragend", handleDragEnd);

    return {
        update(newPath: string) {
            // When the component updates, just swap the path variable.
            // No need to destroy listeners or the draggable attribute.
            currentPath = newPath;
        },
        destroy() {
            node.draggable = false;
            node.removeEventListener("dragstart", handleDragStart);
            node.removeEventListener("dragend", handleDragEnd);
        },
    };
}

/**
 * Action to make an element a drop zone.
 * @param node The HTML element that will become a drop zone.
 */
export function droppable(
    node: HTMLElement,
): ActionReturn<
    undefined,
    {
        onfilesdropped?: (e: CustomEvent<{ sourcePath: string }>) => void;
    }
> {
    const dropClass = "drop-target";
    let dragCounter = 0;

    function handleDragEnter(e: DragEvent) {
        e.preventDefault();
        dragCounter++;
        node.classList.add(dropClass);
    }

    function handleDragLeave() {
        dragCounter--;
        if (dragCounter === 0) {
            node.classList.remove(dropClass);
        }
    }

    function handleDragOver(e: DragEvent) {
        e.preventDefault();
    }

    function handleDrop(e: DragEvent) {
        e.preventDefault();
        e.stopPropagation();

        const sourcePath = e.dataTransfer?.getData("text/plain");
        if (sourcePath) {
            node.dispatchEvent(
                // Emit a new custom event for the Svelte component to
                // listen to and decide what to do on a drop event.
                new CustomEvent("filesdropped", {
                    detail: { sourcePath },
                }),
            );
        }

        // Clean up visual state
        dragCounter = 0;
        node.classList.remove(dropClass);
    }

    node.addEventListener("dragenter", handleDragEnter);
    node.addEventListener("dragleave", handleDragLeave);
    node.addEventListener("dragover", handleDragOver);
    node.addEventListener("drop", handleDrop);

    return {
        destroy() {
            node.removeEventListener("dragenter", handleDragEnter);
            node.removeEventListener("dragleave", handleDragLeave);
            node.removeEventListener("dragover", handleDragOver);
            node.removeEventListener("drop", handleDrop);
        },
    };
}

/**
 * This action makes a scrollable container automatically scroll when a
 * dragged item is held near its top or bottom edge.
 * @param node The scrollable HTML element.
 */
export function autoscrollOnDrag(node: HTMLElement) {
    const scrollSpeed = 10;
    const threshold = 60;

    let animationFrameId: number | null = null;
    let scrollDirection: "up" | "down" | null = null;

    function scrollLoop() {
        if (scrollDirection === "up") {
            node.scrollTop -= scrollSpeed;
        } else if (scrollDirection === "down") {
            node.scrollTop += scrollSpeed;
        }
        if (scrollDirection) {
            animationFrameId = requestAnimationFrame(scrollLoop);
        }
    }

    function startScrolling(direction: "up" | "down") {
        if (scrollDirection === direction) return; // Already scrolling this way
        scrollDirection = direction;
        if (!animationFrameId) {
            animationFrameId = requestAnimationFrame(scrollLoop);
        }
    }

    function stopScrolling() {
        scrollDirection = null;
        if (animationFrameId) {
            cancelAnimationFrame(animationFrameId);
            animationFrameId = null;
        }
    }

    function handleDragOver(e: DragEvent) {
        const rect = node.getBoundingClientRect();
        const y = e.clientY;

        if (y < rect.top + threshold) {
            startScrolling("up");
        } else if (y > rect.bottom - threshold) {
            startScrolling("down");
        } else {
            stopScrolling();
        }
    }

    // Stop scrolling if the drag leaves the element or the entire window
    node.addEventListener("dragleave", stopScrolling);
    document.addEventListener("dragend", stopScrolling);
    document.addEventListener("drop", stopScrolling);

    node.addEventListener("dragover", handleDragOver);

    return {
        destroy() {
            node.removeEventListener("dragover", handleDragOver);
            node.removeEventListener("dragleave", stopScrolling);
            document.removeEventListener("dragend", stopScrolling);
            document.removeEventListener("drop", stopScrolling);
            // Final cleanup
            stopScrolling();
        },
    };
}

/**
 * Attaches a lightweight, dependency-free sorting listener to tables.
 *
 * A table is considered "sortable" if it *does not* contain any `colspan` or
 * `rowspan` attributes.
 *
 * This action will also automatically create a `<thead>` from the first row
 * if one is not present, ensuring the header is not sorted.
 *
 * @param node The root HTML element containing the rendered Markdown.
 * @param renderedData The rendered page data. The action will react to changes in this object.
 */
export function tablesort(
    node: HTMLElement,
    renderedData: RenderedPage | null,
) {
    // Store pairs of (element, eventListener) for proper cleanup
    let listeners: [HTMLElement, (e: Event) => void][] = [];

    /**
     * Returns the text a cell should be sorted by, leaving out footnote
     * references so "300[^1]" sorts as "300" rather than "3001".
     *
     * pulldown-cmark renders a reference as `<sup class="footnote-reference">
     * <a href="#id">1</a></sup>`, but the sanitizer strips the class, so the
     * reference is matched by its structure instead.
     */
    function getSortText(cell: HTMLTableCellElement | undefined): string {
        if (!cell) return "";
        const footnoteSelector = 'sup > a[href^="#"]';
        if (!cell.querySelector(footnoteSelector)) return cell.textContent || "";

        const clone = cell.cloneNode(true) as HTMLTableCellElement;
        for (const link of clone.querySelectorAll(footnoteSelector)) {
            link.parentElement?.remove();
        }
        return clone.textContent || "";
    }

    /**
     * The main sort function.
     * @param th The <th> element that was clicked.
     * @param table The <table> being sorted.
     */
    function sortTable(th: HTMLTableCellElement, table: HTMLTableElement) {
        const colIndex = th.cellIndex;
        const tbody = table.tBodies[0];
        if (!tbody) return;

        const rows = Array.from(tbody.rows);

        // Determine sort direction
        let currentSort = th.getAttribute("aria-sort") || "none";
        const newSort =
            currentSort === "ascending" ? "descending" : "ascending";

        // Reset other columns
        for (const header of table.querySelectorAll("th")) {
            header.removeAttribute("aria-sort");
        }
        th.setAttribute("aria-sort", newSort);

        // The sorting comparator function
        const comparator = (a: HTMLTableRowElement, b: HTMLTableRowElement) => {
            const valA = getSortText(a.cells[colIndex]);
            const valB = getSortText(b.cells[colIndex]);

            // Remove commas from numbers (e.g., "1,200" -> "1200") so localeCompare
            // treats them as a single large integer rather than "1" followed by "200".
            // We use a regex to only strip commas that are between digits, ensuring
            // we don't break text like "Hello, World".
            const cleanA = valA.replace(/(\d),(?=\d)/g, "$1");
            const cleanB = valB.replace(/(\d),(?=\d)/g, "$1");

            // Use localeCompare. It handles "10" vs "2" and "Item 10" vs "Item 2"
            const compareResult = cleanA.localeCompare(cleanB, undefined, {
                numeric: true,
            });

            return newSort === "ascending" ? compareResult : -compareResult;
        };

        // Sort the rows and re-append them
        rows.sort(comparator);
        tbody.append(...rows);
    }

    function initialize(data: RenderedPage | null) {
        // 1. Destroy any existing listeners
        for (const [el, listener] of listeners) {
            el.removeEventListener("click", listener);
        }
        listeners = [];

        // 2. Do nothing if there's no data to render
        if (!data) return;

        // 3. Find all tables within the node
        const allTables = node.querySelectorAll<HTMLTableElement>("table");

        for (const table of allTables) {
            // Heuristic 1: Must not have merged cells
            const hasMergedCells = table.querySelector("[colspan], [rowspan]");
            if (hasMergedCells) {
                continue; // Skip this table
            }

            // Heuristic 2: Ensure a <thead> exists
            let thead = table.querySelector("thead");
            if (!thead) {
                continue;
            }

            // 4. Add the 'sortable-table' class for styling
            table.classList.add("sortable-table");

            // 5. Add click listeners to each header cell
            for (const th of thead.querySelectorAll("th")) {
                th.setAttribute("role", "columnheader");
                const listener = () => sortTable(th, table);
                th.addEventListener("click", listener);
                // Store the listener so we can remove it later
                listeners.push([th, listener]);
            }
        }
    }

    // Run the logic when the action is first mounted
    initialize(renderedData);

    return {
        /**
         * The `update` function is called by Svelte whenever the parameter
         * (renderedData) changes.
         */
        update(newData: RenderedPage | null) {
            initialize(newData);
        },

        /**
         * The `destroy` function is called by Svelte when the component is unmounted.
         */
        destroy() {
            for (const [el, listener] of listeners) {
                el.removeEventListener("click", listener);
            }
        },
    };
}


/**
 * A Svelte action that scans a node for static `.carousel` divs,
 * extracts their image data, and replaces them with interactive
 * `Carousel` components.
 */
export function hydrateCarousels(node: HTMLElement, _data: any) {
    let mountedComponents: any[] = [];

    function update() {
        // 1. Cleanup previous components
        mountedComponents.forEach((comp) => unmount(comp));
        mountedComponents = [];

        // 2. Find all .carousel containers in the raw HTML
        const carousels = node.querySelectorAll(".carousel");

        carousels.forEach((el) => {
            // 3. Extract Image Data (and captions if present)
            const imgs = Array.from(el.querySelectorAll("img"));
            if (imgs.length === 0) return;

            const imagesData = imgs.map((img) => {
                let caption: string | undefined = undefined;

                // Check if the image is wrapped in a <figure> and has a <figcaption>
                const parent = img.parentElement;
                if (parent && parent.tagName.toLowerCase() === "figure") {
                    const figEl = parent.querySelector("figcaption");
                    if (figEl) {
                        caption = figEl.innerHTML;
                    }
                }

                return {
                    src: img.getAttribute("src") || "",
                    alt: img.getAttribute("alt") || "",
                    title: img.getAttribute("title") || undefined,
                    caption
                };
            });

            // 4. Capture existing classes (e.g. "carousel small")
            // This allows us to pass "small" or "large" to the component.
            const className = el.className;

            // 5. Clear the static HTML content
            el.innerHTML = "";

            // 6. Mount the interactive Svelte Component
            const comp = mount(Carousel, {
                target: el,
                props: {
                    images: imagesData,
                    className: className // Pass the class names
                },
            });
            mountedComponents.push(comp);
        });
    }

    // Run immediately
    update();

    return {
        update, // Re-run when renderedData changes
        destroy() {
            mountedComponents.forEach((comp) => unmount(comp));
        },
    };
}

/**
 * A Svelte action that scans a node for .gallery blocks and enhances them
 * by injecting a blurred background div behind images to fill empty space.
 * This mimics the structure of Carousel.svelte but for static markdown content.
 */
export function enhanceGalleries(node: HTMLElement, _data: any) {
    function update() {
        const galleries = node.querySelectorAll('.gallery');

        galleries.forEach(gallery => {
            // Helper to enhance a container (figure or wrapper) with a bg
            const injectBg = (container: HTMLElement, imgSrc: string) => {
                // Prevent duplicate injection
                if (container.querySelector('.blurred-bg')) return;

                // Check for transparency support
                if (supportsTransparency(imgSrc)) return;

                const bg = document.createElement('div');
                bg.className = 'blurred-bg';
                bg.style.backgroundImage = `url('${imgSrc}')`;

                // Prepend ensures it sits behind the image (z-index handled in CSS)
                container.prepend(bg);
            };

            // Case A: Images wrapped in <figure> (Standard Markdown with Captions)
            gallery.querySelectorAll('figure').forEach(figure => {
                const img = figure.querySelector('img');
                if (img) injectBg(figure, img.getAttribute('src') || '');
            });

            // Case B: Bare <img> tags (Markdown without captions)
            // We need to wrap them to position the background behind them.
            const children = Array.from(gallery.children);
            children.forEach(child => {
                if (child.tagName.toLowerCase() === 'img') {
                    const img = child as HTMLImageElement;

                    // Skip if already wrapped
                    if (img.parentElement?.classList.contains('gallery-item-wrapper')) return;

                    // Create wrapper
                    const wrapper = document.createElement('div');
                    wrapper.className = 'gallery-item-wrapper';

                    // Insert wrapper, move img inside, and inject bg
                    gallery.insertBefore(wrapper, img);
                    wrapper.appendChild(img);
                    injectBg(wrapper, img.getAttribute('src') || '');
                }
            });
        });
    }

    // Run immediately
    update();

    return {
        update // Re-run if data changes
    };
}

/**
 * A Svelte action that finds all spans with class 'math' (generated by pulldown-cmark)
 * and renders the LaTeX content using KaTeX.
 * @param node The container element to scan for math spans.
 * @param data The rendered page data (as a dependency to trigger updates).
 */
export function renderMath(node: HTMLElement, data: any) {
    const process = () => {
        if (!data) return;

        // pulldown-cmark renders math as <span class="math math-inline">...</span>
        // or <span class="math math-display">...</span>
        const mathElements = node.querySelectorAll(".math");
        mathElements.forEach((el) => {
            if (el.getAttribute("data-processed")) return;

            const tex = el.textContent || "";
            // 'math-display' is for $$...$$, 'math-inline' is for $...$
            const isDisplay = el.classList.contains("math-display");

            try {
                katex.render(tex, el as HTMLElement, {
                    displayMode: isDisplay,
                    throwOnError: false,
                    trust: true, // Allow styling commands
                });
                // Mark as processed so we don't double-render
                el.setAttribute("data-processed", "true");
            } catch (e) {
                log.error("Katex rendering error", e, "domActions");
            }
        });
    };

    // Run initially
    process();

    return {
        update(newData: any) {
            data = newData;
            // Wait briefly for Svelte to inject the new HTML string from {@html}
            // into the DOM before trying to find the new .math elements.
            setTimeout(process, 0);
        },
    };
}

/**
 * A Svelte action that moves a DOM node to document.body.
 * This is useful for Modals, Tooltips, and Menus that need to escape
 * parent stacking contexts (z-index traps) to ensure they appear on top.
 * * @param node The element to move
 */
export function portal(node: HTMLElement) {
    document.body.appendChild(node);
    return {
        destroy() {
            if (node.parentNode) {
                node.parentNode.removeChild(node);
            }
        },
    };
}
