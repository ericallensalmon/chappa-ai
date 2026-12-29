// Left-to-right layered layout of an automation, computed in plain
// arithmetic (nothing here touches the DOM).
//
// Automations are tens of steps and every cycle is visible in the routing
// tables, so a small layered layout does the job without a dependency:
//   1. a depth-first walk from the entry points marks the edges that point
//      back to a step still being walked (loops: "fix → review");
//   2. the remaining edges form a DAG, layered by longest path, with Done and
//      Park in the last column;
//   3. an edge spanning several columns gets a waypoint in each column it
//      crosses, so it never runs through a step;
//   4. each column is ordered by the mean position of its neighbours, a
//      fixed number of sweeps, keeping the order with the fewest crossings;
//   5. nodes are stacked in their column with a minimum gap (no two boxes
//      overlap by construction) and pulled towards their predecessors;
//   6. loops are drawn as back curves: out to the gap right of their source,
//      down below every node, back left and up into the gap before their
//      target, so a loop never crosses a step either.
// Every choice breaks ties by the order the definition lists things, so the
// same bytes always give the same picture.
//
// Layout libraries were weighed against this. @dagrejs/dagre (MIT, kept up,
// about 1.4 MB unpacked with its graph library) turns loops into ordinary
// edges routed like any other rather than back curves; d3-dag (MIT, four
// dependencies) lays out acyclic graphs only, so loops would be removed and
// routed here anyway; elkjs is EPL-2.0 or GPL-3.0 and about 8 MB. The
// layout here is a few hundred lines with nothing to audit or update, and
// draws loops the way routing tables mean them.

import { isReserved, targetLabel, whenText, type Automation } from "./definition";

export type NodeKind = "entry" | "step" | "ask" | "end" | "missing" | "waypoint";

export interface GraphNode {
  id: string;
  kind: NodeKind;
  label: string;
  /** The step this node draws, or (for a Needs you node) the step that asks. */
  step: string | null;
}

export interface GraphEdge {
  id: string;
  from: string;
  to: string;
  /** The routing rows of the source step that lead here (empty for an
   *  entry point's edge). */
  rows: number[];
  /** The source step's name (null for an entry point's edge). */
  step: string | null;
  /** Index of the entry point, for an entry edge. */
  entry: number | null;
}

export interface Graph {
  nodes: GraphNode[];
  edges: GraphEdge[];
}

export interface Point {
  x: number;
  y: number;
}

export interface LayoutNode extends GraphNode {
  x: number;
  y: number;
  w: number;
  h: number;
  layer: number;
  order: number;
}

export interface LayoutEdge extends GraphEdge {
  back: boolean;
  /** The polyline the curve follows (start, waypoints or corners, end). */
  points: Point[];
  /** SVG path data. */
  path: string;
  label: string;
  labelAt: Point;
}

export interface Junction {
  step: string;
  x: number;
  y: number;
}

export interface Layout {
  nodes: LayoutNode[];
  edges: LayoutEdge[];
  junctions: Junction[];
  width: number;
  height: number;
}

export const STEP_W = 168;
export const STEP_H = 60;
export const SMALL_W = 112;
export const SMALL_H = 32;
const WAYPOINT_H = 10;
export const GAP_X = 84;
export const GAP_Y = 28;
/** How far right of a step its junction marker sits. */
export const JUNCTION_DX = 16;
/** Spacing of loop lanes below the diagram and in the column gaps. */
const LANE_DY = 16;
const LANE_DX = 6;
export const MARGIN = 24;
/** Sweeps of the ordering pass. */
const SWEEPS = 8;
/** Characters of a line's label. */
export const EDGE_LABEL_MAX = 22;

/** `text` cut to `max` characters with an ellipsis. */
export function truncate(text: string, max: number): string {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, Math.max(1, max - 1)).join("")}…` : text;
}

export const entryNodeId = (i: number): string => `entry:${i}`;
export const stepNodeId = (name: string): string => `step:${name}`;

/** The node a routing row from `step` to `target` lands on. A person gate is
 *  drawn beside the step that asks (one per asking step); Done and Park are
 *  shared; a step that does not exist gets a node that says so. */
export function targetNodeId(step: string, target: string, steps: ReadonlySet<string>): string {
  if (target === "needs-you") return `ask:${step}`;
  if (isReserved(target)) return `end:${target}`;
  return steps.has(target) ? stepNodeId(target) : `missing:${target}`;
}

/** The nodes and edges of an automation: entry points, steps, gates and
 *  ends; one edge per (step, target) carrying the rows that lead there. */
export function buildGraph(a: Automation): Graph {
  const names = new Set(a.steps.map((s) => s.name));
  const nodes: GraphNode[] = [];
  const seen = new Set<string>();
  const add = (n: GraphNode): void => {
    if (seen.has(n.id)) return;
    seen.add(n.id);
    nodes.push(n);
  };
  const edges: GraphEdge[] = [];
  a.entries.forEach((e) => {
    add({ id: entryNodeId(e.index), kind: "entry", label: e.on, step: null });
  });
  for (const s of a.steps) add({ id: stepNodeId(s.name), kind: "step", label: s.name, step: s.name });
  a.entries.forEach((e) => {
    const to = names.has(e.at) ? stepNodeId(e.at) : `missing:${e.at}`;
    if (!names.has(e.at)) add({ id: to, kind: "missing", label: e.at, step: null });
    edges.push({ id: `${entryNodeId(e.index)}>${to}`, from: entryNodeId(e.index), to, rows: [], step: null, entry: e.index });
  });
  for (const s of a.steps) {
    const byTarget = new Map<string, GraphEdge>();
    for (const r of s.rows) {
      const to = targetNodeId(s.name, r.target, names);
      if (to.startsWith("ask:")) add({ id: to, kind: "ask", label: targetLabel("needs-you"), step: s.name });
      else if (to.startsWith("end:")) add({ id: to, kind: "end", label: targetLabel(r.target), step: null });
      else if (to.startsWith("missing:")) add({ id: to, kind: "missing", label: r.target, step: null });
      const prev = byTarget.get(to);
      if (prev) {
        prev.rows.push(r.index);
      } else {
        const e: GraphEdge = { id: `${stepNodeId(s.name)}>${to}`, from: stepNodeId(s.name), to, rows: [r.index], step: s.name, entry: null };
        byTarget.set(to, e);
        edges.push(e);
      }
    }
  }
  return { nodes, edges };
}

function size(kind: NodeKind): { w: number; h: number } {
  if (kind === "step") return { w: STEP_W, h: STEP_H };
  if (kind === "waypoint") return { w: 0, h: WAYPOINT_H };
  return { w: SMALL_W, h: SMALL_H };
}

/** The edges that point back into the walk (loops), by a depth-first walk
 *  from the entry points, then from any node not reached, in list order. */
export function backEdges(g: Graph): Set<string> {
  const out = new Map<string, GraphEdge[]>();
  for (const n of g.nodes) out.set(n.id, []);
  for (const e of g.edges) out.get(e.from)?.push(e);
  const state = new Map<string, 1 | 2>();
  const back = new Set<string>();
  const roots = [...g.nodes.filter((n) => n.kind === "entry"), ...g.nodes.filter((n) => n.kind !== "entry")];
  for (const root of roots) {
    if (state.has(root.id)) continue;
    // Iterative walk: each frame is a node and the next edge to follow.
    const stack: [string, number][] = [[root.id, 0]];
    state.set(root.id, 1);
    while (stack.length > 0) {
      const top = stack[stack.length - 1];
      const edges = out.get(top[0]) ?? [];
      if (top[1] >= edges.length) {
        state.set(top[0], 2);
        stack.pop();
        continue;
      }
      const e = edges[top[1]++];
      const s = state.get(e.to);
      if (s === 1) back.add(e.id);
      else if (s === undefined) {
        state.set(e.to, 1);
        stack.push([e.to, 0]);
      }
    }
  }
  return back;
}

function crossings(layers: string[][], down: Map<string, string[]>): number {
  let total = 0;
  for (let i = 0; i + 1 < layers.length; i++) {
    const pos = new Map(layers[i + 1].map((id, k) => [id, k]));
    const segs: [number, number][] = [];
    layers[i].forEach((id, k) => {
      for (const t of down.get(id) ?? []) {
        const p = pos.get(t);
        if (p !== undefined) segs.push([k, p]);
      }
    });
    for (let a = 0; a < segs.length; a++) {
      for (let b = a + 1; b < segs.length; b++) {
        if ((segs[a][0] - segs[b][0]) * (segs[a][1] - segs[b][1]) < 0) total++;
      }
    }
  }
  return total;
}

const fmt = (n: number): string => String(Math.round(n * 10) / 10);

/** A smooth path through `pts`, leaving and entering each point
 *  horizontally. */
function curvePath(pts: Point[]): string {
  let d = `M${fmt(pts[0].x)},${fmt(pts[0].y)}`;
  for (let i = 1; i < pts.length; i++) {
    const a = pts[i - 1];
    const b = pts[i];
    const mx = (a.x + b.x) / 2;
    d += ` C${fmt(mx)},${fmt(a.y)} ${fmt(mx)},${fmt(b.y)} ${fmt(b.x)},${fmt(b.y)}`;
  }
  return d;
}

/** An orthogonal path through `pts` with rounded corners. */
function loopPath(pts: Point[], r = 8): string {
  let d = `M${fmt(pts[0].x)},${fmt(pts[0].y)}`;
  for (let i = 1; i < pts.length - 1; i++) {
    const p = pts[i - 1];
    const c = pts[i];
    const n = pts[i + 1];
    const inLen = Math.hypot(c.x - p.x, c.y - p.y);
    const outLen = Math.hypot(n.x - c.x, n.y - c.y);
    const rr = Math.min(r, inLen / 2, outLen / 2);
    const ax = c.x - (rr * (c.x - p.x)) / (inLen || 1);
    const ay = c.y - (rr * (c.y - p.y)) / (inLen || 1);
    const bx = c.x + (rr * (n.x - c.x)) / (outLen || 1);
    const by = c.y + (rr * (n.y - c.y)) / (outLen || 1);
    d += ` L${fmt(ax)},${fmt(ay)} Q${fmt(c.x)},${fmt(c.y)} ${fmt(bx)},${fmt(by)}`;
  }
  const last = pts[pts.length - 1];
  return `${d} L${fmt(last.x)},${fmt(last.y)}`;
}

/** The short label of an edge: its rows' conditions, cut short. */
function edgeLabel(a: Automation | null, e: GraphEdge): string {
  if (!a || e.step === null) return "";
  const step = a.steps.find((s) => s.name === e.step);
  if (!step) return "";
  const rows = e.rows.map((i) => step.rows.find((r) => r.index === i)).filter((r) => r !== undefined);
  if (rows.length === 1 && rows[0].otherwise) return step.rows.length === 1 ? "" : "otherwise";
  const first = rows.find((r) => !r.otherwise) ?? rows[0];
  if (!first) return "";
  const more = rows.length > 1 ? ` +${rows.length - 1}` : "";
  return truncate(whenText(first), EDGE_LABEL_MAX - more.length) + more;
}

/** Lay out `g` (built from `a`, which supplies the line labels). */
export function layout(g: Graph, a: Automation | null = null): Layout {
  const back = backEdges(g);
  const forward = g.edges.filter((e) => !back.has(e.id) && e.from !== e.to);
  const index = new Map(g.nodes.map((n, i) => [n.id, i]));

  // Longest-path layering over the forward edges (Kahn order, ties by list
  // order so the result does not depend on map iteration).
  const preds = new Map<string, string[]>();
  const succs = new Map<string, string[]>();
  for (const n of g.nodes) {
    preds.set(n.id, []);
    succs.set(n.id, []);
  }
  for (const e of forward) {
    preds.get(e.to)!.push(e.from);
    succs.get(e.from)!.push(e.to);
  }
  const layer = new Map<string, number>();
  const indeg = new Map(g.nodes.map((n) => [n.id, preds.get(n.id)!.length]));
  const ready = g.nodes.filter((n) => indeg.get(n.id) === 0).map((n) => n.id);
  const topo: string[] = [];
  while (ready.length > 0) {
    ready.sort((x, y) => index.get(x)! - index.get(y)!);
    const id = ready.shift()!;
    topo.push(id);
    const l = Math.max(0, ...preds.get(id)!.map((p) => layer.get(p)! + 1));
    layer.set(id, l);
    for (const t of succs.get(id)!) {
      indeg.set(t, indeg.get(t)! - 1);
      if (indeg.get(t) === 0) ready.push(t);
    }
  }
  const kindOf = new Map(g.nodes.map((n) => [n.id, n.kind]));
  const inner = topo.filter((id) => kindOf.get(id) !== "end");
  const lastInner = Math.max(0, ...inner.map((id) => layer.get(id)!));
  for (const id of topo) if (kindOf.get(id) === "end") layer.set(id, Math.max(layer.get(id)!, lastInner + 1));

  // Waypoints for forward edges spanning several columns.
  const all: GraphNode[] = [...g.nodes];
  const chain = new Map<string, string[]>();
  const down = new Map<string, string[]>();
  const up = new Map<string, string[]>();
  const link = (x: string, y: string): void => {
    (down.get(x) ?? down.set(x, []).get(x)!).push(y);
    (up.get(y) ?? up.set(y, []).get(y)!).push(x);
  };
  for (const e of forward) {
    const from = layer.get(e.from)!;
    const to = layer.get(e.to)!;
    const ids = [e.from];
    for (let l = from + 1; l < to; l++) {
      const id = `wp:${e.id}:${l}`;
      all.push({ id, kind: "waypoint", label: "", step: null });
      layer.set(id, l);
      ids.push(id);
    }
    ids.push(e.to);
    for (let k = 0; k + 1 < ids.length; k++) link(ids[k], ids[k + 1]);
    chain.set(e.id, ids);
  }

  const depth = Math.max(0, ...all.map((n) => layer.get(n.id)!)) + 1;
  let layers: string[][] = Array.from({ length: depth }, () => []);
  // Start from the walk order: topological, then waypoints as created.
  const firstSeen = [...topo, ...all.filter((n) => n.kind === "waypoint").map((n) => n.id)];
  for (const id of firstSeen) layers[layer.get(id)!].push(id);

  // Ordering by barycentre, keeping the best of a fixed number of sweeps.
  const order = (ls: string[][]): Map<string, number> => {
    const m = new Map<string, number>();
    for (const l of ls) l.forEach((id, k) => m.set(id, k));
    return m;
  };
  let best = layers.map((l) => [...l]);
  let bestX = crossings(best, down);
  for (let s = 0; s < SWEEPS && bestX > 0; s++) {
    const goingDown = s % 2 === 0;
    const range = goingDown ? [...Array(depth).keys()].slice(1) : [...Array(depth).keys()].reverse().slice(1);
    for (const l of range) {
      const pos = order(layers);
      const nbrs = goingDown ? up : down;
      const keyed = layers[l].map((id, k) => {
        const ns = (nbrs.get(id) ?? []).map((n) => pos.get(n)!).filter((p) => p !== undefined);
        return { id, k, b: ns.length > 0 ? ns.reduce((x, y) => x + y, 0) / ns.length : k };
      });
      keyed.sort((x, y) => x.b - y.b || x.k - y.k);
      layers[l] = keyed.map((x) => x.id);
    }
    const c = crossings(layers, down);
    if (c < bestX) {
      bestX = c;
      best = layers.map((l) => [...l]);
    }
  }
  layers = best;

  // Coordinates. Column widths from the widest node in each.
  const byId = new Map(all.map((n) => [n.id, n]));
  const colW = layers.map((l) => Math.max(SMALL_W, ...l.map((id) => size(byId.get(id)!.kind).w)));
  const colX: number[] = [];
  // Room left of the first column for a loop that comes back into it.
  let x = MARGIN + GAP_X / 2;
  for (let l = 0; l < depth; l++) {
    colX.push(x);
    x += colW[l] + GAP_X;
  }
  const centreY = new Map<string, number>();
  const placed = new Map<string, LayoutNode>();
  for (let l = 0; l < depth; l++) {
    let floor = -Infinity;
    layers[l].forEach((id, k) => {
      const n = byId.get(id)!;
      const { w, h } = size(n.kind);
      const ps = (up.get(id) ?? []).map((p) => centreY.get(p)).filter((v): v is number => v !== undefined);
      const want = ps.length > 0 ? ps.reduce((a2, b2) => a2 + b2, 0) / ps.length - h / 2 : 0;
      const top = floor === -Infinity ? want : Math.max(want, floor);
      floor = top + h + GAP_Y;
      centreY.set(id, top + h / 2);
      placed.set(id, { ...n, x: colX[l] + (colW[l] - w) / 2, y: top, w, h, layer: l, order: k });
    });
  }
  const nodesAll = [...placed.values()];
  const minY = Math.min(...nodesAll.map((n) => n.y));
  for (const n of nodesAll) n.y += MARGIN - minY;
  const bottom = Math.max(...nodesAll.map((n) => n.y + n.h));

  const junctionOf = (n: LayoutNode): Point =>
    n.kind === "step" ? { x: n.x + n.w + JUNCTION_DX, y: n.y + n.h / 2 } : { x: n.x + n.w, y: n.y + n.h / 2 };
  const junctions: Junction[] = nodesAll
    .filter((n) => n.kind === "step" && g.edges.some((e) => e.from === n.id))
    .map((n) => ({ step: n.step!, ...junctionOf(n) }));

  const edges: LayoutEdge[] = [];
  let lane = 0;
  // Loop lanes in the column gaps, counted per gap so loops sharing a gap
  // sit side by side.
  const rightLane = new Map<number, number>();
  const leftLane = new Map<number, number>();
  for (const e of g.edges) {
    const from = placed.get(e.from)!;
    const to = placed.get(e.to)!;
    const label = edgeLabel(a, e);
    if (back.has(e.id) || e.from === e.to) {
      const r = rightLane.get(from.layer) ?? 0;
      rightLane.set(from.layer, r + 1);
      const lft = leftLane.get(to.layer) ?? 0;
      leftLane.set(to.layer, lft + 1);
      const start = junctionOf(from);
      const outX = colX[from.layer] + colW[from.layer] + GAP_X / 2 + r * LANE_DX;
      const inX = colX[to.layer] - GAP_X / 2 + 8 - lft * LANE_DX;
      const laneY = bottom + 2 * LANE_DY + lane * LANE_DY;
      lane++;
      const end = { x: to.x, y: to.y + to.h / 2 };
      const points = [start, { x: outX, y: start.y }, { x: outX, y: laneY }, { x: inX, y: laneY }, { x: inX, y: end.y }, end];
      edges.push({ ...e, back: true, points, path: loopPath(points), label, labelAt: { x: (outX + inX) / 2, y: laneY - 4 } });
      continue;
    }
    // Inside a column a line runs straight (through its waypoint's own slot,
    // or along a narrow node's row); it bends only in the gaps between
    // columns, where there are no nodes.
    const ids = chain.get(e.id)!;
    const points: Point[] = [];
    const push = (p: Point): void => {
      const last = points[points.length - 1];
      if (!last || last.x !== p.x || last.y !== p.y) points.push(p);
    };
    ids.forEach((id, k) => {
      const n = placed.get(id)!;
      const cy = n.y + n.h / 2;
      const left = colX[n.layer];
      const right = left + colW[n.layer];
      if (k === 0) {
        if (n.kind === "step") push(junctionOf(n));
        else {
          push({ x: n.x + n.w, y: cy });
          push({ x: right, y: cy });
        }
      } else if (k === ids.length - 1) {
        push({ x: left, y: cy });
        push({ x: n.x, y: cy });
      } else {
        push({ x: left, y: cy });
        push({ x: right, y: cy });
      }
    });
    // The label sits on the first bend, which crosses the source's gap.
    const srcRight = colX[from.layer] + colW[from.layer];
    const gapAt = Math.min(points.length - 2, Math.max(0, points.findIndex((p) => p.x >= srcRight)));
    const a0 = points[gapAt];
    const a1 = points[gapAt + 1];
    edges.push({ ...e, back: false, points, path: curvePath(points), label, labelAt: { x: (a0.x + a1.x) / 2, y: (a0.y + a1.y) / 2 - 5 } });
  }

  const nodes = nodesAll.filter((n) => n.kind !== "waypoint");
  const width = Math.max(...nodesAll.map((n) => n.x + n.w), ...edges.flatMap((e) => e.points.map((p) => p.x))) + MARGIN;
  const height = Math.max(bottom, ...edges.flatMap((e) => e.points.map((p) => p.y))) + MARGIN;
  // Waypoints stay out of the answer but their boxes were placed like any
  // node, which is what keeps lines out of steps; tests read them through
  // the edges' points.
  return { nodes, edges, junctions, width, height };
}

/** Whether two boxes overlap (touching edges do not). */
export function boxesOverlap(a: { x: number; y: number; w: number; h: number }, b: { x: number; y: number; w: number; h: number }): boolean {
  return a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
}
