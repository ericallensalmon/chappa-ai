// What a source declares about how its Work or PRs view looks, and the
// parts that draw it: the view's header actions, a table layout (columns,
// widths, alignment, sortable headers, a starting order) and up to two
// primary item actions drawn on every row.
//
// Everything here is presentation read leniently from the manifest (Rust
// hands it over as `SourceViewInfoDto.layout`): a value this build does not
// know falls back to the default, and an old manifest draws exactly as
// before. The cells reuse the table section's reading, drawing and sort
// (`table.ts`, `table_view.ts`), so one sort behaviour runs across the app.
// Actions are never decided here: header and row buttons are `ActionsCell`s,
// filled from Rust's verdicts and run through `runAction`.

import type * as ipc from "../ipc";
import type { ActionTarget } from "./needs_you";
import { linkButton } from "./sections";
import { cellText, nextSort, readCell, readColumns, readSort, sortRows, type ReadCell, type SortState } from "./table";
import { fillCell } from "./table_view";
import type { Link, SectionRow, SectionTone, TableColumn } from "./types";
import type { SourceViewDeps } from "./view_common";

/** The most item actions a view draws on each row. */
export const PRIMARY_MAX = 2;

/** A view's declared look. */
export interface ViewLayout {
  /** Draw `columns` instead of the view's built-in list. */
  table: boolean;
  columns: TableColumn[];
  /** The starting order (one of `columns`), or none: as sent. */
  sort: SortState | null;
  /** Item action ids drawn on every row that offers them. */
  primary: string[];
}

export const LIST_LAYOUT: ViewLayout = { table: false, columns: [], sort: null, primary: [] };

/** What this module needs to know of a listed source. */
export type LayoutSource = Pick<ipc.SourceDto, "id" | "label"> & {
  trusted?: boolean;
  views?: readonly Pick<ipc.SourceViewInfoDto, "name" | "headerActions" | "layout">[];
};

const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;

/** Distinct non-empty strings, at most `max`. */
function ids(v: unknown, max: number): string[] {
  const out: string[] = [];
  for (const x of Array.isArray(v) ? v : []) {
    const id = typeof x === "string" ? x.trim() : "";
    if (id !== "" && !out.includes(id)) out.push(id);
    if (out.length === max) break;
  }
  return out;
}

/** A declared layout read leniently: a table needs one usable column;
 *  `primary` keeps its first {@link PRIMARY_MAX} distinct ids. */
export function readViewLayout(v: unknown): ViewLayout {
  const o = obj(v);
  if (!o) return LIST_LAYOUT;
  const primary = ids(o.primary, PRIMARY_MAX);
  const { columns } = readColumns(o.columns);
  if (o.table !== true || columns.length === 0) return { ...LIST_LAYOUT, primary };
  return { table: true, columns, sort: readSort(o.sort, columns), primary };
}

function viewInfo(sources: readonly LayoutSource[] | undefined, sourceId: string, view: string) {
  return sources?.find((s) => s.id === sourceId)?.views?.find((v) => v.name === view);
}

/** One source's declared look of `view`. */
export function sourceLayout(sources: readonly LayoutSource[] | undefined, sourceId: string, view: string): ViewLayout {
  return readViewLayout(viewInfo(sources, sourceId, view)?.layout);
}

/**
 * The table the view draws: that of the first listed source, among those
 * shown, whose view declares one (the others' rows fill the same columns
 * from their own fields), else the built-in list.
 */
export function shownLayout(sources: readonly LayoutSource[] | undefined, shownIds: readonly string[], view: string): ViewLayout {
  for (const s of sources ?? []) {
    if (!shownIds.includes(s.id)) continue;
    const layout = sourceLayout(sources, s.id, view);
    if (layout.table) return { ...layout, primary: [] };
  }
  return LIST_LAYOUT;
}

/** The primary action ids `sourceId` declares for `view`. */
export function primaryOf(sources: readonly LayoutSource[] | undefined, sourceId: string, view: string): string[] {
  return sourceLayout(sources, sourceId, view).primary;
}

/** The view header's action targets: each shown source whose view declares
 *  header actions, asked for its own (`key` null), only those ids. A shown
 *  entry's `own` ids (the actions its answer offers the whole view, as an
 *  Environment answer's top-level `actions`) join them after the declared
 *  ones. */
export function headerTargets(
  sources: readonly LayoutSource[] | undefined,
  shown: readonly { sourceId: string; sourceLabel: string; own?: readonly string[] }[],
  view: string,
): (ActionTarget & { only: string[] })[] {
  const out: (ActionTarget & { only: string[] })[] = [];
  for (const p of shown) {
    if (out.some((t) => t.sourceId === p.sourceId)) continue;
    const only = ids([...ids(viewInfo(sources, p.sourceId, view)?.headerActions, Infinity), ...(p.own ?? [])], Infinity);
    if (only.length) out.push({ sourceId: p.sourceId, sourceLabel: p.sourceLabel, view, key: null, only });
  }
  return out;
}

/** The primary ids a row of `sourceId` offers: declared, and among the
 *  row's own action ids (a row without them asks Rust nothing). */
export function offeredPrimary(primary: readonly string[], actionIds: readonly string[]): string[] {
  return primary.filter((id) => actionIds.includes(id));
}

// ---- cells -------------------------------------------------------------------

/** Plain text as a cell; null for nothing. */
export const textCell = (t: string | null | undefined, tone?: SectionTone): ReadCell | null =>
  t ? { text: t, ...(tone ? { tone } : {}) } : null;

/** A timestamp as a cell: its text (a `date` column formats it) and its
 *  time, which it sorts by. */
export function dateCell(utc: string | null | undefined): ReadCell | null {
  if (!utc) return null;
  const t = Date.parse(utc);
  return Number.isFinite(t) ? { text: utc, sort: t } : { text: utc };
}

/** A link as a cell. */
export const linkCell = (url: string | null | undefined, label = "Open"): ReadCell | null => (url ? { text: label, link: { label, url } } : null);

/**
 * A row's cells for `columns`: the row's own `cells` (as a source sent
 * them, read like a table section's) first, else the built-in field of the
 * same key. Only own keys count, and the result has no prototype, so a
 * column keyed `constructor` or `__proto__` finds nothing it was not sent.
 */
export function rowCells(columns: readonly TableColumn[], builtin: Record<string, ReadCell | null>, own: unknown): Record<string, ReadCell> {
  const has = (o: object, k: string): boolean => Object.prototype.hasOwnProperty.call(o, k);
  const sent = obj(own);
  const out = Object.create(null) as Record<string, ReadCell>;
  for (const c of columns) {
    const mine = sent && has(sent, c.key) ? readCell(sent[c.key]) : null;
    const cell = mine ?? (has(builtin, c.key) ? builtin[c.key] : null);
    if (cell) out[c.key] = cell;
  }
  return out;
}

/** `rows` in the table's order (a copy), by the cells `cellsOf` gives;
 *  the shared stable sort, rows without the cell last. */
export function sortByCells<T>(rows: readonly T[], columns: readonly TableColumn[], sort: SortState | null, cellsOf: (r: T) => { label: string; cells: Record<string, ReadCell> }): T[] {
  if (!sort) return [...rows];
  const wrapped = rows.map((r) => ({ ...cellsOf(r), ref: r }) as SectionRow & { ref: T });
  return sortRows(wrapped, columns, sort).map((w) => w.ref);
}

export { nextSort };

// ---- drawing -----------------------------------------------------------------

/** The CSS grid track of a column width hint. */
function track(c: TableColumn): string {
  return c.width === "narrow" ? "minmax(56px,.6fr)" : c.width === "wide" ? "minmax(200px,3fr)" : "minmax(90px,1fr)";
}

/** The rows' grid template: the columns, then the actions column. */
export function gridColumns(columns: readonly TableColumn[], acts: string): string {
  return [...columns.map(track), acts].join(" ");
}

/** The columns kept beside an open detail. */
export const NARROW_COLUMNS = 3;

/** The column a row's title button sits in: `title`, else the first. */
export function titleColumn(columns: readonly TableColumn[]): string {
  return columns.some((c) => c.key === "title") ? "title" : (columns[0]?.key ?? "");
}

const SORT_WORD = { asc: "ascending", desc: "descending" } as const;

/** The header row: sortable columns are buttons (so the keyboard sorts
 *  too) cycling ascending, descending, as sent. */
export function layoutHead(columns: readonly TableColumn[], sort: SortState | null, onSort: (key: string) => void): HTMLElement {
  const head = document.createElement("div");
  head.className = "chappa-dt-cols chappa-lt-cols";
  head.setAttribute("role", "row");
  columns.forEach((c, i) => {
    const h = document.createElement("div");
    h.setAttribute("role", "columnheader");
    h.dataset.col = c.key;
    if (i >= NARROW_COLUMNS) h.classList.add("chappa-lt-extra");
    if (c.align) h.dataset.align = c.align;
    if (c.sortable) {
      const on = sort?.key === c.key ? sort.dir : null;
      h.setAttribute("aria-sort", on ? SORT_WORD[on] : "none");
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-lt-sort";
      btn.textContent = c.label;
      const mark = document.createElement("span");
      mark.className = "chappa-lt-mark";
      mark.setAttribute("aria-hidden", "true");
      mark.textContent = on === "asc" ? "▲" : on === "desc" ? "▼" : "";
      btn.appendChild(mark);
      btn.title = `Sort by ${c.label}`;
      btn.addEventListener("click", () => onSort(c.key));
      h.appendChild(btn);
    } else {
      h.textContent = c.label;
    }
    head.appendChild(h);
  });
  head.appendChild(document.createElement("div"));
  return head;
}

/** One row of a table layout: a cell per column (the title one holds the
 *  button that opens the row, so Tab and Enter reach it as in the list),
 *  then the actions cell the view fills. */
export interface LayoutRow {
  el: HTMLElement;
  title: HTMLButtonElement;
  /** Under the title (a PR's author and branches, its why line). */
  sub: HTMLElement;
  acts: HTMLElement;
  sig: string;
}

export function layoutRow(cls: string): LayoutRow {
  const el = document.createElement("div");
  el.className = `chappa-dt-row ${cls}`;
  el.setAttribute("role", "row");
  const title = document.createElement("button");
  title.type = "button";
  title.className = "chappa-dt-main chappa-sv-title";
  const sub = document.createElement("div");
  sub.className = "chappa-lt-sub";
  const acts = document.createElement("div");
  acts.className = "chappa-dt-cell chappa-dt-acts";
  acts.setAttribute("role", "cell");
  return { el, title, sub, acts, sig: "" };
}

/**
 * Paint a layout row's cells (its actions cell is the view's). Untouched
 * when nothing it shows changed, so focus inside it survives a poll.
 */
export function paintLayoutRow(
  r: LayoutRow,
  columns: readonly TableColumn[],
  cells: Record<string, ReadCell>,
  name: string,
  sub: readonly string[],
  link: (l: Link) => HTMLElement,
): void {
  const sig = JSON.stringify([columns, cells, name, sub]);
  if (sig === r.sig) return;
  r.sig = sig;
  const titleKey = titleColumn(columns);
  r.el.textContent = "";
  columns.forEach((c, i) => {
    const td = document.createElement("div");
    td.className = "chappa-dt-cell chappa-lt-cell";
    td.setAttribute("role", "cell");
    td.dataset.col = c.key;
    if (c.align) td.dataset.align = c.align;
    else if (c.kind === "number" || c.kind === "metric") td.dataset.align = "right";
    if (i >= NARROW_COLUMNS) td.classList.add("chappa-lt-extra");
    const cell = cells[c.key];
    if (c.key === titleKey) {
      const shown = cell ? cellText(cell, c) : "";
      r.title.textContent = shown || name;
      r.title.title = shown || name;
      td.appendChild(r.title);
      r.sub.textContent = "";
      for (const line of sub) {
        const l = document.createElement("div");
        l.className = "chappa-lt-subline";
        l.textContent = line;
        l.title = line;
        r.sub.appendChild(l);
      }
      td.appendChild(r.sub);
    } else if (cell) {
      const inner = document.createElement("div");
      inner.className = "chappa-lt-value";
      fillCell(inner, cell, c, name, link);
      td.appendChild(inner);
    }
    r.el.appendChild(td);
  });
  r.el.appendChild(r.acts);
}

/** A cell's link button, opened through the checked opener. */
export function cellLink(deps: SourceViewDeps, sourceId: string): (l: Link) => HTMLElement {
  return (l) => linkButton(deps, sourceId, l);
}

export const VIEW_LAYOUT_CSS = `
.chappa-source-view[data-view] .chappa-dt[data-layout="table"]{--dt-cols:var(--lt-cols);}
.chappa-source-view[data-view] .chappa-work-split.has-detail .chappa-dt[data-layout="table"]{--dt-cols:var(--lt-cols-narrow);}
.chappa-work-split.has-detail .chappa-dt[data-layout="table"] .chappa-lt-extra{display:none;}
.chappa-lt-cols [data-align="right"],.chappa-lt-cell[data-align="right"]{text-align:right;align-items:flex-end;}
.chappa-lt-cols [data-align="center"],.chappa-lt-cell[data-align="center"]{text-align:center;align-items:center;}
.chappa-lt-sort{border:0;background:none;padding:0;color:inherit;font:inherit;letter-spacing:inherit;cursor:pointer;}
.chappa-lt-sort:hover{color:var(--ui-text-strong);}
.chappa-lt-sort:focus-visible{outline:2px solid var(--ui-focus-ring);outline-offset:1px;}
.chappa-lt-mark{display:inline-block;width:1em;color:var(--ui-text-faint);}
.chappa-lt-value{max-width:100%;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-lt-value[data-tone="ok"]{color:var(--ui-ok);}
.chappa-lt-value[data-tone="warn"]{color:var(--ui-warn);}
.chappa-lt-value[data-tone="bad"]{color:var(--ui-danger);}
.chappa-lt-value[data-tone="muted"]{color:var(--ui-text-muted);}
.chappa-lt-sub:empty{display:none;}
.chappa-lt-sub{max-width:100%;min-width:0;}
.chappa-lt-subline{font:var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
`;

let stylesInjected = false;

/** Add {@link VIEW_LAYOUT_CSS} to the page once. */
export function injectViewLayoutStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = VIEW_LAYOUT_CSS;
  document.head.appendChild(el);
}
