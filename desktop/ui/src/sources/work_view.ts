// The Work page: the items of every trusted source serving `work`, the
// active one pinned on top, the rest grouped by status (Done folded), with
// an "Assigned to me" switch and a text filter. Each item is one row of an
// aligned table (key, title, tracker status, the local workflow's status,
// branches and PRs, reporter and age); cells wrap rather than truncate, a
// group's header is one compact line whose fold is remembered, and a row's
// only inline controls are "Open" (its link), a copy button and a "⋯" menu
// with every action Rust judged for it, asked for when the menu opens. A
// right-click on a row, or its copy button, copies its key, title or link
// (`copy_menu.ts`). Clicking a row
// opens its detail beside the list on a wide window (the table keeps its
// key, title and status columns), or in place of the list on a
// narrow one: every field, the item's actions, its local workflow block and
// its sections. The detail's header starts with the shared back arrow; on a
// narrow window it is the page's only header (the view's own is hidden), so
// there is one way back. A `panel` action opens the source's drill-in page
// over the whole view.
//
// One item can be fed by several sources (a tracker owns the row, a
// workspace source adds its folder, status and actions): the row merges
// them (`work_merge.ts`), and the detail shows each source's actions and
// sections under its own name, after the item's banners. Actions other
// sources offer on the row ("Start work") show there too, under theirs.
// A row with banners carries a dot of their worst tone.
//
// A row a stack's data-safety block covers (its bound item, or any row whose
// folder is inside a covered folder) wears an "agents blocked — data safety"
// badge, and its detail opens with a banner that leads to Environment, where
// the block is checked again or acknowledged. Its agent buttons are disabled
// by Rust's own verdict, with the reason.
//
// A work item can have a project of its own: the row's menu and the detail
// offer "Create project" (a folder named after the key, in the folder
// Settings names, added as a project) or, once a project has that folder,
// "Open project". Rust judges which, and whether the key can be a folder
// name at all; the app runs it and switches to the project.
//
// A source may shape the page (`view_layout.ts`): buttons in its header
// (the view's own actions), a table of the columns it declares in place of
// the built-in one (sortable, rows still opening the detail), and up to two
// item actions drawn on every row beside Open. Each is judged by Rust and
// run like any other action.
//
// Built like the other source pages: the app hands it the payloads on every
// change, and rows are keyed and repainted only when their content changed,
// so a poll that changed one item touches one row and focus survives.

import type * as ipc from "../ipc";
import { mountPageHeader } from "../page_header";
import { blockedBanner, markDataSafety } from "./data_safety";
import { formatAgo } from "../record_pane";
import { paintLinkedText } from "./issue_links";
import { LocalStatusBlock } from "./local_status";
import type { ActionTarget } from "./needs_you";
import { withPanels, type PanelPage } from "./panel_view";
import type { Chip, NeedsUpdate, PrRow, ViewPayload } from "./prs_model";
import { SectionsBlock, paintBanners, type SectionsContext } from "./sections";
import {
  ActionsCell,
  type CellTarget,
  RowMenu,
  ViewFrame,
  chipEl,
  columnsHead,
  groupHead,
  openButton,
  openChecked,
  paintEmpty,
  placeAt,
  readFold,
  rowClickOpens,
  shortAge,
  truncate,
  writeFold,
  type MenuEntry,
  type SourceViewDeps,
} from "./view_common";
import { CopyMenu, type CopyData, type CopyRow } from "./copy_menu";
import { workItemActionTargets, type ItemActionTarget, type KeyMatchRule, type MergeSource } from "./work_merge";
import type { ReadCell, SortState } from "./table";
import type { SectionTone } from "./types";
import {
  LIST_LAYOUT,
  NARROW_COLUMNS,
  injectViewLayoutStyles,
  cellLink,
  dateCell,
  gridColumns,
  headerTargets,
  layoutHead,
  layoutRow,
  linkCell,
  nextSort,
  offeredPrimary,
  paintLayoutRow,
  primaryOf,
  rowCells,
  shownLayout,
  sortByCells,
  textCell,
  type LayoutRow,
  type ViewLayout,
} from "./view_layout";
import { buildWorkModel, type WorkContribution, type WorkFilter, type WorkGroup, type WorkGroupId, type WorkModel, type WorkPrChip, type WorkRow } from "./work_model";
import { automationChipEl, type AutomationRowLinks } from "../automation/row_chip";

export interface WorkViewDeps extends SourceViewDeps {
  /** Open another view at an item (a PR chip → the PRs view); false when
   *  that view is not available. */
  openView(view: string, key: string): boolean;
  /** A work item's own project: what its entry does now, and running it
   *  (asks for the folder on first use, creates or finds the project,
   *  switches to it). Absent: no entry. */
  itemProject?: ItemProjectDeps;
  /** "Start work from text…": the header button's action (reads the
   *  clipboard into the dialog). Absent: no button. */
  startFromText?: () => void;
  /** The automation run an item's row links to (its chip). Absent: none. */
  automation?: AutomationRowLinks;
}

export interface ItemProjectDeps {
  state(key: string): Promise<ipc.WorkItemProjectDto>;
  run(key: string): void;
}

/** The entry's label: Open once a project has the item's folder, else
 *  Create (unknown counts as Create; running it asks Rust again). */
export function itemProjectLabel(state: ipc.WorkItemProjectDto | null): string {
  return state?.state === "open" ? "Open project" : "Create project";
}

/** The entry's tooltip: where the project is, or why there is none. */
export function itemProjectTitle(state: ipc.WorkItemProjectDto | null): string {
  if (!state) return "";
  switch (state.state) {
    case "unset":
      return "Asks for the folder for work item projects first";
    case "refused":
      return state.reason;
    case "open":
      return `Switch to ${state.project.name} (${state.folder})`;
    case "add":
      return `Add ${state.folder} as a project`;
    case "create":
      return `Create ${state.folder} and add it as a project`;
  }
}

export interface WorkViewInput {
  /** The `work` payloads of the trusted sources serving it. */
  payloads: ViewPayload[];
  needsUpdate: NeedsUpdate[];
  /** The PRs view's row ids: a PR chip found here opens in that view. */
  loadedPrs: ReadonlySet<string>;
  /** Labels of the trusted sources serving Work (empty: none does). */
  servedBy: string[];
  /** Why no source serves it, when none does (`unservedText`). Absent:
   *  the general line. */
  unserved?: string;
  /** Bumped per source whenever its payload was re-read. */
  versions: Record<string, number>;
  /** The listed sources in the Settings order: whose `ref` is whose, why an
   *  owner is missing, the item actions they offer, their key-match rules.
   *  Absent: every source stands alone and offers nothing on others' rows. */
  sources?: readonly MergeSource[];
  /** The PRs view's rows, joined to work rows by branch and key. */
  prRows?: readonly PrRow[];
  /** The data-safety blocks in force (Rust's `data_safety_state`). */
  dataSafety?: readonly ipc.DataSafetyBlockDto[];
}

/** Each source's key-match rule, by registry id (absent = the default). */
export function keyMatchOf(sources: readonly MergeSource[] | undefined): (sourceId: string | null) => KeyMatchRule | null {
  return (sourceId) => (sourceId === null ? null : (sources?.find((s) => s.id === sourceId)?.keyMatch ?? null));
}

export const WORK_VIEW_CSS = `
.chappa-work-filters{display:flex;align-items:center;gap:8px;}
.chappa-work-assigned{border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:3px 10px;}
.chappa-work-assigned[aria-pressed="true"]{background:var(--ui-bg-selected);color:var(--ui-text-strong);border-color:var(--ui-border-strong);}
.chappa-work-assigned:disabled{opacity:0.5;cursor:default;}
.chappa-work-search{width:200px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-sunken);color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-sans);padding:3px 8px;}
.chappa-work-split{display:flex;gap:16px;min-height:0;}
.chappa-work-list{flex:1 1 auto;min-width:0;}
.chappa-work-detail{display:none;flex:0 0 42%;min-width:0;border-left:1px solid var(--ui-border-subtle);padding-left:16px;}
.chappa-work-split.has-detail .chappa-work-detail{display:block;}
/* The details stay in view beside a long list and scroll on their own: a row
   far down the list opens them where the person is looking, not at the top. */
.chappa-work-split.has-detail{align-items:flex-start;}
.chappa-work-split.has-detail .chappa-work-detail{position:sticky;top:0;max-height:calc(100vh - 110px);overflow-y:auto;overscroll-behavior:contain;}
@media (max-width: 900px){
  .chappa-work-split.has-detail .chappa-work-list{display:none;}
  .chappa-work-split.has-detail .chappa-work-detail{flex:1 1 auto;border-left:0;padding-left:0;position:static;max-height:none;overflow-y:visible;}
  .chappa-source-view.detail-open > .chappa-sv-header{display:none;}
  .chappa-source-view.detail-open .chappa-sv-banners,.chappa-source-view.detail-open .chappa-sv-errors,
  .chappa-source-view.detail-open .chappa-sv-notices,.chappa-source-view.detail-open .chappa-work-banners{display:none;}
}
.chappa-source-view[data-view="work"] .chappa-dt{--dt-cols:minmax(78px,.8fr) minmax(200px,3fr) minmax(80px,.9fr) minmax(90px,1fr) minmax(120px,1.6fr) minmax(64px,.7fr) var(--dt-acts-w,98px);}
.chappa-work-split.has-detail .chappa-dt{--dt-cols:minmax(70px,.8fr) minmax(160px,3fr) minmax(76px,.9fr) var(--dt-acts-w,98px);}
.chappa-work-split.has-detail .chappa-work-c-flow,.chappa-work-split.has-detail .chappa-work-c-branch,.chappa-work-split.has-detail .chappa-work-c-from{display:none;}
.chappa-work-keyline{display:flex;align-items:center;gap:5px;}
.chappa-work-key{font:600 var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-secondary);}
.chappa-work-active{text-transform:uppercase;}
.chappa-work-active[hidden]{display:none;}
.chappa-work-branches:empty{display:none;}
.chappa-work-pr{cursor:pointer;background:none;}
.chappa-work-pr:hover{border-color:var(--ui-accent);}
.chappa-work-detail-head{display:flex;align-items:center;gap:8px;margin:2px 0 10px 0;}
.chappa-work-detail-title{font:600 var(--ui-size-title) var(--ui-font-sans);color:var(--ui-text-strong);white-space:normal;overflow-wrap:anywhere;}
.chappa-work-fields{display:grid;grid-template-columns:max-content 1fr;gap:3px 12px;margin-bottom:10px;font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-work-field-name{color:var(--ui-text-muted);}
.chappa-work-field-value{color:var(--ui-text);min-width:0;overflow-wrap:anywhere;display:flex;flex-wrap:wrap;gap:4px;align-items:center;}
.chappa-work-detail .chappa-sv-actions{margin-bottom:10px;}
.chappa-work-dot{flex:none;width:8px;height:8px;border-radius:50%;background:var(--ui-accent);}
.chappa-work-dot[data-tone="warn"]{background:var(--ui-warn);}
.chappa-work-dot[data-tone="bad"]{background:var(--ui-danger);}
.chappa-work-dot[hidden]{display:none;}
.chappa-work-detail-banners:empty{display:none;}
.chappa-work-detail-safety:empty{display:none;}
.chappa-work-safety-open{align-self:flex-start;margin-top:4px;border:1px solid var(--ui-bad-border);border-radius:5px;background:var(--ui-bad-bg-strong);color:var(--ui-bad-fg);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:2px 10px;}
.chappa-work-detail-banners{margin-bottom:10px;}
.chappa-work-project-bar{display:flex;gap:4px;margin-bottom:10px;}
.chappa-work-project-bar[hidden]{display:none;}
.chappa-work-from{margin:12px 0 6px;font:600 var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-muted);text-transform:uppercase;letter-spacing:.04em;}
.chappa-work-from[hidden]{display:none;}
.chappa-work-pr[data-how="branch"],.chappa-work-pr[data-how="key in branch"],.chappa-work-pr[data-how="key in title"]{border-style:dashed;}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = WORK_VIEW_CSS;
  document.head.appendChild(el);
  injectViewLayoutStyles();
}

/** The empty-state line: why there is nothing to show. */
export function workEmptyText(input: WorkViewInput, model: WorkModel, filter: WorkFilter): string {
  if (input.servedBy.length === 0) {
    return input.unserved ?? "No trusted source serves work items. Add one as a source command in a project's chappa.yml, or attach one in Settings ▸ Sources.";
  }
  if (!model.hasData) return `Waiting for the first answer from ${input.servedBy.join(", ")}.`;
  if (model.all.length === 0) return "No work items.";
  if (filter.text.trim() !== "") return "No item matches the filter.";
  return "Nothing is assigned to you. Switch off “Assigned to me” to see every item.";
}

/** The age of a timestamp ("3 h ago"), or null when it cannot be read. */
function ago(utc: string | null, now: number): string | null {
  const ms = utc ? Date.parse(utc) : NaN;
  return Number.isFinite(ms) ? formatAgo(ms, now) : null;
}

/** The row's second line: type · priority · parent · reporter · touched. */
export function workMeta(row: WorkRow, now: number): string {
  const touched = ago(row.lastTouchedUtc, now);
  return [
    row.type,
    row.priority ? `${row.priority} priority` : null,
    row.parent ? `in ${row.parent.key}` : null,
    row.reporter ? `from ${row.reporter.isMe ? "me" : row.reporter.name}` : null,
    touched ? `touched ${touched}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

const targetOf = (row: WorkRow): ActionTarget => ({ sourceId: row.sourceId, sourceLabel: row.sourceLabel, view: "work", key: row.key });

/** A contributor's actions: under its own key, only its own ids. */
const contributionTarget = (c: WorkContribution, ids: readonly string[] = c.actionIds): ActionTarget & { only: readonly string[] } => ({
  sourceId: c.sourceId,
  sourceLabel: c.sourceLabel,
  view: "work",
  key: c.key,
  only: ids,
});

/** {@link contributionTarget} with its ▾ menus, for an item's button bar
 *  (a row's "⋯" menu lists everything flat). */
const barTarget = (c: WorkContribution, ids: readonly string[]): CellTarget =>
  c.menus ? { ...contributionTarget(c, ids), menus: c.menus } : contributionTarget(c, ids);

/** A contributor's action ids without the moves its local status block
 *  draws (`localStatus.allowed`), when the status is that contributor's:
 *  a move shows once, in the status block. */
export function idsWithoutMoves(row: WorkRow, c: WorkContribution): string[] {
  const from = row.localStatusFrom?.sourceId ?? row.sourceId;
  if (c.sourceId !== from) return c.actionIds;
  const moves = new Set((row.localStatus?.allowed ?? []).map((m) => m.id));
  return c.actionIds.filter((id) => !moves.has(id));
}

/** Every target of a row's action cell: each contributor's own actions
 *  (without the moves of the status block), then the item actions other
 *  sources offer on it. */
export function rowTargets(row: WorkRow, sources: readonly MergeSource[] | undefined): (ActionTarget & { only?: readonly string[] })[] {
  const own = row.contributions
    .map((c) => ({ c, ids: idsWithoutMoves(row, c) }))
    .filter(({ ids }) => ids.length > 0)
    .map(({ c, ids }) => contributionTarget(c, ids));
  return [...own, ...(sources ? workItemActionTargets(row, sources) : [])];
}

/** The version a row's actions are cached under: every source it asks. */
function versionOf(sourceIds: readonly string[], versions: Record<string, number>): string {
  return [...new Set(sourceIds)].map((id) => `${id}:${versions[id] ?? 0}`).join(",");
}

interface GroupRefs {
  el: HTMLElement;
  head: ReturnType<typeof groupHead>;
  rows: HTMLElement;
  sig: string;
}

interface RowRefs {
  el: HTMLElement;
  dot: HTMLElement;
  key: HTMLElement;
  active: HTMLElement;
  title: HTMLButtonElement;
  meta: HTMLElement;
  chips: HTMLElement;
  status: HTMLElement;
  flow: HTMLElement;
  flowFrom: HTMLElement;
  branches: HTMLElement;
  prs: HTMLElement;
  from: HTMLElement;
  age: HTMLElement;
  open: HTMLButtonElement;
  copy: HTMLButtonElement;
  more: HTMLButtonElement;
  /** The row's primary actions, beside Open. */
  primary: ActionsCell;
  sig: string;
  row: WorkRow | null;
}

/** A row of a source-declared table layout. */
interface LayoutRowRefs {
  lr: LayoutRow;
  open: HTMLButtonElement;
  copy: HTMLButtonElement;
  more: HTMLButtonElement;
  primary: ActionsCell;
  row: WorkRow | null;
}

/** The width of the actions column while rows carry primary actions. */
export const PRIMARY_ACTS_WIDTH = "minmax(174px,274px)";

const SECTION_TONES: Record<string, SectionTone | undefined> = { ok: "ok", warn: "warn", bad: "bad", muted: "muted" };

/** A chip as a table cell (an info chip has no tone of its own). */
const chipCell = (c: Chip | null | undefined): ReadCell | null => (c ? textCell(c.text, SECTION_TONES[c.tone]) : null);

/**
 * The fields of a work row a table column can name by key. The row's own
 * `cells` come first (see `rowCells`); these fill the rest.
 */
export function workBuiltinCells(row: WorkRow): Record<string, ReadCell | null> {
  const flow = workFlow(row);
  const reporter = row.reporter ? (row.reporter.isMe ? "me" : row.reporter.name) : null;
  return {
    key: textCell(row.key),
    title: textCell(row.hasTitle ? row.title : "(no title)"),
    type: textCell(row.type),
    status: chipCell(row.statusChip),
    localStatus: chipCell(flow?.chip),
    priority: textCell(row.priority),
    labels: textCell(row.labels.join(", ")),
    parent: textCell(row.parent?.key),
    reporter: textCell(reporter),
    assignedToMe: textCell(row.assignedToMe ? "yes" : null),
    active: textCell(row.active ? "active" : null, "ok"),
    created: dateCell(row.created),
    lastTouchedUtc: dateCell(row.lastTouchedUtc),
    url: linkCell(row.url),
    folder: textCell(row.folder),
    branches: textCell(row.branches.map((b) => `${b.repo}: ${b.branch}`).join(", ")),
    prs: textCell(row.prs.map((p) => p.text).join(", ")),
    source: textCell(row.contributions.length > 1 ? row.contributions.map((c) => c.sourceLabel).join(", ") : row.sourceLabel),
  };
}

/** The `cells` the row's sources sent, the first source's winning. */
export function workOwnCells(row: WorkRow): Record<string, unknown> {
  // No prototype: a sent `__proto__` key is a key like any other.
  const out = Object.create(null) as Record<string, unknown>;
  for (const c of [...row.contributions].reverse()) {
    const cells = c.cells;
    if (!cells || typeof cells !== "object" || Array.isArray(cells)) continue;
    for (const [k, v] of Object.entries(cells)) out[k] = v;
  }
  return out;
}

/** The targets of a row's primary buttons: each source feeding it, only
 *  the primary ids its Work view declares that the row carries. */
export function workPrimaryTargets(row: WorkRow, sources: readonly MergeSource[] | undefined): (ActionTarget & { only: readonly string[] })[] {
  return row.contributions
    .map((c) => ({ c, only: offeredPrimary(primaryOf(sources, c.sourceId, "work"), c.actionIds) }))
    .filter(({ only }) => only.length > 0)
    .map(({ c, only }) => contributionTarget(c, only));
}

/** The table's columns, in order (the last, unlabelled, holds the row's
 *  Open and its "⋯"). */
export const WORK_COLUMNS = ["KEY", "TITLE", "STATUS", "WORKFLOW", "BRANCH / REPOS", "FROM", ""];

/** Where a group's fold is remembered. */
export const workGroupFoldKey = (groupId: string): string => `work-group:${groupId}`;

export class WorkView {
  private readonly frame: ViewFrame;
  private readonly assignedBtn: HTMLButtonElement;
  private readonly search: HTMLInputElement;
  private readonly bannersEl: HTMLElement;
  private readonly split: HTMLElement;
  private readonly list: HTMLElement;
  private readonly detail: WorkDetail;
  /** The deps every part of the page uses: panels stack over this view. */
  private readonly ui: WorkViewDeps;
  private readonly groups = new Map<WorkGroupId, GroupRefs>();
  private readonly rows = new Map<string, RowRefs>();
  /** Rows of a source-declared table layout (kept apart from the list's). */
  private readonly lrows = new Map<string, LayoutRowRefs>();
  private readonly table: HTMLElement;
  /** The built-in column header (the list layout's). */
  private readonly listHead: HTMLElement;
  private layout: ViewLayout = LIST_LAYOUT;
  private layoutSig = "";
  /** The order picked from a sortable header; undefined = the layout's own. */
  private sort: SortState | null | undefined = undefined;
  private readonly body: HTMLElement;
  private readonly menu: RowMenu;
  private readonly copy: CopyMenu;
  /** The filters, kept for the session: null = the default. */
  private readonly filter: WorkFilter = { assignedOnly: null, text: "" };
  private selected: string | null = null;
  private focused: string | null = null;
  /** Bumped by every menu request: an answer about the item's project
   *  that arrives after a newer request (or after the page left) opens
   *  nothing. */
  private menuAsk = 0;
  /** A focus asked for before the data arrived. */
  private pendingFocus: string | null = null;
  private input: WorkViewInput | null = null;
  private model: WorkModel | null = null;

  constructor(private readonly deps: WorkViewDeps) {
    injectStyles();
    this.frame = new ViewFrame("Work", "work", () => deps.onClose(), deps.refresh ? () => deps.refresh!() : undefined);
    this.ui = withPanels(() => this.frame, deps);
    // Escape closes an open detail before it leaves the view.
    this.frame.setInnerBack(() => {
      if (this.selected === null) return false;
      this.select(null);
      return true;
    });
    const filters = document.createElement("div");
    filters.className = "chappa-work-filters";
    this.assignedBtn = document.createElement("button");
    this.assignedBtn.type = "button";
    this.assignedBtn.className = "chappa-work-assigned";
    this.assignedBtn.textContent = "Assigned to me";
    this.assignedBtn.addEventListener("click", () => {
      this.filter.assignedOnly = !(this.model?.assignedOnly ?? false);
      this.paint();
    });
    this.search = document.createElement("input");
    this.search.type = "search";
    this.search.className = "chappa-work-search";
    this.search.placeholder = "Filter by key, title or label";
    this.search.setAttribute("aria-label", "Filter work items");
    this.search.addEventListener("input", () => {
      this.filter.text = this.search.value;
      this.paint();
    });
    // Escape in the box clears it rather than leaving the page.
    this.search.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && this.search.value !== "") {
        e.stopPropagation();
        this.search.value = "";
        this.filter.text = "";
        this.paint();
      }
    });
    filters.append(this.assignedBtn, this.search);
    if (deps.startFromText) {
      const fromText = document.createElement("button");
      fromText.type = "button";
      fromText.className = "chappa-work-assigned chappa-work-from-text";
      fromText.textContent = "From text…";
      fromText.title = "Start work from text: find work items in the clipboard's text, or draft a reply to it";
      fromText.addEventListener("click", () => deps.startFromText?.());
      filters.appendChild(fromText);
    }
    this.frame.headerSlot.appendChild(filters);
    this.bannersEl = document.createElement("div");
    this.bannersEl.className = "chappa-work-banners";
    this.split = document.createElement("div");
    this.split.className = "chappa-work-split";
    this.list = document.createElement("div");
    this.list.className = "chappa-work-list";
    this.table = document.createElement("div");
    this.table.className = "chappa-dt";
    this.table.setAttribute("role", "table");
    this.body = document.createElement("div");
    this.body.className = "chappa-dt-body";
    this.listHead = columnsHead(WORK_COLUMNS);
    this.table.append(this.listHead, this.body);
    this.list.appendChild(this.table);
    this.menu = new RowMenu(this.frame.host, this.ui);
    this.copy = new CopyMenu(this.frame.host, this.ui);
    this.detail = new WorkDetail(this.ui, () => this.select(null));
    this.split.append(this.list, this.detail.el);
    this.frame.content.append(this.bannersEl, this.split);
  }

  get host(): HTMLElement {
    return this.frame.host;
  }

  /** Where the app puts its source selector. */
  get pickerSlot(): HTMLElement {
    return this.frame.picker;
  }

  /** Back on screen: pages drilled into that show something gone (or a
   *  source that left) give way to the view's top. */
  dropStale(sourceLive: (sourceId: string) => boolean): void {
    this.frame.dropStale(sourceLive);
  }

  /** The header's Refresh, from the keyboard (F5). */
  refreshNow(): Promise<void> {
    return this.frame.refreshNow();
  }

  /** Forget where the view was left: its top shows next time. */
  resetPlace(): void {
    this.frame.clearSubpages();
    if (this.selected !== null) this.select(null);
  }

  get active(): boolean {
    return this.frame.active;
  }

  /** The row whose detail is open (`<sourceId>|<key>`), or null. */
  get selectedId(): string | null {
    return this.selected;
  }

  /** The panel page on screen, or null. */
  get openPanelPage(): PanelPage | null {
    const pages = this.frame.subpages;
    return (pages[pages.length - 1] as PanelPage | undefined) ?? null;
  }

  setActive(active: boolean): void {
    if (!active) {
      this.menuAsk++;
      this.menu.close();
      this.copy.close();
    }
    this.frame.setActive(active);
  }

  /** Where the view's arrow returns. */
  setBackTo(where: string): void {
    this.frame.setBackTo(where);
  }

  update(input: WorkViewInput): void {
    this.input = input;
    this.paint();
    if (this.pendingFocus !== null && this.model?.hasData) {
      const key = this.pendingFocus;
      this.pendingFocus = null;
      if (!this.focus(key)) this.deps.say(`${key} is not in the Work list.`, "error");
    }
  }

  /**
   * Bring the item `key` into view: clear what filters hide it, unfold its
   * group, open its detail, scroll to it and mark it. Answers whether it was
   * found; asked before the first payload arrived, it waits for it (and
   * answers true).
   */
  focus(key: string): boolean {
    const model = this.model;
    if (!model?.hasData) {
      this.pendingFocus = key;
      return true;
    }
    // A row id (`<sourceId>|<key>`) names one row when two sources share a key.
    const row = model.all.find((r) => r.id === key) ?? model.all.find((r) => r.key === key);
    if (!row) return false;
    this.frame.clearSubpages();
    const shown = model.groups.some((g) => g.rows.some((r) => r.id === row.id));
    if (!shown) {
      this.filter.text = "";
      this.search.value = "";
      if (model.assignedOnly && !row.assignedToMe) this.filter.assignedOnly = false;
    }
    const groupId: WorkGroupId = row.active ? "active" : (row.status?.category ?? "other");
    const group = model.groups.find((g) => g.id === groupId);
    writeFold(workGroupFoldKey(groupId), group?.folded ?? groupId === "done", false);
    this.focused = row.id;
    this.select(row.id);
    const el = this.layout.table ? this.lrows.get(row.id)?.lr.el : this.rows.get(row.id)?.el;
    el?.scrollIntoView?.({ block: "nearest" });
    return true;
  }

  /** Show the items matching `query` (the filter box set to it, every
   *  item considered): the search a text without a key offers. */
  searchFor(query: string): void {
    this.frame.clearSubpages();
    if (this.selected !== null) this.select(null);
    this.search.value = query;
    this.filter.text = query;
    if (this.model?.assignedOnly) this.filter.assignedOnly = false;
    this.paint();
  }

  /** The project list changed: the open detail labels its item's project
   *  entry again (a menu asks each time it opens). */
  projectsChanged(): void {
    this.detail.refreshProject();
  }

  dispose(): void {
    this.menu.dispose();
    this.copy.dispose();
    this.frame.dispose();
  }

  private select(id: string | null): void {
    this.menu.close();
    this.copy.close();
    this.selected = id;
    if (id === null) this.focused = null;
    this.paint();
  }

  private paint(): void {
    const input = this.input;
    if (!input) return;
    const model = buildWorkModel(input.payloads, {
      needsUpdate: input.needsUpdate,
      filter: this.filter,
      loadedPrs: input.loadedPrs,
      sources: input.sources,
      prRows: input.prRows,
      keyMatch: keyMatchOf(input.sources),
    });
    markDataSafety(model.all, input.dataSafety ?? []);
    this.model = model;
    this.frame.paintStatus(model.freshness, model.needsUpdate, this.deps.now());
    this.assignedBtn.setAttribute("aria-pressed", String(model.assignedOnly));
    this.assignedBtn.disabled = !model.anyAssigned && !model.assignedOnly;
    this.assignedBtn.title = model.anyAssigned
      ? "Show only the items assigned to you (the active item always shows)"
      : "No item says it is assigned to you";
    const version = (sourceId: string): string => `${sourceId}:${input.versions[sourceId] ?? 0}`;
    const header = headerTargets(input.sources, input.payloads, "work");
    this.frame.paintHeaderActions(this.ui, header, versionOf(header.map((t) => t.sourceId), input.versions));
    this.applyLayout(input);
    paintBanners(
      this.bannersEl,
      this.ui,
      model.banners.map(({ sourceId, sourceLabel, banner }) => ({
        banner,
        ctx: { sourceId, target: { sourceId, sourceLabel, view: "work", key: null }, version: version(sourceId) },
      })),
    );
    const table = this.layout.table;
    model.groups.forEach((g, i) => {
      const refs = this.groupRefs(g);
      this.paintGroup(refs, g);
      placeAt(this.body, refs.el, i);
      const rows = table ? sortByCells(g.rows, this.layout.columns, this.currentSort(), (r) => ({ label: r.title, cells: this.cellsOf(r) })) : g.rows;
      rows.forEach((row, j) => {
        if (table) {
          const r = this.layoutRefs(row.id);
          this.paintLayout(r, row, input);
          placeAt(refs.rows, r.lr.el, j);
        } else {
          const r = this.rowRefs(row.id);
          this.paintRow(r, row, input);
          placeAt(refs.rows, r.el, j);
        }
      });
      truncate(refs.rows, g.rows.length);
    });
    truncate(this.body, model.groups.length);
    this.table.hidden = model.groups.length === 0;
    if (this.menu.key !== null && !model.groups.some((g) => g.rows.some((r) => r.id === this.menu.key))) this.menu.close();
    if (this.copy.key !== null && !model.groups.some((g) => g.rows.some((r) => r.id === this.copy.key))) this.copy.close();
    const live = new Set(model.all.map((r) => r.id));
    for (const id of [...this.rows.keys()]) if (!live.has(id)) this.rows.delete(id);
    for (const id of [...this.lrows.keys()]) if (!live.has(id)) this.lrows.delete(id);
    for (const id of [...this.groups.keys()]) if (!model.groups.some((g) => g.id === id)) this.groups.delete(id);
    // The detail follows its item across polls; an item that left closes it.
    const sel = this.selected ? model.all.find((r) => r.id === this.selected) ?? null : null;
    if (this.selected && !sel) {
      this.selected = null;
      this.focused = null;
    }
    this.split.classList.toggle("has-detail", sel !== null);
    this.frame.host.classList.toggle("detail-open", sel !== null);
    if (sel) this.detail.show(sel, input);
    else this.detail.hide();
    const marked: [string, HTMLElement, HTMLElement][] = table
      ? [...this.lrows].map(([id, r]) => [id, r.lr.el, r.lr.title])
      : [...this.rows].map(([id, r]) => [id, r.el, r.title]);
    for (const [id, el, title] of marked) {
      el.classList.toggle("selected", id === this.selected);
      el.classList.toggle("focused", id === this.focused);
      title.setAttribute("aria-current", String(id === this.selected));
    }
    paintEmpty(
      this.frame.empty,
      model.groups.length === 0 ? workEmptyText(input, model, this.filter) : "",
      input.servedBy.length === 0 ? this.deps.openSourcesSettings : undefined,
    );
  }

  /** Take the layout the shown sources declare: a change of columns (or
   *  of layout) starts the rows over and goes back to the declared order. */
  private applyLayout(input: WorkViewInput): void {
    const layout = shownLayout(input.sources, input.payloads.map((p) => p.sourceId), "work");
    const anyPrimary = input.payloads.some((p) => primaryOf(input.sources, p.sourceId, "work").length > 0);
    const sig = JSON.stringify([layout, anyPrimary]);
    if (sig === this.layoutSig) return;
    this.layoutSig = sig;
    const columnsChanged = JSON.stringify(layout) !== JSON.stringify(this.layout);
    this.layout = layout;
    if (columnsChanged) {
      this.sort = undefined;
      this.menu.close();
      this.copy.close();
      this.rows.clear();
      this.lrows.clear();
      for (const g of this.groups.values()) g.rows.textContent = "";
    }
    if (anyPrimary) this.table.style.setProperty("--dt-acts-w", PRIMARY_ACTS_WIDTH);
    else this.table.style.removeProperty("--dt-acts-w");
    if (layout.table) {
      this.table.dataset.layout = "table";
      const acts = "var(--dt-acts-w,98px)";
      this.table.style.setProperty("--lt-cols", gridColumns(layout.columns, acts));
      this.table.style.setProperty("--lt-cols-narrow", gridColumns(layout.columns.slice(0, NARROW_COLUMNS), acts));
    } else {
      delete this.table.dataset.layout;
      this.table.style.removeProperty("--lt-cols");
      this.table.style.removeProperty("--lt-cols-narrow");
    }
    this.paintHead();
  }

  private currentSort(): SortState | null {
    return this.sort === undefined ? this.layout.sort : this.sort;
  }

  /** The column header: the built-in one, or the declared columns. */
  private paintHead(): void {
    const head = this.layout.table
      ? layoutHead(this.layout.columns, this.currentSort(), (key) => {
          this.sort = nextSort(this.currentSort(), key);
          this.paintHead();
          this.paint();
        })
      : this.listHead;
    if (this.table.firstElementChild !== head) this.table.replaceChild(head, this.table.firstElementChild!);
  }

  private cellsOf(row: WorkRow): Record<string, ReadCell> {
    return rowCells(this.layout.columns, workBuiltinCells(row), workOwnCells(row));
  }

  private layoutRefs(id: string): LayoutRowRefs {
    let refs = this.lrows.get(id);
    if (refs) return refs;
    const lr = layoutRow("chappa-work-row");
    lr.el.dataset.id = id;
    const r = { lr, row: null } as LayoutRowRefs;
    r.primary = new ActionsCell(this.ui);
    r.primary.el.classList.add("chappa-dt-primary");
    r.open = openButton("", () => {
      if (r.row?.url) openChecked(this.deps, r.row.sourceId, r.row.url);
    });
    r.more = RowMenu.button((btn) => this.toggleMenuOf(r.row, btn));
    const copyOf = (): CopyRow | null => (r.row ? { key: r.row.id, data: workCopyData(r.row) } : null);
    r.copy = this.copy.button(copyOf);
    this.copy.bindRow(lr.el, copyOf);
    lr.acts.append(r.primary.el, r.open, r.copy, r.more);
    lr.el.addEventListener("click", (e) => {
      if (r.row && rowClickOpens(e, lr.title)) this.select(this.selected === r.row.id ? null : r.row.id);
    });
    refs = r;
    this.lrows.set(id, refs);
    return refs;
  }

  private paintLayout(r: LayoutRowRefs, row: WorkRow, input: WorkViewInput): void {
    r.row = row;
    if (this.menu.key === row.id) {
      const targets = rowTargets(row, input.sources);
      this.menu.refresh(row.id, targets, versionOf(targets.flatMap(asked), input.versions));
    }
    const primary = workPrimaryTargets(row, input.sources);
    r.primary.load(primary, versionOf(primary.flatMap(asked), input.versions));
    r.lr.el.dataset.key = row.key;
    if (row.active) r.lr.el.dataset.accent = "active";
    else if (row.bannerTone) r.lr.el.dataset.accent = row.bannerTone;
    else delete r.lr.el.dataset.accent;
    paintLayoutRow(r.lr, this.layout.columns, this.cellsOf(row), row.hasTitle ? row.title : row.key, [], cellLink(this.ui, row.sourceId));
    r.open.hidden = !row.url;
    r.open.title = row.url ? `Open ${row.url}` : "";
    CopyMenu.paintButton(r.copy, workCopyData(row));
  }

  private folded(g: WorkGroup): boolean {
    return readFold(workGroupFoldKey(g.id), g.folded);
  }

  private groupRefs(g: WorkGroup): GroupRefs {
    let refs = this.groups.get(g.id);
    if (refs) return refs;
    const el = document.createElement("section");
    el.className = "chappa-dt-group";
    el.dataset.group = g.id;
    const head = groupHead(true, () => {
      const now = this.model?.groups.find((x) => x.id === g.id) ?? g;
      writeFold(workGroupFoldKey(g.id), now.folded, !this.folded(now));
      this.paint();
    });
    const rows = document.createElement("div");
    rows.className = "chappa-dt-rows";
    rows.setAttribute("role", "rowgroup");
    el.append(head.el, rows);
    refs = { el, head, rows, sig: "" };
    this.groups.set(g.id, refs);
    return refs;
  }

  private paintGroup(refs: GroupRefs, g: WorkGroup): void {
    const folded = this.folded(g);
    const sig = `${g.label}\u001f${g.rows.length}\u001f${folded}`;
    if (sig === refs.sig) return;
    refs.sig = sig;
    refs.head.paint(g.label, g.rows.length, folded);
    refs.rows.classList.toggle("folded", folded);
    refs.el.classList.toggle("folded", folded);
  }

  private rowRefs(id: string): RowRefs {
    let refs = this.rows.get(id);
    if (refs) return refs;
    const el = document.createElement("div");
    el.className = "chappa-dt-row chappa-work-row";
    el.dataset.id = id;
    el.setAttribute("role", "row");
    const cell = (cls: string): HTMLElement => {
      const c = document.createElement("div");
      c.className = `chappa-dt-cell ${cls}`;
      c.setAttribute("role", "cell");
      el.appendChild(c);
      return c;
    };
    const keyCell = cell("chappa-work-c-key");
    const keyLine = document.createElement("div");
    keyLine.className = "chappa-work-keyline";
    const dot = document.createElement("span");
    dot.className = "chappa-work-dot";
    dot.hidden = true;
    const key = document.createElement("span");
    key.className = "chappa-work-key";
    keyLine.append(key, dot);
    const active = chipEl({ text: "active", tone: "ok", title: "The environment is set up for this item" });
    active.classList.add("chappa-work-active");
    keyCell.append(keyLine, active);
    const titleCell = cell("chappa-work-c-title");
    const title = document.createElement("button");
    title.type = "button";
    title.className = "chappa-dt-main chappa-sv-title";
    const meta = document.createElement("div");
    meta.className = "chappa-dt-sub chappa-sv-meta";
    const chips = document.createElement("div");
    chips.className = "chappa-dt-chips chappa-sv-chips";
    titleCell.append(title, meta, chips);
    const status = cell("chappa-work-c-status chappa-work-status");
    const flowCell = cell("chappa-work-c-flow");
    const flow = document.createElement("div");
    flow.className = "chappa-work-flow";
    const flowFrom = document.createElement("div");
    flowFrom.className = "chappa-dt-sub";
    flowCell.append(flow, flowFrom);
    const branchCell = cell("chappa-work-c-branch");
    const branches = document.createElement("div");
    branches.className = "chappa-dt-mono chappa-work-branches";
    const prs = document.createElement("div");
    prs.className = "chappa-dt-chips";
    branchCell.append(branches, prs);
    const fromCell = cell("chappa-work-c-from");
    const from = document.createElement("div");
    from.className = "chappa-work-from-name";
    const age = document.createElement("div");
    age.className = "chappa-dt-sub";
    fromCell.append(from, age);
    const acts = cell("chappa-dt-acts");
    const r = {} as RowRefs;
    const open = openButton("", () => {
      if (r.row?.url) openChecked(this.deps, r.row.sourceId, r.row.url);
    });
    const more = RowMenu.button((btn) => this.toggleMenuOf(r.row, btn));
    const copyOf = (): CopyRow | null => (r.row ? { key: r.row.id, data: workCopyData(r.row) } : null);
    const copy = this.copy.button(copyOf);
    this.copy.bindRow(el, copyOf);
    const primary = new ActionsCell(this.ui);
    primary.el.classList.add("chappa-dt-primary");
    acts.append(primary.el, open, copy, more);
    Object.assign(r, { el, dot, key, active, title, meta, chips, status, flow, flowFrom, branches, prs, from, age, open, copy, more, primary, sig: "", row: null });
    el.addEventListener("click", (e) => {
      if (r.row && rowClickOpens(e, title)) this.select(this.selected === r.row.id ? null : r.row.id);
    });
    this.rows.set(id, r);
    return r;
  }

  private toggleMenuOf(row: WorkRow | null, btn: HTMLButtonElement): void {
    if (!row || !this.input) return;
    const ask = ++this.menuAsk;
    const open = (more: MenuEntry[]): void => {
      const input = this.input;
      if (!input || ask !== this.menuAsk) return;
      const targets = rowTargets(row, input.sources);
      const entries = [{ label: "Open details", run: () => this.select(row.id) }, ...more];
      this.menu.toggle(row.id, btn, entries, targets, versionOf(targets.flatMap(asked), input.versions));
    };
    const project = this.deps.itemProject;
    const starts = this.deps.automation?.starts;
    // A second click closes the open menu at once; without the project
    // entry or automations to offer there is nothing to ask first.
    if ((!project && !starts) || this.menu.key === row.id) {
      open([]);
      return;
    }
    const key = row.key;
    const asks: Promise<MenuEntry[]>[] = [];
    if (project) {
      asks.push(
        project.state(key).then(
          (state) => [{ label: itemProjectLabel(state), title: itemProjectTitle(state), run: () => project.run(key) }],
          () => [{ label: itemProjectLabel(null), title: itemProjectTitle(null), run: () => project.run(key) }],
        ),
      );
    }
    if (starts) asks.push(starts("work", row.sourceId, key).catch(() => []));
    void Promise.all(asks).then((lists) => open(lists.flat()));
  }

  private paintRow(r: RowRefs, row: WorkRow, input: WorkViewInput): void {
    r.row = row;
    if (this.menu.key === row.id) {
      const targets = rowTargets(row, input.sources);
      this.menu.refresh(row.id, targets, versionOf(targets.flatMap(asked), input.versions));
    }
    const primary = workPrimaryTargets(row, input.sources);
    r.primary.load(primary, versionOf(primary.flatMap(asked), input.versions));
    const now = this.deps.now();
    const meta = workMeta(row, now);
    const age = shortAge(row.lastTouchedUtc ?? row.created, now);
    const flow = workFlow(row);
    const run = this.deps.automation?.find("work", [{ sourceId: row.sourceId, key: row.key }, ...row.contributions]) ?? null;
    const sig = JSON.stringify([row.key, row.title, row.statusChip, meta, row.labels, row.badges, row.prs, row.active, row.sourceLabel, row.banners, row.branches, row.reporter, age, flow, row.url, run]);
    if (sig === r.sig) return;
    r.sig = sig;
    r.dot.hidden = row.bannerTone === null;
    r.dot.dataset.tone = row.bannerTone ?? "";
    r.dot.title = row.banners.map((b) => b.banner.title).join("\n");
    r.el.dataset.key = row.key;
    if (row.active) r.el.dataset.accent = "active";
    else if (row.bannerTone) r.el.dataset.accent = row.bannerTone;
    else delete r.el.dataset.accent;
    r.active.hidden = !row.active;
    r.key.textContent = row.key;
    paintLinkedText(r.title, row.hasTitle ? row.title : "(no title)", input.sources, this.deps);
    r.title.title = row.title;
    r.meta.textContent = meta;
    r.meta.title = meta;
    r.chips.textContent = "";
    for (const l of row.labels) r.chips.appendChild(chipEl({ text: l, tone: "muted" }));
    for (const b of row.badges) r.chips.appendChild(chipEl(b));
    if (run && this.deps.automation) r.chips.appendChild(automationChipEl(run, this.deps.automation.open));
    r.status.textContent = "";
    if (row.statusChip) r.status.appendChild(chipEl(row.statusChip));
    r.flow.textContent = "";
    if (flow) r.flow.appendChild(chipEl(flow.chip));
    r.flowFrom.textContent = flow?.from ?? "";
    r.branches.textContent = "";
    for (const b of row.branches) {
      const line = document.createElement("div");
      line.textContent = `${b.repo}: ${b.branch}`;
      line.title = `${b.forge} ${b.repo}: ${b.branch}`;
      r.branches.appendChild(line);
    }
    r.prs.textContent = "";
    for (const p of row.prs) r.prs.appendChild(prChipEl(p, row.sourceId, this.ui));
    r.from.textContent = row.reporter ? (row.reporter.isMe ? "me" : row.reporter.name) : "";
    r.age.textContent = age ?? "";
    r.age.title = row.lastTouchedUtc ? `touched ${new Date(row.lastTouchedUtc).toLocaleString()}` : row.created ? `created ${new Date(row.created).toLocaleString()}` : "";
    r.open.hidden = !row.url;
    r.open.title = row.url ? `Open ${row.url}` : "";
    CopyMenu.paintButton(r.copy, workCopyData(row));
  }
}

/** What a Work row copies: its key as the ID, its title (none when the
 *  item has no title of its own) and its link. */
export function workCopyData(row: WorkRow): CopyData {
  return { id: row.key, title: row.hasTitle ? row.title : null, url: row.url ?? null };
}

/** Every source a target's actions are asked of. */
const asked = (t: ActionTarget & { owner?: string }): string[] => (t.owner ? [t.sourceId, t.owner] : [t.sourceId]);

/** The WORKFLOW cell: the item's local status as a chip (warn while it
 *  waits on a person), and whose workflow it is when another source than
 *  the tracker keeps it. Null when the item has none. */
export function workFlow(row: WorkRow): { chip: Chip; from: string | null } | null {
  const ls = row.localStatus;
  if (!ls) return null;
  const waits = !!ls.pendingApproval || ls.gate === "human-exit";
  const title = ls.pendingApproval ? `waiting for approval of the move to ${ls.pendingApproval.to}` : ls.gate === "human-exit" ? "only a person can move it out" : ls.label;
  const from = row.localStatusFrom && row.localStatusFrom.sourceLabel !== row.sourceLabel ? row.localStatusFrom.sourceLabel : null;
  return { chip: { text: ls.label, tone: waits ? "warn" : "info", title }, from };
}

/** A linked PR: opens in the PRs view when that view lists it, else its
 *  link through the checked opener. */
export function prChipEl(p: WorkPrChip, sourceId: string, deps: WorkViewDeps): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chappa-sv-chip chappa-work-pr";
  btn.dataset.tone = p.tone;
  btn.dataset.pr = p.key;
  btn.dataset.how = p.how;
  // A joined PR says how it joined, so a wrong join is visible at a glance.
  const how = p.how === "linked" ? "" : ` · ${p.how}`;
  btn.textContent = `${p.status ? `${p.text} ${p.status}` : p.text}${how}`;
  const what = p.loaded ? `Show ${p.text} in PRs` : p.url ? `Open ${p.url}` : p.text;
  btn.title = p.how === "linked" ? what : `${what} (matched by ${p.how === "branch" ? "its branch" : p.how})`;
  btn.disabled = !p.loaded && !p.url;
  btn.addEventListener("mousedown", (e) => e.preventDefault());
  btn.addEventListener("click", () => {
    if (p.loaded && deps.openView("prs", p.key)) return;
    if (p.url) openChecked(deps, sourceId, p.url);
  });
  return btn;
}

/** One more source's part of the detail: its name, its actions, and (for
 *  a source feeding the row) its sections. */
interface ExtraBlock {
  el: HTMLElement;
  head: HTMLElement;
  actions: ActionsCell;
  sections: SectionsBlock;
}

/** The detail pane of the selected item. */
class WorkDetail {
  readonly el: HTMLElement;
  private readonly title: HTMLElement;
  private readonly banners: HTMLElement;
  /** The data-safety banner, when a block covers the item. */
  private readonly safety: HTMLElement;
  private safetySig = "";
  private readonly fields: HTMLElement;
  /** The first source's name, shown when more than one feeds the item. */
  private readonly from: HTMLElement;
  private readonly actions: ActionsCell;
  private readonly status: LocalStatusBlock;
  private readonly sections: SectionsBlock;
  private readonly extras: HTMLElement;
  private readonly extraBlocks = new Map<string, ExtraBlock>();
  /** The item's project entry (Create project / Open project). */
  private readonly projectBtn: HTMLButtonElement;
  /** The key the entry's label was last asked for. */
  private projectKey: string | null = null;
  private projectAsk = 0;
  private sig = "";
  private shownId: string | null = null;

  constructor(private readonly deps: WorkViewDeps, onBack: () => void) {
    this.el = document.createElement("aside");
    this.el.className = "chappa-work-detail";
    this.el.setAttribute("aria-label", "Work item");
    const head = document.createElement("div");
    head.className = "chappa-work-detail-head";
    this.title = mountPageHeader(head, {
      title: "",
      backTo: "the Work list",
      onBack,
      arrowClass: "chappa-work-detail-back",
      titleClass: "chappa-work-detail-title",
    }).title;
    this.banners = document.createElement("div");
    this.banners.className = "chappa-work-detail-banners";
    this.safety = document.createElement("div");
    this.safety.className = "chappa-work-detail-safety";
    this.fields = document.createElement("div");
    this.fields.className = "chappa-work-fields";
    this.from = document.createElement("div");
    this.from.className = "chappa-work-from";
    this.from.hidden = true;
    this.actions = new ActionsCell(deps);
    this.status = new LocalStatusBlock(deps);
    this.sections = new SectionsBlock(deps);
    this.extras = document.createElement("div");
    this.extras.className = "chappa-work-extras";
    this.projectBtn = document.createElement("button");
    this.projectBtn.type = "button";
    this.projectBtn.className = "chappa-sv-action chappa-work-project";
    this.projectBtn.textContent = itemProjectLabel(null);
    this.projectBtn.addEventListener("click", () => {
      const key = this.projectKey;
      if (key !== null) deps.itemProject?.run(key);
    });
    const projectBar = document.createElement("div");
    projectBar.className = "chappa-work-project-bar";
    projectBar.hidden = !deps.itemProject;
    projectBar.appendChild(this.projectBtn);
    this.el.append(head, this.safety, this.banners, this.fields, projectBar, this.from, this.actions.el, this.status.el, this.sections.el, this.extras);
  }

  /** Ask what the item's project entry does now and label it so. Asked
   *  when another item is shown, and again by {@link refreshProject}. */
  private askProject(key: string): void {
    const project = this.deps.itemProject;
    if (!project) return;
    this.projectKey = key;
    const ask = ++this.projectAsk;
    void project.state(key).then(
      (state) => {
        if (ask !== this.projectAsk) return;
        this.projectBtn.textContent = itemProjectLabel(state);
        this.projectBtn.title = itemProjectTitle(state);
      },
      () => undefined,
    );
  }

  /** The projects changed (one was created or removed): label the shown
   *  item's entry again. */
  refreshProject(): void {
    if (this.projectKey !== null && this.shownId !== null) this.askProject(this.projectKey);
  }

  show(row: WorkRow, input: WorkViewInput): void {
    const v = (id: string): string => versionOf([id], input.versions);
    const primary = row.contributions[0];
    const target = targetOf(row);
    // The moves are drawn by the status block, against the source whose
    // status it is: that source's general buttons skip them.
    const statusFrom = row.localStatusFrom ?? { sourceId: row.sourceId, sourceLabel: row.sourceLabel, key: row.key };
    const statusTarget: ActionTarget = { ...statusFrom, view: "work" };
    this.paintSafety(row.dataSafety ?? null);
    const ownIds = (c: WorkContribution): string[] => idsWithoutMoves(row, c);
    paintBanners(
      this.banners,
      this.deps,
      row.banners.map((b) => ({
        banner: b.banner,
        ctx: { sourceId: b.sourceId, target: { sourceId: b.sourceId, sourceLabel: b.sourceLabel, view: "work", key: b.key }, version: v(b.sourceId) },
      })),
    );
    const offered = input.sources ? workItemActionTargets(row, input.sources) : [];
    const many = row.contributions.length + offered.length > 1;
    this.from.hidden = !many || !primary;
    this.from.textContent = primary ? primary.sourceLabel : "";
    const own = primary ? ownIds(primary) : [];
    if (primary && own.length) this.actions.load([barTarget(primary, own)], v(primary.sourceId));
    else this.actions.load([], v(row.sourceId));
    this.status.update(row.localStatus, statusTarget, v(statusFrom.sourceId));
    const primaryTarget: ActionTarget = primary ? { sourceId: primary.sourceId, sourceLabel: primary.sourceLabel, view: "work", key: primary.key } : target;
    const ctx: SectionsContext = { sourceId: primaryTarget.sourceId, target: primaryTarget, version: v(primaryTarget.sourceId) };
    this.sections.update(primary ? primary.sections : row.sections, ctx);
    this.paintExtras(row.contributions.slice(1), offered, ownIds, v);
    const now = this.deps.now();
    const sig = JSON.stringify([row, Math.floor(now / 60_000)]);
    if (sig === this.sig && this.shownId === row.id) return;
    this.sig = sig;
    if (this.projectKey !== row.key || this.shownId !== row.id) this.askProject(row.key);
    // Another item starts at its top, not where the last one was scrolled to.
    if (this.shownId !== row.id) this.el.scrollTop = 0;
    this.shownId = row.id;
    this.el.dataset.id = row.id;
    this.title.textContent = row.hasTitle ? `${row.key} ${row.title}` : row.key;
    this.paintFields(row, now);
  }

  /** The data-safety banner: why agents are kept out of this item and the
   *  way to Environment, where the block is dealt with. */
  private paintSafety(block: ipc.DataSafetyBlockDto | null): void {
    const sig = JSON.stringify(block);
    if (sig === this.safetySig) return;
    this.safetySig = sig;
    this.safety.textContent = "";
    if (!block) return;
    const { title, lines } = blockedBanner(block);
    const el = document.createElement("div");
    el.className = "chappa-banner";
    el.dataset.tone = "bad";
    el.dataset.banner = "data-safety";
    const head = document.createElement("div");
    head.className = "chappa-banner-title";
    head.textContent = title;
    el.appendChild(head);
    for (const line of lines) {
      const l = document.createElement("div");
      l.className = "chappa-banner-line";
      l.textContent = line;
      el.appendChild(l);
    }
    const open = document.createElement("button");
    open.type = "button";
    open.className = "chappa-work-safety-open";
    open.textContent = "Open Environment";
    open.addEventListener("click", () => {
      if (!this.deps.openView("environment", block.component ?? "")) this.deps.say("The Environment view is not available.", "error");
    });
    el.appendChild(open);
    this.safety.appendChild(el);
  }

  hide(): void {
    this.projectAsk++;
    this.projectKey = null;
    this.projectBtn.textContent = itemProjectLabel(null);
    this.projectBtn.title = "";
    this.shownId = null;
    this.sig = "";
    delete this.el.dataset.id;
  }

  /** The blocks after the first source's: each further source feeding the
   *  row (its actions and sections), then each source offering actions on
   *  it, under their names. */
  private paintExtras(
    rest: WorkContribution[],
    offered: ItemActionTarget[],
    ownIds: (c: WorkContribution) => string[],
    v: (id: string) => string,
  ): void {
    const wanted: string[] = [];
    const block = (id: string, label: string, role: string): ExtraBlock => {
      let b = this.extraBlocks.get(id);
      if (!b) {
        const el = document.createElement("div");
        el.className = "chappa-work-extra";
        const head = document.createElement("div");
        head.className = "chappa-work-from";
        const actions = new ActionsCell(this.deps);
        const sections = new SectionsBlock(this.deps);
        el.append(head, actions.el, sections.el);
        b = { el, head, actions, sections };
        this.extraBlocks.set(id, b);
      }
      b.el.dataset.source = id.slice(id.indexOf(":") + 1);
      b.el.dataset.role = role;
      b.head.textContent = label;
      wanted.push(id);
      return b;
    };
    for (const c of rest) {
      const b = block(`from:${c.sourceId}`, c.sourceLabel, "contributor");
      const ids = ownIds(c);
      b.actions.load(ids.length ? [barTarget(c, ids)] : [], v(c.sourceId));
      const t: ActionTarget = { sourceId: c.sourceId, sourceLabel: c.sourceLabel, view: "work", key: c.key };
      b.sections.update(c.sections, { sourceId: c.sourceId, target: t, version: v(c.sourceId) });
    }
    for (const t of offered) {
      const b = block(`offers:${t.sourceId}`, t.sourceLabel, "offers");
      b.actions.load([t], `${v(t.sourceId)},${v(t.owner)}`);
      b.sections.update([], { sourceId: t.sourceId, target: null, version: v(t.sourceId) });
    }
    wanted.forEach((id, i) => placeAt(this.extras, this.extraBlocks.get(id)!.el, i));
    truncate(this.extras, wanted.length);
    for (const id of [...this.extraBlocks.keys()]) if (!wanted.includes(id)) this.extraBlocks.delete(id);
  }

  private paintFields(row: WorkRow, now: number): void {
    this.fields.textContent = "";
    const add = (name: string, value: string | HTMLElement[] | null): void => {
      if (value === null || (Array.isArray(value) && value.length === 0) || value === "") return;
      const n = document.createElement("div");
      n.className = "chappa-work-field-name";
      n.textContent = name;
      const v = document.createElement("div");
      v.className = "chappa-work-field-value";
      v.dataset.field = name;
      if (typeof value === "string") v.textContent = value;
      else v.append(...value);
      this.fields.append(n, v);
    };
    const when = (utc: string | null): string | null => {
      const a = ago(utc, now);
      return a && utc ? `${a} (${new Date(utc).toLocaleString()})` : null;
    };
    add("Key", row.key);
    add("Status", row.statusChip ? [chipEl(row.statusChip)] : null);
    add("Type", row.type);
    add("Priority", row.priority);
    add("Assigned to me", row.assignedToMe ? "yes" : null);
    add("Active", row.active ? "the environment is set up for this item" : null);
    add("Labels", row.labels.map((l) => chipEl({ text: l, tone: "muted" })));
    add("Parent", row.parent ? (row.parent.title ? `${row.parent.key} ${row.parent.title}` : row.parent.key) : null);
    add("Reporter", row.reporter ? (row.reporter.isMe ? `${row.reporter.name} (me)` : row.reporter.name) : null);
    add("Created", when(row.created));
    add("Last touched", when(row.lastTouchedUtc));
    add("Folder", row.folder && row.folderFrom && row.folderFrom !== row.sourceLabel ? `${row.folder} (from ${row.folderFrom})` : row.folder);
    add("Branches", row.branches.length ? row.branches.map((b) => `${b.repo}: ${b.branch}`).join(", ") : null);
    add("Pull requests", row.prs.map((p) => prChipEl(p, row.sourceId, this.deps)));
    add("Badges", row.badges.map((b) => chipEl(b)));
    if (row.url) {
      const link = document.createElement("button");
      link.type = "button";
      link.className = "chappa-sec-link";
      link.textContent = row.url;
      link.title = `Open ${row.url}`;
      link.addEventListener("click", () => openChecked(this.deps, row.sourceId, row.url!));
      add("Link", [link]);
    }
    add("Source", row.contributions.length > 1 ? row.contributions.map((c) => c.sourceLabel).join(", ") : row.sourceLabel);
  }
}
