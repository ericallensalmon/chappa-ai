// The stack's jobs, as a page over the Environment view: the build, run
// and test jobs the trusted definition declares (Run), and every job of
// the project with its queue position, log, results and Cancel.
//
// A job runs in a container from a snapshot the app takes; nothing here
// runs a build on this computer. Values are shown as text, never markup.

import {
  stackJobCancel,
  stackJobFolder,
  stackJobLog,
  stackJobOpenFolder,
  stackJobRun,
  stackJobsList,
  type StackJobDefDto,
  type StackJobDto,
  type StackJobsListDto,
} from "../ipc";
import { mountPageHeader, type PageHeader } from "../page_header";
import type { Subpage } from "./view_common";

/** The app's stack-job commands; tests pass a fake. */
export interface StackJobsApi {
  list(project: number): Promise<StackJobsListDto>;
  run(args: { project: number; stack: string | null; slot: number | null; component: string; job: string; path: string | null }): Promise<{ id: string; position: number }>;
  log(id: string, offset: number): Promise<{ text: string; offset: number; done: boolean }>;
  cancel(id: string): Promise<StackJobDto>;
  folder(id: string): Promise<string>;
  /** Show the job's results folder in the file manager. */
  openFolder(id: string): Promise<void>;
}

export const tauriStackJobs: StackJobsApi = {
  list: stackJobsList,
  run: stackJobRun,
  log: stackJobLog,
  cancel: stackJobCancel,
  folder: stackJobFolder,
  openFolder: stackJobOpenFolder,
};

/** What the Environment view needs to offer a stack's jobs. */
export interface StackJobsDeps {
  api: StackJobsApi;
  /** The project a stack source belongs to, or null (attached by hand). */
  projectOf(sourceId: string): number | null;
}

/** How often an open page asks again. */
export const POLL_MS = 2000;

const STYLE_ID = "chappa-stack-jobs-css";
const CSS = `
.chappa-env-jobs-link{margin-left:auto;}
.chappa-jobs-body{display:flex;flex-direction:column;gap:14px;padding:12px 20px;overflow:auto;}
.chappa-jobs-h{font-weight:600;font-size:12px;color:var(--ui-text-muted);text-transform:uppercase;letter-spacing:.04em;margin:0;}
.chappa-jobs-row{display:flex;flex-direction:column;gap:4px;padding:8px 10px;border:1px solid var(--ui-border-subtle);border-radius:6px;}
.chappa-jobs-line{display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0;}
.chappa-jobs-name{font-weight:600;}
.chappa-jobs-meta{color:var(--ui-text-muted);font-size:12px;overflow-wrap:anywhere;}
.chappa-jobs-refused{color:var(--ui-danger);font-size:12px;}
.chappa-jobs-status{font-size:11px;padding:1px 6px;border-radius:8px;border:1px solid var(--ui-border-subtle);}
.chappa-jobs-status[data-status=done]{color:var(--ui-ok);}
.chappa-jobs-status[data-status=failed],.chappa-jobs-status[data-status=timed-out],.chappa-jobs-status[data-status=error]{color:var(--ui-danger);}
.chappa-jobs-log{max-height:280px;overflow:auto;white-space:pre-wrap;font-family:var(--ui-font-mono);font-size:12px;margin:0;padding:6px;background:var(--ui-bg-control);}
.chappa-jobs-empty{color:var(--ui-text-muted);font-size:13px;}
`;

function injectStyles(): void {
  if (document.getElementById(STYLE_ID)) return;
  const s = document.createElement("style");
  s.id = STYLE_ID;
  s.textContent = CSS;
  document.head.appendChild(s);
}

const el = (tag: string, cls: string, text?: string): HTMLElement => {
  const e = document.createElement(tag);
  e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
};

function button(text: string, onClick: () => void): HTMLButtonElement {
  const b = document.createElement("button");
  b.type = "button";
  b.className = "chappa-jobs-btn";
  b.textContent = text;
  b.addEventListener("click", onClick);
  return b;
}

/** One line about a declared job: where it runs and under what. */
export function defMeta(d: StackJobDefDto): string {
  const caps = d.memoryMb !== null ? ` · ${d.memoryMb} MB · ${d.cpus ?? "?"} CPU` : "";
  const pin = d.pinned ? "pinned" : "digest recorded per run";
  return `${d.engine} ${d.os} · ${d.image} (${pin}) · network ${d.network}${caps} · ${d.steps} step${d.steps === 1 ? "" : "s"}`;
}

/** Where a job is in its queue, or how it ended. */
export function jobState(j: StackJobDto): string {
  if (j.status === "running") return "running";
  if (j.status === "queued") return j.position !== undefined ? `waiting, #${j.position} in the queue` : "waiting";
  return j.status;
}

/** Who asked for it. */
export function requesterText(j: StackJobDto): string {
  return j.requester.kind === "person" ? "you" : `agent ${j.requester.label ?? j.requester.processId}`;
}

/** What it ran from and with. */
export function jobMeta(j: StackJobDto): string {
  const head = j.snapshot.head ? j.snapshot.head.slice(0, 8) : "no commit";
  const changes = `+${j.snapshot.added} ~${j.snapshot.changed} -${j.snapshot.deleted}`;
  const digest = j.image.digests?.[0] ? ` @ ${j.image.digests[0].slice(0, 19)}` : "";
  return `${head} ${changes} · ${j.image.name}${digest} · ${j.caps.memoryMb} MB · ${j.caps.cpus} CPU · network ${j.network} · ${requesterText(j)}`;
}

/** How a job's restore went, in one line. */
export function restoreText(j: StackJobDto): string | null {
  const r = j.restore;
  if (!r) return null;
  const mb = (r.bytes / (1024 * 1024)).toFixed(1);
  const feeds = r.feeds?.length ? ` · feeds ${r.feeds.join(", ")}` : "";
  return `restore ${r.status}: ${r.image.name} · network ${r.network}${feeds} · ${r.files} files (${mb} MB) at ${r.packagesAt}, read-only`;
}

/** What a job's network let through: the hosts reached, the feed
 *  requests, what was refused. `phase` names the restore's. */
export function networkLines(log: StackJobDto["networkLog"], phase = ""): string[] {
  if (!log) return [];
  const out: string[] = [];
  if (log.reached.length) out.push(`${phase}reached ${log.reached.join(", ")}`);
  else out.push(`${phase}reached no host`);
  if (log.feeds.length) out.push(`${phase}feeds: ${log.feeds.join(" · ")}`);
  if (log.refused.length) out.push(`${phase}refused: ${log.refused.join(" · ")}`);
  return out;
}

export class StackJobsPage implements Subpage {
  readonly el: HTMLElement;
  private readonly header: PageHeader;
  private readonly body: HTMLElement;
  private readonly defsEl: HTMLElement;
  private readonly jobsEl: HTMLElement;
  private readonly refusalEl: HTMLElement;
  private timer: ReturnType<typeof setInterval> | null = null;
  /** Open logs: id → (element, next offset, done). */
  private readonly logs = new Map<string, { pre: HTMLElement; offset: number; done: boolean }>();
  private last: StackJobsListDto | null = null;

  constructor(
    private readonly api: StackJobsApi,
    private readonly project: number,
    readonly sourceId: string,
    stackTitle: string,
    onBack: () => void,
    private readonly say: (text: string, kind?: "info" | "error") => void,
  ) {
    injectStyles();
    this.el = el("div", "chappa-env-page chappa-jobs-page");
    const head = el("div", "chappa-sv-header");
    this.header = mountPageHeader(head, { title: `${stackTitle}: jobs`, backTo: "Environment", onBack });
    this.body = el("div", "chappa-sv-body chappa-jobs-body");
    this.refusalEl = el("div", "chappa-jobs-refused");
    this.defsEl = el("div", "chappa-jobs-defs");
    this.jobsEl = el("div", "chappa-jobs-list");
    this.body.append(
      this.refusalEl,
      el("h3", "chappa-jobs-h", "Jobs the stack declares"),
      this.defsEl,
      el("h3", "chappa-jobs-h", "Runs"),
      this.jobsEl,
    );
    this.el.append(head, this.body);
    void this.refresh();
    this.timer = setInterval(() => void this.refresh(), POLL_MS);
  }

  get title(): string {
    return this.header.title.textContent ?? "";
  }

  setBackTo(where: string): void {
    this.header.setBackTo(where);
  }

  dispose(): void {
    if (this.timer !== null) clearInterval(this.timer);
    this.timer = null;
    this.el.remove();
  }

  /** Ask again and redraw; open logs read on. */
  async refresh(): Promise<void> {
    let list: StackJobsListDto;
    try {
      list = await this.api.list(this.project);
    } catch (err) {
      this.refusalEl.textContent = String(err);
      return;
    }
    this.last = list;
    this.paint(list);
    for (const id of [...this.logs.keys()]) await this.readLog(id);
  }

  private paint(list: StackJobsListDto): void {
    this.refusalEl.textContent = list.refusal ?? "";
    this.defsEl.textContent = "";
    if (list.definitions.length === 0) {
      this.defsEl.appendChild(el("div", "chappa-jobs-empty", "No component declares a job (`jobs:` in the stack definition)."));
    }
    for (const d of list.definitions) {
      const row = el("div", "chappa-jobs-row");
      row.dataset.def = `${d.stack}/${d.component}/${d.job}`;
      const line = el("div", "chappa-jobs-line");
      line.appendChild(el("span", "chappa-jobs-name", `${d.component} · ${d.job}`));
      const run = button("Run", () => void this.run(d, run));
      run.dataset.action = "run";
      const refused = d.refused ?? [];
      run.disabled = refused.length > 0 || list.refusal !== null;
      line.appendChild(run);
      row.append(line, el("div", "chappa-jobs-meta", defMeta(d)));
      for (const why of refused) row.appendChild(el("div", "chappa-jobs-refused", why));
      this.defsEl.appendChild(row);
    }
    this.jobsEl.textContent = "";
    if (list.jobs.length === 0) this.jobsEl.appendChild(el("div", "chappa-jobs-empty", "No job has run yet."));
    for (const j of list.jobs) this.jobsEl.appendChild(this.jobRow(j));
  }

  private jobRow(j: StackJobDto): HTMLElement {
    const row = el("div", "chappa-jobs-row");
    row.dataset.job = j.id;
    const line = el("div", "chappa-jobs-line");
    const status = el("span", "chappa-jobs-status", jobState(j));
    status.dataset.status = j.status;
    line.append(status, el("span", "chappa-jobs-name", `${j.component} · ${j.job}`), el("span", "chappa-jobs-meta", j.queuedUtc));
    if (j.status === "queued" || j.status === "running") {
      const cancel = button("Cancel", () => {
        cancel.disabled = true;
        this.api.cancel(j.id).then(
          () => void this.refresh(),
          (err: unknown) => {
            cancel.disabled = false;
            this.say(String(err), "error");
          },
        );
      });
      cancel.dataset.action = "cancel";
      line.appendChild(cancel);
    }
    const open = this.logs.has(j.id);
    const log = button(open ? "Hide log" : "Log", () => this.toggleLog(j.id));
    log.dataset.action = "log";
    line.appendChild(log);
    row.append(line, el("div", "chappa-jobs-meta", jobMeta(j)));
    if (j.reason) row.appendChild(el("div", "chappa-jobs-meta", `the requester says (unverified): ${j.reason}`));
    if (j.error) row.appendChild(el("div", "chappa-jobs-refused", j.error));
    const steps = j.steps.map((s, i) => `step ${i + 1}: ${s.timedOut ? "past its limit" : s.cancelled ? "cancelled" : `exit ${s.exit ?? "?"}`} in ${(s.millis / 1000).toFixed(1)}s`);
    const restore = restoreText(j);
    if (restore) row.appendChild(el("div", j.restore?.status === "done" ? "chappa-jobs-meta" : "chappa-jobs-refused", restore));
    for (const n of [...networkLines(j.restore?.networkLog, "restore "), ...networkLines(j.networkLog)]) {
      const line = el("div", "chappa-jobs-meta", n);
      line.dataset.network = "";
      row.appendChild(line);
    }
    if (steps.length) row.appendChild(el("div", "chappa-jobs-meta", steps.join(" · ")));
    const files = [...j.reports.map((f) => `report ${f.path}`), ...j.artifacts.map((f) => `artifact ${f.path}`)];
    if (files.length) {
      const f = el("div", "chappa-jobs-meta", files.join(" · "));
      f.dataset.files = "";
      const where = button("Where", () => {
        this.api.folder(j.id).then(
          (dir) => this.say(dir),
          (err: unknown) => this.say(String(err), "error"),
        );
      });
      where.dataset.action = "folder";
      const open = button("Open folder", () => {
        this.api.openFolder(j.id).catch((err: unknown) => this.say(String(err), "error"));
      });
      open.dataset.action = "openFolder";
      f.append(where, open);
      row.appendChild(f);
    }
    for (const n of [...(j.snapshot.notes ?? []), ...(j.notes ?? [])]) row.appendChild(el("div", "chappa-jobs-meta", n));
    const lg = this.logs.get(j.id);
    if (lg) row.appendChild(lg.pre);
    return row;
  }

  private async run(d: StackJobDefDto, btn: HTMLButtonElement): Promise<void> {
    btn.disabled = true;
    try {
      const q = await this.api.run({ project: this.project, stack: d.stack, slot: null, component: d.component, job: d.job, path: null });
      this.say(`${d.component} · ${d.job} queued (#${q.position})`);
      await this.refresh();
    } catch (err) {
      this.say(String(err), "error");
      btn.disabled = false;
    }
  }

  private toggleLog(id: string): void {
    if (this.logs.has(id)) {
      this.logs.get(id)?.pre.remove();
      this.logs.delete(id);
      if (this.last) this.paint(this.last);
      return;
    }
    const pre = el("pre", "chappa-jobs-log");
    pre.dataset.log = id;
    this.logs.set(id, { pre, offset: 0, done: false });
    if (this.last) this.paint(this.last);
    void this.readLog(id);
  }

  private async readLog(id: string): Promise<void> {
    const lg = this.logs.get(id);
    if (!lg || lg.done) return;
    try {
      const part = await this.api.log(id, lg.offset);
      lg.pre.textContent = (lg.pre.textContent ?? "") + part.text;
      lg.offset = part.offset;
      lg.done = part.done;
    } catch (err) {
      lg.pre.textContent = String(err);
      lg.done = true;
    }
  }
}
