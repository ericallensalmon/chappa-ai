// "Start work from text…": the dialog the Work view's button and the
// optional hotkey open, holding the text the person brought (their
// clipboard, read only by that action, and editable here).
//
// It shows the work items the text names (`sources/work_text.ts`: only keys
// a trusted source's pattern finds and links on a source's declared hosts),
// each with its source and its link host first. Clicking opens the item's
// link (Rust checks the host again) or shows the item in the Work list,
// where its actions, Start work among them, run the usual way. Text that
// names no item offers a search of the work sources. Nothing starts by
// itself.
//
// "Draft reply" asks an agent the person picks for a reply to the text.
// The app starts it with the text quoted as untrusted input (Rust builds
// the prompt and hands it to the CLI over standard input), reads its answer,
// closes the agent, and shows the answer as a draft: a short summary and the
// reply, editable, with a Copy button. The app sends the reply nowhere.

import type * as ipc from "./ipc";
import { draftProgress, draftTools, findWorkRefs, hostFirst, parseDraft, searchSuggestion, type DraftProgress, type FoundRef, type WorkTextRow, type WorkTextSource } from "./sources/work_text";
import { hotkeyOf, hotkeyRefusal, readHotkey, writeHotkey } from "./work_text_hotkey";
import { shortcutLabel } from "./platform";

/** How often the drafting agent's events are read. */
export const DRAFT_POLL_MS = 1000;
/** How long a draft may take before the dialog gives up on it. */
export const DRAFT_TIMEOUT_MS = 5 * 60_000;

export interface WorkTextDialogDeps {
  /** The listed sources (their key patterns, link hosts, trust). */
  sources(): readonly WorkTextSource[];
  /** The loaded work items. */
  rows(): readonly WorkTextRow[];
  /** Open a source's link after Rust's host check. */
  openLink(sourceId: string, url: string): Promise<void>;
  /** Show a work item in the Work list (its detail, with its actions);
   *  false when it is not there. */
  showInWork(rowId: string): boolean;
  /** Open the Work list filtered by `query`. */
  searchWork(query: string): void;
  agentTools(): Promise<readonly ipc.AgentToolDto[]>;
  /** Start the drafting agent (Rust quotes the text). */
  draftReply(agentToolId: number, text: string): Promise<{ process_id: number }>;
  agentEvents(id: number, since: number): Promise<ipc.AgentEventDto[]>;
  closeAgent(id: number): Promise<unknown>;
  copyText(text: string): Promise<void>;
  say(text: string, kind?: "info" | "error"): void;
  now(): number;
  wait(ms: number): Promise<void>;
  /** The dialog closed. */
  onClosed?(): void;
}

export const WORK_TEXT_CSS = `
.chappa-ftx-backdrop{position:fixed;inset:0;z-index:200;display:flex;align-items:center;justify-content:center;padding:24px;box-sizing:border-box;background:var(--ui-backdrop);}
.chappa-ftx{width:100%;max-width:640px;max-height:86vh;overflow-y:auto;box-sizing:border-box;background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-lg);box-shadow:0 8px 32px var(--ui-shadow-strong);padding:16px 20px 14px;color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);display:flex;flex-direction:column;gap:10px;}
.chappa-ftx-title{font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text-strong);}
.chappa-ftx-label{font:var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-faint);}
.chappa-ftx textarea{width:100%;box-sizing:border-box;resize:vertical;background:var(--ui-bg);color:var(--ui-text);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:6px 8px;font:var(--ui-size-small) var(--ui-font-mono);outline:none;}
.chappa-ftx-input{min-height:84px;}
.chappa-ftx-found{display:flex;flex-direction:column;gap:4px;}
.chappa-ftx-ref{display:flex;align-items:center;gap:8px;padding:5px 8px;border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);min-width:0;}
.chappa-ftx-key{font:600 var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text-strong);flex:none;}
.chappa-ftx-src{font:var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-faint);flex:none;}
.chappa-ftx-link{flex:1 1 auto;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-muted);}
.chappa-ftx-host{color:var(--ui-text);font-weight:600;}
.chappa-ftx-btn{flex:none;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:3px 10px;}
.chappa-ftx-btn:hover:not(:disabled){color:var(--ui-text-strong);}
.chappa-ftx-btn:disabled{opacity:.5;cursor:default;}
.chappa-ftx-row{display:flex;align-items:center;gap:8px;flex-wrap:wrap;}
.chappa-ftx-row select{background:var(--ui-bg);color:var(--ui-text);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);font:var(--ui-size-small) var(--ui-font-sans);padding:3px 6px;}
.chappa-ftx-empty{font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-faint);}
.chappa-ftx-status{font:var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-faint);}
.chappa-ftx-status.error{color:var(--ui-warn);}
.chappa-ftx-draft{display:flex;flex-direction:column;gap:6px;padding-top:8px;border-top:1px solid var(--ui-border-subtle);}
.chappa-ftx-draft[hidden]{display:none;}
.chappa-ftx-summary{font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);white-space:pre-wrap;word-break:break-word;}
.chappa-ftx-reply{min-height:120px;}
.chappa-ftx-foot{display:flex;align-items:center;gap:8px;justify-content:space-between;padding-top:6px;border-top:1px solid var(--ui-border-subtle);}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = WORK_TEXT_CSS;
  document.head.appendChild(el);
}

function button(label: string, run: () => void): HTMLButtonElement {
  const b = document.createElement("button");
  b.type = "button";
  b.className = "chappa-ftx-btn";
  b.textContent = label;
  b.addEventListener("click", run);
  return b;
}

function div(cls: string, text?: string): HTMLDivElement {
  const d = document.createElement("div");
  d.className = cls;
  if (text !== undefined) d.textContent = text;
  return d;
}

/** A link drawn host first: the host in bold, then the rest of it. */
export function hostFirstEl(url: string): HTMLElement {
  const el = document.createElement("span");
  el.className = "chappa-ftx-link";
  el.title = url;
  const parts = hostFirst(url);
  if (!parts) {
    el.textContent = url;
    return el;
  }
  const host = document.createElement("span");
  host.className = "chappa-ftx-host";
  host.textContent = parts.host;
  el.append(host, document.createTextNode(parts.rest === "" ? "" : ` ${parts.rest}`));
  return el;
}

export class WorkTextDialog {
  readonly el: HTMLDivElement;
  private readonly box: HTMLDivElement;
  private readonly input: HTMLTextAreaElement;
  private readonly found: HTMLDivElement;
  private readonly toolSelect: HTMLSelectElement;
  private readonly draftBtn: HTMLButtonElement;
  private readonly draftStatus: HTMLDivElement;
  private readonly draftBox: HTMLDivElement;
  private readonly summary: HTMLDivElement;
  private readonly reply: HTMLTextAreaElement;
  private readonly hotkeyBtn: HTMLButtonElement;
  private readonly hotkeyClear: HTMLButtonElement;
  private readonly hotkeyNote: HTMLSpanElement;
  private capturing = false;
  private closed = false;
  /** Bumped by every draft started (and by closing): an older draft's
   *  answer shows nothing. */
  private draftSeq = 0;
  /** The drafting agent while it runs. */
  private draftAgent: number | null = null;
  private readonly previous: Element | null;

  constructor(
    private readonly deps: WorkTextDialogDeps,
    text: string,
    container: HTMLElement = document.body,
  ) {
    injectStyles();
    this.previous = document.activeElement;
    this.el = div("chappa-ftx-backdrop");
    this.box = div("chappa-ftx");
    this.box.setAttribute("role", "dialog");
    this.box.setAttribute("aria-modal", "true");
    this.box.setAttribute("aria-label", "Start work from text");
    const title = div("chappa-ftx-title", "Start work from text");
    const inputLabel = div("chappa-ftx-label", "Text (from the clipboard; edit it freely)");
    this.input = document.createElement("textarea");
    this.input.className = "chappa-ftx-input";
    this.input.value = text;
    this.input.spellcheck = false;
    this.input.setAttribute("aria-label", "Text to look for work items in");
    this.input.addEventListener("input", () => this.refresh());
    this.found = div("chappa-ftx-found");

    // Draft reply.
    const draftRow = div("chappa-ftx-row");
    this.toolSelect = document.createElement("select");
    this.toolSelect.setAttribute("aria-label", "Agent tool for the draft");
    this.draftBtn = button("Draft reply", () => void this.startDraft());
    this.draftBtn.disabled = true;
    this.draftStatus = div("chappa-ftx-status");
    draftRow.append(this.toolSelect, this.draftBtn, this.draftStatus);
    this.draftBox = div("chappa-ftx-draft");
    this.draftBox.hidden = true;
    this.summary = div("chappa-ftx-summary");
    this.reply = document.createElement("textarea");
    this.reply.className = "chappa-ftx-reply";
    this.reply.setAttribute("aria-label", "Drafted reply");
    const copy = button("Copy", () => {
      void this.deps
        .copyText(this.reply.value)
        .then(() => this.deps.say("Reply copied"))
        .catch((e) => this.deps.say(e instanceof Error ? e.message : String(e), "error"));
    });
    copy.classList.add("chappa-ftx-copy");
    this.draftBox.append(div("chappa-ftx-label", "Summary"), this.summary, div("chappa-ftx-label", "Reply (a draft: edit it, copy it, send it yourself)"), this.reply, copy);

    // Footer: the hotkey and Close.
    const foot = div("chappa-ftx-foot");
    const hotkey = div("chappa-ftx-row");
    this.hotkeyNote = document.createElement("span");
    this.hotkeyNote.className = "chappa-ftx-status";
    this.hotkeyBtn = button("", () => this.beginCapture());
    this.hotkeyClear = button("Clear", () => {
      writeHotkey(null);
      this.paintHotkey();
    });
    hotkey.append(div("chappa-ftx-label", "Hotkey"), this.hotkeyBtn, this.hotkeyClear, this.hotkeyNote);
    const close = button("Close", () => this.close());
    close.classList.add("chappa-ftx-close");
    foot.append(hotkey, close);

    this.box.append(title, inputLabel, this.input, this.found, div("chappa-ftx-label", "Draft a reply with an agent"), draftRow, this.draftBox, foot);
    this.el.appendChild(this.box);
    this.el.addEventListener("mousedown", (e) => {
      if (e.target === this.el) this.close();
    });
    document.addEventListener("keydown", this.onKeydown, true);
    container.appendChild(this.el);
    this.paintHotkey();
    this.refresh();
    void this.loadTools();
    this.input.focus();
  }

  get isOpen(): boolean {
    return !this.closed;
  }

  /** Waiting for the keys of a new hotkey (the current one is a key like
   *  any other then). */
  get isCapturing(): boolean {
    return this.capturing;
  }

  /** The text being looked at. */
  get text(): string {
    return this.input.value;
  }

  /** Put new text in (the action ran again while open). */
  setText(text: string): void {
    this.input.value = text;
    this.refresh();
    this.input.focus();
  }

  /** Close: a draft still running is stopped and its agent closed. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.draftSeq++;
    this.stopAgent();
    document.removeEventListener("keydown", this.onKeydown, true);
    this.el.remove();
    if (this.previous instanceof HTMLElement && this.previous.isConnected) this.previous.focus();
    this.deps.onClosed?.();
  }

  private onKeydown = (e: KeyboardEvent): void => {
    if (this.capturing) {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        this.endCapture(null);
        return;
      }
      if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return;
      const why = hotkeyRefusal(e);
      if (why) {
        this.hotkeyNote.textContent = why;
        return;
      }
      this.endCapture(hotkeyOf(e));
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      this.close();
    }
  };

  /** Draw what the text names. */
  refresh(): void {
    const text = this.input.value;
    const refs = findWorkRefs(text, this.deps.sources(), this.deps.rows());
    this.found.textContent = "";
    for (const ref of refs) this.found.appendChild(this.refEl(ref));
    if (refs.length === 0) {
      const empty = div("chappa-ftx-row");
      const query = searchSuggestion(text);
      empty.appendChild(div("chappa-ftx-empty", query === "" ? "No text yet." : "No work item key or tracker link found in the text."));
      if (query !== "") {
        const search = button(`Search Work for “${query}”`, () => {
          this.deps.searchWork(query);
          this.close();
        });
        search.classList.add("chappa-ftx-search");
        empty.appendChild(search);
      }
      this.found.appendChild(empty);
    }
  }

  private refEl(ref: FoundRef): HTMLElement {
    const row = div("chappa-ftx-ref");
    row.dataset.key = ref.key;
    row.dataset.source = ref.sourceId;
    const key = document.createElement("span");
    key.className = "chappa-ftx-key";
    key.textContent = ref.key;
    const src = document.createElement("span");
    src.className = "chappa-ftx-src";
    src.textContent = ref.title ? `${ref.sourceLabel} · ${ref.title}` : ref.sourceLabel;
    row.append(key, src);
    if (ref.url) row.appendChild(hostFirstEl(ref.url));
    else row.appendChild(div("chappa-ftx-link"));
    if (ref.rowId !== null) {
      const rowId = ref.rowId;
      const show = button("Show in Work", () => {
        if (this.deps.showInWork(rowId)) this.close();
      });
      show.title = "Open the item in the Work list, where Start work and its other actions are";
      show.classList.add("chappa-ftx-show");
      row.appendChild(show);
    }
    if (ref.url) {
      const url = ref.url;
      const open = button("Open", () => {
        void this.deps.openLink(ref.sourceId, url).catch((e) => this.deps.say(e instanceof Error ? e.message : String(e), "error"));
      });
      open.title = `Open ${url}`;
      open.classList.add("chappa-ftx-open");
      row.appendChild(open);
    }
    return row;
  }

  // ---- draft ------------------------------------------------------------------

  private async loadTools(): Promise<void> {
    let tools: ipc.AgentToolDto[] = [];
    try {
      tools = draftTools(await this.deps.agentTools());
    } catch {
      tools = [];
    }
    if (this.closed) return;
    this.toolSelect.textContent = "";
    for (const t of tools) {
      const o = document.createElement("option");
      o.value = String(t.id);
      o.textContent = t.name;
      this.toolSelect.appendChild(o);
    }
    this.toolSelect.hidden = tools.length === 0;
    this.draftBtn.disabled = tools.length === 0;
    if (tools.length === 0) {
      this.setStatus("No agent tool can draft a reply: it takes an enabled claude tool, whose CLI reads the text from standard input.");
    }
  }

  private setStatus(text: string, error = false): void {
    this.draftStatus.textContent = text;
    this.draftStatus.classList.toggle("error", error);
  }

  private stopAgent(): void {
    if (this.draftAgent === null) return;
    const id = this.draftAgent;
    this.draftAgent = null;
    void this.deps.closeAgent(id).catch(() => {});
  }

  /** Start a draft with the picked tool; a newer one replaces it. */
  async startDraft(): Promise<void> {
    const toolId = Number(this.toolSelect.value);
    const text = this.input.value;
    if (!Number.isFinite(toolId) || this.toolSelect.value === "") return;
    if (text.trim() === "") {
      this.setStatus("There is no text to answer.", true);
      return;
    }
    const seq = ++this.draftSeq;
    this.stopAgent();
    this.draftBtn.disabled = true;
    this.setStatus("Starting the agent…");
    try {
      const started = await this.deps.draftReply(toolId, text);
      if (seq !== this.draftSeq) {
        void this.deps.closeAgent(started.process_id).catch(() => {});
        return;
      }
      this.draftAgent = started.process_id;
      this.setStatus("Drafting…");
      const result = await this.follow(started.process_id, seq);
      if (result === null) return;
      this.stopAgent();
      const used = result.toolCalls > 0 ? ` The agent used ${result.toolCalls} tool${result.toolCalls === 1 ? "" : "s"} while drafting; check the draft.` : "";
      if (result.state === "done") {
        const draft = parseDraft(result.answer);
        this.summary.textContent = draft.summary === "" ? "(no summary)" : draft.summary;
        this.reply.value = draft.reply;
        this.draftBox.hidden = false;
        this.setStatus(`Draft ready. Nothing was sent.${used}`, used !== "");
      } else {
        this.setStatus(`No draft: ${result.reason}.${used}`, true);
      }
    } catch (e) {
      if (seq === this.draftSeq) {
        this.stopAgent();
        this.setStatus(`No draft: ${e instanceof Error ? e.message : String(e)}`, true);
      }
    } finally {
      if (seq === this.draftSeq && !this.closed) this.draftBtn.disabled = false;
    }
  }

  /** Read the agent's events until its answer, a failure or the time
   *  limit; null when the draft was replaced or the dialog closed. */
  private async follow(id: number, seq: number): Promise<Exclude<DraftProgress, { state: "working" }> | null> {
    const deadline = this.deps.now() + DRAFT_TIMEOUT_MS;
    const events: ipc.AgentEventDto[] = [];
    let since = 0;
    for (;;) {
      if (seq !== this.draftSeq) return null;
      const more = await this.deps.agentEvents(id, since);
      if (seq !== this.draftSeq) return null;
      for (const e of more) {
        events.push(e);
        since = Math.max(since, e.seq);
      }
      const p = draftProgress(events);
      if (p.state !== "working") return p;
      if (this.deps.now() >= deadline) return { state: "failed", reason: "the agent did not answer in time", toolCalls: p.toolCalls };
      await this.deps.wait(DRAFT_POLL_MS);
    }
  }

  // ---- hotkey -------------------------------------------------------------------

  private paintHotkey(): void {
    const spec = readHotkey();
    this.hotkeyBtn.textContent = this.capturing ? "Press the keys…" : spec ? shortcutLabel(spec) : "Set…";
    this.hotkeyBtn.title = "The chord that opens this dialog with the clipboard's text";
    this.hotkeyClear.hidden = spec === null || this.capturing;
  }

  private beginCapture(): void {
    this.capturing = true;
    this.hotkeyNote.textContent = "Escape to cancel";
    this.paintHotkey();
  }

  private endCapture(spec: string | null): void {
    this.capturing = false;
    this.hotkeyNote.textContent = "";
    if (spec !== null) writeHotkey(spec);
    this.paintHotkey();
  }
}
