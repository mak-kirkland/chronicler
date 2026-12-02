/**
 * Reading and changing how a canvas arrow looks: thickness, line style,
 * arrowheads and label. Each value lives where other apps can find it:
 *
 * - arrowheads: JSON Canvas `fromEnd` / `toEnd`
 * - line style: Advanced Canvas `styleAttributes.path`, so Obsidian users
 *   with that plugin see the same dashes
 * - thickness: `chronicler.width`, which nothing else defines
 *
 * Defaults are never written: a patch sets a default back to `undefined`,
 * which JSON.stringify drops, so an untouched arrow saves as it always did.
 */
import type { CanvasEdge } from "./canvasModels";

export type EdgeWidth = "thin" | "normal" | "thick";
export type EdgeLine = "solid" | "dashed" | "dotted";
export type EdgeHeads = "one" | "both" | "none";

/** On-screen stroke widths (edges use non-scaling strokes). */
export const EDGE_WIDTH_PX: Record<EdgeWidth, number> = {
    thin: 1.25,
    normal: 2,
    thick: 4,
};

/** What "dashed" writes. Long dashes are the easiest to tell from dots. */
const DASHED_PATH = "long-dashed";

export function edgeWidth(e: CanvasEdge): EdgeWidth {
    const w = e.chronicler?.width;
    return w === "thin" || w === "thick" ? w : "normal";
}

export function edgeStrokePx(e: CanvasEdge): number {
    return EDGE_WIDTH_PX[edgeWidth(e)];
}

export function edgeLine(e: CanvasEdge): EdgeLine {
    switch (e.styleAttributes?.path) {
        case "long-dashed":
        case "short-dashed":
            return "dashed";
        case "dotted":
            return "dotted";
        default:
            return "solid";
    }
}

/** `stroke-dasharray` for the edge, or null for a solid line. Dotted lines
 *  need round line caps to show as dots. */
export function edgeDashArray(e: CanvasEdge): string | null {
    const w = edgeStrokePx(e);
    switch (e.styleAttributes?.path) {
        case "long-dashed":
            return `${6 * w} ${4 * w}`;
        case "short-dashed":
            return `${3 * w} ${3 * w}`;
        case "dotted":
            return `0 ${2.5 * w}`;
        default:
            return null;
    }
}

export function hasStartHead(e: CanvasEdge): boolean {
    return e.fromEnd === "arrow";
}

export function hasEndHead(e: CanvasEdge): boolean {
    return e.toEnd !== "none";
}

/** The arrowhead choice the style bar shows, or null for an arrow pointing
 *  only at its source (possible in files from other apps), which matches
 *  none of the bar's options. */
export function edgeHeads(e: CanvasEdge): EdgeHeads | null {
    const start = hasStartHead(e);
    const end = hasEndHead(e);
    if (start && end) return "both";
    if (end) return "one";
    if (!start) return "none";
    return null;
}

/** `obj` without `key`, or undefined if nothing else is left in it. */
function without<T extends object>(
    obj: T | undefined,
    key: keyof T,
): T | undefined {
    if (!obj) return undefined;
    const rest = { ...obj };
    delete rest[key];
    return Object.keys(rest).length > 0 ? rest : undefined;
}

export function widthPatch(e: CanvasEdge, w: EdgeWidth): Partial<CanvasEdge> {
    return {
        chronicler:
            w === "normal"
                ? without(e.chronicler, "width")
                : { ...e.chronicler, width: w },
    };
}

export function linePatch(e: CanvasEdge, l: EdgeLine): Partial<CanvasEdge> {
    if (l === "solid") {
        return { styleAttributes: without(e.styleAttributes, "path") };
    }
    // Re-choosing the current style changes nothing, so a short-dashed
    // arrow from Obsidian stays short-dashed.
    if (edgeLine(e) === l) return {};
    return {
        styleAttributes: {
            ...e.styleAttributes,
            path: l === "dotted" ? "dotted" : DASHED_PATH,
        },
    };
}

export function headsPatch(h: EdgeHeads): Partial<CanvasEdge> {
    return {
        fromEnd: h === "both" ? "arrow" : undefined,
        toEnd: h === "none" ? "none" : undefined,
    };
}

/** Whether applying `patch` would change how `e` is saved — so re-picking
 *  the current option doesn't leave an empty undo step. */
export function changesEdge(
    e: CanvasEdge,
    patch: Partial<CanvasEdge>,
): boolean {
    return (Object.keys(patch) as (keyof CanvasEdge)[]).some(
        (k) => JSON.stringify(patch[k]) !== JSON.stringify(e[k]),
    );
}

export function labelPatch(text: string): Partial<CanvasEdge> {
    const label = text.trim();
    return { label: label || undefined };
}
