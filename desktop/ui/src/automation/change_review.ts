// What changed between two versions of an automation, as marks on one
// merged picture: the new version with the removed steps, rows and entry
// points put back in, each marked added, changed, removed or the same.
//
// A step is marked by its own fields and values table; its routing rows are
// marked one by one. Rows are lined up by their longest common run, so
// inserting one row marks that row added and leaves the rows after it alone;
// within a gap, a removed row and an added row at the same place pair up as
// one changed row. The marks are exact: a row or step is marked only when
// its content differs.

import { stableJson, type Automation, type Entry, type RouteRow, type Step } from "./definition";

export type Mark = "added" | "changed" | "removed" | "same";

export interface ChangeReview {
  /** The merged automation the diagram draws. */
  union: Automation;
  /** Step name → mark of the step's own fields and values. */
  steps: Map<string, Mark>;
  /** `rowKey(step, index)` (index into the merged table) → mark. */
  rows: Map<string, Mark>;
  /** For a changed row, the row it replaced. */
  rowsBefore: Map<string, RouteRow>;
  /** Merged entry index → mark. */
  entries: Map<number, Mark>;
  /** How many steps, rows and entry points each mark has (`same` left out). */
  counts: { added: number; changed: number; removed: number };
}

export const rowKey = (step: string, index: number): string => `${step}#${index}`;

const rowContent = (r: RouteRow): string => stableJson({ c: r.conditions, o: r.otherwise, t: r.target, a: r.ask });
const stepContent = (s: Step): string => stableJson({ k: s.kind, f: s.fields, v: s.values.map((v) => ({ c: v.conditions, o: v.otherwise, s: v.set })) });
const entryContent = (e: Entry): string => stableJson({ on: e.on, at: e.at, c: e.conditions });

/** Pairs of indexes (i in `a`, j in `b`) of a longest common subsequence. */
export function lcsPairs(a: string[], b: string[]): [number, number][] {
  const n = a.length;
  const m = b.length;
  const t: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) t[i][j] = a[i] === b[j] ? t[i + 1][j + 1] + 1 : Math.max(t[i + 1][j], t[i][j + 1]);
  }
  const out: [number, number][] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      out.push([i, j]);
      i++;
      j++;
    } else if (t[i + 1][j] >= t[i][j + 1]) i++;
    else j++;
  }
  return out;
}

interface MergedRow {
  row: RouteRow;
  mark: Mark;
  before?: RouteRow;
}

function mergeRows(before: RouteRow[], after: RouteRow[]): MergedRow[] {
  const pairs = lcsPairs(before.map(rowContent), after.map(rowContent));
  const out: MergedRow[] = [];
  let i = 0;
  let j = 0;
  const gap = (iEnd: number, jEnd: number): void => {
    const removed = before.slice(i, iEnd);
    const added = after.slice(j, jEnd);
    const paired = Math.min(removed.length, added.length);
    for (let k = 0; k < paired; k++) out.push({ row: added[k], mark: "changed", before: removed[k] });
    for (const r of removed.slice(paired)) out.push({ row: r, mark: "removed" });
    for (const r of added.slice(paired)) out.push({ row: r, mark: "added" });
  };
  for (const [pi, pj] of pairs) {
    gap(pi, pj);
    out.push({ row: after[pj], mark: "same" });
    i = pi + 1;
    j = pj + 1;
  }
  gap(before.length, after.length);
  return out;
}

/** Compare `before` (null: a new automation) with `after`. */
export function reviewChange(before: Automation | null, after: Automation): ChangeReview {
  const steps = new Map<string, Mark>();
  const rows = new Map<string, Mark>();
  const rowsBefore = new Map<string, RouteRow>();
  const entries = new Map<number, Mark>();
  const counts = { added: 0, changed: 0, removed: 0 };
  const count = (m: Mark): void => {
    if (m !== "same") counts[m]++;
  };
  const old = new Map((before?.steps ?? []).map((s) => [s.name, s]));
  const kept = new Set(after.steps.map((s) => s.name));
  const merged: Step[] = [];

  const put = (s: Step, mark: Mark, mergedRows: MergedRow[]): void => {
    steps.set(s.name, mark);
    count(mark);
    const rs = mergedRows.map((m, index) => {
      const k = rowKey(s.name, index);
      rows.set(k, m.mark);
      // A whole new or removed step counts once, not once per row.
      if (mark !== "added" && mark !== "removed") count(m.mark);
      if (m.before) rowsBefore.set(k, { ...m.before });
      return { ...m.row, index };
    });
    merged.push({ ...s, rows: rs });
  };

  for (const s of after.steps) {
    const prev = old.get(s.name);
    if (!prev) {
      put(s, "added", s.rows.map((row) => ({ row, mark: "added" })));
      continue;
    }
    put(s, stepContent(prev) === stepContent(s) ? "same" : "changed", mergeRows(prev.rows, s.rows));
  }
  for (const s of before?.steps ?? []) {
    if (kept.has(s.name)) continue;
    put(s, "removed", s.rows.map((row) => ({ row, mark: "removed" })));
  }

  const oldEntries = new Set((before?.entries ?? []).map(entryContent));
  const newEntries = new Set(after.entries.map(entryContent));
  const mergedEntries: Entry[] = [];
  for (const e of after.entries) {
    const m: Mark = oldEntries.has(entryContent(e)) ? "same" : "added";
    entries.set(mergedEntries.length, m);
    count(m);
    mergedEntries.push({ ...e, index: mergedEntries.length });
  }
  for (const e of before?.entries ?? []) {
    if (newEntries.has(entryContent(e))) continue;
    entries.set(mergedEntries.length, "removed");
    count("removed");
    mergedEntries.push({ ...e, index: mergedEntries.length });
  }

  return {
    union: { ...after, steps: merged, entries: mergedEntries },
    steps,
    rows,
    rowsBefore,
    entries,
    counts,
  };
}

/** The mark of a line carrying `rowMarks`: one kind if all agree, else
 *  changed. */
export function edgeMark(rowMarks: Mark[]): Mark {
  if (rowMarks.length === 0) return "same";
  const first = rowMarks[0];
  return rowMarks.every((m) => m === first) ? first : "changed";
}
