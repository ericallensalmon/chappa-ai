// The Environment view's model: one block per trusted source serving the
// view (each source is its own stack), its components grouped, every state
// mapped to one tone, and the level of the rail's alert dot. Pure (no DOM,
// no ipc): the page, the rail, Needs you and the notification rules all read
// it, and the tests feed it the fixture.
//
// One thing joins across sources: an answer with `adds: {source, instance?}`
// (a health check, a monitor) adds its own facts, banners, alerts and
// stack-wide actions to the stack that source serves, instead of standing as
// a stack of its own. What it adds stays its own: labelled with its source,
// its actions judged and run through it alone, and it never touches the
// stack's components, facts, identity line or buttons. When that stack is
// not here, the answer stands alone and says what it adds to.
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
  /** Set when another source added it to this stack. */
  from?: EnvFrom;
}

/** The source that added a part to another source's stack. */
export interface EnvFrom {
  sourceId: string;
  sourceLabel: string;
}

/** What an answer's `adds` names: the manifest id of the stack's source
 *  and, optionally, which of its instances (`<stack>/<slot>`). */
export interface EnvAdds {
  source: string;
  instance: string | null;
}

/** What one source adds to another source's stack: its own parts only. */
export interface EnvAdded extends EnvFrom {
  /** Its `facts` (then its `sections`), drawn after the stack's own. */
  facts: Section[];
  banners: Banner[];
  /** Its alerts, about the stack as a whole (never one of its components). */
  alerts: EnvAlert[];
  /** Its stack-wide actions: buttons of its own in the page header. */
  actionIds: string[];
  /** Its facts line and status badges, for a stack without the quieter
   *  header (a `meta` section never joins the stack's meta line). */
  factsLine: FactPair[];
  statuses: EnvStatus[];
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
  /** Set when another source added it. */
  from?: EnvFrom;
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
  /** The banner that lists what this alert only counts (`banner`: its
   *  id): the alert links to it instead of repeating the list. */
  banner?: string;
  /** What fixes it, as the source referred to it (`fix`); see
   *  {@link EnvFix}. Never set on what another source added. */
  fix?: EnvFix;
  /** A component runs from an older commit than its branch is at now
   *  (`kind: "drift"`). It stands until rebuilt or kept as built, so the
   *  notification center keeps one entry for it per stack, not one per
   *  poll. */
  drift?: true;
  /** Set when another source added it. */
  from?: EnvFrom;
}

/** The verbs a fix may name: the ones that change the stack. */
export const FIX_VERBS = ["up", "start", "stop", "restart", "rebuild", "down"] as const;
export type FixVerb = (typeof FIX_VERBS)[number];

/** An alert's fix: a reference to something the app already offers, never
 *  something to run. The app draws a button for it only while what it
 *  names is offered now, labels that button itself ({@link fixLabel}; a
 *  source sends no label), and pressing it goes the way the thing it names
 *  always goes.
 *
 *  - `action`: a stack verb, as the button drawn for it now (`key` the
 *    target it is drawn on: null for the stack, a group or a row id;
 *    `action` its id, which is the verb or `<component>:<verb>`);
 *  - `log`: the last job's log, the stack's own `job-log` action;
 *  - `check`: a component's own data-safety check, on its row (`key` the
 *    row, `action` always `data-safety-check`);
 *  - `custom`: a custom action the stack's definition declares (`name`),
 *    as the button drawn for it now (`action` its id, `action:<name>` or
 *    `<component>:action:<name>`); `label` is that button's label, from
 *    the definition, never from what the script printed;
 *  - `command`: a command of the stack's project file (or the workspace
 *    file's), started like its row's ▶ after a confirm with its command;
 *  - `machine`: the podman machine, started like Settings ▸ Agents does. */
export type EnvFix =
  | { kind: "action"; verb: FixVerb; component: string | null; key: string | null; action: string }
  | { kind: "log"; key: null; action: string }
  | { kind: "check"; key: string; action: string }
  | { kind: "custom"; name: string; component: string | null; key: string | null; action: string; label: string }
  | { kind: "command"; command: string }
  | { kind: "machine" };

/** The job-log action a `log` fix may name. */
export const JOB_LOG_ACTION = "job-log";
/** The data-safety check action a `check` fix may name. */
export const CHECK_ACTION = "data-safety-check";
/** Most characters of a command name a fix may give. */
export const FIX_COMMAND_CAP = 100;
/** Most characters of a custom action's label. */
export const FIX_LABEL_CAP = 60;
const KEY_RE = /^[A-Za-z0-9._-]{1,40}$/;

/** An alert's `fix` read strictly: anything off the five shapes is no fix
 *  (the alert still shows). An action's id must be the verb it claims, or
 *  that verb drawn for one component, so the app's label always says what
 *  the button runs. */
export function readFix(v: unknown): EnvFix | undefined {
  const f = obj(v);
  if (!f) return undefined;
  if (f.machine === "podman" && Object.keys(f).length === 1) return { kind: "machine" };
  const command = str(f.command);
  if (command !== null) {
    if (Object.keys(f).length !== 1) return undefined;
    // Matched exactly against the file's names: refused, never cleaned.
    if (!command.trim() || command.trim() !== command || [...command].length > FIX_COMMAND_CAP || /\p{Cc}/u.test(command)) return undefined;
    return { kind: "command", command };
  }
  // The target is said outright: null for the stack, else the key.
  const rawKey = f.key;
  if (!(rawKey === null || typeof rawKey === "string")) return undefined;
  const key: string | null = rawKey;
  const action = str(f.action);
  if (action === null) return undefined;
  if (f.log === "job") return key === null && action === JOB_LOG_ACTION ? { kind: "log", key: null, action } : undefined;
  if (f.check !== undefined) {
    return f.check === "data-safety" && key !== null && KEY_RE.test(key) && action === CHECK_ACTION ? { kind: "check", key, action } : undefined;
  }
  if (f.custom !== undefined) {
    const name = str(f.custom);
    const label = str(f.label);
    if (name === null || !KEY_RE.test(name) || label === null) return undefined;
    if (!label.trim() || [...label].length > FIX_LABEL_CAP || /\p{Cc}/u.test(label)) return undefined;
    let component: string | null = null;
    if (f.component !== undefined && f.component !== null) {
      if (typeof f.component !== "string" || !KEY_RE.test(f.component)) return undefined;
      component = f.component;
    }
    // The id must be that action's, on the stack or drawn for one component.
    const own = `action:${name}`;
    const prefix = action.slice(0, -own.length - 1);
    if (action !== own && !(action.endsWith(`:${own}`) && KEY_RE.test(prefix))) return undefined;
    return { kind: "custom", name, component, key, action, label };
  }
  const verb = str(f.verb);
  if (verb === null || !(FIX_VERBS as readonly string[]).includes(verb)) return undefined;
  let component: string | null = null;
  const rawComponent = f.component;
  if (rawComponent !== undefined && rawComponent !== null) {
    if (typeof rawComponent !== "string" || !KEY_RE.test(rawComponent)) return undefined;
    component = rawComponent;
  }
  const prefix = action.slice(0, -verb.length - 1);
  if (action !== verb && !(action.endsWith(`:${verb}`) && KEY_RE.test(prefix))) return undefined;
  return { kind: "action", verb: verb as FixVerb, component, key, action };
}

const VERB_LABELS: Record<FixVerb, string> = {
  up: "Bring up",
  start: "Start",
  stop: "Stop",
  restart: "Restart",
  rebuild: "Rebuild",
  down: "Take down",
};

/** A fix button's label, the app's own words for what it runs: "Start",
 *  "Restart api", "Run allow-relay". `component` is how the view names the
 *  component the fix acts on. */
export function fixLabel(fix: EnvFix, component?: string | null): string {
  switch (fix.kind) {
    case "action": {
      const who = component ?? fix.component;
      return who ? `${VERB_LABELS[fix.verb]} ${who}` : VERB_LABELS[fix.verb];
    }
    case "log":
      return "Open the job's log";
    case "check":
      return component ? `Run ${component}'s data-safety check` : "Run the data-safety check";
    case "custom":
      return fix.label;
    case "command":
      return `Run ${fix.command}`;
    case "machine":
      return "Start the podman machine";
  }
}

/** Whether `block` offers the action a fix names now: drawn on the stack
 *  (key null), on a group's header, or on a row, with that id. */
export function fixOffered(block: EnvBlock, fix: EnvFix): boolean {
  if (fix.kind !== "action" && fix.kind !== "log" && fix.kind !== "check" && fix.kind !== "custom") return false;
  if (fix.key === null) return block.actionIds.includes(fix.action);
  const key = fix.key;
  // A component's check is drawn on its row only.
  if (fix.kind === "check") return block.groups.some((g) => g.rows.some((r) => r.id === key && r.actionIds.includes(fix.action)));
  return block.groups.some((g) => (g.id === key && g.actionIds.includes(fix.action)) || g.rows.some((r) => r.id === key && r.actionIds.includes(fix.action)));
}

/** How the view names the component a verb fix acts on: the row it is
 *  drawn on, else the row of that name, else the name as sent. */
export function fixComponentLabel(block: EnvBlock, fix: EnvFix): string | null {
  const rows = block.groups.flatMap((g) => g.rows);
  if (fix.kind === "check") return rows.find((r) => r.id === fix.key)?.label ?? fix.key;
  if (fix.kind !== "action" || fix.component === null) return null;
  const row = rows.find((r) => r.id === fix.key) ?? rows.find((r) => r.id === fix.component);
  return row?.label ?? fix.component;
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
  /** The stack's name: the answer's `title`, else the source's label. */
  title: string;
  /** A muted line under the name: an answer that adds to a stack that is
   *  not here says so. */
  note: string | null;
  /** What other sources add to this stack, in the Settings order. */
  added: EnvAdded[];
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
  /** Set when another source added it. */
  from: EnvFrom | null;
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
  /** What Details lists, by section (its actions go with it, run through
   *  `from` when another source added the section). */
  details: { section: Section; entries: EnvEntry[]; from: EnvFrom | null }[];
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
      ...(a.kind === "drift" ? { drift: true as const } : {}),
      ...(text(a.banner) ? { banner: text(a.banner) } : {}),
      ...withFix(readFix(a.fix)),
    }));
}

const withFix = (fix: EnvFix | undefined): { fix?: EnvFix } => (fix ? { fix } : {});

/** An alert another source added, without its fix: a fix names the
 *  stack's own buttons, and what was added is run through its source. */
function withoutFix(a: EnvAlert): EnvAlert {
  const rest = { ...a };
  delete rest.fix;
  return rest;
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
 *  ended, with its error line as the title. A job done with warnings is
 *  amber (never green only) and its title lists them. */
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
    const raw = text(last.status) || "ended";
    const warned = raw === "done-with-warnings";
    const status = warned ? "done with warnings" : raw;
    const when = clockOf(text(last.endedUtc));
    const tone: Tone = raw === "done" ? "ok" : warned || raw === "cancelled" ? "warn" : "bad";
    const code = num(last.exitCode);
    const error = text(last.error);
    const warnings = Array.isArray(last.warnings) ? last.warnings.map(text).filter(Boolean) : [];
    const title = [
      `Last change: ${text(last.label)}, ${status}${when ? ` at ${when}` : ""}`,
      code !== null && raw !== "done" && !warned ? `exit code ${code}` : "",
      error,
      ...warnings,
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
 *  and `more` rows default to Details. Entries another source added
 *  (`from`) carry it, their ids prefixed with its id so they never meet
 *  the stack's own. */
export function envEntries(facts: Section[], from: EnvFrom | null = null): EnvEntry[] {
  const out: EnvEntry[] = [];
  const pre = from ? `${from.sourceId}:` : "";
  for (const s of facts) {
    if (s.kind === "timeseries" || s.columns) continue;
    if (s.status) {
      const badge = statusBadges([s])[0] ?? null;
      out.push({
        id: `${pre}${s.id}|status`,
        label: s.status.label,
        value: s.status.text,
        severity: s.severity ?? TONE_SEVERITY[s.status.tone],
        placement: s.placement ?? null,
        sectionId: s.id,
        section: s.title,
        link: null,
        status: badge && from ? { ...badge, from } : badge,
        from,
      });
      continue;
    }
    const rows = [...s.rows.map((r) => ({ r, more: false })), ...(s.more?.rows ?? []).map((r) => ({ r, more: true }))];
    rows.forEach(({ r, more }, i) => {
      const tone = factTone(r);
      out.push({
        id: `${pre}${s.id}|${i}`,
        label: oneLine(r.label),
        value: oneLine(r.value ?? ""),
        severity: r.severity ?? s.severity ?? (tone ? TONE_SEVERITY[tone] : "info"),
        placement: r.placement ?? s.placement ?? (more || s.collapsed ? "details" : null),
        sectionId: s.id,
        section: s.title,
        link: r.links?.[0] ?? null,
        status: null,
        from,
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
export function quietHeader(facts: Section[], summary: unknown, rows: EnvRow[], alerts: EnvAlert[], added: EnvAdded[] = []): QuietHeader | null {
  // Only the stack's own facts decide which header it has: another source
  // adding to it never changes how the stack's own facts are drawn.
  if (!marksSeverity(facts)) return null;
  // One entry per label and value: a fact the source sends twice (the same
  // count in two sections) is said once. Sources are apart: an added entry
  // never hides one of the stack's, nor the other way round.
  const seen = new Set<string>();
  const once = (e: EnvEntry): boolean => {
    const k = `${e.from?.sourceId ?? ""}\u001f${e.label}\u001f${e.value}`;
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  };
  // An added entry never joins the identity line: that line is the
  // stack's own (its hostname, its bound item), so one placed in the header
  // goes to Details instead.
  const addedEntries = added.flatMap((a) =>
    envEntries(a.facts, { sourceId: a.sourceId, sourceLabel: a.sourceLabel }).map((e) =>
      e.severity === "info" && e.placement === "header" ? { ...e, placement: "details" as const } : e,
    ),
  );
  const entries = [...envEntries(facts), ...addedEntries].filter(once);
  const checks = entries.filter((e) => e.severity !== "info").sort((a, b) => SEVERITY_RANK[a.severity] - SEVERITY_RANK[b.severity]);
  const chips = checks.filter((e) => (e.severity === "problem" || e.severity === "warning") && e.placement !== "details");
  const identity = entries.filter((e) => e.severity === "info" && e.placement === "header");
  const inDetails = (e: EnvEntry): boolean => e.placement === "details" || (e.severity === "info" && e.placement !== "header");
  const details: QuietHeader["details"] = [];
  const parts: { facts: Section[]; from: EnvFrom | null }[] = [
    { facts, from: null },
    ...added.map((a) => ({ facts: a.facts, from: { sourceId: a.sourceId, sourceLabel: a.sourceLabel } })),
  ];
  for (const part of parts) {
    for (const s of part.facts) {
      const list = entries.filter((e) => e.sectionId === s.id && (e.from?.sourceId ?? null) === (part.from?.sourceId ?? null) && inDetails(e));
      if (list.length) details.push({ section: s, entries: list, from: part.from });
    }
  }
  // An added alert is about the stack as a whole: it counts like one of
  // the stack's own alerts that names no component.
  const allAlerts = [...alerts, ...added.flatMap((a) => a.alerts)];
  // An alert naming a component already in a red state adds nothing to
  // the count; one that only restates a state, or a fact counted above,
  // never does.
  const red = new Set(rows.filter((r) => r.red).map((r) => r.id));
  const extra = allAlerts.filter((a) => !a.state && !a.fact && !(a.componentId && red.has(a.componentId)));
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

/** A listed source as the joining of Environment answers needs it. */
export interface EnvSourceInfo {
  id: string;
  label: string;
  trusted: boolean;
  manifestId: string | null;
}

/** An answer's `adds`, read leniently: null without a `source` id. */
export function readAdds(body: unknown): EnvAdds | null {
  const a = obj(obj(body)?.adds);
  const source = text(a?.source);
  if (!a || !source) return null;
  return { source, instance: text(a.instance) || null };
}

/** The instance a stack's answer serves (`<stack>/<slot>`), as its data
 *  safety block names it; null when it names none. */
export function instanceOf(body: unknown): string | null {
  return text(obj(obj(body)?.dataSafety)?.instance) || null;
}

/** How the Environment answers stand: which ones join another source's
 *  stack, and each entry's name. */
export interface EnvJoins {
  /** Adding source id → the source id of the stack it joins. */
  into: Map<string, string>;
  /** Per entry that stands alone: its name (the answer's `title`, else
   *  the source's label). */
  title: Map<string, string>;
  /** Per answer that adds to a stack that is not here: what it says. */
  missing: Map<string, string>;
}

/**
 * Which answers join which stack. An answer with `adds` joins the first
 * answer (in the order given, the Settings order) that:
 *  - comes from another source, listed and trusted, whose manifest id is
 *    `adds.source` and is not the adding source's own;
 *  - does not itself add to a stack (no chains);
 *  - when `adds.instance` is set, serves that instance.
 * The adding source must be listed and trusted too. Without the listing
 * (`sources` absent) nothing joins: there is nothing to check trust by.
 */
export function environmentJoins(payloads: readonly ViewPayload[], sources: readonly EnvSourceInfo[] | undefined): EnvJoins {
  const into = new Map<string, string>();
  const title = new Map<string, string>();
  const missing = new Map<string, string>();
  const info = (id: string): EnvSourceInfo | undefined => sources?.find((s) => s.id === id);
  const usable = payloads.filter((p) => !wrongContract(p.payload));
  for (const p of usable) {
    const adds = readAdds(p.payload);
    if (!adds) continue;
    const me = info(p.sourceId);
    const target =
      me?.trusted && adds.source !== (me.manifestId ?? me.id)
        ? usable.find((t) => {
            if (t.sourceId === p.sourceId || readAdds(t.payload)) return false;
            const s = info(t.sourceId);
            if (!s?.trusted || (s.manifestId ?? s.id) !== adds.source) return false;
            return adds.instance === null || instanceOf(t.payload) === adds.instance;
          })
        : undefined;
    if (target) into.set(p.sourceId, target.sourceId);
    else missing.set(p.sourceId, `adds to ${adds.source}${adds.instance ? ` (${adds.instance})` : ""}, which is not here`);
  }
  for (const p of usable) {
    if (into.has(p.sourceId)) continue;
    title.set(p.sourceId, text(obj(p.payload)?.title) || p.sourceLabel);
  }
  return { into, title, missing };
}

/** The answers shown when the page is narrowed to the stack `pick`: its
 *  own and those that join it. */
export function environmentPayloadsFor(payloads: ViewPayload[], pick: string | null, joins: EnvJoins): ViewPayload[] {
  // null or "*": every stack (the selector's "All").
  if (pick === null || pick === "*") return payloads;
  return payloads.filter((p) => p.sourceId === pick || joins.into.get(p.sourceId) === pick);
}

/** What `p`'s answer adds to another source's stack. */
function addedOf(p: ViewPayload): EnvAdded {
  const body = obj(p.payload) ?? {};
  const from: EnvFrom = { sourceId: p.sourceId, sourceLabel: p.sourceLabel };
  // `sections` reads as more facts: a source written for other views may
  // send its parts under that name.
  const facts = [...readSections(body.facts), ...readSections(body.sections)].filter((s, i, all) => all.findIndex((x) => x.id === s.id) === i);
  const own = facts.filter((s) => s.kind !== "meta");
  return {
    ...from,
    facts,
    banners: readBanners(body.banners),
    alerts: readAlerts(body.alerts).map((a) => ({ ...withoutFix(a), componentId: null, state: false, from })),
    actionIds: actionIdsOf(body.actions),
    factsLine: factsLine(own).map((f) => ({ ...f, from })),
    statuses: statusBadges(own).map((s) => ({ ...s, from })),
  };
}

function block(p: ViewPayload, added: EnvAdded[] = [], title = p.sourceLabel, note: string | null = null): { block: EnvBlock; skipped: number } {
  const body = obj(p.payload);
  if (!body) {
    return {
      block: {
        sourceId: p.sourceId,
        sourceLabel: p.sourceLabel,
        title,
        note,
        added,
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
      title,
      note,
      added,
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
      quiet: quietHeader(facts, body.summary, rows, alerts, added),
    },
    skipped,
  };
}

/** The worst of two dot levels. */
export function worse(a: AlertLevel, b: AlertLevel): AlertLevel {
  if (a === "bad" || b === "bad") return "bad";
  return a ?? b;
}

/** Build the page's model from every trusted source serving the view.
 *  `sources` (the listing) lets an answer with `adds` join its stack;
 *  without it every answer stands alone. */
export function buildEnvironmentModel(
  payloads: ViewPayload[],
  needsUpdate: NeedsUpdate[] = [],
  sources?: readonly EnvSourceInfo[],
): EnvironmentModel {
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
  const joins = environmentJoins(usable, sources);
  for (const p of usable) {
    if (joins.into.has(p.sourceId)) {
      // Components are the stack's alone: an answer that adds to it shows
      // none of its own, and says so rather than dropping them unseen.
      const n = list(obj(p.payload)?.components).length;
      if (n > 0) freshness.errors.push(`${p.sourceLabel}: ${plural(n, "component")} not shown, as it adds to another stack`);
      continue;
    }
    const added = usable.filter((a) => joins.into.get(a.sourceId) === p.sourceId).map(addedOf);
    const { block: b, skipped } = block(p, added, joins.title.get(p.sourceId) ?? p.sourceLabel, joins.missing.get(p.sourceId) ?? null);
    for (const a of added) for (const al of a.alerts) level = worse(level, al.severity);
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

/** The drift lines of one stack's own answer (its `kind: "drift"` alerts),
 *  in the order sent; empty when nothing has drifted. */
export function environmentDrift(p: ViewPayload): string[] {
  return readAlerts(obj(p.payload)?.alerts)
    .filter((a) => a.drift)
    .map((a) => a.text);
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
