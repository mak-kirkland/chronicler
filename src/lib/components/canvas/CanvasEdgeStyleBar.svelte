<script lang="ts">
    import type { CanvasEdge } from "$lib/canvasModels";
    import { PRESET_COLORS } from "$lib/canvasColors";
    import {
        EDGE_WIDTH_PX,
        edgeWidth,
        edgeLine,
        edgeHeads,
        widthPatch,
        linePatch,
        headsPatch,
        type EdgeWidth,
        type EdgeLine,
        type EdgeHeads,
    } from "$lib/canvasEdgeStyle";
    import { placePopover } from "$lib/canvasViewport";
    import { t } from "$lib/i18n";

    let { edge, x, y, bounds, onPatch, onLabel, onClose } = $props<{
        edge: CanvasEdge;
        /** Point the bar sits above, in container px. */
        x: number;
        y: number;
        /** Container size, to keep the bar inside it. */
        bounds: { width: number; height: number };
        /** Builds the patch from the arrow as it is when the change applies. */
        onPatch: (makePatch: (e: CanvasEdge) => Partial<CanvasEdge>) => void;
        onLabel: () => void;
        onClose: () => void;
    }>();

    let barEl = $state<HTMLDivElement | null>(null);
    let barWidth = $state(0);
    let barHeight = $state(0);
    const pos = $derived(
        placePopover({ x, y }, { width: barWidth, height: barHeight }, bounds),
    );

    // Any press outside the bar, or Escape, closes it — as for the card
    // color palette.
    $effect(() => {
        const onDown = (e: PointerEvent) => {
            if (!barEl?.contains(e.target as Node)) onClose();
        };
        const onKey = (e: KeyboardEvent) => {
            if (e.key === "Escape") onClose();
        };
        window.addEventListener("pointerdown", onDown, true);
        window.addEventListener("keydown", onKey, true);
        return () => {
            window.removeEventListener("pointerdown", onDown, true);
            window.removeEventListener("keydown", onKey, true);
        };
    });

    const widths: [EdgeWidth, string][] = [
        ["thin", "canvas.arrowThin"],
        ["normal", "canvas.arrowNormal"],
        ["thick", "canvas.arrowThick"],
    ];
    const lines: [EdgeLine, string, string | undefined][] = [
        ["solid", "canvas.arrowSolid", undefined],
        ["dashed", "canvas.arrowDashed", "5 3"],
        ["dotted", "canvas.arrowDotted", "0 4"],
    ];
    const heads: [EdgeHeads, string][] = [
        ["one", "canvas.arrowOneWay"],
        ["both", "canvas.arrowBothWays"],
        ["none", "canvas.arrowNoHeads"],
    ];
</script>

<!-- `group`s of plain buttons, not a menu/toolbar role: there's no arrow-key
     navigation to promise. -->
<div
    bind:this={barEl}
    bind:offsetWidth={barWidth}
    bind:offsetHeight={barHeight}
    class="edge-style-bar"
    class:measured={barWidth > 0}
    style="left:{pos.x}px;top:{pos.y}px"
    role="group"
    aria-label={$t("canvas.arrowStyle")}
    onpointerdown={(e) => e.stopPropagation()}
    ondblclick={(e) => e.stopPropagation()}
>
    <div class="group" role="group" aria-label={$t("canvas.arrowColor")}>
        <button
            class="swatch default"
            aria-pressed={!edge.color}
            title={$t("canvas.arrowDefaultColor")}
            aria-label={$t("canvas.arrowDefaultColor")}
            onclick={() => onPatch(() => ({ color: undefined }))}
        ></button>
        {#each Object.entries(PRESET_COLORS) as [id, css]}
            <button
                class="swatch"
                style="background:{css}"
                aria-pressed={edge.color === id}
                aria-label={$t("canvas.selectColor", { name: id })}
                onclick={() => onPatch(() => ({ color: id }))}
            ></button>
        {/each}
    </div>
    <div class="group" role="group" aria-label={$t("canvas.arrowThickness")}>
        {#each widths as [w, key]}
            <button
                class="option"
                aria-pressed={edgeWidth(edge) === w}
                title={$t(key)}
                aria-label={$t(key)}
                onclick={() => onPatch((e: CanvasEdge) => widthPatch(e, w))}
            >
                <svg width="20" height="14" aria-hidden="true">
                    <line
                        x1="2"
                        y1="7"
                        x2="18"
                        y2="7"
                        stroke="currentColor"
                        stroke-width={EDGE_WIDTH_PX[w]}
                    />
                </svg>
            </button>
        {/each}
    </div>
    <div class="group" role="group" aria-label={$t("canvas.arrowLine")}>
        {#each lines as [l, key, dash]}
            <button
                class="option"
                aria-pressed={edgeLine(edge) === l}
                title={$t(key)}
                aria-label={$t(key)}
                onclick={() => onPatch((e: CanvasEdge) => linePatch(e, l))}
            >
                <svg width="20" height="14" aria-hidden="true">
                    <line
                        x1="2"
                        y1="7"
                        x2="18"
                        y2="7"
                        stroke="currentColor"
                        stroke-width="2"
                        stroke-dasharray={dash}
                        stroke-linecap={l === "dotted" ? "round" : "butt"}
                    />
                </svg>
            </button>
        {/each}
    </div>
    <div class="group" role="group" aria-label={$t("canvas.arrowHeads")}>
        {#each heads as [h, key]}
            <button
                class="option"
                aria-pressed={edgeHeads(edge) === h}
                title={$t(key)}
                aria-label={$t(key)}
                onclick={() => onPatch(() => headsPatch(h))}
            >
                <svg
                    width="20"
                    height="14"
                    aria-hidden="true"
                    fill="currentColor"
                >
                    <line
                        x1="3"
                        y1="7"
                        x2="17"
                        y2="7"
                        stroke="currentColor"
                        stroke-width="1.6"
                    />
                    {#if h !== "none"}
                        <path d="M19,7 L13,3.5 L13,10.5 z" />
                    {/if}
                    {#if h === "both"}
                        <path d="M1,7 L7,3.5 L7,10.5 z" />
                    {/if}
                </svg>
            </button>
        {/each}
    </div>
    <div class="group">
        <button class="label-btn" onclick={onLabel}>
            {$t("canvas.arrowLabel")}
        </button>
    </div>
</div>

<style>
    .edge-style-bar {
        position: absolute;
        z-index: 5;
        display: flex;
        align-items: center;
        gap: 4px;
        padding: 4px;
        background: var(--color-background-tertiary);
        border: 1px solid var(--color-border-primary);
        border-radius: 8px;
        box-shadow: 0 2px 8px rgba(0, 0, 0, 0.12);
        white-space: nowrap;
        /* Hidden for the one frame before its size is known, so it doesn't
           flash at the wrong spot. */
        visibility: hidden;
    }
    .edge-style-bar.measured {
        visibility: visible;
    }
    .group {
        display: flex;
        align-items: center;
        gap: 3px;
    }
    .group + .group {
        border-left: 1px solid var(--color-border-primary);
        padding-left: 4px;
    }
    button {
        cursor: pointer;
        padding: 0;
        border-radius: 4px;
    }
    .swatch {
        width: 18px;
        height: 18px;
        border: 1px solid var(--color-border-primary);
    }
    .swatch.default {
        background: var(--color-accent-primary);
    }
    .swatch[aria-pressed="true"] {
        box-shadow:
            0 0 0 1.5px var(--color-background-tertiary),
            0 0 0 3px var(--color-text-primary);
    }
    .option {
        display: flex;
        align-items: center;
        justify-content: center;
        width: 26px;
        height: 22px;
        background: transparent;
        border: 1px solid transparent;
        color: var(--color-text-secondary);
    }
    .option:hover,
    .label-btn:hover {
        background: var(--color-background-secondary);
    }
    .option[aria-pressed="true"] {
        color: var(--color-text-primary);
        background: color-mix(
            in srgb,
            var(--color-accent-primary) 18%,
            transparent
        );
        border-color: var(--color-accent-primary);
    }
    .label-btn {
        height: 22px;
        padding: 0 8px;
        background: transparent;
        border: 1px solid var(--color-border-primary);
        color: var(--color-text-primary);
        font-size: 12px;
    }
</style>
