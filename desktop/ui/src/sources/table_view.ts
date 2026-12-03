// Draws a table section and metric values, from what `table.ts` and
// `metric.ts` read and computed: a compact table with a sticky label
// column inside a sideways scroller, sortable headers (buttons, so the
// keyboard sorts too), and metrics as value, change, target and trend.
// Every source string reaches the page as text (textContent or an
// attribute value), never as markup; colours come only from theme tokens;
// links are drawn by the caller's checked-link factory.

import { makeHScroller } from "../h_scroller";
import { metricParts, metricText, sparkPoints } from "./metric";
import { alignOf, cellMetric, cellText, LABEL_KEY, sortRows, type ReadCell, type SortState } from "./table";
import type { Badge, Link, Metric, Section, SectionRow, SectionTone, TableColumn } from "./types";
import { chipEl } from "./view_common";
import type { Chip, Tone } from "./prs_model";

const NS = "http://www.w3.org/2000/svg";
const SPARK_W = 48;
const SPARK_H = 14;

export const TABLE_CSS = `
.chappa-tbl-wrap{margin:2px 0 4px;}
.chappa-tbl-wrap .chappa-hscroll-track{display:block;}
.chappa-tbl{border-collapse:separate;border-spacing:0;font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text);}
.chappa-tbl th,.chappa-tbl td{padding:2px 10px 2px 0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:240px;vertical-align:baseline;border-bottom:1px solid var(--ui-divider);}
.chappa-tbl tr:last-child>*{border-bottom:0;}
.chappa-tbl thead th{color:var(--ui-text-muted);font-weight:600;font-size:var(--ui-size-caption);text-align:left;}
.chappa-tbl [data-align="right"]{text-align:right;}
.chappa-tbl [data-align="center"]{text-align:center;}
.chappa-tbl [data-width="narrow"]{max-width:90px;}
.chappa-tbl [data-width="wide"]{max-width:420px;}
.chappa-tbl .chappa-tbl-label{position:sticky;left:0;z-index:1;background:var(--ui-bg-raised);text-align:left;font-weight:400;color:var(--ui-text-muted);max-width:200px;}
.chappa-tbl .chappa-tbl-label[data-width="narrow"]{max-width:90px;}
.chappa-tbl .chappa-tbl-label[data-width="wide"]{max-width:420px;}
.chappa-tbl-label-text{overflow:hidden;text-overflow:ellipsis;}
.chappa-tbl-label .chappa-sec-links,.chappa-tbl-label .chappa-sv-chips{display:inline-flex;margin-left:6px;vertical-align:baseline;}
.chappa-tbl-sort{border:0;background:none;padding:0;color:inherit;font:inherit;cursor:pointer;}
.chappa-tbl-sort:hover{color:var(--ui-text-strong);}
.chappa-tbl-sort:focus-visible{outline:2px solid var(--ui-focus-ring);outline-offset:1px;}
.chappa-tbl-mark{display:inline-block;width:1em;color:var(--ui-text-faint);}
.chappa-tbl-notice{color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);}
.chappa-tbl [data-tone="ok"],.chappa-metric-change[data-tone="ok"]{color:var(--ui-ok);}
.chappa-tbl [data-tone="warn"],.chappa-metric-change[data-tone="warn"]{color:var(--ui-warn);}
.chappa-tbl [data-tone="bad"],.chappa-metric-change[data-tone="bad"]{color:var(--ui-danger);}
.chappa-tbl [data-tone="muted"],.chappa-metric-change[data-tone="muted"]{color:var(--ui-text-muted);}
.chappa-metric{display:inline-flex;align-items:baseline;gap:6px;white-space:nowrap;font-variant-numeric:tabular-nums;}
.chappa-metric-value{color:var(--ui-text);}
.chappa-metric-change{font-size:var(--ui-size-caption);color:var(--ui-text-secondary);}
.chappa-metric-trend{color:var(--ui-text-muted);}
.chappa-metric-spark{align-self:center;overflow:visible;}
.chappa-metric-spark polyline{fill:none;stroke:var(--ui-chart-1);stroke-width:1.25;stroke-linejoin:round;}
.chappa-metric-spark circle{fill:var(--ui-chart-1);}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = TABLE_CSS;
  document.head.appendChild(el);
}

function span(cls: string, text?: string): HTMLSpanElement {
  const el = document.createElement("span");
  el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

/** A small line of the trend values, the last one marked. */
function sparkline(values: readonly number[]): SVGSVGElement {
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("class", "chappa-metric-spark");
  svg.setAttribute("width", String(SPARK_W));
  svg.setAttribute("height", String(SPARK_H));
  svg.setAttribute("aria-hidden", "true");
  const pts = sparkPoints(values, SPARK_W, SPARK_H);
  const line = document.createElementNS(NS, "polyline");
  line.setAttribute("points", pts.map(([x, y]) => `${x},${y}`).join(" "));
  svg.appendChild(line);
  const [lx, ly] = pts[pts.length - 1];
  const dot = document.createElementNS(NS, "circle");
  dot.setAttribute("cx", String(lx));
  dot.setAttribute("cy", String(ly));
  dot.setAttribute("r", "1.8");
  svg.appendChild(dot);
  return svg;
}

/**
 * A metric: its value, the change against the baseline with an arrow (or
 * "≈" within the noise), or "target …" when there is only a target, then
 * the trend. `tone` (the source's) overrides the tone the numbers give.
 * `name` starts the spoken sentence ("p99 182 ms, up 12 ms …").
 */
export function metricEl(m: Metric, name: string, tone?: SectionTone): HTMLElement {
  injectStyles();
  const p = metricParts(m);
  const el = span("chappa-metric");
  const said = metricText(name, m);
  el.setAttribute("role", "img");
  el.setAttribute("aria-label", said);
  el.title = said;
  const shown = tone ?? p.tone;
  // Named apart from `data-tone` so a table cell's tone rule does not
  // colour the value too.
  if (shown) el.dataset.judged = shown;
  el.appendChild(span("chappa-metric-value", p.value));
  // The change (or the target) carries the colour; the value stays plain.
  const judged = p.change !== null ? `${p.mark} ${p.change}` : p.target;
  if (judged !== null) {
    const ch = span("chappa-metric-change", judged);
    if (p.change === null) ch.classList.add("chappa-metric-target");
    if (shown) ch.dataset.tone = shown;
    el.appendChild(ch);
  }
  if (Array.isArray(m.trend)) el.appendChild(sparkline(m.trend));
  else if (p.trendGlyph) el.appendChild(span("chappa-metric-trend", p.trendGlyph));
  return el;
}

/** What a table needs from the sections block. */
export interface TableOptions {
  section: Section;
  /** The rows drawn (the section's, plus its `more` rows while open). */
  rows: SectionRow[];
  sort: SortState | null;
  onSort: (key: string) => void;
  /** A source link as a button through the checked opener. */
  link: (l: Link) => HTMLElement;
}

/** The columns as drawn: the label first unless a column is keyed `label`. */
export function drawnColumns(columns: readonly TableColumn[]): TableColumn[] {
  return columns.some((c) => c.key === LABEL_KEY) ? [...columns] : [{ key: LABEL_KEY, label: "" }, ...columns];
}

const badgeChip = (b: Badge): Chip => ({ text: b.text, tone: (b.tone ?? "info") as Tone, ...(b.title ? { title: b.title } : {}) });

function labelCell(row: SectionRow, col: TableColumn, link: TableOptions["link"]): HTMLTableCellElement {
  const th = document.createElement("th");
  th.scope = "row";
  th.className = "chappa-tbl-label";
  if (col.width) th.dataset.width = col.width;
  const t = span("chappa-tbl-label-text", row.label);
  th.title = row.label;
  th.appendChild(t);
  if (row.links?.length) {
    const links = span("chappa-sec-links");
    for (const l of row.links) links.appendChild(link(l));
    th.appendChild(links);
  }
  if (row.badges?.length) {
    const chips = span("chappa-sv-chips");
    for (const b of row.badges) chips.appendChild(chipEl(badgeChip(b)));
    th.appendChild(chips);
  }
  return th;
}

function dataCell(row: SectionRow, col: TableColumn, align: string, link: TableOptions["link"]): HTMLTableCellElement {
  const td = document.createElement("td");
  td.dataset.col = col.key;
  td.dataset.align = align;
  if (col.width) td.dataset.width = col.width;
  const cell = row.cells?.[col.key] as ReadCell | undefined;
  if (cell) fillCell(td, cell, col, row.label, link);
  return td;
}

/**
 * Draw one read cell into `el` (a table cell, or a view row's cell): a
 * metric, a link through the caller's checked-link factory, a chip, or
 * text with its tone. `rowName` starts a metric's spoken sentence. Every
 * string goes in as text.
 */
export function fillCell(el: HTMLElement, cell: ReadCell, col: TableColumn, rowName: string, link: (l: Link) => HTMLElement): void {
  const metric = cellMetric(cell, col);
  if (metric) {
    el.appendChild(metricEl(metric, `${rowName} ${col.label}`.trim(), cell.tone));
    return;
  }
  const textOf = cellText(cell, col);
  if (cell.link) {
    el.appendChild(link(cell.text !== undefined ? { label: cell.text, url: cell.link.url } : cell.link));
  } else if (col.kind === "chip") {
    el.appendChild(chipEl({ text: textOf, tone: (cell.tone ?? "info") as Tone }));
  } else {
    el.textContent = textOf;
    if (cell.tone) el.dataset.tone = cell.tone;
  }
  el.title = textOf;
}

const SORT_WORD = { asc: "ascending", desc: "descending" } as const;

/** A table section's table, in a sideways scroller, and its notices;
 *  `dispose` when it is replaced. */
export function tableEl(o: TableOptions): { el: HTMLElement; dispose: () => void } {
  injectStyles();
  const wrap = document.createElement("div");
  wrap.className = "chappa-tbl-wrap";
  const scroller = makeHScroller(`${o.section.title} table`, { wheel: false });
  wrap.appendChild(scroller.el);
  const table = document.createElement("table");
  table.className = "chappa-tbl";
  scroller.track.appendChild(table);

  const columns = drawnColumns(o.section.columns ?? []);
  const aligns = columns.map((c) => alignOf(c, o.rows));
  const head = document.createElement("thead");
  const hr = document.createElement("tr");
  columns.forEach((c, i) => {
    const th = document.createElement("th");
    th.scope = "col";
    th.dataset.col = c.key;
    th.dataset.align = c.key === LABEL_KEY ? "left" : aligns[i];
    if (c.key === LABEL_KEY) th.classList.add("chappa-tbl-label");
    if (c.width) th.dataset.width = c.width;
    if (c.sortable) {
      const on = o.sort?.key === c.key ? o.sort.dir : null;
      th.setAttribute("aria-sort", on ? SORT_WORD[on] : "none");
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-tbl-sort";
      btn.appendChild(document.createTextNode(c.label));
      const mark = span("chappa-tbl-mark", on === "asc" ? "▲" : on === "desc" ? "▼" : "");
      mark.setAttribute("aria-hidden", "true");
      btn.appendChild(mark);
      btn.title = `Sort by ${c.label || "name"}`;
      btn.addEventListener("click", () => o.onSort(c.key));
      th.appendChild(btn);
    } else {
      th.textContent = c.label;
    }
    if (c.label) th.title = c.label;
    hr.appendChild(th);
  });
  head.appendChild(hr);
  table.appendChild(head);

  const body = document.createElement("tbody");
  for (const row of sortRows(o.rows, columns, o.sort)) {
    const tr = document.createElement("tr");
    columns.forEach((c, i) => tr.appendChild(c.key === LABEL_KEY ? labelCell(row, c, o.link) : dataCell(row, c, aligns[i], o.link)));
    body.appendChild(tr);
  }
  table.appendChild(body);
  scroller.update();

  for (const n of o.section.notices ?? []) {
    const note = document.createElement("div");
    note.className = "chappa-tbl-notice";
    note.textContent = n;
    wrap.appendChild(note);
  }
  return { el: wrap, dispose: scroller.dispose };
}
