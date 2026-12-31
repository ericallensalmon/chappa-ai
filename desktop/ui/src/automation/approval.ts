// The approval screen for an automation: its diagram, a readable diff
// against the version approved before, and Approve with the security key.
//
// Everything on the screen comes from one string of bytes the app sends
// with its hash: the diagram draws those bytes, the diff is taken over
// those bytes, and Approve names that hash, which the app checks against
// the store as it is when the key is asked (and again after). The screen
// checks the hash itself first: bytes that do not match it are drawn as
// nothing and get no Approve action, and neither does a definition the
// diagram cannot draw whole.
//
// The body draws in the fixed security palette: it is a question about what
// may run on this computer, and no theme may calm it down. Text from the
// definition or from an agent is shown with invisible characters made
// visible.
//
// It is a drill-in page: one way out, the back arrow at the top left (or
// Escape).

import * as ipc from "../ipc";
import { isBackKey, mountPageHeader, type PageHeader } from "../page_header";
import { SECURE_BROKER, SECURE_GATE, SECURE_PROPOSAL, SECURE_TRUST } from "../security_palette";
import { visibleText } from "../visible";
import { lcsPairs } from "./change_review";
import { AutomationDiagram } from "./diagram_view";
import { postureSlot, tauriPosture, type PostureApi } from "../agent_posture";
import type { Step } from "./definition";
import { sha256Hex } from "./sha256";

/** The tag the app's document hash is taken under. */
export const APPROVAL_DOMAIN = "chappa automation approval v1";
/** The tag automatic posting's document hash is taken under. */
export const AUTO_POST_DOMAIN = "chappa automation auto-post v1";
/** Lines of a document beyond which the diff shows both versions whole. */
export const DIFF_LINES_MAX = 4000;

/** sha256 of the domain, a NUL and `bytes` (UTF-8), as the app takes it. */
export function documentHash(bytes: string, tag: string = APPROVAL_DOMAIN): string {
  const enc = new TextEncoder();
  const domain = enc.encode(tag);
  const body = enc.encode(bytes);
  const all = new Uint8Array(domain.length + 1 + body.length);
  all.set(domain);
  all.set(body, domain.length + 1);
  return sha256Hex(all);
}

/** Why `doc` must not be drawn or approved, or null when its bytes are the
 *  ones its hash names. */
export function hashProblem(doc: ipc.AutomationShownDto, tag: string = APPROVAL_DOMAIN): string | null {
  if (typeof doc.bytes !== "string" || typeof doc.hash !== "string") return "the app sent no document";
  return documentHash(doc.bytes, tag) === doc.hash ? null : "the definition the app sent does not match its hash";
}

function scalar(v: unknown): string {
  return JSON.stringify(v) ?? "null";
}

function linesOf(v: unknown, indent: string, lead: string, out: string[]): void {
  if (typeof v === "string" && v.includes("\n")) {
    out.push(`${lead}|`);
    for (const l of v.split("\n")) out.push(`${indent}${l}`);
    return;
  }
  if (Array.isArray(v)) {
    if (v.length === 0) {
      out.push(`${lead}[]`);
      return;
    }
    if (lead.trim() !== "") out.push(lead.trimEnd());
    for (const item of v) linesOf(item, `${indent}  `, `${indent}- `, out);
    return;
  }
  if (v !== null && typeof v === "object") {
    const keys = Object.keys(v as Record<string, unknown>).sort();
    if (keys.length === 0) {
      out.push(`${lead}{}`);
      return;
    }
    if (lead.trim() !== "") out.push(lead.trimEnd());
    for (const k of keys) linesOf((v as Record<string, unknown>)[k], `${indent}  `, `${indent}${k}: `, out);
    return;
  }
  out.push(`${lead}${scalar(v)}`);
}

/** The document as lines a person reads: one key per line, nesting
 *  indented, text with line breaks one line per line. */
export function documentLines(bytes: string): string[] {
  let v: unknown;
  try {
    v = JSON.parse(bytes);
  } catch {
    return bytes.split("\n");
  }
  const out: string[] = [];
  linesOf(v, "", "", out);
  return out;
}

export type DiffMark = "same" | "added" | "removed";
export interface DiffLine {
  mark: DiffMark;
  text: string;
}

/** The lines of `after` against `before` (null: everything is new). */
export function readableDiff(before: string | null, after: string): DiffLine[] {
  const b = before === null ? [] : documentLines(before);
  const a = documentLines(after);
  if (b.length > DIFF_LINES_MAX || a.length > DIFF_LINES_MAX) {
    return [...b.map((text) => ({ mark: "removed" as const, text })), ...a.map((text) => ({ mark: "added" as const, text }))];
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  for (const [pi, pj] of [...lcsPairs(b, a), [b.length, a.length] as [number, number]]) {
    while (i < pi) out.push({ mark: "removed", text: b[i++] });
    while (j < pj) out.push({ mark: "added", text: a[j++] });
    if (pi < b.length) out.push({ mark: "same", text: a[pj] });
    i = pi + 1;
    j = pj + 1;
  }
  return out;
}

/** What the screen offers, from what the app sent: decided before anything
 *  is drawn. */
export interface Verdict {
  /** The bytes and hashes hold: the diagram and the diff may be drawn. */
  drawable: boolean;
  /** Approve is shown (it may still be disabled). */
  offerApprove: boolean;
  /** Why it cannot be approved now; empty when it can. */
  blocking: string[];
}

export function verdictFor(r: ipc.AutomationReviewDto, diagramProblems: readonly string[]): Verdict {
  const bad = hashProblem(r.shown) ?? (r.previous ? hashProblem(r.previous) : null);
  if (bad) return { drawable: false, offerApprove: false, blocking: [bad] };
  const blocking = [...r.problems, ...diagramProblems.map((p) => `the diagram cannot show it whole: ${p}`)];
  return { drawable: true, offerApprove: !r.approved, blocking };
}

/** The app's automation commands; tests pass a fake. */
export interface AutomationApprovalApi {
  review(id: string): Promise<ipc.AutomationReviewDto>;
  approve(id: string, hash: string): Promise<void>;
  proposal(id: string): Promise<ipc.AutomationReviewDto>;
  approveProposal(id: string, hash: string): Promise<void>;
  decline(id: string, note: string): Promise<void>;
  mapRole(role: string, tool: number | null): Promise<void>;
  /** Automatic posting of a stored automation; absent: not offered. */
  autoPost?(id: string): Promise<ipc.AutomationAutoPostDto>;
  /** Turn it on for exactly the document `hash` names (asks for the key). */
  autoPostOn?(id: string, hash: string): Promise<void>;
  autoPostOff?(id: string): Promise<void>;
}

export const tauriAutomationApproval: AutomationApprovalApi = {
  review: ipc.automationReview,
  approve: ipc.automationApprove,
  proposal: ipc.automationProposalOpen,
  approveProposal: ipc.automationProposalApprove,
  decline: ipc.automationProposalDecline,
  mapRole: ipc.automationMapRole,
  autoPost: ipc.automationAutoPost,
  autoPostOn: ipc.automationAutoPostOn,
  autoPostOff: ipc.automationAutoPostOff,
};

/** What the page shows: a stored automation, or an agent's proposal. */
export type ApprovalTarget = { kind: "stored"; id: string } | { kind: "proposal"; id: string };

export interface AutomationApprovalPageOptions {
  api?: AutomationApprovalApi;
  /** The arrow (or Escape) was used, or the proposal was settled. */
  onClose(): void;
  /** What happened, for a toast. */
  onDone?(text: string): void;
  /** Each mapped role's setup card; tests pass a fake. */
  posture?: PostureApi;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function button(text: string, role: string, onClick: () => void, primary = false): HTMLButtonElement {
  const b = el("button", primary ? SECURE_GATE.ok : SECURE_GATE.button, text);
  b.type = "button";
  b.dataset.role = role;
  b.addEventListener("click", onClick);
  return b;
}

const DIAGRAM_BOX = "height:420px;min-height:260px;margin:0 0 12px;display:flex;flex-direction:column;";

/** The page. Built once and kept; each `open` shows one automation. */
export class AutomationApprovalPage {
  readonly host: HTMLDivElement;
  private readonly api: AutomationApprovalApi;
  private readonly posture: PostureApi;
  private readonly opts: AutomationApprovalPageOptions;
  private readonly header: PageHeader;
  private readonly body: HTMLDivElement;
  private target: ApprovalTarget | null = null;
  private review: ipc.AutomationReviewDto | null = null;
  private diagram: AutomationDiagram | null = null;
  private busy = false;
  private note = "";
  private status: HTMLDivElement | null = null;
  /** Automatic posting of the stored automation shown, once read. */
  private autoPost: ipc.AutomationAutoPostDto | null = null;
  private readonly autoBox: HTMLDivElement;

  constructor(opts: AutomationApprovalPageOptions) {
    this.opts = opts;
    this.api = opts.api ?? tauriAutomationApproval;
    this.posture = opts.posture ?? tauriPosture;
    this.host = el("div", SECURE_PROPOSAL.page);
    this.host.className = "chappa-automation-approval-page";
    this.host.style.display = "none";
    this.host.tabIndex = -1;
    this.host.setAttribute("role", "region");
    this.host.setAttribute("aria-label", "Approve an automation");
    this.host.addEventListener("keydown", (e) => {
      if (isBackKey(e) && !(e.target instanceof HTMLTextAreaElement) && !(e.target instanceof HTMLSelectElement)) {
        e.preventDefault();
        this.back();
      }
    });
    const header = el("div", SECURE_PROPOSAL.header);
    this.header = mountPageHeader(header, {
      title: "Approve automation",
      backTo: "the workspace",
      onBack: () => this.back(),
    });
    this.header.title.style.cssText = SECURE_PROPOSAL.pageTitle;
    this.header.arrow.style.cssText = SECURE_PROPOSAL.arrow;
    this.body = el("div", SECURE_PROPOSAL.body);
    this.body.dataset.role = "body";
    this.autoBox = el("div", "");
    this.autoBox.dataset.role = "auto-post";
    this.host.append(header, this.body);
  }

  isOpen(): boolean {
    return this.host.style.display !== "none";
  }

  /** What is shown now (for tests and the window). */
  get shown(): ipc.AutomationReviewDto | null {
    return this.review;
  }

  /** The diagram drawn now (for tests). */
  get diagramView(): AutomationDiagram | null {
    return this.diagram;
  }

  /** Show `target`; `backTo` names what the arrow returns to. */
  async open(target: ApprovalTarget, backTo: string): Promise<void> {
    this.target = target;
    this.note = "";
    this.review = null;
    this.autoPost = null;
    this.autoBox.replaceChildren();
    this.header.setTitle(target.kind === "proposal" ? "Proposed automation" : "Approve automation");
    this.header.setBackTo(backTo);
    this.host.style.display = "flex";
    this.host.focus({ preventScroll: true });
    await this.load();
  }

  back(): void {
    if (!this.isOpen()) return;
    this.host.style.display = "none";
    this.target = null;
    this.review = null;
    this.opts.onClose();
  }

  /** What waits for approval changed: the one shown may have moved on. */
  async refresh(): Promise<void> {
    if (this.isOpen() && !this.busy) await this.load();
  }

  private async load(): Promise<void> {
    const t = this.target;
    if (t === null) return;
    try {
      const r = t.kind === "proposal" ? await this.api.proposal(t.id) : await this.api.review(t.id);
      if (this.target === t) this.show(r);
      if (this.target === t) await this.loadAutoPost(t, r);
    } catch (err) {
      if (this.target !== t) return;
      this.review = null;
      const s = el("div", SECURE_BROKER.error, String(err));
      s.dataset.role = "error";
      this.body.replaceChildren(s);
    }
  }

  /** Draw `r`. Exposed for the window's tests; `load` is the usual way. */
  show(r: ipc.AutomationReviewDto): void {
    if (this.review && this.review.shown.hash === r.shown.hash && this.review.shown.bytes === r.shown.bytes && sameMeta(this.review, r)) {
      this.say("");
      return;
    }
    this.review = r;
    const parts: HTMLElement[] = [];
    const title = el("div", SECURE_TRUST.summary, `${visibleText(r.label ?? r.id)} (${visibleText(r.id)})`);
    title.dataset.role = "title";
    parts.push(title);
    if (r.proposal) parts.push(this.proposalInfo(r.proposal));

    // Decided on the bytes and hashes alone, before anything is drawn.
    const pre = verdictFor(r, []);
    if (!pre.drawable) {
      const box = el("div", SECURE_BROKER.error, `Nothing here can be approved: ${pre.blocking.join("; ")}. Close this page and open it again.`);
      box.dataset.role = "hash-problem";
      box.setAttribute("role", "alert");
      parts.push(box);
      this.diagram = null;
      this.body.replaceChildren(...parts);
      return;
    }

    const diagram = new AutomationDiagram({ stepExtra: (step) => this.stepPosture(r, step) });
    this.diagram = diagram;
    const frame = el("div", DIAGRAM_BOX);
    frame.dataset.role = "diagram";
    frame.appendChild(diagram.element);
    parts.push(frame);
    const diagramProblems = diagram.show(
      r.previous
        ? { mode: "change", bytes: r.shown.bytes, id: r.id, before: r.previous.bytes }
        : { mode: "definition", bytes: r.shown.bytes, id: r.id },
    );
    const verdict = verdictFor(r, diagramProblems);

    if (verdict.blocking.length > 0) {
      const box = el("div", SECURE_BROKER.error);
      box.dataset.role = "problems";
      box.setAttribute("role", "alert");
      box.appendChild(el("div", SECURE_TRUST.summaryTier, "This cannot be approved as it is"));
      for (const p of verdict.blocking) box.appendChild(el("div", SECURE_TRUST.detail, visibleText(p)));
      parts.push(box);
    }
    if (r.warnings.length > 0) {
      const box = el("div", SECURE_BROKER.warning);
      box.dataset.role = "warnings";
      for (const w of r.warnings) box.appendChild(el("div", SECURE_TRUST.detail, visibleText(w)));
      parts.push(box);
    }
    if (r.roles.length > 0) parts.push(this.roles(r));
    parts.push(this.diff(r));
    parts.push(...this.actions(r, verdict));
    parts.push(this.autoBox);
    const at = this.body.scrollTop;
    this.body.replaceChildren(...parts);
    this.body.scrollTop = at;
  }

  private proposalInfo(p: NonNullable<ipc.AutomationReviewDto["proposal"]>): HTMLElement {
    const box = el("div", "");
    box.dataset.role = "proposal";
    box.append(el("div", SECURE_BROKER.agentLabel, `${visibleText(p.agent)} proposes this (its own words, not checked):`));
    const text = el("div", SECURE_BROKER.agentText, p.reason ? visibleText(p.reason) : "(no reason given)");
    text.dataset.role = "reason";
    box.appendChild(text);
    if (p.replacesUnapproved) {
      const w = el("div", SECURE_BROKER.warning, "Approving replaces the stored definition of this automation, which has changes you have not approved.");
      w.dataset.role = "replaces";
      box.appendChild(w);
    }
    return box;
  }

  private roles(r: ipc.AutomationReviewDto): HTMLElement {
    const box = el("div", SECURE_TRUST.changeRows);
    box.dataset.role = "roles";
    for (const role of r.roles) {
      box.appendChild(el("div", SECURE_TRUST.changeName, `Role ${visibleText(role.role)}`));
      const select = el("select", SECURE_GATE.button);
      select.dataset.role = "role";
      select.dataset.name = role.role;
      select.setAttribute("aria-label", `Agent tool for the role ${role.role}`);
      const none = el("option", "", "(not mapped)");
      none.value = "";
      select.appendChild(none);
      for (const t of r.toolChoices) {
        const o = el("option", "", visibleText(t.name));
        o.value = String(t.id);
        select.appendChild(o);
      }
      select.value = role.tool === null ? "" : String(role.tool);
      select.addEventListener("change", () => {
        const v = select.value === "" ? null : Number(select.value);
        void this.change(() => this.api.mapRole(role.role, v));
      });
      const cell = el("div", SECURE_TRUST.changeValue);
      cell.appendChild(select);
      box.appendChild(cell);
      if (role.tool !== null) {
        const card = postureSlot(this.posture, role.tool, { secure: true });
        card.style.gridColumn = "1 / -1";
        card.dataset.name = role.role;
        box.appendChild(card);
      }
    }
    return box;
  }

  /** An agent step's setup card in the diagram's side panel: the card of
   *  the tool its role is mapped to, or why there is none. */
  private stepPosture(r: ipc.AutomationReviewDto, step: Step): HTMLElement | null {
    const role = step.fields.role;
    if (typeof role !== "string" || role === "") return null;
    const tool = r.roles.find((x) => x.role === role)?.tool ?? null;
    if (tool === null) {
      const none = el("div", "margin:6px 0;color:var(--ui-warn);", `The role ${visibleText(role)} runs no agent tool yet, so what this step could do if hijacked is unknown.`);
      none.dataset.role = "posture";
      return none;
    }
    return postureSlot(this.posture, tool);
  }

  private diff(r: ipc.AutomationReviewDto): HTMLElement {
    const box = el("div", "");
    box.dataset.role = "diff";
    const head = r.previous ? "What changed since you approved it" : "Everything this approval covers";
    box.appendChild(el("div", SECURE_TRUST.summaryTier, head));
    const list = el("div", `${SECURE_TRUST.textBlock}max-height:360px;`);
    for (const line of readableDiff(r.previous?.bytes ?? null, r.shown.bytes)) {
      const css = line.mark === "added" ? SECURE_TRUST.added : line.mark === "removed" ? SECURE_TRUST.removed : SECURE_TRUST.code;
      const sign = line.mark === "added" ? "+ " : line.mark === "removed" ? "- " : "  ";
      const row = el("div", `${css}white-space:pre-wrap;`, `${sign}${visibleText(line.text)}`);
      row.dataset.mark = line.mark;
      list.appendChild(row);
    }
    box.appendChild(list);
    return box;
  }

  private actions(r: ipc.AutomationReviewDto, v: Verdict): HTMLElement[] {
    const out: HTMLElement[] = [];
    const row = el("div", SECURE_PROPOSAL.actions);
    if (r.proposal) {
      const note = el("textarea", SECURE_PROPOSAL.note);
      note.dataset.role = "note";
      note.placeholder = "A note to the agent (optional, sent with Decline)";
      note.setAttribute("aria-label", "Note to the agent");
      note.value = this.note;
      note.addEventListener("input", () => {
        this.note = note.value;
      });
      out.push(note);
    }
    if (v.offerApprove) {
      const approve = button("Approve with security key", "approve", () => void this.approve(), true);
      approve.disabled = v.blocking.length > 0;
      row.appendChild(approve);
    } else if (r.approved) {
      row.appendChild(el("div", SECURE_TRUST.muted, "This is the approved version."));
    }
    if (r.proposal) row.appendChild(button("Decline", "decline", () => void this.decline()));
    out.push(row);
    out.push(
      el(
        "div",
        SECURE_BROKER.hint,
        "Approving asks for your security key for exactly what this page shows: the definition, the agent tool each role runs and the commands it runs. Any later change asks again.",
      ),
    );
    this.status = el("div", SECURE_BROKER.error);
    this.status.dataset.role = "status";
    this.status.setAttribute("role", "status");
    out.push(this.status);
    return out;
  }

  private async loadAutoPost(t: ApprovalTarget, r: ipc.AutomationReviewDto): Promise<void> {
    const read = this.api.autoPost;
    if (t.kind !== "stored" || !read) return;
    try {
      const a = await read(t.id);
      if (this.target !== t) return;
      this.autoPost = a;
      this.paintAutoPost(a, r);
    } catch (err) {
      if (this.target !== t) return;
      this.autoPost = null;
      this.autoBox.replaceChildren(el("div", SECURE_BROKER.error, String(err)));
    }
  }

  private paintAutoPost(a: ipc.AutomationAutoPostDto, r: ipc.AutomationReviewDto): void {
    const v = autoPostVerdict(a, r.approved);
    const parts: HTMLElement[] = [el("div", SECURE_TRUST.summaryTier, "Automatic posting")];
    const state = el(
      "div",
      a.on ? SECURE_BROKER.warning : SECURE_TRUST.muted,
      a.on
        ? "On: what this automation's publishing steps draft is posted and pushed without asking, as the automation run, within exactly what is listed below."
        : "Off: every post and push this automation drafts waits for you.",
    );
    state.dataset.role = "auto-post-state";
    parts.push(state);
    if (a.changed && !a.on) {
      const w = el("div", SECURE_BROKER.warning, "It was on for an earlier version of what it covers. Something it binds changed, so everything waits for you until it is turned on again.");
      w.dataset.role = "auto-post-changed";
      parts.push(w);
    }
    if (v.problem && !a.on) {
      const p = el("div", SECURE_TRUST.detail, `It cannot be turned on: ${visibleText(v.problem)}`);
      p.dataset.role = "auto-post-problem";
      parts.push(p);
    }
    if (v.drawable && a.shown) {
      const list = el("div", `${SECURE_TRUST.textBlock}max-height:240px;`);
      list.dataset.role = "auto-post-document";
      for (const line of documentLines(a.shown.bytes)) list.appendChild(el("div", `${SECURE_TRUST.code}white-space:pre-wrap;`, visibleText(line)));
      parts.push(list);
    }
    const row = el("div", SECURE_PROPOSAL.actions);
    if (v.offerOn) row.appendChild(button("Turn on with security key", "auto-post-on", () => void this.autoPostOn(), true));
    if (v.offerOff) row.appendChild(button("Turn off", "auto-post-off", () => void this.autoPostOff()));
    parts.push(row);
    parts.push(
      el(
        "div",
        SECURE_BROKER.hint,
        "Turning it on asks for your security key for exactly this: the forge, the repositories, the branch prefix, the writes allowed and each publishing step as defined. Any change to them asks again. It never merges, and never pushes to the default branch.",
      ),
    );
    this.autoBox.replaceChildren(...parts);
  }

  private async autoPostOn(): Promise<void> {
    const a = this.autoPost;
    const r = this.review;
    const t = this.target;
    const on = this.api.autoPostOn;
    if (!a || !r || !t || t.kind !== "stored" || !on || this.busy) return;
    // Checked again at the moment of turning it on: only these bytes.
    if (!autoPostVerdict(a, r.approved).offerOn || !a.shown) return;
    this.busy = true;
    this.say("");
    try {
      await on(t.id, a.shown.hash);
      this.opts.onDone?.(`Automatic posting is on for ${visibleText(r.label ?? r.id)}`);
    } catch (err) {
      const text = String(err);
      if (!text.includes("cancelled")) this.say(text);
    } finally {
      this.busy = false;
    }
    if (this.target === t) await this.loadAutoPost(t, r);
  }

  private async autoPostOff(): Promise<void> {
    const r = this.review;
    const t = this.target;
    const off = this.api.autoPostOff;
    if (!r || !t || t.kind !== "stored" || !off || this.busy) return;
    this.busy = true;
    try {
      await off(t.id);
      this.opts.onDone?.(`Automatic posting is off for ${visibleText(r.label ?? r.id)}`);
    } catch (err) {
      this.say(String(err));
    } finally {
      this.busy = false;
    }
    if (this.target === t) await this.loadAutoPost(t, r);
  }

  private say(text: string): void {
    if (this.status) this.status.textContent = text;
  }

  private async change(run: () => Promise<void>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    try {
      await run();
    } catch (err) {
      this.say(String(err));
      return;
    } finally {
      this.busy = false;
    }
    await this.load();
  }

  private async approve(): Promise<void> {
    const r = this.review;
    const t = this.target;
    if (!r || !t || this.busy) return;
    // Checked again at the moment of approving: only these bytes, as drawn.
    if (!verdictFor(r, this.diagram?.problems ?? ["not drawn"]).offerApprove) return;
    this.busy = true;
    this.say("");
    try {
      if (t.kind === "proposal") await this.api.approveProposal(t.id, r.shown.hash);
      else await this.api.approve(t.id, r.shown.hash);
      this.opts.onDone?.(`Approved ${visibleText(r.label ?? r.id)}`);
      if (this.target === t) {
        if (t.kind === "proposal") this.back();
        else {
          this.busy = false;
          await this.load();
        }
      }
    } catch (err) {
      const text = String(err);
      if (!text.includes("cancelled")) {
        this.say(text);
        if (text.includes("review it again")) this.status?.append(" ", button("Show it again", "reload", () => void this.load()));
      }
    } finally {
      this.busy = false;
    }
  }

  private async decline(): Promise<void> {
    const t = this.target;
    if (!t || t.kind !== "proposal" || this.busy) return;
    this.busy = true;
    try {
      await this.api.decline(t.id, this.note);
      this.opts.onDone?.("Declined the proposed automation");
      if (this.target === t) this.back();
    } catch (err) {
      this.say(String(err));
    } finally {
      this.busy = false;
    }
  }
}

/** What the automatic-posting part offers, from what the app sent. */
export interface AutoPostVerdict {
  /** The document may be drawn and turned on (its bytes are its hash's). */
  drawable: boolean;
  offerOn: boolean;
  offerOff: boolean;
  /** Why it cannot be turned on, when it cannot. */
  problem: string | null;
}

export function autoPostVerdict(a: ipc.AutomationAutoPostDto, approved: boolean): AutoPostVerdict {
  if (a.on) return { drawable: a.shown !== null && hashProblem(a.shown, AUTO_POST_DOMAIN) === null, offerOn: false, offerOff: true, problem: null };
  const offerOff = a.changed;
  if (!a.shown) return { drawable: false, offerOn: false, offerOff, problem: a.problem ?? "there is nothing to turn on" };
  const bad = hashProblem(a.shown, AUTO_POST_DOMAIN);
  if (bad) return { drawable: false, offerOn: false, offerOff, problem: bad };
  if (!approved) return { drawable: true, offerOn: false, offerOff, problem: "approve the automation first" };
  return { drawable: true, offerOn: true, offerOff, problem: null };
}

function sameMeta(a: ipc.AutomationReviewDto, b: ipc.AutomationReviewDto): boolean {
  return (
    JSON.stringify([a.previous, a.approved, a.problems, a.warnings, a.roles, a.toolChoices, a.proposal]) ===
    JSON.stringify([b.previous, b.approved, b.problems, b.warnings, b.roles, b.toolChoices, b.proposal])
  );
}
