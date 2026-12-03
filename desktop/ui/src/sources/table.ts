// A table section as data: the lenient reader of its columns, cells and
// starting order (with the caps), and the plain logic its drawing needs:
// each cell's text, a column's alignment, and the sort. Nothing here
// touches the DOM; `table_view` draws what these functions compute.

import { whenText } from "./chart";
import { formatValue, readMetric } from "./metric";
import { oneLine } from "./prs_model";
import type { Link, Metric, SectionRow, SectionTone, TableColumn } from "./types";

export const COLUMNS_MAX = 12;
export const ROWS_MAX = 200;
/** A cell's text is one line; past this it is cut (the tooltip has it all). */
export const CELL_TEXT_MAX = 500;
const LABEL_MAX = 80;

/** A cell as read: always an object, only checked fields. */
export interface ReadCell {
  text?: string;
  value?: number;
  unit?: string;
  tone?: SectionTone;
  link?: Link;
  metric?: Metric;
  sort?: string | number;
}

export type SortState = { key: string; dir: "asc" | "desc" };

/** The key of the column that holds the row label. */
export const LABEL_KEY = "label";

const ALIGNS: ReadonlySet<string> = new Set(["left", "right", "center"]);
const KINDS: ReadonlySet<string> = new Set(["text", "number", "metric", "date", "link", "chip", "user"]);
const WIDTHS: ReadonlySet<string> = new Set(["auto", "narrow", "wide"]);
const TONES: ReadonlySet<string> = new Set(["ok", "warn", "bad", "muted"]);

const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** One line of text, cut at `max` characters with an ellipsis. */
function text(v: unknown, max: number): string | null {
  const s = typeof v === "string" ? oneLine(v) : "";
  if (s === "") return null;
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

/**
 * A table's columns read leniently: a column needs a non-empty string key
 * (the first of two with the same key stands); its label defaults to the
 * key; unknown `align` / `kind` / `width` values are left out. Over
 * {@link COLUMNS_MAX} the first ones are kept and `notice` says so.
 */
export function readColumns(v: unknown): { columns: TableColumn[]; notice: string | null } {
  const columns: TableColumn[] = [];
  for (const raw of list(v)) {
    const c = obj(raw);
    const key = typeof c?.key === "string" && c.key !== "" ? c.key : null;
    if (!c || key === null || columns.some((x) => x.key === key)) continue;
    const str = (f: unknown, set: ReadonlySet<string>): string | null => (typeof f === "string" && set.has(f) ? f : null);
    const align = str(c.align, ALIGNS);
    const kind = str(c.kind, KINDS);
    const width = str(c.width, WIDTHS);
    columns.push({
      key,
      label: text(c.label, LABEL_MAX) ?? text(key, LABEL_MAX) ?? "",
      ...(align ? { align: align as TableColumn["align"] } : {}),
      ...(kind ? { kind: kind as TableColumn["kind"] } : {}),
      ...(width ? { width: width as TableColumn["width"] } : {}),
      ...(c.sortable === true ? { sortable: true } : {}),
    });
  }
  if (columns.length <= COLUMNS_MAX) return { columns, notice: null };
  return { columns: columns.slice(0, COLUMNS_MAX), notice: `Showing ${COLUMNS_MAX} of ${columns.length} columns.` };
}

function readLink(v: unknown): Link | null {
  const l = obj(v);
  const url = typeof l?.url === "string" && l.url !== "" ? l.url : null;
  return url ? { label: text(l!.label, LABEL_MAX) ?? url, url } : null;
}

/** One cell read leniently: a string is its text, a finite number its
 *  value; an object keeps the fields that check out. A cell with nothing
 *  left to show or sort by is null. */
export function readCell(v: unknown): ReadCell | null {
  if (typeof v === "string") {
    const t = text(v, CELL_TEXT_MAX);
    return t === null ? null : { text: t };
  }
  if (typeof v === "number") return Number.isFinite(v) ? { value: v } : null;
  const c = obj(v);
  if (!c) return null;
  const out: ReadCell = {};
  const t = text(c.text, CELL_TEXT_MAX);
  if (t !== null) out.text = t;
  const value = num(c.value);
  if (value !== null) out.value = value;
  const unit = text(c.unit, 12);
  if (unit !== null) out.unit = unit;
  if (typeof c.tone === "string" && TONES.has(c.tone)) out.tone = c.tone as SectionTone;
  const link = readLink(c.link);
  if (link) out.link = link;
  const metric = readMetric(c.metric);
  if (metric) out.metric = metric;
  const sortNum = num(c.sort);
  const sortStr = typeof c.sort === "string" ? c.sort : null;
  if (sortNum !== null) out.sort = sortNum;
  else if (sortStr !== null) out.sort = sortStr;
  const shown = out.text !== undefined || out.value !== undefined || out.link || out.metric;
  return shown ? out : null;
}

/** A row's cells for the given column keys; other keys, the label column
 *  (it shows the row's label) and bad cells are dropped. */
export function readCells(v: unknown, keys: readonly string[]): Record<string, ReadCell> {
  const c = obj(v);
  const out: Record<string, ReadCell> = {};
  if (!c) return out;
  for (const k of keys) {
    if (k === LABEL_KEY) continue;
    if (!Object.prototype.hasOwnProperty.call(c, k)) continue;
    const cell = readCell(c[k]);
    if (cell) out[k] = cell;
  }
  return out;
}

/** A starting order on a known column (or the label), else none. */
export function readSort(v: unknown, columns: readonly TableColumn[]): SortState | null {
  const s = obj(v);
  const key = typeof s?.key === "string" ? s.key : null;
  if (!s || key === null) return null;
  if (key !== LABEL_KEY && !columns.some((c) => c.key === key)) return null;
  return { key, dir: s.dir === "desc" ? "desc" : "asc" };
}

// ---- what a cell shows --------------------------------------------------------

/** A cell in a `metric` column that is only a number is that metric's value. */
export function cellMetric(cell: ReadCell, col: TableColumn): Metric | null {
  if (cell.metric) return cell.metric;
  if (col.kind === "metric" && cell.value !== undefined) return { value: cell.value, ...(cell.unit ? { unit: cell.unit } : {}) };
  return null;
}

/** A date cell's time: a number is epoch ms, a text is parsed. */
function dateOf(cell: ReadCell): number | null {
  if (cell.value !== undefined) return cell.value;
  if (cell.text !== undefined) {
    const t = Date.parse(cell.text);
    return Number.isFinite(t) ? t : null;
  }
  return null;
}

/** A cell's plain text (what a non-metric, non-link cell draws, and the
 *  tooltip): its own text, else its number (compact, with its unit; a
 *  date column's number as a local time), else its link's label. */
export function cellText(cell: ReadCell, col: TableColumn): string {
  const metric = cellMetric(cell, col);
  if (cell.text === undefined && metric) return formatValue(metric.value, metric);
  if (col.kind === "date") {
    const t = dateOf(cell);
    if (t !== null) return whenText(t);
  }
  if (cell.text !== undefined) return cell.text;
  if (cell.value !== undefined) return formatValue(cell.value, { unit: cell.unit });
  return cell.link?.label ?? "";
}

const isNumeric = (cell: ReadCell): boolean => cell.text === undefined && (cell.value !== undefined || !!cell.metric);

/** A column's alignment: its own, else right for numbers and metrics
 *  (by kind, or when every cell in it is a number or a metric). */
export function alignOf(col: TableColumn, rows: readonly SectionRow[]): "left" | "right" | "center" {
  if (col.align) return col.align;
  if (col.kind === "number" || col.kind === "metric") return "right";
  if (col.kind || col.key === LABEL_KEY) return "left";
  const cells = rows.map((r) => r.cells?.[col.key] as ReadCell | undefined).filter((c): c is ReadCell => !!c);
  return cells.length > 0 && cells.every(isNumeric) ? "right" : "left";
}

// ---- sorting --------------------------------------------------------------------

/** What a row sorts by in a column: the cell's `sort`, else its metric's
 *  value, else its number (a date column's time), else its text; the label
 *  column sorts by the label. Null: no cell (always last). */
export function sortValue(row: SectionRow, col: TableColumn | undefined, key: string): string | number | null {
  if (key === LABEL_KEY) return row.label;
  const cell = row.cells?.[key] as ReadCell | undefined;
  if (!cell) return null;
  if (cell.sort !== undefined) return cell.sort;
  const metric = col ? cellMetric(cell, col) : (cell.metric ?? null);
  if (metric) return metric.value;
  if (col?.kind === "date") {
    const t = dateOf(cell);
    if (t !== null) return t;
  }
  if (cell.value !== undefined) return cell.value;
  return cell.text ?? cell.link?.label ?? null;
}

const collator = typeof Intl !== "undefined" ? new Intl.Collator(undefined, { numeric: true, sensitivity: "base" }) : null;

/** Numbers before texts; texts locale-compared, numeric aware ("item 2"
 *  before "item 10"). */
function compareValues(a: string | number, b: string | number): number {
  if (typeof a === "number" && typeof b === "number") return a - b;
  if (typeof a === "number") return -1;
  if (typeof b === "number") return 1;
  return collator ? collator.compare(a, b) : a < b ? -1 : a > b ? 1 : 0;
}

/** The rows in the given order (a copy; none = as sent). Stable: rows that
 *  compare equal keep their order; rows without the cell go last in either
 *  direction. */
export function sortRows<R extends SectionRow>(rows: readonly R[], columns: readonly TableColumn[], sort: SortState | null): R[] {
  if (!sort) return [...rows];
  const col = columns.find((c) => c.key === sort.key);
  const keyed = rows.map((row, i) => ({ row, i, v: sortValue(row, col, sort.key) }));
  const sign = sort.dir === "desc" ? -1 : 1;
  keyed.sort((a, b) => {
    if (a.v === null || b.v === null) return a.v === null && b.v === null ? a.i - b.i : a.v === null ? 1 : -1;
    return sign * compareValues(a.v, b.v) || a.i - b.i;
  });
  return keyed.map((k) => k.row);
}

/** A header click: a new column sorts ascending, then descending, then
 *  back to the order as sent. */
export function nextSort(cur: SortState | null, key: string): SortState | null {
  if (!cur || cur.key !== key) return { key, dir: "asc" };
  return cur.dir === "asc" ? { key, dir: "desc" } : null;
}
