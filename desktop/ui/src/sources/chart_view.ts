// Draws a section's time-series chart as inline SVG, from what `chart.ts`
// read and computed: grid and axes, bands, event windows and lines, the
// series, reference lines labelled at the right edge, event markers along
// the top, a crosshair with a tooltip, a legend that hides and shows
// series, and a "Show data" table. Every source string reaches the page as
// text (textContent or an attribute value), never as markup; colours come
// only from theme tokens; a link opens through the checked opener.
//
// The view keeps its own state across updates (hidden series, the
// crosshair's time, the open table, a pinned event) so a re-poll redraws
// without losing what the person was looking at.

import {
  chartSummary,
  clusters,
  compactNumber,
  nearestIndex,
  nudge,
  seriesPath,
  stops,
  tickLabel,
  timeDomain,
  timeTicks,
  valueAt,
  valueText,
  whenText,
  xScale,
  yAxis,
  yScale,
  type ReadChart,
} from "./chart";
import type { ChartEvent, ChartTone } from "./types";
import { openChecked, type SourceViewDeps } from "./view_common";

const NS = "http://www.w3.org/2000/svg";
/** Width used before the chart has been laid out (and in tests). */
const DEFAULT_WIDTH = 560;
const MIN_WIDTH = 200;
const DEFAULT_HEIGHT = 160;
/** Room above the plot for the event markers, and below it for the time labels. */
const PAD_TOP = 16;
const PAD_BOTTOM = 18;
/** Rough width of one character of axis text, for margins and cutting labels. */
const CHAR_PX = 6;
/** Event markers closer than this many px are drawn as one. */
export const CLUSTER_PX = 10;
/** Ref labels at least this far apart vertically. */
const REF_LABEL_GAP = 12;

export const CHART_CSS = `
.chappa-chart{display:flex;flex-direction:column;gap:4px;margin:2px 0 6px;min-width:0;}
.chappa-chart-plot{position:relative;min-width:0;outline:none;border-radius:var(--ui-radius-sm);}
.chappa-chart-plot:focus-visible{box-shadow:0 0 0 2px var(--ui-focus-ring);}
.chappa-chart-svg{display:block;overflow:hidden;}
.chappa-chart-svg text{font:var(--ui-size-micro) var(--ui-font-sans);fill:var(--ui-chart-axis);}
.chappa-chart-grid{stroke:var(--ui-chart-grid);stroke-width:1;shape-rendering:crispEdges;}
.chappa-chart-line{fill:none;stroke-width:1.5;stroke-linejoin:round;}
.chappa-chart-area{stroke:none;fill-opacity:var(--ui-chart-band-opacity);}
.chappa-chart-band,.chappa-chart-window{fill-opacity:var(--ui-chart-band-opacity);}
.chappa-chart-ref{stroke-width:1;}
.chappa-chart-ref[data-style="dashed"]{stroke-dasharray:4 3;}
.chappa-chart-event-line{stroke-width:1;stroke-dasharray:2 2;}
.chappa-chart-cross{stroke:var(--ui-chart-crosshair);stroke-width:1;}
.chappa-chart-svg text.chappa-chart-empty{fill:var(--ui-text-faint);font-size:var(--ui-size-small);}
.chappa-chart-marker{position:absolute;top:1px;transform:translateX(-50%);min-width:10px;height:12px;padding:0 3px;border:0;border-radius:3px;background:var(--chart-mark);color:var(--ui-text-on-fill);font:600 var(--ui-size-micro)/12px var(--ui-font-sans);cursor:pointer;}
.chappa-chart-marker:focus-visible{outline:2px solid var(--ui-focus-ring);outline-offset:1px;}
.chappa-chart-tip,.chappa-chart-pop{position:absolute;top:${PAD_TOP}px;z-index:2;max-width:280px;padding:5px 8px;border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);background:var(--ui-bg-menu);color:var(--ui-text);box-shadow:0 4px 12px var(--ui-shadow-menu);font:var(--ui-size-caption) var(--ui-font-sans);display:flex;flex-direction:column;gap:2px;}
.chappa-chart-tip{pointer-events:none;}
.chappa-chart-tip[hidden],.chappa-chart-pop[hidden]{display:none;}
.chappa-chart-tip-when{color:var(--ui-text-muted);}
.chappa-chart-tip-row{display:flex;gap:6px;align-items:center;white-space:nowrap;}
.chappa-chart-pop-label{font-weight:600;}
.chappa-chart-pop-detail{color:var(--ui-text-secondary);overflow-wrap:anywhere;}
.chappa-chart-pop-event+.chappa-chart-pop-event{border-top:1px solid var(--ui-divider);padding-top:3px;margin-top:2px;}
.chappa-chart-swatch{width:8px;height:8px;border-radius:2px;flex:none;background:var(--chart-sw);}
.chappa-chart-legend{display:flex;flex-wrap:wrap;gap:4px 12px;}
.chappa-chart-key{display:inline-flex;align-items:center;gap:5px;border:0;background:none;padding:0;color:var(--ui-text-secondary);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;}
.chappa-chart-key[aria-pressed="false"]{color:var(--ui-text-disabled);text-decoration:line-through;}
.chappa-chart-key[aria-pressed="false"] .chappa-chart-swatch{opacity:.35;}
.chappa-chart-notice{color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);}
.chappa-chart-datatoggle{align-self:flex-start;border:0;background:none;padding:0;color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;}
.chappa-chart-datatoggle:hover{color:var(--ui-text);}
.chappa-chart-data{max-height:240px;overflow:auto;}
.chappa-chart-data[hidden]{display:none;}
.chappa-chart-table{border-collapse:collapse;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text);}
.chappa-chart-table th,.chappa-chart-table td{padding:1px 12px 1px 0;text-align:left;white-space:nowrap;}
.chappa-chart-table th{color:var(--ui-text-muted);font-weight:600;}
.chappa-chart-sr{position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap;}
`;

let stylesInjected = false;
let clipIds = 0;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = CHART_CSS;
  document.head.appendChild(el);
}

/** The theme token a tone is drawn in. */
export function toneVar(tone: ChartTone): string {
  const token = { ok: "ok", warn: "warn", bad: "danger", muted: "text-faint", accent: "accent" }[tone];
  return `var(--ui-${token})`;
}

/** Each series' colour: its tone's, else the next palette entry (counted
 *  over every series, so hiding one does not recolour the others). */
export function seriesColours(c: ReadChart): Map<string, string> {
  const out = new Map<string, string>();
  let k = 0;
  for (const s of c.series) out.set(s.id, s.tone ? toneVar(s.tone) : `var(--ui-chart-${(k++ % 8) + 1})`);
  return out;
}

function svgEl<K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string | number>, parent?: Element): SVGElementTagNameMap[K] {
  const el = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  parent?.appendChild(el);
  return el;
}

function svgText(parent: Element, text: string, attrs: Record<string, string | number>): SVGTextElement {
  const t = svgEl("text", attrs, parent);
  t.textContent = text;
  return t;
}

function div(cls: string, parent?: Element): HTMLDivElement {
  const el = document.createElement("div");
  el.className = cls;
  parent?.appendChild(el);
  return el;
}

/** A label cut to `px` of axis text. */
function fit(text: string, px: number): string {
  const max = Math.max(1, Math.floor(px / CHAR_PX));
  return text.length > max ? `${text.slice(0, Math.max(1, max - 1))}…` : text;
}

interface Layout {
  width: number;
  height: number;
  left: number;
  right: number;
  top: number;
  bottom: number;
  domain: [number, number];
  x: (t: number) => number;
  /** Null when there is no y axis (nothing with a value). */
  y: ((v: number) => number) | null;
}

/** One marker on the top edge: the events it stands for. */
interface Marker {
  key: string;
  x: number;
  events: ChartEvent[];
}

export class ChartView {
  readonly el: HTMLElement;
  private readonly plot: HTMLDivElement;
  private readonly svg: SVGSVGElement;
  private readonly markers: HTMLDivElement;
  private readonly tip: HTMLDivElement;
  private readonly pop: HTMLDivElement;
  private readonly live: HTMLDivElement;
  private readonly legend: HTMLDivElement;
  private readonly notices: HTMLDivElement;
  private readonly dataToggle: HTMLButtonElement;
  private readonly data: HTMLDivElement;
  private readonly clipId = `chappa-chart-clip-${++clipIds}`;
  private chart: ReadChart | null = null;
  private sourceId = "";
  private layout: Layout | null = null;
  private colours = new Map<string, string>();
  private readonly hidden = new Set<string>();
  /** The crosshair's time; null when none is shown. */
  private cursor: number | null = null;
  /** The marker whose events stay open after a click. */
  private pinned: string | null = null;
  private showData = false;
  private observer: ResizeObserver | null = null;
  private lastWidth = 0;

  constructor(private readonly deps: SourceViewDeps) {
    injectStyles();
    this.el = div("chappa-chart");
    this.plot = div("chappa-chart-plot", this.el);
    this.plot.tabIndex = 0;
    // A group, not an image: the event markers inside are buttons.
    this.plot.setAttribute("role", "group");
    this.plot.setAttribute("aria-roledescription", "chart");
    this.svg = svgEl("svg", { class: "chappa-chart-svg", "aria-hidden": "true", focusable: "false" }, this.plot);
    this.markers = div("chappa-chart-markers", this.plot);
    this.tip = div("chappa-chart-tip", this.plot);
    this.tip.hidden = true;
    this.pop = div("chappa-chart-pop", this.plot);
    this.pop.hidden = true;
    this.live = div("chappa-chart-sr", this.el);
    this.live.setAttribute("aria-live", "polite");
    this.legend = div("chappa-chart-legend", this.el);
    this.notices = div("chappa-chart-notices", this.el);
    this.dataToggle = document.createElement("button");
    this.dataToggle.type = "button";
    this.dataToggle.className = "chappa-chart-datatoggle";
    this.dataToggle.addEventListener("click", () => {
      this.showData = !this.showData;
      this.paintData();
    });
    this.el.appendChild(this.dataToggle);
    this.data = div("chappa-chart-data", this.el);

    this.plot.addEventListener("mousemove", (e) => {
      // Over a marker or its events the box with the events is what counts.
      if ((e.target as Element | null)?.closest?.(".chappa-chart-marker, .chappa-chart-pop")) return;
      this.hover(e.clientX - this.plot.getBoundingClientRect().left);
    });
    this.plot.addEventListener("mouseleave", () => {
      if (document.activeElement !== this.plot) this.setCursor(null, false);
    });
    this.plot.addEventListener("keydown", (e) => this.key(e));
    this.plot.addEventListener("blur", () => this.setCursor(null, false));
    if (typeof ResizeObserver !== "undefined") {
      this.observer = new ResizeObserver(() => {
        if (this.plot.clientWidth && this.plot.clientWidth !== this.lastWidth) this.paint();
      });
      this.observer.observe(this.plot);
    }
  }

  /** Draw `chart` (as read); kept state survives where its ids still exist. */
  update(chart: ReadChart, sourceId: string): void {
    this.chart = chart;
    this.sourceId = sourceId;
    const ids = new Set(chart.series.map((s) => s.id));
    for (const id of [...this.hidden]) if (!ids.has(id)) this.hidden.delete(id);
    this.paint();
  }

  dispose(): void {
    this.observer?.disconnect();
    this.observer = null;
  }

  private paint(): void {
    const c = this.chart;
    if (!c) return;
    this.colours = seriesColours(c);
    this.plot.setAttribute("aria-label", chartSummary(c, this.hidden));
    this.paintSvg(c);
    this.paintMarkers(c);
    this.paintLegend(c);
    this.notices.textContent = "";
    for (const n of c.notices) div("chappa-chart-notice", this.notices).textContent = n;
    const st = stops(c, this.hidden);
    if (this.cursor !== null) {
      const i = nearestIndex(st, this.cursor);
      this.cursor = i < 0 ? null : st[i];
    }
    this.paintCursor(false);
    this.paintData();
  }

  private height(): number {
    const raw = typeof getComputedStyle === "function" ? getComputedStyle(this.el).getPropertyValue("--ui-chart-height") : "";
    const h = parseFloat(raw);
    return Number.isFinite(h) && h >= 80 ? h : DEFAULT_HEIGHT;
  }

  private paintSvg(c: ReadChart): void {
    const width = Math.max(MIN_WIDTH, this.plot.clientWidth || DEFAULT_WIDTH);
    this.lastWidth = this.plot.clientWidth;
    const height = this.height();
    const top = PAD_TOP;
    const bottom = height - PAD_BOTTOM;
    const axis = yAxis(c, this.hidden, Math.max(2, Math.floor((bottom - top) / 32)));
    const yLabels = (axis?.ticks ?? []).map(compactNumber);
    const left = Math.ceil(Math.max(3, ...yLabels.map((l) => l.length)) * CHAR_PX) + 8;
    const refLabels = c.refs.map((r) => `${r.label} ${valueText(r.value, c.unit)}`);
    const right = refLabels.length ? Math.round(Math.min(width * 0.35, Math.max(...refLabels.map((l) => l.length)) * CHAR_PX + 10)) : 8;
    const domain = timeDomain(c);
    const x = xScale(domain ?? [0, 1], left, width - right);
    const y = axis ? yScale(axis, top, bottom) : null;
    this.layout = { width, height, left, right: width - right, top, bottom, domain: domain ?? [0, 1], x, y };

    const svg = this.svg;
    svg.textContent = "";
    svg.setAttribute("width", String(width));
    svg.setAttribute("height", String(height));
    svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
    const clip = svgEl("clipPath", { id: this.clipId }, svgEl("defs", {}, svg));
    svgEl("rect", { x: left, y: top, width: Math.max(0, width - right - left), height: Math.max(0, bottom - top) }, clip);

    if (c.unit) svgText(svg, c.unit, { x: left - 6, y: 9, "text-anchor": "end", class: "chappa-chart-unit" });
    if (axis && y) {
      axis.ticks.forEach((v, i) => {
        const py = Math.round(y(v)) + 0.5;
        svgEl("line", { class: "chappa-chart-grid", x1: left, x2: width - right, y1: py, y2: py }, svg);
        svgText(svg, yLabels[i], { x: left - 6, y: py + 3, "text-anchor": "end", class: "chappa-chart-ytick" });
      });
    }
    if (domain) {
      const t = timeTicks(domain[0], domain[1], Math.max(1, Math.floor((width - right - left) / 80)));
      for (const tick of t.ticks) {
        const px = Math.round(x(tick)) + 0.5;
        svgEl("line", { class: "chappa-chart-grid", x1: px, x2: px, y1: bottom, y2: bottom + 3 }, svg);
        svgText(svg, tickLabel(tick, t.step), { x: px, y: height - 4, "text-anchor": "middle", class: "chappa-chart-xtick" });
      }
    }

    const body = svgEl("g", { "clip-path": `url(#${this.clipId})` }, svg);
    if (axis && y) {
      for (const b of c.bands) {
        if (b.to < axis.min || b.from > axis.max) continue;
        const y1 = y(Math.min(b.to, axis.max));
        const y2 = y(Math.max(b.from, axis.min));
        const rect = svgEl("rect", { class: "chappa-chart-band", x: left, y: y1, width: width - right - left, height: Math.max(1, y2 - y1), style: `fill:${toneVar(b.tone ?? "muted")}` }, body);
        svgEl("title", {}, rect).textContent = `${b.label}: ${valueText(b.from, c.unit)} to ${valueText(b.to, c.unit)}`;
        svgText(body, b.label, { x: left + 4, y: y1 + 10, class: "chappa-chart-band-label" });
      }
    }
    if (domain) {
      for (const e of c.events) {
        if (e.end === undefined || e.end < domain[0] || e.t > domain[1]) continue;
        const x1 = x(Math.max(e.t, domain[0]));
        const x2 = x(Math.min(e.end, domain[1]));
        svgEl("rect", { class: "chappa-chart-window", x: x1, y: top, width: Math.max(1, x2 - x1), height: bottom - top, style: `fill:${toneVar(e.tone ?? "accent")}` }, body);
      }
      for (const e of c.events) {
        if (e.t < domain[0] || e.t > domain[1]) continue;
        const px = x(e.t);
        svgEl("line", { class: "chappa-chart-event-line", x1: px, x2: px, y1: top, y2: bottom, style: `stroke:${toneVar(e.tone ?? "accent")}` }, body);
      }
    }
    const shown = c.series.filter((s) => !this.hidden.has(s.id));
    if (axis && y && domain) {
      const base = y(axis.scale === "linear" && axis.min <= 0 && axis.max >= 0 ? 0 : axis.min);
      for (const s of shown) {
        const colour = this.colours.get(s.id)!;
        const p = seriesPath(s.points, x, y, s.style, base);
        const g = svgEl("g", { class: "chappa-chart-series", "data-series": s.id }, body);
        if (p.area) svgEl("path", { class: "chappa-chart-area", d: p.area, style: `fill:${colour}` }, g);
        if (p.line) svgEl("path", { class: "chappa-chart-line", d: p.line, style: `stroke:${colour}` }, g);
        for (const [cx, cy] of p.dots) svgEl("circle", { class: "chappa-chart-dot", cx, cy, r: 2, style: `fill:${colour}` }, g);
      }
    }
    if (axis && y) {
      const inside = c.refs.map((r, i) => ({ r, i })).filter(({ r }) => r.value >= axis.min && r.value <= axis.max);
      const rows = nudge(inside.map(({ r }) => y(r.value) + 3), REF_LABEL_GAP, top + 3, bottom + 3);
      inside.forEach(({ r, i }, k) => {
        const py = y(r.value);
        const colour = toneVar(r.tone ?? "muted");
        const line = svgEl("line", { class: "chappa-chart-ref", "data-style": r.style, x1: left, x2: width - right, y1: py, y2: py, style: `stroke:${colour}` }, svg);
        svgEl("title", {}, line).textContent = refLabels[i];
        const row = rows[k];
        if (row !== null) svgText(svg, fit(refLabels[i], right - 6), { x: width - right + 4, y: row, class: "chappa-chart-ref-label" });
      });
    }
    if (shown.length === 0) {
      const what = c.series.length === 0 ? "No data" : "Every series is hidden";
      svgText(svg, what, { x: (left + width - right) / 2, y: (top + bottom) / 2, "text-anchor": "middle", class: "chappa-chart-empty" });
    }
    svgEl("g", { class: "chappa-chart-crosshair" }, svg);
  }

  // ---- events ---------------------------------------------------------------

  private markerList(c: ReadChart): Marker[] {
    const l = this.layout;
    if (!l || !timeDomain(c)) return [];
    const inside = c.events.filter((e) => e.t >= l.domain[0] && e.t <= l.domain[1]);
    const xs = inside.map((e) => l.x(e.t));
    return clusters(xs, CLUSTER_PX).map((idx) => {
      const events = idx.map((i) => inside[i]);
      return { key: `${events[0].t}:${events.length}`, x: (xs[idx[0]] + xs[idx[idx.length - 1]]) / 2, events };
    });
  }

  private paintMarkers(c: ReadChart): void {
    // A re-poll redraws the markers: the one that had focus gets it back.
    const active = document.activeElement as HTMLElement | null;
    const focusedKey = active && this.markers.contains(active) ? active.dataset.key : undefined;
    this.markers.textContent = "";
    const list = this.markerList(c);
    if (this.pinned && !list.some((m) => m.key === this.pinned)) this.pinned = null;
    for (const m of list) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-chart-marker";
      btn.dataset.key = m.key;
      btn.style.left = `${m.x}px`;
      btn.style.setProperty("--chart-mark", toneVar(markerTone(m.events)));
      btn.textContent = m.events.length > 1 ? String(m.events.length) : "";
      btn.setAttribute(
        "aria-label",
        m.events.length === 1 ? `Event: ${m.events[0].label}, ${whenText(m.events[0].t)}` : `${m.events.length} events: ${m.events.map((e) => e.label).join(", ")}`,
      );
      btn.setAttribute("aria-expanded", String(this.pinned === m.key));
      btn.addEventListener("mouseenter", () => this.pinned === null && this.showEvents(m));
      btn.addEventListener("focus", () => this.pinned === null && this.showEvents(m));
      btn.addEventListener("mouseleave", () => this.pinned === null && this.hideEvents());
      btn.addEventListener("blur", (e) => {
        if (this.pinned === null && !this.pop.contains(e.relatedTarget as Node | null)) this.hideEvents();
      });
      btn.addEventListener("click", () => {
        this.pinned = this.pinned === m.key ? null : m.key;
        for (const b of this.markers.querySelectorAll<HTMLElement>(".chappa-chart-marker")) b.setAttribute("aria-expanded", String(b.dataset.key === this.pinned));
        if (this.pinned) this.showEvents(m);
        else this.hideEvents();
      });
      this.markers.appendChild(btn);
    }
    const pinned = list.find((m) => m.key === this.pinned);
    if (pinned) this.showEvents(pinned);
    else this.hideEvents();
    if (focusedKey) ([...this.markers.children] as HTMLElement[]).find((b) => b.dataset.key === focusedKey)?.focus();
  }

  private showEvents(m: Marker): void {
    this.pop.textContent = "";
    for (const e of m.events) {
      const item = div("chappa-chart-pop-event", this.pop);
      div("chappa-chart-pop-label", item).textContent = e.label;
      div("chappa-chart-tip-when", item).textContent = e.end !== undefined ? `${whenText(e.t)} to ${whenText(e.end)}` : whenText(e.t);
      if (e.detail) div("chappa-chart-pop-detail", item).textContent = e.detail;
      if (e.link) {
        const link = e.link;
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "chappa-sec-link chappa-chart-pop-link";
        btn.textContent = link.label;
        btn.title = `Open ${link.url}`;
        btn.addEventListener("mousedown", (ev) => ev.preventDefault());
        btn.addEventListener("click", () => openChecked(this.deps, this.sourceId, link.url));
        item.appendChild(btn);
      }
    }
    this.place(this.pop, m.x);
    this.pop.hidden = false;
  }

  private hideEvents(): void {
    this.pop.hidden = true;
    this.pop.textContent = "";
  }

  /** Put a floating box beside column `x`, on the side with more room. */
  private place(box: HTMLElement, x: number): void {
    const width = this.layout?.width ?? DEFAULT_WIDTH;
    if (x > width / 2) {
      box.style.left = "";
      box.style.right = `${Math.max(0, width - x + 8)}px`;
    } else {
      box.style.right = "";
      box.style.left = `${x + 8}px`;
    }
  }

  // ---- crosshair --------------------------------------------------------------

  private hover(px: number): void {
    const l = this.layout;
    const c = this.chart;
    if (!l || !c || px < l.left || px > l.right) return;
    const t = l.domain[0] + ((px - l.left) / (l.right - l.left || 1)) * (l.domain[1] - l.domain[0]);
    const st = stops(c, this.hidden);
    const i = nearestIndex(st, t);
    if (i >= 0) this.setCursor(st[i], false);
  }

  private key(e: KeyboardEvent): void {
    const c = this.chart;
    if (e.key === "Escape" && this.pinned !== null) {
      // Close the open events and give focus back to their marker.
      e.preventDefault();
      const key = this.pinned;
      this.pinned = null;
      this.hideEvents();
      const marker = ([...this.markers.children] as HTMLElement[]).find((b) => b.dataset.key === key);
      marker?.setAttribute("aria-expanded", "false");
      marker?.focus();
      return;
    }
    if (!c || e.target !== this.plot) return;
    const st = stops(c, this.hidden);
    if (e.key === "Escape") {
      if (this.cursor === null) return;
      e.preventDefault();
      this.setCursor(null, true);
      return;
    }
    if (st.length === 0 || !["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
    e.preventDefault();
    const at = this.cursor === null ? -1 : nearestIndex(st, this.cursor);
    let next: number;
    if (e.key === "Home") next = 0;
    else if (e.key === "End") next = st.length - 1;
    else if (at < 0) next = e.key === "ArrowLeft" ? st.length - 1 : 0;
    else next = Math.min(st.length - 1, Math.max(0, at + (e.key === "ArrowLeft" ? -1 : 1)));
    this.setCursor(st[next], true);
  }

  private setCursor(t: number | null, speak: boolean): void {
    if (t === this.cursor && !speak) return;
    this.cursor = t;
    this.paintCursor(speak);
  }

  /** The crosshair line, its dots, and the tooltip for {@link cursor}. */
  private paintCursor(speak: boolean): void {
    const g = this.svg.querySelector(".chappa-chart-crosshair");
    const c = this.chart;
    const l = this.layout;
    if (g) g.textContent = "";
    if (!c || !l || this.cursor === null) {
      this.tip.hidden = true;
      this.tip.textContent = "";
      if (speak) this.live.textContent = "";
      return;
    }
    const t = this.cursor;
    const px = l.x(t);
    if (g) svgEl("line", { class: "chappa-chart-cross", x1: px, x2: px, y1: l.top, y2: l.bottom }, g);
    this.tip.textContent = "";
    div("chappa-chart-tip-when", this.tip).textContent = whenText(t);
    const spoken = [whenText(t)];
    for (const s of c.series) {
      if (this.hidden.has(s.id)) continue;
      const v = valueAt(s, t);
      const colour = this.colours.get(s.id)!;
      if (g && l.y && v !== null) svgEl("circle", { class: "chappa-chart-cross-dot", cx: px, cy: l.y(v), r: 3, style: `fill:${colour}` }, g);
      const row = div("chappa-chart-tip-row", this.tip);
      row.dataset.series = s.id;
      const sw = document.createElement("span");
      sw.className = "chappa-chart-swatch";
      sw.style.setProperty("--chart-sw", colour);
      const label = document.createElement("span");
      label.textContent = s.label;
      const value = document.createElement("b");
      value.textContent = v === null ? "–" : valueText(v, c.unit);
      row.append(sw, label, value);
      spoken.push(`${s.label} ${value.textContent}`);
    }
    for (const e of c.events) {
      const near = Math.abs(l.x(e.t) - px) <= CLUSTER_PX / 2 || (e.end !== undefined && e.t <= t && t <= e.end);
      if (!near) continue;
      const row = div("chappa-chart-tip-row chappa-chart-tip-event", this.tip);
      row.textContent = `▲ ${e.label}`;
      spoken.push(e.label);
    }
    this.place(this.tip, px);
    this.tip.hidden = false;
    if (speak) this.live.textContent = spoken.join(", ");
  }

  // ---- legend and data table --------------------------------------------------

  private paintLegend(c: ReadChart): void {
    this.legend.textContent = "";
    for (const s of c.series) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-chart-key";
      btn.dataset.series = s.id;
      btn.setAttribute("aria-pressed", String(!this.hidden.has(s.id)));
      btn.title = this.hidden.has(s.id) ? `Show ${s.label}` : `Hide ${s.label}`;
      const sw = document.createElement("span");
      sw.className = "chappa-chart-swatch";
      sw.style.setProperty("--chart-sw", this.colours.get(s.id)!);
      const label = document.createElement("span");
      label.textContent = s.label;
      btn.append(sw, label);
      btn.addEventListener("click", () => {
        if (this.hidden.has(s.id)) this.hidden.delete(s.id);
        else this.hidden.add(s.id);
        this.paint();
        ([...this.legend.children] as HTMLElement[]).find((b) => b.dataset.series === s.id)?.focus();
      });
      this.legend.appendChild(btn);
    }
  }

  private paintData(): void {
    const c = this.chart;
    const has = !!c && c.series.length > 0;
    this.dataToggle.hidden = !has;
    this.dataToggle.textContent = this.showData ? "Hide data" : "Show data";
    this.dataToggle.setAttribute("aria-expanded", String(this.showData));
    this.data.textContent = "";
    this.data.hidden = !this.showData || !has;
    if (!c || !has || !this.showData) return;
    const shown = c.series.filter((s) => !this.hidden.has(s.id));
    const table = document.createElement("table");
    table.className = "chappa-chart-table";
    const head = table.createTHead().insertRow();
    const th = (text: string): void => {
      const cell = document.createElement("th");
      cell.scope = "col";
      cell.textContent = text;
      head.appendChild(cell);
    };
    th("Time");
    for (const s of shown) th(c.unit ? `${s.label} (${c.unit})` : s.label);
    const byTime = shown.map((s) => new Map(s.points.map((p) => [p[0], p[1]])));
    const body = table.createTBody();
    for (const t of stops(c, this.hidden)) {
      const row = body.insertRow();
      row.insertCell().textContent = whenText(t);
      for (const m of byTime) {
        const v = m.get(t);
        row.insertCell().textContent = v === undefined || v === null ? "–" : compactNumber(v);
      }
    }
    this.data.appendChild(table);
  }
}

const TONE_RANK: Record<ChartTone, number> = { bad: 4, warn: 3, accent: 2, ok: 1, muted: 0 };

/** A marker's tone: its event's, or the most urgent of a cluster's. */
function markerTone(events: ChartEvent[]): ChartTone {
  return events.map((e) => e.tone ?? "accent").reduce((a, b) => (TONE_RANK[b] > TONE_RANK[a] ? b : a));
}
