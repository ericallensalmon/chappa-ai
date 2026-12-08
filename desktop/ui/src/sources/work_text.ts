// Work item references found in text the person brings in (a chat message,
// an email, a pasted link), for "Start work from text…".
//
// Only what the trusted sources declare counts: a key found by a source's
// `issueKeys` pattern (the small grammar `issue_links.ts` reads and matches
// in one forward pass, never handed to `RegExp`), a link built on a
// source's `issueKeys` URL template, or a link equal to a loaded work
// item's own link. Every link must be on a host its source declared; text
// that only looks like a key or a tracker link to someone else's server is
// not a match. Nothing here opens or runs anything: the dialog shows what
// was found and the person picks.
//
// The text is the person's clipboard, so it can be anything and any size:
// it is cut to `SCAN_TEXT_MAX` characters, links are read by a plain
// character scan with a length cap, and at most `FOUND_MAX` matches are
// kept.

import type * as ipc from "../ipc";
import { findKeys, issueLinkRules, issueUrl, onDeclaredHost, type IssueLinkRule, type IssueLinkSource } from "./issue_links";

/** The most characters of the text that are looked at. */
export const SCAN_TEXT_MAX = 16_000;
/** The longest link read; a longer run is not a link this finds. */
export const LINK_MAX = 2048;
/** The most matches kept. */
export const FOUND_MAX = 50;

/** What the finder reads of a listed source. */
export type WorkTextSource = IssueLinkSource & Pick<ipc.SourceDto, "label">;

/** What the finder reads of a loaded work item. */
export interface WorkTextRow {
  /** `<sourceId>|<key>`. */
  id: string;
  key: string;
  sourceId: string;
  title: string;
  url: string | null;
}

/** One reference found in the text. */
export interface FoundRef {
  key: string;
  sourceId: string;
  sourceLabel: string;
  /** Where the item opens: on one of the source's declared hosts. */
  url: string | null;
  /** Found as a key in the text, or through a link. */
  how: "key" | "link";
  /** The loaded work item it names, if the Work list has it. */
  rowId: string | null;
  title: string | null;
}

const isAlnum = (c: number): boolean => (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122);

/** Characters that end a link in running text. */
const LINK_STOP = new Set([..." \t\r\n<>\"'`()[]{}|\\^"].map((c) => c.charCodeAt(0)));
/** Punctuation that closes a sentence rather than belongs to a link. */
const TRAILING = new Set([...".,;:!?"].map((c) => c.charCodeAt(0)));

/** The `http(s)://` links in `text`, in order: each starts at a word
 *  boundary and runs to whitespace, a bracket or a quote, without the
 *  sentence punctuation after it. A run longer than {@link LINK_MAX} is
 *  skipped. */
export function linksIn(text: string): string[] {
  const out: string[] = [];
  let from = 0;
  while (from < text.length) {
    const at = text.indexOf("http", from);
    if (at < 0) break;
    from = at + 4;
    if (at > 0 && isAlnum(text.charCodeAt(at - 1))) continue;
    const scheme = text.startsWith("https://", at) ? 8 : text.startsWith("http://", at) ? 7 : 0;
    if (scheme === 0) continue;
    let end = at + scheme;
    while (end < text.length && end - at <= LINK_MAX) {
      const c = text.charCodeAt(end);
      if (c < 0x21 || c === 0x7f || LINK_STOP.has(c)) break;
      end++;
    }
    if (end - at > LINK_MAX) {
      from = end;
      continue;
    }
    while (end > at + scheme && TRAILING.has(text.charCodeAt(end - 1))) end--;
    if (end > at + scheme) out.push(text.slice(at, end));
    from = end;
  }
  return out;
}

/** The key a link built on `rule`'s URL template names, or null. The part
 *  after the template's prefix must start with exactly one key and go on
 *  with the template's rest (or, when the key ends the template, with
 *  nothing, a path, a query or a fragment). */
export function keyOfLink(link: string, rule: IssueLinkRule): string | null {
  const [prefix, suffix] = rule.url.split("{key}");
  if (suffix === undefined || !link.startsWith(prefix)) return null;
  const rest = link.slice(prefix.length);
  const hit = findKeys(rest, rule.parts)[0];
  if (!hit || hit[0] !== 0) return null;
  const key = rest.slice(0, hit[1]);
  const after = rest.slice(hit[1]);
  const fits = suffix === "" ? after === "" || "/?#".includes(after[0]) : after === suffix || after.startsWith(suffix);
  if (!fits) return null;
  return onDeclaredHost(issueUrl(rule.url, key), rule.hosts) ? key : null;
}

/** A link without its trailing slashes (a plain loop: the text is anyone's). */
function normalLink(url: string): string {
  let end = url.length;
  while (end > 0 && url.charCodeAt(end - 1) === 47) end--;
  return url.slice(0, end);
}

/**
 * The work item references in `text`: links first (a template link or a
 * loaded item's own link), then keys, once each per source and key, at
 * most {@link FOUND_MAX}. Only trusted sources count.
 */
export function findWorkRefs(text: string, sources: readonly WorkTextSource[], rows: readonly WorkTextRow[]): FoundRef[] {
  const scanned = text.length > SCAN_TEXT_MAX ? text.slice(0, SCAN_TEXT_MAX) : text;
  const rules = issueLinkRules(sources);
  const trusted = new Map(sources.filter((s) => s.trusted).map((s) => [s.id, s]));
  const labelOf = (id: string): string => trusted.get(id)?.label ?? id;
  const rowFor = (sourceId: string, key: string): WorkTextRow | undefined =>
    rows.find((r) => r.sourceId === sourceId && r.key === key) ?? rows.find((r) => r.key === key);
  const out: FoundRef[] = [];
  const seen = new Set<string>();
  const add = (ref: FoundRef): void => {
    const id = `${ref.sourceId}\u0000${ref.key}`;
    if (seen.has(id) || out.length >= FOUND_MAX) return;
    seen.add(id);
    out.push(ref);
  };
  for (const link of linksIn(scanned)) {
    let matched = false;
    for (const rule of rules) {
      const key = keyOfLink(link, rule);
      if (key === null) continue;
      const row = rowFor(rule.sourceId, key);
      add({ key, sourceId: rule.sourceId, sourceLabel: labelOf(rule.sourceId), url: issueUrl(rule.url, key), how: "link", rowId: row?.id ?? null, title: row?.title ?? null });
      matched = true;
      break;
    }
    if (matched) continue;
    // A loaded item's own link, on a host its source declared.
    const row = rows.find((r) => r.url !== null && normalLink(r.url) === normalLink(link));
    const source = row ? trusted.get(row.sourceId) : undefined;
    if (row && source && onDeclaredHost(row.url!, source.trust?.linkHosts ?? [])) {
      add({ key: row.key, sourceId: row.sourceId, sourceLabel: labelOf(row.sourceId), url: row.url, how: "link", rowId: row.id, title: row.title });
    }
  }
  for (const rule of rules) {
    for (const [start, end] of findKeys(scanned, rule.parts)) {
      const key = scanned.slice(start, end);
      const url = issueUrl(rule.url, key);
      if (!onDeclaredHost(url, rule.hosts)) continue;
      const row = rowFor(rule.sourceId, key);
      add({ key, sourceId: rule.sourceId, sourceLabel: labelOf(rule.sourceId), url, how: "key", rowId: row?.id ?? null, title: row?.title ?? null });
    }
  }
  return out;
}

/** A link as the dialog shows it: its host first, then the rest. */
export function hostFirst(url: string): { host: string; rest: string } | null {
  let u: URL;
  try {
    u = new URL(url);
  } catch {
    return null;
  }
  const rest = `${u.pathname === "/" ? "" : u.pathname}${u.search}${u.hash}`;
  return { host: u.host, rest };
}

/** The search offered when the text names no item: its first line with
 *  text, spaces collapsed, at most 80 characters. */
export function searchSuggestion(text: string): string {
  const scanned = text.length > SCAN_TEXT_MAX ? text.slice(0, SCAN_TEXT_MAX) : text;
  const line = scanned.split(/\r?\n/).find((l) => l.trim() !== "") ?? "";
  return line.trim().split(/\s+/).join(" ").slice(0, 80);
}

// ---- the drafted reply --------------------------------------------------------

/** A reply as the agent drafted it. */
export interface Draft {
  summary: string;
  reply: string;
}

/** Split the agent's answer into its `SUMMARY:` and `REPLY:` sections;
 *  an answer without them is all reply. */
export function parseDraft(answer: string): Draft {
  const lines = answer.replace(/\r\n/g, "\n").split("\n");
  const head = (l: string, name: string): string | null => {
    const t = l.trim();
    return t.toUpperCase().startsWith(`${name}:`) ? t.slice(name.length + 1).trim() : null;
  };
  const s = lines.findIndex((l) => head(l, "SUMMARY") !== null);
  const r = lines.findIndex((l, i) => i > s && head(l, "REPLY") !== null);
  if (r < 0) return { summary: "", reply: answer.trim() };
  const summary = s < 0 ? "" : [head(lines[s], "SUMMARY")!, ...lines.slice(s + 1, r)].join("\n").trim();
  const reply = [head(lines[r], "REPLY")!, ...lines.slice(r + 1)].join("\n").trim();
  return { summary, reply };
}

/** Where a drafting agent's events stand. */
export type DraftProgress =
  | { state: "working"; toolCalls: number }
  | { state: "done"; answer: string; toolCalls: number }
  | { state: "failed"; reason: string; toolCalls: number };

/** Read the drafting agent's events so far: done at the end of its first
 *  turn (the turn's result, else its text), failed on an error. */
export function draftProgress(events: readonly ipc.AgentEventDto[]): DraftProgress {
  let toolCalls = 0;
  const text: string[] = [];
  for (const e of events) {
    const p = e.payload ?? {};
    if (e.kind === "tool_call" && p.phase !== "result") toolCalls++;
    else if (e.kind === "text" && !p.thinking && typeof p.text === "string") text.push(p.text);
    else if (e.kind === "error") {
      const m = p.message ?? p.error ?? p.subtype;
      return { state: "failed", reason: typeof m === "string" && m !== "" ? m : "the agent reported an error", toolCalls };
    } else if (e.kind === "turn_ended") {
      const answer = typeof p.result === "string" && p.result.trim() !== "" ? p.result : text.join("\n");
      return answer.trim() === "" ? { state: "failed", reason: "the agent answered nothing", toolCalls } : { state: "done", answer, toolCalls };
    }
  }
  return { state: "working", toolCalls };
}

/** The agent tools offered for a draft: enabled claude tools on this
 *  machine, run as the person (the CLI reads the text from standard input
 *  and runs with every tool off). Rust checks again and refuses the rest. */
export function draftTools(tools: readonly ipc.AgentToolDto[]): ipc.AgentToolDto[] {
  return tools.filter((t) => t.enabled && t.tool_type === "claude" && t.runtime?.kind !== "docker_exec" && !t.run_as);
}
