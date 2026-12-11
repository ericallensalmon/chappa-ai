// The Environment page: one block per trusted source serving the view (each
// is its own stack). A block is a header (the stack's name, its counts as
// toned chips, one muted line of what the runner is (instance, slot, bound
// item), its facts as toned chips that wrap with a badge per status the
// source summarises (data safety, secret scan), one short banner naming the
// components in a red state, its banners and alerts) over a dense table: one
// line per component,
// grouped as the source groups them, each group folding away under a header
// that says how many of its components are up and carries the group's own
// actions. The app hands the page a plain model on every change and only
// the rows whose content changed are repainted, so a poll does not flicker
// and focus inside the page survives.
//
// A row is kept light so a stack of sixty components stays smooth: its
// actions are only asked for when the pointer or the keyboard reaches it
// (they show on hover and in its "⋯" menu), and everything else about the
// component (hint, badges, restarts, exit code, every link, its sections,
// every action) is on the page it opens when clicked, which leaves through
// the shared back arrow.
//
// Components that are not deployed are hidden behind a toggle per stack;
// shown, they sit dimmed in their own groups. The toggle and each group's
// fold are remembered per stack.
//
// The stack-wide actions (and any a source's manifest declares for the
// header) are buttons in the page header, as on the other source views.
//
// Banners are drawn by the shared section renderer with their actions
// judged as the view's own; the facts' sections, with their actions, are on
// the "Details" page the compact line opens.

import { isBackKey, mountPageHeader, type PageHeader } from "../page_header";
import { readCollapsed, writeCollapsed } from "../sidebar_sections";
import type { ActionTarget } from "./needs_you";
import {
  PROBLEMS_SHOWN,
  fixComponentLabel,
  fixLabel,
  fixOffered,
  groupCountText,
  type EnvAdded,
  type EnvAlert,
  type EnvBlock,
  type EnvFix,
  type EnvFrom,
  type EnvGroup,
  type EnvRow,
  type EnvStatus,
  type EnvironmentModel,
  type FactPair,
  type QuietHeader,
} from "./environment_model";
import { onDeclaredHost, paintLinkedText, type IssueLinkSource } from "./issue_links";
import { withPanels } from "./panel_view";
import type { Tone } from "./prs_model";
import { SectionsBlock, actionIds, fromChip, linkButton, paintBanners, type SectionsContext } from "./sections";
import { StackJobsPage } from "./stack_jobs_page";
import type { Section, Severity } from "./types";
import { headerTargets, type LayoutSource } from "./view_layout";
import { ActionsCell, ViewFrame, chipEl, openChecked, paintEmpty, placeAt, pressAction, truncate, type SourceViewDeps, type Subpage } from "./view_common";
import { actionButtonState } from "../source_actions";
import type { ContainedEngineStateDto } from "../ipc";

export interface EnvironmentViewInput {
  model: EnvironmentModel;
  /** Labels of the trusted sources serving the view (empty: none does). */
  servedBy: string[];
  /** Why no source serves it, when none does (`unservedText`). Absent:
   *  the general line. */
  unserved?: string;
  /** Bumped per source whenever its payload was re-read. */
  versions: Record<string, number>;
  /** The listed sources: the hosts each may link to (the identity line's
   *  hostname is a link only on one of them), their issue keys, and the
   *  header actions their manifests declare for the view. */
  sources?: readonly (IssueLinkSource & LayoutSource)[];
}

/** The table's columns, in order (the last, unlabelled, holds the row's
 *  actions). */
export const ENV_COLUMNS = ["STATE", "COMPONENT", "MODE / SOURCE", "UPTIME", "ENDPOINT", "LINKS", ""];

export const ENVIRONMENT_CSS = `
.chappa-source-view[data-view="environment"]{
  --env-fg:var(--ui-text-strong);--env-muted:var(--ui-text-muted);--env-faint:var(--ui-text-faint);--env-line:var(--ui-divider);--env-head-bg:var(--ui-bg-head);
  --env-row-hover:var(--ui-bg-row-hover);--env-bg:var(--ui-bg);--env-pop-bg:var(--ui-bg-control);--env-ok:var(--ui-ok);--env-warn:var(--ui-warn);--env-bad:var(--ui-danger);--env-link:var(--ui-accent);
}
.chappa-env-block{margin-bottom:18px;}
.chappa-env-head{display:flex;flex-direction:column;gap:3px;margin:2px 0 6px;}
.chappa-env-titleline{display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0;}
.chappa-env-source{font:600 var(--ui-size-title) var(--ui-font-sans);color:var(--env-fg);}
.chappa-env-note{font:var(--ui-size-caption) var(--ui-font-sans);color:var(--env-faint);}
.chappa-env-note:empty{display:none;}
.chappa-env-chips{display:flex;flex-wrap:wrap;gap:4px;}
.chappa-env-chips .chappa-sv-chip{font-size:var(--ui-size-caption);padding:1px 8px;}
.chappa-env-meta{display:flex;align-items:baseline;gap:8px;min-width:0;font:var(--ui-size-caption) var(--ui-font-sans);color:var(--env-faint);}
.chappa-env-meta[hidden]{display:none;}
.chappa-env-meta-text{min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-env-meta.open .chappa-env-meta-text{white-space:normal;overflow-wrap:anywhere;}
.chappa-env-meta-toggle{flex:none;border:0;background:none;padding:0;color:var(--env-link);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;}
.chappa-env-meta-toggle[hidden]{display:none;}
.chappa-env-factsline{display:flex;flex-wrap:wrap;gap:3px 4px;align-items:center;font:var(--ui-size-caption) var(--ui-font-sans);color:var(--env-muted);}
.chappa-env-factsline:empty{display:none;}
.chappa-env-fact{display:inline-block;max-width:100%;box-sizing:border-box;padding:0 6px;border:1px solid var(--env-line);border-radius:9px;line-height:16px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-env-fact b{font-weight:600;color:var(--env-fg);margin-right:3px;}
.chappa-env-fact[data-tone="ok"]{border-color:var(--env-ok);}
.chappa-env-fact[data-tone="warn"]{border-color:var(--env-warn);color:var(--env-warn);}
.chappa-env-fact[data-tone="bad"]{border-color:var(--env-bad);color:var(--env-bad);}
.chappa-env-fact[data-tone="warn"] b,.chappa-env-fact[data-tone="bad"] b{color:inherit;}
.chappa-env-status{border:1px solid var(--env-faint);border-radius:9px;background:none;padding:0 7px;line-height:16px;color:var(--env-muted);font:600 var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;}
.chappa-env-status[data-tone="ok"]{border-color:var(--env-ok);color:var(--env-ok);}
.chappa-env-status[data-tone="warn"]{border-color:var(--env-warn);color:var(--env-warn);}
.chappa-env-status[data-tone="bad"]{border-color:var(--env-bad);color:var(--env-bad);}
.chappa-env-status[aria-expanded="true"]{background:var(--env-head-bg);}
.chappa-env-status-details:empty{display:none;}
.chappa-env-status-details .chappa-sec{margin-bottom:4px;}
.chappa-env-problems{display:flex;flex-wrap:wrap;align-items:baseline;gap:2px 6px;padding:2px 8px;border:1px solid var(--ui-bad-border);border-radius:5px;background:var(--ui-bad-bg);color:var(--ui-bad-fg-alt);font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-env-problems[hidden]{display:none;}
.chappa-env-problem,.chappa-env-problems-more{border:0;background:none;padding:0;color:inherit;font:inherit;cursor:pointer;text-decoration:underline dotted;}
.chappa-env-problem:hover,.chappa-env-problems-more:hover{text-decoration:underline;}
.chappa-env-problem-sep{opacity:.6;}
.chappa-env-banners .chappa-banner{padding:3px 8px;margin-bottom:0;gap:1px;}
.chappa-env-details-link{border:0;background:none;padding:0;color:var(--env-link);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;}
.chappa-env-alerts,.chappa-env-banners{display:flex;flex-direction:column;gap:4px;}
.chappa-env-alerts:empty,.chappa-env-banners:empty,.chappa-env-wait:empty{display:none;}
.chappa-env-alert{font:var(--ui-size-small) var(--ui-font-sans);padding:1px 8px;border-radius:5px;border:1px solid var(--ui-warn-border);color:var(--ui-warn-fg);background:var(--ui-warn-bg);}
.chappa-env-alert[data-severity="bad"]{border-color:var(--ui-bad-border);color:var(--ui-bad-fg-alt);background:var(--ui-bad-bg);}
.chappa-env-alert-show{border:0;background:none;padding:0;color:inherit;font:inherit;cursor:pointer;text-decoration:underline dotted;}
.chappa-env-alert-show:hover{text-decoration:underline;}
.chappa-env-flash{outline:2px solid currentColor;outline-offset:1px;}
.chappa-env-wait{font:var(--ui-size-small) var(--ui-font-sans);color:var(--env-faint);}
.chappa-env-toggle{display:flex;align-items:center;gap:6px;border:0;background:none;padding:2px 0;color:var(--env-muted);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;}
.chappa-env-toggle::before{content:"";width:11px;height:11px;border:1px solid var(--env-muted);border-radius:2px;}
.chappa-env-toggle[aria-pressed="true"]::before{background:var(--env-link);border-color:var(--env-link);}
.chappa-env-toggle:hover{color:var(--env-fg);}
.chappa-env-grid{display:grid;grid-template-columns:118px minmax(160px,2.4fr) minmax(110px,1.3fr) 72px 92px minmax(110px,1.6fr) 28px;align-items:center;column-gap:10px;}
.chappa-env-cols{position:sticky;top:-10px;z-index:2;background:var(--ui-colhead-bg);padding:var(--ui-table-head-pad-y) 8px;border-bottom:1px solid var(--env-line);font:var(--ui-colhead-weight) var(--ui-colhead-size) var(--ui-header-font);letter-spacing:.06em;color:var(--ui-colhead-fg);}
.chappa-env-group{margin-top:6px;}
.chappa-env-group-head{display:flex;align-items:center;gap:8px;padding:4px 8px;background:var(--env-head-bg);border-left:3px solid var(--env-link);border-radius:3px;}
.chappa-env-group-toggle{border:0;background:none;padding:0;color:var(--env-fg);font:600 var(--ui-size-body) var(--ui-font-sans);cursor:pointer;text-align:left;}
.chappa-env-group-count{font-weight:400;color:var(--env-muted);}
.chappa-env-group-actions{margin-left:auto;}
.chappa-env-group.folded .chappa-env-rows{display:none;}
.chappa-env-row{position:relative;padding:var(--ui-env-row-pad-y) var(--ui-table-row-pad-x);border-bottom:1px solid var(--env-line);cursor:pointer;min-height:var(--ui-row-min-height);}
.chappa-env-row:hover{background:var(--env-row-hover);}
.chappa-env-row.dim{opacity:.55;}
.chappa-env-row.focused{outline:1px solid var(--env-link);outline-offset:-1px;}
.chappa-env-row[data-alert="bad"]{box-shadow:inset 3px 0 0 var(--env-bad);}
.chappa-env-row[data-alert="warn"]{box-shadow:inset 3px 0 0 var(--env-warn);}
.chappa-env-cell{min-width:0;overflow:hidden;}
.chappa-env-line{display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-env-pill{display:inline-block;max-width:100%;box-sizing:border-box;padding:1px 8px;border:1px solid var(--env-faint);border-radius:10px;font:600 var(--ui-size-micro) var(--ui-font-mono);text-transform:uppercase;color:var(--env-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;vertical-align:middle;}
.chappa-env-pill[data-tone="ok"]{color:var(--env-ok);border-color:var(--env-ok);}
.chappa-env-pill[data-tone="warn"]{color:var(--env-warn);border-color:var(--env-warn);}
.chappa-env-pill[data-tone="bad"]{color:var(--env-bad);border-color:var(--env-bad);}
.chappa-env-pill[data-tone="muted"]{border-style:dashed;}
.chappa-env-namebar{display:flex;align-items:center;gap:6px;min-width:0;}
.chappa-env-name{flex:0 1 auto;min-width:0;border:0;background:none;padding:0;color:var(--env-fg);font:600 var(--ui-size-body) var(--ui-font-mono);text-align:left;cursor:pointer;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-env-name:focus-visible{outline:1px solid var(--env-link);}
.chappa-env-badges{display:flex;gap:4px;flex:none;}
.chappa-env-badges:empty{display:none;}
.chappa-env-sub{font:var(--ui-size-caption) var(--ui-font-sans);color:var(--env-muted);}
.chappa-env-mode{font:600 var(--ui-size-caption) var(--ui-font-mono);color:var(--env-fg);}
.chappa-env-ref{font:var(--ui-size-micro) var(--ui-font-mono);color:var(--env-muted);}
.chappa-env-uptime{font:var(--ui-size-caption) var(--ui-font-mono);color:var(--env-fg);}
.chappa-env-links{display:flex;flex-direction:column;gap:1px;}
.chappa-env-link{display:block;max-width:100%;border:0;background:none;padding:0;color:var(--env-link);font:var(--ui-size-micro) var(--ui-font-mono);cursor:pointer;text-align:left;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-env-link:hover{text-decoration:underline;}
.chappa-env-more{border:1px solid transparent;border-radius:var(--ui-radius-sm);background:none;color:var(--env-muted);font:var(--ui-size-title) var(--ui-font-sans);line-height:1;padding:1px 5px;cursor:pointer;}
.chappa-env-more:hover,.chappa-env-more:focus-visible,.chappa-env-more[aria-expanded="true"]{border-color:var(--env-line);color:var(--env-fg);}
.chappa-env-inline{position:absolute;right:40px;top:50%;transform:translateY(-50%);display:none;background:var(--env-pop-bg);padding:2px 4px;border:1px solid var(--env-line);border-radius:5px;}
.chappa-env-row:hover .chappa-env-inline,.chappa-env-row:focus-within .chappa-env-inline{display:block;}
.chappa-env-inline .chappa-sv-actions:empty{display:none;}
.chappa-env-menu{position:fixed;z-index:50;min-width:150px;padding:6px;background:var(--env-pop-bg);border:1px solid var(--env-line);border-radius:var(--ui-radius-md);box-shadow:0 6px 18px var(--ui-shadow-menu);}
.chappa-env-menu .chappa-sv-actions{flex-direction:column;align-items:stretch;}
.chappa-env-menu-empty{font:var(--ui-size-small) var(--ui-font-sans);color:var(--env-faint);padding:2px 4px;}
.chappa-env-page-body{display:flex;flex-direction:column;gap:10px;}
.chappa-env-page-state{display:flex;align-items:center;gap:8px;font:var(--ui-size-small) var(--ui-font-sans);color:var(--env-muted);}
.chappa-env-page-grid{display:grid;grid-template-columns:max-content 1fr;gap:4px 14px;font:var(--ui-size-small) var(--ui-font-sans);color:var(--env-fg);}
.chappa-env-page-grid dt{color:var(--env-muted);}
.chappa-env-page-grid dd{margin:0;overflow-wrap:anywhere;}
.chappa-env-page-links{display:flex;flex-wrap:wrap;gap:6px;}
.chappa-env-page-links .chappa-env-link{font-size:var(--ui-size-small);}
.chappa-env-gone{font:var(--ui-size-small) var(--ui-font-sans);color:var(--env-warn);}
.chappa-env-verdict{border:1px solid var(--env-faint);border-radius:10px;background:none;padding:0 9px;line-height:18px;color:var(--env-muted);font:600 var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;}
.chappa-env-verdict[data-tone="ok"]{border-color:var(--env-ok);color:var(--env-ok);}
.chappa-env-verdict[data-tone="warn"]{border-color:var(--env-warn);color:var(--env-warn);}
.chappa-env-verdict[data-tone="bad"]{border-color:var(--env-bad);color:var(--env-bad);}
.chappa-env-verdict[aria-expanded="true"]{background:var(--env-head-bg);}
.chappa-env-qchips{display:flex;flex-wrap:wrap;gap:3px 4px;align-items:center;font:var(--ui-size-caption) var(--ui-font-sans);}
.chappa-env-qchips:empty{display:none;}
.chappa-env-counts{display:flex;flex-wrap:wrap;align-items:baseline;gap:2px 6px;font:var(--ui-size-caption) var(--ui-font-sans);color:var(--env-muted);}
.chappa-env-count[data-tone="bad"]{color:var(--env-bad);}
.chappa-env-count[data-tone="warn"]{color:var(--env-warn);}
.chappa-env-sep{opacity:.6;}
.chappa-env-nd,.chappa-env-details-toggle{border:0;background:none;padding:0;color:var(--env-link);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;}
.chappa-env-nd:hover,.chappa-env-details-toggle:hover{text-decoration:underline;}
.chappa-env-identity{display:flex;flex-wrap:wrap;align-items:baseline;gap:2px 6px;min-width:0;font:var(--ui-size-caption) var(--ui-font-sans);color:var(--env-faint);}
.chappa-env-identity:empty{display:none;}
.chappa-env-host{border:0;background:none;padding:0;color:var(--env-link);font:var(--ui-size-caption) var(--ui-font-mono);cursor:pointer;}
.chappa-env-host:hover{text-decoration:underline;}
.chappa-env-checks,.chappa-env-qdetails{display:flex;flex-direction:column;gap:6px;padding:6px 8px;border:1px solid var(--env-line);border-radius:5px;font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-env-check{display:flex;align-items:baseline;gap:6px;border:0;background:none;padding:0;color:var(--env-fg);font:inherit;text-align:left;}
button.chappa-env-check{cursor:pointer;}
.chappa-env-check-mark{flex:none;width:12px;font-weight:600;color:var(--env-muted);}
.chappa-env-check[data-tone="ok"] .chappa-env-check-mark{color:var(--env-ok);}
.chappa-env-check[data-tone="warn"] .chappa-env-check-mark{color:var(--env-warn);}
.chappa-env-check[data-tone="bad"] .chappa-env-check-mark{color:var(--env-bad);}
.chappa-env-qdetails-title{font-weight:600;color:var(--env-muted);}
.chappa-env-qdetails .chappa-env-page-grid{gap:2px 14px;}
.chappa-env-qdetails .chappa-sv-actions:empty{display:none;}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = ENVIRONMENT_CSS;
  document.head.appendChild(el);
}

/** The empty-state line: why there is nothing to show. */
export function environmentEmptyText(input: EnvironmentViewInput): string {
  if (input.servedBy.length === 0) {
    return input.unserved ?? "No trusted source serves an environment. Add one as a source command in a project's chappa.yml, or attach one in Settings ▸ Sources.";
  }
  if (!input.model.hasData) return `Waiting for the first answer from ${input.servedBy.join(", ")}.`;
  return "";
}

/** The toggle's text for a block with `n` components not deployed. */
export function notDeployedToggleText(n: number): string {
  return `Show components that are not deployed (${n})`;
}

/** Where a stack's choices are remembered (the same store the sidebar's
 *  folds use): whether its not-deployed components show, and which of its
 *  groups are folded. */
export const notDeployedKey = (sourceId: string): string => `env-not-deployed:${sourceId}`;
export const groupFoldKey = (sourceId: string, groupId: string): string => `env-group:${sourceId}:${groupId}`;

/** Past this many characters the runner's metadata line folds to one line
 *  with a "details" toggle. */
export const META_FOLD_CHARS = 90;

/** The metadata line's text: "Instance env-0 · Slot 0 of 2 · …". */
export function metaText(meta: FactPair[]): string {
  return meta.map((m) => (m.value ? `${m.label} ${m.value}` : m.label)).join(" · ");
}

interface BlockRefs {
  el: HTMLElement;
  source: HTMLElement;
  chips: HTMLElement;
  meta: HTMLElement;
  metaText: HTMLElement;
  metaToggle: HTMLButtonElement;
  facts: HTMLElement;
  /** The status sections opened from their badges. */
  statusDetails: SectionsBlock;
  /** Those another source added, one block per adding source (their
   *  actions are that source's). */
  addedStatus: HTMLElement;
  addedStatusBlocks: Map<string, SectionsBlock>;
  /** "adds to …, which is not here". */
  note: HTMLElement;
  problems: HTMLElement;
  wait: HTMLElement;
  banners: HTMLElement;
  alerts: HTMLElement;
  toggle: HTMLButtonElement;
  /** The quieter header's parts (hidden for a source without severities). */
  verdict: HTMLButtonElement;
  qchips: HTMLElement;
  counts: HTMLElement;
  identity: HTMLElement;
  checks: HTMLElement;
  details: HTMLElement;
  /** Opens the stack's jobs (shown for a stack of a project). */
  jobs: HTMLButtonElement;
  /** A Details section's actions, per section id, kept across repaints. */
  detailActions: Map<string, ActionsCell>;
  table: HTMLElement;
  groups: HTMLElement;
  sig: string;
  block: EnvBlock | null;
}

const SEVERITY_TONE: Record<Severity, Tone> = { ok: "ok", warning: "warn", problem: "bad", info: "muted" };
const SEVERITY_MARK: Record<Severity, string> = { ok: "✓", warning: "!", problem: "✗", info: "·" };

/** The quieter header's not-deployed count, which is its toggle. */
export function notDeployedCountText(n: number, shown: boolean): string {
  return `${n} not deployed ${shown ? "▾" : "▸"}`;
}

interface GroupRefs {
  el: HTMLElement;
  toggle: HTMLButtonElement;
  actions: ActionsCell;
  rows: HTMLElement;
  sig: string;
}

interface RowRefs {
  el: HTMLElement;
  pill: HTMLElement;
  name: HTMLButtonElement;
  badges: HTMLElement;
  sub: HTMLElement;
  mode: HTMLElement;
  ref: HTMLElement;
  uptime: HTMLElement;
  endpoint: HTMLElement;
  links: HTMLElement;
  more: HTMLButtonElement;
  /** Created on the first hover or focus: most rows are never reached. */
  inline: ActionsCell | null;
  sig: string;
  row: EnvRow | null;
  version: string;
}

const el = (tag: string, cls: string): HTMLElement => {
  const e = document.createElement(tag);
  e.className = cls;
  return e;
};

/** A text button of the header; pressing it leaves focus where it was. */
function smallButton(cls: string, onClick: () => void): HTMLButtonElement {
  const b = document.createElement("button");
  b.type = "button";
  b.className = cls;
  b.addEventListener("mousedown", (e) => e.preventDefault());
  b.addEventListener("click", onClick);
  return b;
}

const rowTarget = (row: EnvRow): ActionTarget => ({ sourceId: row.sourceId, sourceLabel: row.sourceLabel, view: "environment", key: row.id });

/** A row's own actions: its `actions` (a section's are on its page). */
const rowOnly = (row: EnvRow): readonly string[] | undefined =>
  row.sections.some((s) => (s.actions ?? []).length > 0) ? row.actionIds : undefined;

export class EnvironmentView {
  private readonly frame: ViewFrame;
  private readonly blocks = new Map<string, BlockRefs>();
  private readonly groups = new Map<string, GroupRefs>();
  private readonly rows = new Map<string, RowRefs>();
  /** Per source, read from the store on first sight. */
  private readonly showNotDeployed = new Map<string, boolean>();
  /** Status badges the user opened or closed, per source, id and tone: a
   *  status that changes tone falls back to its default (open unless ok). */
  private readonly statusOpen = new Map<string, boolean>();
  /** Sources whose metadata line is unfolded. */
  private readonly metaOpen = new Set<string>();
  /** Sources whose problem banner lists every row. */
  private readonly problemsOpen = new Set<string>();
  /** Sources whose verdict shows its checks, and whose Details are open. */
  private readonly checksOpen = new Set<string>();
  private readonly detailsOpen = new Set<string>();
  private input: EnvironmentViewInput | null = null;
  /** A focus asked for before the row exists (the first answer pending). */
  private pendingFocus: { id: string; sourceId?: string } | null = null;
  private focusedKey: string | null = null;
  /** The one "⋯" menu, moved to whichever row opened it. */
  private menu: { el: HTMLElement; cell: ActionsCell; key: string; opener: HTMLButtonElement } | null = null;
  /** The component page open over the view, if any. */
  private detail: ComponentPage | null = null;
  private factsPage: FactsPage | null = null;
  /** The deps every part of the page uses: panels stack over this view. */
  private readonly ui: SourceViewDeps;
  /** The podman machine as last asked (for a `machine` fix): its state,
   *  when it was asked, and whether a start is under way. */
  private readonly machine: { state: ContainedEngineStateDto | null; asked: number | null; busy: boolean } = { state: null, asked: null, busy: false };

  constructor(private readonly deps: SourceViewDeps) {
    injectStyles();
    this.frame = new ViewFrame("Environment", "environment", () => deps.onClose(), deps.refresh ? () => deps.refresh!() : undefined);
    this.ui = withPanels(() => this.frame, deps);
    this.frame.host.addEventListener("keydown", this.onMenuKey, true);
    document.addEventListener("mousedown", this.onOutside, true);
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
  }

  get active(): boolean {
    return this.frame.active;
  }

  setActive(active: boolean): void {
    if (!active) this.closeMenu();
    this.frame.setActive(active);
  }

  /** Where the view's arrow returns. */
  setBackTo(where: string): void {
    this.frame.setBackTo(where);
  }

  update(input: EnvironmentViewInput): void {
    this.input = input;
    this.paint();
    this.repaintPages();
    if (this.pendingFocus) this.focus(this.pendingFocus.id, this.pendingFocus.sourceId);
  }

  dispose(): void {
    this.closeMenu();
    document.removeEventListener("mousedown", this.onOutside, true);
    this.frame.dispose();
  }

  /** Scroll to a component's row and mark it. Its group unfolds and, for a
   *  not-deployed one, its block shows those first. Without `sourceId` the
   *  first source with that component wins. Answers whether the row was
   *  found; a row not there yet is focused when it arrives. */
  focus(componentId: string, sourceId?: string): boolean {
    const blocks = this.input?.model.blocks.filter((b) => sourceId === undefined || b.sourceId === sourceId) ?? [];
    let found: { row: EnvRow; group: EnvGroup } | null = null;
    for (const b of blocks) {
      for (const g of b.groups) {
        const row = g.rows.find((r) => r.id === componentId);
        if (row) {
          found = { row, group: g };
          break;
        }
      }
      if (found) break;
    }
    if (!found) {
      // Before the first answer the row may yet arrive; after it, it is gone.
      this.pendingFocus = this.input?.model.hasData ? null : { id: componentId, ...(sourceId !== undefined ? { sourceId } : {}) };
      return false;
    }
    const { row, group } = found;
    this.pendingFocus = null;
    this.frame.clearSubpages();
    let repaint = false;
    if (row.notDeployed && !this.notDeployedShown(row.sourceId)) {
      this.setNotDeployed(row.sourceId, true);
      repaint = true;
    }
    if (readCollapsed(groupFoldKey(row.sourceId, group.id))) {
      writeCollapsed(groupFoldKey(row.sourceId, group.id), false);
      repaint = true;
    }
    if (repaint) this.paint();
    if (this.focusedKey) this.rows.get(this.focusedKey)?.el.classList.remove("focused");
    const refs = this.rows.get(row.key);
    if (!refs) return false;
    this.focusedKey = row.key;
    refs.el.classList.add("focused");
    refs.el.scrollIntoView?.({ block: "center" });
    return true;
  }

  private notDeployedShown(sourceId: string): boolean {
    let shown = this.showNotDeployed.get(sourceId);
    if (shown === undefined) {
      shown = readCollapsed(notDeployedKey(sourceId));
      this.showNotDeployed.set(sourceId, shown);
    }
    return shown;
  }

  private setNotDeployed(sourceId: string, shown: boolean): void {
    this.showNotDeployed.set(sourceId, shown);
    writeCollapsed(notDeployedKey(sourceId), shown);
  }

  private paint(): void {
    const input = this.input;
    if (!input) return;
    const { model } = input;
    this.frame.paintStatus(model.freshness, model.needsUpdate, this.deps.now());
    // The page header holds each shown stack's own buttons: what its
    // manifest declares for the header, then what its answer offers the
    // whole stack (its top-level `actions`; banner and section actions
    // share the key and stay where they are drawn).
    // A source that adds to a stack brings its own buttons, asked of it
    // alone, after the stack's.
    const header = headerTargets(
      input.sources,
      model.blocks.flatMap((b) => [
        { sourceId: b.sourceId, sourceLabel: b.sourceLabel, own: b.actionIds },
        ...b.added.map((a) => ({ sourceId: a.sourceId, sourceLabel: a.sourceLabel, own: a.actionIds })),
      ]),
      "environment",
    );
    this.frame.paintHeaderActions(this.ui, header, header.map((t) => `${t.sourceId}:${input.versions[t.sourceId] ?? 0}`).join(","));
    const liveBlocks = new Set<string>();
    const liveGroups = new Set<string>();
    const liveRows = new Set<string>();
    model.blocks.forEach((b, i) => {
      liveBlocks.add(b.sourceId);
      const version = `${b.sourceId}:${input.versions[b.sourceId] ?? 0}`;
      const refs = this.blockRefs(b.sourceId);
      this.paintBlock(refs, b, version);
      placeAt(this.frame.content, refs.el, i);
      const shown = this.notDeployedShown(b.sourceId);
      let gi = 0;
      for (const g of b.groups) {
        const rows = shown ? g.rows : g.rows.filter((r) => !r.notDeployed);
        if (rows.length === 0) continue;
        const gk = `${b.sourceId}\u001f${g.id}`;
        liveGroups.add(gk);
        const grefs = this.groupRefs(gk, b.sourceId, g.id);
        this.paintGroup(grefs, b, g, version);
        placeAt(refs.groups, grefs.el, gi++);
        rows.forEach((row, j) => {
          liveRows.add(row.key);
          const r = this.rowRefs(row.key);
          this.paintRow(r, row, version);
          placeAt(grefs.rows, r.el, j);
        });
        truncate(grefs.rows, rows.length);
      }
      truncate(refs.groups, gi);
      refs.table.hidden = gi === 0;
    });
    truncate(this.frame.content, model.blocks.length);
    for (const k of [...this.blocks.keys()]) if (!liveBlocks.has(k)) this.blocks.delete(k);
    for (const k of [...this.groups.keys()]) if (!liveGroups.has(k)) this.groups.delete(k);
    for (const k of [...this.rows.keys()]) if (!liveRows.has(k)) this.rows.delete(k);
    if (this.menu && !liveRows.has(this.menu.key)) this.closeMenu();
    paintEmpty(this.frame.empty, environmentEmptyText(input), input.servedBy.length === 0 ? this.deps.openSourcesSettings : undefined);
  }

  private blockRefs(sourceId: string): BlockRefs {
    let refs = this.blocks.get(sourceId);
    if (refs) return refs;
    const root = el("section", "chappa-env-block");
    root.dataset.source = sourceId;
    const head = el("div", "chappa-env-head");
    const titleline = el("div", "chappa-env-titleline");
    const source = el("span", "chappa-env-source");
    const chips = el("span", "chappa-env-chips");
    titleline.append(source, chips);
    const meta = el("div", "chappa-env-meta");
    const metaTextEl = el("span", "chappa-env-meta-text");
    const metaToggle = document.createElement("button");
    metaToggle.type = "button";
    metaToggle.className = "chappa-env-meta-toggle";
    metaToggle.addEventListener("click", () => {
      if (this.metaOpen.has(sourceId)) this.metaOpen.delete(sourceId);
      else this.metaOpen.add(sourceId);
      this.paint();
    });
    meta.append(metaTextEl, metaToggle);
    const facts = el("div", "chappa-env-factsline");
    const statusDetails = new SectionsBlock(this.ui);
    statusDetails.el.classList.add("chappa-env-status-details");
    const problems = el("div", "chappa-env-problems");
    problems.setAttribute("role", "status");
    const wait = el("div", "chappa-env-wait");
    const banners = el("div", "chappa-env-banners");
    const alerts = el("div", "chappa-env-alerts");
    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "chappa-env-toggle";
    toggle.addEventListener("mousedown", (e) => e.preventDefault());
    toggle.addEventListener("click", () => {
      this.setNotDeployed(sourceId, !this.notDeployedShown(sourceId));
      this.paint();
    });
    const jobs = smallButton("chappa-env-jobs-link", () => this.openJobs(sourceId));
    jobs.textContent = "Jobs";
    jobs.title = "Build, run and test jobs in containers, and their runs";
    jobs.hidden = true;
    titleline.appendChild(jobs);
    const verdict = smallButton("chappa-env-verdict", () => this.flip(this.checksOpen, sourceId));
    const qchips = el("span", "chappa-env-qchips");
    titleline.insertBefore(verdict, chips);
    titleline.insertBefore(qchips, chips);
    const counts = el("div", "chappa-env-counts");
    const identity = el("div", "chappa-env-identity");
    const checks = el("div", "chappa-env-checks");
    checks.setAttribute("role", "list");
    const details = el("div", "chappa-env-qdetails");
    const note = el("div", "chappa-env-note");
    const addedStatus = el("div", "chappa-env-status-details chappa-env-added-status");
    head.append(titleline, meta, note, counts, identity, facts, checks, details, statusDetails.el, addedStatus, wait, problems, banners, alerts, toggle);
    const table = el("div", "chappa-env-table");
    table.setAttribute("role", "table");
    const cols = el("div", "chappa-env-cols chappa-env-grid");
    cols.setAttribute("role", "row");
    for (const name of ENV_COLUMNS) {
      const c = el("span", "chappa-env-col");
      c.setAttribute("role", "columnheader");
      c.textContent = name;
      cols.appendChild(c);
    }
    const groups = el("div", "chappa-env-groups");
    table.append(cols, groups);
    root.append(head, table);
    refs = {
      el: root,
      source,
      chips,
      meta,
      metaText: metaTextEl,
      metaToggle,
      facts,
      statusDetails,
      addedStatus,
      addedStatusBlocks: new Map(),
      note,
      problems,
      wait,
      banners,
      alerts,
      toggle,
      verdict,
      qchips,
      counts,
      identity,
      checks,
      details,
      jobs,
      detailActions: new Map(),
      table,
      groups,
      sig: "",
      block: null,
    };
    this.blocks.set(sourceId, refs);
    return refs;
  }

  private paintBlock(refs: BlockRefs, b: EnvBlock, version: string): void {
    refs.block = b;
    // The view's own target (no key): its banners' and sections' actions.
    // The stack-wide ones are the page header's (see `paint`).
    const own: ActionTarget = { sourceId: b.sourceId, sourceLabel: b.sourceLabel, view: "environment", key: null };
    // What another source added is drawn after the stack's own, labelled,
    // its actions judged and run through that source alone.
    paintBanners(refs.banners, this.ui, [
      ...b.banners.map((banner) => ({ banner, ctx: { sourceId: b.sourceId, target: own, version } })),
      ...b.added.flatMap((a) => a.banners.map((banner) => ({ banner, ctx: this.addedCtx(a) }))),
    ]);
    const quiet = b.quiet;
    const open = b.statuses.filter((s) => this.statusShown(b.sourceId, s, quiet !== null));
    refs.statusDetails.update(
      open.map((s) => s.section),
      { sourceId: b.sourceId, target: own, version },
    );
    const addedOpen = b.added.flatMap((a) => a.statuses.filter((s) => this.statusShown(a.sourceId, s, quiet !== null)));
    this.paintAddedStatus(refs, b, addedOpen);
    const shown = this.notDeployedShown(b.sourceId);
    const metaOpen = this.metaOpen.has(b.sourceId);
    const problemsOpen = this.problemsOpen.has(b.sourceId);
    const checksOpen = this.checksOpen.has(b.sourceId);
    const detailsOpen = this.detailsOpen.has(b.sourceId);
    if (quiet && detailsOpen) this.loadDetailActions(refs, quiet, own, version);
    const hosts = this.hostsOf(b.sourceId);
    const alerts = [...b.alerts.filter((a) => !a.state), ...b.added.flatMap((a) => a.alerts)];
    // A fix's button depends on more than the answer (a command that
    // started, a machine that stopped): what it would do is in the sig.
    const fixes = alerts.map((a) => this.fixFor(b, a));
    const sig = JSON.stringify([
      fixes.map((f) => (f ? [f.kind, f.label, f.title] : null)),
      b.sourceLabel,
      b.title,
      b.note,
      b.added.map((a) => [a.sourceId, a.sourceLabel, a.factsLine, a.statuses.map((s) => [s.id, s.text, s.tone, s.title]), a.alerts, a.facts.length]),
      addedOpen.map((s) => [s.from?.sourceId, s.id]),
      b.hasData,
      b.chips,
      b.factsLine,
      b.meta,
      b.statuses.map((s) => [s.id, s.text, s.tone, s.title]),
      open.map((s) => s.id),
      b.problems,
      b.facts.length,
      b.alerts,
      // An alert links to its banner while that banner is drawn.
      b.banners.map((x) => x.id),
      b.notDeployed,
      shown,
      metaOpen,
      problemsOpen,
      quiet,
      checksOpen,
      detailsOpen,
      hosts,
      this.input?.sources?.map((s) => [s.id, s.trusted, s.issueKeys ?? null]) ?? null,
    ]);
    refs.jobs.hidden = this.projectOf(b.sourceId) === null;
    if (sig === refs.sig) return;
    refs.sig = sig;
    refs.source.textContent = b.title;
    refs.source.title = b.title === b.sourceLabel ? "" : `Served by ${b.sourceLabel}`;
    refs.note.textContent = b.note ?? "";
    const hasFacts = b.facts.length > 0 || b.added.some((a) => a.facts.length > 0);
    // The quieter header takes the place of the count chips, the facts
    // line, the meta line and the not-deployed checkbox.
    refs.verdict.hidden = quiet === null;
    refs.qchips.hidden = quiet === null;
    refs.counts.hidden = quiet === null;
    refs.identity.hidden = quiet === null;
    refs.checks.hidden = quiet === null || !checksOpen;
    refs.details.hidden = quiet === null || !detailsOpen;
    refs.chips.hidden = quiet !== null;
    refs.facts.hidden = quiet !== null;
    if (quiet) {
      refs.meta.hidden = true;
      refs.toggle.hidden = true;
      this.paintQuiet(refs, b, quiet, { shown, checksOpen, detailsOpen, open: [...open, ...addedOpen], hasFacts });
      refs.wait.textContent = b.hasData ? "" : `Waiting for the first answer from ${b.sourceLabel}.`;
      this.paintProblems(refs.problems, b, problemsOpen);
      paintAlerts(refs.alerts, alerts, fixes);
      return;
    }
    refs.chips.textContent = "";
    for (const c of b.chips) refs.chips.appendChild(chipEl(c));
    const meta = metaText(b.meta);
    refs.meta.hidden = meta === "";
    refs.metaText.textContent = meta;
    refs.metaText.title = meta;
    const long = meta.length > META_FOLD_CHARS;
    refs.meta.classList.toggle("open", long && metaOpen);
    refs.metaToggle.hidden = !long;
    refs.metaToggle.textContent = metaOpen ? "less" : "details";
    refs.metaToggle.setAttribute("aria-expanded", String(metaOpen));
    refs.facts.textContent = "";
    for (const s of b.statuses) refs.facts.appendChild(this.statusEl(b.sourceId, s, open.includes(s)));
    for (const a of b.added) for (const s of a.statuses) refs.facts.appendChild(this.statusEl(a.sourceId, s, addedOpen.includes(s)));
    for (const f of [...b.factsLine, ...b.added.flatMap((a) => a.factsLine)]) {
      const pair = el("span", "chappa-env-fact");
      if (f.tone) pair.dataset.tone = f.tone;
      const label = document.createElement("b");
      label.textContent = `${f.label}:`;
      pair.append(label, f.value);
      pair.title = `${f.section}: ${f.label} ${f.value}`;
      if (f.from) {
        pair.dataset.from = f.from.sourceId;
        pair.appendChild(fromChip(f.from.sourceLabel));
        pair.title += `\nfrom ${f.from.sourceLabel}`;
      }
      refs.facts.appendChild(pair);
    }
    if (hasFacts) {
      const more = document.createElement("button");
      more.type = "button";
      more.className = "chappa-env-details-link";
      more.textContent = "Details";
      more.title = "Every fact of the stack, with its actions";
      more.addEventListener("click", () => this.openFacts(b.sourceId));
      refs.facts.appendChild(more);
    }
    refs.wait.textContent = b.hasData ? "" : `Waiting for the first answer from ${b.sourceLabel}.`;
    this.paintProblems(refs.problems, b, problemsOpen);
    paintAlerts(refs.alerts, alerts, fixes);
    refs.toggle.hidden = b.notDeployed === 0;
    refs.toggle.textContent = notDeployedToggleText(b.notDeployed);
    refs.toggle.setAttribute("aria-pressed", String(shown));
  }

  /** The button an alert's fix gets now, or null: only while what it
   *  names is offered (the action drawn on that target, the command there
   *  and idle, the machine stopped and startable), never for what another
   *  source added. */
  private fixFor(b: EnvBlock, a: EnvAlert): FixButton | null {
    const fix = a.fix;
    if (!fix || a.from) return null;
    switch (fix.kind) {
      case "action":
      case "log":
      case "check":
      case "custom": {
        if (!fixOffered(b, fix)) return null;
        const label = fixLabel(fix, fixComponentLabel(b, fix));
        const title =
          fix.kind === "log"
            ? "Open the last job's log"
            : fix.kind === "check"
              ? "Run the component's own data-safety check now"
              : fix.kind === "custom"
                ? `Run the stack's custom action ${label}, with its confirm`
                : `Run the stack's own ${label} action, with its confirm`;
        return { kind: fix.kind, label, title, press: () => this.pressFix(b, fix, label) };
      }
      case "command": {
        const fx = this.deps.fixes;
        const found = fx?.command(b.sourceId, fix.command);
        if (!fx || !found) return null;
        const label = fixLabel(fix);
        const name = fix.command;
        return {
          kind: "command",
          label,
          title: `Start the command ${name}: ${found.command}`,
          press: () => fx.runCommand(b.sourceId, name).catch((e) => this.ui.say(`${label}: ${e instanceof Error ? e.message : String(e)}`, "error")),
        };
      }
      case "machine":
        return this.machineFix();
    }
  }

  /** Press an action fix: the source's judged action for that target,
   *  run exactly as its button runs it; gone or disabled meanwhile, said. */
  private async pressFix(b: EnvBlock, fix: Extract<EnvFix, { kind: "action" | "log" | "check" | "custom" }>, label: string): Promise<void> {
    const t: ActionTarget = { sourceId: b.sourceId, sourceLabel: b.sourceLabel, view: "environment", key: fix.key };
    let entries: Awaited<ReturnType<SourceViewDeps["actions"]>>;
    try {
      entries = await this.ui.actions(t.sourceId, t.view, t.key);
    } catch (e) {
      this.ui.say(`${label}: ${e instanceof Error ? e.message : String(e)}`, "error");
      return;
    }
    const entry = entries.find((e) => e.action.id === fix.action);
    if (!entry) {
      this.ui.say(`${label}: it is not offered now.`, "error");
      return;
    }
    const state = actionButtonState(entry);
    if (state.hidden || state.disabled) {
      this.ui.say(`${label}: ${state.title}`, "error");
      return;
    }
    await pressAction(this.ui, t, entry);
  }

  /** The podman machine's button: asked of the app at most every
   *  {@link MACHINE_RECHECK_MS} (it runs podman), shown while the machine
   *  is stopped and the app can start it. */
  private machineFix(): FixButton | null {
    const engine = this.deps.fixes?.engine;
    if (!engine) return null;
    const now = this.deps.now();
    if (!this.machine.busy && (this.machine.asked === null || now - this.machine.asked >= MACHINE_RECHECK_MS)) {
      this.machine.asked = now;
      engine
        .state()
        .then((s) => {
          this.machine.state = s;
        })
        .catch(() => {
          this.machine.state = null;
        })
        .finally(() => this.paint());
    }
    const s = this.machine.state;
    if (!s?.can_start) return null;
    const label = fixLabel({ kind: "machine" });
    return {
      kind: "machine",
      label,
      title: s.machine ? `${s.say} Start ${s.machine}.` : s.say,
      press: async () => {
        this.machine.busy = true;
        try {
          const after = await engine.start();
          this.machine.state = after;
          this.ui.say(after.say, after.state === "error" ? "error" : "info");
        } catch (e) {
          this.ui.say(`${label}: ${e instanceof Error ? e.message : String(e)}`, "error");
        } finally {
          this.machine.busy = false;
          this.machine.asked = this.deps.now();
          this.paint();
        }
      },
    };
  }

  /** How the parts `a` added are drawn: as its own, labelled. */
  private addedCtx(a: EnvAdded): SectionsContext {
    return {
      sourceId: a.sourceId,
      target: { sourceId: a.sourceId, sourceLabel: a.sourceLabel, view: "environment", key: null },
      version: this.versionOf(a.sourceId),
      from: a.sourceLabel,
    };
  }

  /** The status sections other sources added that are open: one block per
   *  adding source, after the stack's own. */
  private paintAddedStatus(refs: BlockRefs, b: EnvBlock, open: EnvStatus[]): void {
    const live = new Set<string>();
    let i = 0;
    for (const a of b.added) {
      const sections = open.filter((s) => s.from?.sourceId === a.sourceId).map((s) => s.section);
      if (!sections.length) continue;
      live.add(a.sourceId);
      let block = refs.addedStatusBlocks.get(a.sourceId);
      if (!block) {
        block = new SectionsBlock(this.ui);
        block.el.dataset.from = a.sourceId;
        refs.addedStatusBlocks.set(a.sourceId, block);
      }
      block.update(sections, this.addedCtx(a));
      placeAt(refs.addedStatus, block.el, i++);
    }
    truncate(refs.addedStatus, i);
    for (const k of [...refs.addedStatusBlocks.keys()]) if (!live.has(k)) refs.addedStatusBlocks.delete(k);
  }

  private statusKey(sourceId: string, s: EnvStatus): string {
    return `${sourceId}\u001f${s.id}\u001f${s.tone}`;
  }

  /** Whether a status section shows its rows: as the user left it, else
   *  open exactly when something is not ok. Under the quieter header they
   *  start closed: its chip already says what is wrong. */
  private statusShown(sourceId: string, s: EnvStatus, quiet = false): boolean {
    return this.statusOpen.get(this.statusKey(sourceId, s)) ?? (!quiet && s.tone !== "ok");
  }

  private flip(set: Set<string>, sourceId: string): void {
    if (set.has(sourceId)) set.delete(sourceId);
    else set.add(sourceId);
    this.paint();
  }

  /** The hosts a source may link to, as its trusted manifest declares them. */
  private hostsOf(sourceId: string): readonly string[] {
    const s = this.input?.sources?.find((x) => x.id === sourceId);
    return s?.trusted ? (s.trust?.linkHosts ?? []) : [];
  }

  /** Each Details section's own actions, judged as the view's (no key). */
  private loadDetailActions(refs: BlockRefs, quiet: QuietHeader, own: ActionTarget, version: string): void {
    for (const { section, from } of quiet.details) {
      const ids = actionIds(section.actions);
      if (!ids.length) continue;
      const key = detailKey(section, from);
      let cell = refs.detailActions.get(key);
      if (!cell) {
        cell = new ActionsCell(this.ui);
        refs.detailActions.set(key, cell);
      }
      // A section another source added: its actions are that source's.
      if (from) cell.load([{ sourceId: from.sourceId, sourceLabel: from.sourceLabel, view: "environment", key: null }], this.versionOf(from.sourceId), ids);
      else cell.load([own], version, ids);
    }
  }

  /** The quieter header: verdict and the entries that are not ok beside
   *  it, the counts once as text (the not-deployed count is its toggle),
   *  one identity line, and the checks and Details it opens. */
  private paintQuiet(
    refs: BlockRefs,
    b: EnvBlock,
    q: QuietHeader,
    st: { shown: boolean; checksOpen: boolean; detailsOpen: boolean; open: EnvStatus[]; hasFacts: boolean },
  ): void {
    const sourceId = b.sourceId;
    // An entry's badge is its own copy of the section's: match by id and
    // by the source that sent it.
    const isOpen = (s: EnvStatus): boolean => st.open.some((o) => o.id === s.id && o.from?.sourceId === s.from?.sourceId);
    const statusSource = (s: EnvStatus): string => s.from?.sourceId ?? sourceId;
    refs.verdict.textContent = q.verdict.text;
    refs.verdict.dataset.tone = q.verdict.tone;
    refs.verdict.title = `${q.verdict.title}\n${st.checksOpen ? "Hide" : "Show"} the checks`;
    refs.verdict.setAttribute("aria-expanded", String(st.checksOpen));

    refs.qchips.textContent = "";
    for (const e of q.chips) {
      if (e.status) {
        refs.qchips.appendChild(this.statusEl(statusSource(e.status), e.status, isOpen(e.status), SEVERITY_TONE[e.severity]));
        continue;
      }
      const chip = el("span", "chappa-env-fact chappa-env-qchip");
      chip.dataset.tone = SEVERITY_TONE[e.severity];
      chip.dataset.entry = e.id;
      const label = document.createElement("b");
      label.textContent = `${e.label}:`;
      chip.append(label, e.value);
      chip.title = `${e.section}: ${e.label} ${e.value}`;
      if (e.from) {
        chip.dataset.from = e.from.sourceId;
        chip.appendChild(fromChip(e.from.sourceLabel));
        chip.title += `\nfrom ${e.from.sourceLabel}`;
      }
      refs.qchips.appendChild(chip);
    }
    for (const c of b.jobs) if (c.tone !== "ok") refs.qchips.appendChild(chipEl(c));

    refs.counts.textContent = "";
    const sep = (): void => {
      if (!refs.counts.firstChild) return;
      const s = el("span", "chappa-env-sep");
      s.textContent = "·";
      refs.counts.appendChild(s);
    };
    for (const c of q.counts) {
      sep();
      const span = el("span", "chappa-env-count");
      span.dataset.count = c.key;
      span.dataset.tone = c.tone;
      span.textContent = c.text;
      span.title = c.title;
      refs.counts.appendChild(span);
    }
    if (b.notDeployed > 0) {
      sep();
      const nd = smallButton("chappa-env-nd", () => {
        this.setNotDeployed(sourceId, !this.notDeployedShown(sourceId));
        this.paint();
      });
      nd.textContent = notDeployedCountText(b.notDeployed, st.shown);
      nd.title = `${st.shown ? "Hide" : "Show"} the components that are not deployed`;
      nd.setAttribute("aria-pressed", String(st.shown));
      refs.counts.appendChild(nd);
    }
    if (q.details.length || st.hasFacts) {
      sep();
      const more = smallButton("chappa-env-details-toggle", () => this.flip(this.detailsOpen, sourceId));
      more.textContent = `Details ${st.detailsOpen ? "▴" : "▾"}`;
      more.title = "Instance, ports, definition and the rest of what the stack reports";
      more.setAttribute("aria-expanded", String(st.detailsOpen));
      refs.counts.appendChild(more);
    }

    refs.identity.textContent = "";
    const hosts = this.hostsOf(sourceId);
    for (const e of q.identity) {
      if (refs.identity.firstChild) {
        const s = el("span", "chappa-env-sep");
        s.textContent = "·";
        refs.identity.appendChild(s);
      }
      const text = e.value || e.label;
      // The hostname opens the stack in the browser, and only on a host
      // the source declared: anything else is plain text.
      if (e.link && onDeclaredHost(e.link.url, hosts)) {
        const url = e.link.url;
        const a = smallButton("chappa-env-host", () => openChecked(this.deps, sourceId, url));
        a.dataset.url = url;
        a.textContent = text;
        a.title = `${e.label}: open ${url} in the browser`;
        refs.identity.appendChild(a);
        continue;
      }
      const span = el("span", "chappa-env-ident");
      span.dataset.entry = e.id;
      span.title = e.label;
      paintLinkedText(span, text, this.input?.sources, this.deps);
      refs.identity.appendChild(span);
    }

    refs.checks.textContent = "";
    if (st.checksOpen) {
      for (const e of q.checks) {
        const line = e.status
          ? smallButton("chappa-env-check", () => this.toggleStatus(statusSource(e.status!), e.status!, isOpen(e.status!)))
          : el("div", "chappa-env-check");
        line.setAttribute("role", "listitem");
        line.dataset.tone = SEVERITY_TONE[e.severity];
        line.dataset.entry = e.id;
        const mark = el("span", "chappa-env-check-mark");
        mark.textContent = SEVERITY_MARK[e.severity];
        const label = el("span", "chappa-env-check-text");
        label.textContent = e.value ? `${e.label}: ${e.value}` : e.label;
        line.append(mark, label);
        line.title = e.section;
        if (e.from) {
          line.dataset.from = e.from.sourceId;
          line.appendChild(fromChip(e.from.sourceLabel));
        }
        refs.checks.appendChild(line);
      }
      if (!q.checks.length) {
        const none = el("div", "chappa-env-check");
        none.textContent = b.problems.length ? "No other checks reported." : "No checks reported; every component is as wanted.";
        refs.checks.appendChild(none);
      }
    }

    refs.details.textContent = "";
    if (st.detailsOpen) {
      for (const { section, entries, from } of q.details) {
        const title = el("div", "chappa-env-qdetails-title");
        title.textContent = section.title;
        if (from) title.appendChild(fromChip(from.sourceLabel));
        const grid = document.createElement("dl");
        grid.className = "chappa-env-page-grid";
        grid.dataset.section = section.id;
        if (from) grid.dataset.from = from.sourceId;
        // A link opens through the source that sent it.
        const linkSource = from?.sourceId ?? sourceId;
        for (const e of entries) {
          const dt = document.createElement("dt");
          dt.textContent = e.label;
          const dd = document.createElement("dd");
          dd.dataset.entry = e.id;
          if (e.link) dd.appendChild(linkButton(this.deps, linkSource, { label: e.value || e.link.label, url: e.link.url }));
          else paintLinkedText(dd, e.value, this.input?.sources, this.deps);
          grid.append(dt, dd);
        }
        refs.details.append(title, grid);
        const cell = refs.detailActions.get(detailKey(section, from));
        if (cell && actionIds(section.actions).length) refs.details.appendChild(cell.el);
      }
      if (st.hasFacts) {
        const all = smallButton("chappa-env-details-link", () => this.openFacts(sourceId));
        all.textContent = "Every fact, with its actions";
        refs.details.appendChild(all);
      }
    }
  }

  private toggleStatus(sourceId: string, s: EnvStatus, open: boolean): void {
    this.statusOpen.set(this.statusKey(sourceId, s), !open);
    this.paint();
  }

  /** A status badge; `tone` overrides the section's own (a source's
   *  `severity` decides it under the quieter header). */
  private statusEl(sourceId: string, s: EnvStatus, open: boolean, tone: Tone = s.tone): HTMLButtonElement {
    const b = smallButton("chappa-env-status", () => this.toggleStatus(sourceId, s, open));
    b.dataset.status = s.id;
    b.dataset.tone = tone;
    b.textContent = s.text;
    b.title = `${s.title}: ${open ? "hide" : "show"} the details`;
    b.setAttribute("aria-expanded", String(open));
    return b;
  }

  /** One short banner for every component in a red state: "<label>:
   *  <state>" each, a link to its row; the first few, then "and N more". */
  private paintProblems(parent: HTMLElement, b: EnvBlock, all: boolean): void {
    parent.textContent = "";
    parent.hidden = b.problems.length === 0;
    const shown = all ? b.problems : b.problems.slice(0, PROBLEMS_SHOWN);
    shown.forEach((p, i) => {
      if (i > 0) {
        const sep = el("span", "chappa-env-problem-sep");
        sep.textContent = "·";
        parent.appendChild(sep);
      }
      const link = document.createElement("button");
      link.type = "button";
      link.className = "chappa-env-problem";
      link.dataset.id = p.id;
      link.textContent = p.text;
      link.title = `${p.title}\nShow its row`;
      link.addEventListener("click", () => this.focus(p.id, b.sourceId));
      parent.appendChild(link);
    });
    const more = b.problems.length - shown.length;
    if (more > 0) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-env-problems-more";
      btn.textContent = `and ${more} more`;
      btn.title = "List every component that needs attention";
      btn.addEventListener("click", () => {
        this.problemsOpen.add(b.sourceId);
        this.paint();
      });
      parent.appendChild(btn);
    }
  }

  private groupRefs(key: string, sourceId: string, id: string): GroupRefs {
    let refs = this.groups.get(key);
    if (refs) return refs;
    const root = el("section", "chappa-env-group");
    root.dataset.group = id;
    const head = el("div", "chappa-env-group-head");
    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "chappa-env-group-toggle";
    toggle.addEventListener("click", () => {
      writeCollapsed(groupFoldKey(sourceId, id), !readCollapsed(groupFoldKey(sourceId, id)));
      this.paint();
    });
    const actions = new ActionsCell(this.ui);
    actions.el.classList.add("chappa-env-group-actions");
    head.append(toggle, actions.el);
    const rows = el("div", "chappa-env-rows");
    rows.setAttribute("role", "rowgroup");
    root.append(head, rows);
    refs = { el: root, toggle, actions, rows, sig: "" };
    this.groups.set(key, refs);
    return refs;
  }

  private paintGroup(refs: GroupRefs, b: EnvBlock, g: EnvGroup, version: string): void {
    const target: ActionTarget = { sourceId: b.sourceId, sourceLabel: b.sourceLabel, view: "environment", key: g.id };
    refs.actions.load(g.actionIds.length ? [target] : [], version, g.actionIds);
    const folded = readCollapsed(groupFoldKey(b.sourceId, g.id));
    const count = groupCountText(g.rows);
    const sig = `${g.label}\u001f${count}\u001f${folded}`;
    if (sig === refs.sig) return;
    refs.sig = sig;
    refs.toggle.textContent = "";
    const count_ = el("span", "chappa-env-group-count");
    count_.textContent = count;
    refs.toggle.append(`${folded ? "▸" : "▾"} ${g.label} `, count_);
    refs.toggle.setAttribute("aria-expanded", String(!folded));
    refs.el.classList.toggle("folded", folded);
  }

  private rowRefs(key: string): RowRefs {
    let refs = this.rows.get(key);
    if (refs) return refs;
    const root = el("div", "chappa-env-row chappa-env-grid");
    root.dataset.key = key;
    root.setAttribute("role", "row");
    const cell = (cls: string): HTMLElement => {
      const c = el("div", `chappa-env-cell ${cls}`);
      c.setAttribute("role", "cell");
      root.appendChild(c);
      return c;
    };
    const pill = el("span", "chappa-env-pill");
    cell("chappa-env-c-state").appendChild(pill);
    const comp = cell("chappa-env-c-component");
    const namebar = el("div", "chappa-env-namebar");
    const name = document.createElement("button");
    name.type = "button";
    name.className = "chappa-env-name";
    const badges = el("span", "chappa-env-badges");
    namebar.append(name, badges);
    const sub = el("span", "chappa-env-line chappa-env-sub");
    comp.append(namebar, sub);
    const srcCell = cell("chappa-env-c-source");
    const mode = el("span", "chappa-env-line chappa-env-mode");
    const ref = el("span", "chappa-env-line chappa-env-ref");
    srcCell.append(mode, ref);
    const uptime = el("span", "chappa-env-line chappa-env-uptime");
    cell("chappa-env-c-uptime").appendChild(uptime);
    const endpoint = el("span", "chappa-env-pill chappa-env-endpoint");
    cell("chappa-env-c-endpoint").appendChild(endpoint);
    const links = el("div", "chappa-env-links");
    cell("chappa-env-c-links").appendChild(links);
    const more = document.createElement("button");
    more.type = "button";
    more.className = "chappa-env-more";
    more.textContent = "⋯";
    more.setAttribute("aria-haspopup", "menu");
    more.setAttribute("aria-expanded", "false");
    cell("chappa-env-c-actions").appendChild(more);
    refs = { el: root, pill, name, badges, sub, mode, ref, uptime, endpoint, links, more, inline: null, sig: "", row: null, version: "" };
    const r = refs;
    // The row opens its page; its buttons do their own thing.
    root.addEventListener("click", (e) => {
      if ((e.target as HTMLElement).closest("button") && e.target !== name && !name.contains(e.target as Node)) return;
      if (r.row) this.openDetail(r.row.key);
    });
    const reach = (): void => this.loadInline(r);
    root.addEventListener("mouseenter", reach);
    root.addEventListener("focusin", reach);
    more.addEventListener("click", (e) => {
      e.stopPropagation();
      this.toggleMenu(r);
    });
    this.rows.set(key, refs);
    return refs;
  }

  /** The hover actions, asked for the first time the row is reached. */
  private loadInline(r: RowRefs): void {
    if (!r.row) return;
    if (!r.inline) {
      r.inline = new ActionsCell(this.ui);
      const wrap = el("div", "chappa-env-inline");
      wrap.appendChild(r.inline.el);
      wrap.addEventListener("click", (e) => e.stopPropagation());
      r.el.appendChild(wrap);
    }
    r.inline.load(r.row.hasActions ? [rowTarget(r.row)] : [], r.version, rowOnly(r.row));
  }

  private paintRow(r: RowRefs, row: EnvRow, version: string): void {
    r.row = row;
    r.version = version;
    // Rows already reached keep their actions current.
    if (r.inline) this.loadInline(r);
    if (this.menu?.key === row.key) this.menu.cell.load(row.hasActions ? [rowTarget(row)] : [], version, rowOnly(row));
    const sig = JSON.stringify([
      row.label, row.oneshot, row.state, row.tone, row.hint, row.uptime, row.source, row.sourceLine, row.endpoint, row.links, row.badges, row.alerts, row.notDeployed,
    ]);
    if (sig === r.sig) return;
    r.sig = sig;
    r.el.dataset.id = row.id;
    r.el.dataset.state = row.state;
    r.el.dataset.tone = row.tone;
    r.el.classList.toggle("dim", row.notDeployed);
    const worst = row.alerts.some((a) => a.severity === "bad") ? "bad" : row.alerts.length ? "warn" : "";
    if (worst) r.el.dataset.alert = worst;
    else delete r.el.dataset.alert;
    r.pill.dataset.tone = row.tone;
    r.pill.textContent = row.stateText;
    r.pill.title = row.stateTitle;
    r.name.textContent = row.label;
    r.name.title = `${row.id === row.label ? row.label : `${row.label} (${row.id})`}: open its page`;
    r.badges.textContent = "";
    if (row.oneshot) r.badges.appendChild(chipEl({ text: "one-shot", tone: "muted", title: "Runs to completion (a migration, a seed job)" }));
    for (const a of row.alerts) {
      const c = chipEl({ text: a.severity === "bad" ? "alert" : "warning", tone: a.severity, title: a.text });
      c.classList.add("chappa-env-row-alert");
      r.badges.appendChild(c);
    }
    for (const chip of row.badges) r.badges.appendChild(chipEl(chip));
    r.sub.textContent = row.hint;
    r.sub.title = row.hint;
    r.mode.textContent = row.source?.mode ?? "";
    r.mode.title = row.source?.title ?? "";
    r.ref.textContent = row.sourceLine;
    r.ref.title = row.source?.title ?? "";
    r.uptime.textContent = row.uptime;
    r.uptime.title = row.details.join(" · ");
    r.endpoint.textContent = row.endpoint.text;
    r.endpoint.dataset.tone = row.endpoint.tone;
    r.endpoint.title = row.endpoint.title;
    r.links.textContent = "";
    for (const link of row.links) r.links.appendChild(this.linkEl(row.sourceId, link.url, link.url, link.browser));
  }

  private linkEl(sourceId: string, url: string, text: string, browser: boolean): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chappa-env-link";
    b.dataset.url = url;
    if (browser) b.dataset.browser = "true";
    b.textContent = text;
    b.title = browser ? `Open ${url} in the browser` : `Open ${url}`;
    b.addEventListener("mousedown", (e) => e.preventDefault());
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      openChecked(this.deps, sourceId, url);
    });
    return b;
  }

  // ---- the "⋯" menu -------------------------------------------------

  private toggleMenu(r: RowRefs): void {
    if (this.menu?.key === r.row?.key) {
      this.closeMenu();
      return;
    }
    this.closeMenu();
    const row = r.row;
    if (!row) return;
    const menuEl = el("div", "chappa-env-menu");
    menuEl.setAttribute("role", "menu");
    menuEl.dataset.key = row.key;
    const cell = new ActionsCell(this.ui);
    const open = document.createElement("button");
    open.type = "button";
    open.className = "chappa-sv-action chappa-env-menu-open";
    open.textContent = "Open details";
    open.addEventListener("click", () => {
      this.closeMenu();
      this.openDetail(row.key);
    });
    const actions = el("div", "chappa-sv-actions");
    actions.appendChild(open);
    menuEl.append(actions, cell.el);
    menuEl.addEventListener("click", (e) => e.stopPropagation());
    const box = r.more.getBoundingClientRect();
    menuEl.style.top = `${Math.round(box.bottom + 2)}px`;
    menuEl.style.right = `${Math.max(8, Math.round((window.innerWidth || 0) - box.right))}px`;
    this.frame.host.appendChild(menuEl);
    this.menu = { el: menuEl, cell, key: row.key, opener: r.more };
    r.more.setAttribute("aria-expanded", "true");
    cell.load(row.hasActions ? [rowTarget(row)] : [], r.version, rowOnly(row));
    open.focus();
  }

  private closeMenu(): void {
    if (!this.menu) return;
    this.menu.opener.setAttribute("aria-expanded", "false");
    this.menu.el.remove();
    this.menu = null;
  }

  /** Escape closes the menu before it would leave the view. */
  private onMenuKey = (e: KeyboardEvent): void => {
    if (!this.menu || !isBackKey(e)) return;
    e.preventDefault();
    e.stopPropagation();
    const opener = this.menu.opener;
    this.closeMenu();
    opener.focus();
  };

  private onOutside = (e: MouseEvent): void => {
    if (!this.menu) return;
    const t = e.target as Node;
    if (this.menu.el.contains(t) || this.menu.opener.contains(t)) return;
    this.closeMenu();
  };

  // ---- pages ----------------------------------------------------------

  private findRow(key: string): EnvRow | null {
    for (const b of this.input?.model.blocks ?? []) {
      for (const g of b.groups) {
        const row = g.rows.find((r) => r.key === key);
        if (row) return row;
      }
    }
    return null;
  }

  private openDetail(key: string): void {
    const row = this.findRow(key);
    if (!row) return;
    this.closeMenu();
    this.frame.clearSubpages();
    const page = new ComponentPage(this.ui, this, row, () => this.frame.popSubpage());
    this.detail = page;
    this.frame.pushSubpage(page);
    page.update(row, this.versionOf(row.sourceId));
  }

  private openFacts(sourceId: string): void {
    const b = this.input?.model.blocks.find((x) => x.sourceId === sourceId);
    if (!b) return;
    this.frame.clearSubpages();
    const page = new FactsPage(this.ui, b, () => this.frame.popSubpage(), (id) => this.versionOf(id));
    this.factsPage = page;
    this.frame.pushSubpage(page);
    page.update(b, this.versionOf(sourceId));
  }

  private projectOf(sourceId: string): number | null {
    return this.deps.jobs?.projectOf(sourceId) ?? null;
  }

  private openJobs(sourceId: string): void {
    const jobs = this.deps.jobs;
    const project = this.projectOf(sourceId);
    const b = this.input?.model.blocks.find((x) => x.sourceId === sourceId);
    if (!jobs || project === null || !b) return;
    this.closeMenu();
    this.frame.clearSubpages();
    const page = new StackJobsPage(jobs.api, project, sourceId, b.title, () => this.frame.popSubpage(), (text, kind) => this.deps.say(text, kind));
    this.frame.pushSubpage(page);
  }

  private versionOf(sourceId: string): string {
    return `${sourceId}:${this.input?.versions[sourceId] ?? 0}`;
  }

  /** Keep an open page current with each poll. */
  private repaintPages(): void {
    if (this.detail && this.frame.subpages.includes(this.detail)) {
      this.detail.update(this.findRow(this.detail.key), this.versionOf(this.detail.sourceId));
    } else this.detail = null;
    if (this.factsPage && this.frame.subpages.includes(this.factsPage)) {
      const b = this.input?.model.blocks.find((x) => x.sourceId === this.factsPage!.sourceId) ?? null;
      this.factsPage.update(b, this.versionOf(this.factsPage.sourceId));
    } else this.factsPage = null;
  }

  /** Open a link of a component's page. */
  link(sourceId: string, url: string, text: string, browser: boolean): HTMLButtonElement {
    return this.linkEl(sourceId, url, text, browser);
  }
}

/** A component's page: everything about it, and all its actions. */
class ComponentPage implements Subpage {
  readonly el: HTMLElement;
  readonly key: string;
  readonly sourceId: string;
  private readonly header: PageHeader;
  private readonly body: HTMLElement;
  private readonly sections: SectionsBlock;
  private readonly actions: ActionsCell;
  private readonly info: HTMLElement;
  private sig = "";

  constructor(
    deps: SourceViewDeps,
    private readonly view: EnvironmentView,
    row: EnvRow,
    onBack: () => void,
  ) {
    this.key = row.key;
    this.sourceId = row.sourceId;
    this.el = el("div", "chappa-env-page");
    this.el.dataset.key = row.key;
    const head = el("div", "chappa-sv-header");
    this.header = mountPageHeader(head, { title: row.label, backTo: "Environment", onBack });
    this.body = el("div", "chappa-sv-body chappa-env-page-body");
    this.info = el("div", "chappa-env-page-info");
    this.actions = new ActionsCell(deps);
    this.actions.el.classList.add("chappa-env-page-actions");
    this.sections = new SectionsBlock(deps);
    this.body.append(this.info, this.actions.el, this.sections.el);
    this.el.append(head, this.body);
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
    return this.sig === "gone";
  }

  /** Show `row` as of the last poll; `null` once it is no longer reported. */
  update(row: EnvRow | null, version: string): void {
    if (!row) {
      if (this.sig === "gone") return;
      this.sig = "gone";
      this.info.textContent = "";
      const gone = el("div", "chappa-env-gone");
      gone.textContent = "This component is no longer reported.";
      this.info.appendChild(gone);
      this.actions.load([], version);
      this.sections.update([], { sourceId: this.sourceId, target: null, version });
      return;
    }
    const target = rowTarget(row);
    this.actions.load(row.hasActions ? [target] : [], version, rowOnly(row));
    this.sections.update(row.sections, { sourceId: row.sourceId, target, version });
    const sig = JSON.stringify([row.label, row.state, row.hint, row.details, row.source, row.probe, row.links, row.badges, row.alerts, row.oneshot]);
    if (sig === this.sig) return;
    this.sig = sig;
    this.header.setTitle(row.label);
    this.info.textContent = "";
    const state = el("div", "chappa-env-page-state");
    const pill = el("span", "chappa-env-pill");
    pill.dataset.tone = row.tone;
    pill.textContent = row.stateText;
    const means = el("span", "");
    means.textContent = row.stateTitle;
    state.append(pill, means);
    if (row.oneshot) state.appendChild(chipEl({ text: "one-shot", tone: "muted" }));
    for (const c of row.badges) state.appendChild(chipEl(c));
    this.info.appendChild(state);
    const grid = document.createElement("dl");
    grid.className = "chappa-env-page-grid";
    const add = (label: string, value: string): void => {
      if (!value) return;
      const dt = document.createElement("dt");
      dt.textContent = label;
      const dd = document.createElement("dd");
      dd.textContent = value;
      grid.append(dt, dd);
    };
    add("Id", row.id === row.label ? "" : row.id);
    add("Hint", row.hint);
    add("Details", row.details.join(" · "));
    add("Source", row.source ? `${row.source.text}\n${row.source.title}` : "");
    add("Endpoint", row.probe ? `${row.probe.text} (${row.probe.url})` : "");
    for (const a of row.alerts) add(a.severity === "bad" ? "Alert" : "Warning", a.text);
    this.info.appendChild(grid);
    if (row.links.length) {
      const links = el("div", "chappa-env-page-links");
      for (const l of row.links) links.appendChild(this.view.link(row.sourceId, l.url, l.browser ? `${l.label} ↗` : l.label, l.browser));
      this.info.appendChild(links);
    }
  }
}

/** Every fact section of a stack, with the sections' actions. */
class FactsPage implements Subpage {
  readonly el: HTMLElement;
  readonly sourceId: string;
  private missing = false;
  private readonly header: PageHeader;
  private readonly sections: SectionsBlock;
  private readonly body: HTMLElement;
  /** The sections other sources added, one block per adding source, after
   *  the stack's own. */
  private readonly added = new Map<string, SectionsBlock>();

  constructor(
    private readonly deps: SourceViewDeps,
    b: EnvBlock,
    onBack: () => void,
    private readonly versionOf: (sourceId: string) => string,
  ) {
    this.sourceId = b.sourceId;
    this.el = el("div", "chappa-env-page chappa-env-facts-page");
    const head = el("div", "chappa-sv-header");
    this.header = mountPageHeader(head, { title: `${b.title}: details`, backTo: "Environment", onBack });
    this.body = el("div", "chappa-sv-body chappa-env-page-body");
    this.sections = new SectionsBlock(deps);
    this.body.appendChild(this.sections.el);
    this.el.append(head, this.body);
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

  update(b: EnvBlock | null, version: string): void {
    this.missing = b === null;
    const sections: Section[] = b?.facts ?? [];
    const target: ActionTarget | null = b ? { sourceId: b.sourceId, sourceLabel: b.sourceLabel, view: "environment", key: null } : null;
    this.sections.update(sections, { sourceId: this.sourceId, target, version });
    const live = new Set<string>();
    let i = 1;
    for (const a of b?.added ?? []) {
      if (!a.facts.length) continue;
      live.add(a.sourceId);
      let block = this.added.get(a.sourceId);
      if (!block) {
        block = new SectionsBlock(this.deps);
        block.el.dataset.from = a.sourceId;
        this.added.set(a.sourceId, block);
      }
      block.update(a.facts, {
        sourceId: a.sourceId,
        target: { sourceId: a.sourceId, sourceLabel: a.sourceLabel, view: "environment", key: null },
        version: this.versionOf(a.sourceId),
        from: a.sourceLabel,
      });
      placeAt(this.body, block.el, i++);
    }
    truncate(this.body, i);
    for (const k of [...this.added.keys()]) if (!live.has(k)) this.added.delete(k);
  }
}

/** An alert's fix as the view offers it now: the app's label, a tooltip,
 *  and what pressing it does. */
export interface FixButton {
  kind: EnvFix["kind"];
  label: string;
  title: string;
  press(btn: HTMLButtonElement): Promise<void>;
}

/** How long a podman machine's state is trusted before it is asked again
 *  (asking runs podman). */
export const MACHINE_RECHECK_MS = 30_000;

function paintAlerts(parent: HTMLElement, alerts: EnvAlert[], fixes: (FixButton | null)[] = []): void {
  parent.textContent = "";
  alerts.forEach((a, i) => {
    const e = el("div", "chappa-env-alert");
    e.dataset.severity = a.severity;
    if (a.componentId) e.dataset.component = a.componentId;
    e.textContent = a.text;
    const fix = fixes[i];
    if (fix) {
      // The app's own words and the existing action's own path: the button
      // only saves finding where that action lives.
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-sv-action chappa-env-alert-fix";
      btn.dataset.fix = fix.kind;
      btn.textContent = fix.label;
      btn.title = fix.title;
      btn.addEventListener("mousedown", (ev) => ev.preventDefault());
      btn.addEventListener("click", () => {
        if (btn.disabled) return;
        btn.disabled = true;
        void fix.press(btn).finally(() => {
          btn.disabled = false;
        });
      });
      e.append(" ", btn);
    }
    const banner = a.banner && !a.from ? bannerFor(parent, a.banner) : null;
    if (banner) {
      // The banner lists what this line only counts: point at it.
      const show = document.createElement("button");
      show.type = "button";
      show.className = "chappa-env-alert-show";
      show.textContent = "listed above";
      show.title = "Show the list in the notice above";
      show.addEventListener("click", () => {
        banner.scrollIntoView?.({ block: "nearest" });
        banner.classList.add("chappa-env-flash");
        setTimeout(() => banner.classList.remove("chappa-env-flash"), 1500);
      });
      e.append(" ", show);
    }
    if (a.from) {
      e.dataset.from = a.from.sourceId;
      e.appendChild(fromChip(a.from.sourceLabel));
    }
    parent.appendChild(e);
  });
}

/** The stack's own banner `id` drawn beside the alerts `parent` holds (the
 *  same block's banners; another source's alerts do not point at it). */
function bannerFor(parent: HTMLElement, id: string): HTMLElement | null {
  const banners = parent.parentElement?.querySelectorAll<HTMLElement>(".chappa-env-banners .chappa-banner") ?? [];
  for (const b of banners) if (b.dataset.banner === id) return b;
  return null;
}

/** A Details section's actions cell, kept per source and section id (two
 *  sources may name a section alike). */
const detailKey = (section: Section, from: EnvFrom | null): string => `${from?.sourceId ?? ""}\u001f${section.id}`;
