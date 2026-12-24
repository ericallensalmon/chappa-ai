// The Sources tab of the settings pane: every source the app knows (its
// label, where it comes from, its status and last error, the views it
// serves with their freshness), a Trust button that opens the trust dialog
// for a source awaiting review, Detach for attached ones, the per-view hide
// switches, Restart for a launched source that is down, Refresh per trusted
// source and Refresh all (poll now instead of at the next interval), and the
// attach line (address + token file) for a server started elsewhere. A trusted source serving Work also gets its key-match line:
// whether its item keys join pull requests that mention them in a branch
// or title, and the pattern that finds them.
//
// House rules as the rest of the pane: toggles persist immediately through
// the store, which adopts what Rust returns; errors show inline under the
// control that caused them. The trust dialog is the shared confirm dialog
// with the same multi-line list shape the project trust prompt uses.

import { trustDialog } from "./dialog";
import { CHANGED_AGAIN_TEXT, TrustSlots, errorText, isStaleTrust } from "./trust_slots";
import type * as ipc from "./ipc";
import { DEFAULT_KEY_PATTERN, keyPatternError } from "./sources/work_merge";
import { visibleText } from "./visible";
import {
  RAIL_VIEWS,
  VIEW_LABELS,
  isRailView,
  originLabel,
  statusLabel,
  type RailView,
  type Source,
  type SourcesListing,
  type SourcesStore,
} from "./sources_store";
import {
  CHECKBOX_CSS,
  INPUT_CSS,
  SMALL_BTN_CSS,
  helpNote,
  settingsBlock,
  settingsRow,
  settingsSection,
} from "./settings_widgets";
import { asTable, tableCell, tableRow } from "./settings_table";
import { AddSourcePage, type AddSourceDeps } from "./add_source_page";

const NAME_CSS = "min-width:0;overflow-wrap:anywhere;font:var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";
const ORIGIN_CSS = "overflow-wrap:anywhere;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-muted);";
const META_CSS = "overflow-wrap:anywhere;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);";
const ERROR_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-warn);white-space:pre-wrap;overflow-wrap:anywhere;";
const EMPTY_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);padding:2px 0;";
const ATTACH_ROW_CSS = "display:flex;align-items:center;gap:6px;padding:4px 0;flex-wrap:wrap;";
/** Status chip tones: a problem reads amber or red, up reads green, the
 *  rest stays neutral. */
const CHIP_CSS: Record<Source["status"], string> = {
  starting: "color:var(--ui-text-muted);border-color:var(--ui-border-control);",
  needs_review: "color:var(--ui-warn);border-color:var(--ui-warn-border-alt);",
  needs_update: "color:var(--ui-warn);border-color:var(--ui-warn-border-alt);",
  up: "color:var(--ui-ok-strong);border-color:var(--ui-ok-border-alt);",
  down: "color:var(--ui-danger-alt);border-color:var(--ui-danger-border-alt);",
};
const CHIP_BASE_CSS =
  "flex:none;font:var(--ui-size-caption) var(--ui-font-mono);padding:1px 6px;border:1px solid;border-radius:10px;";

export interface SourcesSectionOptions {
  store: SourcesStore;
  /** Where the trust dialog mounts. Defaults to document.body. */
  modalContainer?: HTMLElement;
  /** Restart the process that runs a launched source: the command's own
   *  restart (a project's process, or a workspace command when its
   *  `project_id` is null), with the same rules as its process row, so
   *  content not trusted does not start. Rejects with a message to show.
   *  Without it, no Restart button. */
  restartSource?: (source: Source) => Promise<void>;
  /** What Add source uses (the broker, the projects, the project file).
   *  Without it, no Add source button. */
  addSource?: AddSourceDeps;
}

/** How long a source has been starting, as the status chip says it. Pure. */
export function startingLabel(waitingSinceMs: number | null | undefined, now: number): string {
  if (waitingSinceMs == null) return "Starting";
  const secs = Math.max(0, Math.floor((now - waitingSinceMs) / 1000));
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return `Starting… ${m > 0 ? `${m}m ${String(s).padStart(2, "0")}s` : `${s}s`}`;
}

/** Whether a source gets a Restart button: launched by the app (a command
 *  it can restart) and down. One starting again (a failed start being
 *  retried) already restarts. Pure. */
export function canRestart(source: Source): boolean {
  return source.origin.kind === "launched" && source.status === "down";
}

export class SourcesSection {
  readonly element: HTMLDivElement;
  private readonly store: SourcesStore;
  private readonly restartSource: SourcesSectionOptions["restartSource"];
  private ticker: ReturnType<typeof setInterval> | null = null;
  private readonly modalContainer: HTMLElement;
  private readonly list: HTMLDivElement;
  /** Above the list while a trusted source is in it. */
  private readonly refreshAll: HTMLButtonElement;
  private readonly error: HTMLDivElement;
  private readonly hideToggles = new Map<RailView, HTMLInputElement>();
  private readonly attachAddr: HTMLInputElement;
  private readonly attachFile: HTMLInputElement;
  private readonly attachError: HTMLDivElement;
  private listSig = "\u0000never";
  /** One live trust prompt per source. */
  private readonly trustSlots = new TrustSlots();
  private unsubscribe: (() => void) | null = null;
  private addPage: AddSourcePage | null = null;

  constructor(opts: SourcesSectionOptions) {
    this.store = opts.store;
    this.restartSource = opts.restartSource;
    this.modalContainer = opts.modalContainer ?? document.body;
    this.element = document.createElement("div");
    this.element.className = "chappa-sources-section";

    const sources = settingsSection(
      "Sources",
      {
        line: "Local programs that feed the views. One you have not trusted is given nothing.",
        details:
          "They feed the Work, PRs, Needs you and Environment views. A source is a chappa.yml command with a " +
          "source: key, or a server started elsewhere attached below. The app polls a source only after you have " +
          "reviewed what it asks for.\n\n" +
          "A source the app launches can only read and load what you trusted, the installed packages it reaches " +
          "included, so an install that changes one asks again; a source the app cannot hold to that is trusted by " +
          "its whole folder, or by the smaller folder its source: root names, so any change there asks again.",
      },
    );
    this.list = document.createElement("div");
    this.list.className = "chappa-sources-list";
    asTable(this.list, "sources");
    this.error = document.createElement("div");
    this.error.style.cssText = ERROR_CSS;
    this.error.style.display = "none";
    this.error.dataset.role = "sourcesError";
    const refreshAll = document.createElement("button");
    refreshAll.type = "button";
    refreshAll.textContent = "Refresh all";
    refreshAll.title = "Poll every trusted source now instead of at its next interval";
    refreshAll.style.cssText = `${SMALL_BTN_CSS}align-self:flex-start;`;
    refreshAll.dataset.action = "refreshAllSources";
    refreshAll.addEventListener("click", () => void this.runRefresh(refreshAll, () => this.store.refreshAll()));
    this.refreshAll = refreshAll;
    if (opts.addSource) {
      const deps = opts.addSource;
      const add = document.createElement("button");
      add.type = "button";
      add.textContent = "Add source…";
      add.title = "A source shipped with the app, or one of your own";
      add.style.cssText = `${SMALL_BTN_CSS}align-self:flex-start;`;
      add.dataset.action = "addSource";
      add.addEventListener("click", () => {
        if (this.addPage) return;
        this.addPage = new AddSourcePage({
          deps,
          container: this.modalContainer,
          onClose: () => {
            this.addPage = null;
            add.focus();
          },
          onAttach: () => this.attachAddr.focus(),
        });
      });
      sources.card.appendChild(settingsBlock(add));
    }
    sources.card.appendChild(settingsBlock(this.list, this.error));

    const attachRow = document.createElement("div");
    attachRow.style.cssText = ATTACH_ROW_CSS;
    this.attachAddr = document.createElement("input");
    this.attachAddr.type = "text";
    this.attachAddr.placeholder = "127.0.0.1:7000";
    this.attachAddr.spellcheck = false;
    this.attachAddr.style.cssText = `${INPUT_CSS}flex:0 1 160px;`;
    this.attachAddr.dataset.field = "attachAddr";
    this.attachFile = document.createElement("input");
    this.attachFile.type = "text";
    this.attachFile.placeholder = "Path to its token file";
    this.attachFile.spellcheck = false;
    this.attachFile.style.cssText = `${INPUT_CSS}flex:1 1 240px;`;
    this.attachFile.dataset.field = "attachTokenFile";
    const attachBtn = document.createElement("button");
    attachBtn.type = "button";
    attachBtn.textContent = "Attach";
    attachBtn.style.cssText = SMALL_BTN_CSS;
    attachBtn.dataset.action = "attachSource";
    attachBtn.addEventListener("click", () => void this.attach());
    attachRow.append(this.attachAddr, this.attachFile, attachBtn);
    this.attachError = document.createElement("div");
    this.attachError.style.cssText = ERROR_CSS;
    this.attachError.style.display = "none";
    this.attachError.dataset.role = "attachError";
    sources.card.appendChild(
      settingsBlock(
        helpNote("Attach a source", {
          line: "For a source that runs outside this app: its address and the file with its token.",
          details: "The address must be on this computer (loopback). The file must be readable by you alone.",
        }),
        attachRow,
        this.attachError,
      ),
    );
    this.element.appendChild(sources.element);

    const views = settingsSection(
      "Views",
      {
        line: "Hiding a view removes its tab and stops its notifications; its sources stay.",
        details:
          "Each view has a tab in the activity bar, drawn dimmed until a trusted source serves it; Needs you always " +
          "has something to show, since terminals and agents can need you without any source.\n\n" +
          "Hiding a view keeps its sources, their data and their trust; it stops feeding Needs you.",
      },
    );
    for (const view of RAIL_VIEWS) {
      const toggle = document.createElement("input");
      toggle.type = "checkbox";
      toggle.style.cssText = CHECKBOX_CSS;
      toggle.dataset.view = view;
      toggle.addEventListener("change", () => {
        void this.store.setViewHidden(view, !toggle.checked).catch((e) => this.showError(String(e)));
      });
      this.hideToggles.set(view, toggle);
      views.card.appendChild(settingsRow(`Show ${VIEW_LABELS[view]}`, toggle));
    }
    this.element.appendChild(views.element);

    this.sync(this.store.get());
  }

  /** Called by the pane on open: load, subscribe, follow live changes. */
  activate(): void {
    void this.store.load();
    void this.store.listen();
    this.unsubscribe?.();
    this.unsubscribe = this.store.subscribe((listing) => this.sync(listing));
    // A starting source's chip counts the seconds it has been waiting.
    if (this.ticker === null) this.ticker = setInterval(() => this.tick(), 1000);
  }

  deactivate(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
    if (this.ticker !== null) clearInterval(this.ticker);
    this.ticker = null;
  }

  /** Refresh the elapsed time on every starting source's chip. */
  tick(now = Date.now()): void {
    for (const chip of this.list.querySelectorAll<HTMLElement>("[data-waiting-since]")) {
      chip.textContent = startingLabel(Number(chip.dataset.waitingSince), now);
    }
  }

  private async restart(source: Source): Promise<void> {
    if (!canRestart(source) || !this.restartSource) return;
    try {
      await this.restartSource(source);
      this.showError("");
    } catch (e) {
      this.showError(String(e instanceof Error ? e.message : e));
    }
  }

  dispose(): void {
    this.deactivate();
    this.element.remove();
  }

  private showError(text: string): void {
    this.error.textContent = text;
    this.error.style.display = text ? "" : "none";
  }

  private async attach(): Promise<void> {
    const addr = this.attachAddr.value.trim();
    const file = this.attachFile.value.trim();
    this.attachError.style.display = "none";
    if (!addr || !file) {
      this.attachError.textContent = "Both the address and the token file are needed.";
      this.attachError.style.display = "";
      return;
    }
    try {
      await this.store.attach(addr, file);
      this.attachAddr.value = "";
      this.attachFile.value = "";
    } catch (e) {
      this.attachError.textContent = String(e instanceof Error ? e.message : e);
      this.attachError.style.display = "";
    }
  }

  /** Run a Refresh from `btn`: disabled while asked, an error inline. A
   *  view just polled or polling already is skipped silently; the views'
   *  own "refreshing" shows what runs. */
  private async runRefresh(btn: HTMLButtonElement, run: () => Promise<ipc.RefreshReportDto>): Promise<void> {
    btn.disabled = true;
    try {
      await run();
      this.showError("");
    } catch (e) {
      this.showError(String(e instanceof Error ? e.message : e));
    } finally {
      btn.disabled = false;
    }
  }

  /** Open the trust dialog for `source` and send the answer. The hash shown
   *  is the hash sent, so a manifest that changed meanwhile is refused by
   *  Rust and the next listing brings a fresh prompt. */
  async review(source: Source): Promise<void> {
    const trust = source.trust;
    if (!trust) return;
    // One prompt per source: a manifest that changed while its prompt was
    // open replaces the prompt (see `followOpenPrompts`), and the replaced
    // one answers nothing.
    const ok = await this.trustSlots.ask(source.id, trust.hash, (slot) =>
      // Like every trust prompt: a stray Enter answers "Not now", and Trust
      // waits until the list has been scrolled to its end.
      trustDialog(
        `Trust the source "${visibleText(trust.label)}"? Trusting covers everything listed below; a change to any of it asks again.`,
        { kind: "source", source, trust },
        {
          okLabel: "Trust",
          cancelLabel: "Not now",
          container: this.modalContainer,
          signal: slot.signal,
          notice: slot.changedAgain ? CHANGED_AGAIN_TEXT : undefined,
        },
      ),
    );
    if (ok === null || ok === "superseded") return;
    try {
      await this.store.answerTrust(source.id, ok, trust.hash);
      this.showError("");
    } catch (e) {
      // Refused because the manifest changed meanwhile, and its newer
      // prompt is already up: that prompt asks again, nothing to say.
      if (isStaleTrust(e) && this.trustSlots.hasNewer(source.id, trust.hash)) return;
      this.showError(errorText(e));
    }
  }

  /** Keep each open trust prompt on its source's current manifest: newer
   *  content replaces it, and one with nothing left to decide (trusted,
   *  or the source is gone) closes. */
  private followOpenPrompts(listing: SourcesListing): void {
    for (const id of this.trustSlots.openKeys()) {
      const source = listing.sources.find((s) => s.id === id);
      if (!source) {
        this.trustSlots.close(id);
      } else if (source.status === "needs_review" && source.trust) {
        if (source.trust.hash !== this.trustSlots.openContent(id)) void this.review(source);
      } else {
        this.trustSlots.settle(id, source.trust?.hash ?? "trusted");
      }
    }
  }

  private sync(listing: SourcesListing): void {
    this.followOpenPrompts(listing);
    const hidden = new Set(listing.hiddenViews);
    for (const [view, toggle] of this.hideToggles) toggle.checked = !hidden.has(view);
    const sig = listing.sources
      .map((s) =>
        [
          s.id,
          s.label,
          s.status,
          s.waitingSinceMs ?? "",
          s.lastError ?? "",
          s.trusted ? 1 : 0,
          s.trust?.hash ?? "",
          s.warning ?? "",
          s.promptPolicy,
          JSON.stringify(s.keyMatch ?? null),
          s.trustFolder ?? "",
          s.views.map((v) => [v.name, v.asOf ?? "", v.lastError ?? "", v.refreshing ? 1 : 0, v.hasPayload ? 1 : 0].join(",")).join(";"),
        ].join("\u001f"),
      )
      .join("\u001e");
    if (sig === this.listSig) return;
    this.listSig = sig;
    if (listing.sources.some((s) => s.trusted)) {
      this.list.before(this.refreshAll);
    } else {
      this.refreshAll.remove();
    }
    this.list.textContent = "";
    if (listing.sources.length === 0) {
      const empty = document.createElement("div");
      empty.style.cssText = EMPTY_CSS;
      empty.textContent = "No sources yet. Add source: {} to a chappa.yml command, or attach one below.";
      this.list.appendChild(empty);
      return;
    }
    for (const source of listing.sources) this.list.appendChild(this.row(source));
  }

  private row(source: Source): HTMLDivElement {
    const actions: HTMLElement[] = [];
    const name = document.createElement("span");
    name.style.cssText = NAME_CSS;
    name.textContent = source.version ? `${source.label} ${source.version}` : source.label;
    name.dataset.role = "label";
    const chip = document.createElement("span");
    chip.style.cssText = CHIP_BASE_CSS + CHIP_CSS[source.status];
    chip.textContent = statusLabel(source.status);
    chip.dataset.role = "status";
    if (source.status === "starting" && source.waitingSinceMs != null) {
      chip.dataset.waitingSince = String(source.waitingSinceMs);
      chip.textContent = startingLabel(source.waitingSinceMs, Date.now());
    }
    if (canRestart(source) && this.restartSource) {
      const restartBtn = document.createElement("button");
      restartBtn.type = "button";
      restartBtn.textContent = "Restart";
      restartBtn.style.cssText = SMALL_BTN_CSS;
      restartBtn.dataset.action = "restartSource";
      restartBtn.title = "Restart the command that runs this source";
      restartBtn.addEventListener("click", () => {
        // One press, one restart: the button waits for the one it started.
        restartBtn.disabled = true;
        void this.restart(source).finally(() => {
          restartBtn.disabled = false;
        });
      });
      actions.push(restartBtn);
    }
    if (source.status === "needs_review" && source.trust) {
      const trustBtn = document.createElement("button");
      trustBtn.type = "button";
      trustBtn.textContent = "Review and trust…";
      trustBtn.style.cssText = SMALL_BTN_CSS;
      trustBtn.dataset.action = "trustSource";
      trustBtn.addEventListener("click", () => void this.review(source));
      actions.push(trustBtn);
    }
    if (source.trusted) {
      // How this source's agent prompts are shown before they run: once
      // per action (the default) or before every run.
      const policy = document.createElement("select");
      policy.style.cssText = SMALL_BTN_CSS;
      policy.dataset.action = "promptPolicy";
      policy.title = "When a prompt this source wrote is shown before an agent runs with it";
      for (const [value, label] of [["first_time", "Show prompts: first time only"], ["always", "Show prompts: always"]] as const) {
        const opt = document.createElement("option");
        opt.value = value;
        opt.textContent = label;
        policy.appendChild(opt);
      }
      policy.value = source.promptPolicy;
      policy.addEventListener("change", () => {
        void this.store.setPromptPolicy(source.id, policy.value as Source["promptPolicy"]).catch((e) => this.showError(String(e)));
      });
      actions.push(policy);
    }
    if (source.trusted && source.status !== "needs_update" && source.views.length > 0) {
      // Poll it now; a view polling already is joined, not asked twice.
      const refreshBtn = document.createElement("button");
      refreshBtn.type = "button";
      refreshBtn.style.cssText = SMALL_BTN_CSS;
      refreshBtn.dataset.action = "refreshSource";
      refreshBtn.title = "Poll this source now instead of at its next interval";
      const busy = source.views.some((v) => v.refreshing);
      refreshBtn.textContent = busy ? "Refreshing…" : "Refresh";
      refreshBtn.addEventListener("click", () => void this.runRefresh(refreshBtn, () => this.store.refresh(source.id)));
      actions.push(refreshBtn);
    }
    if (source.origin.kind === "attached") {
      const detachBtn = document.createElement("button");
      detachBtn.type = "button";
      detachBtn.textContent = "Detach";
      detachBtn.style.cssText = SMALL_BTN_CSS;
      detachBtn.dataset.action = "detachSource";
      detachBtn.addEventListener("click", () => {
        void this.store.detach(source.id).catch((e) => this.showError(String(e)));
      });
      actions.push(detachBtn);
    }
    const row = tableRow(tableCell("name", name), tableCell("status", chip), tableCell("actions", ...actions));
    row.classList.add("chappa-source-row");
    row.dataset.sourceId = source.id;
    row.dataset.status = source.status;

    const origin = document.createElement("div");
    origin.style.cssText = ORIGIN_CSS;
    origin.textContent = originLabel(source);
    origin.dataset.role = "origin";
    row.appendChild(origin);

    if (source.trustFolder) {
      // The folder its trust covers: an edit there asks again.
      const folder = document.createElement("div");
      folder.style.cssText = ORIGIN_CSS;
      folder.textContent = source.trustFolder;
      folder.dataset.role = "trustFolder";
      row.appendChild(folder);
    }

    if (source.trusted && source.views.some((v) => v.name === "work")) row.appendChild(this.keyMatchLine(source));

    if (source.lastError) {
      const err = document.createElement("div");
      err.style.cssText = ERROR_CSS;
      err.textContent = source.lastError;
      err.dataset.role = "lastError";
      row.appendChild(err);
    }
    if (source.warning) {
      const warn = document.createElement("div");
      warn.style.cssText = ERROR_CSS;
      warn.textContent = source.warning;
      warn.dataset.role = "warning";
      row.appendChild(warn);
    }
    if (source.views.length > 0) {
      const views = document.createElement("div");
      views.style.cssText = META_CSS;
      views.dataset.role = "views";
      views.textContent = source.views
        .map((v) => {
          const label = isRailView(v.name) ? VIEW_LABELS[v.name] : v.name;
          const when = v.refreshing ? "refreshing" : v.asOf ? `as of ${v.asOf}` : v.hasPayload ? "cached" : "no data yet";
          return `${label}: ${when}${v.lastError ? ` (${v.lastError})` : ""}`;
        })
        .join(" · ");
      row.appendChild(views);
    }
    return row;
  }

  /** The key-match switch and pattern of a source serving Work. The pattern
   *  is checked here before it is stored; a blank one is the default. */
  private keyMatchLine(source: Source): HTMLElement {
    const rule = source.keyMatch ?? { enabled: true, pattern: null };
    const line = document.createElement("div");
    line.style.cssText = ATTACH_ROW_CSS;
    line.dataset.role = "keyMatch";
    const label = document.createElement("label");
    label.style.cssText = "display:flex;align-items:center;gap:6px;font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-secondary);";
    const toggle = document.createElement("input");
    toggle.type = "checkbox";
    toggle.style.cssText = CHECKBOX_CSS;
    toggle.checked = rule.enabled;
    toggle.dataset.action = "keyMatch";
    label.append(toggle, document.createTextNode("Join PRs that name an item key in their branch or title"));
    const pattern = document.createElement("input");
    pattern.type = "text";
    pattern.style.cssText = INPUT_CSS + "width:180px;font-family:var(--ui-font-mono);";
    pattern.placeholder = DEFAULT_KEY_PATTERN;
    pattern.value = rule.pattern ?? "";
    pattern.disabled = !rule.enabled;
    pattern.dataset.action = "keyPattern";
    pattern.title = "Finds candidate keys (case-sensitive); a PR joins an item only when what it finds is exactly the item's key, as a whole word";
    const err = document.createElement("span");
    err.style.cssText = ERROR_CSS;
    err.dataset.role = "keyPatternError";
    const save = (): void => {
      const why = keyPatternError(pattern.value);
      err.textContent = why ?? "";
      if (why) return;
      const text = pattern.value.trim();
      void this.store.setKeyMatch(source.id, toggle.checked, text === "" ? null : text).catch((e) => this.showError(String(e)));
    };
    toggle.addEventListener("change", save);
    pattern.addEventListener("change", save);
    line.append(label, pattern, err);
    return line;
  }
}
