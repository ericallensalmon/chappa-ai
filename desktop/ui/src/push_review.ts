// Review and push: the page where the person reads a contained agent's whole
// change and commits and pushes it as themselves, refuses it, or asks the
// agent for changes with a note the agent reads.
//
// The page shows every changed path (tracked and untracked; a binary file is
// named, not shown), the patch in pages, the branch and the remote the app
// recorded when the agent started, and the message the agent proposed, which
// the person may edit. "Commit and push" asks the security key for exactly
// that change and message; the app stages the worktree again and pushes only
// if it is still the change on this page, so anything that moved after the
// page opened means a new review ("Review again"). Text from the agent or the
// clone (paths, the patch, the reason, the branch) is shown as text with
// invisible characters made visible, never as markup.
//
// It is a drill-in page: one way out, the back arrow at the top left (or
// Escape), never an X.

import * as ipc from "./ipc";
import { isBackKey, mountPageHeader, type PageHeader } from "./page_header";
import { visibleText } from "./visible";

/** The app's review-and-push commands; tests pass a fake. */
export interface PushReviewApi {
  open(termId: number): Promise<ipc.PushReviewDto>;
  page(reviewId: string, page: number): Promise<ipc.PushReviewPageDto>;
  close(reviewId: string): Promise<void>;
  push(reviewId: string, message: string): Promise<ipc.PushedDto>;
  decide(termId: number, decision: "refuse" | "changes", note: string): Promise<void>;
}

export const tauriPushReview: PushReviewApi = {
  open: ipc.pushReviewOpen,
  page: ipc.pushReviewPage,
  close: ipc.pushReviewClose,
  push: ipc.pushReviewPush,
  decide: ipc.pushReviewDecide,
};

/** The page's title for an agent. */
export function pageTitle(agent: string): string {
  return `Review and push · ${visibleText(agent)}`;
}

/** git's status letter in words. */
export function statusWord(status: string): string {
  switch (status) {
    case "A":
      return "added";
    case "D":
      return "deleted";
    case "M":
      return "modified";
    case "T":
      return "type changed";
    default:
      return status;
  }
}

/** One path's counts: `+3 −1`, or `binary`. */
export function countsText(f: ipc.PushReviewFileDto): string {
  if (f.binary) return "binary";
  return `+${f.added ?? 0} −${f.deleted ?? 0}`;
}

/** The whole change in one line: files, lines, binary files. */
export function totalsText(files: readonly ipc.PushReviewFileDto[]): string {
  if (files.length === 0) return "No changes: the worktree matches its branch.";
  const added = files.reduce((n, f) => n + (f.added ?? 0), 0);
  const deleted = files.reduce((n, f) => n + (f.deleted ?? 0), 0);
  const binary = files.filter((f) => f.binary).length;
  const parts = [`${files.length} file${files.length === 1 ? "" : "s"}`, `+${added} −${deleted}`];
  if (binary) parts.push(`${binary} binary`);
  return parts.join(" · ");
}

/** Where the push goes, in words. */
export function whereText(r: Pick<ipc.PushReviewDto, "branch" | "remoteName" | "remote" | "base">): string {
  return `${visibleText(r.branch)} → ${visibleText(r.remoteName)} (${visibleText(r.remote)}), on ${r.base.slice(0, 8)}`;
}

/** The warning that leads a review whose change touches files that run on
 *  their own once it lands (agent or editor auto-run settings, rules, CI
 *  workflows), or null when it touches none. */
export function autorunWarning(paths: readonly string[] | undefined): string | null {
  if (!paths || paths.length === 0) return null;
  const n = paths.length;
  return (
    `This change touches ${n} file${n === 1 ? "" : "s"} that run${n === 1 ? "s" : ""} on ${n === 1 ? "its" : "their"} own once it lands: ` +
    "an agent's or editor's auto-run settings or rules run when the next agent starts or the folder opens, a CI workflow runs on the push. " +
    "Read these before anything else."
  );
}

/** What the page says when approving the push also trusts the change's
 *  agent files for the worktree. */
export const TRUSTS_AGENT_FILES =
  "Commit and push also trusts the agent files this change holds (instructions, settings, commands, skills) for agents " +
  "started in this worktree, exactly as pushed: a later change to them asks again.";

/** What the page says above the git config that trust covers too. */
export const TRUSTS_GIT_FILES =
  "It also trusts this worktree's git config as it is now, which is not part of the change (credentials are masked):";

/** A patch line's kind, for its colour. */
export function lineKind(line: string): "add" | "del" | "hunk" | "meta" | "ctx" {
  if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("diff ") || line.startsWith("index ")) {
    return "meta";
  }
  if (line.startsWith("@@")) return "hunk";
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "del";
  return "ctx";
}

const STYLE_ID = "chappa-push-review-css";
const CSS = `
.chappa-pr-page{position:fixed;inset:0;z-index:60;display:none;flex-direction:column;overflow:hidden;background:var(--ui-bg);color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);}
.chappa-pr-page.open{display:flex;}
.chappa-pr-header{flex:none;display:flex;align-items:center;gap:8px;padding:12px 26px 8px;border-bottom:1px solid var(--ui-border-subtle);}
.chappa-pr-body{flex:1;min-height:0;overflow:auto;display:flex;flex-direction:column;gap:12px;padding:12px 32px 24px;}
.chappa-pr-h{margin:0;font-weight:600;font-size:var(--ui-size-caption);color:var(--ui-text-muted);text-transform:uppercase;letter-spacing:.04em;}
.chappa-pr-meta{color:var(--ui-text-muted);overflow-wrap:anywhere;}
.chappa-pr-autorun{padding:8px 10px;border:1px solid var(--ui-danger);border-radius:var(--ui-radius-md);color:var(--ui-danger);overflow-wrap:anywhere;}
.chappa-pr-autorun-path{font-family:var(--ui-font-mono);}
.chappa-pr-reason{color:var(--ui-text-muted);font-style:italic;overflow-wrap:anywhere;}
.chappa-pr-message,.chappa-pr-note{width:100%;box-sizing:border-box;min-height:72px;resize:vertical;font:var(--ui-size-body) var(--ui-font-mono);background:var(--ui-bg-control);color:var(--ui-text);border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);padding:6px 8px;}
.chappa-pr-files{display:flex;flex-direction:column;gap:2px;font-family:var(--ui-font-mono);}
.chappa-pr-file{display:flex;gap:10px;}
.chappa-pr-file-status{flex:none;width:96px;color:var(--ui-text-muted);}
.chappa-pr-file-counts{flex:none;width:90px;color:var(--ui-text-muted);}
.chappa-pr-file-path{min-width:0;overflow-wrap:anywhere;}
.chappa-pr-patch{margin:0;padding:8px;overflow:auto;font:var(--ui-size-caption) var(--ui-font-mono);background:var(--ui-bg-control);border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);white-space:pre;}
.chappa-pr-line[data-kind=add]{color:var(--ui-ok);}
.chappa-pr-line[data-kind=del]{color:var(--ui-danger);}
.chappa-pr-line[data-kind=hunk]{color:var(--ui-accent);}
.chappa-pr-line[data-kind=meta]{color:var(--ui-text-muted);}
.chappa-pr-pager{display:flex;align-items:center;gap:8px;}
.chappa-pr-actions{display:flex;flex-wrap:wrap;align-items:center;gap:8px;}
.chappa-pr-btn{border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;padding:5px 14px;}
.chappa-pr-btn:disabled{opacity:.5;cursor:default;}
.chappa-pr-btn.primary{border-color:var(--ui-accent-border);background:var(--ui-bg-selected);color:var(--ui-accent);}
.chappa-pr-status{min-height:1.2em;overflow-wrap:anywhere;}
.chappa-pr-status[data-tone=bad]{color:var(--ui-danger);}
.chappa-pr-status[data-tone=ok]{color:var(--ui-ok);}
`;

function injectStyles(): void {
  if (typeof document === "undefined" || document.getElementById(STYLE_ID)) return;
  const s = document.createElement("style");
  s.id = STYLE_ID;
  s.textContent = CSS;
  document.head.appendChild(s);
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

function button(text: string, role: string, onClick: () => void, primary = false): HTMLButtonElement {
  const b = el("button", primary ? "chappa-pr-btn primary" : "chappa-pr-btn", text);
  b.type = "button";
  b.dataset.role = role;
  b.addEventListener("click", onClick);
  return b;
}

export interface PushReviewPageOptions {
  api?: PushReviewApi;
  /** The arrow (or Escape) was used, or the review ended: show what the page
   *  covered. */
  onClose(): void;
  /** What happened, for a toast or the log ("Pushed … to …"). */
  onDone?(text: string): void;
}

/** The page. Built once and kept; each `open` shows one agent's review. */
export class PushReviewPage {
  readonly host: HTMLDivElement;
  private readonly api: PushReviewApi;
  private readonly opts: PushReviewPageOptions;
  private readonly header: PageHeader;
  private readonly body: HTMLDivElement;
  private review: ipc.PushReviewDto | null = null;
  private termId: number | null = null;
  private pageNo = 0;
  private busy = false;
  private message: HTMLTextAreaElement | null = null;
  private note: HTMLTextAreaElement | null = null;
  private patch: HTMLPreElement | null = null;
  private pager: HTMLSpanElement | null = null;
  private status: HTMLDivElement | null = null;
  private buttons: HTMLButtonElement[] = [];

  constructor(opts: PushReviewPageOptions) {
    injectStyles();
    this.opts = opts;
    this.api = opts.api ?? tauriPushReview;
    this.host = el("div", "chappa-pr-page");
    this.host.tabIndex = -1;
    this.host.setAttribute("role", "region");
    this.host.setAttribute("aria-label", "Review and push");
    this.host.addEventListener("keydown", (e) => {
      // Escape in the message or the note stays there (it is text editing).
      if (isBackKey(e) && !(e.target instanceof HTMLTextAreaElement)) {
        e.preventDefault();
        this.back();
      }
    });
    const header = el("div", "chappa-pr-header");
    this.header = mountPageHeader(header, {
      title: "Review and push",
      backTo: "the workspace",
      onBack: () => this.back(),
      arrowClass: "chappa-pr-back",
    });
    this.body = el("div", "chappa-pr-body");
    this.host.append(header, this.body);
  }

  isOpen(): boolean {
    return this.host.classList.contains("open");
  }

  /** Show agent `termId`'s review; `backTo` names what the arrow returns to. */
  async open(termId: number, agent: string, backTo: string): Promise<void> {
    this.termId = termId;
    this.header.setTitle(pageTitle(agent));
    this.header.setBackTo(backTo);
    this.host.classList.add("open");
    this.host.focus({ preventScroll: true });
    await this.load();
  }

  /** Leave the page (the review is dropped; the agent's ask keeps waiting). */
  back(): void {
    if (!this.isOpen()) return;
    this.host.classList.remove("open");
    this.drop();
    this.opts.onClose();
  }

  private drop(): void {
    if (this.review) void this.api.close(this.review.reviewId).catch(() => undefined);
    this.review = null;
  }

  private async load(): Promise<void> {
    if (this.termId === null) return;
    this.drop();
    this.body.textContent = "";
    this.body.appendChild(el("div", "chappa-pr-meta", "Staging the worktree…"));
    try {
      this.review = await this.api.open(this.termId);
    } catch (err) {
      this.body.textContent = "";
      const s = el("div", "chappa-pr-status", String(err));
      s.dataset.tone = "bad";
      s.dataset.role = "error";
      this.body.appendChild(s);
      return;
    }
    this.pageNo = 0;
    this.render(this.review);
    await this.showPage(0);
  }

  private render(r: ipc.PushReviewDto): void {
    this.body.textContent = "";
    const where = el("div", "chappa-pr-meta", whereText(r));
    where.dataset.role = "where";
    this.body.append(where, el("div", "chappa-pr-meta", `Worktree ${visibleText(r.worktree)}`));
    if (r.reason) {
      const reason = el("div", "chappa-pr-reason", `The agent says (its own words): ${visibleText(r.reason)}`);
      reason.dataset.role = "reason";
      this.body.appendChild(reason);
    }

    // Files that run on their own once the change lands lead the page,
    // above the message and the patch.
    const warning = autorunWarning(r.autorun);
    if (warning) {
      const box = el("div", "chappa-pr-autorun");
      box.dataset.role = "autorun";
      box.setAttribute("role", "alert");
      box.appendChild(el("div", "", warning));
      for (const p of r.autorun ?? []) box.appendChild(el("div", "chappa-pr-autorun-path", visibleText(p)));
      this.body.appendChild(box);
    }
    if (r.trustsAgentFiles) {
      const trusts = el("div", "chappa-pr-autorun", TRUSTS_AGENT_FILES);
      trusts.dataset.role = "trustsAgentFiles";
      if (r.trustsGitFiles?.length) {
        const git = el("div", "", TRUSTS_GIT_FILES);
        git.dataset.role = "trustsGitFiles";
        for (const f of r.trustsGitFiles) {
          git.appendChild(el("div", "chappa-pr-autorun-path", visibleText(f.file)));
          git.appendChild(el("pre", "chappa-pr-patch", f.text.split("\n").map((l) => visibleText(l)).join("\n")));
        }
        trusts.appendChild(git);
      }
      this.body.appendChild(trusts);
    }

    this.body.appendChild(el("h3", "chappa-pr-h", "Commit message"));
    this.message = el("textarea", "chappa-pr-message");
    this.message.dataset.role = "message";
    this.message.value = r.message;
    this.message.setAttribute("aria-label", "Commit message");
    this.body.appendChild(this.message);

    this.body.appendChild(el("h3", "chappa-pr-h", "Changes"));
    const totals = el("div", "chappa-pr-meta", totalsText(r.files));
    totals.dataset.role = "totals";
    this.body.appendChild(totals);
    const files = el("div", "chappa-pr-files");
    files.dataset.role = "files";
    for (const f of r.files) {
      const row = el("div", "chappa-pr-file");
      row.dataset.path = f.path;
      row.append(
        el("span", "chappa-pr-file-status", statusWord(f.status)),
        el("span", "chappa-pr-file-counts", countsText(f)),
        el("span", "chappa-pr-file-path", visibleText(f.path)),
      );
      files.appendChild(row);
    }
    this.body.appendChild(files);

    const pager = el("div", "chappa-pr-pager");
    this.pager = el("span", "chappa-pr-meta");
    this.pager.dataset.role = "pageOf";
    pager.append(
      button("Previous page", "prevPage", () => void this.showPage(this.pageNo - 1)),
      this.pager,
      button("Next page", "nextPage", () => void this.showPage(this.pageNo + 1)),
    );
    this.patch = el("pre", "chappa-pr-patch");
    this.patch.dataset.role = "patch";
    this.body.append(pager, this.patch);

    this.body.appendChild(el("h3", "chappa-pr-h", "Note to the agent"));
    this.note = el("textarea", "chappa-pr-note");
    this.note.dataset.role = "note";
    this.note.placeholder = "What to change (sent with Request changes or Refuse)";
    this.note.setAttribute("aria-label", "Note to the agent");
    this.body.appendChild(this.note);

    const actions = el("div", "chappa-pr-actions");
    this.buttons = [
      button("Commit and push", "push", () => void this.push(), true),
      button("Request changes", "changes", () => void this.decide("changes")),
      button("Refuse", "refuse", () => void this.decide("refuse")),
    ];
    if (r.files.length === 0) this.buttons[0].disabled = true;
    actions.append(...this.buttons);
    this.status = el("div", "chappa-pr-status");
    this.status.dataset.role = "status";
    this.body.append(actions, this.status);
  }

  private async showPage(page: number): Promise<void> {
    const r = this.review;
    if (!r || !this.patch || !this.pager) return;
    const pages = Math.max(1, Math.ceil(r.patchLines / Math.max(1, r.pageLines)));
    const at = Math.min(Math.max(0, page), pages - 1);
    let dto: ipc.PushReviewPageDto;
    try {
      dto = await this.api.page(r.reviewId, at);
    } catch (err) {
      this.say(String(err), "bad");
      return;
    }
    if (this.review !== r) return;
    this.pageNo = dto.page;
    this.pager.textContent = `Page ${dto.page + 1} of ${dto.pages} (${r.patchLines} lines)`;
    this.patch.textContent = "";
    for (const line of dto.lines) {
      const span = el("span", "chappa-pr-line", `${visibleText(line)}\n`);
      span.dataset.kind = lineKind(line);
      this.patch.appendChild(span);
    }
  }

  private say(text: string, tone: "ok" | "bad" | "" = ""): void {
    if (!this.status) return;
    this.status.textContent = text;
    this.status.dataset.tone = tone;
  }

  private setBusy(busy: boolean): void {
    this.busy = busy;
    for (const b of this.buttons) b.disabled = busy || (b.dataset.role === "push" && (this.review?.files.length ?? 0) === 0);
  }

  private async push(): Promise<void> {
    const r = this.review;
    if (!r || this.busy || !this.message) return;
    const message = this.message.value;
    if (!message.trim()) {
      this.say("Write a commit message first.", "bad");
      return;
    }
    this.setBusy(true);
    this.say("Committing and pushing…");
    try {
      const pushed = await this.api.push(r.reviewId, message);
      const text = `Pushed ${pushed.commit.slice(0, 8)} to ${visibleText(pushed.branch)}`;
      const notes = pushed.notes.length ? ` (${pushed.notes.join("; ")})` : "";
      this.review = null;
      this.opts.onDone?.(text + notes);
      this.host.classList.remove("open");
      this.opts.onClose();
    } catch (err) {
      const text = String(err);
      if (text.includes("cancelled")) {
        this.say("");
      } else {
        this.say(text, "bad");
        if (text.includes("review it again")) this.offerReload();
      }
    } finally {
      this.setBusy(false);
    }
  }

  /** The change moved after the page opened: a fresh review replaces it. */
  private offerReload(): void {
    if (!this.status) return;
    this.status.appendChild(document.createTextNode(" "));
    this.status.appendChild(button("Review again", "reload", () => void this.load()));
  }

  private async decide(decision: "refuse" | "changes"): Promise<void> {
    if (this.termId === null || this.busy) return;
    const note = this.note?.value ?? "";
    if (decision === "changes" && !note.trim()) {
      this.say("Say what to change in the note first.", "bad");
      return;
    }
    this.setBusy(true);
    try {
      await this.api.decide(this.termId, decision, note);
      this.opts.onDone?.(decision === "changes" ? "Changes requested" : "Push refused");
      this.back();
    } catch (err) {
      this.say(String(err), "bad");
    } finally {
      this.setBusy(false);
    }
  }
}
