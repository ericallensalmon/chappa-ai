// The review page for agent tools an agent proposed: everything on one page,
// saved together with the security key.
//
// The app builds the page (what each tool would be, the stored value beside
// each change, the callouts) and gives it a hash; Save names that hash, so
// what is saved is what is drawn here, the person's edits included. The
// callouts come first and are never folded away. A tool can be edited in the
// same form Settings uses, or left out; nothing of a proposal is stored, and
// nothing in it can be started, before Save.
//
// The body draws in the fixed security palette: it is a question about what
// may run on this computer, and no theme may calm it down. Text from the
// agent is shown as text with invisible characters made visible.
//
// It is a drill-in page: one way out, the back arrow at the top left (or
// Escape). Leaving keeps the proposal waiting.

import type { AgentTool } from "./agent_tools";
import * as ipc from "./ipc";
import { isBackKey, mountPageHeader, type PageHeader } from "./page_header";
import { SECURE_BROKER, SECURE_GATE, SECURE_PROPOSAL, SECURE_TRUST } from "./security_palette";
import { visibleText } from "./visible";

/** The app's proposal commands; tests pass a fake. */
export interface ToolProposalsApi {
  open(id: string): Promise<ipc.ToolProposalDto>;
  edit(id: string, index: number, tool: AgentTool): Promise<ipc.ToolProposalDto>;
  include(id: string, index: number, included: boolean): Promise<ipc.ToolProposalDto>;
  save(id: string, hash: string): Promise<ipc.SavedToolDto[]>;
  decline(id: string, note: string): Promise<void>;
}

export const tauriToolProposals: ToolProposalsApi = {
  open: ipc.toolProposalOpen,
  edit: ipc.toolProposalEdit,
  include: ipc.toolProposalInclude,
  save: ipc.toolProposalSave,
  decline: ipc.toolProposalDecline,
};

/** What a tool of the proposal is, in its heading. */
export function itemTitle(item: Pick<ipc.ToolProposalItemDto, "base" | "tool">): string {
  const name = visibleText(item.tool.name);
  if (!item.base) return `New tool: ${name}`;
  const was = visibleText(item.base.name);
  return was === name ? `Change to ${name}` : `Change to ${was}, renamed ${name}`;
}

/** Whether a field of a change differs from what is stored. */
export function fieldChanged(f: ipc.ToolProposalFieldDto): boolean {
  if (f.before === null) return false;
  return f.before.length !== f.value.length || f.before.some((v, i) => v !== f.value[i]);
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

/** A field's values, each on a line of its own, whole. */
function values(list: readonly string[], css: string): HTMLDivElement {
  const box = el("div", SECURE_PROPOSAL.values);
  if (list.length === 0) box.appendChild(el("div", SECURE_TRUST.muted, "(none)"));
  for (const v of list) box.appendChild(el("div", css, v === "" ? "(empty)" : visibleText(v)));
  return box;
}

export interface ToolProposalPageOptions {
  api?: ToolProposalsApi;
  /** Open the agent tool form on `tool`. `save` gets what was entered and
   *  answers why it was refused, or null once it is taken over. */
  edit(tool: AgentTool, save: (next: AgentTool) => Promise<string | null>): void;
  /** The arrow (or Escape) was used, or the proposal was settled. */
  onClose(): void;
  /** What happened, for a toast. */
  onDone?(text: string): void;
  /** Tools were saved: read the registry again. */
  onSaved?(): void;
}

/** The page. Built once and kept; each `open` shows one proposal. */
export class ToolProposalPage {
  readonly host: HTMLDivElement;
  private readonly api: ToolProposalsApi;
  private readonly opts: ToolProposalPageOptions;
  private readonly header: PageHeader;
  private readonly body: HTMLDivElement;
  private id: string | null = null;
  private review: ipc.ToolProposalDto | null = null;
  private busy = false;
  private note = "";
  private status: HTMLDivElement | null = null;

  constructor(opts: ToolProposalPageOptions) {
    this.opts = opts;
    this.api = opts.api ?? tauriToolProposals;
    this.host = el("div", SECURE_PROPOSAL.page);
    this.host.className = "chappa-tool-proposal-page";
    this.host.style.display = "none";
    this.host.tabIndex = -1;
    this.host.setAttribute("role", "region");
    this.host.setAttribute("aria-label", "Review proposed agent tools");
    this.host.addEventListener("keydown", (e) => {
      // Escape in the note stays there (it is text editing).
      if (isBackKey(e) && !(e.target instanceof HTMLTextAreaElement)) {
        e.preventDefault();
        this.back();
      }
    });
    const header = el("div", SECURE_PROPOSAL.header);
    this.header = mountPageHeader(header, {
      title: "Proposed agent tools",
      backTo: "the workspace",
      onBack: () => this.back(),
    });
    // The arrow and the title are the shared ones; their colours are not
    // the theme's here.
    this.header.title.style.cssText = SECURE_PROPOSAL.pageTitle;
    this.header.arrow.style.cssText = SECURE_PROPOSAL.arrow;
    this.body = el("div", SECURE_PROPOSAL.body);
    this.body.dataset.role = "body";
    this.host.append(header, this.body);
  }

  isOpen(): boolean {
    return this.host.style.display !== "none";
  }

  /** Show proposal `id`; `backTo` names what the arrow returns to. */
  async open(id: string, backTo: string): Promise<void> {
    this.id = id;
    this.note = "";
    this.header.setBackTo(backTo);
    this.host.style.display = "flex";
    this.host.focus({ preventScroll: true });
    await this.load();
  }

  /** Leave the page; the proposal keeps waiting. */
  back(): void {
    if (!this.isOpen()) return;
    this.host.style.display = "none";
    this.id = null;
    this.review = null;
    this.opts.onClose();
  }

  /** The waiting proposals changed: the one shown may be gone. */
  async refresh(): Promise<void> {
    if (this.isOpen() && !this.busy) await this.load();
  }

  private async load(): Promise<void> {
    const id = this.id;
    if (id === null) return;
    try {
      const review = await this.api.open(id);
      if (this.id === id) this.show(review);
    } catch (err) {
      if (this.id !== id) return;
      this.review = null;
      const s = el("div", SECURE_BROKER.error, String(err));
      s.dataset.role = "error";
      this.body.replaceChildren(s);
    }
  }

  private show(r: ipc.ToolProposalDto): void {
    // The same page again keeps the place and the focus.
    if (this.review?.hash === r.hash) {
      this.say("");
      return;
    }
    this.review = r;
    const at = this.body.scrollTop;
    this.body.replaceChildren(...this.callouts(r), this.reason(r), ...r.items.map((i) => this.item(i)), ...this.actions(r));
    this.body.scrollTop = at;
  }

  /** Everything a reader must not miss, for every tool, before the rest. */
  private callouts(r: ipc.ToolProposalDto): HTMLElement[] {
    return r.items
      .filter((i) => i.callouts.length > 0)
      .map((i) => {
        const box = el("div", SECURE_BROKER.warning);
        box.dataset.role = "callouts";
        box.dataset.index = String(i.index);
        box.setAttribute("role", "alert");
        box.appendChild(el("div", SECURE_PROPOSAL.calloutTitle, `${itemTitle(i)}${i.included ? "" : " (left out)"}`));
        const list = el("ul", SECURE_PROPOSAL.calloutList);
        for (const c of i.callouts) {
          const row = el("li", SECURE_PROPOSAL.callout, visibleText(c.text));
          row.dataset.kind = c.kind;
          list.appendChild(row);
        }
        box.appendChild(list);
        return box;
      });
  }

  private reason(r: ipc.ToolProposalDto): HTMLElement {
    const box = el("div", "");
    box.append(el("div", SECURE_BROKER.agentLabel, `${visibleText(r.agent)} says (its own words, not checked):`));
    const text = el("div", SECURE_BROKER.agentText, r.reason ? visibleText(r.reason) : "(no reason given)");
    text.dataset.role = "reason";
    box.appendChild(text);
    return box;
  }

  private item(i: ipc.ToolProposalItemDto): HTMLElement {
    const card = el("section", i.included ? SECURE_PROPOSAL.card : SECURE_PROPOSAL.cardOut);
    card.dataset.role = "tool";
    card.dataset.index = String(i.index);
    const head = el("div", SECURE_PROPOSAL.cardHead);
    head.appendChild(el("div", SECURE_TRUST.summary, itemTitle(i)));
    if (i.edited) head.appendChild(el("span", SECURE_TRUST.tagChanged, "edited by you"));
    if (!i.included) head.appendChild(el("span", SECURE_TRUST.tagRemoved, "left out"));
    const edit = button("Edit…", "edit", () => this.edit(i));
    const toggle = button(i.included ? "Leave out" : "Put back", "include", () => {
      void this.change((id) => this.api.include(id, i.index, !i.included));
    });
    head.append(edit, toggle);
    card.appendChild(head);
    if (i.problem) {
      const p = el("div", SECURE_BROKER.error, `This cannot be saved as it is: ${visibleText(i.problem)}`);
      p.dataset.role = "problem";
      card.appendChild(p);
    }

    const rows = el("div", SECURE_TRUST.changeRows);
    rows.dataset.role = "fields";
    for (const f of i.fields) {
      const changed = fieldChanged(f);
      const name = el("div", SECURE_TRUST.changeName, f.label);
      const cell = el("div", SECURE_TRUST.changeValue);
      cell.dataset.field = f.key;
      cell.dataset.changed = String(changed);
      if (changed) {
        cell.append(
          el("span", SECURE_TRUST.tagRemoved, "now"),
          values(f.before ?? [], SECURE_PROPOSAL.value),
          el("span", SECURE_TRUST.tagAdded, "becomes"),
        );
      }
      cell.appendChild(values(f.value, SECURE_PROPOSAL.value));
      rows.append(name, cell);
    }
    card.appendChild(rows);

    if (i.leftToDo.length > 0) {
      const todo = el("div", SECURE_BROKER.hint);
      todo.dataset.role = "leftToDo";
      todo.appendChild(el("div", SECURE_TRUST.summaryTier, "Left to do after saving"));
      for (const t of i.leftToDo) todo.appendChild(el("div", SECURE_TRUST.detail, t));
      card.appendChild(todo);
    }
    return card;
  }

  private actions(r: ipc.ToolProposalDto): HTMLElement[] {
    const note = el("textarea", SECURE_PROPOSAL.note);
    note.dataset.role = "note";
    note.placeholder = "A note to the agent (optional, sent with Decline)";
    note.setAttribute("aria-label", "Note to the agent");
    note.value = this.note;
    note.addEventListener("input", () => {
      this.note = note.value;
    });
    const n = r.items.filter((i) => i.included).length;
    const save = button(n === 1 ? "Save 1 tool" : `Save ${n} tools`, "save", () => void this.save(), true);
    save.disabled = n === 0 || r.items.some((i) => i.included && i.problem !== null);
    const row = el("div", SECURE_PROPOSAL.actions);
    row.append(save, button("Decline", "decline", () => void this.decline()));
    const hint = el(
      "div",
      SECURE_BROKER.hint,
      "Saving asks for your security key for exactly what this page shows. It starts nothing.",
    );
    this.status = el("div", SECURE_BROKER.error);
    this.status.dataset.role = "status";
    this.status.setAttribute("role", "status");
    return [note, row, hint, this.status];
  }

  private say(text: string): void {
    if (this.status) this.status.textContent = text;
  }

  private edit(i: ipc.ToolProposalItemDto): void {
    const id = this.id;
    if (id === null || this.busy) return;
    this.opts.edit(i.tool, async (next) => {
      try {
        const review = await this.api.edit(id, i.index, next);
        if (this.id === id) this.show(review);
        return null;
      } catch (err) {
        return String(err instanceof Error ? err.message : err);
      }
    });
  }

  private async change(run: (id: string) => Promise<ipc.ToolProposalDto>): Promise<void> {
    const id = this.id;
    if (id === null || this.busy) return;
    this.busy = true;
    try {
      const review = await run(id);
      if (this.id === id) this.show(review);
    } catch (err) {
      this.say(String(err));
    } finally {
      this.busy = false;
    }
  }

  private async save(): Promise<void> {
    const r = this.review;
    if (!r || this.busy) return;
    this.busy = true;
    this.say("");
    try {
      const saved = await this.api.save(r.id, r.hash);
      this.opts.onSaved?.();
      this.opts.onDone?.(`Saved ${saved.map((t) => visibleText(t.name)).join(", ")}`);
      if (this.id === r.id) this.back();
    } catch (err) {
      const text = String(err);
      if (!text.includes("cancelled")) {
        this.say(text);
        if (text.includes("read it again")) this.offerReload();
      }
    } finally {
      this.busy = false;
    }
  }

  /** The proposal or the saved tools moved on: the page as it is now. */
  private offerReload(): void {
    this.status?.append(" ", button("Show it again", "reload", () => void this.load()));
  }

  private async decline(): Promise<void> {
    const id = this.id;
    if (id === null || this.busy) return;
    this.busy = true;
    try {
      await this.api.decline(id, this.note);
      this.opts.onDone?.("Declined the proposed agent tools");
      if (this.id === id) this.back();
    } catch (err) {
      this.say(String(err));
    } finally {
      this.busy = false;
    }
  }
}
