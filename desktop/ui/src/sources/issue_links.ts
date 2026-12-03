// Issue keys as links: a trusted source may declare, in its manifest, a
// pattern for its tracker's keys and the URL each key opens
// (`issueKeys: {pattern, url}`). Wherever the app draws a PR's title or
// branch, every key a trusted source's pattern finds becomes a link to that
// source's URL, whether or not the item is in the Work list.
//
// Everything stays text: the title is split into plain text nodes and link
// elements built here, never parsed as HTML. A link is drawn only when the
// filled URL is on a host the declaring source declared (Rust checks the
// same again when it is opened, and checked the template when it read the
// manifest); anything else stays plain text.
//
// The pattern is the small grammar Rust accepts (see `issue_keys.rs`), read
// here by its own reader and matched in one forward pass: it is never
// handed to `RegExp`, so a pattern can never make drawing a title slow.

import type * as ipc from "../ipc";
import { openChecked, type SourceViewDeps } from "./view_common";

/** One part of a key pattern: the ASCII characters it takes and how many. */
export interface KeyPart {
  chars: ReadonlySet<number>;
  min: number;
  max: number;
}

export const KEY_PATTERN_MAX = 64;
export const KEY_PARTS_MAX = 8;
export const KEY_REPEAT_MAX = 32;
const LITERALS = "-_#!";

const isAlnum = (c: number): boolean => (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122);
const kind = (c: number): number => (c >= 48 && c <= 57 ? 1 : c >= 65 && c <= 90 ? 2 : c >= 97 && c <= 122 ? 3 : 0);

function readSet(body: string): Set<number> | null {
  if (body === "") return null;
  const set = new Set<number>();
  for (let j = 0; j < body.length; ) {
    const c = body.charCodeAt(j);
    if (!isAlnum(c) && body[j] !== "_") return null;
    if (body[j + 1] === "-") {
      if (j + 2 >= body.length) return null;
      const end = body.charCodeAt(j + 2);
      if (kind(c) === 0 || kind(c) !== kind(end) || end < c) return null;
      for (let x = c; x <= end; x++) set.add(x);
      j += 3;
    } else {
      set.add(c);
      j += 1;
    }
  }
  return set;
}

function readCount(body: string): [number, number] | null {
  const m = /^(\d{1,2})(?:,(\d{1,2}))?$/.exec(body);
  if (!m) return null;
  const min = Number(m[1]);
  const max = m[2] === undefined ? min : Number(m[2]);
  return min >= 1 && max <= KEY_REPEAT_MAX && min <= max ? [min, max] : null;
}

/** A pattern's parts, or null when it is outside the grammar. */
export function parseKeyPattern(pattern: string): KeyPart[] | null {
  if (pattern === "" || pattern.length > KEY_PATTERN_MAX || !/^[\x20-\x7e]+$/.test(pattern)) return null;
  const parts: KeyPart[] = [];
  let i = 0;
  while (i < pattern.length) {
    let chars: Set<number> | null;
    const ch = pattern[i];
    if (ch === "\\") {
      if (pattern[i + 1] !== "d") return null;
      chars = new Set(Array.from({ length: 10 }, (_, k) => 48 + k));
      i += 2;
    } else if (ch === "[") {
      const close = pattern.indexOf("]", i + 1);
      if (close < 0) return null;
      chars = readSet(pattern.slice(i + 1, close));
      if (!chars) return null;
      i = close + 1;
    } else if (isAlnum(pattern.charCodeAt(i)) || LITERALS.includes(ch)) {
      chars = new Set([pattern.charCodeAt(i)]);
      i += 1;
    } else {
      return null;
    }
    let count: [number, number] = [1, 1];
    if (pattern[i] === "{") {
      const close = pattern.indexOf("}", i + 1);
      const read = close < 0 ? null : readCount(pattern.slice(i + 1, close));
      if (!read) return null;
      count = read;
      i = close + 1;
    }
    parts.push({ chars, min: count[0], max: count[1] });
    if (parts.length > KEY_PARTS_MAX) return null;
  }
  for (let k = 0; k + 1 < parts.length; k++) {
    const a = parts[k];
    if (a.min !== a.max && [...a.chars].some((c) => parts[k + 1].chars.has(c))) return null;
  }
  if (parts.reduce((n, p) => n + p.min, 0) < 2) return null;
  return parts;
}

/** Where the keys are in `text`: `[start, end)` each, in order. A key does
 *  not run on into a letter or digit on either side. */
export function findKeys(text: string, parts: readonly KeyPart[]): [number, number][] {
  const word = (i: number): boolean => i >= 0 && i < text.length && isAlnum(text.charCodeAt(i));
  const out: [number, number][] = [];
  let start = 0;
  while (start < text.length) {
    if (word(start - 1)) {
      start++;
      continue;
    }
    let at = start;
    let ok = true;
    for (const p of parts) {
      let n = 0;
      while (n < p.max && at < text.length && p.chars.has(text.charCodeAt(at))) {
        at++;
        n++;
      }
      if (n < p.min) {
        ok = false;
        break;
      }
    }
    if (ok && !word(at)) {
      out.push([start, at]);
      start = at;
    } else {
      start++;
    }
  }
  return out;
}

/** Whether `url` opens on one of `hosts`, by the rule Rust enforces: https
 *  (or http, which Rust further limits to this machine), the host exact,
 *  its port part of it unless it is the scheme's default; `host:*` is that
 *  host on any port. */
export function onDeclaredHost(url: string, hosts: readonly string[]): boolean {
  let u: URL;
  try {
    u = new URL(url);
  } catch {
    return false;
  }
  if ((u.protocol !== "https:" && u.protocol !== "http:") || u.username || u.password) return false;
  const host = u.host.toLowerCase();
  const name = u.hostname.toLowerCase();
  const defaultPort = u.protocol === "https:" ? "443" : "80";
  return hosts.some((h) => {
    const entry = h.toLowerCase();
    if (entry.endsWith(":*")) return entry.slice(0, -2) === name;
    const bare = entry.endsWith(`:${defaultPort}`) ? entry.slice(0, -(defaultPort.length + 1)) : entry;
    return bare === host;
  });
}

/** A source's checked rule. */
export interface IssueLinkRule {
  sourceId: string;
  parts: KeyPart[];
  url: string;
  hosts: readonly string[];
}

/** What the linkifier reads of a listed source. */
export type IssueLinkSource = Pick<ipc.SourceDto, "id" | "trusted"> & Partial<Pick<ipc.SourceDto, "trust" | "issueKeys">>;

/** The rules of the trusted sources that declare one, in listing order
 *  (the first source whose key sits at a place wins it). */
export function issueLinkRules(sources: readonly IssueLinkSource[] | undefined): IssueLinkRule[] {
  const out: IssueLinkRule[] = [];
  for (const s of sources ?? []) {
    const keys = s.issueKeys;
    if (!s.trusted || !keys || typeof keys.pattern !== "string" || typeof keys.url !== "string") continue;
    const parts = parseKeyPattern(keys.pattern);
    if (!parts || keys.url.split("{key}").length !== 2) continue;
    out.push({ sourceId: s.id, parts, url: keys.url, hosts: s.trust?.linkHosts ?? [] });
  }
  return out;
}

/** The URL a key opens: the key fills `{key}`, encoded. */
export const issueUrl = (template: string, key: string): string => template.replace("{key}", encodeURIComponent(key));

/** A piece of linked text: plain, or a key with where it opens. */
export type LinkedPiece = { text: string } | { text: string; url: string; sourceId: string };

/** `text` cut into plain pieces and key links. */
export function linkPieces(text: string, rules: readonly IssueLinkRule[]): LinkedPiece[] {
  const hits: { start: number; end: number; url: string; sourceId: string }[] = [];
  for (const r of rules) {
    for (const [start, end] of findKeys(text, r.parts)) {
      if (hits.some((h) => start < h.end && h.start < end)) continue;
      const url = issueUrl(r.url, text.slice(start, end));
      if (onDeclaredHost(url, r.hosts)) hits.push({ start, end, url, sourceId: r.sourceId });
    }
  }
  hits.sort((a, b) => a.start - b.start);
  const out: LinkedPiece[] = [];
  let at = 0;
  for (const h of hits) {
    if (h.start > at) out.push({ text: text.slice(at, h.start) });
    out.push({ text: text.slice(h.start, h.end), url: h.url, sourceId: h.sourceId });
    at = h.end;
  }
  if (at < text.length || out.length === 0) out.push({ text: text.slice(at) });
  return out;
}

export const ISSUE_LINK_CSS = `
.chappa-issue-link{color:var(--ui-accent);cursor:pointer;text-decoration:underline dotted;text-underline-offset:2px;}
.chappa-issue-link:hover{text-decoration:underline;}
.chappa-issue-link:focus-visible{outline:1px solid var(--ui-accent);outline-offset:1px;}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = ISSUE_LINK_CSS;
  document.head.appendChild(el);
}

const ruleCache = new WeakMap<readonly IssueLinkSource[], IssueLinkRule[]>();

/**
 * Draw `text` into `parent` (replacing what it held) with every issue key a
 * trusted source declares as a link through the checked opener. The one
 * call a view makes: the sources are the listing it already has. Inside a
 * button the link is reached by pointer only (a button cannot hold another
 * focus stop); elsewhere it is a keyboard stop too.
 */
export function paintLinkedText(
  parent: HTMLElement,
  text: string,
  sources: readonly IssueLinkSource[] | undefined,
  deps: Pick<SourceViewDeps, "openLink" | "say">,
): void {
  let rules: IssueLinkRule[] = [];
  if (sources) {
    rules = ruleCache.get(sources) ?? issueLinkRules(sources);
    ruleCache.set(sources, rules);
  }
  parent.textContent = "";
  const pieces = rules.length ? linkPieces(text, rules) : [{ text }];
  if (pieces.length === 1 && !("url" in pieces[0])) {
    parent.textContent = text;
    return;
  }
  injectStyles();
  const inButton = parent.closest("button") !== null;
  for (const p of pieces) {
    if (!("url" in p)) {
      parent.appendChild(document.createTextNode(p.text));
      continue;
    }
    const a = document.createElement("span");
    a.className = "chappa-issue-link";
    a.setAttribute("role", "link");
    a.dataset.url = p.url;
    a.textContent = p.text;
    a.title = `Open ${p.url}`;
    if (!inButton) a.tabIndex = 0;
    const open = (e: Event): void => {
      e.preventDefault();
      e.stopPropagation();
      openChecked(deps as SourceViewDeps, p.sourceId, p.url);
    };
    a.addEventListener("mousedown", (e) => e.stopPropagation());
    a.addEventListener("click", open);
    a.addEventListener("keydown", (e) => {
      if (e.key === "Enter") open(e);
    });
    parent.appendChild(a);
  }
}
