// The secret-scan findings a source's banner lists (`banner.findings`):
// one summary line, then the findings grouped by file, each file named
// from its repository root with its lines and the rule in plain words, a
// "test data?" hint for a file under a test or fixture folder (a hint,
// never a pass), the file clickable to open at its first line, and its own
// acknowledge action. Folded after the first few files. Never a matched
// value: the payload has no field for one.
//
// Paths, titles and rule words come from the scanned tree and the source,
// so every one is drawn through `visibleText`: a bidi or zero-width
// character in a file name shows as a glyph instead of making the name
// read as another file's.

import { visibleText } from "../visible";
import type { Action } from "./types";

/** One finding in a file: its line (absent for a whole-file finding), the
 *  scanner's rule id and the same rule in words, and the commit it was
 *  found in when it came from a commit scan. */
export interface SecretHit {
  line: number | null;
  rule: string;
  ruleText: string;
  commit: string | null;
}

export interface SecretFile {
  /** Relative to the group's root (the repository root of a worktree). */
  path: string;
  /** The file as findings name it (from the project). */
  file: string;
  /** The file on disk, to open; empty when the source names none. */
  open: string;
  testData: boolean;
  hits: SecretHit[];
  actions: Action[];
}

export interface SecretGroup {
  title: string;
  files: SecretFile[];
}

export interface SecretFindings {
  summary: string;
  total: number;
  groups: SecretGroup[];
}

/** Files shown before the list folds. */
export const FILES_SHOWN = 3;

const obj = (v: unknown): Record<string, unknown> | null =>
  typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const text = (v: unknown): string => (typeof v === "string" ? v.trim() : "");
const count = (v: unknown): number | null => (typeof v === "number" && Number.isInteger(v) && v >= 0 ? v : null);

/** A banner's `findings`, or null when it has none it can draw (an older
 *  source sends only `lines`, drawn as they always were). Entries that do
 *  not read are left out; a file without a name is not drawn. */
export function readSecretFindings(v: unknown, readActions: (v: unknown) => Action[]): SecretFindings | null {
  const o = obj(v);
  if (!o) return null;
  const groups: SecretGroup[] = list(o.groups)
    .map(obj)
    .filter((g): g is Record<string, unknown> => g !== null)
    .map((g) => ({
      title: text(g.title),
      files: list(g.files)
        .map(obj)
        .filter((f): f is Record<string, unknown> => f !== null && text(f.path) !== "")
        .map((f) => ({
          path: text(f.path),
          file: text(f.file) || text(f.path),
          open: text(f.open),
          testData: f.testData === true,
          hits: list(f.hits)
            .map(obj)
            .filter((h): h is Record<string, unknown> => h !== null && text(h.rule) !== "")
            .map((h) => ({
              line: count(h.line),
              rule: text(h.rule),
              ruleText: text(h.ruleText) || text(h.rule),
              commit: text(h.commit) || null,
            })),
          actions: readActions(f.actions),
        })),
    }))
    .filter((g) => g.files.length > 0);
  if (groups.length === 0) return null;
  const files = groups.reduce((n, g) => n + g.files.reduce((k, f) => k + Math.max(1, f.hits.length), 0), 0);
  return { summary: text(o.summary), total: count(o.total) ?? files, groups };
}

/** A file's hits in one line, rule by rule in the order they first
 *  appear: `API key — lines 1, 4 · GitHub token — line 9 (commit 1a2b3c4d)`. */
export function hitsText(hits: readonly SecretHit[]): string {
  const byRule = new Map<string, SecretHit[]>();
  for (const h of hits) {
    const same = byRule.get(h.ruleText);
    if (same) same.push(h);
    else byRule.set(h.ruleText, [h]);
  }
  return [...byRule.entries()]
    .map(([words, hs]) => {
      const lines = hs.map((h) => (h.line === null ? "the whole file" : String(h.line)) + (h.commit ? ` (commit ${h.commit})` : ""));
      const numbered = hs.some((h) => h.line !== null);
      return `${words} — ${numbered ? (hs.length === 1 ? "line " : "lines ") : ""}${lines.join(", ")}`;
    })
    .join(" · ");
}

export interface SecretFindingsDeps {
  /** The cell drawing one file's own actions (its acknowledge). */
  actionsCell(actions: readonly Action[]): HTMLElement | null;
  /** Open a file at a line; absent where nothing can be opened. */
  openFile?(path: string, line?: number): void;
  /** Whether the list was unfolded, and the switch for it. */
  open: boolean;
  setOpen(open: boolean): void;
}

export const SECRET_FINDINGS_CSS = `
.chappa-sf{display:flex;flex-direction:column;gap:3px;margin-top:2px;}
.chappa-sf-summary{font-weight:600;}
.chappa-sf-group{margin-top:2px;opacity:.9;font-weight:600;}
.chappa-sf-file{display:flex;flex-wrap:wrap;align-items:baseline;gap:2px 8px;min-width:0;}
.chappa-sf-path{border:0;background:none;padding:0;color:inherit;font:var(--ui-size-small) var(--ui-font-mono);text-decoration:underline;text-underline-offset:2px;cursor:pointer;overflow-wrap:anywhere;text-align:left;}
.chappa-sf-path:disabled{text-decoration:none;cursor:default;}
.chappa-sf-hits{opacity:.9;overflow-wrap:anywhere;}
.chappa-sf-test{padding:0 5px;border:1px solid currentColor;border-radius:8px;font:var(--ui-size-caption) var(--ui-font-sans);opacity:.8;}
.chappa-sf-file .chappa-sv-actions{margin-left:auto;}
.chappa-sf-more{align-self:flex-start;border:0;background:none;padding:2px 0;color:inherit;font:var(--ui-size-small) var(--ui-font-sans);text-decoration:underline;cursor:pointer;}
`;

/** The list drawn: the summary, then each group's files (a group's title
 *  only when there are several), folded after [`FILES_SHOWN`] files until
 *  "Show all N". */
export function secretFindingsEl(f: SecretFindings, deps: SecretFindingsDeps): HTMLElement {
  const root = document.createElement("div");
  root.className = "chappa-sf";
  if (f.summary) {
    const s = document.createElement("div");
    s.className = "chappa-sf-summary";
    s.textContent = visibleText(f.summary);
    root.appendChild(s);
  }
  const allFiles = f.groups.reduce((n, g) => n + g.files.length, 0);
  let budget = deps.open ? Infinity : FILES_SHOWN;
  for (const g of f.groups) {
    if (budget <= 0) break;
    if (f.groups.length > 1 && g.title) {
      const t = document.createElement("div");
      t.className = "chappa-sf-group";
      t.textContent = visibleText(g.title);
      root.appendChild(t);
    }
    for (const file of g.files) {
      if (budget <= 0) break;
      budget--;
      root.appendChild(fileEl(file, deps));
    }
  }
  if (allFiles > FILES_SHOWN) {
    const more = document.createElement("button");
    more.type = "button";
    more.className = "chappa-sf-more";
    more.textContent = deps.open ? "Show fewer" : `Show all ${f.total}`;
    more.title = deps.open ? `Show the first ${FILES_SHOWN} files` : `Show every file (${allFiles}) with its findings`;
    more.addEventListener("click", () => deps.setOpen(!deps.open));
    root.appendChild(more);
  }
  return root;
}

function fileEl(file: SecretFile, deps: SecretFindingsDeps): HTMLElement {
  const row = document.createElement("div");
  row.className = "chappa-sf-file";
  row.dataset.file = file.file;
  const name = document.createElement("button");
  name.type = "button";
  name.className = "chappa-sf-path";
  name.textContent = visibleText(file.path);
  const first = file.hits.find((h) => h.line !== null)?.line ?? undefined;
  if (deps.openFile && file.open) {
    const open = deps.openFile;
    name.title = `Open ${visibleText(file.open)}${first !== undefined ? ` at line ${first}` : ""}`;
    name.addEventListener("click", () => open(file.open, first));
  } else {
    name.disabled = true;
    name.title = visibleText(file.file);
  }
  row.appendChild(name);
  const hits = document.createElement("span");
  hits.className = "chappa-sf-hits";
  hits.textContent = visibleText(hitsText(file.hits));
  hits.title = file.hits.map((h) => visibleText(h.rule)).filter((r, i, all) => all.indexOf(r) === i).join(", ");
  row.appendChild(hits);
  if (file.testData) {
    const t = document.createElement("span");
    t.className = "chappa-sf-test";
    t.textContent = "test data?";
    t.title = "It is under a test or fixture folder. Only a hint: check the value, and acknowledge it if it is not a real secret.";
    row.appendChild(t);
  }
  const cell = file.actions.length ? deps.actionsCell(file.actions) : null;
  if (cell) row.appendChild(cell);
  return row;
}
