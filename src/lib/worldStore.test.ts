import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { get } from "svelte/store";

type IndexListener = (event: {
    payload: {
        structure_changed: boolean;
        pages_changed: boolean;
        media_changed: boolean;
        changed_files?: string[];
    };
}) => void;

let emitIndexUpdated: IndexListener = () => {};

vi.mock("@tauri-apps/api/event", () => ({
    listen: vi.fn(async (_event: string, callback: IndexListener) => {
        emitIndexUpdated = callback;
        return () => {};
    }),
}));

vi.mock("./commands", () => ({
    getFileTree: vi.fn(),
    getAllTags: vi.fn(),
    getVaultPath: vi.fn(),
    getAllBrokenLinks: vi.fn(),
    getAllParseErrors: vi.fn(),
    getAllBrokenImages: vi.fn(),
}));

vi.mock("$lib/timelineStore", () => ({ handleExternalChanges: vi.fn() }));
vi.mock("$lib/canvasStore", () => ({ handleExternalChanges: vi.fn() }));
vi.mock("$lib/mapStore", () => ({ handleExternalChanges: vi.fn() }));

import {
    getFileTree,
    getAllTags,
    getVaultPath,
    getAllBrokenLinks,
    getAllParseErrors,
    getAllBrokenImages,
} from "./commands";
import { world, files, tags } from "./worldStore";
import { WORLD_UPDATE_DEBOUNCE_MS } from "./config";
import type { FileNode, TagMap } from "./bindings";

/** A response the test answers by hand, so it can choose the order. */
function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((r) => (resolve = r));
    return { promise, resolve };
}

const tree = (name: string): FileNode =>
    ({
        name,
        path: `/${name}`,
        file_type: "Directory",
        children: [],
    }) as FileNode;
const tagMap = (tag: string): TagMap => [[tag, []]];

/** Lets the debounce fire and the load it starts issue its commands. */
async function refresh(payload: {
    structure_changed?: boolean;
    pages_changed?: boolean;
}) {
    emitIndexUpdated({
        payload: {
            structure_changed: payload.structure_changed ?? false,
            pages_changed: payload.pages_changed ?? false,
            media_changed: false,
        },
    });
    await vi.advanceTimersByTimeAsync(WORLD_UPDATE_DEBOUNCE_MS);
}

/** Lets settled responses flow through Promise.all into the store. */
const settle = () => vi.advanceTimersByTimeAsync(0);

describe("worldStore refresh ordering", () => {
    beforeEach(async () => {
        vi.useFakeTimers();
        vi.mocked(getFileTree).mockReset().mockResolvedValue(tree("initial"));
        vi.mocked(getAllTags).mockReset().mockResolvedValue(tagMap("initial"));
        vi.mocked(getVaultPath).mockReset().mockResolvedValue("/vault");
        vi.mocked(getAllBrokenLinks).mockReset().mockResolvedValue([]);
        vi.mocked(getAllParseErrors).mockReset().mockResolvedValue([]);
        vi.mocked(getAllBrokenImages).mockReset().mockResolvedValue([]);
        await world.initialize();
    });

    afterEach(() => {
        world.destroy();
        vi.useRealTimers();
    });

    // Index reads answer off the main thread, so two refreshes that both wait
    // out the same index rebuild can come back in either order.
    it("keeps a newer refresh's tree when an older one answers last", async () => {
        const older = deferred<FileNode>();
        const newer = deferred<FileNode>();
        vi.mocked(getFileTree)
            .mockReturnValueOnce(older.promise)
            .mockReturnValueOnce(newer.promise);

        await refresh({ structure_changed: true });
        await refresh({ structure_changed: true });

        newer.resolve(tree("newer"));
        await settle();
        older.resolve(tree("older"));
        await settle();

        expect(get(files)?.name).toBe("newer");
    });

    it("still applies an older refresh's categories that no newer refresh fetched", async () => {
        const olderTree = deferred<FileNode>();
        const olderTags = deferred<TagMap>();
        vi.mocked(getFileTree).mockReturnValueOnce(olderTree.promise);
        vi.mocked(getAllTags)
            .mockReturnValueOnce(olderTags.promise)
            .mockResolvedValueOnce(tagMap("newer"));

        // The older refresh fetches the tree and the tags; the newer one only
        // the tags, so only the tags are superseded.
        await refresh({ structure_changed: true, pages_changed: true });
        await refresh({ pages_changed: true });
        await settle();

        olderTree.resolve(tree("older"));
        olderTags.resolve(tagMap("older"));
        await settle();

        expect(get(files)?.name).toBe("older");
        expect(get(tags)).toEqual(tagMap("newer"));
    });
});
