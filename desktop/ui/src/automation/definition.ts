// An automation definition as the diagram reads it: steps, each step's
// values table and its one ordered routing table, and the entry points.
//
// The input is the canonical definition bytes the backend hands over (sorted
// JSON without whitespace: defaults left out, conditions in their tagged
// stored form `[{compare: {field, op, value}}]`, fact names in full), never a separately loaded copy, so an approval screen draws exactly
// what is being approved. Reading is strict about shape and lenient about
// extra fields: anything that cannot be read is named in `problems`, and a
// caller that approves something must not offer approval while there are
// problems (the diagram would be showing less than the bytes hold).
//
// Nothing here evaluates a condition. Conditions are shown, never run: what
// path an item takes is the backend's answer (a dry run or a run's journey).

/** Routing targets that are not steps. */
export const RESERVED_TARGETS = ["needs-you", "done", "park"] as const;
export type ReservedTarget = (typeof RESERVED_TARGETS)[number];

export function isReserved(target: string): target is ReservedTarget {
  return (RESERVED_TARGETS as readonly string[]).includes(target);
}

/** How a reserved target reads in the UI. */
export function targetLabel(target: string): string {
  if (target === "needs-you") return "Needs you";
  if (target === "done") return "Done";
  if (target === "park") return "Park";
  return target;
}

/** Comparison operators a condition may use, with how they read. */
export const OPS: Readonly<Record<string, string>> = {
  eq: "=",
  ne: "≠",
  in: "in",
  has: "has",
  glob: "glob",
  gt: ">",
  lt: "<",
  ge: "≥",
  le: "≤",
};

/** One condition of a row: a field compared with a value, or a condition
 *  of a kind this reader does not know (an expression), kept as its text. */
export type Condition = { kind: "compare"; field: string; op: string; value: unknown } | { kind: "other"; text: string };

/** One row of a step's routing table. */
export interface RouteRow {
  /** Position in the table (0-based): rows match first to last. */
  index: number;
  /** ANDed; empty on the fallback row. */
  conditions: Condition[];
  /** The fallback row (`otherwise`). */
  otherwise: boolean;
  target: string;
  /** The question a person gate asks. */
  ask: string | null;
}

/** One row of a step's values table. */
export interface ValuesRow {
  index: number;
  conditions: Condition[];
  otherwise: boolean;
  set: Record<string, unknown>;
}

export type StepKind = "script" | "agent" | "wait";

export interface Step {
  name: string;
  kind: StepKind;
  /** The step's own fields as given (routing and values excluded), for the
   *  detail panel and the change review. */
  fields: Record<string, unknown>;
  values: ValuesRow[];
  rows: RouteRow[];
}

export interface Entry {
  index: number;
  on: string;
  at: string;
  conditions: Condition[];
}

export interface Automation {
  id: string;
  label: string | null;
  entries: Entry[];
  /** In the order the bytes list them. */
  steps: Step[];
  /** Top-level fields other than steps and entries (batching, …). */
  fields: Record<string, unknown>;
}

export interface ReadResult {
  automation: Automation | null;
  problems: string[];
}

// Caps: a definition is tens of steps; past these the diagram stops being a
// readable picture and the reader says so rather than drawing part of it.
export const STEPS_MAX = 200;
export const ROWS_MAX = 64;
export const ENTRIES_MAX = 32;
export const BYTES_MAX = 1024 * 1024;

const STEP_KINDS: ReadonlySet<string> = new Set(["script", "agent", "wait"]);

const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const str = (v: unknown): string | null => (typeof v === "string" && v !== "" ? v : null);

/** A value as compact JSON, for display. */
export function valueText(v: unknown): string {
  if (typeof v === "string") return v;
  if (Array.isArray(v) && v.every((x) => typeof x !== "object" || x === null)) return `[${v.map(valueText).join(", ")}]`;
  try {
    return JSON.stringify(v) ?? String(v);
  } catch {
    return String(v);
  }
}

/** One condition as words: `labels has needs-design`, `visits < 3`. */
export function conditionText(c: Condition): string {
  if (c.kind === "other") return c.text;
  return `${c.field} ${OPS[c.op] ?? c.op} ${valueText(c.value)}`;
}

/** A row's conditions as one line ("otherwise" for the fallback). */
export function whenText(row: { conditions: Condition[]; otherwise: boolean }): string {
  if (row.otherwise) return "otherwise";
  return row.conditions.map(conditionText).join(" and ");
}

/** Read a `when` value: the tagged list form (`[{field, op, value}]`), the
 *  map shorthand (`{labels: {has: x}, visits: {lt: 3}}`, a bare value
 *  meaning `eq`), or a kind this reader does not know, kept as text. */
export function readConditions(v: unknown, where: string, problems: string[]): Condition[] {
  if (v === undefined || v === null) return [];
  if (Array.isArray(v)) {
    return v.map((c): Condition => {
      const o = obj(c);
      // The stored form: one condition per entry, tagged by its kind.
      const keys = o ? Object.keys(o) : [];
      const tagged = keys.length === 1 ? obj(o![keys[0]]) : null;
      const cmp = keys.length === 1 && keys[0] === "compare" ? tagged : o;
      if (cmp && typeof cmp.field === "string" && typeof cmp.op === "string" && "value" in cmp) {
        if (!(cmp.op in OPS)) problems.push(`${where}: unknown operator "${cmp.op}"`);
        return { kind: "compare", field: cmp.field, op: cmp.op, value: cmp.value };
      }
      // A kind this reader does not know is shown as text, and said: the
      // picture would otherwise read as if it understood the condition.
      problems.push(`${where}: a condition of a kind the diagram does not know (${keys.length === 1 ? keys[0] : "untagged"})`);
      return { kind: "other", text: valueText(c) };
    });
  }
  const o = obj(v);
  if (!o) {
    problems.push(`${where}: a condition must be a map or a list`);
    return [];
  }
  if (typeof o.field === "string" && typeof o.op === "string" && "value" in o) {
    return readConditions([o], where, problems);
  }
  const out: Condition[] = [];
  for (const [field, test] of Object.entries(o)) {
    if (field === "expr") {
      out.push({ kind: "other", text: `expr ${valueText(test)}` });
      continue;
    }
    const t = obj(test);
    const keys = t ? Object.keys(t) : [];
    if (t && keys.length > 0 && keys.every((k) => k in OPS)) {
      for (const op of keys) out.push({ kind: "compare", field, op, value: t[op] });
    } else if (t && keys.length > 0 && keys.some((k) => k in OPS)) {
      problems.push(`${where}: "${field}" mixes operators with other keys`);
      out.push({ kind: "other", text: `${field} ${valueText(test)}` });
    } else {
      out.push({ kind: "compare", field, op: "eq", value: test });
    }
  }
  return out;
}

function readRoute(v: unknown, index: number, where: string, problems: string[]): RouteRow | null {
  const o = obj(v);
  if (!o) {
    problems.push(`${where}: a routing row must be a map`);
    return null;
  }
  const ask = typeof o.ask === "string" ? o.ask : null;
  if ("otherwise" in o) {
    const target = str(o.otherwise) ?? (o.otherwise === true ? str(o.goto) : null);
    if (!target) {
      problems.push(`${where}: the fallback row names no target`);
      return null;
    }
    if (o.when !== undefined) problems.push(`${where}: the fallback row has a condition`);
    return { index, conditions: [], otherwise: true, target, ask };
  }
  const target = str(o.goto);
  if (!target) {
    problems.push(`${where}: the row names no target`);
    return null;
  }
  const conditions = readConditions(o.when, where, problems);
  if (conditions.length === 0) problems.push(`${where}: a row without a condition must be the fallback`);
  return { index, conditions, otherwise: false, target, ask };
}

function readValues(v: unknown, where: string, problems: string[]): ValuesRow[] {
  if (v === undefined) return [];
  if (!Array.isArray(v)) {
    problems.push(`${where}: values must be a list`);
    return [];
  }
  const out: ValuesRow[] = [];
  v.forEach((r, index) => {
    const o = obj(r);
    const at = `${where} row ${index + 1}`;
    if (!o) {
      problems.push(`${at}: a values row must be a map`);
      return;
    }
    if ("otherwise" in o) {
      out.push({ index, conditions: [], otherwise: true, set: obj(o.otherwise) ?? obj(o.set) ?? {} });
      return;
    }
    out.push({ index, conditions: readConditions(o.when, at, problems), otherwise: false, set: obj(o.set) ?? {} });
  });
  return out;
}

function readStep(name: string, v: unknown, problems: string[]): Step | null {
  const o = obj(v);
  if (!o) {
    problems.push(`step "${name}": must be a map`);
    return null;
  }
  const kind = typeof o.kind === "string" && STEP_KINDS.has(o.kind) ? (o.kind as StepKind) : null;
  if (!kind) problems.push(`step "${name}": kind must be script, agent or wait`);
  if (isReserved(name)) problems.push(`step "${name}": the name is reserved`);
  const next = o.next;
  const rows: RouteRow[] = [];
  if (!Array.isArray(next) || next.length === 0) {
    problems.push(`step "${name}": has no routing table`);
  } else if (next.length > ROWS_MAX) {
    problems.push(`step "${name}": more than ${ROWS_MAX} routing rows`);
  } else {
    next.forEach((r, i) => {
      const row = readRoute(r, i, `step "${name}" row ${i + 1}`, problems);
      if (row) rows.push(row);
    });
    const fallbacks = rows.filter((r) => r.otherwise);
    if (fallbacks.length === 0) problems.push(`step "${name}": the routing table has no fallback row`);
    else if (fallbacks.length > 1 || !rows[rows.length - 1].otherwise) {
      problems.push(`step "${name}": the fallback row must be the last and only one`);
    }
  }
  const fields: Record<string, unknown> = {};
  for (const [k, val] of Object.entries(o)) if (k !== "next" && k !== "values") fields[k] = val;
  return { name, kind: kind ?? "script", fields, values: readValues(o.values, `step "${name}" values`, problems), rows };
}

function readEntries(v: unknown, problems: string[]): Entry[] {
  const list = Array.isArray(v) ? v : obj(v) ? [v] : null;
  if (!list || list.length === 0) {
    problems.push("the automation has no entry point");
    return [];
  }
  if (list.length > ENTRIES_MAX) {
    problems.push(`more than ${ENTRIES_MAX} entry points`);
    return [];
  }
  const out: Entry[] = [];
  list.forEach((e, index) => {
    const o = obj(e);
    const on = str(o?.on);
    const at = str(o?.at);
    if (!o || !on || !at) {
      problems.push(`entry ${index + 1}: needs "on" and "at"`);
      return;
    }
    out.push({ index, on, at, conditions: readConditions(o.when, `entry ${index + 1}`, problems) });
  });
  return out;
}

/** Decode the bytes as strict UTF-8 and parse them as JSON. */
function parseBytes(bytes: Uint8Array | string, problems: string[]): unknown {
  let text: string;
  if (typeof bytes === "string") {
    text = bytes;
  } else {
    if (bytes.length > BYTES_MAX) {
      problems.push("the definition is too large to draw");
      return undefined;
    }
    try {
      text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    } catch {
      problems.push("the definition is not valid UTF-8");
      return undefined;
    }
  }
  if (text.length > BYTES_MAX) {
    problems.push("the definition is too large to draw");
    return undefined;
  }
  try {
    return JSON.parse(text);
  } catch {
    problems.push("the definition is not valid JSON");
    return undefined;
  }
}

/**
 * Read one automation from its canonical bytes. The bytes hold either the
 * automation itself (its canonical bytes carry no id: `id` names it) or a
 * file's `{automations: {<id>: …}}`, where `id` picks one (it may be left
 * out when there is exactly one).
 */
export function readAutomation(bytes: Uint8Array | string, id?: string): ReadResult {
  const problems: string[] = [];
  const root = obj(parseBytes(bytes, problems));
  if (!root) {
    if (problems.length === 0) problems.push("the definition is not a map");
    return { automation: null, problems };
  }
  let def = root;
  let defId = str(root.id) ?? id ?? "automation";
  const wrapped = obj(root.automations);
  if (wrapped) {
    const ids = Object.keys(wrapped);
    const pick = id ?? (ids.length === 1 ? ids[0] : null);
    const inner = pick !== null ? obj(wrapped[pick]) : null;
    if (!inner || pick === null) {
      problems.push(id ? `no automation "${id}" in the definition` : "the definition holds several automations; name one");
      return { automation: null, problems };
    }
    def = inner;
    defId = pick;
  }
  const stepsObj = obj(def.steps);
  if (!stepsObj || Object.keys(stepsObj).length === 0) {
    problems.push("the automation has no steps");
    return { automation: null, problems };
  }
  const names = Object.keys(stepsObj);
  if (names.length > STEPS_MAX) {
    problems.push(`more than ${STEPS_MAX} steps`);
    return { automation: null, problems };
  }
  const steps: Step[] = [];
  for (const name of names) {
    const s = readStep(name, stepsObj[name], problems);
    if (s) steps.push(s);
  }
  const entries = readEntries(def.entry, problems);
  const known = new Set(names);
  for (const e of entries) if (!known.has(e.at)) problems.push(`entry ${e.index + 1}: no step "${e.at}"`);
  for (const s of steps) {
    for (const r of s.rows) {
      if (!known.has(r.target) && !isReserved(r.target)) problems.push(`step "${s.name}" row ${r.index + 1}: no step "${r.target}"`);
    }
  }
  const fields: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(def)) if (k !== "steps" && k !== "entry" && k !== "id" && k !== "label") fields[k] = v;
  return {
    automation: { id: defId, label: typeof def.label === "string" ? def.label : null, entries, steps, fields },
    problems,
  };
}

/** A value's JSON with object keys sorted, so two values compare by content
 *  whatever order their keys came in. */
export function stableJson(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(stableJson).join(",")}]`;
  const o = obj(v);
  if (o) {
    return `{${Object.keys(o)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${stableJson(o[k])}`)
      .join(",")}}`;
  }
  return JSON.stringify(v) ?? "null";
}
