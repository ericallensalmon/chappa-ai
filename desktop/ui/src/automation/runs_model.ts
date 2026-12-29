// The Automation tab's model: the runs grouped by automation, the "waiting
// on me" filter, the state chips, the step strip, and the run each Work or
// PR row links to. Pure (no DOM, no ipc).
//
// Everything a run says about itself (its item's title, a gate's ask, a
// finding, a value, a reason) comes from item text or agent output, so the
// model hands it on made visible character for character: a bidi or
// zero-width character reads as what it is, never as something else.

import type { Chip, Tone } from "../sources/prs_model";
import { visibleText } from "../visible";
import { delayChip } from "./missed";
import type { AutomationExecutorDto, AutomationRunDto, AutomationRunState, AutomationRunsDto, GateDto, KeepAwakeDto, VisitDto, VisitState } from "./runs_types";

/** What the tab knows about the engine. */
export type RunsLoad =
  | { status: "loading" }
  | { status: "ready"; data: AutomationRunsDto; asOf: number }
  /** This build has no automation engine (its commands are not there). */
  | { status: "missing" }
  | { status: "error"; message: string; data: AutomationRunsDto | null; asOf: number | null };

/** The runs a load holds (none while loading or missing). */
export function loadedRuns(load: RunsLoad): AutomationRunDto[] {
  if (load.status === "ready") return load.data.runs;
  if (load.status === "error") return load.data?.runs ?? [];
  return [];
}

export function loadedStopped(load: RunsLoad): boolean {
  if (load.status === "ready") return load.data.stopped;
  if (load.status === "error") return load.data?.stopped ?? false;
  return false;
}

const STATE_CHIP: Record<AutomationRunState, Chip> = {
  queued: { text: "queued", tone: "muted", title: "Waiting for its turn" },
  running: { text: "running", tone: "info", title: "A step is running" },
  "waiting-person": { text: "waiting on you", tone: "warn", title: "A step waits for your decision" },
  "waiting-external": { text: "waiting", tone: "muted", title: "Waiting on something outside the app (checks, a delegate, a run window)" },
  done: { text: "done", tone: "ok", title: "Finished" },
  parked: { text: "parked", tone: "bad", title: "Set aside after repeated failures or a limit" },
  stopped: { text: "stopped", tone: "muted", title: "Stopped; it can be resumed" },
  superseded: { text: "superseded", tone: "muted", title: "The item changed and a newer run took over" },
};

/** The run's state as one chip; an unknown state reads as itself. */
export function stateChip(run: Pick<AutomationRunDto, "state" | "reason">): Chip {
  const base = STATE_CHIP[run.state] ?? { text: visibleText(String(run.state)), tone: "muted" as Tone };
  return run.reason ? { ...base, title: visibleText(run.reason) } : base;
}

/** Whether the run is still moving (or may move again on its own). */
export function isLive(state: AutomationRunState): boolean {
  return state === "queued" || state === "running" || state === "waiting-person" || state === "waiting-external";
}

/** A step's label (its id when the run does not list it). */
export function stepLabel(run: Pick<AutomationRunDto, "steps">, step: string): string {
  return visibleText(run.steps.find((s) => s.id === step)?.label ?? step);
}

/** "Review", or "Review (round 2)" from the second visit on. */
export function visitLabel(run: Pick<AutomationRunDto, "steps">, step: string, visit: number): string {
  const label = stepLabel(run, step);
  return visit > 1 ? `${label} (round ${visit})` : label;
}

/** How many times `step` has run in this run. */
export function visitCount(run: Pick<AutomationRunDto, "visits">, step: string): number {
  return run.visits.reduce((n, v) => (v.step === step ? Math.max(n, v.visit) : n), 0);
}

/** The current step with its round, or what the run's state says when it
 *  is at no step. */
export function currentText(run: AutomationRunDto): string {
  if (run.currentStep) return visitLabel(run, run.currentStep, Math.max(1, visitCount(run, run.currentStep)));
  return stateChip(run).text;
}

export type StripState = "todo" | "done" | "current" | "failed";

export interface StripStep {
  id: string;
  label: string;
  state: StripState;
  /** Times it has run. */
  visits: number;
}

/** The compact step strip: each step of the automation in definition order,
 *  done once a visit of it finished, current where the run is, failed when
 *  its last visit failed. */
export function stepStrip(run: AutomationRunDto): StripStep[] {
  return run.steps.map((s) => {
    const mine = run.visits.filter((v) => v.step === s.id);
    const last = mine[mine.length - 1];
    const visits = visitCount(run, s.id);
    let state: StripState = "todo";
    if (last?.state === "failed") state = "failed";
    else if (run.currentStep === s.id && isLive(run.state)) state = "current";
    else if (mine.some((v) => v.state === "reported" || v.state === "routed")) state = "done";
    return { id: s.id, label: visitLabel(run, s.id, visits), state, visits };
  });
}

/** Where the run's agent steps run. */
export function whereText(executor: AutomationExecutorDto): string {
  return executor.kind === "delegate" ? visibleText(executor.name) : "here";
}

/** "40 s", "12 min", "1 h 5 min", "3 d". */
export function durationText(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${h} h${m % 60 ? ` ${m % 60} min` : ""}`;
  return `${Math.floor(h / 24)} d`;
}

/** How long the run has taken: to its end, or to now while it lives. */
export function elapsedText(run: Pick<AutomationRunDto, "startedUtc" | "endedUtc">, now: number): string {
  const start = Date.parse(run.startedUtc);
  if (!Number.isFinite(start)) return "";
  const end = run.endedUtc ? Date.parse(run.endedUtc) : now;
  return durationText((Number.isFinite(end) ? end : now) - start);
}

/** Whether the run waits on the person now. */
export function waitsOnMe(run: AutomationRunDto): boolean {
  return run.gates.length > 0;
}

/** One row of the runs list. */
export interface RunRow {
  id: string;
  run: AutomationRunDto;
  /** The item's key and title, made visible. */
  itemKey: string;
  itemTitle: string;
  strip: StripStep[];
  current: string;
  chip: Chip;
  where: string;
  elapsed: string;
  waiting: boolean;
}

export interface RunGroup {
  automationId: string;
  label: string;
  rows: RunRow[];
}

export interface RunsModel {
  groups: RunGroup[];
  running: number;
  /** Gates open across every run (what the header and the tab count). */
  waiting: number;
  /** Runs before the filter. */
  total: number;
  stopped: boolean;
  /** The header's counts line: "3 running · 2 waiting on you". */
  counts: string;
}

/** The order rows sit in inside a group: what waits on the person first,
 *  then what is moving, then the rest; newest change first in each. */
const RANK: Record<AutomationRunState, number> = {
  "waiting-person": 0,
  running: 1,
  "waiting-external": 2,
  queued: 3,
  parked: 4,
  stopped: 5,
  done: 6,
  superseded: 7,
};

function rankOf(run: AutomationRunDto): number {
  return waitsOnMe(run) ? 0 : (RANK[run.state] ?? 8);
}

export function runRow(run: AutomationRunDto, now: number): RunRow {
  return {
    id: run.id,
    run,
    itemKey: visibleText(run.item.key),
    itemTitle: visibleText(run.item.title),
    strip: stepStrip(run),
    current: currentText(run),
    // A hold (its window, the person) or a period that held it up says
    // more than "queued" does.
    chip: delayChip(run) ?? stateChip(run),
    where: whereText(run.executor),
    elapsed: elapsedText(run, now),
    waiting: waitsOnMe(run),
  };
}

/** The open gates, once each (a gate the engine listed twice is one
 *  entry). */
export function openGates(run: AutomationRunDto): GateDto[] {
  const seen = new Set<string>();
  return run.gates.filter((g) => !seen.has(g.id) && !!seen.add(g.id));
}

/** The header's counts line. */
export function countsText(running: number, waiting: number): string {
  const parts = [`${running} running`];
  if (waiting > 0) parts.push(`${waiting} waiting on you`);
  return parts.join(" · ");
}

/** The runs list: grouped by automation (groups in first-seen order, which
 *  is the engine's), each group's rows ranked; with `waitingOnly`, only the
 *  runs that wait on the person, and no empty group. */
export function buildRunsModel(data: AutomationRunsDto, opts: { waitingOnly: boolean; now: number }): RunsModel {
  const groups = new Map<string, RunGroup>();
  let running = 0;
  let waiting = 0;
  for (const run of data.runs) {
    if (run.state === "running") running++;
    waiting += openGates(run).length;
    if (opts.waitingOnly && !waitsOnMe(run)) continue;
    let g = groups.get(run.automationId);
    if (!g) {
      g = { automationId: run.automationId, label: visibleText(run.automationLabel || run.automationId), rows: [] };
      groups.set(run.automationId, g);
    }
    g.rows.push(runRow(run, opts.now));
  }
  for (const g of groups.values()) {
    g.rows.sort((a, b) => rankOf(a.run) - rankOf(b.run) || Date.parse(b.run.updatedUtc) - Date.parse(a.run.updatedUtc));
  }
  return {
    groups: [...groups.values()],
    running,
    waiting,
    total: data.runs.length,
    stopped: data.stopped,
    counts: countsText(running, waiting),
  };
}

// ---- the run page -----------------------------------------------------------

export interface VisitEntry {
  /** `<step>#<visit>`: stable while the run lives. */
  id: string;
  title: string;
  chip: Chip;
  when: string;
  values: { name: string; value: string }[];
  result: string | null;
  /** "→ Fix (row 1): findings.blocking > 0". */
  routed: string | null;
  findings: { text: string; chip: Chip; where: string | null }[];
  recordId: string | null;
  agentTool: string | null;
  error: string | null;
  /** "model m · 1,200 in · 300 out · $0.12", when the agent reported any. */
  usage: string | null;
}

/** Dollars from millionths of a dollar: two decimals, or "<$0.01" for a
 *  cost too small to show. */
export function costText(micros: number): string {
  if (micros > 0 && micros < 10_000) return "<$0.01";
  return `$${(Math.max(0, micros) / 1_000_000).toFixed(2)}`;
}

/** What a visit's agent used: its model, tokens and cost, as far as its
 *  tool reported them. */
export function usageText(v: Pick<VisitDto, "model" | "usage" | "costMicros">): string | null {
  const parts: string[] = [];
  if (v.model) parts.push(`model ${visibleText(v.model)}`);
  const u = v.usage;
  if (u) {
    const n = (x: unknown): number => (typeof x === "number" && Number.isFinite(x) ? x : 0);
    parts.push(`${n(u.inputTokens).toLocaleString("en-US")} in`, `${n(u.outputTokens).toLocaleString("en-US")} out`);
    const cached = n(u.cacheReadTokens) + n(u.cacheWriteTokens);
    if (cached > 0) parts.push(`${cached.toLocaleString("en-US")} cached`);
  }
  if (typeof v.costMicros === "number" && Number.isFinite(v.costMicros)) parts.push(costText(v.costMicros));
  return parts.length ? parts.join(" · ") : null;
}

/** The header's keep-awake line: shown only while the setting is on and
 *  there is work, saying whether the machine is held awake or why not. */
export function keepAwakeText(k: KeepAwakeDto | null | undefined): { text: string; warn: boolean } | null {
  if (!k || !k.on || !k.wanted) return null;
  if (k.held) return { text: "Keeping the machine awake", warn: false };
  const why = k.problem ? `: ${visibleText(k.problem)}` : "";
  return { text: `Could not keep the machine awake${why}`, warn: true };
}

const VISIT_CHIP: Record<VisitState, Chip> = {
  pending: { text: "pending", tone: "muted" },
  started: { text: "running", tone: "info" },
  reported: { text: "reported", tone: "ok" },
  routed: { text: "done", tone: "ok" },
  failed: { text: "failed", tone: "bad" },
};

const RESERVED_TARGET: Record<string, string> = { "needs-you": "Needs you", done: "done", park: "parked" };

function findingChip(f: VisitDto["findings"][number]): Chip {
  const status = f.status === "open" ? null : f.status;
  return {
    text: [f.blocking ? "blocking" : null, f.kind, status].filter(Boolean).join(" · "),
    tone: f.blocking && f.status === "open" ? "bad" : f.kind === "question" ? "info" : "muted",
  };
}

/** The visit timeline, oldest first. */
export function visitTimeline(run: AutomationRunDto, now: number): VisitEntry[] {
  return run.visits.map((v) => {
    const started = v.startedUtc ? Date.parse(v.startedUtc) : NaN;
    const ended = v.endedUtc ? Date.parse(v.endedUtc) : NaN;
    const when = Number.isFinite(started)
      ? `${new Date(started).toLocaleString()} · ${durationText((Number.isFinite(ended) ? ended : now) - started)}`
      : "";
    const target = v.routed ? (RESERVED_TARGET[v.routed.goto] ?? stepLabel(run, v.routed.goto)) : null;
    return {
      id: `${v.step}#${v.visit}`,
      title: visitLabel(run, v.step, v.visit),
      chip: VISIT_CHIP[v.state] ?? { text: visibleText(String(v.state)), tone: "muted" },
      when,
      values: Object.entries(v.values ?? {}).map(([name, value]) => ({ name: visibleText(name), value: visibleText(String(value)) })),
      result: v.result === null ? null : visibleText(v.result),
      routed: v.routed && target ? `→ ${target} (row ${v.routed.row})${v.routed.why ? `: ${visibleText(v.routed.why)}` : ""}` : null,
      findings: (v.findings ?? []).map((f) => ({
        text: visibleText(f.claim),
        chip: findingChip(f),
        where: f.file ? visibleText(f.line ? `${f.file}:${f.line}` : f.file) : null,
      })),
      recordId: v.recordId,
      agentTool: v.agentTool === null ? null : visibleText(v.agentTool),
      error: v.error === null ? null : visibleText(v.error),
      usage: usageText(v),
    };
  });
}

/** The steps a run can be sent back to: those it already visited, other
 *  than the one it is at, in definition order. */
export function sendBackTargets(run: AutomationRunDto): { id: string; label: string }[] {
  const visited = new Set(run.visits.map((v) => v.step));
  return run.steps.filter((s) => visited.has(s.id) && s.id !== run.currentStep).map((s) => ({ id: s.id, label: stepLabel(run, s.id) }));
}

/** What the run page offers, by the run's state: a live run can be
 *  stopped and its current step rerun or skipped; a stopped or parked run
 *  can have a step rerun (which resumes it) or be sent back. The engine
 *  judges each again. */
export function runActions(run: AutomationRunDto): { rerun: boolean; skip: boolean; sendBack: boolean; stop: boolean } {
  const live = isLive(run.state);
  const resumable = run.state === "stopped" || run.state === "parked";
  const at = run.currentStep !== null;
  return {
    rerun: at && (live || resumable),
    skip: at && live,
    sendBack: (live || resumable) && sendBackTargets(run).length > 0,
    stop: live,
  };
}

// ---- Work and PR rows ---------------------------------------------------------

/** The run a Work or PR row links to, as its chip shows it. */
export interface RunLink {
  runId: string;
  /** The current step ("Review (round 2)") or the state. */
  text: string;
  tone: Tone;
  title: string;
}

/** The view a run's item lives in. */
export function itemView(run: Pick<AutomationRunDto, "item">): "work" | "prs" {
  return run.item.kind === "pr" ? "prs" : "work";
}

const linkKey = (view: string, sourceId: string, key: string): string => `${view}\u001f${sourceId}\u001f${key}`;

/** The run each item links to: per item the live run changed last, else
 *  the latest finished one; superseded runs link nothing. */
export class RunLinks {
  private readonly byItem = new Map<string, AutomationRunDto>();

  constructor(runs: readonly AutomationRunDto[]) {
    for (const run of runs) {
      if (run.state === "superseded") continue;
      const k = linkKey(itemView(run), run.item.sourceId, run.item.key);
      const had = this.byItem.get(k);
      if (!had || better(run, had)) this.byItem.set(k, run);
    }
  }

  /** The link for a row known to its sources under these (source, key)
   *  pairs (a merged Work row, a PR several sources list), or null. */
  find(view: "work" | "prs", refs: readonly { sourceId: string; key: string }[]): RunLink | null {
    let best: AutomationRunDto | null = null;
    for (const r of refs) {
      const run = this.byItem.get(linkKey(view, r.sourceId, r.key));
      if (run && (!best || better(run, best))) best = run;
    }
    if (!best) return null;
    const chip = stateChip(best);
    const label = visibleText(best.automationLabel || best.automationId);
    return {
      runId: best.id,
      text: best.currentStep && isLive(best.state) ? currentText(best) : chip.text,
      tone: waitsOnMe(best) ? "warn" : chip.tone,
      title: `${label}: ${chip.text}. Open the automation run`,
    };
  }
}

function better(a: AutomationRunDto, b: AutomationRunDto): boolean {
  if (isLive(a.state) !== isLive(b.state)) return isLive(a.state);
  return Date.parse(a.updatedUtc) > Date.parse(b.updatedUtc);
}
