<script lang="ts">
    import type { RenderedPage } from "$lib/bindings";
    import Infobox from "$lib/components/infobox/Infobox.svelte";
    import LinkPreview from "$lib/components/ui/LinkPreview.svelte"; // Import the new component
    import MapPreview from "$lib/components/map/MapPreview.svelte";
    import { areFooterTagsVisible } from "$lib/settingsStore";
    import {
        tablesort,
        hydrateCarousels,
        enhanceGalleries,
        renderMath,
    } from "$lib/domActions";
    import { navigateToTag } from "$lib/actions";
    import { t } from "$lib/i18n";
    import { hasInfoboxContent, type InfoboxFrontmatter } from "$lib/infobox";

    let {
        renderedData,
        infoboxData = null,
        mode = "unified",
        onInfoboxEdit,
        fallbackTitle = "",
    } = $props<{
        renderedData: RenderedPage | null;
        infoboxData?: InfoboxFrontmatter | null;
        mode?: "split" | "unified";
        onInfoboxEdit?: () => void;
        fallbackTitle?: string;
    }>();

    // --- Infobox Visibility Logic ---
    const showInfobox = $derived(hasInfoboxContent(infoboxData));

    // --- Footer Tag Logic ---
    // Only show footer tags if there ARE tags, and either the global setting says so
    // OR the sidebar infobox is hidden.
    const showFooterTags = $derived(
        infoboxData?.tags &&
            Array.isArray(infoboxData.tags) &&
            infoboxData.tags.length > 0 &&
            ($areFooterTagsVisible || !showInfobox),
    );

    // --- Link Preview Logic ---
    let hoveredLinkEl = $state<HTMLElement | null>(null);
    let hoveredLinkPath = $state<string | null>(null);
    // Map links (`[[map:Name]]`) preview the map instead of a page.
    let hoveredMapLinkEl = $state<HTMLElement | null>(null);
    const hoveredMapLinkPath = $derived(
        hoveredMapLinkEl?.getAttribute("data-map-path") ?? null,
    );

    function handleMouseOver(event: MouseEvent) {
        const target = event.target as HTMLElement;

        // Map links also carry `internal-link`, so they're checked first.
        if (target.tagName === "A" && target.classList.contains("map-link")) {
            if (!target.classList.contains("broken")) {
                hoveredMapLinkEl = target;
            }
            return;
        }

        // We check for 'internal-link' class which identifies wikilinks.
        if (
            target.tagName === "A" &&
            target.classList.contains("internal-link")
        ) {
            const dataPath = target.getAttribute("data-path");
            const broken = target.classList.contains("broken");

            if (!broken) {
                hoveredLinkEl = target;
                hoveredLinkPath = dataPath;
            }
        }
    }

    function handleMouseOut(event: MouseEvent) {
        const target = event.target as HTMLElement;
        if (
            target.tagName === "A" &&
            target.classList.contains("internal-link")
        ) {
            hoveredLinkEl = null;
            hoveredLinkPath = null;
            hoveredMapLinkEl = null;
        }
    }
</script>

<!--
  The LinkPreview component manages its own visibility based on the props we pass it.
-->
<LinkPreview anchorEl={hoveredLinkEl} targetPath={hoveredLinkPath} />
<MapPreview anchorEl={hoveredMapLinkEl} targetPath={hoveredMapLinkPath} />

<!-- svelte-ignore a11y_no_noninteractive_element_interactions, a11y_no_noninteractive_tabindex, a11y_mouse_events_have_key_events -->
<div
    class="preview-container chronicler-content chronicler-note mode-{mode}"
    role="document"
    tabindex="0"
    onmouseover={handleMouseOver}
    onmouseout={handleMouseOut}
    use:tablesort={renderedData}
    use:hydrateCarousels={renderedData}
    use:enhanceGalleries={renderedData}
    use:renderMath={renderedData}
>
    {#if showInfobox}
        <!-- Always ahead of the article, whatever it opens with (title,
             paragraph, image): floated to the top right in a wide pane,
             stacked full width above everything in a narrow one or in split. -->
        <aside class="infobox-wrapper">
            <!-- Pass the edit handler down to the Infobox -->
            <Infobox
                data={infoboxData}
                onEdit={onInfoboxEdit}
                {fallbackTitle}
            />
        </aside>
    {/if}

    {#if renderedData}
        <div class="main-content-wrapper">
            <!--
                The two halves are rendered back to back. The split point used
                to host an inline table of contents, which interrupted the
                article mid-read; contents now live in the context rail beside
                it. The backend still splits the HTML, so the seam stays here
                for anything that wants to insert at the first heading.
            -->
            <div class="main-content">
                {@html renderedData.html_before_toc}
                {@html renderedData.html_after_toc}
            </div>

            {#if showFooterTags && infoboxData?.tags}
                <footer class="page-footer">
                    <span class="footer-label">{$t("preview.tagsLabel")}</span>
                    <div class="footer-tags">
                        {#each infoboxData.tags as tag}
                            <button
                                class="footer-tag-link"
                                onclick={() => navigateToTag(tag)}
                            >
                                {tag}
                            </button>
                            <span class="separator">|</span>
                        {/each}
                    </div>
                </footer>
            {/if}
        </div>
    {/if}
</div>

<style>
    /* Note: Most content styling has been moved to src/preview.css
       and scoped to the .chronicler-content class.
       This block now only handles high-level layout.
    */

    /* The preview pane's width is decoupled from the viewport (it's a flex
       child sitting next to the sidebar), so this layout must respond to its
       OWN width, not the viewport. Establish a query container; the infobox
       float width, the TOC width, and the stacking breakpoint below are all
       sized against it via cqi units / @container. */
    /* Deliberately uncapped and not centred. A max-width here plus auto margins
       left visible gutters down both sides of the page, and — because tables
       are `display: block; overflow-x: auto` — it squeezed a wide table sitting
       beside the floated infobox until it scroll-clipped mid-row. The prose
       measure is capped on the paragraphs themselves in preview.css, which
       shortens lines without narrowing the column everything else lives in. */
    .preview-container {
        container: preview-pane / inline-size;
    }

    /* --- Float-based Layout for Unified Mode --- */
    .preview-container.mode-unified .infobox-wrapper {
        float: right;
        width: 20rem;
        /* Space between the card and the text wrapping around it. */
        margin-left: 2.5rem;
        margin-bottom: 1.25rem;
    }

    /* --- Layout for Split Mode (Infobox on top) --- */
    .preview-container.mode-split .infobox-wrapper {
        width: 100%;
        margin-bottom: 2rem;
        clear: both; /* Forces elements to drop below the floated intro images */
    }

    /* --- Narrow pane --- */
    /* Below this the floated card leaves too little room for text to wrap
       beside it, so it unfloats to full width, staying above the article. */
    @container preview-pane (max-width: 799.98px) {
        .preview-container.mode-unified .infobox-wrapper {
            float: none;
            display: block;
            width: 100%;
            margin: 0 0 1.6rem;
        }
    }

    /* --- Footer Styles --- */
    .page-footer {
        margin-top: 3rem;
        padding-top: 1rem;
        border-top: 1px solid var(--color-border-primary);
        font-size: 0.9rem;
        color: var(--color-text-secondary);
        display: flex;
        gap: 0.5rem;
        align-items: baseline;
        clear: both; /* Ensure it sits below floated elements like the infobox */
    }
    .footer-label {
        font-weight: bold;
    }
    .footer-tags {
        display: flex;
        flex-wrap: wrap;
        gap: 0.5rem;
    }
    .footer-tag-link {
        background: none;
        border: none;
        padding: 0;
        color: var(--color-text-link);
        cursor: pointer;
        text-decoration: none;
    }
    .footer-tag-link:hover {
        text-decoration: underline;
        color: var(--color-text-primary);
    }
    .separator {
        color: var(--color-text-secondary);
        opacity: 0.5;
        user-select: none;
    }
    /* Hide the last separator */
    .footer-tags .separator:last-child {
        display: none;
    }
</style>
