/**
 * Pure, immutable transforms over CanvasData. Every function returns a new
 * CanvasData and never mutates its input — this is what makes undo/redo
 * snapshotting and unit testing trivial. A patch that changes nothing hands
 * back the input itself, which tells the view there's nothing to undo.
 */
import type { CanvasData, CanvasNodeData, CanvasEdge } from "./canvasModels";

export function addNode(data: CanvasData, node: CanvasNodeData): CanvasData {
    return { ...data, nodes: [...data.nodes, node] };
}

/** Whether applying `patch` would change how `obj` is saved. Compared as
 *  JSON, so `undefined` matches a missing key and nested objects (an edge's
 *  `styleAttributes`) compare by content. */
function changes<T extends object>(obj: T, patch: Partial<T>): boolean {
    return (Object.keys(patch) as (keyof T)[]).some(
        (k) => JSON.stringify(patch[k]) !== JSON.stringify(obj[k]),
    );
}

export function patchNode(
    data: CanvasData,
    id: string,
    patch: Partial<CanvasNodeData>,
): CanvasData {
    const node = data.nodes.find((n) => n.id === id);
    if (!node || !changes<CanvasNodeData>(node, patch)) return data;
    return {
        ...data,
        nodes: data.nodes.map((n) =>
            n.id === id ? ({ ...n, ...patch } as CanvasNodeData) : n,
        ),
    };
}

export function moveNodes(
    data: CanvasData,
    ids: string[],
    dx: number,
    dy: number,
): CanvasData {
    const set = new Set(ids);
    return {
        ...data,
        nodes: data.nodes.map((n) =>
            set.has(n.id) ? { ...n, x: n.x + dx, y: n.y + dy } : n,
        ),
    };
}

export function removeNodes(data: CanvasData, ids: string[]): CanvasData {
    const set = new Set(ids);
    return {
        ...data,
        nodes: data.nodes.filter((n) => !set.has(n.id)),
        edges: data.edges.filter(
            (e) => !set.has(e.fromNode) && !set.has(e.toNode),
        ),
    };
}

export function addEdge(data: CanvasData, edge: CanvasEdge): CanvasData {
    return { ...data, edges: [...data.edges, edge] };
}

/** The edge joining nodes `a` and `b`, either way round, if there is one. */
export function edgeBetween(
    data: CanvasData,
    a: string,
    b: string,
): CanvasEdge | undefined {
    return data.edges.find(
        (e) =>
            (e.fromNode === a && e.toNode === b) ||
            (e.fromNode === b && e.toNode === a),
    );
}

export function patchEdge(
    data: CanvasData,
    id: string,
    patch: Partial<CanvasEdge>,
): CanvasData {
    const edge = data.edges.find((e) => e.id === id);
    if (!edge || !changes(edge, patch)) return data;
    return {
        ...data,
        edges: data.edges.map((e) => (e.id === id ? { ...e, ...patch } : e)),
    };
}

export function removeEdges(data: CanvasData, ids: string[]): CanvasData {
    const set = new Set(ids);
    return { ...data, edges: data.edges.filter((e) => !set.has(e.id)) };
}
