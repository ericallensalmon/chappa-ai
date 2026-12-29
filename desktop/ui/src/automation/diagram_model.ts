// What is selected in the diagram, what that highlights, and what the side
// panel shows: plain data, so the rules are tested without a DOM.
//
// Selecting a step shows its details and its routing table; selecting its
// junction marker or any of its lines shows the routing table alone. A row
// and the line it routes along highlight each other: hovering a row lights
// its line, hovering a line lights its rows. Click selects, it never moves
// anything.

import type { Layout, LayoutEdge } from "./layout";

export type Selection =
  | { kind: "step"; step: string }
  | { kind: "junction"; step: string }
  | { kind: "edge"; edge: string }
  | { kind: "entry"; entry: number }
  | { kind: "node"; node: string };

/** What the pointer is over that highlights something else. */
export type Hover = { kind: "row"; step: string; row: number } | { kind: "edge"; edge: string };

export interface Highlight {
  /** The node the selection is about (drawn selected). */
  node: string | null;
  /** The step whose routing the panel shows, if any. */
  routingStep: string | null;
  /** Lines drawn selected and hovered. */
  selectedEdges: Set<string>;
  hoveredEdges: Set<string>;
  /** Rows of `routingStep` drawn selected and hovered. */
  selectedRows: Set<number>;
  hoveredRows: Set<number>;
}

export type Panel =
  | { kind: "none" }
  | { kind: "step"; step: string }
  | { kind: "routing"; step: string }
  | { kind: "entry"; entry: number }
  | { kind: "node"; node: string };

const outgoing = (l: Layout, step: string): LayoutEdge[] => l.edges.filter((e) => e.step === step);

/** Whether `sel` still names something in `l` (a redraw can drop it). */
export function selectionExists(l: Layout, sel: Selection | null): boolean {
  if (sel === null) return true;
  switch (sel.kind) {
    case "step":
    case "junction":
      return l.nodes.some((n) => n.kind === "step" && n.step === sel.step);
    case "edge":
      return l.edges.some((e) => e.id === sel.edge);
    case "entry":
      return l.edges.some((e) => e.entry === sel.entry);
    case "node":
      return l.nodes.some((n) => n.id === sel.node);
  }
}

export function panelFor(sel: Selection | null, l: Layout): Panel {
  if (sel === null || !selectionExists(l, sel)) return { kind: "none" };
  switch (sel.kind) {
    case "step":
      return { kind: "step", step: sel.step };
    case "junction":
      return { kind: "routing", step: sel.step };
    case "edge": {
      const e = l.edges.find((x) => x.id === sel.edge)!;
      if (e.step !== null) return { kind: "routing", step: e.step };
      return e.entry !== null ? { kind: "entry", entry: e.entry } : { kind: "none" };
    }
    case "entry":
      return { kind: "entry", entry: sel.entry };
    case "node":
      return { kind: "node", node: sel.node };
  }
}

export function highlightFor(l: Layout, sel: Selection | null, hover: Hover | null): Highlight {
  const h: Highlight = {
    node: null,
    routingStep: null,
    selectedEdges: new Set(),
    hoveredEdges: new Set(),
    selectedRows: new Set(),
    hoveredRows: new Set(),
  };
  if (sel !== null && selectionExists(l, sel)) {
    switch (sel.kind) {
      case "step":
        h.node = `step:${sel.step}`;
        h.routingStep = sel.step;
        break;
      case "junction":
        h.node = `step:${sel.step}`;
        h.routingStep = sel.step;
        for (const e of outgoing(l, sel.step)) {
          h.selectedEdges.add(e.id);
          for (const r of e.rows) h.selectedRows.add(r);
        }
        break;
      case "edge": {
        const e = l.edges.find((x) => x.id === sel.edge)!;
        h.selectedEdges.add(e.id);
        if (e.step !== null) {
          h.node = `step:${e.step}`;
          h.routingStep = e.step;
          for (const r of e.rows) h.selectedRows.add(r);
        } else h.node = e.from;
        break;
      }
      case "entry": {
        h.node = `entry:${sel.entry}`;
        const e = l.edges.find((x) => x.entry === sel.entry);
        if (e) h.selectedEdges.add(e.id);
        break;
      }
      case "node":
        h.node = sel.node;
        for (const e of l.edges) if (e.to === sel.node) h.selectedEdges.add(e.id);
        break;
    }
  }
  if (hover?.kind === "row") {
    const e = l.edges.find((x) => x.step === hover.step && x.rows.includes(hover.row));
    if (e) h.hoveredEdges.add(e.id);
    if (hover.step === h.routingStep) h.hoveredRows.add(hover.row);
  } else if (hover?.kind === "edge") {
    const e = l.edges.find((x) => x.id === hover.edge);
    if (e) {
      h.hoveredEdges.add(e.id);
      if (e.step !== null && e.step === h.routingStep) for (const r of e.rows) h.hoveredRows.add(r);
    }
  }
  return h;
}
