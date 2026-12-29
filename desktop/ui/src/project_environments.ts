// A project's environments, in its settings: what each one is (kind,
// commands, ports, the credentials it needs by name), whether it is still
// right (fresh, stale and why, being verified, waiting for you), its last
// verify, the automation runs using it now, and any proposed update waiting
// for confirmation. Verify, "Still right" and a proposed update's
// Apply/Set aside act here; nothing proposed is written until Apply.
//
// The personal overlay (a file in the app's config that adds or replaces
// environments for this project, never loosening what the file says) is
// shown with what it would run, and trusted here with the security key.
//
// Everything is plain text (textContent): descriptions, commands, verify
// output and proposals come from project files and hooks.

import * as ipc from "./ipc";
import type { NeedsYouSection } from "./sources/needs_you";
import { visibleText } from "./visible";

/** What the section calls; the app passes the ipc functions, tests stand-ins. */
export interface EnvironmentsApi {
  load: (id: number) => Promise<ipc.EnvironmentsDto>;
  verify: (id: number, name: string) => Promise<void>;
  markVerified: (id: number, name: string) => Promise<void>;
  draft: (draftId: number, apply: boolean) => Promise<void>;
  trustOverlay: (id: number, hash: string) => Promise<void>;
  /** Show a failure to the person. */
  say?: (text: string) => void;
}

export const IPC_ENVIRONMENTS_API: EnvironmentsApi = {
  load: ipc.projectEnvironments,
  verify: ipc.projectEnvironmentVerify,
  markVerified: ipc.projectEnvironmentMarkVerified,
  draft: ipc.projectEnvironmentDraft,
  trustOverlay: ipc.projectEnvironmentTrustOverlay,
};

const SECTION_CSS = "padding:16px 0 8px;";
const LABEL_CSS =
  "font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);letter-spacing:.06em;padding-bottom:6px;";
const CARD_CSS =
  "border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-lg);background:var(--ui-bg-sunken);padding:8px 12px;margin-bottom:8px;";
const NAME_CSS = "font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";
const LINE_CSS = "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text-muted);padding:2px 0;overflow-wrap:anywhere;";
const NOTE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);padding:4px 0;";
const PRE_CSS =
  "margin:4px 0;padding:6px 8px;max-height:160px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;" +
  "font:var(--ui-size-caption) var(--ui-font-mono);background:var(--ui-bg);border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-sm);";
const BTN_CSS =
  "border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);" +
  "font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;padding:3px 8px;margin-right:6px;";
const CHIP_CSS =
  "margin-left:8px;font:var(--ui-size-micro) var(--ui-font-mono);letter-spacing:.05em;border-radius:var(--ui-radius-sm);padding:1px 6px;border:1px solid var(--ui-border-subtle);";

const STATUS_TEXT: Record<ipc.EnvironmentDto["status"], string> = {
  fresh: "verified",
  stale: "stale",
  "needs-you": "needs you",
  verifying: "verifying",
};

const STATUS_COLOR: Record<ipc.EnvironmentDto["status"], string> = {
  fresh: "var(--ui-ok)",
  stale: "var(--ui-warn, var(--ui-text-muted))",
  "needs-you": "var(--ui-danger)",
  verifying: "var(--ui-text-muted)",
};

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

/** The environments section of a project's settings. */
export class EnvironmentsSection {
  readonly element: HTMLDivElement;
  private readonly body: HTMLDivElement;
  private readonly api: EnvironmentsApi;
  private id = -1;
  /** Bumped per load: an older answer never paints over a newer one. */
  private generation = 0;
  private last: ipc.EnvironmentsDto | null = null;

  constructor(api: EnvironmentsApi) {
    this.api = api;
    this.element = el("div", SECTION_CSS);
    this.element.className = "chappa-environments";
    this.element.append(el("div", LABEL_CSS, "ENVIRONMENTS"));
    this.body = el("div", "");
    this.element.append(this.body);
  }

  /** Show project `id`'s environments. */
  show(id: number): Promise<void> {
    this.id = id;
    this.last = null;
    this.body.replaceChildren(el("div", NOTE_CSS, "Reading…"));
    return this.reload();
  }

  /** Read again (the app calls this when environments changed). */
  async reload(): Promise<void> {
    if (this.id < 0) return;
    const gen = ++this.generation;
    const id = this.id;
    try {
      const dto = await this.api.load(id);
      if (gen !== this.generation || id !== this.id) return;
      this.last = dto;
      this.paint(dto);
    } catch (err) {
      if (gen !== this.generation) return;
      this.body.replaceChildren(el("div", NOTE_CSS, `The environments could not be read: ${String(err)}`));
    }
  }

  /** What is shown now (tests). */
  get data(): ipc.EnvironmentsDto | null {
    return this.last;
  }

  private act(run: () => Promise<void>): void {
    run()
      .catch((err) => this.api.say?.(String(err)))
      .finally(() => void this.reload());
  }

  private button(label: string, action: string, run: () => Promise<void>): HTMLButtonElement {
    const b = el("button", BTN_CSS, label);
    b.type = "button";
    b.dataset.action = action;
    b.addEventListener("click", () => this.act(run));
    return b;
  }

  private paint(dto: ipc.EnvironmentsDto): void {
    const out: HTMLElement[] = [];
    if (dto.problem) out.push(el("div", NOTE_CSS, visibleText(dto.problem)));
    if (!dto.problem && !dto.environments.length) {
      out.push(
        el(
          "div",
          NOTE_CSS,
          "This project describes no environments. Add an environments: section to its chappa.yml to say where its work runs and how to check it still does.",
        ),
      );
    }
    if (dto.untrusted) out.push(el("div", NOTE_CSS, `Nothing here runs: ${visibleText(dto.untrusted)}`));
    else if (dto.hooksRefusal) out.push(el("div", NOTE_CSS, `The hooks of this file do not run: ${visibleText(dto.hooksRefusal)}`));
    for (const env of dto.environments) out.push(this.card(dto, env));
    out.push(this.overlay(dto));
    this.body.replaceChildren(...out);
  }

  private card(dto: ipc.EnvironmentsDto, env: ipc.EnvironmentDto): HTMLElement {
    const card = el("div", CARD_CSS);
    card.dataset.environment = env.name;
    card.dataset.status = env.status;
    const head = el("div", "display:flex;align-items:center;flex-wrap:wrap;");
    head.append(el("span", NAME_CSS, visibleText(env.name)));
    head.append(el("span", CHIP_CSS, env.kind));
    if (env.origin === "overlay") head.append(el("span", CHIP_CSS, "personal"));
    const status = el("span", `${CHIP_CSS}color:${STATUS_COLOR[env.status]};`, STATUS_TEXT[env.status]);
    status.dataset.role = "status";
    head.append(status);
    card.append(head);
    if (env.description) card.append(el("div", NOTE_CSS, visibleText(env.description)));
    for (const c of env.commands) card.append(el("div", LINE_CSS, `${c.field}: ${visibleText(c.line)}`));
    if (env.ports.length) card.append(el("div", LINE_CSS, `ports: ${env.ports.join(", ")}`));
    const facts: string[] = [];
    if (env.exclusive) facts.push("one automation run at a time");
    if (env.useGate === "person") facts.push("asks you before a run first uses it");
    if (env.staleAfter) facts.push(`verified again after ${env.staleAfter}`);
    if (facts.length) card.append(el("div", NOTE_CSS, facts.join(" · ")));
    for (const n of env.needs) {
      const line = el("div", LINE_CSS, `credential: ${visibleText(n.name)}${n.problem ? ` (${visibleText(n.problem)})` : ""}`);
      line.dataset.credential = n.name;
      card.append(line);
    }
    if (env.verify) card.append(el("div", LINE_CSS, `verify${env.verify.when === "before-use" ? " (before each use)" : ""}: ${visibleText(env.verify.line)}${env.verify.agent ? " (shown, not run by the app)" : ""}`));
    if (env.draft) card.append(el("div", LINE_CSS, `draft: ${visibleText(env.draft.line)}${env.draft.agent ? " (shown, not run by the app)" : ""}`));
    if (env.derivedFrom.length) card.append(el("div", LINE_CSS, `derived from: ${env.derivedFrom.map((t) => visibleText(t)).join(", ")}`));
    if (env.reasons.length) card.append(el("div", NOTE_CSS, `Stale: ${env.reasons.map((t) => visibleText(t)).join("; ")}`));
    for (const why of env.needsYou) card.append(el("div", `${NOTE_CSS}color:var(--ui-danger);`, `Needs you: ${visibleText(why)}`));
    if (env.verifiedUtc) card.append(el("div", NOTE_CSS, `Last renewed ${env.verifiedUtc}${env.renewedBy === "person" ? " by you" : ""}`));
    if (env.heldBy.length) card.append(el("div", NOTE_CSS, `In use by the automation run ${env.heldBy.join(", ")}`));
    if (env.lastVerify) {
      card.append(el("div", NOTE_CSS, `Last verify ${env.lastVerify.ok ? "passed" : "failed"} at ${env.lastVerify.atUtc}`));
      if (env.lastVerify.output.trim()) {
        const pre = el("pre", PRE_CSS, env.lastVerify.output);
        pre.dataset.role = "verify-output";
        card.append(pre);
      }
    }
    for (const d of env.drafts) card.append(this.draftBox(d));
    const actions = el("div", "padding-top:6px;");
    const runnable = !!env.verify && !env.verify.agent;
    if (runnable && !env.verifying && !dto.untrusted) {
      actions.append(this.button("Verify now", "verify", () => this.api.verify(dto.projectId, env.name)));
    }
    if (env.status !== "fresh" && !env.verifying) {
      actions.append(this.button("Still right", "mark-verified", () => this.api.markVerified(dto.projectId, env.name)));
    }
    if (actions.childElementCount) card.append(actions);
    return card;
  }

  private draftBox(d: ipc.EnvDraftDto): HTMLElement {
    const box = el("div", "padding-top:6px;");
    box.dataset.draft = String(d.id);
    box.append(el("div", NOTE_CSS, `${visibleText(d.title)} (proposed ${d.createdUtc}${d.current ? "" : "; the environment changed since, so it cannot be applied"})`));
    box.append(el("pre", PRE_CSS, d.body));
    if (d.current) box.append(this.button("Apply", "apply", () => this.api.draft(d.id, true)));
    box.append(this.button("Set aside", "discard", () => this.api.draft(d.id, false)));
    return box;
  }

  private overlay(dto: ipc.EnvironmentsDto): HTMLElement {
    const o = dto.overlay;
    const box = el("div", "padding-top:8px;");
    box.dataset.role = "overlay";
    if (!o.exists) {
      box.append(el("div", NOTE_CSS, `Personal overlay: none. A file at ${o.path} can add or replace environments for this project on this machine only; it never loosens what the project file says.`));
      return box;
    }
    box.append(el("div", NOTE_CSS, `Personal overlay: ${o.path}${o.trusted ? " (trusted)" : ""}`));
    if (o.problem) box.append(el("div", `${NOTE_CSS}color:var(--ui-danger);`, visibleText(o.problem)));
    for (const line of o.lines) box.append(el("div", LINE_CSS, visibleText(line)));
    if (!o.trusted && o.hash && !o.problem && !dto.untrusted) {
      const hash = o.hash;
      box.append(this.button("Trust overlay", "trust-overlay", () => this.api.trustOverlay(dto.projectId, hash)));
    }
    return box;
  }
}

/** One environment that waits for the person, for Needs you. */
export interface ProjectEnvironmentRow {
  waiting: ipc.EnvWaitingDto;
  /** Opens the project's settings at its environments. */
  open: () => void;
}

export function projectEnvironmentsSection(rows: readonly ProjectEnvironmentRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "project-environments",
    title: "Project environments",
    rows: rows.map(({ waiting: w, open }) => ({
      id: `project-env:${w.projectId}|${w.environment ?? ""}`,
      kind: "projectEnvironment" as const,
      title: w.environment ? `${visibleText(w.project)} · ${visibleText(w.environment)}` : visibleText(w.project),
      detail: visibleText(w.why),
      badge: w.draftId !== null ? { text: "update proposed", tone: "warn" as const } : { text: "needs you", tone: "bad" as const },
      tone: w.draftId !== null ? ("warn" as const) : ("bad" as const),
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      local: { label: "Open", run: open },
    })),
  };
}
