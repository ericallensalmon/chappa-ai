// The Environment view's model: one block per trusted source serving the
// view (each source is its own stack, so nothing merges across sources),
// its components grouped, every state mapped to one tone, and the level of
// the rail's alert dot. Pure (no DOM, no ipc): the page, the rail, Needs you
// and the notification rules all read it, and the tests feed it the fixture.
//
// What decides a component's colour is its state alone, never its exit code:
// a source tracks whether the component is WANTED running (desired state)
// and reports `stopped-problem` or `stopped-idle` from that, so a 137 and a 0
// look the same here and the code is only shown in the row's details.
//
// A payload arrives exactly as the source sent it, so nothing here trusts its
// shape: a component without an id is skipped and counted, an optional field
// of the wrong type reads as absent, an unknown state reads as a muted
// "unknown", and unknown fields are ignored.

import { readBanners, readSections } from "./sections";
import type { Banner, ComponentState, Link, Placement, Section, Severity } from "./types";
import {
  oneLine,
  readBadges,
  summarizeFreshness,
  wrongContract,
  type Chip,
  type FreshnessSummary,
  type NeedsUpdate,
  type Tone,
  type ViewPayload,
} from "./prs_model";

/** What the page shows for each state, in the contract's table order. */
export interface StateInfo {
  tone: Tone;
  /** The state as the row's text says it. */
  text: string;
  /** The phrase of the header count ("2 deployed but not running"). */
  count: (n: number) => string;
  /** Counts toward the alert dot, Needs you and notifications. */
  red: boolean;
  /** What the state means, for the tooltip. */
  title: string;
}

const n = (k: number): string => String(k);

export const STATES: Record<ComponentState, StateInfo> = {
  up: { tone: "ok", text: "up", count: (k) => `${n(k)} up`, red: false, title: "Running; its probe passes, or it has none" },
  starting: { tone: "warn", text: "starting", count: (k) => `${n(k)} starting`, red: false, title: "Running; its health check has not passed yet" },
  unhealthy: { tone: "bad", text: "unhealthy", count: (k) => `${n(k)} unhealthy`, red: true, title: "Running, but its probe or health check keeps failing" },
  crashloop: { tone: "bad", text: "crash loop", count: (k) => `${n(k)} in a crash loop`, red: true, title: "Restarting now, or restarted three or more times" },
  "stopped-problem": {
    tone: "bad",
    text: "deployed but not running",
    count: (k) => `${n(k)} deployed but not running`,
    red: true,
    title: "Not running, though it is wanted running: it was brought up and no stop was asked for since",
  },
  "stopped-idle": {
    tone: "muted",
    text: "stopped",
    count: (k) => `${n(k)} stopped`,
    red: false,
    title: "Not running and not wanted running: stopped on request, or started on demand and stopped again",
  },
  "oneshot-ok": { tone: "muted", text: "ran ok", count: (k) => `${n(k)} ran ok`, red: false, title: "A one-shot job that ran to exit 0" },
  "oneshot-failed": { tone: "bad", text: "failed", count: (k) => `${n(k)} failed`, red: true, title: "A one-shot job that exited non-zero" },
  "not-deployed": {
    tone: "muted",
    text: "not deployed",
    count: (k) => `${n(k)} not deployed`,
    red: false,
    title: "Never started, or not part of what this stack brings up",
  },
};

/** The nine states in table order. */
export const STATE_ORDER = Object.keys(STATES) as ComponentState[];

/** What a state the app does not know reads as. */
export const UNKNOWN_STATE: Omit<StateInfo, "count"> = {
  tone: "muted",
  text: "unknown",
  red: false,
  title: "The source reported a state this app does not know",
};

const isState = (s: string): s is ComponentState => Object.prototype.hasOwnProperty.call(STATES, s);

/** A state's info; an unknown state reads as muted "unknown". */
export function stateInfo(state: string): Omit<StateInfo, "count"> {
  return isState(state) ? STATES[state] : UNKNOWN_STATE;
}

/** What each source mode means, for the source cell's tooltip. */
export const MODE_TITLES: Record<string, string> = {
  prebuilt: "prebuilt: runs a saved image, as built elsewhere",
  source: "source: runs an image built here from the repository at this ref",
  dev: "dev: runs as a process from your working copy, so your edits show",
};

/** What each probe rule passes on. */
export const PROBE_RULES: Record<string, string> = {
  health: "passes on 2xx only",
  web: "passes on 2xx or 3xx",
  any: "passes on any HTTP answer",
};

export interface SourceCell {
  mode: string;
  /** "dev · abc-1-health @ 1a2b3c4". */
  text: string;
  title: string;
}

export interface ProbeCell {
  up: boolean;
  rule: string;
  url: string;
  status: number | null;
  /** "health up 200", or "health down: no response". */
  text: string;
  /** The rule, the url, and why it is down. */
  title: string;
}

/** The ENDPOINT column: whether the component's probe answers. */
export interface EndpointCell {
  text: "answers" | "no answer" | "–";
  tone: Tone;
  title: string;
}

/** One label/value pair of the compact facts line. */
export interface FactPair {
  label: string;
  value: string;
  /** The section it comes from, for the tooltip. */
  section: string;
  /** The chip's colour: the row's `tone`, else that of a `bad` / `warn`
   *  badge on it; null reads neutral. */
  tone: Tone | null;
}

/** A section the source marked with a `status`: one badge in the header
 *  ("Data: clean ✓") that opens the section's rows. */
export interface EnvStatus {
  /** The section's id (its open state is kept per id). */
  id: string;
  /** "Data: clean ✓". */
  text: string;
  tone: Tone;
  /** The section's title, for the tooltip. */
  title: string;
  section: Section;
}

/** A component in a red state, as the one problem banner lists it. */
export interface EnvProblem {
  id: string;
  key: string;
  /** "core: deployed but not running". */
  text: string;
  /** The row's hint, else what its state means. */
  title: string;
}

export interface EnvLink {
  label: string;
  url: string;
  /** The one to open in a browser (the component's UI). */
  browser: boolean;
}

export interface EnvAlert {
  text: string;
  severity: "warn" | "bad";
  componentId: string | null;
  /** It only restates a component's red state (`kind: "state"`): the
   *  problem banner says it, so the header does not draw it again. */
  state: boolean;
  /** It restates a fact the source marks with a severity (`kind: "fact"`):
   *  the quieter header's verdict counts that fact, not the alert too. The
   *  line still shows, as it always did. */
  fact: boolean;
}

export interface EnvRow {
  /** The component's id (unique within its source). */
  id: string;
  /** Stable across polls and sources: `<sourceId>|<id>`. */
  key: string;
  sourceId: string;
  sourceLabel: string;
  label: string;
  group: string;
  oneshot: boolean;
  /** The raw state as sent. */
  state: string;
  stateText: string;
  stateTitle: string;
  tone: Tone;
  red: boolean;
  notDeployed: boolean;
  /** Uptime, restarts, exit code: shown, never deciding the colour. */
  details: string[];
  /** The UPTIME column ("3h 12m"), empty when not reported. */
  uptime: string;
  source: SourceCell | null;
  /** The MODE / SOURCE column's second line: short commit and ref. */
  sourceLine: string;
  probe: ProbeCell | null;
  endpoint: EndpointCell;
  links: EnvLink[];
  hint: string;
  badges: Chip[];
  /** Alerts that name this component. */
  alerts: EnvAlert[];
  /** Folded in the row; their actions are the component's. */
  sections: Section[];
  /** The ids of the component's own actions (not its sections'). */
  actionIds: string[];
  /** Any action at all, its sections' included. */
  hasActions: boolean;
}

export interface EnvGroup {
  id: string;
  label: string;
  rows: EnvRow[];
  /** The ids of the group's own actions (drawn on its header). */
  actionIds: string[];
}

/** One source's stack. */
export interface EnvBlock {
  sourceId: string;
  sourceLabel: string;
  /** The source has served a payload. */
  hasData: boolean;
  /** The non-zero counts, table order ("1 up", "2 stopped"). */
  header: string[];
  /** The same counts as toned chips, plus "endpoints a/b" when any
   *  component has a probe. */
  chips: Chip[];
  /** The ids of the stack-wide actions (`actions` of the answer). */
  actionIds: string[];
  /** The facts as label/value chips (the meta and status sections are
   *  not among them). */
  factsLine: FactPair[];
  /** The runner's metadata (`kind: "meta"` sections): one muted line. */
  meta: FactPair[];
  /** The `status` sections, one badge each. */
  statuses: EnvStatus[];
  /** The components in a red state, in table order. */
  problems: EnvProblem[];
  groups: EnvGroup[];
  /** How many components are `not-deployed` (hidden behind the toggle). */
  notDeployed: number;
  alerts: EnvAlert[];
  /** Drawn by the shared section renderer; their actions are the view's. */
  facts: Section[];
  /** The view-level banners; their actions are the view's own (no key). */
  banners: Banner[];
  /** The stack's job chips (also at the end of `chips`). */
  jobs: Chip[];
  /** Set when the source marks its facts with `severity`: the quieter
   *  header replaces the count chips, the facts line and the meta line. */
  quiet: QuietHeader | null;
}

/** One status entry of the quieter header: a fact row, or a `status`
 *  section's badge. */
export interface EnvEntry {
  /** Stable within the stack: `<section id>|<row number>`, or
   *  `<section id>|status` for a badge. */
  id: string;
  label: string;
  value: string;
  severity: Severity;
  /** As the source placed it (the row's, else its section's), or null. */
  placement: Placement | null;
  sectionId: string;
  /** The section's title, for the tooltip. */
  section: string;
  /** The row's first link: the identity line draws the value as it. */
  link: Link | null;
  /** Set for a `status` section's badge: it opens the section's rows. */
  status: EnvStatus | null;
}

/** One count of the quieter header ("3 up"). */
export interface EnvCount {
  key: "up" | "starting" | "down" | "stopped";
  n: number;
  text: string;
  tone: Tone;
  title: string;
}

/** The one pill that sums the stack up. */
export interface EnvVerdict {
  text: string;
  tone: Tone;
  title: string;
  problems: number;
  warnings: number;
}

/** The quieter status header: one verdict, the counts once as text, only
 *  what is not ok beside the verdict, one identity line, the rest under
 *  Details. */
export interface QuietHeader {
  verdict: EnvVerdict;
  /** Non-zero only, in this order: up, starting, down, stopped. */
  counts: EnvCount[];
  /** `warning` / `problem` entries placed in the header, worst first. */
  chips: EnvEntry[];
  /** Every `ok` / `warning` / `problem` entry, worst first: what the
   *  verdict opens. */
  checks: EnvEntry[];
  /** `info` entries placed in the header: hostname, bound item, channel. */
  identity: EnvEntry[];
  /** What Details lists, by section (its actions go with it). */
  details: { section: Section; entries: EnvEntry[] }[];
}

export type AlertLevel = "bad" | "warn" | null;

export interface EnvironmentModel {
  blocks: EnvBlock[];
  freshness: FreshnessSummary;
  needsUpdate: NeedsUpdate[];
  hasData: boolean;
  /** The rail's dot: the worst of the alerts and the red components. */
  alertLevel: AlertLevel;
  /** Every component in a red state, in block order. */
  red: EnvRow[];
}

const str = (v: unknown): string | null => (typeof v === "string" ? v : null);
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const text = (v: unknown): string => oneLine(str(v) ?? "");

/** The short form of a commit: the first seven characters. */
export const shortCommit = (sha: string): string => sha.slice(0, 7);

export function readSourceCell(v: unknown): SourceCell | null {
  const s = obj(v);
  const mode = text(s?.mode);
  if (!s || !mode) return null;
  const ref = text(s.ref);
  const commit = text(s.commit);
  const where = [ref, commit ? `@ ${shortCommit(commit)}` : ""].filter(Boolean).join(" ");
  const title = [MODE_TITLES[mode] ?? mode, ref ? `ref ${ref}` : "", commit ? `commit ${commit}` : ""].filter(Boolean).join("\n");
  return { mode, text: where ? `${mode} · ${where}` : mode, title };
}

export function readProbe(v: unknown): ProbeCell | null {
  const p = obj(v);
  const url = text(p?.url);
  if (!p || !url || typeof p.up !== "boolean") return null;
  // `health` is the default and the strict one.
  const rule = text(p.rule) || "health";
  const status = num(p.status);
  const up = p.up;
  let why = "";
  if (!up) {
    if (status === null) why = "no response";
    else if (rule === "any") why = `answered ${status}, but reported down`;
    else why = `${status} fails the ${rule} rule`;
  }
  const shown = up ? `${rule} up${status !== null ? ` ${status}` : ""}` : `${rule} down: ${why}`;
  const ruleText = PROBE_RULES[rule] ? `${rule} ${PROBE_RULES[rule]}` : rule;
  return { up, rule, url, status, text: shown, title: [url, ruleText, why].filter(Boolean).join("\n") };
}

function readLinks(v: unknown): EnvLink[] {
  const links = list(v)
    .map(obj)
    .filter((l): l is Record<string, unknown> => l !== null && !!text(l.url))
    .map((l) => ({ label: text(l.label) || text(l.url), url: text(l.url), browser: l.browser === true }));
  // The browser link leads.
  return [...links.filter((l) => l.browser), ...links.filter((l) => !l.browser)];
}

function readAlerts(v: unknown): EnvAlert[] {
  return list(v)
    .map(obj)
    .filter((a): a is Record<string, unknown> => a !== null && !!text(a.text))
    .map((a) => ({
      text: text(a.text),
      // An unreadable severity is the milder one.
      severity: a.severity === "bad" ? ("bad" as const) : ("warn" as const),
      componentId: text(a.componentId) || null,
      state: a.kind === "state",
      fact: a.kind === "fact",
    }));
}

const chips = (v: unknown): Chip[] => readBadges(v).map((b) => ({ text: b.text, tone: (b.tone ?? "info") as Tone, ...(b.title ? { title: b.title } : {}) }));

const plural = (k: number, one: string, many = `${one}s`): string => `${k} ${k === 1 ? one : many}`;

function details(c: Record<string, unknown>): string[] {
  const out: string[] = [];
  const uptime = text(c.uptime);
  if (uptime) out.push(`up ${uptime}`);
  const restarts = num(c.restarts);
  if (restarts !== null && restarts > 0) out.push(plural(restarts, "restart"));
  const exit = num(c.exitCode);
  if (exit !== null) out.push(`exit ${exit}`);
  return out;
}

/** The ENDPOINT cell from the probe: "answers", "no answer", or "–" when
 *  the component has none. */
export function endpointCell(probe: ProbeCell | null): EndpointCell {
  if (!probe) return { text: "–", tone: "muted", title: "No endpoint is checked for this component" };
  return probe.up ? { text: "answers", tone: "ok", title: probe.title } : { text: "no answer", tone: "bad", title: probe.title };
}

/** "1a2b3c4 abc-1-health": the short commit, then the ref. */
function sourceLine(v: unknown): string {
  const s = obj(v);
  if (!s) return "";
  const commit = text(s.commit);
  return [commit ? shortCommit(commit) : "", text(s.ref)].filter(Boolean).join(" ");
}

/** One component as a row, or null when it has no id. */
export function readComponent(raw: unknown, sourceId: string, sourceLabel: string, alerts: EnvAlert[] = []): EnvRow | null {
  const c = obj(raw);
  const id = text(c?.id);
  if (!c || !id) return null;
  const state = text(c.state) || "unknown";
  const info = stateInfo(state);
  const kindOneshot = c.kind === "oneshot" || state === "oneshot-ok" || state === "oneshot-failed";
  const sections = readSections(c.sections);
  const actionIds = list(c.actions).map((a) => str(obj(a)?.id)).filter((a): a is string => !!a);
  return {
    id,
    key: `${sourceId}|${id}`,
    sourceId,
    sourceLabel,
    label: text(c.label) || id,
    group: text(c.group),
    oneshot: kindOneshot,
    state,
    stateText: info.text,
    stateTitle: isState(state) ? info.title : `${info.title}: "${state}"`,
    tone: info.tone,
    red: info.red,
    notDeployed: state === "not-deployed",
    details: details(c),
    uptime: text(c.uptime),
    source: readSourceCell(c.source),
    sourceLine: sourceLine(c.source),
    probe: readProbe(c.probe),
    endpoint: endpointCell(readProbe(c.probe)),
    links: readLinks(c.links),
    hint: text(c.hint),
    badges: chips(c.badges),
    alerts: alerts.filter((a) => a.componentId === id),
    sections,
    actionIds,
    hasActions: actionIds.length > 0 || sections.some((s) => (s.actions ?? []).length > 0),
  };
}

/** The header counts: the source's `summary` when it sent one, else counted
 *  from the components. Non-zero only, table order. */
/** `HH:MM` of an ISO time (UTC as the source sent it), or "". */
function clockOf(utc: string): string {
  const m = /T(\d\d:\d\d)/.exec(utc);
  return m ? m[1] : "";
}

/** The stack's changing jobs (the payload's `job`) as header chips:
 *  "running: <label> since 10:02" while one holds the stack ("cancelling"
 *  once asked to stop), and the last one that ended, toned by how it
 *  ended, with its error line as the title. */
export function jobChips(job: unknown): Chip[] {
  const j = obj(job);
  if (!j) return [];
  const out: Chip[] = [];
  const active = obj(j.active);
  if (active && text(active.label)) {
    const since = clockOf(text(active.startedUtc) || text(active.createdUtc));
    const verb = active.cancelling === true ? "cancelling" : active.status === "pending" ? "starting" : "running";
    out.push({
      text: `${verb}: ${text(active.label)}${since ? ` since ${since}` : ""}`,
      tone: "info",
      title: "Other changes to this stack wait until it ends; Cancel stops it, Job log follows it",
    });
  }
  const last = obj(j.last);
  if (!active && last && text(last.label)) {
    const status = text(last.status) || "ended";
    const when = clockOf(text(last.endedUtc));
    const tone: Tone = status === "done" ? "ok" : status === "cancelled" ? "warn" : "bad";
    const code = num(last.exitCode);
    const error = text(last.error);
    const title = [
      `Last change: ${text(last.label)}, ${status}${when ? ` at ${when}` : ""}`,
      code !== null && status !== "done" ? `exit code ${code}` : "",
      error,
      "Last job's log shows its output",
    ]
      .filter(Boolean)
      .join("; ");
    out.push({ text: `last: ${text(last.label)} ${status}${when ? ` ${when}` : ""}`, tone, title });
  }
  return out;
}

export function headerCounts(summary: unknown, rows: EnvRow[]): string[] {
  return headerChips(summary, rows).filter((c) => !c.text.startsWith("endpoints ")).map((c) => c.text);
}

/** {@link headerCounts} as chips in each state's tone, then "endpoints
 *  answered/checked" (green when all answer) when any row has a probe. */
export function headerChips(summary: unknown, rows: EnvRow[]): Chip[] {
  const s = obj(summary);
  const counts = new Map<ComponentState, number>();
  if (s) {
    for (const state of STATE_ORDER) {
      const k = num(s[state]);
      if (k !== null && k > 0) counts.set(state, Math.floor(k));
    }
  } else {
    for (const r of rows) if (isState(r.state)) counts.set(r.state, (counts.get(r.state) ?? 0) + 1);
  }
  const chips: Chip[] = STATE_ORDER.filter((st) => (counts.get(st) ?? 0) > 0).map((st) => ({
    text: STATES[st].count(counts.get(st)!),
    tone: STATES[st].tone,
    title: STATES[st].title,
  }));
  const probed = rows.filter((r) => r.probe);
  if (probed.length) {
    const up = probed.filter((r) => r.probe!.up).length;
    chips.push({
      text: `endpoints ${up}/${probed.length}`,
      tone: up === probed.length ? "ok" : up === 0 ? "bad" : "warn",
      title: `${up} of ${probed.length} checked endpoints answer`,
    });
  }
  return chips;
}

/** The ids of an `actions` list as sent. */
function actionIdsOf(v: unknown): string[] {
  return list(v)
    .map((a) => str(obj(a)?.id))
    .filter((a): a is string => !!a);
}

/** A fact row's tone: its own, else that of its loudest badge. */
function factTone(r: Section["rows"][number]): Tone | null {
  if (r.tone) return r.tone;
  const badges = r.badges ?? [];
  if (badges.some((b) => b.tone === "bad")) return "bad";
  if (badges.some((b) => b.tone === "warn")) return "warn";
  return null;
}

const pairs = (s: Section): FactPair[] =>
  s.rows.map((r) => ({ label: oneLine(r.label), value: oneLine(r.value ?? ""), section: s.title, tone: factTone(r) }));

/** The facts as label/value pairs, section by section (a section the
 *  source sent folded, `more` rows, the meta and status sections, the
 *  charts and the tables stay out: they are drawn apart, and everything is
 *  in the details). */
export function factsLine(facts: Section[]): FactPair[] {
  return facts.filter((s) => !s.collapsed && s.kind === undefined && !s.status && !s.columns).flatMap(pairs);
}

/** The runner's metadata, every `kind: "meta"` section's rows (a table
 *  is only on the details page). */
export function metaLine(facts: Section[]): FactPair[] {
  return facts.filter((s) => s.kind === "meta" && !s.columns).flatMap(pairs);
}

const STATUS_MARK: Record<Tone, string> = { ok: "✓", info: "", muted: "", warn: "!", bad: "✗" };

/** A section tone read as a severity, for entries sent without one. */
const TONE_SEVERITY: Record<Tone, Severity> = { ok: "ok", warn: "warning", bad: "problem", muted: "info", info: "info" };

const SEVERITY_RANK: Record<Severity, number> = { problem: 0, warning: 1, ok: 2, info: 3 };

/** Whether the source marks any fact with a `severity`: only then is the
 *  header the quieter one, so a source that does not is drawn as before. */
export function marksSeverity(facts: Section[]): boolean {
  return facts.some(
    (s) => s.severity !== undefined || s.rows.some((r) => r.severity !== undefined) || (s.more?.rows ?? []).some((r) => r.severity !== undefined),
  );
}

/** The status entries of the facts, in order: one per `status` section
 *  (its rows are what its badge opens) and one per row of every other
 *  section, `more` rows included. Charts and tables are on the details
 *  page only. Without a severity a row reads its tone (its own, else its
 *  loudest badge's), and with neither it is `info`. A section's `severity`
 *  and `placement` are its rows' defaults; the rows of a folded section
 *  and `more` rows default to Details. */
export function envEntries(facts: Section[]): EnvEntry[] {
  const out: EnvEntry[] = [];
  for (const s of facts) {
    if (s.kind === "timeseries" || s.columns) continue;
    if (s.status) {
      out.push({
        id: `${s.id}|status`,
        label: s.status.label,
        value: s.status.text,
        severity: s.severity ?? TONE_SEVERITY[s.status.tone],
        placement: s.placement ?? null,
        sectionId: s.id,
        section: s.title,
        link: null,
        status: statusBadges([s])[0] ?? null,
      });
      continue;
    }
    const rows = [...s.rows.map((r) => ({ r, more: false })), ...(s.more?.rows ?? []).map((r) => ({ r, more: true }))];
    rows.forEach(({ r, more }, i) => {
      const tone = factTone(r);
      out.push({
        id: `${s.id}|${i}`,
        label: oneLine(r.label),
        value: oneLine(r.value ?? ""),
        severity: r.severity ?? s.severity ?? (tone ? TONE_SEVERITY[tone] : "info"),
        placement: r.placement ?? s.placement ?? (more || s.collapsed ? "details" : null),
        sectionId: s.id,
        section: s.title,
        link: r.links?.[0] ?? null,
        status: null,
      });
    });
  }
  return out;
}

/** The quieter header's counts: a one-off job is not counted apart (a
 *  successful run is up, a failed one down), and "down" is every red
 *  state. From the source's `summary` when it sent one, else counted. */
export function quietCounts(summary: unknown, rows: EnvRow[]): EnvCount[] {
  const s = obj(summary);
  const per = new Map<string, number>();
  if (s) {
    for (const state of STATE_ORDER) {
      const k = num(s[state]);
      if (k !== null && k > 0) per.set(state, Math.floor(k));
    }
  } else {
    for (const r of rows) per.set(r.state, (per.get(r.state) ?? 0) + 1);
  }
  const sum = (states: ComponentState[]): number => states.reduce((k, st) => k + (per.get(st) ?? 0), 0);
  const all: Omit<EnvCount, "text">[] = [
    { key: "up", n: sum(["up", "oneshot-ok"]), tone: "ok", title: "Running, or a one-off job that ran to exit 0" },
    { key: "starting", n: sum(["starting"]), tone: "warn", title: STATES.starting.title },
    {
      key: "down",
      n: sum(["unhealthy", "crashloop", "stopped-problem", "oneshot-failed"]),
      tone: "bad",
      title: "Unhealthy, in a crash loop, deployed but not running, or a one-off job that failed",
    },
    { key: "stopped", n: sum(["stopped-idle"]), tone: "muted", title: STATES["stopped-idle"].title },
  ];
  return all.filter((c) => c.n > 0).map((c) => ({ ...c, text: `${c.n} ${c.key}` }));
}

/** The quieter header of a stack whose facts carry a severity, else null. */
export function quietHeader(facts: Section[], summary: unknown, rows: EnvRow[], alerts: EnvAlert[]): QuietHeader | null {
  if (!marksSeverity(facts)) return null;
  // One entry per label and value: a fact the source sends twice (the same
  // count in two sections) is said once.
  const seen = new Set<string>();
  const entries = envEntries(facts).filter((e) => {
    const k = `${e.label}\u001f${e.value}`;
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
  const checks = entries.filter((e) => e.severity !== "info").sort((a, b) => SEVERITY_RANK[a.severity] - SEVERITY_RANK[b.severity]);
  const chips = checks.filter((e) => (e.severity === "problem" || e.severity === "warning") && e.placement !== "details");
  const identity = entries.filter((e) => e.severity === "info" && e.placement === "header");
  const inDetails = (e: EnvEntry): boolean => e.placement === "details" || (e.severity === "info" && e.placement !== "header");
  const details: QuietHeader["details"] = [];
  for (const s of facts) {
    const list = entries.filter((e) => e.sectionId === s.id && inDetails(e));
    if (list.length) details.push({ section: s, entries: list });
  }
  // An alert naming a component already in a red state adds nothing to
  // the count; one that only restates a state, or a fact counted above,
  // never does.
  const red = new Set(rows.filter((r) => r.red).map((r) => r.id));
  const extra = alerts.filter((a) => !a.state && !a.fact && !(a.componentId && red.has(a.componentId)));
  const problems = red.size + entries.filter((e) => e.severity === "problem").length + extra.filter((a) => a.severity === "bad").length;
  const warnings = entries.filter((e) => e.severity === "warning").length + extra.filter((a) => a.severity === "warn").length;
  const okChecks = checks.filter((c) => c.severity === "ok").length;
  const title = [
    red.size ? `${plural(red.size, "component")} down` : "",
    problems > red.size ? plural(problems - red.size, "other problem") : "",
    warnings ? plural(warnings, "warning") : "",
    checks.length ? `${okChecks} of ${checks.length} checks ok` : "",
  ]
    .filter(Boolean)
    .join(" · ");
  const verdict: EnvVerdict =
    problems > 0
      ? { text: plural(problems, "problem"), tone: "bad", title, problems, warnings }
      : warnings > 0
        ? { text: plural(warnings, "warning"), tone: "warn", title, problems, warnings }
        : { text: "Healthy", tone: "ok", title: title || "Nothing needs attention", problems, warnings };
  return { verdict, counts: quietCounts(summary, rows), chips, checks, identity, details };
}

/** The `status` sections as header badges ("Data: clean ✓"); a chart or
 *  table section is never one (it is drawn on the details page). */
export function statusBadges(facts: Section[]): EnvStatus[] {
  return facts
    .filter((s) => s.status && s.kind === undefined && !s.columns)
    .map((s) => {
      const st = s.status!;
      const mark = STATUS_MARK[st.tone];
      return { id: s.id, text: `${st.label}: ${st.text}${mark ? ` ${mark}` : ""}`, tone: st.tone, title: s.title, section: s };
    });
}

/** How many problem rows the banner names before "and N more". */
export const PROBLEMS_SHOWN = 3;

/** The problem banner's text: the first few, then how many more. */
export function problemsText(problems: EnvProblem[]): string {
  if (problems.length === 0) return "";
  const shown = problems.slice(0, PROBLEMS_SHOWN).map((p) => p.text).join(" · ");
  const more = problems.length - PROBLEMS_SHOWN;
  return more > 0 ? `${shown} and ${more} more` : shown;
}

/** A group's "(2/4 up)": components up out of those deployed. With none
 *  deployed, how many are not. */
export function groupCountText(rows: EnvRow[]): string {
  const deployed = rows.filter((r) => !r.notDeployed);
  if (deployed.length === 0) return `(${rows.length} not deployed)`;
  return `(${deployed.filter((r) => r.state === "up").length}/${deployed.length} up)`;
}

function block(p: ViewPayload): { block: EnvBlock; skipped: number } {
  const body = obj(p.payload);
  if (!body) {
    return {
      block: {
        sourceId: p.sourceId,
        sourceLabel: p.sourceLabel,
        hasData: false,
        header: [],
        chips: [],
        actionIds: [],
        factsLine: [],
        meta: [],
        statuses: [],
        problems: [],
        groups: [],
        notDeployed: 0,
        alerts: [],
        facts: [],
        banners: [],
        jobs: [],
        quiet: null,
      },
      skipped: 0,
    };
  }
  const alerts = readAlerts(body.alerts);
  const rows: EnvRow[] = [];
  let skipped = 0;
  const seen = new Set<string>();
  for (const raw of list(body.components)) {
    const r = readComponent(raw, p.sourceId, p.sourceLabel, alerts);
    if (!r || seen.has(r.id)) {
      skipped++;
      continue;
    }
    seen.add(r.id);
    rows.push(r);
  }
  // Groups in the source's order; a component naming no known group goes
  // under a trailing "Other".
  const groups: EnvGroup[] = [];
  const byId = new Map<string, EnvGroup>();
  for (const raw of list(body.groups)) {
    const g = obj(raw);
    const id = text(g?.id);
    if (!id || byId.has(id)) continue;
    const group: EnvGroup = { id, label: text(g?.label) || id, rows: [], actionIds: actionIdsOf(g?.actions) };
    byId.set(id, group);
    groups.push(group);
  }
  const other: EnvGroup = { id: "\u0000other", label: "Other", rows: [], actionIds: [] };
  for (const r of rows) (byId.get(r.group) ?? other).rows.push(r);
  if (other.rows.length) groups.push(other);
  const facts = readSections(body.facts);
  const jobs = jobChips(body.job);
  const problems: EnvProblem[] = groups
    .flatMap((g) => g.rows)
    .filter((r) => r.red)
    .map((r) => ({ id: r.id, key: r.key, text: `${r.label}: ${r.stateText}`, title: r.hint || r.stateTitle }));
  return {
    block: {
      sourceId: p.sourceId,
      sourceLabel: p.sourceLabel,
      hasData: true,
      header: headerCounts(body.summary, rows),
      chips: [...headerChips(body.summary, rows), ...jobs],
      actionIds: actionIdsOf(body.actions),
      factsLine: factsLine(facts),
      meta: metaLine(facts),
      statuses: statusBadges(facts),
      problems,
      groups: groups.filter((g) => g.rows.length > 0),
      notDeployed: rows.filter((r) => r.notDeployed).length,
      alerts,
      facts,
      banners: readBanners(body.banners),
      jobs,
      quiet: quietHeader(facts, body.summary, rows, alerts),
    },
    skipped,
  };
}

/** The worst of two dot levels. */
export function worse(a: AlertLevel, b: AlertLevel): AlertLevel {
  if (a === "bad" || b === "bad") return "bad";
  return a ?? b;
}

/** Build the page's model from every trusted source serving the view. */
export function buildEnvironmentModel(payloads: ViewPayload[], needsUpdate: NeedsUpdate[] = []): EnvironmentModel {
  const stale: NeedsUpdate[] = [...needsUpdate];
  const usable: ViewPayload[] = [];
  for (const p of payloads) {
    if (wrongContract(p.payload)) {
      if (!stale.some((s) => s.sourceId === p.sourceId)) stale.push({ sourceId: p.sourceId, sourceLabel: p.sourceLabel });
    } else {
      usable.push(p);
    }
  }
  const freshness = summarizeFreshness(usable);
  const blocks: EnvBlock[] = [];
  let level: AlertLevel = null;
  const red: EnvRow[] = [];
  for (const p of usable) {
    const { block: b, skipped } = block(p);
    if (skipped > 0) {
      const line = `${plural(skipped, "component")} could not be read`;
      freshness.errors.push(usable.length > 1 ? `${p.sourceLabel}: ${line}` : line);
    }
    for (const a of b.alerts) level = worse(level, a.severity);
    for (const g of b.groups) {
      for (const r of g.rows) {
        if (!r.red) continue;
        red.push(r);
        level = "bad";
      }
    }
    blocks.push(b);
  }
  return { blocks, freshness, needsUpdate: stale, hasData: blocks.some((b) => b.hasData), alertLevel: level, red };
}

/** The ids the notification rules track for one source's payload: a
 *  component entering a red state (`component:<id>:<state>`, so a move from
 *  one red state to another is news too) and each `bad` alert
 *  (`alert:<componentId?>:<text>`). Warnings and recoveries are never news. */
export function environmentNews(p: ViewPayload): { id: string; name: string; body: string }[] {
  const model = buildEnvironmentModel([p]);
  const b = model.blocks[0];
  if (!b) return [];
  const labelOf = new Map(b.groups.flatMap((g) => g.rows.map((r) => [r.id, r.label] as const)));
  const items = model.red.map((r) => ({
    id: `component:${r.id}:${r.state}`,
    name: r.label,
    body: [r.stateText, r.hint || r.details.join(", ")].filter(Boolean).join(": "),
  }));
  for (const a of b.alerts) {
    if (a.severity !== "bad") continue;
    items.push({
      id: `alert:${a.componentId ?? ""}:${a.text}`,
      name: a.componentId ? (labelOf.get(a.componentId) ?? a.componentId) : a.text,
      body: a.componentId ? a.text : `${b.sourceLabel} environment`,
    });
  }
  return items;
}
