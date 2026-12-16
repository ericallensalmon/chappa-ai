// The pull request page's model: pure functions over the forge DTOs (no
// DOM, no ipc), so the page and its tests share them.
//
// Lines and anchors. Every diff row is one line of one side: a removed row
// is line `old` of the old blob (the left side), an added or context row is
// line `new` of the new blob (the right side). A rendered line carries that
// anchor — path, side, line number, blob id — so a comment can be placed on
// any line of either side; a file is anchored by its path, the pull request
// by nothing more. Threads the forge already holds are placed by the same
// anchors.
//
// Views of one file's rows:
//  - unified: every changed row with a few lines of context, the unchanged
//    runs between folded into gaps the person can open a step at a time
//    (above or below) or all at once;
//  - side by side: the same, old on the left and new on the right, removed
//    and added runs paired row by row;
//  - changes only: the changed rows, no context;
//  - whole file: the new side, every line, the added ones marked.

import type { CheckDto, DiffRowDto, PrFileDto, ThreadDto, Vote } from "./forge_ipc";

export type DiffMode = "unified" | "split" | "changes" | "file";

export const DIFF_MODES: ReadonlyArray<{ id: DiffMode; label: string }> = [
  { id: "unified", label: "Unified" },
  { id: "split", label: "Side by side" },
  { id: "changes", label: "Changes only" },
  { id: "file", label: "Whole file" },
];

/** Where the chosen view is remembered. */
export const DIFF_MODE_KEY = "chappa.pr.diffMode";
/** Unchanged lines shown around a change. */
export const CONTEXT_LINES = 3;
/** Lines one press of "more above" / "more below" opens. */
export const EXPAND_STEP = 20;

function isMode(v: unknown): v is DiffMode {
  return DIFF_MODES.some((m) => m.id === v);
}

export function readDiffMode(storage: Pick<Storage, "getItem"> | null = safeStorage()): DiffMode {
  const v = storage?.getItem(DIFF_MODE_KEY);
  return isMode(v) ? v : "unified";
}

export function writeDiffMode(mode: DiffMode, storage: Pick<Storage, "setItem"> | null = safeStorage()): void {
  try {
    storage?.setItem(DIFF_MODE_KEY, mode);
  } catch {
    // A storage that refuses (full, private mode) only forgets the choice.
  }
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

// ---- anchors -----------------------------------------------------------

export type Side = "left" | "right";

/** A line of one side of a file. */
export interface LineAnchor {
  path: string;
  side: Side;
  line: number;
  /** The blob the line number counts in (null when the forge's file list
   *  stands in for the objects). */
  blob: string | null;
}

/** A whole file. */
export interface FileAnchor {
  path: string;
  blob: string | null;
}

/** Where a row sits: removed rows on the left (old numbering), added and
 *  context rows on the right (new numbering). */
export function rowAnchor(path: string, row: DiffRowDto, oldBlob: string | null, newBlob: string | null): LineAnchor | null {
  if (row.kind === "removed") return row.old === null ? null : { path, side: "left", line: row.old, blob: oldBlob };
  return row.new === null ? null : { path, side: "right", line: row.new, blob: newBlob };
}

/** The anchor of one side of a row (side by side draws each side). */
export function sideAnchor(path: string, row: DiffRowDto, side: Side, oldBlob: string | null, newBlob: string | null): LineAnchor | null {
  if (side === "left") return row.old === null ? null : { path, side, line: row.old, blob: oldBlob };
  return row.new === null ? null : { path, side, line: row.new, blob: newBlob };
}

/** A stable text form of an anchor, for a `data-` attribute. */
export function anchorId(a: LineAnchor): string {
  return JSON.stringify([a.path, a.side, a.line, a.blob]);
}

/** The key threads and lines meet on within one file. */
export function lineKey(side: Side, line: number): string {
  return `${side}:${line}`;
}

/** The threads of `path` by the line they sit at. */
export function threadsByLine(threads: readonly ThreadDto[], path: string): Map<string, ThreadDto[]> {
  const out = new Map<string, ThreadDto[]>();
  for (const t of threads) {
    if (t.path !== path || t.line === null) continue;
    const k = lineKey(t.side, t.line);
    const list = out.get(k) ?? [];
    list.push(t);
    out.set(k, list);
  }
  return out;
}

/** The thread keys a row answers to: its own side's, and for a context
 *  row the old side's too (a comment on the old text of an unchanged line). */
export function rowKeys(row: DiffRowDto): string[] {
  const keys: string[] = [];
  if (row.kind === "removed") {
    if (row.old !== null) keys.push(lineKey("left", row.old));
  } else {
    if (row.new !== null) keys.push(lineKey("right", row.new));
    if (row.kind === "context" && row.old !== null) keys.push(lineKey("left", row.old));
  }
  return keys;
}

// ---- folding -------------------------------------------------------------

/** A run of rows shown, or a folded run of unchanged rows. Indexes into
 *  the page's rows, `to` inclusive. */
export type Segment = { kind: "rows"; from: number; to: number } | { kind: "gap"; from: number; to: number };

/** The page's rows as shown runs and folded gaps: rows within `context` of
 *  a change are shown, and so are the `opened` index ranges. */
export function foldRows(
  rows: readonly DiffRowDto[],
  context: number,
  opened: ReadonlyArray<readonly [number, number]> = [],
): Segment[] {
  const n = rows.length;
  const keep = new Array<boolean>(n).fill(false);
  rows.forEach((r, i) => {
    if (r.kind === "context") return;
    for (let k = Math.max(0, i - context); k <= Math.min(n - 1, i + context); k++) keep[k] = true;
  });
  for (const [a, b] of opened) for (let k = Math.max(0, a); k <= Math.min(n - 1, b); k++) keep[k] = true;
  const out: Segment[] = [];
  let i = 0;
  while (i < n) {
    const shown = keep[i];
    let j = i;
    while (j + 1 < n && keep[j + 1] === shown) j++;
    out.push({ kind: shown ? "rows" : "gap", from: i, to: j });
    i = j + 1;
  }
  return out;
}

/** The rows a gap's control opens: `down` the first ones (right under the
 *  rows above it), `up` the last ones (right over the rows below it). */
export function openGap(gap: { from: number; to: number }, dir: "up" | "down" | "all", step = EXPAND_STEP): [number, number] {
  if (dir === "all" || gap.to - gap.from + 1 <= step) return [gap.from, gap.to];
  return dir === "down" ? [gap.from, gap.from + step - 1] : [gap.to - step + 1, gap.to];
}

/** A gap's label: how many lines, from which new line on. */
export function gapText(rows: readonly DiffRowDto[], gap: { from: number; to: number }): string {
  const n = gap.to - gap.from + 1;
  const start = rows[gap.from]?.new;
  return `${n} unchanged line${n === 1 ? "" : "s"}${start ? ` from line ${start}` : ""}`;
}

/** One row of the side-by-side view: each side a row index, or null where
 *  that side has no line. */
export interface SplitRow {
  left: number | null;
  right: number | null;
}

/** Rows `from..=to` paired for side by side: context rows on both sides, a
 *  removed run beside the added run after it. */
export function splitRows(rows: readonly DiffRowDto[], from = 0, to = rows.length - 1): SplitRow[] {
  const out: SplitRow[] = [];
  let i = from;
  while (i <= to) {
    const r = rows[i];
    if (r.kind === "context") {
      out.push({ left: i, right: i });
      i++;
      continue;
    }
    const removed: number[] = [];
    const added: number[] = [];
    while (i <= to && rows[i].kind === "removed") removed.push(i++);
    while (i <= to && rows[i].kind === "added") added.push(i++);
    for (let k = 0; k < Math.max(removed.length, added.length); k++) {
      out.push({ left: removed[k] ?? null, right: added[k] ?? null });
    }
  }
  return out;
}

/** The whole-file view: the new side's rows, in order. */
export function wholeFileRows(rows: readonly DiffRowDto[]): number[] {
  const out: number[] = [];
  rows.forEach((r, i) => {
    if (r.new !== null) out.push(i);
  });
  return out;
}

// ---- files ---------------------------------------------------------------

export interface TreeNode {
  name: string;
  /** The folder's path, or the file's. */
  path: string;
  file: PrFileDto | null;
  children: TreeNode[];
  additions: number;
  deletions: number;
  files: number;
}

/** The changed files as a folder tree: folders first, then files, each by
 *  name; a folder holding one folder only is joined with it (`src/app`). */
export function fileTree(files: readonly PrFileDto[]): TreeNode[] {
  const root: TreeNode = { name: "", path: "", file: null, children: [], additions: 0, deletions: 0, files: 0 };
  for (const f of files) {
    const parts = f.path.split("/");
    let at = root;
    const add = (n: TreeNode): void => {
      n.additions += f.additions ?? 0;
      n.deletions += f.deletions ?? 0;
      n.files += 1;
    };
    add(at);
    for (let i = 0; i < parts.length - 1; i++) {
      const path = parts.slice(0, i + 1).join("/");
      let next = at.children.find((c) => c.file === null && c.path === path);
      if (!next) {
        next = { name: parts[i], path, file: null, children: [], additions: 0, deletions: 0, files: 0 };
        at.children.push(next);
      }
      add(next);
      at = next;
    }
    at.children.push({
      name: parts[parts.length - 1],
      path: f.path,
      file: f,
      children: [],
      additions: f.additions ?? 0,
      deletions: f.deletions ?? 0,
      files: 1,
    });
  }
  const tidy = (n: TreeNode): TreeNode => {
    n.children = n.children.map(tidy);
    while (n.file === null && n.path !== "" && n.children.length === 1 && n.children[0].file === null) {
      const only = n.children[0];
      n = { ...only, name: `${n.name}/${only.name}` };
    }
    n.children.sort((a, b) => (a.file === null) === (b.file === null) ? a.name.localeCompare(b.name) : a.file === null ? -1 : 1);
    return n;
  };
  return tidy(root).children;
}

/** The tree in display order with each node's depth. */
export function flattenTree(nodes: readonly TreeNode[], depth = 0): { node: TreeNode; depth: number }[] {
  return nodes.flatMap((n) => [{ node: n, depth }, ...flattenTree(n.children, depth + 1)]);
}

/** `+3 −1`, `binary`, or nothing known. */
export function countsText(f: Pick<PrFileDto, "additions" | "deletions" | "binary">): string {
  if (f.binary) return "binary";
  if (f.additions === null && f.deletions === null) return "";
  return `+${f.additions ?? 0} −${f.deletions ?? 0}`;
}

/** The whole change in one line. */
export function totalsText(files: readonly PrFileDto[]): string {
  const add = files.reduce((n, f) => n + (f.additions ?? 0), 0);
  const del = files.reduce((n, f) => n + (f.deletions ?? 0), 0);
  const viewed = files.filter((f) => f.viewed).length;
  return `${files.length} file${files.length === 1 ? "" : "s"} · +${add} −${del} · ${viewed} of ${files.length} viewed`;
}

// ---- facts ---------------------------------------------------------------

export const VOTE_TEXT: Record<Vote, string> = {
  approved: "approved",
  approvedWithSuggestions: "approved with suggestions",
  changesRequested: "requested changes",
  rejected: "rejected",
  waiting: "waiting for the author",
  commented: "commented",
  dismissed: "review dismissed",
  requested: "review requested",
  none: "no vote",
};

/** The checks in one line: `4 checks: 1 failing, 1 pending, 2 passed`. */
export function checksSummary(checks: readonly CheckDto[]): { text: string; tone: "ok" | "bad" | "warn" | "muted" } {
  if (checks.length === 0) return { text: "No checks", tone: "muted" };
  const count = (s: CheckDto["state"][]): number => checks.filter((c) => s.includes(c.state)).length;
  const failing = count(["failure", "error"]);
  const pending = count(["pending"]);
  const passed = count(["success"]);
  const other = checks.length - failing - pending - passed;
  const parts = [
    failing ? `${failing} failing` : "",
    pending ? `${pending} pending` : "",
    passed ? `${passed} passed` : "",
    other ? `${other} skipped or neutral` : "",
  ].filter(Boolean);
  const text = `${checks.length} check${checks.length === 1 ? "" : "s"}: ${parts.join(", ")}`;
  return { text, tone: failing ? "bad" : pending ? "warn" : "ok" };
}

/** The host of a web address, lowercased, or null. */
export function urlHost(text: string): string | null {
  try {
    return new URL(text.trim()).hostname.toLowerCase();
  } catch {
    return null;
  }
}

/** Whether `url` is on one of `hosts` (an Azure DevOps address on
 *  `<org>.visualstudio.com` counts as dev.azure.com). */
export function onForgeHost(url: string, hosts: ReadonlySet<string>): boolean {
  const h = urlHost(url);
  if (!h) return false;
  return hosts.has(h) || (h.endsWith(".visualstudio.com") && hosts.has("dev.azure.com"));
}

/** Whether `text` looks like a pull request address this page opens (the
 *  app checks it again). */
export function looksLikePrUrl(text: string): boolean {
  const t = text.trim();
  return /^https:\/\/[^\s/]+\/[^\s]+\/pull\/\d+/.test(t) || /^https:\/\/[^\s/]+\/[^\s]+\/_git\/[^\s/]+\/pullrequest\/\d+/i.test(t);
}
