// Copying a row of the Work, PRs and Needs you pages: its link, its id, its
// id with its title, or a titled link that pastes as one into chat and
// documents.
//
// One small menu per page, opened by a right-click on a row, by the row's
// copy button (shown on hover and focus, its place kept so nothing moves),
// or from the keyboard (the context-menu key, Shift+F10). With a row
// focused, Mod+C copies its id and title and Mod+Shift+C its link, unless
// text is selected, which the usual copy takes.
//
// What is copied is the text the row shows. A title or id carrying
// characters that do not show as themselves (controls, bidi and zero-width
// formatting) is copied without them, and the confirmation says how many
// were removed: the paste then reads exactly like the row. A link with such
// characters, or with spaces, is refused instead: removing characters from
// a link can change where it goes. Only http and https links are copied;
// a refusal is said, never silent.

import { hasAppMod, shortcutLabel } from "../platform";
import { isBackKey } from "../page_header";
import { visibleChar } from "../visible";

/** What a row offers to copy; null where the row has none. */
export interface CopyData {
  /** The id as the row shows it: a work item's key, a PR's `repo#number`. */
  id: string | null;
  title: string | null;
  url: string | null;
}

export type CopyFormat = "id-title" | "id" | "link" | "rich";

/** A row as the menu needs it: the key it is tracked by and its data. */
export interface CopyRow {
  key: string;
  data: CopyData;
}

/** What the clipboard is given: plain text, and HTML beside it for a
 *  titled link. */
export interface ClipText {
  plain: string;
  html?: string;
}

export interface CopyDeps {
  say(text: string, kind?: "info" | "error"): void;
  /** Put the text on the clipboard; answers whether the HTML went too.
   *  Defaults to {@link writeClip}. */
  write?(clip: ClipText): Promise<boolean>;
}

const LABELS: Record<CopyFormat, string> = {
  "id-title": "Copy ID + title",
  id: "Copy ID",
  link: "Copy link",
  rich: "Copy as link",
};

/** The menu's shortcut hints (the keys only work with a row focused). */
const KEYS: Partial<Record<CopyFormat, string>> = {
  "id-title": "Mod+C",
  link: "Mod+Shift+C",
};

/** A PR's ID as it is written in chat: the repo and the number the row
 *  shows (`owner/repo#12`; a number the forge already marks, `#12` or
 *  `!12`, keeps its mark). Null without a number. */
export function prCopyId(repo: string, number: string): string | null {
  const n = number.trim();
  if (!n) return null;
  const r = repo.trim();
  const marked = !/^[0-9]/.test(n);
  if (!r) return marked ? n : `#${n}`;
  return marked ? `${r}${n}` : `${r}#${n}`;
}

/** Whether a whitespace-like control stands for a plain space (a title
 *  sent over several lines is one line on the row). */
function isBreak(cp: number): boolean {
  return cp === 0x09 || cp === 0x0a || cp === 0x0b || cp === 0x0c || cp === 0x0d || cp === 0x85 || cp === 0x2028 || cp === 0x2029;
}

/** Whether `ch` does not show as itself (the approval prompts' table). */
function isHidden(ch: string): boolean {
  return visibleChar(ch.codePointAt(0)!) !== ch;
}

/** `text` as the row shows it: line breaks and tabs as one space, runs of
 *  spaces as one, trimmed, and every hidden character removed (counted in
 *  `removed`). */
export function cleanText(text: string): { text: string; removed: number } {
  let out = "";
  let removed = 0;
  for (const ch of text) {
    const cp = ch.codePointAt(0)!;
    if (isBreak(cp)) out += " ";
    else if (isHidden(ch)) removed++;
    else out += ch;
  }
  return { text: out.replace(/ {2,}/g, " ").trim(), removed };
}

/** Why a link cannot be copied, or null when it can. */
export function linkProblem(url: string): string | null {
  for (const ch of url) if (ch === " " || isHidden(ch)) return "it has spaces or hidden characters";
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return "it is not a valid link";
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return "only http and https links are copied";
  return null;
}

/** The parts of `data` that can be offered: cleaned, empty ones dropped.
 *  A link is kept (trimmed) even when it cannot be copied, so choosing it
 *  says why. */
export function copyParts(data: CopyData): { id: string | null; title: string | null; url: string | null; removed: { id: number; title: number } } {
  const id = data.id === null ? null : cleanText(data.id);
  const title = data.title === null ? null : cleanText(data.title);
  const url = data.url?.trim() || null;
  return {
    id: id?.text || null,
    title: title?.text || null,
    url,
    removed: { id: id?.removed ?? 0, title: title?.removed ?? 0 },
  };
}

/** The copy formats a row offers, in menu order: only those whose data
 *  exists. */
export function copyFormats(data: CopyData): CopyFormat[] {
  const p = copyParts(data);
  const out: CopyFormat[] = [];
  if (p.id && p.title) out.push("id-title");
  if (p.id) out.push("id");
  if (p.url) out.push("link");
  if (p.url && (p.id || p.title)) out.push("rich");
  return out;
}

/** Markdown link text: brackets and backslashes escaped. */
function mdText(text: string): string {
  return text.replace(/[\\[\]]/g, (c) => `\\${c}`);
}

/** A link as Markdown takes it: parentheses escaped as the URL spells them. */
function mdUrl(url: string): string {
  return url.replace(/\(/g, "%28").replace(/\)/g, "%29");
}

function htmlEscape(text: string): string {
  return text.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
}

/** The outcome of preparing one copy: the text, and what the confirmation
 *  says; or why nothing is copied. */
export type Prepared =
  | { ok: true; clip: ClipText; what: string; removed: number }
  | { ok: false; reason: string };

/** What `format` copies of `data`. Pure. */
export function prepareCopy(data: CopyData, format: CopyFormat): Prepared {
  const p = copyParts(data);
  const name = p.id ?? p.title ?? "this row";
  const idTitle = [p.id, p.title].filter((s): s is string => !!s).join(" ");
  switch (format) {
    case "id":
      if (!p.id) return { ok: false, reason: "This row has no ID to copy." };
      return { ok: true, clip: { plain: p.id }, what: p.id, removed: p.removed.id };
    case "id-title":
      if (!p.id) return { ok: false, reason: "This row has no ID to copy." };
      return { ok: true, clip: { plain: idTitle }, what: idTitle, removed: p.removed.id + p.removed.title };
    case "link":
    case "rich": {
      if (!p.url) return { ok: false, reason: `${name} has no link to copy.` };
      const problem = linkProblem(p.url);
      if (problem) return { ok: false, reason: `The link of ${name} was not copied: ${problem}.` };
      if (format === "link") return { ok: true, clip: { plain: p.url }, what: `the link of ${name}`, removed: 0 };
      const text = idTitle || name;
      return {
        ok: true,
        clip: { plain: `[${mdText(text)}](${mdUrl(p.url)})`, html: `<a href="${htmlEscape(p.url)}">${htmlEscape(text)}</a>` },
        what: `a link to ${name}`,
        removed: p.removed.id + p.removed.title,
      };
    }
  }
}

/**
 * The webview's clipboard. A titled link goes as HTML with a plain-text
 * twin (`navigator.clipboard.write`) where the webview has it; where it
 * does not, or refuses, the plain text alone goes. Answers whether the HTML
 * went. Called from the click or key that asked, so the webview counts it
 * as the person's own action.
 */
export async function writeClip(clip: ClipText): Promise<boolean> {
  const board = typeof navigator === "undefined" ? undefined : navigator.clipboard;
  if (!board) throw new Error("The clipboard is not available.");
  if (clip.html !== undefined && typeof board.write === "function" && typeof ClipboardItem !== "undefined") {
    try {
      await board.write([
        new ClipboardItem({
          "text/html": new Blob([clip.html], { type: "text/html" }),
          "text/plain": new Blob([clip.plain], { type: "text/plain" }),
        }),
      ]);
      return true;
    } catch {
      // Refused (no rich clipboard here): the plain text still goes.
    }
  }
  await board.writeText(clip.plain);
  return false;
}

/** Copy `format` of `data`, and say what happened. */
export async function copyRow(deps: CopyDeps, data: CopyData, format: CopyFormat): Promise<void> {
  const prep = prepareCopy(data, format);
  if (!prep.ok) {
    deps.say(prep.reason, "error");
    return;
  }
  let rich: boolean;
  try {
    rich = await (deps.write ?? writeClip)(prep.clip);
  } catch (e) {
    deps.say(`Not copied: ${e instanceof Error ? e.message : String(e)}`, "error");
    return;
  }
  const short = prep.what.length > 80 ? `${prep.what.slice(0, 79)}…` : prep.what;
  let text = `Copied ${short}`;
  if (prep.clip.html !== undefined && !rich) text += " as Markdown";
  if (prep.removed > 0) text += ` (removed ${prep.removed} hidden character${prep.removed === 1 ? "" : "s"})`;
  deps.say(text, "info");
}

/** Whether `e` is the copy key the rows take: Mod+C (id and title) or
 *  Mod+Shift+C (link); null otherwise. */
export function copyKey(e: KeyboardEvent): "id-title" | "link" | null {
  if (e.altKey || e.isComposing || !hasAppMod(e) || e.key.toLowerCase() !== "c") return null;
  return e.shiftKey ? "link" : "id-title";
}

/** Whether text is selected anywhere in the page (the usual copy then wins). */
function hasSelection(): boolean {
  const sel = typeof window === "undefined" ? null : window.getSelection?.();
  return !!sel && !sel.isCollapsed && sel.toString() !== "";
}

const COPY_ICON =
  '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true" focusable="false">' +
  '<rect x="5.5" y="5.5" width="8" height="8" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.3"/>' +
  '<path d="M3.5 10.5h-.5a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1h6.5a1 1 0 0 1 1 1v.5" fill="none" stroke="currentColor" stroke-width="1.3"/></svg>';

export const COPY_MENU_CSS = `
.chappa-dt-copy{visibility:hidden;display:inline-flex;align-items:center;justify-content:center;width:22px;height:20px;padding:0;border:1px solid transparent;border-radius:var(--ui-radius-sm);background:none;color:var(--ui-text-muted);cursor:pointer;}
.chappa-dt-row:hover .chappa-dt-copy,.chappa-dt-row:focus-within .chappa-dt-copy,.chappa-dt-copy[aria-expanded="true"]{visibility:visible;}
.chappa-dt-copy[data-empty]{visibility:hidden !important;}
.chappa-dt-copy:hover,.chappa-dt-copy:focus-visible,.chappa-dt-copy[aria-expanded="true"]{border-color:var(--ui-border-chip);color:var(--ui-text-strong);}
.chappa-dt-row:focus{outline:none;}
.chappa-dt-row:focus-visible{outline:1px solid var(--ui-accent);outline-offset:-1px;}
.chappa-copy-menu{position:fixed;z-index:50;min-width:200px;max-width:320px;padding:4px;background:var(--ui-bg-control);border:1px solid var(--ui-border-chip);border-radius:var(--ui-radius-md);box-shadow:0 6px 18px var(--ui-shadow-menu);display:flex;flex-direction:column;gap:1px;}
.chappa-copy-item{display:flex;align-items:center;gap:16px;padding:4px 8px;border:0;border-radius:var(--ui-radius-sm);background:none;color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-sans);text-align:left;cursor:pointer;}
.chappa-copy-item:hover,.chappa-copy-item:focus{background:var(--ui-bg-selected);outline:none;}
.chappa-copy-key{margin-left:auto;color:var(--ui-text-faint);font:var(--ui-size-caption) var(--ui-font-sans);}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = COPY_MENU_CSS;
  document.head.appendChild(el);
}

/**
 * A page's copy menu, moved to whichever row opened it. Arrow keys, Home
 * and End move through it, Enter or a click copies, Escape closes it back
 * to where it was opened from without leaving the page, Tab or a click
 * outside closes it.
 */
export class CopyMenu {
  private cur: { el: HTMLElement; key: string; back: HTMLElement; opener: HTMLButtonElement | null } | null = null;

  constructor(
    private readonly host: HTMLElement,
    private readonly deps: CopyDeps,
  ) {
    injectStyles();
    document.addEventListener("mousedown", this.onOutside, true);
  }

  /** The row whose menu is open. */
  get key(): string | null {
    return this.cur?.key ?? null;
  }

  get el(): HTMLElement | null {
    return this.cur?.el ?? null;
  }

  /** A row's copy button: opens the menu under it. Its place is kept when
   *  the row offers nothing to copy (see {@link CopyMenu.paintButton}). */
  button(rowOf: () => CopyRow | null): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chappa-dt-copy";
    b.innerHTML = COPY_ICON;
    b.title = "Copy";
    b.setAttribute("aria-label", "Copy");
    b.setAttribute("aria-haspopup", "menu");
    b.setAttribute("aria-expanded", "false");
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      const row = rowOf();
      if (!row) return;
      if (this.cur?.key === row.key && this.cur.opener === b) {
        this.close();
        return;
      }
      const box = b.getBoundingClientRect();
      this.open(row, { x: box.right, y: box.bottom + 2, alignRight: true }, b, b);
    });
    return b;
  }

  /** Show or keep (unseen, in place) a row's copy button. */
  static paintButton(b: HTMLButtonElement, data: CopyData): void {
    const any = copyFormats(data).length > 0;
    if (any) delete b.dataset.empty;
    else b.dataset.empty = "";
    b.tabIndex = any ? 0 : -1;
  }

  /** Wire a row: its right-click, its context-menu key and its copy keys. */
  bindRow(el: HTMLElement, rowOf: () => CopyRow | null): void {
    if (!el.hasAttribute("tabindex")) el.tabIndex = -1;
    el.addEventListener("contextmenu", (e) => {
      const t = e.target as HTMLElement | null;
      if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement) return;
      e.preventDefault();
      const row = rowOf();
      if (!row || copyFormats(row.data).length === 0) return;
      this.open(row, { x: e.clientX, y: e.clientY }, el, null);
    });
    el.addEventListener("keydown", (e) => {
      const t = e.target as HTMLElement | null;
      if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t?.isContentEditable) return;
      if (this.cur?.el.contains(t)) return;
      if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey)) {
        const row = rowOf();
        if (!row || copyFormats(row.data).length === 0) return;
        e.preventDefault();
        const box = (t ?? el).getBoundingClientRect();
        this.open(row, { x: box.left, y: box.bottom + 2 }, t ?? el, null);
        return;
      }
      const format = copyKey(e);
      if (!format || hasSelection()) return;
      const row = rowOf();
      if (!row) return;
      e.preventDefault();
      e.stopPropagation();
      // A row without a title still copies its id.
      const p = copyParts(row.data);
      void copyRow(this.deps, row.data, format === "id-title" && !p.title ? "id" : format);
    });
  }

  /** Open the menu for `row` at `at` (fixed, kept on screen). `back` is
   *  where focus returns when it closes. */
  open(row: CopyRow, at: { x: number; y: number; alignRight?: boolean }, back: HTMLElement, opener: HTMLButtonElement | null): void {
    this.close();
    const formats = copyFormats(row.data);
    if (formats.length === 0) return;
    const menu = document.createElement("div");
    menu.className = "chappa-copy-menu";
    menu.setAttribute("role", "menu");
    menu.setAttribute("aria-label", "Copy");
    menu.dataset.key = row.key;
    for (const f of formats) {
      const item = document.createElement("button");
      item.type = "button";
      item.className = "chappa-copy-item";
      item.setAttribute("role", "menuitem");
      item.tabIndex = -1;
      item.dataset.format = f;
      const label = document.createElement("span");
      label.textContent = LABELS[f];
      item.appendChild(label);
      const key = KEYS[f];
      if (key) {
        const hint = document.createElement("span");
        hint.className = "chappa-copy-key";
        hint.textContent = shortcutLabel(key);
        item.appendChild(hint);
      }
      item.addEventListener("click", (e) => {
        e.stopPropagation();
        this.close(true);
        void copyRow(this.deps, row.data, f);
      });
      menu.appendChild(item);
    }
    menu.addEventListener("keydown", this.onMenuKey);
    menu.addEventListener("click", (e) => e.stopPropagation());
    menu.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      e.stopPropagation();
    });
    this.host.appendChild(menu);
    const box = menu.getBoundingClientRect();
    const w = window.innerWidth || 0;
    const h = window.innerHeight || 0;
    const x = at.alignRight ? at.x - box.width : at.x;
    menu.style.left = `${Math.max(0, w ? Math.min(x, w - box.width) : x)}px`;
    menu.style.top = `${Math.max(0, h ? Math.min(at.y, h - box.height) : at.y)}px`;
    this.cur = { el: menu, key: row.key, back, opener };
    opener?.setAttribute("aria-expanded", "true");
    (menu.firstElementChild as HTMLElement | null)?.focus();
  }

  /** Close the menu; `refocus` returns focus where it was opened from. */
  close(refocus = false): void {
    const cur = this.cur;
    if (!cur) return;
    this.cur = null;
    cur.opener?.setAttribute("aria-expanded", "false");
    cur.el.remove();
    if (refocus && cur.back.isConnected) cur.back.focus();
  }

  dispose(): void {
    this.close();
    document.removeEventListener("mousedown", this.onOutside, true);
  }

  private onMenuKey = (e: KeyboardEvent): void => {
    const cur = this.cur;
    if (!cur) return;
    const items = [...cur.el.querySelectorAll<HTMLButtonElement>(".chappa-copy-item")];
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    const go = (i: number): void => {
      e.preventDefault();
      items[(i + items.length) % items.length]?.focus();
    };
    if (isBackKey(e)) {
      // Closes the menu only: the page stays.
      e.preventDefault();
      e.stopPropagation();
      this.close(true);
    } else if (e.key === "ArrowDown") go(at + 1);
    else if (e.key === "ArrowUp") go(at < 0 ? -1 : at - 1);
    else if (e.key === "Home") go(0);
    else if (e.key === "End") go(-1);
    else if (e.key === "Tab") {
      e.preventDefault();
      this.close(true);
    }
  };

  private onOutside = (e: MouseEvent): void => {
    if (!this.cur) return;
    const t = e.target as Node;
    if (this.cur.el.contains(t) || this.cur.opener?.contains(t)) return;
    this.close();
  };
}
