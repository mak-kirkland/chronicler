<script lang="ts">
    import type {
        CanvasData,
        CanvasEdge,
        CanvasNodeData,
    } from "$lib/canvasModels";
    import { edgeGeometry } from "$lib/canvasViewport";
    import { colorToCss } from "$lib/canvasColors";
    import {
        EDGE_WIDTH_PX,
        edgeWidth,
        edgeStrokePx,
        edgeDashArray,
        edgeLine,
        hasStartHead,
        hasEndHead,
        type EdgeWidth,
    } from "$lib/canvasEdgeStyle";
    import { t } from "$lib/i18n";

    let {
        canvas,
        selectedEdgeId = null,
        onEdgeSelect,
        onEdgeLabel,
        onEdgeContextMenu,
        hiddenLabelId = null,
    } = $props<{
        canvas: CanvasData;
        selectedEdgeId?: string | null;
        onEdgeSelect?: (id: string) => void;
        onEdgeLabel?: (id: string) => void;
        /** Right-click on an edge, with the pointer's client coordinates. */
        onEdgeContextMenu?: (
            id: string,
            clientX: number,
            clientY: number,
        ) => void;
        /** An edge whose label is being edited over it, so isn't drawn. */
        hiddenLabelId?: string | null;
    }>();

    const byId = $derived(
        new Map<string, CanvasNodeData>(
            canvas.nodes.map((n: CanvasNodeData) => [n.id, n]),
        ),
    );

    interface MarkerSpec {
        id: string;
        color: string | null;
        /** Marker box size in stroke widths; the head inside scales with it. */
        size: number;
    }

    function markerId(color: string | null, width: EdgeWidth): string {
        const c = color ? color.replace(/[^a-zA-Z0-9]/g, "") : "accent";
        return `canvas-arrow-${c}-${width}`;
    }

    // Heads drawn at one size per stroke width would be tiny on thin arrows
    // and swamp thick ones, so they grow with the square root of the width:
    // 12px at normal, about 9.5 thin and 17 thick.
    function markerSize(width: EdgeWidth): number {
        return 9 * Math.sqrt(EDGE_WIDTH_PX.normal / EDGE_WIDTH_PX[width]);
    }

    // One marker per color and width in use — marker fill can't inherit the
    // path's stroke portably. The plain accent one is always there.
    const markers = $derived.by<MarkerSpec[]>(() => {
        const specs = new Map<string, MarkerSpec>();
        const add = (color: string | null, width: EdgeWidth) => {
            const id = markerId(color, width);
            if (!specs.has(id))
                specs.set(id, { id, color, size: markerSize(width) });
        };
        add(null, "normal");
        for (const e of canvas.edges as CanvasEdge[]) {
            add(colorToCss(e.color), edgeWidth(e));
        }
        return [...specs.values()];
    });

    /** Inline style for an edge's visible stroke. Inline, not attributes:
     *  the `.edge` rule's stroke-width would beat a presentation attribute. */
    function strokeStyle(edge: CanvasEdge, stroke: string | null): string {
        const dash = edgeDashArray(edge);
        return [
            stroke ? `stroke:${stroke}` : "",
            `stroke-width:${edgeStrokePx(edge)}px`,
            dash ? `stroke-dasharray:${dash}` : "",
            // Zero-length dashes only show as dots with round caps.
            edgeLine(edge) === "dotted" ? "stroke-linecap:round" : "",
        ]
            .filter(Boolean)
            .join(";");
    }
</script>

<!-- One marker per color serves both ends: auto-start-reverse flips it at
     the start so it points back at the source card. -->
<svg class="edge-layer">
    <defs>
        {#each markers as m (m.id)}
            <marker
                id={m.id}
                viewBox="0 0 9 9"
                markerWidth={m.size}
                markerHeight={m.size}
                refX="7"
                refY="3"
                orient="auto-start-reverse"
                markerUnits="strokeWidth"
            >
                <path
                    d="M0,0 L6,3 L0,6 z"
                    fill={m.color ?? "var(--color-accent-primary)"}
                />
            </marker>
        {/each}
    </defs>
    {#each canvas.edges as edge (edge.id)}
        {@const a = byId.get(edge.fromNode)}
        {@const b = byId.get(edge.toNode)}
        {#if a && b}
            {@const g = edgeGeometry(a, b, edge.fromSide, edge.toSide)}
            {@const stroke = colorToCss(edge.color)}
            {@const marker = `url(#${markerId(stroke, edgeWidth(edge))})`}
            <path
                d={g.d}
                class="edge-hit"
                fill="none"
                role="button"
                tabindex="-1"
                aria-label={$t("canvas.connection")}
                onclick={() => onEdgeSelect?.(edge.id)}
                ondblclick={() => onEdgeLabel?.(edge.id)}
                oncontextmenu={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    onEdgeContextMenu?.(edge.id, e.clientX, e.clientY);
                }}
                onkeydown={(e) => {
                    if (e.key === "Enter" || e.key === " ")
                        onEdgeSelect?.(edge.id);
                    if (e.key === "F2") onEdgeLabel?.(edge.id);
                }}
            />
            {#if edge.id === selectedEdgeId}
                <!-- A halo rather than a thicker stroke: thick arrows are
                     already wider than any "selected" width would be. -->
                <path
                    d={g.d}
                    class="edge-halo"
                    fill="none"
                    style="stroke-width:{edgeStrokePx(edge) + 6}px"
                />
            {/if}
            <path
                d={g.d}
                class="edge"
                style={strokeStyle(edge, stroke)}
                fill="none"
                marker-start={hasStartHead(edge) ? marker : undefined}
                marker-end={hasEndHead(edge) ? marker : undefined}
            />
            {#if edge.label && edge.id !== hiddenLabelId}
                <text class="edge-label" x={g.labelX} y={g.labelY}
                    >{edge.label}</text
                >
            {/if}
        {/if}
    {/each}
</svg>

<style>
    .edge-layer {
        position: absolute;
        top: 0;
        left: 0;
        /* Not 100%: the world box is 0x0, and Chromium (WebView2 on Windows)
           draws nothing in an <svg> with a zero dimension, overflow or not.
           Every edge lives in the overflow either way. */
        width: 1px;
        height: 1px;
        overflow: visible;
        pointer-events: none;
    }
    .edge {
        stroke: var(--color-accent-primary);
        vector-effect: non-scaling-stroke;
    }
    .edge-halo {
        stroke: var(--color-accent-primary);
        stroke-opacity: 0.35;
        stroke-linecap: round;
        vector-effect: non-scaling-stroke;
    }
    .edge-hit {
        stroke: transparent;
        stroke-width: 14;
        pointer-events: stroke;
        cursor: pointer;
        /* Clicking focuses it, and Chromium rings its whole bounding box.
           Selection already shows on the edge itself, and tabindex="-1"
           keeps it out of keyboard focus, so the ring has nothing to add. */
        outline: none;
    }
    .edge-label {
        fill: var(--color-text-primary);
        font-size: 12px;
        text-anchor: middle;
        paint-order: stroke;
        stroke: var(--color-background-primary);
        stroke-width: 3px;
    }
</style>
