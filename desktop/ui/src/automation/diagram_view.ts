// The automation diagram: one read-only, zoomable SVG drawing with a side
// panel, used three ways — an automation's definition, one automation run
// over it (visited steps, visit counts, the current step, which row
// matched), and a change review (added, changed and removed parts marked).
//
// Its input is the canonical definition bytes and nothing else, so a screen
// that approves an automation draws exactly the bytes it approves. Every
// string from a definition reaches the page as text with its invisible and
// control characters made visible (a definition can come from an agent's
// proposal): never as markup, and never reading differently from its bytes.
// Labels on the drawing are cut short; the side panel shows each value whole.
//
// Gestures: drag pans, click selects, a pinch or Ctrl + wheel zooms about
// the pointer, a scroll pans; nothing can be dragged out of place. The
// detail on each step grows as the view zooms in.

import { visibleText } from "../visible";
import { edgeMark, reviewChange, rowKey, type ChangeReview, type Mark } from "./change_review";
import {
  conditionText,
  isReserved,
  readAutomation,
  targetLabel,
  valueText,
  whenText,
  type Automation,
  type RouteRow,
  type Step,
} from "./definition";
import { highlightFor, panelFor, selectionExists, type Hover, type Panel, type Selection } from "./diagram_model";
import { buildGraph, layout, truncate, type Graph, type Layout, type LayoutEdge, type LayoutNode } from "./layout";
import { runOverlay, type Journey, type RunOverlay } from "./overlay";
import {
  CLICK_SLOP_PX,
  detailLevel,
  fitView,
  gestureFactor,
  panBy,
  wheelAction,
  zoomAt,
  type Viewport,
} from "./viewport";

const NS = "http://www.w3.org/2000/svg";
/** The view size used before the diagram has been laid out (and in tests). */
const FALLBACK_W = 800;
const FALLBACK_H = 480;
/** Characters that fit on a step's lines. */
export const NAME_MAX = 20;
export const LINE_MAX = 25;
const SMALL_NAME_MAX = 13;

export type Bytes = Uint8Array | string;

export type DiagramInput =
  | { mode: "definition"; bytes: Bytes; id?: string }
  | { mode: "run"; bytes: Bytes; id?: string; journey: Journey }
  | { mode: "change"; bytes: Bytes; id?: string; before: Bytes | null };

export interface DiagramOptions {
  onSelect?(sel: Selection | null): void;
  /** More to show in a selected step's side panel (an agent step's setup
   *  card), or null. */
  stepExtra?(step: Step): HTMLElement | null;
}

export const AUTOMATION_DIAGRAM_CSS = `
.chappa-adiag{display:flex;flex-direction:column;gap:6px;min-width:0;min-height:0;height:100%;color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);}
.chappa-adiag-problems{margin:0;padding:6px 10px 6px 24px;border:1px solid var(--ui-danger-border);border-radius:var(--ui-radius-md);background:var(--ui-danger-bg);color:var(--ui-danger-fg);font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-adiag-problems[hidden],.chappa-adiag-panel[hidden],.chappa-adiag-summary[hidden]{display:none;}
.chappa-adiag-summary{color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);}
.chappa-adiag-body{flex:1 1 auto;display:flex;gap:8px;min-height:240px;min-width:0;}
.chappa-adiag-canvas{position:relative;flex:1 1 auto;min-width:0;overflow:hidden;border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);background:var(--ui-bg-sunken);outline:none;touch-action:none;cursor:grab;user-select:none;}
.chappa-adiag-canvas[data-panning]{cursor:grabbing;}
.chappa-adiag-canvas:focus-visible{box-shadow:0 0 0 2px var(--ui-focus-ring);}
.chappa-adiag-svg{display:block;width:100%;height:100%;}
.chappa-adiag-tools{position:absolute;top:6px;right:6px;display:flex;gap:4px;}
.chappa-adiag-tool{min-width:26px;height:24px;padding:0 6px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;}
.chappa-adiag-tool:hover{background:var(--ui-bg-control-hover);color:var(--ui-text-strong);}
.chappa-adiag-tool:focus-visible{outline:1px solid var(--ui-accent);outline-offset:1px;}
.chappa-adiag-node rect{fill:var(--ui-bg-raised);stroke:var(--ui-border);stroke-width:1;}
.chappa-adiag-node{cursor:pointer;}
.chappa-adiag-node[data-kind="entry"] rect{fill:var(--ui-chip-info-bg);stroke:var(--ui-info-border);}
.chappa-adiag-node[data-kind="ask"] rect{fill:var(--ui-chip-warn-bg);stroke:var(--ui-warn-border);}
.chappa-adiag-node[data-kind="end"] rect{fill:var(--ui-chip-muted-bg);stroke:var(--ui-border);}
.chappa-adiag-node[data-kind="missing"] rect{fill:var(--ui-chip-bad-bg);stroke:var(--ui-danger-border);stroke-dasharray:4 3;}
.chappa-adiag-node text{fill:var(--ui-text-muted);font:11px var(--ui-font-sans);}
.chappa-adiag-node text.chappa-adiag-name{fill:var(--ui-text-strong);font:600 12px var(--ui-font-sans);}
.chappa-adiag-svg[data-detail="name"] .chappa-adiag-l2,.chappa-adiag-svg[data-detail="name"] .chappa-adiag-l3,.chappa-adiag-svg[data-detail="normal"] .chappa-adiag-l3{display:none;}
.chappa-adiag-svg[data-detail="name"] text.chappa-adiag-name{font-size:15px;}
.chappa-adiag-node[data-selected] rect{stroke:var(--ui-accent);stroke-width:2;}
.chappa-adiag-node[data-visited] rect{fill:var(--ui-chip-ok-bg);stroke:var(--ui-ok-border);}
.chappa-adiag-node[data-current] rect{stroke:var(--ui-accent);stroke-width:3;}
.chappa-adiag-node[data-unvisited]{opacity:.55;}
.chappa-adiag-count rect{fill:var(--ui-accent);stroke:none;}
.chappa-adiag-count text{fill:var(--ui-text-on-fill);font:600 10px var(--ui-font-sans);}
.chappa-adiag-gate rect{fill:var(--ui-bg-menu);stroke:var(--ui-warn-border);}
.chappa-adiag-gate text{fill:var(--ui-warn);font:600 10px var(--ui-font-sans);}
.chappa-adiag-edge{cursor:pointer;}
.chappa-adiag-edge path.chappa-adiag-line{fill:none;stroke:var(--ui-text-faint);stroke-width:1.5;}
.chappa-adiag-edge[data-back] path.chappa-adiag-line{stroke-dasharray:5 3;}
.chappa-adiag-edge path.chappa-adiag-hit{fill:none;stroke:transparent;stroke-width:12;}
.chappa-adiag-edge text{fill:var(--ui-text-muted);font:10px var(--ui-font-sans);paint-order:stroke;stroke:var(--ui-bg-sunken);stroke-width:3px;stroke-linejoin:round;}
.chappa-adiag-edge[data-selected] path.chappa-adiag-line{stroke:var(--ui-accent);stroke-width:2.5;}
.chappa-adiag-edge[data-hovered] path.chappa-adiag-line{stroke:var(--ui-accent);stroke-width:3;}
.chappa-adiag-edge[data-selected] text,.chappa-adiag-edge[data-hovered] text{fill:var(--ui-text-strong);}
.chappa-adiag-edge[data-taken] path.chappa-adiag-line{stroke:var(--ui-ok);stroke-width:2.5;}
.chappa-adiag-arrow{fill:var(--ui-text-faint);}
.chappa-adiag-junction{fill:var(--ui-bg-raised);stroke:var(--ui-text-muted);stroke-width:1.5;cursor:pointer;}
.chappa-adiag-junction[data-selected]{fill:var(--ui-accent);stroke:var(--ui-accent);}
.chappa-adiag-junction[data-mark="changed"]{stroke:var(--ui-warn);stroke-width:2.5;}
.chappa-adiag-node[data-mark="added"] rect,.chappa-adiag-node[data-mark="added"] rect:first-child{stroke:var(--ui-ok);stroke-width:2.5;}
.chappa-adiag-node[data-mark="changed"] rect{stroke:var(--ui-warn);stroke-width:2.5;}
.chappa-adiag-node[data-mark="removed"] rect{stroke:var(--ui-danger);stroke-width:2;stroke-dasharray:5 3;}
.chappa-adiag-node[data-mark="removed"]{opacity:.7;}
.chappa-adiag-edge[data-mark="added"] path.chappa-adiag-line{stroke:var(--ui-ok);stroke-width:2;}
.chappa-adiag-edge[data-mark="changed"] path.chappa-adiag-line{stroke:var(--ui-warn);stroke-width:2;}
.chappa-adiag-edge[data-mark="removed"] path.chappa-adiag-line{stroke:var(--ui-danger);stroke-dasharray:3 3;}
.chappa-adiag-panel{flex:0 0 320px;min-width:0;max-height:100%;overflow:auto;padding:8px 10px;border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);background:var(--ui-bg-raised);}
.chappa-adiag-panel h3{margin:0 0 2px;color:var(--ui-text-strong);font:600 var(--ui-size-body) var(--ui-font-sans);overflow-wrap:anywhere;}
.chappa-adiag-panel h4{margin:10px 0 4px;color:var(--ui-text-muted);font:600 var(--ui-size-caption) var(--ui-font-sans);}
.chappa-adiag-sub{color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);}
.chappa-adiag-fields{display:grid;grid-template-columns:max-content 1fr;gap:2px 10px;margin:6px 0 0;font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-adiag-fields dt{color:var(--ui-text-muted);}
.chappa-adiag-fields dd{margin:0;font-family:var(--ui-font-mono);white-space:pre-wrap;overflow-wrap:anywhere;}
.chappa-adiag-table{width:100%;border-collapse:collapse;font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-adiag-table th{padding:2px 4px;border-bottom:1px solid var(--ui-divider);color:var(--ui-text-muted);font-weight:600;text-align:left;}
.chappa-adiag-table td{padding:3px 4px;border-bottom:1px solid var(--ui-border-subtle);vertical-align:top;overflow-wrap:anywhere;}
.chappa-adiag-table td.chappa-adiag-code{font-family:var(--ui-font-mono);}
.chappa-adiag-table tr[data-row]{cursor:default;}
.chappa-adiag-table tr[data-selected]{background:var(--ui-bg-selected);}
.chappa-adiag-table tr[data-hovered]{background:var(--ui-bg-hover);box-shadow:inset 2px 0 0 var(--ui-accent);}
.chappa-adiag-table tr[data-matched] td:first-child{color:var(--ui-ok);font-weight:600;}
.chappa-adiag-table tr[data-mark="added"]{box-shadow:inset 3px 0 0 var(--ui-ok);}
.chappa-adiag-table tr[data-mark="changed"]{box-shadow:inset 3px 0 0 var(--ui-warn);}
.chappa-adiag-table tr[data-mark="removed"]{box-shadow:inset 3px 0 0 var(--ui-danger);}
.chappa-adiag-table tr[data-mark="removed"] td{color:var(--ui-text-faint);text-decoration:line-through;}
.chappa-adiag-was{display:block;color:var(--ui-text-faint);text-decoration:line-through;}
.chappa-adiag-markword{color:var(--ui-text-muted);font:var(--ui-size-micro) var(--ui-font-sans);}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = AUTOMATION_DIAGRAM_CSS;
  document.head.appendChild(el);
}

/** A definition string as it may be shown: invisible and control characters
 *  made visible. Every string from the bytes passes through here. */
export const shown = (s: string): string => visibleText(s);

function svg<K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string | number> = {}): SVGElementTagNameMap[K] {
  const el = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  return el;
}

function html<K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

function svgText(x: number, y: number, text: string, cls: string, anchor = "middle"): SVGTextElement {
  const t = svg("text", { x, y, "text-anchor": anchor, class: cls });
  t.textContent = text;
  return t;
}

/** What a step's second and third lines say. */
export function stepLines(s: Step): [string, string] {
  const f = s.fields;
  const str = (k: string): string | null => (typeof f[k] === "string" && f[k] !== "" ? (f[k] as string) : null);
  const second = [s.kind, str("role") ?? str("run")].filter((x) => x !== null).join(" · ");
  const ex = f.executor;
  const executor =
    typeof ex === "string" ? ex : ex && typeof ex === "object" && typeof (ex as Record<string, unknown>).prefer === "string" ? String((ex as Record<string, unknown>).prefer) : null;
  const skill = str("skill") ?? s.values.map((v) => v.set.skill).find((x): x is string => typeof x === "string") ?? null;
  const third = [str("role") ? str("run") : null, skill, executor].filter((x) => x !== null).join(" · ");
  return [second, third];
}

/** The gate word a line from `step` carries (person gate or key). */
export function gateWord(step: Step | undefined, toAsk: boolean): string | null {
  const g = step?.fields.gate;
  if (g === "person-key") return "key";
  if (g === "person" || toAsk) return "you";
  return null;
}

export class AutomationDiagram {
  readonly element: HTMLElement;
  private readonly problemsEl: HTMLUListElement;
  private readonly summaryEl: HTMLElement;
  private readonly canvas: HTMLDivElement;
  private readonly svgEl: SVGSVGElement;
  private readonly world: SVGGElement;
  private readonly panel: HTMLElement;
  private readonly opts: DiagramOptions;

  private automation: Automation | null = null;
  private graph: Graph | null = null;
  private lay: Layout | null = null;
  private review: ChangeReview | null = null;
  private overlay: RunOverlay | null = null;
  private input: DiagramInput | null = null;
  private problemList: string[] = [];
  private sel: Selection | null = null;
  private hover: Hover | null = null;
  private view: Viewport = { scale: 1, tx: 0, ty: 0 };
  private drag: { x: number; y: number; moved: boolean; hit: Selection | null; background: boolean } | null = null;
  private gestureScale = 1;

  constructor(opts: DiagramOptions = {}) {
    injectStyles();
    this.opts = opts;
    this.element = html("div", "chappa-adiag");
    this.problemsEl = html("ul", "chappa-adiag-problems");
    this.problemsEl.hidden = true;
    this.problemsEl.setAttribute("role", "alert");
    this.summaryEl = html("div", "chappa-adiag-summary");
    this.summaryEl.hidden = true;
    const body = html("div", "chappa-adiag-body");
    this.canvas = html("div", "chappa-adiag-canvas");
    this.canvas.tabIndex = 0;
    this.canvas.setAttribute("role", "group");
    this.canvas.setAttribute("aria-label", "Automation diagram");
    this.svgEl = svg("svg", { class: "chappa-adiag-svg", "data-detail": "normal" });
    const defs = svg("defs");
    const marker = svg("marker", { id: "chappa-adiag-arrow", viewBox: "0 0 8 8", refX: 7, refY: 4, markerWidth: 7, markerHeight: 7, orient: "auto" });
    marker.appendChild(svg("path", { d: "M0,0 L8,4 L0,8 z", class: "chappa-adiag-arrow" }));
    defs.appendChild(marker);
    this.svgEl.appendChild(defs);
    this.world = svg("g", { class: "chappa-adiag-world" });
    this.svgEl.appendChild(this.world);
    const tools = html("div", "chappa-adiag-tools");
    const tool = (label: string, aria: string, act: string, run: () => void): void => {
      const b = html("button", "chappa-adiag-tool", label);
      b.type = "button";
      b.title = aria;
      b.setAttribute("aria-label", aria);
      b.dataset.action = act;
      b.addEventListener("click", run);
      b.addEventListener("pointerdown", (e) => e.stopPropagation());
      tools.appendChild(b);
    };
    tool("−", "Zoom out", "zoom-out", () => this.zoomBy(1 / 1.25));
    tool("+", "Zoom in", "zoom-in", () => this.zoomBy(1.25));
    tool("Fit", "Fit the whole automation", "fit", () => this.fit());
    this.canvas.append(this.svgEl, tools);
    this.panel = html("aside", "chappa-adiag-panel");
    this.panel.hidden = true;
    this.panel.setAttribute("aria-label", "Selected part");
    body.append(this.canvas, this.panel);
    this.element.append(this.problemsEl, this.summaryEl, body);
    this.bindGestures();
  }

  /** The problems with the bytes last shown (empty: drawn whole). A screen
   *  that approves must not offer approval while this is non-empty. */
  get problems(): readonly string[] {
    return this.problemList;
  }

  /** Exactly the bytes last shown. */
  get bytes(): Bytes | null {
    return this.input?.bytes ?? null;
  }

  get selection(): Selection | null {
    return this.sel;
  }

  get viewport(): Viewport {
    return { ...this.view };
  }

  get layoutResult(): Layout | null {
    return this.lay;
  }

  /** Draw `input`; answers the problems found (also kept in `problems`). */
  show(input: DiagramInput): readonly string[] {
    this.input = input;
    const read = readAutomation(input.bytes, input.id);
    const problems = [...read.problems];
    this.review = null;
    this.overlay = null;
    let a = read.automation;
    if (a && input.mode === "change") {
      const before = input.before === null ? null : readAutomation(input.before, input.id);
      if (before) problems.push(...before.problems.map((p) => `previous version: ${p}`));
      this.review = reviewChange(before?.automation ?? null, a);
      a = this.review.union;
    }
    this.automation = a;
    this.graph = a ? buildGraph(a) : null;
    this.lay = a && this.graph ? layout(this.graph, a) : null;
    if (a && this.graph && input.mode === "run") {
      this.overlay = runOverlay(a, this.graph, input.journey);
      problems.push(...this.overlay.problems);
    }
    this.problemList = problems;
    this.problemsEl.replaceChildren(...problems.map((p) => html("li", undefined, shown(p))));
    this.problemsEl.hidden = problems.length === 0;
    this.canvas.setAttribute("aria-label", a ? `Diagram of ${shown(a.label ?? a.id)}` : "Automation diagram");
    this.paintSummary();
    if (this.sel !== null && (!this.lay || !selectionExists(this.lay, this.sel))) this.sel = null;
    this.hover = null;
    this.draw();
    this.fit();
    return this.problemList;
  }

  select(sel: Selection | null): void {
    this.sel = sel;
    this.paintHighlight();
    this.paintPanel();
    this.opts.onSelect?.(sel);
  }

  fit(): void {
    if (!this.lay) return;
    const { w, h } = this.viewSize();
    this.setView(fitView(this.lay.width, this.lay.height, w, h));
  }

  zoomBy(factor: number, at?: { x: number; y: number }): void {
    const { w, h } = this.viewSize();
    this.setView(zoomAt(this.view, factor, at?.x ?? w / 2, at?.y ?? h / 2));
  }

  private viewSize(): { w: number; h: number } {
    return { w: this.canvas.clientWidth || FALLBACK_W, h: this.canvas.clientHeight || FALLBACK_H };
  }

  private setView(v: Viewport): void {
    this.view = v;
    this.world.setAttribute("transform", `translate(${round(v.tx)} ${round(v.ty)}) scale(${round(v.scale, 1000)})`);
    this.svgEl.setAttribute("data-detail", detailLevel(v.scale));
  }

  private paintSummary(): void {
    if (this.review) {
      const c = this.review.counts;
      const parts = [`${c.added} added`, `${c.changed} changed`, `${c.removed} removed`];
      this.summaryEl.textContent = c.added + c.changed + c.removed === 0 ? "No changes" : parts.join(" · ");
      this.summaryEl.hidden = false;
    } else if (this.overlay && this.input?.mode === "run") {
      const visits = this.input.journey.visits.length;
      this.summaryEl.textContent = `${visits} ${visits === 1 ? "visit" : "visits"}`;
      this.summaryEl.hidden = false;
    } else {
      this.summaryEl.hidden = true;
    }
  }

  private stepOf(name: string | null): Step | undefined {
    return name === null ? undefined : this.automation?.steps.find((s) => s.name === name);
  }

  private nodeMark(n: LayoutNode): Mark | null {
    const r = this.review;
    if (!r) return null;
    if (n.kind === "step" && n.step) return r.steps.get(n.step) ?? null;
    if (n.kind === "entry") return r.entries.get(Number(n.id.slice("entry:".length))) ?? null;
    // Gates and ends are marked like the lines that reach them.
    const into = this.lay!.edges.filter((e) => e.to === n.id).map((e) => this.edgeMarkOf(e));
    return into.length > 0 ? edgeMark(into) : null;
  }

  private edgeMarkOf(e: LayoutEdge): Mark {
    const r = this.review!;
    if (e.entry !== null) return r.entries.get(e.entry) ?? "same";
    return edgeMark(e.rows.map((i) => r.rows.get(rowKey(e.step!, i)) ?? "same"));
  }

  private draw(): void {
    const l = this.lay;
    if (!l || !this.automation) {
      this.world.replaceChildren();
      this.paintPanel();
      return;
    }
    const edgesG = svg("g", { class: "chappa-adiag-edges" });
    const junctionsG = svg("g", { class: "chappa-adiag-junctions" });
    const nodesG = svg("g", { class: "chappa-adiag-nodes" });
    const nodeKind = new Map(l.nodes.map((n) => [n.id, n.kind]));

    for (const e of l.edges) {
      const g = svg("g", { class: "chappa-adiag-edge", "data-hit": "edge", "data-edge": e.id });
      if (e.back) g.setAttribute("data-back", "");
      if (this.review) g.setAttribute("data-mark", this.edgeMarkOf(e));
      if (this.overlay?.taken.has(e.id)) g.setAttribute("data-taken", String(this.overlay.taken.get(e.id)));
      g.appendChild(svg("path", { d: e.path, class: "chappa-adiag-hit" }));
      g.appendChild(svg("path", { d: e.path, class: "chappa-adiag-line", "marker-end": "url(#chappa-adiag-arrow)" }));
      const tip = svg("title");
      tip.textContent = this.edgeTitle(e);
      g.appendChild(tip);
      if (e.label) g.appendChild(svgText(e.labelAt.x, e.labelAt.y, shown(e.label), "chappa-adiag-edge-label"));
      const word = e.step !== null ? gateWord(this.stepOf(e.step), nodeKind.get(e.to) === "ask") : null;
      if (word) {
        const end = e.points[e.points.length - 1];
        const badge = svg("g", { class: "chappa-adiag-gate", transform: `translate(${round(end.x - 34)} ${round(end.y + 4)})` });
        badge.appendChild(svg("rect", { width: 24, height: 12, rx: 3 }));
        badge.appendChild(svgText(12, 9, word, "chappa-adiag-gate-word"));
        g.appendChild(badge);
      }
      edgesG.appendChild(g);
    }

    for (const j of l.junctions) {
      const d = `M${j.x - 6},${j.y} L${j.x},${j.y - 6} L${j.x + 6},${j.y} L${j.x},${j.y + 6} z`;
      const p = svg("path", { d, class: "chappa-adiag-junction", "data-hit": "junction", "data-step": j.step });
      const routing = this.review && this.stepOf(j.step)?.rows.some((r) => this.review!.rows.get(rowKey(j.step, r.index)) !== "same");
      if (routing) p.setAttribute("data-mark", "changed");
      const tip = svg("title");
      tip.textContent = `Routing from ${shown(j.step)}`;
      p.appendChild(tip);
      junctionsG.appendChild(p);
    }

    for (const n of l.nodes) nodesG.appendChild(this.drawNode(n));
    this.world.replaceChildren(edgesG, nodesG, junctionsG);
    this.paintHighlight();
    this.paintPanel();
  }

  private edgeTitle(e: LayoutEdge): string {
    const step = this.stepOf(e.step);
    if (!step) return "Starts here";
    return e.rows
      .map((i) => step.rows.find((r) => r.index === i))
      .filter((r): r is RouteRow => r !== undefined)
      .map((r) => `${r.index + 1}. ${shown(whenText(r))} → ${shown(targetLabel(r.target))}`)
      .join("\n");
  }

  private drawNode(n: LayoutNode): SVGGElement {
    const g = svg("g", { class: "chappa-adiag-node", "data-hit": "node", "data-node": n.id, "data-kind": n.kind });
    g.appendChild(svg("rect", { x: n.x, y: n.y, width: n.w, height: n.h, rx: n.kind === "step" ? 6 : n.h / 2 }));
    const mark = this.nodeMark(n);
    if (mark) g.setAttribute("data-mark", mark);
    const ov = this.overlay;
    if (ov) {
      if (ov.visited.has(n.id)) g.setAttribute("data-visited", "");
      else g.setAttribute("data-unvisited", "");
      if (ov.current === n.id) g.setAttribute("data-current", "");
    }
    const cx = n.x + n.w / 2;
    const tip = svg("title");
    const step = this.stepOf(n.kind === "step" ? n.step : null);
    if (step) {
      const [second, third] = stepLines(step);
      g.appendChild(svgText(cx, n.y + 19, shown(truncate(step.name, NAME_MAX)), "chappa-adiag-name"));
      g.appendChild(svgText(cx, n.y + 35, shown(truncate(second, LINE_MAX)), "chappa-adiag-l2"));
      if (third) g.appendChild(svgText(cx, n.y + 50, shown(truncate(third, LINE_MAX)), "chappa-adiag-l3"));
      tip.textContent = [step.name, second, third].filter((s) => s !== "").map(shown).join("\n");
      const count = ov?.counts.get(step.name) ?? 0;
      if (count > 0) {
        const badge = svg("g", { class: "chappa-adiag-count", transform: `translate(${round(n.x + n.w - 14)} ${round(n.y - 8)})` });
        badge.appendChild(svg("rect", { width: 22, height: 16, rx: 8 }));
        badge.appendChild(svgText(11, 12, `×${count}`, "chappa-adiag-count-text"));
        const t = svg("title");
        t.textContent = `${count} ${count === 1 ? "visit" : "visits"}`;
        badge.appendChild(t);
        g.appendChild(badge);
      }
    } else {
      const label = n.kind === "missing" ? `No step ${n.label}` : n.kind === "entry" ? `On ${n.label}` : n.label;
      g.appendChild(svgText(cx, n.y + n.h / 2 + 4, shown(truncate(label, SMALL_NAME_MAX)), "chappa-adiag-name"));
      tip.textContent = shown(label);
    }
    if (mark && mark !== "same") tip.textContent += `\n(${mark})`;
    g.appendChild(tip);
    return g;
  }

  private paintHighlight(): void {
    if (!this.lay) return;
    const h = highlightFor(this.lay, this.sel, this.hover);
    for (const el of this.world.querySelectorAll<SVGGElement>(".chappa-adiag-edge")) {
      const id = el.getAttribute("data-edge")!;
      toggle(el, "data-selected", h.selectedEdges.has(id));
      toggle(el, "data-hovered", h.hoveredEdges.has(id));
    }
    for (const el of this.world.querySelectorAll<SVGGElement>(".chappa-adiag-node")) {
      toggle(el, "data-selected", el.getAttribute("data-node") === h.node);
    }
    for (const el of this.world.querySelectorAll<SVGPathElement>(".chappa-adiag-junction")) {
      toggle(el, "data-selected", this.sel?.kind === "junction" && this.sel.step === el.getAttribute("data-step"));
    }
    for (const tr of this.panel.querySelectorAll<HTMLTableRowElement>("tr[data-row]")) {
      const i = Number(tr.dataset.row);
      toggle(tr, "data-selected", h.selectedRows.has(i));
      toggle(tr, "data-hovered", h.hoveredRows.has(i));
    }
  }

  private setHover(hover: Hover | null): void {
    const same = JSON.stringify(hover) === JSON.stringify(this.hover);
    this.hover = hover;
    if (!same) this.paintHighlight();
  }

  // ---- the side panel --------------------------------------------------

  private paintPanel(): void {
    const panel: Panel = this.lay ? panelFor(this.sel, this.lay) : { kind: "none" };
    this.panel.replaceChildren();
    this.panel.hidden = panel.kind === "none";
    if (panel.kind === "step" || panel.kind === "routing") {
      const step = this.stepOf(panel.step);
      if (!step) return;
      if (panel.kind === "step") this.stepDetail(step);
      else {
        this.panel.appendChild(html("h3", undefined, `Routing from ${shown(step.name)}`));
        this.panel.appendChild(html("div", "chappa-adiag-sub", "Rows are tried in order; the first that matches wins."));
      }
      this.panel.appendChild(html("h4", undefined, "Routing"));
      this.panel.appendChild(this.routingTable(step));
    } else if (panel.kind === "entry") {
      const e = this.automation?.entries.find((x) => x.index === panel.entry);
      if (!e) return;
      this.panel.appendChild(html("h3", undefined, `Starts on ${shown(e.on)}`));
      this.markLine(this.review?.entries.get(e.index) ?? null);
      this.fields([
        ["on", e.on],
        ["when", e.conditions.length > 0 ? e.conditions.map(conditionText).join(" and ") : "always"],
        ["at", e.at],
      ]);
    } else if (panel.kind === "node") {
      this.nodeDetail(panel.node);
    }
    this.paintHighlight();
  }

  private markLine(mark: Mark | null | undefined): void {
    if (mark && mark !== "same") this.panel.appendChild(html("div", "chappa-adiag-sub", mark === "added" ? "Added" : mark === "removed" ? "Removed" : "Changed"));
  }

  private fields(rows: [string, string][]): void {
    const dl = html("dl", "chappa-adiag-fields");
    for (const [k, v] of rows) dl.append(html("dt", undefined, shown(k)), html("dd", undefined, shown(v)));
    this.panel.appendChild(dl);
  }

  private stepDetail(step: Step): void {
    this.panel.appendChild(html("h3", undefined, shown(step.name)));
    this.panel.appendChild(html("div", "chappa-adiag-sub", `${step.kind} step`));
    this.markLine(this.review?.steps.get(step.name));
    const extra = this.opts.stepExtra?.(step);
    if (extra) this.panel.appendChild(extra);
    const count = this.overlay?.counts.get(step.name) ?? 0;
    if (this.overlay) this.panel.appendChild(html("div", "chappa-adiag-sub", count === 0 ? "Not visited" : `Visited ${count} ${count === 1 ? "time" : "times"}`));
    const keys = Object.keys(step.fields).filter((k) => k !== "kind");
    if (keys.length > 0) this.fields(keys.map((k) => [k, valueText(step.fields[k])]));
    if (step.values.length > 0) {
      this.panel.appendChild(html("h4", undefined, "Values"));
      const t = html("table", "chappa-adiag-table");
      const head = html("tr");
      head.append(html("th", undefined, "When"), html("th", undefined, "Set"));
      t.appendChild(head);
      for (const v of step.values) {
        const tr = html("tr");
        tr.append(html("td", "chappa-adiag-code", shown(whenText(v))), html("td", "chappa-adiag-code", shown(valueText(v.set))));
        t.appendChild(tr);
      }
      this.panel.appendChild(t);
    }
  }

  private routingTable(step: Step): HTMLTableElement {
    const t = html("table", "chappa-adiag-table");
    t.dataset.step = step.name;
    const head = html("tr");
    head.append(html("th", undefined, "#"), html("th", undefined, "When"), html("th", undefined, "Go to"));
    t.appendChild(head);
    const matched = this.overlay?.matched.get(step.name);
    for (const r of step.rows) {
      const tr = html("tr");
      tr.dataset.row = String(r.index);
      const num = html("td", undefined, String(r.index + 1));
      const times = matched?.get(r.index) ?? 0;
      if (times > 0) {
        tr.dataset.matched = String(times);
        num.title = `Matched ${times} ${times === 1 ? "time" : "times"}`;
        num.textContent = `${r.index + 1} ✓${times > 1 ? times : ""}`;
      }
      const when = html("td", "chappa-adiag-code", shown(whenText(r)));
      const to = html("td", undefined, shown(isReserved(r.target) ? targetLabel(r.target) : r.target));
      if (r.ask !== null) to.appendChild(html("div", "chappa-adiag-sub", shown(r.ask)));
      const k = rowKey(step.name, r.index);
      const mark = this.review?.rows.get(k);
      if (mark && mark !== "same") {
        tr.dataset.mark = mark;
        num.appendChild(html("div", "chappa-adiag-markword", mark));
        const was = this.review!.rowsBefore.get(k);
        if (was) {
          if (whenText(was) !== whenText(r)) when.appendChild(html("span", "chappa-adiag-was", shown(whenText(was))));
          if (was.target !== r.target || was.ask !== r.ask) {
            to.appendChild(html("span", "chappa-adiag-was", shown(targetLabel(was.target) + (was.ask !== null ? ` (${was.ask})` : ""))));
          }
        }
      }
      tr.append(num, when, to);
      tr.addEventListener("mouseenter", () => this.setHover({ kind: "row", step: step.name, row: r.index }));
      tr.addEventListener("mouseleave", () => this.setHover(null));
      t.appendChild(tr);
    }
    return t;
  }

  private nodeDetail(id: string): void {
    const n = this.lay?.nodes.find((x) => x.id === id);
    if (!n) return;
    if (n.kind === "ask" && n.step) {
      const step = this.stepOf(n.step);
      this.panel.appendChild(html("h3", undefined, "Needs you"));
      this.panel.appendChild(html("div", "chappa-adiag-sub", `A person decides, asked from ${shown(n.step)}`));
      const asks = (step?.rows ?? []).filter((r) => r.target === "needs-you");
      this.fields(asks.map((r) => [`row ${r.index + 1}`, r.ask ?? "(no question given)"]));
    } else if (n.kind === "missing") {
      this.panel.appendChild(html("h3", undefined, `No step "${shown(n.label)}"`));
      this.panel.appendChild(html("div", "chappa-adiag-sub", "A row or entry point goes to a step the automation does not have."));
    } else {
      this.panel.appendChild(html("h3", undefined, shown(n.label)));
      this.panel.appendChild(html("div", "chappa-adiag-sub", n.label === "Park" ? "The run stops here and waits to be picked up." : "The run ends here."));
    }
    const reached = this.overlay?.visited.has(id);
    if (reached) this.panel.appendChild(html("div", "chappa-adiag-sub", "Reached by this run"));
  }

  // ---- gestures --------------------------------------------------------

  private hitOf(target: EventTarget | null): { sel: Selection | null; background: boolean } {
    const el = target instanceof Element ? target.closest("[data-hit]") : null;
    if (!el) return { sel: null, background: true };
    const kind = el.getAttribute("data-hit");
    if (kind === "junction") return { sel: { kind: "junction", step: el.getAttribute("data-step")! }, background: false };
    if (kind === "edge") return { sel: { kind: "edge", edge: el.getAttribute("data-edge")! }, background: false };
    const id = el.getAttribute("data-node")!;
    if (id.startsWith("step:")) return { sel: { kind: "step", step: id.slice(5) }, background: false };
    if (id.startsWith("entry:")) return { sel: { kind: "entry", entry: Number(id.slice(6)) }, background: false };
    return { sel: { kind: "node", node: id }, background: false };
  }

  private local(e: { clientX: number; clientY: number }): { x: number; y: number } {
    const r = this.canvas.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  private bindGestures(): void {
    const c = this.canvas;
    c.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      const hit = this.hitOf(e.target);
      this.drag = { x: e.clientX, y: e.clientY, moved: false, hit: hit.sel, background: hit.background };
      const pid = (e as PointerEvent).pointerId;
      if (typeof pid === "number") {
        try {
          c.setPointerCapture(pid);
        } catch {
          // Capture is a nicety (panning past the edge); without it the drag
          // still works inside the view.
        }
      }
      c.focus({ preventScroll: true });
    });
    c.addEventListener("pointermove", (e) => {
      const d = this.drag;
      if (!d) {
        const hit = this.hitOf(e.target);
        this.setHover(hit.sel?.kind === "edge" ? { kind: "edge", edge: hit.sel.edge } : null);
        return;
      }
      const dx = e.clientX - d.x;
      const dy = e.clientY - d.y;
      if (!d.moved && Math.hypot(dx, dy) < CLICK_SLOP_PX) return;
      d.moved = true;
      c.dataset.panning = "";
      this.setView(panBy(this.view, dx, dy));
      d.x = e.clientX;
      d.y = e.clientY;
    });
    const end = (cancelled: boolean): void => {
      const d = this.drag;
      this.drag = null;
      delete c.dataset.panning;
      if (!d || d.moved || cancelled) return;
      this.select(d.background ? null : d.hit);
    };
    c.addEventListener("pointerup", () => end(false));
    c.addEventListener("pointercancel", () => end(true));
    c.addEventListener("pointerleave", () => {
      if (!this.drag) this.setHover(null);
    });
    c.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        const a = wheelAction(e, this.viewSize().h);
        if (a.kind === "zoom") this.zoomBy(a.factor, this.local(e));
        else this.setView(panBy(this.view, a.dx, a.dy));
      },
      { passive: false },
    );
    // WebKit's own pinch events (macOS); other engines never send them.
    c.addEventListener("gesturestart", (e) => {
      e.preventDefault();
      this.gestureScale = 1;
    });
    c.addEventListener("gesturechange", (e) => {
      e.preventDefault();
      const g = e as unknown as { scale: number; clientX: number; clientY: number };
      const f = gestureFactor(this.gestureScale, g.scale);
      this.gestureScale = g.scale;
      this.zoomBy(f, typeof g.clientX === "number" ? this.local(g) : undefined);
    });
    c.addEventListener("gestureend", (e) => e.preventDefault());
    c.addEventListener("keydown", (e) => {
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      const step = 40;
      const keys: Record<string, () => void> = {
        "+": () => this.zoomBy(1.25),
        "=": () => this.zoomBy(1.25),
        "-": () => this.zoomBy(1 / 1.25),
        "0": () => this.fit(),
        ArrowLeft: () => this.setView(panBy(this.view, step, 0)),
        ArrowRight: () => this.setView(panBy(this.view, -step, 0)),
        ArrowUp: () => this.setView(panBy(this.view, 0, step)),
        ArrowDown: () => this.setView(panBy(this.view, 0, -step)),
      };
      if (e.key === "Escape" && this.sel !== null) {
        // Clears the selection first; only a second Escape reaches the page
        // (where it means "back").
        e.preventDefault();
        e.stopPropagation();
        this.select(null);
        return;
      }
      const run = keys[e.key];
      if (!run) return;
      e.preventDefault();
      run();
    });
  }
}

function toggle(el: Element, attr: string, on: boolean): void {
  if (on) el.setAttribute(attr, "");
  else el.removeAttribute(attr);
}

function round(n: number, k = 10): number {
  return Math.round(n * k) / k;
}
