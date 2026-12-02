import { describe, it, expect } from "vitest";
import {
    edgeWidth,
    edgeStrokePx,
    edgeLine,
    edgeDashArray,
    edgeHeads,
    hasStartHead,
    hasEndHead,
    widthPatch,
    linePatch,
    headsPatch,
    labelPatch,
} from "./canvasEdgeStyle";
import { patchEdge } from "./canvasMutations";
import type { CanvasData, CanvasEdge } from "./canvasModels";

const bare = (extra: Partial<CanvasEdge> = {}): CanvasEdge => ({
    id: "e",
    fromNode: "a",
    toNode: "b",
    ...extra,
});

/** The edge as it would be saved to disk after applying `patch`. */
function saved(e: CanvasEdge, patch: Partial<CanvasEdge>): object {
    const data: CanvasData = { nodes: [], edges: [e] };
    return JSON.parse(JSON.stringify(patchEdge(data, e.id, patch).edges[0]));
}

describe("reading an edge's style", () => {
    it("treats a bare edge as normal, solid, one arrowhead at the target", () => {
        const e = bare();
        expect(edgeWidth(e)).toBe("normal");
        expect(edgeStrokePx(e)).toBe(2);
        expect(edgeLine(e)).toBe("solid");
        expect(edgeDashArray(e)).toBeNull();
        expect(edgeHeads(e)).toBe("one");
        expect(hasStartHead(e)).toBe(false);
        expect(hasEndHead(e)).toBe(true);
    });

    it("reads thickness from the chronicler slot", () => {
        expect(edgeWidth(bare({ chronicler: { width: "thick" } }))).toBe(
            "thick",
        );
        expect(edgeStrokePx(bare({ chronicler: { width: "thick" } }))).toBe(4);
        expect(edgeStrokePx(bare({ chronicler: { width: "thin" } }))).toBe(
            1.25,
        );
    });

    it("scales dots and dashes with the stroke width", () => {
        expect(
            edgeDashArray(
                bare({
                    chronicler: { width: "thick" },
                    styleAttributes: { path: "dotted" },
                }),
            ),
        ).toBe("0 10");
        expect(
            edgeDashArray(bare({ styleAttributes: { path: "long-dashed" } })),
        ).toBe("12 8");
        expect(
            edgeDashArray(bare({ styleAttributes: { path: "short-dashed" } })),
        ).toBe("6 6");
    });

    it("shows both Advanced Canvas dash lengths as dashed", () => {
        expect(
            edgeLine(bare({ styleAttributes: { path: "long-dashed" } })),
        ).toBe("dashed");
        expect(
            edgeLine(bare({ styleAttributes: { path: "short-dashed" } })),
        ).toBe("dashed");
        expect(edgeLine(bare({ styleAttributes: { path: "dotted" } }))).toBe(
            "dotted",
        );
    });

    it("draws an unknown path value as solid", () => {
        const e = bare({ styleAttributes: { path: "wavy" } });
        expect(edgeLine(e)).toBe("solid");
        expect(edgeDashArray(e)).toBeNull();
    });

    it("reads arrowheads at both ends and at neither", () => {
        const both = bare({ fromEnd: "arrow" });
        expect(edgeHeads(both)).toBe("both");
        expect(hasStartHead(both)).toBe(true);
        expect(hasEndHead(both)).toBe(true);
        const none = bare({ toEnd: "none" });
        expect(edgeHeads(none)).toBe("none");
        expect(hasStartHead(none)).toBe(false);
        expect(hasEndHead(none)).toBe(false);
    });

    it("edgeHeads returns null for source-only", () => {
        const e = bare({ fromEnd: "arrow", toEnd: "none" });
        expect(edgeHeads(e)).toBeNull();
        expect(hasStartHead(e)).toBe(true);
        expect(hasEndHead(e)).toBe(false);
    });
});

describe("patching an edge's style", () => {
    it("drops the chronicler slot when thickness returns to normal", () => {
        const e = bare({ chronicler: { width: "thick" } });
        expect(saved(e, widthPatch(e, "normal"))).toEqual({
            id: "e",
            fromNode: "a",
            toNode: "b",
        });
    });

    it("keeps other chronicler keys when thickness returns to normal", () => {
        const e = bare({ chronicler: { width: "thick", x: 1 } });
        expect(saved(e, widthPatch(e, "normal"))).toMatchObject({
            chronicler: { x: 1 },
        });
        expect(
            (saved(e, widthPatch(e, "normal")) as CanvasEdge).chronicler,
        ).toEqual({ x: 1 });
    });

    it("writes thin and thick into the chronicler slot", () => {
        expect(saved(bare(), widthPatch(bare(), "thin"))).toMatchObject({
            chronicler: { width: "thin" },
        });
    });

    it("merges the line style into existing style attributes", () => {
        const e = bare({ styleAttributes: { arrow: "diamond" } });
        expect(
            (saved(e, linePatch(e, "dashed")) as CanvasEdge).styleAttributes,
        ).toEqual({ arrow: "diamond", path: "long-dashed" });
        expect(
            (saved(bare(), linePatch(bare(), "dotted")) as CanvasEdge)
                .styleAttributes,
        ).toEqual({ path: "dotted" });
    });

    it("keeps short dashes when dashed is chosen again", () => {
        const e = bare({ styleAttributes: { path: "short-dashed" } });
        expect(
            (saved(e, linePatch(e, "dashed")) as CanvasEdge).styleAttributes,
        ).toEqual({ path: "short-dashed" });
    });

    it("drops style attributes when the line returns to solid", () => {
        const e = bare({ styleAttributes: { path: "dotted" } });
        expect(saved(e, linePatch(e, "solid"))).toEqual({
            id: "e",
            fromNode: "a",
            toNode: "b",
        });
    });

    it("writes only the non-default arrowhead fields", () => {
        const both = bare({ fromEnd: "arrow" });
        expect(saved(both, headsPatch("one"))).toEqual({
            id: "e",
            fromNode: "a",
            toNode: "b",
        });
        expect(saved(bare(), headsPatch("none"))).toEqual({
            id: "e",
            fromNode: "a",
            toNode: "b",
            toEnd: "none",
        });
        expect(saved(bare({ toEnd: "none" }), headsPatch("both"))).toEqual({
            id: "e",
            fromNode: "a",
            toNode: "b",
            fromEnd: "arrow",
        });
    });

    it("trims labels and removes empty ones", () => {
        expect(saved(bare(), labelPatch("  allies "))).toMatchObject({
            label: "allies",
        });
        expect(saved(bare({ label: "old" }), labelPatch("   "))).toEqual({
            id: "e",
            fromNode: "a",
            toNode: "b",
        });
    });

    it("re-picking the current option leaves the data as it was", () => {
        const e = bare({ color: "2", styleAttributes: { path: "dotted" } });
        const d: CanvasData = { nodes: [], edges: [e] };
        const same = (p: Partial<CanvasEdge>) => patchEdge(d, "e", p) === d;
        expect(same({ color: "2" })).toBe(true);
        expect(same(linePatch(e, "dotted"))).toBe(true);
        expect(same(headsPatch("one"))).toBe(true);
        expect(same(widthPatch(e, "normal"))).toBe(true);
        expect(same({ color: "3" })).toBe(false);
        expect(same({ color: undefined })).toBe(false);
        expect(same(linePatch(e, "solid"))).toBe(false);
        expect(same(headsPatch("both"))).toBe(false);
    });

    it("keeps unknown edge fields through every patch", () => {
        const e = { ...bare(), custom: 7 } as CanvasEdge;
        for (const patch of [
            widthPatch(e, "thick"),
            linePatch(e, "dotted"),
            headsPatch("both"),
            labelPatch("x"),
        ]) {
            expect(saved(e, patch)).toMatchObject({ custom: 7 });
        }
    });
});
