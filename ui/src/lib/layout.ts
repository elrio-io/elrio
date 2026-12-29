// Lays out a graph of steps in layers, top to bottom (ARCHITECTURE.md §15):
// each node goes one layer below the deepest thing it reads, an edge that
// skips layers gets a waypoint in each, and a few sweeps order every layer
// by its neighbours to keep edges from crossing. Our own code, so the page
// needs no layout library.

export interface Box {
  id: string;
  width: number;
}

export interface Placed {
  x: number;
  y: number;
  width: number;
  layer: number;
}

export interface Laid {
  nodes: Map<string, Placed>;
  /** Each edge's points, from the bottom of its source to the top of its target. */
  edges: { from: string; to: string; points: [number, number][] }[];
  width: number;
  height: number;
}

export const NODE_HEIGHT = 48;
const LAYER_GAP = 72;
const NODE_GAP = 28;
const MARGIN = 16;
const SWEEPS = 12;

/** A waypoint's id: never a node's, which always has a dot. */
const waypoint = (i: number, layer: number) => `~${i}~${layer}`;

export function layout(boxes: Box[], links: { from: string; to: string }[]): Laid {
  const width = new Map(boxes.map((b) => [b.id, b.width]));
  const known = links.filter((l) => width.has(l.from) && width.has(l.to) && l.from !== l.to);

  // Layers: the longest path from anything that reads nothing.
  const preds = new Map<string, string[]>(boxes.map((b) => [b.id, []]));
  for (const l of known) preds.get(l.to)!.push(l.from);
  const layer = new Map<string, number>();
  const visiting = new Set<string>();
  const depth = (id: string): number => {
    const got = layer.get(id);
    if (got !== undefined) return got;
    // A cycle cannot be resolved; draw its node at the top rather than hang.
    if (visiting.has(id)) return 0;
    visiting.add(id);
    const d = Math.max(-1, ...preds.get(id)!.map(depth)) + 1;
    visiting.delete(id);
    layer.set(id, d);
    return d;
  };
  for (const b of boxes) depth(b.id);

  // Chains of short links, with a waypoint in every layer an edge skips.
  const rows: string[][] = [];
  const put = (id: string, l: number) => (rows[l] ??= []).push(id);
  for (const b of boxes) put(b.id, layer.get(b.id)!);
  const up = new Map<string, string[]>();
  const down = new Map<string, string[]>();
  const link = (a: string, b: string) => {
    (down.get(a) ?? down.set(a, []).get(a)!).push(b);
    (up.get(b) ?? up.set(b, []).get(b)!).push(a);
  };
  const chains = known.map((l, i) => {
    const chain = [l.from];
    const [a, b] = [layer.get(l.from)!, layer.get(l.to)!];
    for (let k = a + 1; k < b; k++) {
      const w = waypoint(i, k);
      width.set(w, 0);
      put(w, k);
      chain.push(w);
    }
    chain.push(l.to);
    for (let k = 1; k < chain.length; k++) link(chain[k - 1]!, chain[k]!);
    return chain;
  });

  // Order each layer by where its neighbours sit, keeping the best order.
  const index = new Map<string, number>();
  const reindex = () => rows.forEach((r) => r.forEach((id, i) => index.set(id, i)));
  const crossings = () => {
    let n = 0;
    for (let l = 0; l + 1 < rows.length; l++) {
      const pairs = rows[l]!.flatMap((a) => (down.get(a) ?? []).map((b) => [index.get(a)!, index.get(b)!] as const));
      for (let i = 0; i < pairs.length; i++)
        for (let j = i + 1; j < pairs.length; j++) {
          const [p, q] = [pairs[i]!, pairs[j]!];
          if ((p[0] - q[0]) * (p[1] - q[1]) < 0) n++;
        }
    }
    return n;
  };
  reindex();
  let best = rows.map((r) => [...r]);
  let fewest = crossings();
  for (let s = 0; s < SWEEPS && fewest > 0; s++) {
    const downward = s % 2 === 0;
    const order = downward ? rows.keys() : [...rows.keys()].reverse();
    for (const l of order) {
      const near = downward ? up : down;
      const centre = new Map<string, number>();
      for (const id of rows[l]!) {
        const ns = near.get(id) ?? [];
        centre.set(id, ns.length ? ns.reduce((t, n) => t + index.get(n)!, 0) / ns.length : index.get(id)!);
      }
      rows[l]!.sort((a, b) => centre.get(a)! - centre.get(b)!);
      rows[l]!.forEach((id, i) => index.set(id, i));
    }
    const n = crossings();
    if (n < fewest) {
      fewest = n;
      best = rows.map((r) => [...r]);
    }
  }
  best.forEach((r, l) => (rows[l] = r));
  reindex();

  // Across: each layer centred, then nudged towards its neighbours.
  const x = new Map<string, number>();
  const gap = (id: string) => (width.get(id)! > 0 ? NODE_GAP : NODE_GAP / 2);
  const span = (r: string[]) => r.reduce((t, id) => t + width.get(id)! + gap(id), -NODE_GAP);
  const widest = Math.max(0, ...rows.map(span));
  for (const r of rows) {
    let at = (widest - span(r)) / 2;
    for (const id of r) {
      x.set(id, at + width.get(id)! / 2);
      at += width.get(id)! + gap(id);
    }
  }
  const settle = (r: string[], near: Map<string, string[]>) => {
    const want = r.map((id) => {
      const ns = near.get(id) ?? [];
      return ns.length ? ns.reduce((t, n) => t + x.get(n)!, 0) / ns.length : x.get(id)!;
    });
    // Keep the order and the gaps: push right, then pull back left.
    for (let i = 0; i < r.length; i++) {
      const min = i ? x.get(r[i - 1]!)! + (width.get(r[i - 1]!)! + width.get(r[i]!)!) / 2 + gap(r[i]!) : -Infinity;
      x.set(r[i]!, Math.max(want[i]!, min));
    }
    for (let i = r.length - 2; i >= 0; i--) {
      const max = x.get(r[i + 1]!)! - (width.get(r[i + 1]!)! + width.get(r[i]!)!) / 2 - gap(r[i]!);
      x.set(r[i]!, Math.min(x.get(r[i]!)!, max));
    }
  };
  for (let s = 0; s < 4; s++) {
    for (let l = 1; l < rows.length; l++) settle(rows[l]!, up);
    for (let l = rows.length - 2; l >= 0; l--) settle(rows[l]!, down);
  }
  const left = Math.min(...[...x].map(([id, v]) => v - width.get(id)! / 2));
  const right = Math.max(...[...x].map(([id, v]) => v + width.get(id)! / 2));
  const shift = MARGIN - (Number.isFinite(left) ? left : 0);
  const y = (l: number) => MARGIN + l * (NODE_HEIGHT + LAYER_GAP);

  const nodes = new Map<string, Placed>();
  for (const b of boxes) {
    const l = layer.get(b.id)!;
    nodes.set(b.id, { x: x.get(b.id)! + shift, y: y(l), width: b.width, layer: l });
  }
  const edges = known.map((l, i) => {
    const chain = chains[i]!;
    const points: [number, number][] = chain.map((id, k) => {
      const px = x.get(id)! + shift;
      const py = y(layer.get(id) ?? Number(id.split("~")[2]));
      if (k === 0) return [px, py + NODE_HEIGHT];
      if (k === chain.length - 1) return [px, py];
      return [px, py + NODE_HEIGHT / 2];
    });
    return { from: l.from, to: l.to, points };
  });
  return {
    nodes,
    edges,
    width: (Number.isFinite(right - left) ? right - left : 0) + 2 * MARGIN,
    height: y(Math.max(0, rows.length - 1)) + NODE_HEIGHT + MARGIN,
  };
}

/** A smooth path through `points`, leaving and arriving vertically. */
export function curve(points: [number, number][]): string {
  let d = `M${points[0]![0]},${points[0]![1]}`;
  for (let i = 1; i < points.length; i++) {
    const [ax, ay] = points[i - 1]!;
    const [bx, by] = points[i]!;
    const mid = (ay + by) / 2;
    d += ` C${ax},${mid} ${bx},${mid} ${bx},${by}`;
  }
  return d;
}
