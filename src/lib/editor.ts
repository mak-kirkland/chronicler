import {
    Decoration,
    EditorView,
    ViewPlugin,
    WidgetType,
    type DecorationSet,
    type ViewUpdate,
} from "@codemirror/view";
import {
    StateField,
    type EditorState,
    type Extension,
    type Range,
} from "@codemirror/state";
import { startCompletion } from "@codemirror/autocomplete";

/**
 * A helper function to wrap selected text with a given prefix and suffix.
 * If the text is already wrapped, it unwraps it.
 * It preserves the selection, expanding it to include the markers when wrapping.
 * @param view The CodeMirror EditorView instance.
 * @param prefix The string to add before the selection (e.g., "**").
 * @param suffix The string to add after the selection (e.g., "**").
 */
function toggleBlock(
    view: EditorView,
    prefix: string,
    suffix: string = prefix,
) {
    const { from, to } = view.state.selection.main;
    const selection = view.state.sliceDoc(from, to);

    const isAlreadyWrapped =
        selection.startsWith(prefix) && selection.endsWith(suffix);

    // This special condition handles the ambiguity between bold `**` and italic `*`.
    // It prevents the function from unwrapping italics when it sees bold text.
    // Instead, it ensures the text gets wrapped with italics, nesting the formats.
    const isAddingItalicToBold =
        prefix === "*" &&
        selection.startsWith("**") &&
        !selection.startsWith("***") &&
        selection.endsWith("**") &&
        !selection.endsWith("***");

    if (isAlreadyWrapped && !isAddingItalicToBold) {
        // --- UNWRAP ---
        const unwrapped = selection.slice(
            prefix.length,
            selection.length - suffix.length,
        );
        // Calculate the selection range for the unwrapped text
        const newSelectionFrom = from;
        const newSelectionTo = to - prefix.length - suffix.length;
        view.dispatch({
            changes: { from, to, insert: unwrapped },
            // Select only the unwrapped text
            selection: { anchor: newSelectionFrom, head: newSelectionTo },
        });
    } else {
        // --- WRAP ---
        const wrapped = `${prefix}${selection}${suffix}`;
        // Check if the selection was empty (a collapsed cursor)
        if (from === to) {
            // Insert the markers and place the cursor in the middle
            view.dispatch({
                changes: { from, to, insert: wrapped },
                selection: { anchor: from + prefix.length },
            });
        } else {
            // Text was selected, so wrap it and select the whole new block
            const newSelectionFrom = from;
            const newSelectionTo = to + prefix.length + suffix.length;
            view.dispatch({
                changes: { from, to, insert: wrapped },
                // Select the entire wrapped text including markers
                selection: { anchor: newSelectionFrom, head: newSelectionTo },
            });
        }
    }
}

export function toggleBold(view: EditorView) {
    toggleBlock(view, "**");
}

export function toggleItalic(view: EditorView) {
    toggleBlock(view, "*");
}

export function toggleStrikethrough(view: EditorView) {
    toggleBlock(view, "~~");
}

export function addHeading(view: EditorView, level: number) {
    const { from } = view.state.selection.main;
    const line = view.state.doc.lineAt(from);
    const prefix = "#".repeat(level) + " ";

    // Check if the line already starts with a heading
    const existingHeading = line.text.match(/^#+\s/);
    if (existingHeading) {
        // Replace the existing heading
        view.dispatch({
            changes: {
                from: line.from,
                to: line.from + existingHeading[0].length,
                insert: prefix,
            },
            // Maintain cursor position relative to the start of the line content
            selection: {
                anchor: from - existingHeading[0].length + prefix.length,
            },
        });
    } else {
        // Add a new heading
        view.dispatch({
            changes: { from: line.from, insert: prefix },
            // Place cursor right after the newly inserted prefix
            selection: { anchor: line.from + prefix.length },
        });
    }
}

/**
 * Wraps the selection in `[[ ]]`, or opens an empty pair with the cursor
 * between the brackets. Autocomplete triggers on the same `[[` the user would
 * have typed, so the button and the keystroke end in the same place.
 */
export function insertWikilink(view: EditorView) {
    const { from, to } = view.state.selection.main;
    const selected = view.state.sliceDoc(from, to);
    view.dispatch({
        changes: { from, to, insert: `[[${selected}]]` },
        selection: { anchor: from + 2 + selected.length },
    });
    view.focus();
    startCompletion(view);
}

/**
 * Inserts an empty gallery container at the start of a new block, with the
 * cursor on the blank line inside it ready for the first `![[image]]`.
 */
export function insertGallery(view: EditorView) {
    const { from, to } = view.state.selection.main;
    const line = view.state.doc.lineAt(to);
    // Start on a line of its own: a gallery is a block, and opening one in the
    // middle of a paragraph would swallow the rest of that paragraph.
    const atLineStart = from === line.from;
    const prefix = atLineStart ? "" : "\n";
    const block = `${prefix}<div class="gallery">\n\n</div>\n`;
    view.dispatch({
        changes: { from, to, insert: block },
        selection: {
            anchor: from + prefix.length + '<div class="gallery">\n'.length,
        },
    });
    view.focus();
}

/**
 * Inserts an image wikilink `![[filename]]` at the cursor, replacing any
 * current selection, then refocuses the editor.
 */
export function insertImageRef(view: EditorView, filename: string) {
    const ref = `![[${filename}]]`;
    const { from, to } = view.state.selection.main;
    view.dispatch({
        changes: { from, to, insert: ref },
        selection: { anchor: from + ref.length },
    });
    view.focus();
}

// --- Frontmatter block ---------------------------------------------------
//
// The infobox is driven entirely by the YAML at the top of a page, but in the
// editor that YAML looked like any other text — the most structured thing on
// the page was also the most invisible. These decorations draw it as a bordered
// card with its own heading and a route into the visual editor, without
// changing a single character of the document.

/**
 * Frontmatter is a header, not a document. Capping the search keeps the
 * unterminated case — the window between typing `---` and typing its closing
 * fence — from walking the whole file on every keystroke.
 */
const MAX_FRONTMATTER_LINES = 200;

/**
 * Where the leading `---` … `---` block starts and ends, if there is one.
 *
 * Deliberately mirrors `extract_frontmatter` in `src-tauri/src/parser.rs`: the
 * opening fence must be exactly `---` at the very start of the document with no
 * leading whitespace, the closing fence is any line beginning with `---`, and
 * `...` is *not* a terminator. Drawing a card around text the backend doesn't
 * treat as frontmatter is worse than drawing no card at all — "Edit as form"
 * would then open the infobox editor against nothing.
 */
function frontmatterRange(
    state: EditorState,
): { from: number; to: number } | null {
    if (state.doc.lines < 2) return null;

    // CodeMirror keeps a trailing \r in the line text for CRLF documents; the
    // Rust side strips it too.
    const stripCr = (t: string) => (t.endsWith("\r") ? t.slice(0, -1) : t);

    const first = state.doc.line(1);
    if (stripCr(first.text) !== "---") return null;

    const lastLine = Math.min(state.doc.lines, MAX_FRONTMATTER_LINES);
    for (let i = 2; i <= lastLine; i++) {
        const line = state.doc.line(i);
        if (stripCr(line.text).startsWith("---")) {
            return { from: first.from, to: line.to };
        }
    }

    // An unterminated block is a document being typed, not a frontmatter block.
    return null;
}

/** The card's heading row: a label and a way out to the form editor. */
class FrontmatterHeaderWidget extends WidgetType {
    constructor(
        readonly label: string,
        readonly actionLabel: string,
        readonly onAction: () => void,
    ) {
        super();
    }

    eq(other: WidgetType): boolean {
        return (
            other instanceof FrontmatterHeaderWidget &&
            other.label === this.label &&
            other.actionLabel === this.actionLabel
        );
    }

    toDOM(): HTMLElement {
        const wrap = document.createElement("div");
        wrap.className = "cm-fm-header";

        const label = document.createElement("span");
        label.className = "eyebrow";
        label.textContent = this.label;

        const action = document.createElement("button");
        action.type = "button";
        action.className = "link-button cm-fm-action";
        action.textContent = this.actionLabel;
        // Without this the editor takes focus back on mousedown and the click
        // never lands on the button.
        action.addEventListener("mousedown", (e) => e.preventDefault());
        action.addEventListener("click", (e) => {
            e.preventDefault();
            this.onAction();
        });

        wrap.append(label, action);
        return wrap;
    }
}

/**
 * The gap between the card and the body text.
 *
 * A widget rather than a bottom margin on the last line: CodeMirror measures
 * line heights from their border boxes, so a margin is invisible to its height
 * map and every line-number below the card sat that far above its line.
 */
class FrontmatterGapWidget extends WidgetType {
    eq(other: WidgetType): boolean {
        return other instanceof FrontmatterGapWidget;
    }

    toDOM(): HTMLElement {
        const gap = document.createElement("div");
        gap.className = "cm-fm-gap";
        return gap;
    }
}

const frontmatterGap = Decoration.widget({
    widget: new FrontmatterGapWidget(),
    block: true,
    side: 1,
});

function buildFrontmatterDecorations(
    state: EditorState,
    header: FrontmatterHeaderWidget,
): DecorationSet {
    const range = frontmatterRange(state);
    if (!range) return Decoration.none;

    const decorations: Range<Decoration>[] = [];

    // side: -1 puts the heading above the opening `---` rather than below it.
    decorations.push(
        Decoration.widget({ widget: header, block: true, side: -1 }).range(
            range.from,
        ),
    );

    const firstLine = state.doc.lineAt(range.from).number;
    const lastLine = state.doc.lineAt(range.to).number;

    for (let i = firstLine; i <= lastLine; i++) {
        const line = state.doc.line(i);
        decorations.push(
            Decoration.line({
                // The last line closes the box: bottom border and radius.
                class: i === lastLine ? "cm-fm-line cm-fm-last" : "cm-fm-line",
            }).range(line.from),
        );
        if (i === lastLine) {
            decorations.push(frontmatterGap.range(line.to));
        }

        // Wikilinks are as meaningful in a frontmatter value as in the body,
        // and YAML highlighting alone renders them as ordinary string text.
        for (const match of line.text.matchAll(/\[\[[^\]\n]+\]\]/g)) {
            const from = line.from + (match.index ?? 0);
            decorations.push(
                Decoration.mark({ class: "cm-fm-wikilink" }).range(
                    from,
                    from + match[0].length,
                ),
            );
        }
    }

    return Decoration.set(decorations, true);
}

// The card's lines must keep CodeMirror's own horizontal line padding. When a
// selection wraps, CodeMirror draws every row after the first out to a left and
// right edge it takes from the padding of the first `.cm-line` in the DOM, and
// while the card is on screen that is a card line. Card padding there clipped
// about a character off both ends of every wrapped row selected in the body. So
// the card's inset (16px left, 14px right, as in the header) is in transparent
// borders on top of CodeMirror's 6px/2px, and its accent stripe and edge rules
// are backgrounds that reach under them.
const FM_SIDE_RULES =
    "linear-gradient(to right, var(--color-accent-primary) 3px, transparent 3px, " +
    "transparent calc(100% - 1px), var(--color-border-primary) calc(100% - 1px)) border-box";
const FM_BOTTOM_RULE =
    "linear-gradient(to top, var(--color-border-primary) 1px, transparent 1px) border-box";
const FM_FILL = "var(--color-overlay-subtle) border-box";

const frontmatterTheme = EditorView.baseTheme({
    ".cm-fm-header": {
        display: "flex",
        alignItems: "center",
        justifyContent: "space-between",
        gap: "12px",
        padding: "9px 13px 7px",
        background: "var(--color-overlay-subtle)",
        borderTop: "1px solid var(--color-border-primary)",
        borderRight: "1px solid var(--color-border-primary)",
        borderLeft: "3px solid var(--color-accent-primary)",
        borderRadius: "5px 5px 0 0",
    },
    ".cm-fm-action": {
        fontSize: "0.75rem",
    },
    ".cm-fm-line": {
        background: `${FM_SIDE_RULES}, ${FM_FILL}`,
        borderLeft: "10px solid transparent",
        borderRight: "12px solid transparent",
    },
    ".cm-fm-last": {
        background: `${FM_BOTTOM_RULE}, ${FM_SIDE_RULES}, ${FM_FILL}`,
        paddingBottom: "12px",
        borderRadius: "0 0 5px 5px",
    },
    ".cm-fm-gap": {
        height: "20px",
    },
    ".cm-fm-wikilink": {
        color: "var(--color-text-link)",
    },
});

export interface FrontmatterBlockOptions {
    /** Small-caps heading for the card, e.g. "Infobox fields". */
    label: string;
    /** Label for the link out to the visual editor. */
    actionLabel: string;
    /** Opens the visual infobox editor against the live document. */
    onEditAsForm: () => void;
}

/**
 * A CodeMirror extension that renders a page's leading YAML frontmatter as a
 * bordered infobox card.
 *
 * Purely decorative: the document text is untouched, so saving, undo, and
 * external edits behave exactly as they did before.
 */
export function frontmatterBlock(options: FrontmatterBlockOptions): Extension {
    const header = new FrontmatterHeaderWidget(
        options.label,
        options.actionLabel,
        options.onEditAsForm,
    );

    const field = StateField.define<DecorationSet>({
        create: (state) => buildFrontmatterDecorations(state, header),
        update: (decorations, tr) =>
            tr.docChanged
                ? buildFrontmatterDecorations(tr.state, header)
                : decorations,
        provide: (f) => EditorView.decorations.from(f),
    });

    return [field, frontmatterTheme];
}

// --- Wikilinks -----------------------------------------------------------
//
// `[[Target]]` is not CommonMark, so the markdown parser has nothing to say
// about it and the most Chronicler-specific thing in the document rendered as
// plain text. Worse, a link to a page that does not exist looked exactly like
// one that does — you found out by closing the editor.
//
// The decorations below colour both cases, matching what the preview does with
// the same link. Purely decorative: the document text is untouched.

/** `[[Target]]`, `[[Target|Alias]]`, `![[Image]]`, `[[Target#Section]]`. */
const WIKILINK = /(!?)\[\[([^\]\n]+)\]\]/g;

/**
 * The page or image a wikilink points at, with any alias, section anchor and
 * surrounding whitespace removed — i.e. the part that has to resolve.
 */
function wikilinkTarget(inner: string): string {
    return inner.split("|")[0].split("#")[0].trim();
}

const wikilinkMark = Decoration.mark({ class: "cm-wikilink" });
const brokenWikilinkMark = Decoration.mark({ class: "cm-wikilink-broken" });

function buildWikilinkDecorations(
    view: EditorView,
    exists: (target: string, isImage: boolean) => boolean,
): DecorationSet {
    const marks: Range<Decoration>[] = [];

    // Only the visible ranges: a long page is mostly off-screen, and the
    // regex would otherwise run over the whole document on every keystroke.
    for (const { from, to } of view.visibleRanges) {
        const text = view.state.sliceDoc(from, to);
        WIKILINK.lastIndex = 0;
        let match: RegExpExecArray | null;
        while ((match = WIKILINK.exec(text)) !== null) {
            const isImage = match[1] === "!";
            const target = wikilinkTarget(match[2]);
            const mark = exists(target, isImage)
                ? wikilinkMark
                : brokenWikilinkMark;
            marks.push(
                mark.range(
                    from + match.index,
                    from + match.index + match[0].length,
                ),
            );
        }
    }

    return Decoration.set(marks, true);
}

/**
 * Colours `[[wikilinks]]` in the editor, distinguishing links that resolve from
 * links that do not.
 *
 * @param exists Called with a link's target; returns whether it resolves.
 *               Kept as a callback so this module stays free of store imports
 *               and remains unit-testable.
 */
export function wikilinkHighlight(
    exists: (target: string, isImage: boolean) => boolean,
): Extension {
    return ViewPlugin.fromClass(
        class {
            decorations: DecorationSet;

            constructor(view: EditorView) {
                this.decorations = buildWikilinkDecorations(view, exists);
            }

            update(update: ViewUpdate) {
                // Viewport changes matter as much as edits here: scrolling
                // brings unscanned text into view.
                if (
                    update.docChanged ||
                    update.viewportChanged ||
                    update.selectionSet
                ) {
                    this.decorations = buildWikilinkDecorations(
                        update.view,
                        exists,
                    );
                }
            }
        },
        { decorations: (plugin) => plugin.decorations },
    );
}
