<script lang="ts">
    import type { CanvasFileNode } from "$lib/canvasModels";
    import { toAbsolutePath } from "$lib/canvasModels";
    import { vaultPath, imageVersions, imageVersion } from "$lib/worldStore";
    import { getImageSource, buildPageView } from "$lib/commands";
    import { navigateToPage } from "$lib/actions";
    import { isImageFile, fileStemString } from "$lib/utils";
    import { hasInfoboxContent, type InfoboxFrontmatter } from "$lib/infobox";
    import { whenImagesSettled } from "$lib/domActions";
    import { tick } from "svelte";
    import PagePreviewContent from "$lib/components/ui/PagePreviewContent.svelte";
    import { log } from "$lib/logger";
    import { t } from "$lib/i18n";

    let { node, onContentReady } = $props<{
        node: CanvasFileNode;
        /** Fired once a page preview has rendered, images included, so the
         *  node can measure it. Not fired for image cards. */
        onContentReady?: () => void;
    }>();

    const abs = $derived(toAbsolutePath(node.file, $vaultPath ?? ""));
    const isImage = $derived(isImageFile(node.file));
    // Moves when this image is edited on disk (and only this one).
    const version = $derived(imageVersion($imageVersions, abs));

    let imageUrl = $state("");
    let infobox = $state<InfoboxFrontmatter | null>(null);
    let fallbackHtml = $state("");
    let missing = $state(false);
    let bodyEl = $state<HTMLDivElement | null>(null);
    const title = $derived(fileStemString(abs));

    $effect(() => {
        if (!isImage || !abs) return;
        // An edited image gets a new URL; fetch it so the card shows the edit.
        void version;
        let cancelled = false;
        getImageSource(abs)
            .then((u) => !cancelled && (imageUrl = u))
            .catch((e) =>
                log.error("canvas image load failed", e, "CanvasFileCard"),
            );
        return () => (cancelled = true);
    });

    $effect(() => {
        if (isImage || !abs) return;
        let cancelled = false;
        buildPageView(abs)
            .then((d) => {
                if (cancelled) return;
                const frontmatter = d.rendered_page?.processed_frontmatter;
                if (hasInfoboxContent(frontmatter)) {
                    // Tags are hidden to keep the card compact (same as LinkPreview).
                    infobox = { ...frontmatter, tags: [] };
                    fallbackHtml = "";
                } else {
                    infobox = null;
                    fallbackHtml = (
                        d.rendered_page?.html_before_toc ?? ""
                    ).trim();
                }
                missing = false;
            })
            .catch(() => {
                if (cancelled) return;
                // Most often the page was renamed or deleted after it was
                // placed on the canvas.
                infobox = null;
                fallbackHtml = "";
                missing = true;
            })
            .then(async () => {
                if (cancelled) return;
                await tick();
                if (bodyEl) await whenImagesSettled(bodyEl);
                if (!cancelled) onContentReady?.();
            });
        return () => (cancelled = true);
    });
</script>

{#if isImage}
    <div class="image-card">
        {#if imageUrl}
            <img src={imageUrl} alt={title} draggable="false" />
        {/if}
    </div>
{:else}
    <div class="note-card">
        <!-- The header acts as a drag handle: pointer events bubble up to the
             node's drag logic. Only the open button swallows them. -->
        <div class="note-header">
            <span class="page-icon">📄</span>
            <span class="note-title">{title}</span>
            <button
                class="open-btn"
                onpointerdown={(e) => e.stopPropagation()}
                onclick={() => navigateToPage({ title, path: abs })}
                title={$t("canvas.openPage")}>↗ {$t("canvas.open")}</button
            >
        </div>
        <div class="note-body card-scroll" bind:this={bodyEl}>
            {#if missing}
                <p class="missing">{$t("canvas.pageMissing")}</p>
            {:else}
                <PagePreviewContent
                    {infobox}
                    {fallbackHtml}
                    fallbackTitle={title}
                />
            {/if}
        </div>
    </div>
{/if}

<style>
    .image-card {
        width: 100%;
        height: 100%;
        display: flex;
    }
    .image-card img {
        width: 100%;
        height: 100%;
        object-fit: contain;
        user-select: none;
    }
    .note-card {
        width: 100%;
        height: 100%;
        display: flex;
        flex-direction: column;
        font-size: 12px;
        color: var(--color-text-primary);
    }
    .note-header {
        display: flex;
        align-items: center;
        gap: 6px;
        padding: 7px 9px;
        border-bottom: 1px solid var(--color-border-primary);
        background: var(--color-background-tertiary);
        user-select: none;
    }
    .note-title {
        font-weight: 600;
    }
    .open-btn {
        margin-left: auto;
        border: none;
        background: transparent;
        color: var(--color-accent-primary);
        cursor: pointer;
        font-size: 11px;
    }
    /* `auto` basis, not `flex: 1`'s 0%: the node measures its natural height
       by setting its own height to auto, and the body must then report its
       content height rather than collapse. `overflow: hidden`, not `auto`: a
       native scroller blurs the card when zoomed (see CanvasNode's onWheel,
       which scrolls it instead). */
    .note-body {
        flex: 1 1 auto;
        min-height: 0;
        overflow: hidden;
    }
    /* The carousel's caption tabs scroll sideways when they overflow — the
       same blur, and in a card they have ellipsis to fall back on. Both axes:
       while x isn't `visible`, CSS computes an untouched `overflow-y: visible`
       as `auto`, so hiding x alone leaves a strip whose tabs are a fraction
       of a pixel too tall still a (vertical) scroller. */
    .note-body :global(.carousel-tabs) {
        overflow: hidden;
    }
    .missing {
        margin: 0;
        padding: 8px 10px;
        color: var(--color-text-secondary);
        font-style: italic;
    }
</style>
