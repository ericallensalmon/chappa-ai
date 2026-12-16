// The pull request page: one pull request read in full, inside the app.
//
// A header with the facts (state, author, branches, reviewers and their
// votes, the checks in one line, whether it can merge), then two panes: the
// changed files as a tree (with counts and viewed marks) and, beside it,
// either the overview (the description, the checks, the conversation and
// the threads whose code has changed since) or one file's diff with its
// threads at their lines. The diff has four views, the choice remembered:
// unified (unchanged runs folded, opened a step at a time above or below),
// side by side, changes only, and the whole new file. Long diffs come in
// pages.
//
// Everything on the page is the forge's or the repository's text: it is
// drawn as text with invisible characters made visible, and the description
// and comments go through the app's own markdown subset, which builds no
// links and no images (so nothing loads from elsewhere). Every line carries
// its anchor (path, side, line, blob) in data attributes.
//
// Read-only. It is a drill-in page: one way out, the back arrow at the top
// left (or Escape).

import * as fipc from "./forge_ipc";
import type { CheckDto, DiffPageDto, DiffRowDto, OpenedPrDto, PrFileDto, ThreadDto, ThreadSetDto } from "./forge_ipc";
import { MARKDOWN_CSS, renderMarkdown } from "./markdown";
import { isBackKey, mountPageHeader, type PageHeader } from "./page_header";
import {
  CONTEXT_LINES,
  DIFF_MODES,
  VOTE_TEXT,
  anchorId,
  checksSummary,
  countsText,
  fileTree,
  flattenTree,
  foldRows,
  gapText,
  openGap,
  readDiffMode,
  rowAnchor,
  rowKeys,
  sideAnchor,
  splitRows,
  threadsByLine,
  totalsText,
  wholeFileRows,
  writeDiffMode,
  type DiffMode,
  type LineAnchor,
  type Side,
} from "./pr_page_model";
import { visibleText } from "./visible";

/** The page's commands; tests pass a fake. */
export interface PrPageApi {
  open(url: string): Promise<OpenedPrDto>;
  files(id: string): Promise<PrFileDto[]>;
  diff(id: string, path: string, page: number): Promise<DiffPageDto>;
  threads(id: string): Promise<ThreadSetDto>;
  checks(id: string): Promise<CheckDto[]>;
  setViewed(id: string, path: string, viewed: boolean): Promise<void>;
  close(id: string): Promise<void>;
}

export const tauriPrPage: PrPageApi = {
  open: fipc.prOpen,
  files: fipc.prFiles,
  diff: fipc.prFileDiff,
  threads: fipc.prThreads,
  checks: fipc.prChecks,
  setViewed: fipc.prSetViewed,
  close: fipc.prClose,
};

const STATE_TEXT: Record<fipc.PrDetailDto["state"], string> = {
  open: "Open",
  draft: "Draft",
  merged: "Merged",
  closed: "Closed",
};

const STYLE_ID = "chappa-pr-view-css";
const CSS = `${MARKDOWN_CSS}
.chappa-prv-page{position:fixed;inset:0;z-index:60;display:none;flex-direction:column;overflow:hidden;background:var(--ui-bg);color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);}
.chappa-prv-page.open{display:flex;}
.chappa-prv-header{flex:none;display:flex;align-items:center;gap:8px;padding:12px 26px 8px;border-bottom:1px solid var(--ui-border-subtle);}
.chappa-prv-facts{flex:none;display:flex;flex-wrap:wrap;gap:6px 18px;padding:8px 32px;border-bottom:1px solid var(--ui-border-subtle);color:var(--ui-text-muted);overflow-wrap:anywhere;}
.chappa-prv-fact b{font-weight:600;color:var(--ui-text);}
.chappa-prv-fact[data-tone=bad]{color:var(--ui-danger);}
.chappa-prv-fact[data-tone=ok]{color:var(--ui-ok);}
.chappa-prv-fact[data-tone=warn]{color:var(--ui-warn);}
.chappa-prv-split{flex:1;min-height:0;display:flex;}
.chappa-prv-tree{flex:none;width:300px;overflow:auto;border-right:1px solid var(--ui-border-subtle);padding:8px 0;font:var(--ui-size-caption) var(--ui-font-mono);}
.chappa-prv-node{display:flex;align-items:center;gap:6px;padding:2px 10px;cursor:pointer;white-space:nowrap;border:0;background:none;color:inherit;font:inherit;width:100%;text-align:left;}
.chappa-prv-node:hover,.chappa-prv-node.selected{background:var(--ui-bg-selected);}
.chappa-prv-node[data-dir]{cursor:default;color:var(--ui-text-muted);}
.chappa-prv-node-name{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;}
.chappa-prv-node-counts{color:var(--ui-text-muted);}
.chappa-prv-node[data-viewed] .chappa-prv-node-name{color:var(--ui-text-muted);text-decoration:line-through;}
.chappa-prv-main{flex:1;min-width:0;overflow:auto;padding:12px 24px 24px;display:flex;flex-direction:column;gap:10px;}
.chappa-prv-h{margin:6px 0 0;font-weight:600;font-size:var(--ui-size-caption);color:var(--ui-text-muted);text-transform:uppercase;letter-spacing:.04em;}
.chappa-prv-note{color:var(--ui-warn);overflow-wrap:anywhere;}
.chappa-prv-bar{display:flex;flex-wrap:wrap;align-items:center;gap:8px;}
.chappa-prv-btn{border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;padding:3px 10px;}
.chappa-prv-btn.active{border-color:var(--ui-accent-border);background:var(--ui-bg-selected);color:var(--ui-accent);}
.chappa-prv-btn:disabled{opacity:.5;cursor:default;}
.chappa-prv-diff{font:var(--ui-size-caption) var(--ui-font-mono);border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);overflow:auto;}
.chappa-prv-line{display:grid;grid-template-columns:52px 52px 16px 1fr;white-space:pre;}
.chappa-prv-diff[data-mode=split] .chappa-prv-line{grid-template-columns:52px 1fr 52px 1fr;}
.chappa-prv-diff[data-mode=file] .chappa-prv-line{grid-template-columns:52px 16px 1fr;}
.chappa-prv-num{color:var(--ui-text-muted);text-align:right;padding-right:8px;user-select:none;}
.chappa-prv-text{min-width:0;overflow-wrap:anywhere;white-space:pre-wrap;}
.chappa-prv-diff [data-kind=added]{background:color-mix(in srgb,var(--ui-ok) 14%,transparent);}
.chappa-prv-diff [data-kind=removed]{background:color-mix(in srgb,var(--ui-danger) 14%,transparent);}
.chappa-prv-cell{display:contents;}
.chappa-prv-gap{display:flex;align-items:center;gap:8px;padding:2px 8px;background:var(--ui-bg-sunken);color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-sans);}
.chappa-prv-sep{height:6px;background:var(--ui-bg-sunken);}
.chappa-prv-threads{white-space:normal;font:var(--ui-size-body) var(--ui-font-sans);padding:6px 12px 6px 120px;background:var(--ui-bg-sunken);display:flex;flex-direction:column;gap:6px;}
.chappa-prv-thread{border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);padding:6px 10px;background:var(--ui-bg);}
.chappa-prv-thread[data-resolved]{opacity:.7;}
.chappa-prv-thread-where{color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-mono);}
.chappa-prv-comment{border-top:1px solid var(--ui-border-subtle);padding-top:4px;margin-top:4px;}
.chappa-prv-comment:first-of-type{border-top:0;margin-top:0;}
.chappa-prv-author{font-weight:600;font-size:var(--ui-size-caption);}
.chappa-prv-check[data-state=failure],.chappa-prv-check[data-state=error]{color:var(--ui-danger);}
.chappa-prv-check[data-state=success]{color:var(--ui-ok);}
.chappa-prv-check[data-state=pending]{color:var(--ui-warn);}
.chappa-prv-status{min-height:1.2em;overflow-wrap:anywhere;}
.chappa-prv-status[data-tone=bad]{color:var(--ui-danger);}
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

function button(text: string, role: string, onClick: () => void): HTMLButtonElement {
  const b = el("button", "chappa-prv-btn", text);
  b.type = "button";
  b.dataset.role = role;
  b.addEventListener("click", onClick);
  return b;
}

/** Put a line's anchor on its element. */
export function setAnchor(e: HTMLElement, a: LineAnchor | null): void {
  if (!a) return;
  e.dataset.anchor = anchorId(a);
  e.dataset.side = a.side;
  e.dataset.line = String(a.line);
  if (a.blob) e.dataset.blob = a.blob;
}

export interface PrPageOptions {
  api?: PrPageApi;
  /** The arrow (or Escape) was used. */
  onClose(): void;
}

/** The page. Built once and kept; each `open` shows one pull request. */
export class PrPage {
  readonly host: HTMLDivElement;
  private readonly api: PrPageApi;
  private readonly opts: PrPageOptions;
  private readonly header: PageHeader;
  private readonly facts: HTMLDivElement;
  private readonly tree: HTMLDivElement;
  private readonly main: HTMLDivElement;
  private pr: OpenedPrDto | null = null;
  private files: PrFileDto[] = [];
  private threads: ThreadSetDto | null = null;
  private checks: CheckDto[] | null = null;
  /** The file shown, or null for the overview. */
  private selected: string | null = null;
  private diff: DiffPageDto | null = null;
  private mode: DiffMode = readDiffMode();
  /** Row ranges the person opened in the current diff page. */
  private opened: [number, number][] = [];
  /** Bumped per load, so a slow answer for something left is dropped. */
  private seq = 0;

  constructor(opts: PrPageOptions) {
    injectStyles();
    this.opts = opts;
    this.api = opts.api ?? tauriPrPage;
    this.host = el("div", "chappa-prv-page");
    this.host.tabIndex = -1;
    this.host.setAttribute("role", "region");
    this.host.setAttribute("aria-label", "Pull request");
    this.host.addEventListener("keydown", (e) => {
      if (isBackKey(e) && !(e.target instanceof HTMLInputElement)) {
        e.preventDefault();
        this.back();
      }
    });
    const head = el("div", "chappa-prv-header");
    this.header = mountPageHeader(head, { title: "Pull request", backTo: "PRs", onBack: () => this.back() });
    this.facts = el("div", "chappa-prv-facts");
    this.facts.dataset.role = "facts";
    const split = el("div", "chappa-prv-split");
    this.tree = el("div", "chappa-prv-tree");
    this.tree.dataset.role = "tree";
    this.tree.setAttribute("role", "tree");
    this.main = el("div", "chappa-prv-main");
    this.main.dataset.role = "main";
    split.append(this.tree, this.main);
    this.host.append(head, this.facts, split);
  }

  isOpen(): boolean {
    return this.host.classList.contains("open");
  }

  get openedPr(): OpenedPrDto | null {
    return this.pr;
  }

  /** Show the pull request at `url`; `backTo` names what the arrow returns to. */
  async open(url: string, backTo: string): Promise<void> {
    const seq = ++this.seq;
    this.drop();
    this.header.setTitle("Pull request");
    this.header.setBackTo(backTo);
    this.host.classList.add("open");
    this.host.focus({ preventScroll: true });
    this.facts.textContent = "";
    this.tree.textContent = "";
    this.main.textContent = "";
    this.main.appendChild(el("div", "chappa-prv-status", "Reading the pull request and fetching its changes…"));
    let pr: OpenedPrDto;
    let files: PrFileDto[];
    try {
      pr = await this.api.open(url);
      files = await this.api.files(pr.id);
    } catch (err) {
      if (seq !== this.seq) return;
      this.main.textContent = "";
      const s = el("div", "chappa-prv-status", String(err));
      s.dataset.tone = "bad";
      s.dataset.role = "error";
      this.main.appendChild(s);
      return;
    }
    if (seq !== this.seq) {
      void this.api.close(pr.id).catch(() => undefined);
      return;
    }
    this.pr = pr;
    this.files = files;
    this.header.setTitle(`#${pr.detail.number} ${visibleText(pr.detail.title)}`);
    this.paintFacts();
    this.paintTree();
    this.showOverview();
    void this.loadSide(seq);
  }

  /** Leave the page (the session is dropped). */
  back(): void {
    if (!this.isOpen()) return;
    this.seq++;
    this.host.classList.remove("open");
    this.drop();
    this.opts.onClose();
  }

  private drop(): void {
    if (this.pr) void this.api.close(this.pr.id).catch(() => undefined);
    this.pr = null;
    this.files = [];
    this.threads = null;
    this.checks = null;
    this.selected = null;
    this.diff = null;
  }

  /** Threads and checks come after the page is up. */
  private async loadSide(seq: number): Promise<void> {
    const pr = this.pr;
    if (!pr) return;
    const [threads, checks] = await Promise.allSettled([this.api.threads(pr.id), this.api.checks(pr.id)]);
    if (seq !== this.seq) return;
    this.threads = threads.status === "fulfilled" ? threads.value : { inline: [], outdated: [], general: [] };
    this.checks = checks.status === "fulfilled" ? checks.value : [];
    const errors = [threads, checks].filter((r) => r.status === "rejected").map((r) => String((r as PromiseRejectedResult).reason));
    this.sideErrors = errors;
    this.paintFacts();
    if (this.selected === null) this.showOverview();
    else this.paintDiff();
  }

  private sideErrors: string[] = [];

  private fact(label: string, value: string, tone?: string): HTMLSpanElement {
    const f = el("span", "chappa-prv-fact");
    f.dataset.fact = label;
    if (tone) f.dataset.tone = tone;
    f.appendChild(el("b", "", `${label} `));
    f.appendChild(document.createTextNode(value));
    return f;
  }

  private paintFacts(): void {
    const pr = this.pr;
    if (!pr) return;
    const d = pr.detail;
    this.facts.textContent = "";
    const merge = d.mergeable;
    const mergeTone = merge.state === "conflicts" || merge.state === "blocked" ? "bad" : merge.state === "clean" ? "ok" : undefined;
    const reviewers = d.reviewers.length
      ? d.reviewers
          .map((r) => `${visibleText(r.name)}${r.isGroup ? " (team)" : ""}: ${VOTE_TEXT[r.vote] ?? r.vote}${r.required ? " (required)" : ""}`)
          .join(" · ")
      : "none";
    this.facts.append(
      this.fact("State", STATE_TEXT[d.state] ?? d.state),
      this.fact("Author", visibleText(d.author)),
      this.fact("Branches", `${visibleText(d.sourceBranch)} → ${visibleText(d.targetBranch)}`),
      this.fact("Repository", `${visibleText(d.repo)} on ${d.host}`),
      this.fact("Reviewers", reviewers),
      this.fact("Merge", merge.text, mergeTone),
    );
    if (this.checks) {
      const c = checksSummary(this.checks);
      this.facts.appendChild(this.fact("Checks", c.text, c.tone));
    } else {
      this.facts.appendChild(this.fact("Checks", "reading…"));
    }
  }

  private paintTree(): void {
    this.tree.textContent = "";
    const overview = el("button", "chappa-prv-node", undefined);
    overview.type = "button";
    overview.dataset.role = "overview";
    overview.appendChild(el("span", "chappa-prv-node-name", "Overview"));
    overview.classList.toggle("selected", this.selected === null);
    overview.addEventListener("click", () => this.showOverview());
    this.tree.appendChild(overview);
    this.tree.appendChild(el("div", "chappa-prv-h", totalsText(this.files))).dataset.role = "totals";
    for (const { node, depth } of flattenTree(fileTree(this.files))) {
      const row = el("button", "chappa-prv-node");
      row.type = "button";
      row.style.paddingLeft = `${10 + depth * 14}px`;
      row.setAttribute("role", "treeitem");
      const name = el("span", "chappa-prv-node-name", visibleText(node.name));
      const counts = el("span", "chappa-prv-node-counts", node.file ? countsText(node.file) : `${node.files}`);
      row.append(name, counts);
      if (node.file) {
        const f = node.file;
        row.dataset.path = f.path;
        row.dataset.status = f.status;
        row.title = f.oldPath ? `${f.status}: ${f.oldPath} → ${f.path}` : `${f.status}: ${f.path}`;
        if (f.viewed) row.dataset.viewed = "";
        row.classList.toggle("selected", this.selected === f.path);
        row.addEventListener("click", () => void this.showFile(f.path));
      } else {
        row.dataset.dir = node.path;
        row.disabled = true;
      }
      this.tree.appendChild(row);
    }
  }

  private markSelected(): void {
    for (const b of this.tree.querySelectorAll<HTMLElement>(".chappa-prv-node")) {
      const on = b.dataset.role === "overview" ? this.selected === null : b.dataset.path === this.selected;
      b.classList.toggle("selected", on);
    }
  }

  private threadEl(t: ThreadDto, where?: string): HTMLElement {
    const box = el("div", "chappa-prv-thread");
    box.dataset.thread = t.id;
    if (t.resolved) box.dataset.resolved = "";
    if (where) box.appendChild(el("div", "chappa-prv-thread-where", where));
    for (const c of t.comments) {
      const item = el("div", "chappa-prv-comment");
      item.appendChild(el("div", "chappa-prv-author", `${visibleText(c.author)}${c.created ? ` · ${new Date(c.created).toLocaleString()}` : ""}`));
      item.appendChild(renderMarkdown(c.body));
      box.appendChild(item);
    }
    if (t.status) box.appendChild(el("div", "chappa-prv-thread-where", t.status));
    return box;
  }

  private showOverview(): void {
    const pr = this.pr;
    if (!pr) return;
    this.selected = null;
    this.diff = null;
    this.markSelected();
    this.main.textContent = "";
    for (const n of [...pr.notes, ...this.sideErrors]) {
      this.main.appendChild(el("div", "chappa-prv-note", n)).dataset.role = "note";
    }
    this.main.appendChild(el("h3", "chappa-prv-h", "Description"));
    const desc = renderMarkdown(pr.detail.description.trim() || "No description.");
    desc.dataset.role = "description";
    this.main.appendChild(desc);

    this.main.appendChild(el("h3", "chappa-prv-h", "Checks"));
    const checks = el("div", "");
    checks.dataset.role = "checks";
    if (!this.checks) checks.textContent = "Reading the checks…";
    else if (this.checks.length === 0) checks.textContent = "No checks.";
    for (const c of this.checks ?? []) {
      const line = el("div", "chappa-prv-check", `${c.state} · ${visibleText(c.name)}${c.blocking ? " (required)" : ""}${c.description ? ` — ${visibleText(c.description)}` : ""}`);
      line.dataset.state = c.state;
      checks.appendChild(line);
    }
    this.main.appendChild(checks);

    const t = this.threads;
    this.main.appendChild(el("h3", "chappa-prv-h", "Conversation"));
    const general = el("div", "");
    general.dataset.role = "general";
    if (!t) general.textContent = "Reading the threads…";
    else if (t.general.length === 0) general.textContent = "No comments.";
    for (const th of t?.general ?? []) general.appendChild(this.threadEl(th, th.path ? visibleText(th.path) : undefined));
    this.main.appendChild(general);

    if (t && t.outdated.length) {
      this.main.appendChild(el("h3", "chappa-prv-h", `Outdated threads (${t.outdated.length})`));
      const out = el("div", "");
      out.dataset.role = "outdated";
      for (const th of t.outdated) {
        const line = th.line ?? th.originalLine;
        out.appendChild(this.threadEl(th, `${visibleText(th.path ?? "")}${line ? `:${line}` : ""} (the code has changed since)`));
      }
      this.main.appendChild(out);
    }
  }

  private async showFile(path: string, page = 0): Promise<void> {
    const pr = this.pr;
    if (!pr) return;
    const seq = this.seq;
    this.selected = path;
    this.markSelected();
    let dto: DiffPageDto;
    try {
      dto = await this.api.diff(pr.id, path, page);
    } catch (err) {
      if (seq !== this.seq || this.selected !== path) return;
      this.main.textContent = "";
      const s = el("div", "chappa-prv-status", String(err));
      s.dataset.tone = "bad";
      this.main.appendChild(s);
      return;
    }
    if (seq !== this.seq || this.selected !== path) return;
    this.diff = dto;
    this.opened = [];
    this.paintDiff();
  }

  private setMode(mode: DiffMode): void {
    this.mode = mode;
    writeDiffMode(mode);
    this.paintDiff();
  }

  private async setViewed(f: PrFileDto, on: boolean): Promise<void> {
    const pr = this.pr;
    if (!pr) return;
    try {
      await this.api.setViewed(pr.id, f.path, on);
      f.viewed = on;
    } catch (err) {
      this.say(String(err));
    }
    this.paintTree();
    this.markSelected();
  }

  private say(text: string): void {
    const s = this.main.querySelector<HTMLElement>("[data-role=status]");
    if (s) {
      s.textContent = text;
      s.dataset.tone = "bad";
    }
  }

  private paintDiff(): void {
    const d = this.diff;
    const pr = this.pr;
    if (!d || !pr) return;
    const f = this.files.find((x) => x.path === d.path);
    this.main.textContent = "";
    const head = el("div", "chappa-prv-bar");
    head.appendChild(el("b", "", visibleText(d.path)));
    if (f?.oldPath) head.appendChild(el("span", "", `(from ${visibleText(f.oldPath)})`));
    if (f) {
      head.appendChild(el("span", "chappa-prv-node-counts", countsText(f)));
      const label = el("label", "");
      const box = el("input", "");
      box.type = "checkbox";
      box.checked = f.viewed;
      box.dataset.role = "viewed";
      box.disabled = !pr.diffAvailable;
      box.addEventListener("change", () => void this.setViewed(f, box.checked));
      label.append(box, document.createTextNode(" Viewed"));
      head.appendChild(label);
    }
    this.main.appendChild(head);
    const modes = el("div", "chappa-prv-bar");
    modes.dataset.role = "modes";
    for (const m of DIFF_MODES) {
      const b = button(m.label, `mode-${m.id}`, () => this.setMode(m.id));
      b.classList.toggle("active", m.id === this.mode);
      b.setAttribute("aria-pressed", String(m.id === this.mode));
      modes.appendChild(b);
    }
    if (d.pages > 1) {
      modes.append(
        button("Previous page", "prevPage", () => void this.showFile(d.path, d.page - 1)),
        el("span", "", `Page ${d.page + 1} of ${d.pages} (${d.totalRows} lines)`),
        button("Next page", "nextPage", () => void this.showFile(d.path, d.page + 1)),
      );
      (modes.querySelector("[data-role=prevPage]") as HTMLButtonElement).disabled = d.page === 0;
      (modes.querySelector("[data-role=nextPage]") as HTMLButtonElement).disabled = d.page + 1 >= d.pages;
    }
    this.main.appendChild(modes);
    const status = el("div", "chappa-prv-status");
    status.dataset.role = "status";
    this.main.appendChild(status);
    for (const n of d.notes) this.main.appendChild(el("div", "chappa-prv-note", n)).dataset.role = "note";
    if (d.kind === "binary" || d.kind === "large" || d.kind === "unavailable") return;

    const view = el("div", "chappa-prv-diff");
    view.dataset.role = "diff";
    view.dataset.mode = this.mode;
    view.dataset.path = d.path;
    const byLine = threadsByLine(this.threads?.inline ?? [], d.path);
    const shown = new Set<ThreadDto>();
    const threadsFor = (rows: DiffRowDto[]): ThreadDto[] => {
      const out: ThreadDto[] = [];
      for (const r of rows) for (const k of rowKeys(r)) for (const t of byLine.get(k) ?? []) if (!shown.has(t)) out.push(t);
      for (const t of out) shown.add(t);
      return out;
    };
    const putThreads = (list: ThreadDto[]): void => {
      if (!list.length) return;
      const box = el("div", "chappa-prv-threads");
      box.dataset.role = "threads";
      for (const t of list) box.appendChild(this.threadEl(t));
      view.appendChild(box);
    };
    const rows = d.rows;
    if (this.mode === "file") {
      for (const i of wholeFileRows(rows)) {
        const r = rows[i];
        const line = el("div", "chappa-prv-line");
        line.dataset.kind = r.kind;
        setAnchor(line, rowAnchor(d.path, r, d.oldBlob, d.newBlob));
        line.append(el("span", "chappa-prv-num", String(r.new ?? "")), el("span", "", r.kind === "added" ? "+" : " "), el("span", "chappa-prv-text", this.lineText(r)));
        view.appendChild(line);
        putThreads(threadsFor([r]));
      }
    } else {
      const context = this.mode === "changes" ? 0 : CONTEXT_LINES;
      for (const seg of foldRows(rows, context, this.opened)) {
        if (seg.kind === "gap") {
          view.appendChild(this.mode === "changes" ? this.sep() : this.gapEl(rows, seg));
          continue;
        }
        if (this.mode === "split") {
          for (const pair of splitRows(rows, seg.from, seg.to)) {
            const line = el("div", "chappa-prv-line");
            line.append(this.splitCell(d, pair.left, "left"), this.splitCell(d, pair.right, "right"));
            view.appendChild(line);
            const involved = [pair.left, pair.right].filter((x): x is number => x !== null).map((x) => rows[x]);
            putThreads(threadsFor([...new Set(involved)]));
          }
        } else {
          for (let i = seg.from; i <= seg.to; i++) {
            const r = rows[i];
            const line = el("div", "chappa-prv-line");
            line.dataset.kind = r.kind;
            line.dataset.row = String(d.firstRow + i);
            setAnchor(line, rowAnchor(d.path, r, d.oldBlob, d.newBlob));
            const sign = r.kind === "added" ? "+" : r.kind === "removed" ? "-" : " ";
            line.append(
              el("span", "chappa-prv-num", String(r.old ?? "")),
              el("span", "chappa-prv-num", String(r.new ?? "")),
              el("span", "", sign),
              el("span", "chappa-prv-text", this.lineText(r)),
            );
            view.appendChild(line);
            putThreads(threadsFor([r]));
          }
        }
      }
    }
    if (rows.length === 0) view.appendChild(el("div", "chappa-prv-gap", "No line changes."));
    this.main.appendChild(view);
  }

  private lineText(r: DiffRowDto): string {
    return visibleText(r.text) + (r.cut > 0 ? ` … (${r.cut} more characters)` : "");
  }

  private splitCell(d: DiffPageDto, index: number | null, side: Side): HTMLElement {
    const cell = el("span", "chappa-prv-cell");
    const num = el("span", "chappa-prv-num");
    const text = el("span", "chappa-prv-text");
    if (index !== null) {
      const r = d.rows[index];
      cell.dataset.kind = r.kind;
      setAnchor(cell, sideAnchor(d.path, r, side, d.oldBlob, d.newBlob));
      num.textContent = String((side === "left" ? r.old : r.new) ?? "");
      text.textContent = this.lineText(r);
      num.dataset.kind = r.kind;
      text.dataset.kind = r.kind;
    }
    cell.append(num, text);
    return cell;
  }

  private sep(): HTMLElement {
    const s = el("div", "chappa-prv-sep");
    s.dataset.role = "sep";
    return s;
  }

  private gapEl(rows: readonly DiffRowDto[], gap: { from: number; to: number }): HTMLElement {
    const g = el("div", "chappa-prv-gap");
    g.dataset.role = "gap";
    const open = (dir: "up" | "down" | "all"): void => {
      this.opened.push(openGap(gap, dir));
      this.paintDiff();
    };
    g.append(
      button("More below ↓", "gapDown", () => open("down")),
      el("span", "", gapText(rows, gap)),
      button("More above ↑", "gapUp", () => open("up")),
      button("Show all", "gapAll", () => open("all")),
    );
    return g;
  }
}
