// The Automation tab: a top-level page that no source feeds. Its header
// holds the stop switch and the counts ("3 running · 2 waiting on you");
// its body lists the automation runs grouped by automation, one row per run
// (the item, a compact step strip, the current step with its round, the
// state, where it runs, how long it has taken), with a "Waiting on me"
// filter. A row opens the run's page, drilled into with the shared back
// arrow (Escape steps back the same way).
//
// Built like the source views: the shared page frame, repainted from a
// plain model, rows keyed by run id and only changed rows touched.

import { ViewFrame, chipEl, columnsHead, groupHead, placeAt, readFold, rowClickOpens, truncate, writeFold } from "../sources/view_common";
import { bindListKeys } from "./list_keys";
import { missedText } from "./missed";
import { RunPage, type RunPageDeps } from "./run_page";
import { buildRunsModel, keepAwakeText, loadedRuns, loadedStopped, type RunRow, type RunsLoad } from "./runs_model";
import type { MissedNoticeDto } from "./runs_types";
import { visibleText } from "../visible";

export interface AutomationViewDeps extends RunPageDeps {
  /** The page's back arrow or Escape, with no run page open. */
  onClose(): void;
  /** Read the runs again (the header's Refresh). */
  refresh(): Promise<void>;
  /** The stop switch, after the person confirmed turning it on. */
  setStopped(stopped: boolean): Promise<void>;
  /** "Run now" on a missed-time notice: every run it lists that is still
   *  held starts now, under the limits. */
  runNowMissed?(gap: number): Promise<void>;
  /** Dismiss a missed-time notice. */
  dismissMissed?(gap: number): Promise<void>;
}

export const AUTOMATION_COLUMNS = ["ITEM", "STEPS", "STEP", "STATE", "RUNS", "TIME"];

/** The empty states. */
export const RUNS_EMPTY = "No automation runs yet. When an approved automation picks up a work item or pull request, its run shows here.";
export const RUNS_EMPTY_WAITING = "Nothing waits on you.";
export const RUNS_LOADING = "Reading the automation runs…";

/** Where the "Waiting on me" filter is remembered. */
export const WAITING_FILTER_KEY = "automation:waiting-only";
const foldKey = (automationId: string): string => `automation-group:${automationId}`;

const CSS = `
.chappa-source-view[data-view="automation"] .chappa-dt{--dt-cols:minmax(0,1fr) auto 150px 110px 90px 64px;}
.chappa-auto-head{display:flex;align-items:center;gap:8px;min-width:0;}
.chappa-auto-counts{font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);white-space:nowrap;}
.chappa-auto-stop[data-on="true"]{color:var(--ui-danger);border-color:var(--ui-danger);}
.chappa-auto-awake{font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0;}
.chappa-auto-awake[data-warn="true"]{color:var(--ui-warn-text, var(--ui-danger));}
.chappa-auto-filter{border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:3px 10px;}
.chappa-auto-filter[aria-pressed="true"]{background:var(--ui-bg-selected);color:var(--ui-text-strong);border-color:var(--ui-border-strong);}
.chappa-auto-strip{display:flex;align-items:center;gap:2px;padding-top:4px;}
.chappa-auto-step{display:block;width:10px;height:10px;border-radius:2px;border:1px solid var(--ui-border-control);box-sizing:border-box;}
.chappa-auto-step[data-state="done"]{background:var(--ui-chip-ok-border);border-color:var(--ui-chip-ok-border);}
.chappa-auto-step[data-state="current"]{background:var(--ui-accent);border-color:var(--ui-accent);}
.chappa-auto-step[data-state="failed"]{background:var(--ui-danger);border-color:var(--ui-danger);}
.chappa-auto-run{display:flex;flex-direction:column;min-height:0;}
.chappa-auto-gates{display:flex;flex-direction:column;gap:6px;margin:0 0 10px;}
.chappa-auto-gates:empty{display:none;}
.chappa-auto-gate{display:flex;flex-direction:column;gap:4px;padding:8px 10px;border:1px solid var(--ui-warn-border);border-radius:var(--ui-radius-md);background:var(--ui-warn-bg);}
.chappa-auto-gate-ask{font:var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text-strong);overflow-wrap:anywhere;}
.chappa-auto-run-actions{margin:0 0 12px;align-items:center;}
.chappa-auto-send-back{border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text);font:var(--ui-size-caption) var(--ui-font-sans);padding:1px 4px;}
.chappa-auto-timeline{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;}
.chappa-auto-visit{display:flex;flex-direction:column;align-items:flex-start;gap:3px;padding:8px;border-bottom:1px solid var(--ui-border-row);}
.chappa-auto-visit-top{display:flex;align-items:baseline;gap:8px;flex-wrap:wrap;}
.chappa-auto-visit-title{font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text-strong);}
.chappa-auto-visit-lines{display:flex;flex-direction:column;gap:2px;min-width:0;overflow-wrap:anywhere;}
.chappa-auto-findings{margin:2px 0 0;padding:0 0 0 16px;font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text);}
.chappa-auto-finding{margin:1px 0;}
.chappa-auto-missed{display:flex;flex-direction:column;gap:6px;margin:0 0 10px;}
.chappa-auto-missed:empty{display:none;}
.chappa-auto-missed-row{display:flex;align-items:center;gap:8px;flex-wrap:wrap;padding:6px 10px;border:1px solid var(--ui-warn-border);border-radius:var(--ui-radius-md);background:var(--ui-warn-bg);font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-strong);}
.chappa-auto-missed-text{flex:1 1 auto;min-width:0;overflow-wrap:anywhere;}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = CSS;
  document.head.appendChild(el);
}

const div = (cls: string): HTMLElement => {
  const e = document.createElement("div");
  e.className = cls;
  return e;
};

interface GroupRefs {
  el: HTMLElement;
  head: ReturnType<typeof groupHead>;
  rows: HTMLElement;
}

interface RowRefs {
  el: HTMLElement;
  key: HTMLElement;
  title: HTMLButtonElement;
  strip: HTMLElement;
  current: HTMLElement;
  state: HTMLElement;
  where: HTMLElement;
  elapsed: HTMLElement;
  sig: string;
}

export class AutomationView {
  private readonly frame: ViewFrame;
  private readonly list: HTMLElement;
  private readonly groups = new Map<string, GroupRefs>();
  private readonly rows = new Map<string, RowRefs>();
  private readonly stopBtn: HTMLButtonElement;
  private readonly filterBtn: HTMLButtonElement;
  private readonly counts: HTMLElement;
  /** "Keeping the machine awake", or why it could not be. */
  private readonly awake: HTMLElement;
  /** The missed-time notices, above the list. */
  private readonly missed: HTMLElement;
  private missedSig = "";
  private load: RunsLoad = { status: "loading" };
  private readonly unbindKeys: () => void;

  constructor(private readonly deps: AutomationViewDeps) {
    injectStyles();
    this.frame = new ViewFrame("Automation", "automation", () => deps.onClose(), async () => {
      await deps.refresh();
      return false;
    });
    const head = div("chappa-auto-head");
    this.stopBtn = document.createElement("button");
    this.stopBtn.type = "button";
    this.stopBtn.className = "chappa-sv-action chappa-auto-stop";
    this.stopBtn.addEventListener("click", () => void this.toggleStop());
    this.counts = document.createElement("span");
    this.counts.className = "chappa-auto-counts";
    this.filterBtn = document.createElement("button");
    this.filterBtn.type = "button";
    this.filterBtn.className = "chappa-auto-filter";
    this.filterBtn.textContent = "Waiting on me";
    this.filterBtn.title = "Show only the runs waiting on your decision";
    this.filterBtn.addEventListener("click", () => {
      writeFold(WAITING_FILTER_KEY, false, !this.waitingOnly);
      this.paint();
    });
    this.awake = document.createElement("span");
    this.awake.className = "chappa-auto-awake";
    this.awake.setAttribute("role", "status");
    head.append(this.stopBtn, this.counts, this.awake, this.filterBtn);
    this.frame.headerSlot.appendChild(head);
    this.missed = div("chappa-auto-missed");
    this.missed.setAttribute("role", "status");
    this.frame.content.appendChild(this.missed);
    this.list = div("chappa-dt");
    this.list.setAttribute("role", "table");
    this.list.appendChild(columnsHead(AUTOMATION_COLUMNS));
    this.frame.content.appendChild(this.list);
    this.unbindKeys = bindListKeys(this.frame.host, {
      entries: () => (this.frame.subpages.length ? [] : [...this.list.querySelectorAll<HTMLElement>(".chappa-auto-row .chappa-dt-main")]),
      open: (entry) => {
        const id = entry.closest<HTMLElement>(".chappa-auto-row")?.dataset.id;
        if (id) this.openRun(id);
      },
      fromHost: true,
    });
  }

  get host(): HTMLElement {
    return this.frame.host;
  }

  get active(): boolean {
    return this.frame.active;
  }

  setActive(active: boolean): void {
    this.frame.setActive(active);
  }

  setBackTo(where: string): void {
    this.frame.setBackTo(where);
  }

  /** Back on screen: a run page whose run is gone gives way to the list. */
  dropStale(sourceLive: (sourceId: string) => boolean): void {
    // A run's page stays while its run is listed, whatever its item's source
    // does: the run (and what it did) is the engine's, not the source's.
    void sourceLive;
    if (this.frame.subpages.some((p) => p.gone?.())) this.frame.clearSubpages();
  }

  resetPlace(): void {
    this.frame.clearSubpages();
  }

  refreshNow(): Promise<void> {
    return this.frame.refreshNow();
  }

  /** The run page open on top, if any. */
  get openRunId(): string | null {
    const top = this.frame.subpages[this.frame.subpages.length - 1];
    return top instanceof RunPage ? top.runId : null;
  }

  private get waitingOnly(): boolean {
    return readFold(WAITING_FILTER_KEY, false);
  }

  update(load: RunsLoad): void {
    this.load = load;
    this.paint();
  }

  /** Drill into a run's page (replacing a run page already open). False
   *  when the run is not listed. */
  openRun(runId: string): boolean {
    const run = loadedRuns(this.load).find((r) => r.id === runId);
    if (!run) return false;
    if (this.openRunId === runId) return true;
    this.frame.clearSubpages();
    const page = new RunPage(this.deps, run, () => this.frame.popSubpage());
    this.frame.pushSubpage(page);
    return true;
  }

  dispose(): void {
    this.unbindKeys();
    this.frame.dispose();
  }

  private async toggleStop(): Promise<void> {
    const stopped = loadedStopped(this.load);
    if (!stopped) {
      const ok = await this.deps.confirm(
        "Stop all automations?\n\nNo new step starts and running automation agents are stopped. Each run can be resumed later.",
        "Stop all",
      );
      if (!ok) return;
    }
    await this.deps.setStopped(!stopped);
  }

  private paint(): void {
    const load = this.load;
    const now = this.deps.now();
    const runs = loadedRuns(load);
    const stopped = loadedStopped(load);
    const data = { stopped, runs };
    const model = buildRunsModel(data, { waitingOnly: this.waitingOnly, now });
    const asOf = load.status === "ready" ? load.asOf : load.status === "error" ? load.asOf : null;
    const loaded = load.status === "ready" ? load.data : load.status === "error" ? load.data : null;
    const errors = load.status === "error" ? [`Could not read the automation runs: ${load.message}`] : [];
    if (loaded?.intakeProblem) errors.push(visibleText(loaded.intakeProblem));
    this.paintMissed(loaded?.missed ?? []);
    this.frame.paintStatus(
      {
        asOf: asOf === null ? null : new Date(asOf).toISOString(),
        refreshing: false,
        notices: stopped ? ["Automations are stopped: no new step starts until you allow runs again."] : [],
        errors,
      },
      [],
      now,
    );
    const engine = load.status === "ready" || load.status === "error";
    this.stopBtn.hidden = !engine;
    this.stopBtn.dataset.on = String(stopped);
    this.stopBtn.textContent = stopped ? "Allow runs again" : "Stop all";
    this.stopBtn.title = stopped ? "Let automation runs start steps again" : "Stop every automation run: no new step starts";
    this.counts.textContent = engine ? model.counts : "";
    const awake = engine && !stopped ? keepAwakeText(loaded?.keepAwake) : null;
    this.awake.hidden = awake === null;
    this.awake.textContent = awake?.text ?? "";
    this.awake.dataset.warn = String(awake?.warn ?? false);
    this.awake.title = awake?.warn
      ? "The keep-awake setting is on, but the system did not grant the hold: the machine may sleep while automation runs are waiting"
      : "The keep-awake setting holds the machine from idle sleep while automation runs are waiting; a closed lid, Sleep or a low battery still put it to sleep";
    this.filterBtn.setAttribute("aria-pressed", String(this.waitingOnly));
    this.filterBtn.hidden = !engine;

    const live = new Set<string>();
    model.groups.forEach((g, i) => {
      const refs = this.groupRefs(g.automationId);
      const folded = readFold(foldKey(g.automationId), false);
      refs.head.paint(g.label, g.rows.length, folded);
      refs.rows.classList.toggle("folded", folded);
      placeAt(this.list, refs.el, i + 1);
      g.rows.forEach((row, j) => {
        live.add(row.id);
        const r = this.rowRefs(row.id);
        this.paintRow(r, row);
        placeAt(refs.rows, r.el, j);
      });
      truncate(refs.rows, g.rows.length);
    });
    truncate(this.list, model.groups.length + 1);
    for (const id of [...this.rows.keys()]) if (!live.has(id)) this.rows.delete(id);
    for (const id of [...this.groups.keys()]) if (!model.groups.some((g) => g.automationId === id)) this.groups.delete(id);
    (this.list.firstElementChild as HTMLElement).hidden = model.groups.length === 0;
    this.frame.empty.textContent =
      load.status === "loading" ? RUNS_LOADING : model.groups.length > 0 ? "" : model.total > 0 && this.waitingOnly ? RUNS_EMPTY_WAITING : RUNS_EMPTY;

    // The page on top follows its run (or says it is gone).
    for (const p of this.frame.subpages) if (p instanceof RunPage) p.update(runs.find((r) => r.id === p.runId) ?? null);
  }

  /** One line per missed-time notice, with "Run now" while it still holds
   *  runs and a dismissal either way. */
  private paintMissed(notices: readonly MissedNoticeDto[]): void {
    const sig = JSON.stringify(notices);
    if (sig === this.missedSig) return;
    this.missedSig = sig;
    this.missed.textContent = "";
    for (const n of notices) {
      const row = div("chappa-auto-missed-row");
      row.dataset.gap = String(n.gap);
      const text = document.createElement("span");
      text.className = "chappa-auto-missed-text";
      text.textContent = missedText(n);
      row.appendChild(text);
      const runNow = this.deps.runNowMissed;
      if (n.held.length > 0 && runNow) {
        row.appendChild(this.missedButton("Run now", `Start the ${n.held.length === 1 ? "run" : `${n.held.length} runs`} it held now, outside their run windows; the limits still apply`, () => runNow(n.gap)));
      }
      const dismiss = this.deps.dismissMissed;
      if (dismiss) row.appendChild(this.missedButton("Dismiss", "Hide this notice", () => dismiss(n.gap)));
      this.missed.appendChild(row);
    }
  }

  private missedButton(label: string, title: string, run: () => Promise<void>): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chappa-sv-action";
    b.textContent = label;
    b.title = title;
    b.addEventListener("click", () => {
      b.disabled = true;
      void run().finally(() => {
        b.disabled = false;
      });
    });
    return b;
  }

  private groupRefs(id: string): GroupRefs {
    let refs = this.groups.get(id);
    if (refs) return refs;
    const el = document.createElement("section");
    el.className = "chappa-dt-group chappa-auto-group";
    el.dataset.automation = id;
    const head = groupHead(true, () => {
      writeFold(foldKey(id), false, !readFold(foldKey(id), false));
      this.paint();
    });
    const rows = div("chappa-dt-rows");
    rows.setAttribute("role", "rowgroup");
    el.append(head.el, rows);
    refs = { el, head, rows };
    this.groups.set(id, refs);
    return refs;
  }

  private rowRefs(id: string): RowRefs {
    let refs = this.rows.get(id);
    if (refs) return refs;
    const el = div("chappa-dt-row chappa-auto-row");
    el.dataset.id = id;
    el.setAttribute("role", "row");
    const cell = (cls: string): HTMLElement => {
      const c = div(`chappa-dt-cell ${cls}`);
      c.setAttribute("role", "cell");
      el.appendChild(c);
      return c;
    };
    const itemCell = cell("chappa-auto-c-item");
    const key = div("chappa-dt-num");
    const title = document.createElement("button");
    title.type = "button";
    title.className = "chappa-dt-main chappa-sv-title";
    title.title = "Open the automation run";
    title.addEventListener("mousedown", (e) => e.preventDefault());
    itemCell.append(key, title);
    const strip = div("chappa-auto-strip");
    cell("chappa-auto-c-steps").appendChild(strip);
    const current = cell("chappa-auto-c-current");
    const state = cell("chappa-auto-c-state");
    const where = cell("chappa-dt-mono chappa-auto-c-where");
    const elapsed = cell("chappa-dt-mono chappa-auto-c-elapsed");
    el.addEventListener("click", (e) => {
      if (rowClickOpens(e, title)) this.openRun(id);
    });
    refs = { el, key, title, strip, current, state, where, elapsed, sig: "" };
    this.rows.set(id, refs);
    return refs;
  }

  private paintRow(r: RowRefs, row: RunRow): void {
    const sig = JSON.stringify([row.itemKey, row.itemTitle, row.strip, row.current, row.chip, row.where, row.elapsed, row.waiting]);
    if (sig === r.sig) return;
    r.sig = sig;
    r.el.dataset.accent = row.waiting ? "warn" : row.run.state === "parked" ? "bad" : "";
    r.el.dataset.state = row.run.state;
    r.key.textContent = row.itemKey;
    r.title.textContent = row.itemTitle || row.itemKey;
    r.strip.textContent = "";
    for (const s of row.strip) {
      const dot = document.createElement("span");
      dot.className = "chappa-auto-step";
      dot.dataset.state = s.state;
      dot.dataset.step = s.id;
      dot.title = `${s.label}: ${s.state === "todo" ? "not run" : s.state}`;
      r.strip.appendChild(dot);
    }
    r.current.textContent = row.current;
    r.state.textContent = "";
    r.state.appendChild(chipEl(row.chip));
    r.where.textContent = row.where;
    r.elapsed.textContent = row.elapsed;
  }
}
