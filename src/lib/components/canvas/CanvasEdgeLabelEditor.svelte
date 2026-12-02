<script lang="ts">
    import { t } from "$lib/i18n";

    let { initial, x, y, onCommit, onCancel } = $props<{
        initial: string;
        /** Centre of the field, in container px. */
        x: number;
        y: number;
        onCommit: (text: string) => void;
        onCancel: () => void;
    }>();

    // Seeded once from the label; from then on it's the user's text.
    // svelte-ignore state_referenced_locally
    let value = $state(initial);
    let inputEl = $state<HTMLInputElement | null>(null);
    // Enter, Escape and the blur that follows them would each finish the
    // edit; only the first one counts.
    let done = false;

    $effect(() => {
        inputEl?.focus({ preventScroll: true });
        inputEl?.select();
    });

    function finish(commit: boolean) {
        if (done) return;
        done = true;
        if (commit) onCommit(value);
        else onCancel();
    }
</script>

<input
    bind:this={inputEl}
    bind:value
    class="edge-label-editor"
    style="left:{x}px;top:{y}px"
    size={Math.max(10, value.length + 2)}
    placeholder={$t("canvas.arrowLabelPlaceholder")}
    aria-label={$t("canvas.arrowLabel")}
    onkeydown={(e) => {
        // Enter and Escape that confirm or cancel an IME composition (CJK
        // input) belong to it; WebKit reports the confirming Enter after the
        // composition ends, flagged only by keyCode 229.
        if (e.isComposing || e.keyCode === 229) return;
        if (e.key === "Enter") {
            e.preventDefault();
            finish(true);
        } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            finish(false);
        }
    }}
    onblur={() => finish(true)}
    onpointerdown={(e) => e.stopPropagation()}
    ondblclick={(e) => e.stopPropagation()}
/>

<style>
    .edge-label-editor {
        position: absolute;
        z-index: 5;
        transform: translate(-50%, -50%);
        padding: 3px 6px;
        font: inherit;
        font-size: 13px;
        text-align: center;
        color: var(--color-text-primary);
        background: var(--color-background-primary);
        border: 1px solid var(--color-accent-primary);
        border-radius: 6px;
        box-shadow: 0 2px 8px rgba(0, 0, 0, 0.12);
        outline: none;
    }
</style>
