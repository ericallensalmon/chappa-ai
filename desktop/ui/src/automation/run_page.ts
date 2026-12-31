// One automation run's page, drilled into from the runs list (or a Needs
// you gate, or a Work / PR row's chip): its item, state and where it runs,
// the gates waiting on the person, the actions (rerun the current step,
// skip it, send the run back to an earlier step, stop it), and the visit
// timeline with each visit's values, routing, findings and the agent record
// it launched, and the drafts its publishing steps left (a push, a pull
// request, a review, replies): each read, edited, posted, discarded or made
// again by the person while it waits. Agent instruction files that an
// install put in the dependency folders of the run's folder are listed too:
// what each was, where it came from and where it went.
//
// Every action is a request: the engine judges it against the run's
// revision the page showed and refuses one asked from an older revision.
// The item's link opens only through its source's trusted-host check, and
// an agent record opens in the app's own record pane by id; nothing a run
// reports is opened as an address of its own.

import { mountPageHeader, type PageHeader } from "../page_header";
import type { Chip } from "../sources/prs_model";
import { chipEl, type Subpage } from "../sources/view_common";
import { visibleText } from "../visible";
import { elapsedText, openGates, runActions, sendBackTargets, stateChip, visitCount, visitLabel, visitTimeline, whereText } from "./runs_model";
import type { AutomationRunDto, DraftDto, QuarantinedDto, RunActionDto } from "./runs_types";
import { canRunNow, delayChip } from "./missed";

export interface RunPageDeps {
  now(): number;
  /** Ask the engine for an action on the run (answers once it answered;
   *  a refusal is said by the deps, not thrown at the page). */
  act(run: AutomationRunDto, action: RunActionDto): Promise<void>;
  /** A confirm the person must accept first (stop, skip, send back). */
  confirm(text: string, okLabel: string): Promise<boolean>;
  /** Open the run's item where the app lists it (Work, PRs); false when
   *  that view cannot show it. */
  openItem(run: AutomationRunDto): boolean;
  /** Open a source's link after Rust's trusted-host check. */
  openLink(sourceId: string, url: string): Promise<void>;
  /** Open an agent run record in the app's record pane. */
  openRecord(recordId: string): void;
  /** "Run now" on a run held for its run window or for the person: it
   *  starts now, still under the limits. */
  runNow?(run: AutomationRunDto): Promise<void>;
  /** What the person does with a waiting draft; without it drafts are
   *  shown only. */
  drafts?: RunDraftDeps;
}

/** A person's actions on a run's drafts. Each answers once the app
 *  answered; a refusal is said by the deps, not thrown at the page. */
export interface RunDraftDeps {
  edit(draft: DraftDto, title: string | null, body: string): Promise<void>;
  /** Preview it, have the person confirm exactly what goes (and the key
   *  for a push), then post it as the person. */
  post(run: AutomationRunDto, draft: DraftDto): Promise<void>;
  discard(draft: DraftDto): Promise<void>;
  /** Set it aside and run the step that made it again. */
  rerun(draft: DraftDto): Promise<void>;
}

/** Still waiting for a post. */
export function draftOpen(d: DraftDto): boolean {
  return d.status === "pending" || d.status === "edited" || d.status === "stale";
}

/** What a draft is, in words. */
export function draftLabel(d: DraftDto): string {
  switch (d.kind) {
    case "push":
      return `Push of ${visibleText(String(d.payload.branch ?? d.title ?? "the branch"))}`;
    case "pr":
      return d.payload.draft === false ? "Pull request (ready for review)" : "Draft pull request";
    case "review":
      return "Review comments";
    case "reply":
      return "Reply";
    default:
      return visibleText(d.kind);
  }
}

/** Who posted a draft, in words. */
export function postedByText(by: string | null): string {
  if (!by) return "";
  if (by.startsWith("automation:")) return "automatically, by this run";
  if (by.startsWith("human:")) return `by ${visibleText(by.slice("human:".length))}`;
  return visibleText(by);
}

function draftChip(d: DraftDto): Chip {
  if (d.status === "posted") return { text: "posted", tone: "ok" };
  if (d.status === "discarded") return { text: "discarded", tone: "muted" };
  if (d.olderItem || d.status === "stale") return { text: "item changed", tone: "warn", title: "Made against an older version of the item: posting asks first" };
  if (d.status === "edited") return { text: "edited", tone: "info" };
  return { text: "waiting on you", tone: "warn" };
}

const el = (tag: string, cls: string, text?: string): HTMLElement => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
};

function button(label: string, title: string, run: () => void, cls = "chappa-sv-action"): HTMLButtonElement {
  const b = document.createElement("button");
  b.type = "button";
  b.className = cls;
  b.textContent = label;
  b.title = title;
  b.addEventListener("click", (e) => {
    e.stopPropagation();
    run();
  });
  return b;
}

/** What became of one file, in words. */
export function quarantinedFate(f: QuarantinedDto): string {
  if (f.kept) return "kept (this project keeps them)";
  if (f.link !== null && f.movedTo === null) return `link removed (it pointed to ${visibleText(f.link)})`;
  return f.movedTo ? `moved to ${visibleText(f.movedTo)}` : "moved";
}

function quarantinedRow(f: QuarantinedDto): HTMLElement {
  const li = el("li", "chappa-auto-quarantined-file");
  li.dataset.path = f.path;
  li.append(el("span", "chappa-dt-num", visibleText(f.path)));
  const bits = [
    `from ${visibleText(f.package)}`,
    `${f.size} bytes`,
    `sha256 ${f.sha256.slice(0, 12)}`,
    quarantinedFate(f),
  ];
  if (f.step) bits.push(`${f.when} ${visibleText(f.step)}`);
  li.append(el("div", "chappa-dt-sub", bits.join(" · ")));
  li.title = `sha256 ${f.sha256}`;
  return li;
}

export class RunPage implements Subpage {
  readonly el: HTMLElement;
  private readonly header: PageHeader;
  private readonly info: HTMLElement;
  private readonly gates: HTMLElement;
  private readonly drafts: HTMLElement;
  private readonly quarantined: HTMLElement;
  private readonly actions: HTMLElement;
  private readonly timeline: HTMLElement;
  private run: AutomationRunDto | null;
  private missing = false;
  private sig = "";
  /** An action asked and not answered yet: the buttons wait for it. */
  private busy = false;
  /** The draft being edited, and the text typed so far. */
  private editing: { id: number; title: string; body: string } | null = null;

  constructor(
    private readonly deps: RunPageDeps,
    run: AutomationRunDto,
    onBack: () => void,
  ) {
    this.run = run;
    this.el = el("div", "chappa-auto-run");
    this.el.dataset.run = run.id;
    const head = el("div", "chappa-sv-header");
    this.header = mountPageHeader(head, { title: titleOf(run), backTo: "Automation", onBack });
    const body = el("div", "chappa-sv-body chappa-auto-run-body");
    this.info = el("div", "chappa-auto-run-info");
    this.gates = el("div", "chappa-auto-gates");
    this.drafts = el("div", "chappa-auto-drafts");
    this.quarantined = el("div", "chappa-auto-quarantined");
    this.actions = el("div", "chappa-sv-actions chappa-auto-run-actions");
    const timelineHead = el("div", "chappa-dt-group-head chappa-auto-timeline-head", "Visits");
    this.timeline = el("ol", "chappa-auto-timeline");
    body.append(this.info, this.gates, this.drafts, this.quarantined, this.actions, timelineHead, this.timeline);
    this.el.append(head, body);
    this.paint();
  }

  get runId(): string {
    return this.el.dataset.run ?? "";
  }

  get title(): string {
    return this.header.title.textContent ?? "";
  }

  setBackTo(where: string): void {
    this.header.setBackTo(where);
  }

  dispose(): void {
    this.el.remove();
  }

  gone(): boolean {
    return this.missing;
  }

  /** The run as the engine reports it now; null once it no longer lists it. */
  update(run: AutomationRunDto | null): void {
    if (!run) {
      if (this.missing) return;
      this.missing = true;
      this.run = null;
      this.sig = "";
      this.info.textContent = "";
      this.info.appendChild(el("div", "chappa-dt-page-gone", "This automation run is no longer listed."));
      this.gates.textContent = "";
      this.drafts.textContent = "";
      this.quarantined.textContent = "";
      this.actions.textContent = "";
      return;
    }
    this.missing = false;
    this.run = run;
    this.paint();
  }

  private paint(): void {
    const run = this.run;
    if (!run) return;
    const now = this.deps.now();
    const sig = JSON.stringify([run, this.busy, this.editing?.id ?? null, elapsedText(run, now)]);
    if (sig === this.sig) return;
    this.sig = sig;
    this.header.setTitle(titleOf(run));
    this.paintInfo(run, now);
    this.paintGates(run);
    this.paintDrafts(run);
    this.paintQuarantined(run);
    this.paintActions(run);
    this.paintTimeline(run, now);
  }

  private paintInfo(run: AutomationRunDto, now: number): void {
    this.info.textContent = "";
    const grid = el("dl", "chappa-dt-page-grid");
    const add = (label: string, ...value: (Node | string)[]): void => {
      const dd = el("dd", "");
      dd.append(...value);
      grid.append(el("dt", "", label), dd);
    };
    add("Automation", visibleText(run.automationLabel || run.automationId));
    const item = el("span", "chappa-auto-item");
    item.append(el("span", "chappa-dt-num", visibleText(run.item.key)), " ", visibleText(run.item.title));
    const itemBits: (Node | string)[] = [item, button("Show", "Show the item in its list", () => this.deps.openItem(run))];
    const url = run.item.url;
    if (url) {
      // Through the source's trusted-host check, never opened directly.
      itemBits.push(button("Open ↗", `Open ${visibleText(url)}`, () => void this.deps.openLink(run.item.sourceId, url)));
    }
    add("Item", ...itemBits);
    const chip = stateChip(run);
    add("State", chipEl(chip), ...(run.reason ? [visibleText(run.reason)] : []));
    const held = delayChip(run);
    if (held) add("Timing", chipEl(held), ...(held.title ? [held.title] : []));
    if (run.currentStep) add("Step", visitLabel(run, run.currentStep, Math.max(1, visitCount(run, run.currentStep))));
    add("Runs", whereText(run.executor));
    const started = Date.parse(run.startedUtc);
    if (Number.isFinite(started)) add("Started", `${new Date(started).toLocaleString()} · ${elapsedText(run, now)}`);
    this.info.appendChild(grid);
  }

  private paintGates(run: AutomationRunDto): void {
    this.gates.textContent = "";
    for (const g of openGates(run)) {
      const box = el("div", "chappa-auto-gate");
      box.dataset.gate = g.id;
      box.append(el("div", "chappa-auto-gate-ask", visibleText(g.ask)));
      const meta = el("div", "chappa-dt-sub", visitLabel(run, g.step, g.visit) + (g.key ? " · needs the security key" : ""));
      const acts = el("div", "chappa-sv-actions");
      const go = button("Continue", g.key ? "Continue (asks for the security key)" : "Continue the run past this step", () => void this.ask({ kind: "continue", gate: g.id }));
      go.dataset.action = "continue";
      go.disabled = this.busy;
      acts.append(go);
      box.append(meta, acts);
      this.gates.appendChild(box);
    }
  }

  private paintQuarantined(run: AutomationRunDto): void {
    this.quarantined.textContent = "";
    const files = run.quarantined ?? [];
    if (files.length === 0) return;
    const kept = files.filter((f) => f.kept).length;
    const head = kept === files.length ? "Agent files kept in dependencies" : "Agent files moved out of dependencies";
    this.quarantined.appendChild(el("div", "chappa-dt-group-head", head));
    this.quarantined.appendChild(
      el(
        "div",
        "chappa-dt-sub",
        "Installed packages brought these instruction files into the run's folder. Packages do not need them, and an agent there would follow them.",
      ),
    );
    const list = el("ul", "chappa-auto-quarantined-list");
    for (const f of files) list.appendChild(quarantinedRow(f));
    this.quarantined.appendChild(list);
  }

  private paintDrafts(run: AutomationRunDto): void {
    this.drafts.textContent = "";
    const drafts = run.drafts ?? [];
    if (drafts.length === 0) return;
    this.drafts.appendChild(el("div", "chappa-dt-group-head", "Drafts"));
    const deps = this.deps.drafts;
    for (const d of drafts) {
      const box = el("div", "chappa-auto-draft");
      box.dataset.draft = String(d.id);
      box.dataset.status = d.status;
      const top = el("div", "chappa-auto-visit-top");
      top.append(el("span", "chappa-auto-visit-title", draftLabel(d)), chipEl(draftChip(d)));
      if (d.step) top.append(el("span", "chappa-dt-sub", visitLabel(run, d.step, d.visit ?? 1)));
      box.appendChild(top);
      const editing = this.editing && this.editing.id === d.id ? this.editing : null;
      if (editing && draftOpen(d)) {
        const title = document.createElement("input");
        title.className = "chappa-auto-draft-title-edit";
        title.setAttribute("aria-label", "Title");
        title.value = editing.title;
        title.addEventListener("input", () => (editing.title = title.value));
        const text = document.createElement("textarea");
        text.className = "chappa-auto-draft-body-edit";
        text.setAttribute("aria-label", d.kind === "push" ? "Commit message" : "Text");
        text.rows = 6;
        text.value = editing.body;
        text.addEventListener("input", () => (editing.body = text.value));
        const acts = el("div", "chappa-sv-actions");
        const save = button("Save", "Save the edited draft", () => void this.saveEdit(d));
        save.dataset.action = "save";
        save.disabled = this.busy;
        const cancel = button("Cancel", "Leave the draft as it was", () => {
          this.editing = null;
          this.sig = "";
          this.paint();
        });
        cancel.dataset.action = "cancel";
        if (d.kind !== "push") box.append(title);
        box.append(text, acts);
        acts.append(save, cancel);
        this.drafts.appendChild(box);
        continue;
      }
      if (d.title && d.kind !== "push") box.appendChild(el("div", "chappa-auto-draft-title", visibleText(d.title)));
      if (d.body) box.appendChild(el("div", "chappa-dt-mono chappa-auto-draft-body", visibleText(d.body)));
      const comments = Array.isArray(d.payload.comments) ? (d.payload.comments as Record<string, unknown>[]) : [];
      if (comments.length) {
        const list = el("ul", "chappa-auto-findings");
        for (const c of comments) {
          const item = el("li", "chappa-auto-finding");
          item.append(el("span", "chappa-dt-mono", `${visibleText(String(c.path ?? ""))}:${String(c.line ?? "")}`), " ");
          if (c.kind) item.append(el("span", "chappa-dt-sub", `[${visibleText(String(c.kind))}] `));
          item.append(el("span", "", visibleText(String(c.body ?? ""))));
          list.appendChild(item);
        }
        box.appendChild(list);
      }
      if (typeof d.payload.addressTo === "string" && d.payload.addressTo) {
        box.appendChild(el("div", "chappa-dt-sub", `Addressed to @${visibleText(d.payload.addressTo)} when posted`));
      }
      if (d.status === "posted") {
        const what = d.postedRef ? visibleText(d.postedRef) : "";
        box.appendChild(el("div", "chappa-dt-sub chappa-auto-draft-posted", `Posted ${what} ${postedByText(d.postedBy)}`.replace(/\s+/g, " ").trim()));
      }
      if (deps && draftOpen(d)) {
        const acts = el("div", "chappa-sv-actions");
        const add = (id: string, label: string, title: string, go: () => void): void => {
          const b = button(label, title, go);
          b.dataset.action = id;
          b.disabled = this.busy;
          acts.appendChild(b);
        };
        add("post", "Post…", d.kind === "push" ? "Review the change and push it (asks for the security key)" : "Preview exactly what is posted, then post it", () => void this.draftAsk(() => deps.post(run, d)));
        add("edit", "Edit", "Change the text before it is posted", () => {
          this.editing = { id: d.id, title: d.title ?? "", body: d.body };
          this.sig = "";
          this.paint();
        });
        add("discard", "Discard", "Set the draft aside; nothing is posted", () => {
          void this.draftConfirmed(`Discard ${draftLabel(d).toLowerCase()}?\n\nNothing is posted. It is kept 30 days, then deleted.`, "Discard", () => deps.discard(d));
        });
        if (d.step) {
          add("rerun-draft", "Make again", "Discard it and run the step that made it again", () => {
            void this.draftConfirmed(`Discard this draft and run ${stepName(run, d.step ?? "")} again?`, "Make again", () => deps.rerun(d));
          });
        }
        box.appendChild(acts);
      }
      this.drafts.appendChild(box);
    }
  }

  private async saveEdit(d: DraftDto): Promise<void> {
    const deps = this.deps.drafts;
    const editing = this.editing;
    if (!deps || !editing) return;
    const title = d.kind === "push" ? d.title : editing.title.trim() ? editing.title : null;
    await this.draftAsk(async () => {
      await deps.edit(d, title, editing.body);
      this.editing = null;
    });
  }

  private async draftConfirmed(text: string, okLabel: string, go: () => Promise<void>): Promise<void> {
    if (!(await this.deps.confirm(text, okLabel))) return;
    await this.draftAsk(go);
  }

  private async draftAsk(go: () => Promise<void>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.sig = "";
    this.paint();
    try {
      await go();
    } catch {
      // The deps said what went wrong; the page shows the run as it is.
    } finally {
      this.busy = false;
      this.sig = "";
      this.paint();
    }
  }

  private paintActions(run: AutomationRunDto): void {
    this.actions.textContent = "";
    const can = runActions(run);
    const step = run.currentStep;
    const add = (id: string, label: string, title: string, go: () => void): void => {
      const b = button(label, title, go);
      b.dataset.action = id;
      b.disabled = this.busy;
      this.actions.appendChild(b);
    };
    if (can.rerun && step) {
      add("rerun", "Rerun step", `Run ${stepName(run, step)} again`, () => void this.ask({ kind: "rerun", step }));
    }
    if (can.skip && step) {
      add("skip", "Skip step", `Skip ${stepName(run, step)} and route on`, () => {
        void this.askConfirmed(`Skip ${stepName(run, step)}?\n\nThe run moves on as its routing says, without this step's result.`, "Skip", { kind: "skip", step });
      });
    }
    if (can.sendBack) {
      const pick = document.createElement("select");
      pick.className = "chappa-auto-send-back";
      pick.setAttribute("aria-label", "Send back to");
      pick.disabled = this.busy;
      const none = document.createElement("option");
      none.value = "";
      none.textContent = "Send back to…";
      pick.appendChild(none);
      for (const t of sendBackTargets(run)) {
        const o = document.createElement("option");
        o.value = t.id;
        o.textContent = t.label;
        pick.appendChild(o);
      }
      pick.addEventListener("change", () => {
        const to = pick.value;
        pick.value = "";
        if (!to) return;
        void this.askConfirmed(`Send the run back to ${stepName(run, to)}?`, "Send back", { kind: "send-back", step: to });
      });
      this.actions.appendChild(pick);
    }
    const runNow = this.deps.runNow;
    if (runNow && canRunNow(run)) {
      add("run-now", "Run now", "Start this run now, outside its run window; the limits still apply", () => void runNow(run));
    }
    if (can.stop) {
      add("stop", "Stop", "Stop this run (it can be resumed)", () => {
        void this.askConfirmed("Stop this automation run?\n\nIts running step is stopped and no new step starts. It can be resumed by rerunning a step.", "Stop", { kind: "stop" });
      });
    }
  }

  private paintTimeline(run: AutomationRunDto, now: number): void {
    this.timeline.textContent = "";
    const entries = visitTimeline(run, now);
    if (entries.length === 0) {
      this.timeline.appendChild(el("li", "chappa-dt-empty", "No step has run yet."));
      return;
    }
    for (const v of entries) {
      const li = el("li", "chappa-auto-visit");
      li.dataset.visit = v.id;
      const top = el("div", "chappa-auto-visit-top");
      top.append(el("span", "chappa-auto-visit-title", v.title), chipEl(v.chip));
      if (v.when) top.append(el("span", "chappa-dt-sub", v.when));
      li.appendChild(top);
      const lines = el("div", "chappa-auto-visit-lines");
      if (v.agentTool) lines.append(el("div", "chappa-dt-mono", `agent tool ${v.agentTool}`));
      if (v.values.length) lines.append(el("div", "chappa-dt-mono chappa-auto-values", v.values.map((x) => `${x.name} = ${x.value}`).join(" · ")));
      if (v.result !== null) lines.append(el("div", "chappa-dt-mono", `result ${v.result}`));
      if (v.routed) lines.append(el("div", "chappa-dt-sub chappa-auto-routed", v.routed));
      if (v.usage) lines.append(el("div", "chappa-dt-mono chappa-auto-usage", v.usage));
      if (v.error) lines.append(el("div", "chappa-sv-error", v.error));
      if (v.findings.length) {
        const list = el("ul", "chappa-auto-findings");
        for (const f of v.findings) {
          const item = el("li", "chappa-auto-finding");
          item.append(chipEl(f.chip), " ", el("span", "", f.text));
          if (f.where) item.append(" ", el("span", "chappa-dt-mono", f.where));
          list.appendChild(item);
        }
        lines.appendChild(list);
      }
      li.appendChild(lines);
      const recordId = v.recordId;
      if (recordId) {
        const open = button("Agent record", "Open the record of the agent this visit launched", () => this.deps.openRecord(recordId));
        open.dataset.record = recordId;
        li.appendChild(open);
      }
      this.timeline.appendChild(li);
    }
  }

  private async askConfirmed(text: string, okLabel: string, action: RunActionDto): Promise<void> {
    if (!(await this.deps.confirm(text, okLabel))) return;
    await this.ask(action);
  }

  private async ask(action: RunActionDto): Promise<void> {
    const run = this.run;
    if (!run || this.busy) return;
    this.busy = true;
    this.sig = "";
    this.paint();
    try {
      await this.deps.act(run, action);
    } catch {
      // The deps said what went wrong; the page shows the run as it is.
    } finally {
      this.busy = false;
      this.sig = "";
      this.paint();
    }
  }
}

function titleOf(run: AutomationRunDto): string {
  return `${visibleText(run.automationLabel || run.automationId)}: ${visibleText(run.item.title || run.item.key)}`;
}

function stepName(run: AutomationRunDto, step: string): string {
  return visitLabel(run, step, 1);
}
