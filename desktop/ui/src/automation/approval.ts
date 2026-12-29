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
import { sha256Hex } from "./sha256";

/** The tag the app's document hash is taken under. */
export const APPROVAL_DOMAIN = "chappa automation approval v1";
/** Lines of a document beyond which the diff shows both versions whole. */
export const DIFF_LINES_MAX = 4000;

/** sha256 of the domain, a NUL and `bytes` (UTF-8), as the app takes it. */
export function documentHash(bytes: string): string {
  const enc = new TextEncoder();
  const domain = enc.encode(APPROVAL_DOMAIN);
  const body = enc.encode(bytes);
  const all = new Uint8Array(domain.length + 1 + body.length);
  all.set(domain);
  all.set(body, domain.length + 1);
  return sha256Hex(all);
}

/** Why `doc` must not be drawn or approved, or null when its bytes are the
 *  ones its hash names. */
export function hashProblem(doc: ipc.AutomationShownDto): string | null {
  if (typeof doc.bytes !== "string" || typeof doc.hash !== "string") return "the app sent no document";
  return documentHash(doc.bytes) === doc.hash ? null : "the definition the app sent does not match its hash";
}

function scalar(v: unknown): string {
  return JSON.stringify(v) ?? "null";
}

function linesOf(v: unknown, indent: string, lead: string, out: string[]): void {
  if (typeof v === "string" && v.includes("\n")) {
    out.push(`${lead}|`);
    for (const l of v.split("\n")) out.push(`${indent}  ${l}`);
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
}

export const tauriAutomationApproval: AutomationApprovalApi = {
  review: ipc.automationReview,
  approve: ipc.automationApprove,
  proposal: ipc.automationProposalOpen,
  approveProposal: ipc.automationProposalApprove,
  decline: ipc.automationProposalDecline,
  mapRole: ipc.automationMapRole,
};

/** What the page shows: a stored automation, or an agent's proposal. */
export type ApprovalTarget = { kind: "stored"; id: string } | { kind: "proposal"; id: string };

export interface AutomationApprovalPageOptions {
  api?: AutomationApprovalApi;
  /** The arrow (or Escape) was used, or the proposal was settled. */
  onClose(): void;
  /** What happened, for a toast. */
  onDone?(text: string): void;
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
const DIFF_BOX = "margin:0 0 12px;max-height:360px;overflow:auto;padding:6px 8px;border-radius:6px;";

/** The page. Built once and kept; each `open` shows one automation. */
export class AutomationApprovalPage {
  readonly host: HTMLDivElement;
  private readonly api: AutomationApprovalApi;
  private readonly opts: AutomationApprovalPageOptions;
  private readonly header: PageHeader;
  private readonly body: HTMLDivElement;
  private target: ApprovalTarget | null = null;
  private review: ipc.AutomationReviewDto | null = null;
  private diagram: AutomationDiagram | null = null;
  private busy = false;
  private note = "";
  private status: HTMLDivElement | null = null;

  constructor(opts: AutomationApprovalPageOptions) {
    this.opts = opts;
    this.api = opts.api ?? tauriAutomationApproval;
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
    this.host.append(header, this.body);
  }

  isOpen(): boolean {
    return this.host.style.display !== "none";
  }

  /** What is shown now (for tests and the window). */
  get shown(): ipc.AutomationReviewDto | null {
    return this.review;
  }

  /** Show `target`; `backTo` names what the arrow returns to. */
  async open(target: ApprovalTarget, backTo: string): Promise<void> {
    this.target = target;
    this.note = "";
    this.review = null;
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

    const diagram = new AutomationDiagram();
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
    }
    return box;
  }

  private diff(r: ipc.AutomationReviewDto): HTMLElement {
    const box = el("div", "");
    box.dataset.role = "diff";
    const head = r.previous ? "What changed since you approved it" : "Everything this approval covers";
    box.appendChild(el("div", SECURE_TRUST.summaryTier, head));
    const list = el("div", `${DIFF_BOX}background:rgba(127,127,127,0.08);`);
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

function sameMeta(a: ipc.AutomationReviewDto, b: ipc.AutomationReviewDto): boolean {
  return (
    JSON.stringify([a.previous, a.approved, a.problems, a.warnings, a.roles, a.toolChoices, a.proposal]) ===
    JSON.stringify([b.previous, b.approved, b.problems, b.warnings, b.roles, b.toolChoices, b.proposal])
  );
}
