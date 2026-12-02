<script lang="ts">
    import type { PageHeader } from "$lib/bindings";
    import type {
        CanvasData,
        CanvasEdge,
        CanvasNodeData,
        CanvasTool,
    } from "$lib/canvasModels";
    import { emptyCanvas, genNodeId, toRelativePath } from "$lib/canvasModels";
    import {
        loadCanvasData,
        getCanvasFromCache,
        updateCanvas,
        loadedCanvases,
        registerCanvas,
        externalReloads,
    } from "$lib/canvasStore";
    import {
        screenToWorld,
        worldToScreen,
        edgeGeometry,
        zoomAbout,
        rectFromCorners,
        marqueeHitTest,
        fitToContent,
        defaultImageCardSize,
        clamp,
        wheelPixels,
        WHEEL_NOTCH_PX,
        gridStep,
        type Viewport,
        type Point,
        type RectLike,
    } from "$lib/canvasViewport";
    import { createHistory } from "$lib/canvasHistory";
    import * as M from "$lib/canvasMutations";
    import { getImageSource } from "$lib/commands";
    import { detectImageDimensions } from "$lib/mapUtils";
    import { normalizePath } from "$lib/utils";
    import { log } from "$lib/logger";
    import { get } from "svelte/store";
    import { openModal, closeModal } from "$lib/modalStore";
    import {
        allImageFiles,
        imagePathLookup,
        allFileTitles,
        pagePathLookup,
        vaultPath,
    } from "$lib/worldStore";
    import CanvasNode from "./CanvasNode.svelte";
    import CanvasEdges from "./CanvasEdges.svelte";
    import CanvasEdgeStyleBar from "./CanvasEdgeStyleBar.svelte";
    import CanvasEdgeLabelEditor from "./CanvasEdgeLabelEditor.svelte";
    import { changesEdge, labelPatch } from "$lib/canvasEdgeStyle";
    import CanvasToolbar from "./CanvasToolbar.svelte";
    import CanvasPickerModal from "./CanvasPickerModal.svelte";
    import { t, translate } from "$lib/i18n";

    let { data, isActive = true, isFocused = true } = $props<{
        data: PageHeader | null;
        /** Displayed in a pane — true for BOTH panes of a split. */
        isActive?: boolean;
        /** Owns the keyboard — true for at most one tab at a time. */
        isFocused?: boolean;
    }>();

    const path = $derived(data ? normalizePath(data.path) : "");
    const ZOOM_MIN = 0.1;
    const ZOOM_MAX = 4;
    /** Screen-px margin left around the content by "zoom to fit". */
    const FIT_PADDING = 60;

    let viewport = $state<Viewport>({ panX: 0, panY: 0, zoom: 1 });
    let selection = $state<Set<string>>(new Set());
    let tool = $state<CanvasTool>("select");
    let connectSource = $state<string | null>(null);
    let selectedEdgeId = $state<string | null>(null);
    /** Where a right-click opened the style bar (world coords); null puts
     *  the bar at the selected arrow's midpoint. */
    let barPin = $state<Point | null>(null);
    /** The arrow whose label is being edited in place, if any. */
    let editingLabelId = $state<string | null>(null);
    let viewW = $state(0);
    let viewH = $state(0);
    let autoEditId = $state<string | null>(null);
    let containerEl = $state<HTMLDivElement | null>(null);
    let marquee = $state<{ start: Point; current: Point } | null>(null);

    const history = createHistory<CanvasData>(100);
    // history is a plain closure, so mirror its state reactively for the toolbar.
    let canUndo = $state(false);
    let canRedo = $state(false);
    function syncHistory() {
        canUndo = history.canUndo();
        canRedo = history.canRedo();
    }

    // Reactive view of this canvas's data from the store cache.
    const canvas = $derived<CanvasData>(
        $loadedCanvases.get(path)?.data ?? emptyCanvas(),
    );

    const selectedEdge = $derived<CanvasEdge | undefined>(
        selectedEdgeId
            ? canvas.edges.find((e) => e.id === selectedEdgeId)
            : undefined,
    );

    /** An arrow's midpoint (where its label sits), in world coords. */
    function edgeMidpoint(e: CanvasEdge): Point | null {
        const a = canvas.nodes.find((n) => n.id === e.fromNode);
        const b = canvas.nodes.find((n) => n.id === e.toNode);
        if (!a || !b) return null;
        const g = edgeGeometry(a, b, e.fromSide, e.toSide);
        return { x: g.labelX, y: g.labelY };
    }

    /** The style bar's anchor in container px, following pan and zoom. */
    const barAnchor = $derived.by<Point | null>(() => {
        const at = selectedEdge && (barPin ?? edgeMidpoint(selectedEdge));
        return at ? worldToScreen(at.x, at.y, viewport) : null;
    });

    const labelEdge = $derived<CanvasEdge | undefined>(
        editingLabelId
            ? canvas.edges.find((e) => e.id === editingLabelId)
            : undefined,
    );
    const labelAnchor = $derived.by<Point | null>(() => {
        const at = labelEdge && edgeMidpoint(labelEdge);
        return at ? worldToScreen(at.x, at.y, viewport) : null;
    });

    // Drop the selection once its arrow is gone (deleted, undone, changed on
    // disk), so redo can't bring the bar back for it. Only once the arrow
    // has been seen: a new arrow is selected before its write lands.
    let seenEdgeId: string | null = null;
    $effect(() => {
        const id = selectedEdgeId;
        if (!id) return;
        if (canvas.edges.some((e) => e.id === id)) seenEdgeId = id;
        else if (seenEdgeId === id) selectedEdgeId = null;
    });

    // Dot-grid step in screen px — the grid tracks pan/zoom like a real surface.
    const grid = $derived(gridStep(viewport.zoom));

    // Render pan snapped to whole pixels: fractional translation puts text on
    // subpixel boundaries and blurs it. State keeps full precision.
    const panXr = $derived(Math.round(viewport.panX));
    const panYr = $derived(Math.round(viewport.panY));

    // Reset per-file state when this instance is reused for a different canvas
    // (in-place navigation between two canvases reuses the same component, so
    // stale history could otherwise write file A's content into file B).
    let prevPath = "";
    $effect(() => {
        const p = path;
        if (p === prevPath) return;
        prevPath = p;
        history.clear();
        syncHistory();
        selection = new Set();
        selectedEdgeId = null;
        barPin = null;
        editingLabelId = null;
        connectSource = null;
        autoEditId = null;
        pendingFits = new Set();
        gesturePre = null;
        marquee = null;
        panning = false;
        viewport = { panX: 0, panY: 0, zoom: 1 };
    });

    // Load whenever visible and not cached. Depending on $loadedCanvases (not
    // the raw cache) means an LRU eviction triggers a reload here instead of
    // the view silently collapsing to an empty canvas.
    $effect(() => {
        const p = path;
        if (!p || !isActive) return;
        if (!$loadedCanvases.has(p)) loadCanvasData(p);
    });

    // An external edit replaced the data; undoing across it would restore
    // a stale tree, so drop local history.
    let lastExternalReload = 0;
    $effect(() => {
        const n = $externalReloads.get(path) ?? 0;
        if (n !== lastExternalReload) {
            lastExternalReload = n;
            history.clear();
            syncHistory();
        }
    });

    // Once per file, when its data first arrives while visible, fit the view
    // to the content — nodes far from the origin would otherwise sit
    // off-screen and the canvas would open looking empty.
    let fittedPath = "";
    $effect(() => {
        const p = path;
        if (!p || !isActive || fittedPath === p) return;
        const entry = $loadedCanvases.get(p);
        if (!entry || !containerEl) return;
        const rect = containerEl.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        fittedPath = p;
        fitTo(entry.data.nodes, rect);
    });

    // --- Viewport helpers ---
    function containerRect(): DOMRect {
        return containerEl!.getBoundingClientRect();
    }

    // PointerEvent, WheelEvent, and dblclick's MouseEvent all qualify —
    // only clientX/clientY are used.
    function containerPoint(e: MouseEvent): Point {
        const r = containerRect();
        return { x: e.clientX - r.left, y: e.clientY - r.top };
    }

    /** Frame the given nodes' bounding box, never zooming past 1:1. */
    function fitTo(nodes: RectLike[], rect: DOMRect): void {
        viewport = fitToContent(
            nodes,
            rect.width,
            rect.height,
            FIT_PADDING,
            ZOOM_MIN,
            1,
        );
    }

    function zoomAboutCenter(factor: number): void {
        const rect = containerRect();
        viewport = zoomAbout(
            viewport,
            factor,
            rect.width / 2,
            rect.height / 2,
            ZOOM_MIN,
            ZOOM_MAX,
        );
    }

    function resetZoom(): void {
        zoomAboutCenter(1 / viewport.zoom);
    }

    function zoomToFit(): void {
        fitTo(canvas.nodes, containerRect());
    }

    /** Write through the store and refresh the toolbar's undo/redo flags.
     *  Failures are logged and rolled back inside canvasStore. */
    function applyUpdate(fn: (d: CanvasData) => CanvasData) {
        updateCanvas(path, fn)
            .catch(() => {})
            .finally(syncHistory);
    }

    /**
     * Apply a mutation with an undo snapshot of the pre-change state. The
     * snapshot is taken inside the updater so it always reflects the true
     * current data (cache, or disk on a cache miss) — never an empty fallback.
     */
    function mutate(fn: (d: CanvasData) => CanvasData) {
        applyUpdate((d) => {
            history.push(d);
            return fn(d);
        });
    }

    function undo() {
        if (!history.canUndo()) return;
        applyUpdate((d) => history.undo(d) ?? d);
    }
    function redo() {
        if (!history.canRedo()) return;
        applyUpdate((d) => history.redo(d) ?? d);
    }

    // Gesture model for drag/resize: snapshot once at start, preview live in the
    // cache (no history, no disk write), commit one history entry + one write at end.
    let gesturePre: CanvasData | null = null;

    function beginGesture() {
        // May be null if the cache entry was just evicted; the gesture then
        // no-ops instead of operating on (and committing) an empty canvas.
        gesturePre = getCanvasFromCache(path);
    }
    function previewMutate(fn: (d: CanvasData) => CanvasData) {
        const cur = getCanvasFromCache(path) ?? gesturePre;
        if (!cur) return;
        registerCanvas(path, fn(cur)); // cache + reactive store only
    }
    function endGesture() {
        const before = gesturePre;
        gesturePre = null;
        if (!before) return;
        const current = getCanvasFromCache(path);
        if (!current || JSON.stringify(current) === JSON.stringify(before))
            return;
        history.push(before);
        syncHistory();
        // Persist whatever the queue's read step finds, not the snapshot taken
        // above: a mutation already queued behind a slow write commits after
        // that snapshot, and writing `current` would silently revert it. The
        // preview mutations have already put this gesture's result in the
        // cache, so the identity updater writes exactly that, plus anything
        // that landed in between.
        updateCanvas(path, (d) => d).catch(() => {
            /* single disk write; logged and rolled back in canvasStore */
        });
    }

    $effect(() => {
        if (tool !== "connect") connectSource = null;
    });

    // --- Pan & marquee on the background ---
    let panning = $state(false);
    let panStart: Point = { x: 0, y: 0 };
    let panOrigin: Viewport = { panX: 0, panY: 0, zoom: 1 };

    function onBackgroundPointerDown(e: PointerEvent) {
        if (e.target !== e.currentTarget) return; // only empty space
        // Left button creates/selects/pans, middle button always pans; right
        // and other buttons are left to the platform (context menu etc.).
        if (e.button !== 0 && e.button !== 1) return;
        containerEl!.setPointerCapture(e.pointerId);
        selectedEdgeId = null;
        const sp = containerPoint(e);
        const world = screenToWorld(sp.x, sp.y, viewport);
        if (e.button === 0 && placeWithActiveTool(world)) return;
        if (tool === "select" || e.button === 1) {
            // Shift starts a marquee; plain drag pans.
            if (e.shiftKey) {
                marquee = { start: world, current: world };
            } else {
                panning = true;
                panStart = sp;
                panOrigin = { ...viewport };
                selection = new Set();
            }
        }
    }

    // Left-button presses anywhere on the canvas (cards included) would start
    // a native text selection, and WebKit extends it as the pointer moves,
    // capture or not: a drag highlights the card's text and, past the canvas,
    // the sidebar's. user-select can't stop the latter, so the press's
    // default action is cancelled instead. That also stops it moving focus,
    // which is how a text card being edited learns it's done, so focus moves
    // here by hand. Presses in the card editor keep the default (caret,
    // selection); other buttons do too — in WebKit the context menu is part
    // of the right button's default action.
    function onMouseDown(e: MouseEvent) {
        if (e.button !== 0) return;
        if ((e.target as Element).closest("textarea, input, [contenteditable]"))
            return;
        e.preventDefault();
        containerEl!.focus({ preventScroll: true });
    }

    function onPointerMove(e: PointerEvent) {
        const sp = containerPoint(e);
        if (panning) {
            viewport = {
                ...viewport,
                panX: panOrigin.panX + (sp.x - panStart.x),
                panY: panOrigin.panY + (sp.y - panStart.y),
            };
        } else if (marquee) {
            marquee = {
                ...marquee,
                current: screenToWorld(sp.x, sp.y, viewport),
            };
        }
    }

    function releaseCapture(pointerId: number) {
        try {
            containerEl?.releasePointerCapture(pointerId);
        } catch {
            /* not captured */
        }
    }

    function onPointerUp(e: PointerEvent) {
        if (marquee) {
            const rect = rectFromCorners(marquee.start, marquee.current);
            selection = new Set(marqueeHitTest(rect, canvas.nodes));
            marquee = null;
        }
        panning = false;
        releaseCapture(e.pointerId);
    }

    function onPointerCancel(e: PointerEvent) {
        // Interrupted gesture (OS stole the pointer): abandon the marquee/pan
        // rather than committing it.
        marquee = null;
        panning = false;
        releaseCapture(e.pointerId);
    }

    function onWheel(e: WheelEvent) {
        e.preventDefault();
        const page = containerEl!.clientHeight;
        const dx = wheelPixels(e.deltaX, e.deltaMode, page);
        const dy = wheelPixels(e.deltaY, e.deltaMode, page);
        if (e.shiftKey) {
            // Horizontal pan; devices differ in which axis they report with
            // Shift held.
            viewport = { ...viewport, panX: viewport.panX - (dx || dy) };
            return;
        }
        // Wheel zooms about the cursor. Pinch gestures (which arrive as
        // ctrl+wheel with small deltas) get a delta-proportional factor for
        // smoothness; plain wheel notches zoom in fixed 1.1 steps.
        let factor: number;
        if (e.ctrlKey || e.metaKey) {
            factor = Math.exp(-dy * 0.002);
        } else {
            // Scaled by the delta, so trackpads and smooth-scrolling mice
            // (streams of small deltas) don't zoom a full step per event; a
            // whole notch is a full 1.1 step.
            factor = Math.pow(1.1, -clamp(dy / WHEEL_NOTCH_PX, -1, 1));
        }
        const sp = containerPoint(e);
        viewport = zoomAbout(viewport, factor, sp.x, sp.y, ZOOM_MIN, ZOOM_MAX);
    }

    function onKeyDown(e: KeyboardEvent) {
        const el = e.target as HTMLElement | null;
        if (
            el &&
            (el.isContentEditable ||
                el.closest(".cm-editor") ||
                el.tagName === "INPUT" ||
                el.tagName === "TEXTAREA")
        ) {
            return;
        }
        const mod = e.ctrlKey || e.metaKey;
        if (mod && e.key.toLowerCase() === "z" && !e.shiftKey) {
            e.preventDefault();
            undo();
        } else if (
            mod &&
            (e.key.toLowerCase() === "y" ||
                (e.shiftKey && e.key.toLowerCase() === "z"))
        ) {
            e.preventDefault();
            redo();
        } else if (mod && e.key.toLowerCase() === "a") {
            e.preventDefault();
            selection = new Set(canvas.nodes.map((n) => n.id));
        } else if (e.key === "Delete" || e.key === "Backspace") {
            if (selection.size > 0) {
                e.preventDefault();
                const ids = [...selection];
                selection = new Set();
                mutate((d) => M.removeNodes(d, ids));
            } else if (selectedEdgeId) {
                e.preventDefault();
                const id = selectedEdgeId;
                selectedEdgeId = null;
                mutate((d) => M.removeEdges(d, [id]));
            }
        } else if (e.key === "F2" && selectedEdgeId) {
            e.preventDefault();
            onEdgeLabel(selectedEdgeId);
        } else if (e.key === "Escape") {
            tool = "select";
            selection = new Set();
            connectSource = null;
            selectedEdgeId = null;
        }
    }

    // --- Card creation ---

    /**
     * Runs the active creation tool at `at`, reverting to the select tool —
     * creation tools are one-shot. Returns false if no card was placed
     * because the active tool doesn't create anything.
     */
    function placeWithActiveTool(at: Point): boolean {
        switch (tool) {
            case "text":
                createTextCard(at);
                break;
            case "image":
                openImagePicker(at);
                break;
            case "embed":
                openEmbedPicker(at);
                break;
            default:
                return false;
        }
        tool = "select";
        return true;
    }

    const TEXT_CARD_WIDTH = 260;
    const TEXT_CARD_HEIGHT = 140;

    function createTextCard(at: Point) {
        const id = genNodeId();
        const node: CanvasNodeData = {
            id,
            type: "text",
            x: Math.round(at.x - TEXT_CARD_WIDTH / 2),
            y: Math.round(at.y - TEXT_CARD_HEIGHT / 2),
            width: TEXT_CARD_WIDTH,
            height: TEXT_CARD_HEIGHT,
            text: "",
        };
        mutate((d) => M.addNode(d, node));
        selection = new Set([id]);
        autoEditId = id;
    }

    function onBackgroundDblClick(e: MouseEvent) {
        if (e.target !== e.currentTarget) return; // only empty space
        const sp = containerPoint(e);
        createTextCard(screenToWorld(sp.x, sp.y, viewport));
    }

    const PAGE_CARD_WIDTH = 340;
    /** A page card's height until its preview has loaded and it can fit it. */
    const PAGE_CARD_HEIGHT = 260;

    // Page cards placed but not yet fitted to their content. They stay hidden
    // until fitted, so the placeholder size never shows.
    let pendingFits = $state(new Set<string>());
    /** Reveal a pending card anyway if its preview never reports in. */
    const FIT_TIMEOUT_MS = 4000;

    function clearPendingFit(id: string) {
        if (!pendingFits.has(id)) return;
        const next = new Set(pendingFits);
        next.delete(id);
        pendingFits = next;
    }

    /**
     * Resize a card to fit its content as part of the change that produced
     * that content — an insertion or a text edit — so no undo step of its own.
     */
    function autoFitNode(id: string, height: number) {
        const pending = pendingFits.has(id);
        // Reveals a pending card; the cache update below lands in the same
        // tick, so no frame shows it at the placeholder height.
        clearPendingFit(id);
        const current = getCanvasFromCache(path)?.nodes.find(
            (n) => n.id === id,
        );
        if (!current || current.height === height) return;
        // A pending card the user has resized since placing it is left alone.
        if (pending && current.height !== PAGE_CARD_HEIGHT) return;
        const fit = (d: CanvasData) => M.patchNode(d, id, { height });
        previewMutate(fit);
        // A drag in progress previews from its start snapshot; without this
        // it would put the old height back.
        if (gesturePre) gesturePre = fit(gesturePre);
        // States recorded since the change the fit belongs to show the same
        // unfitted card; fit it there too, or undoing something unrelated
        // done meanwhile would shrink it back. States from before that change
        // (the card absent, or its text different) are left alone.
        history.map((snap) => {
            const n = snap.nodes.find((n) => n.id === id);
            return n && sameCard(n, current) ? fit(snap) : snap;
        });
        // Persist what the cache now holds (see endGesture).
        applyUpdate((d) => d);
    }

    /** Same size and content — what a fit depends on — wherever it sits. */
    function sameCard(a: CanvasNodeData, b: CanvasNodeData): boolean {
        const content = (n: CanvasNodeData) =>
            n.type === "text" ? n.text : n.type === "file" ? n.file : n.label;
        return (
            a.width === b.width &&
            a.height === b.height &&
            content(a) === content(b)
        );
    }

    function createFileCard(
        at: Point,
        relFile: string,
        width: number,
        height: number,
    ): string {
        const id = genNodeId();
        mutate((d) =>
            M.addNode(d, {
                id,
                type: "file",
                x: Math.round(at.x - width / 2),
                y: Math.round(at.y - height / 2),
                width,
                height,
                file: relFile,
            }),
        );
        selection = new Set([id]);
        return id;
    }

    function openImagePicker(at: Point) {
        openModal({
            component: CanvasPickerModal,
            props: {
                title: translate("canvas.addImage"),
                options: get(allImageFiles),
                onClose: closeModal,
                onSelect: async (filename: string) => {
                    const abs = get(imagePathLookup).get(
                        filename.toLowerCase(),
                    );
                    const root = get(vaultPath);
                    if (!abs || !root) return;
                    // Size the card to the image's natural aspect ratio. If
                    // the dimensions can't be read they stay at zero, and
                    // defaultImageCardSize supplies its generic fallback.
                    let dims = { width: 0, height: 0 };
                    try {
                        const src = await getImageSource(abs);
                        dims = await detectImageDimensions(src);
                    } catch (e) {
                        log.warn(
                            `Could not detect image dimensions: ${e}`,
                            "CanvasView",
                        );
                    }
                    const size = defaultImageCardSize(dims.width, dims.height);
                    createFileCard(
                        at,
                        toRelativePath(abs, root),
                        size.width,
                        size.height,
                    );
                },
            },
        });
    }

    function openEmbedPicker(at: Point) {
        openModal({
            component: CanvasPickerModal,
            props: {
                title: translate("canvas.embedNote"),
                options: get(allFileTitles),
                onClose: closeModal,
                onSelect: (titleStr: string) => {
                    const abs = get(pagePathLookup).get(titleStr.toLowerCase());
                    const root = get(vaultPath);
                    if (!abs || !root) return;
                    const id = createFileCard(
                        at,
                        toRelativePath(abs, root),
                        PAGE_CARD_WIDTH,
                        PAGE_CARD_HEIGHT,
                    );
                    pendingFits = new Set(pendingFits).add(id);
                    setTimeout(() => clearPendingFit(id), FIT_TIMEOUT_MS);
                },
            },
        });
    }

    function onConnectClick(id: string) {
        if (connectSource === null) {
            connectSource = id;
        } else if (connectSource !== id) {
            const from = connectSource;
            connectSource = null;
            // One connection per pair of cards, either way round: a second
            // would be drawn exactly over the first. Trying again selects the
            // one that's there.
            const existing = M.edgeBetween(canvas, from, id);
            if (existing) {
                onEdgeSelect(existing.id);
                return;
            }
            // Checked again against the data the update applies to, which
            // can be ahead of `canvas` while a write is still queued.
            const edgeId = genNodeId();
            mutate((d) =>
                M.edgeBetween(d, from, id)
                    ? d
                    : M.addEdge(d, {
                          id: edgeId,
                          fromNode: from,
                          toNode: id,
                      }),
            );
            // Selected straight away, so the style bar offers itself.
            onEdgeSelect(edgeId);
        } else {
            connectSource = null;
        }
    }

    function onEdgeSelect(id: string) {
        selectedEdgeId = id;
        barPin = null;
        selection = new Set();
    }

    /**
     * Restyle an arrow. The patch is built from the arrow in the data the
     * update applies to, not the rendered `canvas`: with a slow disk, quick
     * clicks queue up and the rendered data lags behind. A patch that
     * changes nothing is dropped, so picking the current option leaves no
     * empty undo step.
     */
    function patchEdge(
        id: string,
        makePatch: (e: CanvasEdge) => Partial<CanvasEdge>,
    ) {
        applyUpdate((d) => {
            const e = d.edges.find((x) => x.id === id);
            if (!e) return d;
            const patch = makePatch(e);
            if (!changesEdge(e, patch)) return d;
            history.push(d);
            return M.patchEdge(d, id, patch);
        });
    }

    function onEdgeContextMenu(id: string, clientX: number, clientY: number) {
        onEdgeSelect(id);
        const r = containerRect();
        barPin = screenToWorld(clientX - r.left, clientY - r.top, viewport);
    }

    /** Edit an arrow's label in place, over the arrow. */
    function onEdgeLabel(id: string) {
        onEdgeSelect(id);
        editingLabelId = id;
    }

    function commitLabel(id: string, text: string) {
        editingLabelId = null;
        patchEdge(id, () => labelPatch(text));
    }

    function dragNodes(id: string, dx: number, dy: number) {
        const base = gesturePre;
        if (!base) return;
        const ids =
            selection.has(id) && selection.size > 1 ? [...selection] : [id];
        // Round the delta so node coordinates stay integers (matches resize and
        // keeps .canvas JSON diffs clean).
        registerCanvas(
            path,
            M.moveNodes(base, ids, Math.round(dx), Math.round(dy)),
        );
    }

    /** Shift-click toggles membership; a plain click on an unselected node
     *  replaces the selection (and leaves an existing one intact, so dragging
     *  a multi-selection keeps it). */
    function selectNode(id: string, additive: boolean) {
        selectedEdgeId = null;
        if (additive) {
            const next = new Set(selection);
            if (next.has(id)) {
                next.delete(id);
            } else {
                next.add(id);
            }
            selection = next;
        } else if (!selection.has(id)) {
            selection = new Set([id]);
        }
    }
</script>

<!-- Gated on focus, not visibility: in a split both canvases are `isActive`,
     and they would otherwise both answer the same keypress. -->
<svelte:window onkeydown={isFocused ? onKeyDown : undefined} />

<div class="canvas-root">
    <CanvasToolbar bind:tool onUndo={undo} onRedo={redo} {canUndo} {canRedo} />
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
    <div
        class="canvas-viewport"
        class:grabbing={panning}
        bind:this={containerEl}
        bind:clientWidth={viewW}
        bind:clientHeight={viewH}
        role="application"
        tabindex="0"
        style="background-size: {grid}px {grid}px; background-position: {panXr}px {panYr}px;"
        onpointerdown={onBackgroundPointerDown}
        onmousedown={onMouseDown}
        onpointermove={onPointerMove}
        onpointerup={onPointerUp}
        onpointercancel={onPointerCancel}
        ondblclick={onBackgroundDblClick}
        onwheel={onWheel}
    >
        <div
            class="canvas-world"
            class:promoted={panning && viewport.zoom <= 1}
            style="transform: translate({panXr}px, {panYr}px) scale({viewport.zoom});"
        >
            <CanvasEdges
                {canvas}
                {selectedEdgeId}
                {onEdgeSelect}
                {onEdgeLabel}
                {onEdgeContextMenu}
                hiddenLabelId={editingLabelId}
            />
            {#each canvas.nodes as node (node.id)}
                <CanvasNode
                    {node}
                    {viewport}
                    {tool}
                    {connectSource}
                    {onConnectClick}
                    selected={selection.has(node.id)}
                    onSelect={(additive: boolean) =>
                        selectNode(node.id, additive)}
                    onMutate={mutate}
                    onGestureStart={beginGesture}
                    onGesturePreview={previewMutate}
                    onGestureEnd={endGesture}
                    onDragMove={dragNodes}
                    autoEdit={autoEditId === node.id}
                    onAutoEditConsumed={() => (autoEditId = null)}
                    fitOnReady={pendingFits.has(node.id)}
                    onAutoFit={(height: number) => autoFitNode(node.id, height)}
                />
            {/each}
            {#if marquee}
                {@const r = rectFromCorners(marquee.start, marquee.current)}
                <div
                    class="marquee"
                    style="left:{r.x}px;top:{r.y}px;width:{r.width}px;height:{r.height}px;"
                ></div>
            {/if}
        </div>
        {#if labelEdge && labelAnchor}
            {@const edgeId = labelEdge.id}
            {#key edgeId}
                <CanvasEdgeLabelEditor
                    initial={labelEdge.label ?? ""}
                    x={labelAnchor.x}
                    y={labelAnchor.y}
                    onCommit={(text: string) => commitLabel(edgeId, text)}
                    onCancel={() => (editingLabelId = null)}
                />
            {/key}
        {:else if selectedEdge && barAnchor}
            {@const edgeId = selectedEdge.id}
            <CanvasEdgeStyleBar
                edge={selectedEdge}
                x={barAnchor.x}
                y={barAnchor.y}
                bounds={{ width: viewW, height: viewH }}
                onPatch={(
                    makePatch: (e: CanvasEdge) => Partial<CanvasEdge>,
                ) => patchEdge(edgeId, makePatch)}
                onLabel={() => onEdgeLabel(edgeId)}
                onClose={() => (selectedEdgeId = null)}
            />
        {/if}
        {#if canvas.nodes.length === 0}
            <div class="empty-hint">{$t("canvas.emptyHint")}</div>
        {/if}
        <div class="zoom-control">
            <button
                title={$t("canvas.zoomOut")}
                aria-label={$t("canvas.zoomOut")}
                onclick={() => zoomAboutCenter(1 / 1.2)}>−</button
            >
            <button
                class="pct"
                title={$t("canvas.zoomReset")}
                aria-label={$t("canvas.zoomReset")}
                onclick={resetZoom}>{Math.round(viewport.zoom * 100)}%</button
            >
            <button
                title={$t("canvas.zoomIn")}
                aria-label={$t("canvas.zoomIn")}
                onclick={() => zoomAboutCenter(1.2)}>+</button
            >
            <button
                title={$t("canvas.zoomFit")}
                aria-label={$t("canvas.zoomFit")}
                onclick={zoomToFit}
            >
                <svg
                    width="14"
                    height="14"
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.6"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                >
                    <path d="M6 2.5 H3.5 a1 1 0 0 0 -1 1 V6" />
                    <path d="M10 2.5 h2.5 a1 1 0 0 1 1 1 V6" />
                    <path d="M13.5 10 v2.5 a1 1 0 0 1 -1 1 H10" />
                    <path d="M2.5 10 v2.5 a1 1 0 0 0 1 1 H6" />
                </svg>
            </button>
        </div>
    </div>
</div>

<style>
    .canvas-root {
        position: relative;
        flex: 1;
        min-height: 0;
        display: flex;
    }
    .canvas-viewport {
        position: absolute;
        inset: 0;
        overflow: hidden;
        background-color: var(--color-background-primary);
        background-image: radial-gradient(
            circle,
            var(--color-border-primary) 1px,
            transparent 1px
        );
        cursor: grab;
        touch-action: none;
    }
    .canvas-viewport.grabbing {
        cursor: grabbing;
    }
    .canvas-world {
        position: absolute;
        top: 0;
        left: 0;
        transform-origin: 0 0;
    }
    /* Promote to a compositor layer while panning, so a pan moves a cached
       bitmap — but only at or below 1x. WebKit rasterizes a promoted layer at
       1x and stretches it, so zoomed in, text would blur for the length of
       every pan; there the world is repainted per frame instead. */
    .canvas-world.promoted {
        will-change: transform;
    }
    .empty-hint {
        position: absolute;
        inset: 0;
        display: grid;
        place-items: center;
        color: var(--color-text-secondary);
        font-size: 14px;
        font-style: italic;
        pointer-events: none;
        user-select: none;
    }
    .marquee {
        position: absolute;
        background: color-mix(
            in srgb,
            var(--color-accent-primary) 18%,
            transparent
        );
        border: 1px solid var(--color-accent-primary);
        pointer-events: none;
    }
    .zoom-control {
        position: absolute;
        right: 12px;
        bottom: 12px;
        display: flex;
        align-items: center;
        gap: 4px;
        background: var(--color-background-secondary);
        border: 1px solid var(--color-border-primary);
        border-radius: 8px;
        padding: 4px 8px;
    }
    .zoom-control button {
        width: 24px;
        height: 24px;
        border: none;
        background: transparent;
        color: var(--color-text-primary);
        cursor: pointer;
        font-size: 16px;
    }
    .zoom-control .pct {
        min-width: 42px;
        width: auto;
        text-align: center;
        color: var(--color-text-secondary);
        font-size: 13px;
    }
    .zoom-control button:hover {
        color: var(--color-text-primary);
    }
    .zoom-control svg {
        display: block;
        margin: 0 auto;
    }
</style>
