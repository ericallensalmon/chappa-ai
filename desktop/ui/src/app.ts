// Multi-terminal shell: the process rail + panel manager.
//
// Owns the left rail (name, status-vocabulary dot, exit-code badge,
// activity + bell indicators) and the stack of TerminalPanels behind it, of
// which exactly one is active/visible at a time. Only the active panel acks
// — the hidden machinery treats "not the active panel" as a third
// hidden condition — so hidden panels coalesce damage behind the actor's gate
// and repaint on reveal via a requested FULL.
//
// GL-context budget: keep at most 8 live WebGL contexts; creating/activating
// a 9th releases the least-recently-used panel's context (disposed) and
// lazily recreates it on the panel's next activation (renderer_webgl.ts's
// context-loss path already does the recreate + FULL dance).
//
// Keyboard: Ctrl+PgUp/PgDn cycle, Ctrl+Shift+T opens a shell, Ctrl+Shift+W
// closes the active panel. The terminal never sees these (input.ts's
// isAppShortcut owns them); this App performs the action from a window
// listener, exactly like the HUD does for Ctrl+Shift+D.

import { AgentFilesProgress } from "./agent_files_progress";
import { TerminalPanel, tauriApi, type OpenPathTarget, type PanelHost, type TerminalApi } from "./term/panel";
import { TranscriptPanel } from "./transcript";
import { isPanelShortcut, isProjectShortcut, quotePaths } from "./term/input";
import { shortcutLabel } from "./platform";
import { SECURE_HELD_CHIP_CSS } from "./security_palette";
import { closeForCmdW } from "./close_shortcut";
import { makeHScroller, type HScroller } from "./h_scroller";
import { baseFor, type Mount, type PathBase } from "./term/paths";
import { openFileTarget, tauriFileOpener, type FileOpenerApi } from "./open_file";
import { SettingsPane, type SettingsTab } from "./settings_pane";
import { projectBadge } from "./project_badge";
import type { ProjectsSettingsApi } from "./projects_section";
import {
  isWorkspaceFileClash,
  renameText,
  statusProblem,
  type WorkspaceSettingsApi,
} from "./workspace_section";
import { ProblemNotices, noticeText as fileProblemNotice, problemBlock, problemMarker } from "./file_problems";
import { EditPane, type ProjectEditInfo } from "./edit_pane";
import {
  addProjectDialog,
  choiceDialog,
  commandDialog,
  confirmDialog,
  parentDirectory,
  promptDialog,
  trustDialog,
  type AddProjectAnswer,
  type CommandForm,
} from "./dialog";
import { settingsStore, type Settings, type SettingsStore } from "./settings";
import { JobPaneCloser, cancelQuestion, jobLabel, quitQuestion, runningJobInPane } from "./job_panes";
import { ClipboardGate, type ClipboardAnswer } from "./clipboard_gate";
import {
  decide,
  LEVELS,
  LEVEL_LABELS,
  parseLevel,
  resolveLevel,
  type Level,
} from "./notifications";
import { IPC_ENVIRONMENTS_API, type ProjectEnvironmentRow } from "./project_environments";
import * as ipc from "./ipc";
import { realBrokerApi } from "./broker_api";
import type { AddSourceDeps } from "./add_source_page";
import { copyDetailsButton, errorRefOf } from "./error_ref";
import { registerDismiss } from "./dismiss";
import { NotifyCenter, type CenterEntry } from "./notify_center";
import { AttentionMerge, isWaitingMessage, stripStatusSymbols } from "./attention_merge";
import { noticeText, offerAcknowledge, offerLaunchAnyway, parseSecretScanBlock } from "./secret_scan";
import { chooseStartFolder, exposedRefusal, offerExposedStart, rememberFolder, rememberedFolder } from "./start_folder";
import { NotifyBanners } from "./notify_banners";
import { NotifyDrawer } from "./notify_drawer";
import { NoticesController, asksToAct, noticeSettings, syncNoticeBell, type Notice } from "./notices";
import { actionButtonState, outcomeText, runAction } from "./source_actions";
import { StatsStore, statsChip, statsTooltip } from "./stats";
import { agentToolsStore, type AgentToolsStore } from "./agent_tools";
import { ScratchpadsSection, type ScratchpadsApi } from "./scratchpads_section";
import { makeCollapsibleSection, SIDEBAR_SECTIONS_CSS } from "./sidebar_sections";
import { RailSplit, RAIL_SPLIT_CSS } from "./rail_split";
import {
  LAYOUT_CSS,
  SidebarResizer,
  applySectionOrder,
  applyWindowLayout,
  layoutPrefs,
  moveSectionBefore,
  sectionGroup,
} from "./layout";
import { SORTABLE_CSS, SectionSorter, type SortableSection } from "./sortable";
import { idleLineLabel, planProjectRows, type ProjectRowCandidate, type ProjectRowsPlan } from "./idle_projects";
import {
  FrozenStrip,
  PROGRAM_MISSING_TEXT,
  RecordPane,
  frozenStripText,
  offeredSession,
  paneState,
  recordView,
  runSummary,
  startLabel,
  type PaneRun,
  type RecordView,
  type RunSummary,
} from "./record_pane";
import { firstLine } from "./markdown";
import { PushReviewPage } from "./push_review";
import { ToolProposalPage } from "./tool_proposals";
import { AutomationApprovalPage, type ApprovalTarget } from "./automation/approval";
import { PrPage } from "./pr_page";
import { onForgeHost } from "./pr_page_model";
import { forgeHosts } from "./forge_ipc";
import {
  askAgentFilesTrust,
  parseAgentFilesRefusal,
  setAgentFilesAsker,
  tauriAgentFiles,
  withAgentFilesTrust,
  type AgentFilesRow,
} from "./agent_files";
import { warningToast, type PostureWarningRow } from "./agent_posture";
import { Dashboard, tailLine, type CardActionId, type CardInput, type CardLive, type DashGroupInput } from "./dashboard";
import { tauriStackJobs, type StackJobsApi } from "./sources/stack_jobs_page";
import { RAIL_VIEWS, VIEW_LABELS, servedBy, sourcesStore, unservedText, visibleViews, type RailView, type Source, type SourcesStore } from "./sources_store";
import { buildPrsModel, prsNeedingYou, type PrRow, type PrsModel } from "./sources/prs_model";
import { buildWorkModel, type WorkModel } from "./sources/work_model";
import { keyMatchOf } from "./sources/work_view";
import { SeenBaselines, buildNeedsYou, pollResult, standingAgentSettings, type AgentSettingsWarning, type FileProblemRow, type PushReviewRow, type ToolProposalRow, type AutomationApprovalRow, type NeedsYouModel, type NeedsYouSection, type TerminalAttention } from "./sources/needs_you";
import { SourceViewsData, type DataView } from "./sources/views_data";
import { PrsView } from "./sources/prs_view";
import { NeedsYouView } from "./sources/needs_you_view";
import { WorkView } from "./sources/work_view";
import { WorkTextDialog } from "./work_text_dialog";
import { hotkeyOf, hotkeyRefusal, readHotkey } from "./work_text_hotkey";
import { buildEnvironmentModel, environmentDrift, environmentJoins, environmentPayloadsFor, type EnvJoins, type EnvironmentModel } from "./sources/environment_model";
import { EnvironmentView } from "./sources/environment_view";
import {
  EMPTY_DATA_SAFETY,
  heldCount,
  heldEntries,
  heldQuestion,
  heldText,
  heldTitle,
  DRAFT_WAIT_TEXT,
  waitsOnDraft,
} from "./sources/data_safety";
import type { MenuEntry, SourceViewDeps } from "./sources/view_common";
import { brokerAsks as appBrokerAsks, type BrokerAsks } from "./broker_asks";
import { exactText } from "./broker_window";
import { SOURCE_PICKER_CSS, SourcePicker, filterPayloads, isAll, resolvePick, ALL_SOURCES, type PickerOption } from "./sources/source_picker";
import { PAGE_FEEDS, isRefreshKey, refreshStarted } from "./sources/refresh";
import {
  needsSessionPicker,
  readOffered,
  rememberOffered,
  resumeCandidates,
  resumeOfferMessage,
  sessionChoiceLabel,
} from "./resume_offer";
import { ActivityBar, NAV_BAR_CSS, NAV_LABELS, NAV_PAGE_TABS, isNavPageTab, navTabFor, readNavProject, readNavTab, readViewSource, writeNavProject, writeNavTab, writeViewSource, type NavPageTab, type NavTab, type NavTabState, type NavViewTab } from "./nav_bar";
import { gateSections } from "./automation/gates";
import { missedSection } from "./automation/missed";
import { visibleText } from "./visible";
import { bindListKeys } from "./automation/list_keys";
import type { AutomationRowLinks } from "./automation/row_chip";
import { engineMissing, tauriAutomationApi, type AutomationApi, type RunNowTarget } from "./automation/runs_api";
import { RunLinks, itemView, loadedRuns, openGates, type RunsLoad } from "./automation/runs_model";
import type { AutomationRunDto, DraftDto, RunActionDto } from "./automation/runs_types";
import { AutomationView } from "./automation/runs_view";
import { CHANGED_AGAIN_TEXT, TrustSlots, errorText, isStaleTrust, type TrustAnswer, type TrustShow } from "./trust_slots";

/** The trust-prompt slot of the workspace file. */
const WORKSPACE_TRUST = "trust:workspace";

/** The process-status vocabulary. */
export type RailStatus = "starting" | "running" | "stopped" | "exited" | "failed";

/** The agent block a rail entry carries. */
export interface AgentEntry {
  toolId: number;
  toolType: ipc.AgentToolType;
  model: string | null;
  runtime: ipc.AgentRuntimeDto;
  /** The project the agent was spawned into (Rust's `agent.project_id`):
   *  ACTIVE / notification-center attribution, and "Close project" closes
   *  it like a bound terminal. `null` = spawned with no project. */
  projectId: number | null;
  container: ipc.ContainerStateDto | null;
  bridge: ipc.AgentBridge;
  /** `tty` (terminal panel) or `json` (transcript view). The
   *  typed "waiting for input" fact is NOT here: it is the entry's
   *  `attention` (`"agent-waiting"`), set through the rail reducer. */
  transport: ipc.AgentTransport;
  /** The registry id of the process that SPAWNED this agent (from
   *  `agent.parent_process_id`) — the forest nests this row under it; `null`
   *  for a root. IMMUTABLE: a parent's exit/close never changes this (the
   *  frontend promotes the orphan); closing a parent closes only that row. */
  parentId: number | null;
  /** The local account the CLI runs as (the row says "as <account>");
   *  null / absent = you. */
  runAs?: string | null;
}

/** The center key of a stack's drift entry, before its source id. */
const DRIFT_KEY = "drift\u001fenvironment\u001f";

/** `api` with a hook on what the person types or pastes into a terminal
 *  (every pane writes through the App's api). The rest reads through to
 *  `api` itself, so a test's stub keeps working as given. */
function typingSeen(api: TerminalApi, typed: (id: number) => void): TerminalApi {
  const wrapped: TerminalApi = Object.create(api);
  wrapped.writeKey = (id, ev) => {
    typed(id);
    return api.writeKey(id, ev);
  };
  wrapped.paste = (id, text) => {
    typed(id);
    return api.paste(id, text);
  };
  return wrapped;
}

/** Whether a rail status counts as alive (a dead entry is never "waiting"). */
export function isLive(status: RailStatus): boolean {
  return status === "starting" || status === "running";
}

/**
 * One agent row fed to {@link agentForest}, carrying its own rail
 * identity and its parent link alongside the full entry (so the renderer can
 * draw the row without a second lookup).
 */
export interface ForestAgent<R = unknown> {
  /** A live row's term id, or a stopped record's key (a string, so it can
   *  never collide with a term id). */
  id: number | string;
  /** The entry's `agent.parentId` — the process that spawned it, `null` for
   *  a root. IMMUTABLE (history, not a live link). A stopped record names its
   *  parent through the same key space. */
  parentId: number | string | null;
  /** The row itself. */
  entry: R;
}

/**
 * Order a surface's agent rows as a FOREST — an ordered
 * `[row, depth][]` where children render immediately after their parent.
 * Rules:
 *  - A row is a ROOT when `parentId` is null OR its parent is not on the same
 *    surface (parent closed, parent in the other section by the
 *    predicate, or parent a non-agent terminal that renders nowhere as an
 *    agent). Orphan promotion is silent — no "parent gone" affordance.
 *  - Children render immediately after their parent, in id order; roots keep
 *    the given (insertion) order.
 *  - Depth is unbounded in the model; the RENDERER caps the indent at depth 3
 *    (a visual cap, not a model one) — this function keeps true depth.
 * Pure and unit-tested in isolation — no DOM.
 */
export function agentForest<R>(rows: ForestAgent<R>[]): Array<[ForestAgent<R>, number]> {
  const ids = new Set<number | string>(rows.map((r) => r.id));
  const childrenByParent = new Map<number | string, ForestAgent<R>[]>();
  const roots: ForestAgent<R>[] = [];
  for (const row of rows) {
    if (row.parentId === null || !ids.has(row.parentId)) {
      roots.push(row);
    } else {
      const sib = childrenByParent.get(row.parentId);
      if (sib) sib.push(row);
      else childrenByParent.set(row.parentId, [row]);
    }
  }
  // Live children in id (spawn) order; stopped records keep the given order
  // (the sort is stable, and a string key compares equal to anything).
  for (const list of childrenByParent.values()) {
    list.sort((a, b) => (typeof a.id === "number" && typeof b.id === "number" ? a.id - b.id : 0));
  }
  const out: Array<[ForestAgent<R>, number]> = [];
  const seen = new Set<number | string>();
  const visit = (row: ForestAgent<R>, depth: number): void => {
    if (seen.has(row.id)) return; // cycle guard — parents spawn first, cannot happen
    seen.add(row.id);
    out.push([row, depth]);
    for (const child of childrenByParent.get(row.id) ?? []) visit(child, depth + 1);
  };
  for (const root of roots) visit(root, 0);
  // Defence-in-depth: a row that never resolved into a root still renders as a
  // root — nothing may vanish from the rail (invariant).
  for (const row of rows) {
    if (!seen.has(row.id)) visit(row, 0);
  }
  return out;
}

/** One row of an AGENTS section: a live (or frozen) entry, or a stopped
 *  record with no terminal attached. */
type AgentItem = { type: "entry"; id: number; entry: RailEntry } | { type: "record"; rec: RecordRow };

/** The forest key of a stopped record (never a number, so never a term id). */
function recordKey(recordId: string): string {
  return `record:${recordId}`;
}

/** The rows an AGENTS section renders: the forest of `rows` (children nested
 *  under their spawning parent) with each row's depth and whether it is the
 *  last child at that depth (the tree connector's vertical stops at its dot).
 *  A stopped record nests by its parent's RECORD id: under that parent's
 *  live row when one is attached (`liveTermOf`), under its stopped row
 *  otherwise. */
function forestRows(
  items: AgentItem[],
  liveTermOf: (recordId: string) => number | null,
): Array<{ item: AgentItem; depth: number; lastChild: boolean }> {
  const forest = agentForest(
    items.map((item): ForestAgent<AgentItem> => {
      if (item.type === "entry") return { id: item.id, parentId: item.entry.agent?.parentId ?? null, entry: item };
      const parent = item.rec.agent?.parentRecordId ?? null;
      return {
        id: recordKey(item.rec.recordId),
        parentId: parent === null ? null : (liveTermOf(parent) ?? recordKey(parent)),
        entry: item,
      };
    }),
  );
  const out: Array<{ item: AgentItem; depth: number; lastChild: boolean }> = [];
  for (let j = 0; j < forest.length; j++) {
    const [fa, depth] = forest[j];
    const lastChild = depth >= 1 && (j + 1 >= forest.length || forest[j + 1][1] < depth);
    out.push({ item: fa.entry, depth, lastChild });
  }
  return out;
}

/** What a click on one agent-menu item does. */
export type AgentMenuAction =
  | "start"
  | "stop"
  | "restart"
  | "favorite"
  | "rename"
  | "auto-rename"
  | "dismiss"
  | "resume"
  | "review-push"
  | "remove";

/** One entry of the agent row menu, in display order: a plain item, a
 *  `label ▸` submenu (its rows render on open), or a separator line. */
export type AgentMenuEntry =
  | { type: "item"; action: AgentMenuAction; label: string; disabled: boolean; title?: string }
  | { type: "submenu"; action: "level" | "add"; label: string; disabled: boolean; title?: string }
  | { type: "separator" };

/** The record half of the pair the agent menu is built from. */
export interface AgentMenuRecord {
  termId: number | null;
  name: string;
  agent: { favorite: boolean; disableAutoRename: boolean } | null;
  /** The provider session id a resume would continue, when one is known. */
  sessionId?: string | null;
  /** The tool has a way to continue a saved session. */
  canResume?: boolean;
  /** The app can list the tool's sessions for the agent's folder, so a
   *  record without a saved id can still continue one, picked from them. */
  canPickSession?: boolean;
}

/** The live-terminal half: absent for a stopped row. */
export interface AgentMenuTerminal {
  status: RailStatus;
  exitCode: number | null;
  bell: boolean;
  /** It runs in a container with a worktree of its own: its work reaches
   *  the remote only through Review and push. */
  contained?: boolean;
}

/**
 * The session-resume entry, right after the lifecycle items and before the
 * first separator. A stopped record with a saved provider session offers to continue it — the provider restores the whole conversation,
 * nothing is replayed — labelled by the id's last four characters; it is
 * disabled when the tool has no resume command. A live agent has nothing to
 * resume. A record without a saved session offers to pick one of the
 * sessions its tool keeps for the folder when the app can list them, and
 * shows no entry otherwise.
 */
export function agentResumeEntries(
  record: AgentMenuRecord | null,
  terminal: AgentMenuTerminal | null,
): AgentMenuEntry[] {
  if (!record?.sessionId) {
    if (!record?.canPickSession || !record.canResume) return [];
    if (paneState(record, terminal).kind === "live") return [];
    return [{ type: "item", action: "resume", label: "Resume a session…", disabled: false }];
  }
  if (paneState(record, terminal).kind === "live") return [];
  const id = record.sessionId;
  const short = id.length <= 4 ? id : id.slice(-4);
  return [
    {
      type: "item",
      action: "resume",
      label: `Resume last session (${short})`,
      disabled: !record.canResume,
      ...(record.canResume ? {} : { title: "this tool has no resume command" }),
    },
  ];
}

/**
 * The agent row menu for one row, from its record and its terminal (either
 * may be missing: a stopped row has no terminal, an ephemeral agent keeps no
 * record). Lifecycle follows the pane state — Start on a stopped or exited
 * row, Stop · Restart on a live one — so a record whose terminal sits in
 * another surface still offers the right thing. Everything stored on the
 * record (favorite, name, renaming, level, removal, starting again) is
 * disabled without one.
 */
export function agentMenuEntries(
  record: AgentMenuRecord | null,
  terminal: AgentMenuTerminal | null,
): AgentMenuEntry[] {
  const live = paneState(record, terminal).kind === "live";
  const noRecord = record === null;
  const why = noRecord ? "this agent keeps no record" : undefined;
  const item = (action: AgentMenuAction, label: string, disabled = noRecord): AgentMenuEntry => ({
    type: "item",
    action,
    label,
    disabled,
    ...(disabled && why ? { title: why } : {}),
  });
  const lifecycle: AgentMenuEntry[] = live
    ? [item("stop", "Stop", false), item("restart", "Restart")]
    : [item("start", "Start")];
  const favorite = record?.agent?.favorite ?? false;
  const renameOff = record?.agent?.disableAutoRename ?? false;
  return [
    ...lifecycle,
    ...agentResumeEntries(record, terminal),
    // A contained agent cannot commit or push from its container: the
    // person reviews its worktree and pushes it from here.
    ...(terminal?.contained ? [item("review-push", "Review and push…", false)] : []),
    { type: "separator" },
    item("favorite", favorite ? "Remove from favorites" : "Add to favorites"),
    item("rename", "Rename agent…"),
    item("auto-rename", renameOff ? "Enable automatic renaming" : "Disable automatic renaming"),
    { type: "separator" },
    { type: "submenu", action: "level", label: "Notification level ▸", disabled: noRecord, ...(why ? { title: why } : {}) },
    ...(terminal?.bell ? [item("dismiss", "Dismiss unread alert", false)] : []),
    { type: "separator" },
    { type: "submenu", action: "add", label: "Add ▸", disabled: false },
    { type: "separator" },
    // Removal is a stopped-row action: a live agent is stopped first, on
    // purpose, never as a side effect of a delete.
    live
      ? { type: "item", action: "remove", label: "Remove agent", disabled: true, title: "Stop the agent first" }
      : item("remove", "Remove agent"),
  ];
}

/** The rail tag for an agent that runs as another account. */
export function runAsLabel(account: string): string {
  return `as ${account}`;
}

/** A bridge fault is `container-down` or `stale` — anything but `ok`. */
export function bridgeFault(agent: AgentEntry | undefined): boolean {
  return agent !== undefined && agent.bridge !== "ok";
}

/** The container dot's tooltip: status + uptime + bridge. */
export function containerTooltip(agent: AgentEntry): string {
  const c = agent.container;
  const status = c?.status ?? "unknown";
  const up = c?.uptime_s != null ? ` · up ${formatUptime(c.uptime_s)}` : "";
  const name = agent.runtime.kind === "docker_exec" ? agent.runtime.container : "";
  return `${name}: ${status}${up} · bridge ${agent.bridge}`;
}

function formatUptime(s: number): string {
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}

/** One rail row. The App applies {@link railReducer} actions to these. */
export interface RailEntry {
  id: number;
  /** A TerminalPanel, or (json agents) a TranscriptPanel — the
   *  manager only needs the PanelHost surface. */
  panel: PanelHost;
  host: HTMLElement;
  name: string;
  status: RailStatus;
  exitCode: number | null;
  title: string | null;
  /** A hidden panel produced output (term://activity); shown until activate. */
  activity: boolean;
  /** A bell rang while hidden (term://bell); shown until activate. */
  bell: boolean;
  /** The typed attention tier: `"agent-waiting"` while a
   *  json agent has SAID it wants input (its `awaiting_input` event, or the
   *  spawn response), cleared by the next send / `turn_started`, and never
   *  set on a dead entry. Set ONLY through {@link railReducer}'s
   *  `attention` action; `renderRail` and the ACTIVE derivation read it.
   *  The heuristic `"badge"` tier is still DERIVED from `bell` at render
   *  time — this field carries facts, not heuristics. */
  attention: Attention;
  /** The durable record this row runs for (agents and shells; absent for
   *  an ephemeral row). Closing the row leaves the record behind as a
   *  stopped row. */
  recordId?: string;
  /** When the entry was seen to die (exited / failed), for the frozen
   *  strip's age; null while live. */
  endedAtMs?: number | null;
  /** The summary the current run posted (`term://summary`), for the
   *  frozen strip; cleared when the entry comes back to life (a new run). */
  summary?: RunSummary | null;
  /** The run failed at once because its program did not exist, for the
   *  frozen strip. */
  programMissing?: boolean;
  /** What the running program last reported (`term://program_status`).
   *  `blocked` is attention at the agent-waiting tier (see
   *  {@link isWaiting}); dropped with a dead status. */
  programStatus?: ipc.ProgramStatus | null;
  /** The current bell badge was raised by a `done` / `failed` report, so
   *  a later `working` / `idle` report may take it down again. Cleared
   *  with the badge on activation. */
  statusBadge?: boolean;
  /** Rail-row kind: "process" entries are started project processes
   *  and render in the project section, NOT the terminals list. Absent
   *  (default) = a plain shell row.
   *
   *  "project-shell" is a shell BOUND to a project: the entry carries the
   *  association itself, one mechanism, not two. That one mechanism is this
   *  `kind` discriminant plus
   *  its own payload field below, exactly mirroring `process` — never a second
   *  association smuggled onto `process`. */
  kind?: "shell" | "process" | "project-shell" | "agent" | "workspace-command";
  /** For process entries: which project process this panel belongs to. */
  process?: { projectId: number; name: string };
  /** For "workspace-command" entries: the workspace command this pane runs.
   *  Its row is the command's card in the workspace COMMANDS section — never
   *  a TERMINALS row, however the entry was learned (started here, announced
   *  after a restart, or found by the mount reconcile). */
  workspaceCommand?: { name: string };
  /** For "agent" entries: the spawn's agent block — model tag,
   *  runtime, the probe's container state and the bridge field. Renders in
   *  the workspace rail with a model tag and (docker) a container dot; a
   *  bridge fault (`container-down` / `stale`) is attention at the `badge`
   *  tier until the probe reports `ok` again. */
  agent?: AgentEntry;
  /** For "project-shell" entries: which project owns this terminal.
   *  It renders in that project's TERMINALS subsection (never the workspace
   *  rail) and resolves its notification level from THAT project, whichever
   *  project happens to be open. */
  projectShell?: { projectId: number };
  /** A terminal ADOPTED from the backend (`term://created` /
   *  mount reconcile) — the rail row exists but its pane is built lazily,
   *  on first click, via `attach_terminal` (the row has NO panel until
   *  then; `panel` is an inert placeholder). Once realized the flag clears
   *  and the entry is a normal panel entry. `process` adopted rows render
   *  in their project's COMMANDS card, not the rail — this flag is what
   *  lets the shared row machinery hold a placeholder for them. */
  adopted?: boolean;
  /** A clean stop of the run is under way (`term://stopping`, a source
   *  job's pane being closed or its job cancelled): the row reads
   *  "Stopping…" and its × is Force stop until the `term://closed`. */
  stopping?: boolean;
}

/**
 * One project process row. Definition comes from the opened
 * chappa.yml; status is driven by `project://process_status` events; the panel
 * (once started) renders into the stack behind its own term id.
 */
export interface ProcessRow {
  projectId: number;
  name: string;
  command: string;
  status: RailStatus;
  autoStart: boolean;
  autoRestart: boolean;
  /** The rest of the yml definition, so `Edit command…` pre-fills
   *  from the row. `workingDir` null = project root; `env` in file order. */
  restartWhenChanged: string[];
  workingDir: string | null;
  env: Record<string, string>;
  /** Fields shown masked (`command`, `env.<KEY>`); see `ipc.UNCHANGED`. */
  masked?: string[];
  /** Chappa-side toggles (projects.json, never the yml): favorites
   *  sort first within COMMANDS; a renaming-disabled row ignores OSC titles. */
  favorite: boolean;
  disableAutoRename: boolean;
  exitCode: number | null;
  termId: number | null;
  panel: TerminalPanel | null;
  host: HTMLElement | null;
  /** RAW per-process notification-level override; null = inherit the
   *  project default. Raw so a garbage value degrades via resolveLevel. */
  notificationLevel: string | null;
  /** The command's `notify:` (null = the app's setting); see
   *  {@link App.commandNotice}. Optional so rows built elsewhere still type. */
  notify?: ipc.ActivityNotice | null;
  /** The command's durable record and its stored last run (the stopped
   *  pane's last-run line and tail). */
  recordId: string | null;
  lastRun: PaneRun | null;
  /** Card badges: renderRail() skips process entries, so a hidden
   *  process terminal's bell/activity has to surface on its CARD instead. */
  bell: boolean;
  activity: boolean;
  /** DOM refs for in-place status updates (the section is not rebuilt per
   *  event — that would drop focus mid-interaction). */
  el: HTMLElement | null;
  pill: HTMLElement | null;
  bellEl: HTMLElement | null;
  activityEl: HTMLElement | null;
  startBtn: HTMLButtonElement | null;
  stopBtn: HTMLButtonElement | null;
  restartBtn: HTMLButtonElement | null;
  /** A clean stop is under way: the row reads "Stopping…", its pane stays
   *  until the stop is over, and its stop button is Force stop. Optional so
   *  rows built elsewhere still type. */
  stopping?: boolean;
}

/**
 * Per-open-project frontend state: process rows, project terminals and the
 * notification level cache, keyed by project id — a flat
 * `processRows: Map<name, …>` keyed by name alone cannot survive two open
 * projects (names collide across projects);
 * this is the core refactor". Project terminals need no field here — their
 * `RailEntry.projectShell.projectId` is already the association, and the
 * notification cache stays in `projects` (keyed by id).
 */
export interface ProjectState {
  id: number;
  /** This project's process rows, keyed by process name (unique WITHIN one
   *  chappa.yml; two open projects may reuse a name freely). */
  processRows: Map<string, ProcessRow>;
  /** Why the last chappa.yml reload failed, or null while it parses.
   *  While set, every yml mutation is disabled with this as the reason. */
  ymlError: string | null;
  /** The same failure described (line, hint, content hash), while
   *  chappa.yml does not load; null otherwise (and for a missing folder). */
  ymlProblem?: ipc.FileProblemDto | null;
  /** The project's folder is not there: `ymlError` holds why, and the
   *  rows are its stored commands, read-only. */
  folderUnavailable?: boolean;
  /** Monotonic counter of row-list sources (reload fetches and mutation
   *  answers). A fetch that resolves after a newer source has been applied is
   *  stale and dropped — it could dispose the panel of a PTY Rust still runs
   *. */
  reloadSeq: number;
  /** Aggregated badge state for the COLLAPSED summary row: lit by
   *  any bell/notify-badge (bell) or hidden output (activity) belonging to
   *  this project while it is backgrounded; cleared on expand. */
  bell: boolean;
  activity: boolean;
  /** Summary-row DOM refs, present only while this project is collapsed
   *  (the expanded project renders the full section instead). */
  summaryEl: HTMLElement | null;
  summaryPill: HTMLElement | null;
  summaryBellEl: HTMLElement | null;
  summaryActivityEl: HTMLElement | null;
  /** Opened only to be shown (the "select the last project" start-up): the
   *  open answer whose trust gate and auto-start wait for the user to open
   *  the project. Absent once it ran. */
  deferredLaunch?: ipc.OpenProjectResult;
}

/**
 * One workspace-command row. The stored definition + runtime status
 * of a workspace-level command, shown in the workspace COMMANDS subsection
 * (directly above the workspace TERMINALS section). Addressed by NAME — there
 * is no project id, so the row key is the command name outright. Status is
 * driven by `workspace://status` events; the appointed terminal lives as a
 * plain workspace rail entry (the "same rule as plain shells" for
 * notifications).
 */
export interface WorkspaceCommandRow {
  /** Fields shown masked (`command`, `env.<KEY>`); see `ipc.UNCHANGED`. */
  masked?: string[];
  /** A clean stop is under way (see `ProcessRow.stopping`). */
  stopping?: boolean;
  name: string;
  command: string;
  status: RailStatus;
  autoStart: boolean;
  autoRestart: boolean;
  restartWhenChanged: string[];
  /** Absolute path, or null = the user's home dir (empty in the editor). */
  workingDir: string | null;
  env: Record<string, string>;
  exitCode: number | null;
  termId: number | null;
  /** The command's durable record and its stored last run. */
  recordId: string | null;
  lastRun: PaneRun | null;
  /** `file`: a command of the workspace file; app-only otherwise. */
  group?: "app" | "file";
  /** False while it may not start (a workspace file not trusted yet). */
  runnable?: boolean;
  /** The command's `notify:` (null = the app's setting). */
  notify?: ipc.ActivityNotice | null;
  panel: TerminalPanel | null;
  host: HTMLElement | null;
  /** DOM refs for in-place status updates (the section is not rebuilt per
   *  event — that would drop focus mid-interaction). */
  el: HTMLElement | null;
  pill: HTMLElement | null;
  startBtn: HTMLButtonElement | null;
  stopBtn: HTMLButtonElement | null;
  restartBtn: HTMLButtonElement | null;
}

/**
 * One stored agent or shell record (command records are the COMMANDS rows).
 * Keyed by record id in the App's second map, beside the term-id-keyed
 * entries: a stopped record has no terminal, so it has no entry. While a
 * terminal is attached (`termId` names a live entry) the entry renders the
 * row; otherwise the record does, as a stopped row whose pane is the
 * record card.
 */
export interface RecordRow {
  recordId: string;
  /** A `job` is the pane a source opened for one of its jobs: it files
   *  with the shells, and is never started again from its row. */
  kind: "agent" | "terminal" | "job";
  name: string;
  /** The owning project, or null for the workspace. */
  projectId: number | null;
  /** The resting status shown while nothing is attached. */
  status: RailStatus;
  /** The attached terminal, or null. */
  termId: number | null;
  /** The newest run as last seen (head from the list, or a fetched run). */
  lastRun: PaneRun | null;
  /** The title the row's program last gave it (status symbols already
   *  off), kept once the run ends so a stopped agent row reads the way the
   *  live one did. */
  lastTitle?: string | null;
  /** The newest session the record had, which a last run that failed before
   *  its agent was up does not hide. */
  savedSession?: ipc.SavedSessionDto | null;
  /** An agent record's facts and its own row state (stored on the record,
   *  so a stopped row keeps them): favorites sort first and wear the star,
   *  a renaming-disabled row ignores OSC titles, and the RAW level override
   *  (null = inherit) feeds the notification decision. */
  agent: {
    toolId: number;
    parentRecordId: string | null;
    favorite: boolean;
    disableAutoRename: boolean;
    notificationLevel: string | null;
  } | null;
  terminal: { shellProfile: string | null; cwd: string | null } | null;
  /** A job record's origin: the source, its action, the source's job id. */
  job: { sourceId: string; sourceLabel: string; actionLabel: string; jobId: string } | null;
  /** A start from this window is in flight (double-press guard). */
  starting: boolean;
}

/** What the record pane is showing: a command card (project or workspace)
 *  or an agent / shell record. */
export type PaneTarget =
  | { kind: "command"; projectId: number; name: string }
  | { kind: "workspace-command"; name: string }
  | { kind: "record"; recordId: string };

/** What a page drilled into (the dashboard, a source view) covered, so its
 *  back arrow returns there: a terminal, a run card, or the view it was
 *  opened from (which returns to what IT covered). */
type PagePrev = { termId: number } | { pane: PaneTarget } | { view: PageView; prev: PagePrev } | null;

/** A page a tab of the activity bar fronts: a source view, or a page no
 *  source feeds (Automation). Both keep their place and drill the same way. */
type PageView = RailView | NavPageTab;

/** The pane a scope last had on screen: a terminal, or a card. */
type PaneMemo = { termId: number } | { pane: PaneTarget };

/** `prev` with the pane it finally returns to swapped for `pane`; the views
 *  it steps back through on the way stay. */
function retarget(prev: PagePrev, pane: PagePrev): PagePrev {
  return prev && "view" in prev ? { view: prev.view, prev: retarget(prev.prev, pane) } : pane;
}

/** The terminal or card `prev` finally returns to, past its views. */
function innermostPane(prev: PagePrev): PagePrev {
  return prev && "view" in prev ? innermostPane(prev.prev) : prev;
}

/**
 * Attention flag for an ACTIVE-section row — a small enum so task
 * 31's upgrade is additive:
 *  - `"badge"`: an undismissed bell/notify badge (the state, READ
 *    here, never duplicated). This is the claude-agent case TODAY: claude
 *    emits a terminal bell / OSC 9 when it wants input (per its own
 *    notification settings), the hidden terminal badges, and the badge marks
 *    the row "needs attention" until activation clears it.
 *  - `"agent-waiting"`: the structured transport — the json
 *    agent's typed `awaiting_input` event (a FACT, not a heuristic). Lives
 *    on `RailEntry.attention` via the reducer's `attention` action; the
 *    top-sort and the accent ring key off "attention !== null".
 */
export type Attention = null | "badge" | "agent-waiting";

/**
 * One ACTIVE-section row: a running/starting command (a project's, or a
 * workspace command with `projectId` null), or a live terminal currently
 * carrying an unacknowledged badge or hidden output. Deliberately a
 * plain data record, derived from the row state on every repaint (the
 * dashboard reads the same row state, records included).
 */
export interface ActiveRow {
  kind: "process" | "terminal";
  /** Owning project, or null for a plain workspace shell. */
  projectId: number | null;
  /** Display label: process name / terminal title-or-name. */
  name: string;
  /** The terminal a click activates (null: a process whose panel is gone —
   *  its stopped pane fronts instead, via activateProcess). */
  termId: number | null;
  /** For process rows: the command's name (click re-resolves by
   *  (projectId, processName) — or, for a workspace command, by name —
   *  never by a captured object). */
  processName: string | null;
  status: RailStatus;
  attention: Attention;
  /** Hidden-output marker (the activity dot). Activity alone lists a
   *  terminal but is NOT attention — no ring, no top-sort. */
  activity: boolean;
}

/** Rail mutations, pure so the reducer is unit-testable without a DOM. */
export type RailAction =
  /** `at`: when the change was observed (the frozen strip's age). */
  | { type: "status"; status: RailStatus; exitCode: number | null; at?: number }
  | { type: "title"; title: string }
  | { type: "activity" }
  | { type: "bell" }
  | { type: "activate" }
  /** The typed attention tier (agent-waiting). Ignored on a dead
   *  entry: a process that is gone is never "waiting". */
  | { type: "attention"; attention: Attention }
  /** The current run posted (or replaced) its summary. */
  | { type: "summary"; summary: RunSummary | null }
  /** The run ended because its program did not exist. */
  | { type: "programMissing" }
  /** The program reported what it is doing. Ignored on a dead entry. A
   *  `working` / `idle` report takes down a badge a `done` / `failed`
   *  report raised. */
  | { type: "programStatus"; status: ipc.ProgramStatus | null }
  /** The bell badge just raised came from a `done` / `failed` report. */
  | { type: "statusBadge" };

/** The agent-waiting tier: a json agent that said it wants input, or any
 *  live program reporting `blocked`. Both are facts the process stated;
 *  both outrank a bell. */
export function isWaiting(entry: Pick<RailEntry, "attention" | "programStatus" | "status">): boolean {
  return isLive(entry.status) && (entry.attention === "agent-waiting" || entry.programStatus === "blocked");
}

/** An ACTIVE row's stable key, the dashboard's card-key shape: a project
 *  command by project and name (its terminal changes across restarts), a
 *  workspace command by name, a terminal by its id. */
export function activeRowKey(row: Pick<ActiveRow, "kind" | "projectId" | "processName" | "termId">): string {
  if (row.kind === "terminal") return `term:${row.termId}`;
  return row.projectId === null ? `ws:${row.processName}` : `cmd:${row.projectId}:${row.processName}`;
}

/** A stopped row's label. An agent row reads the title its program last
 *  gave it (status symbols already off), the way its live row read, unless
 *  automatic renaming is off for it or the title is only a program's path
 *  (a launcher's, left when the agent never set one); otherwise, and for
 *  every other row, its name. */
export function recordLabel(rec: Pick<RecordRow, "kind" | "name" | "lastTitle" | "agent">): string {
  const title = rec.lastTitle?.trim();
  if (rec.kind !== "agent" || !title || rec.agent?.disableAutoRename || isProgramPathTitle(title)) return rec.name;
  return title;
}

/** A terminal title that is only a program's path (what a console reports
 *  while a program runs with no title of its own): it says where the
 *  program lives, not what the terminal is, so the row's name is shown
 *  instead. A title with words around the path (`C:\work - vim`) stays. */
export function isProgramPathTitle(title: string): boolean {
  const t = title.trim();
  if (t.includes(" - ")) return false;
  return /^(?:[A-Za-z]:[\\/]|\\\\)[^<>"|?*\r\n]*$/.test(t) || /^\/\S*$/.test(t);
}

/** What hidden output of a command earns a notice: its own `notify:`, else
 *  the app's setting for all commands. */
export function commandNotice(
  own: ipc.ActivityNotice | null | undefined,
  fallback: ipc.ActivityNotice,
): ipc.ActivityNotice {
  return own ?? fallback;
}

/** An exit a command did not mean: `failed`, or an exit with a non-zero
 *  code. A stop the person asked for reads `stopped` and is not one. */
export function isErrorExit(status: RailStatus, exitCode: number | null): boolean {
  return status === "failed" || (status === "exited" && exitCode !== null && exitCode !== 0);
}

export function railReducer(entry: RailEntry, action: RailAction): RailEntry {
  switch (action.type) {
    case "status":
      // A dead entry cannot be waiting for input: the typed tier drops with
      // the status (the badge heuristic is derived elsewhere and unaffected).
      return {
        ...entry,
        status: action.status,
        exitCode: action.exitCode,
        attention: isLive(action.status) ? entry.attention : null,
        // An ended run reports nothing (the backend clears it too).
        programStatus: isLive(action.status) ? (entry.programStatus ?? null) : null,
        // The first observed death keeps its time; a repeat does not reset it.
        endedAtMs: isLive(action.status) ? null : (entry.endedAtMs ?? action.at ?? null),
        // Dead → live is a NEW run (a restart into the same terminal): the
        // previous run's summary is not this one's.
        ...(entry.summary && !isLive(entry.status) && isLive(action.status) ? { summary: null } : {}),
        ...(entry.programMissing && isLive(action.status) ? { programMissing: false } : {}),
      };
    case "programMissing":
      return { ...entry, programMissing: true };
    case "summary":
      return { ...entry, summary: action.summary };
    case "programStatus": {
      if (!isLive(entry.status)) return { ...entry, programStatus: null };
      const clears = action.status === "working" || action.status === "idle";
      return {
        ...entry,
        programStatus: action.status,
        ...(clears && entry.statusBadge ? { bell: false, statusBadge: false } : {}),
      };
    }
    case "statusBadge":
      return { ...entry, statusBadge: true };
    case "attention":
      return { ...entry, attention: isLive(entry.status) ? action.attention : null };
    case "title":
      return { ...entry, title: action.title };
    case "activity":
      return { ...entry, activity: true };
    case "bell":
      return { ...entry, bell: true };
    case "activate":
      return { ...entry, activity: false, bell: false, statusBadge: false };
  }
}

/** Pre-adopt `agent://event` buffer bounds (a few ids, a short ring each). */
export const PRE_ADOPT_EVENT_IDS_MAX = 16;
export const PRE_ADOPT_EVENTS_PER_ID = 64;

/**
 * LRU bookkeeping for the GL-context budget (keep at most one context
 * per panel, but no more than `cap` live app-wide). Pure and unit-tested.
 */
export class GlLru {
  /** Panel ids holding a live GL context, most-recently-used last. */
  private order: number[] = [];

  constructor(private readonly cap = 8) {}

  /**
   * Register that `id` now holds a live GL context. Returns the id whose
   * context must be released to stay within `cap`, or null. The
   * just-registered id is never returned (it is the one that just became
   * live). The evicted id is removed from the order here.
   */
  acquire(id: number): number | null {
    this.order = this.order.filter((x) => x !== id);
    this.order.push(id);
    if (this.order.length <= this.cap) return null;
    const evict = this.order.shift()!;
    return evict === id ? id : evict;
  }

  /** Forget `id` (its context was released or the panel closed). No-op if the
   *  id is not tracked (the eviction path already removed it). */
  release(id: number): void {
    this.order = this.order.filter((x) => x !== id);
  }

  /** Number of live contexts currently tracked. */
  get size(): number {
    return this.order.length;
  }
}

export interface AppOptions {
  root: HTMLElement;
  /** The credential broker's waiting calls: each new one becomes a
   *  notification whose click opens its approval window. Defaults to the
   *  app-wide list. */
  brokerAsks?: BrokerAsks;
  api?: TerminalApi;
  /** The agent-tool registry behind New agent and the settings
   *  Agents section. Defaults to the app-wide store. */
  agentTools?: AgentToolsStore;
  /** The two scratchpad reads behind the read-only SCRATCHPADS subsection
   *. Defaults to the Tauri commands. */
  scratchpads?: ScratchpadsApi;
  // The three dialog seams are Promise-ONLY: the defaults are now
  // the in-app `dialog.ts` modals, which cannot answer synchronously the way
  // `window.confirm` did. A single async shape keeps every call site honest —
  // a sync-or-async union would let a `await`-less call site compile.
  /** Close confirmation for a running terminal; defaults to an in-app modal. */
  confirm?: (name: string) => Promise<boolean>;
  /** Trust-gate confirm: shown when an opened project's chappa.yml
   *  content-hash isn't recorded as trusted. Resolve true = Run (record the
   *  hash + start the auto-start commands), false = Skip (decline; the gate
   *  re-arms on the next open). Defaults to the in-app trust dialog listing
   *  every command the file defines and every stack entry. `slot` closes
   *  the prompt when one for newer content replaces it, and says when this
   *  prompt is such a replacement. */
  confirmProjectTrust?: (prompt: ipc.TrustPromptData, slot?: TrustShow) => Promise<boolean>;
  /** How long a "changed after the prompt was shown" refusal waits for the
   *  newer content's prompt before it says so in a toast. Default 1500 ms. */
  staleTrustGraceMs?: number;
  /** Close-project confirm: shown when the explicit "Close project"
   *  would stop RUNNING processes, listing them. Resolve true = stop + close.
   *  Never shown when nothing is running. Defaults to an in-app modal. */
  confirmProjectClose?: (name: string, running: string[]) => Promise<boolean>;
  /** Remove-project confirm (the switcher row's 🗑): ALWAYS shown — removal
   *  forgets chappa-side state (trust, favorites, notification levels) even
   *  when nothing is running; `running` lists what additionally stops.
   *  Resolve true = remove. Defaults to an in-app modal. */
  confirmProjectRemove?: (name: string, running: string[]) => Promise<boolean>;
  /** The OSC 52 confirm (`clipboardWrites: ask`): a terminal's output asked
   *  to set the clipboard. `label` names the terminal by its row's name,
   *  `preview` is the sanitized start and end of the text, `chars` its full
   *  length, `multiline` whether it has more than one line. Resolves
   *  "always" (remembered for that terminal), "once" or "deny". Defaults to
   *  an in-app modal. */
  confirmClipboardWrite?: (
    label: string,
    preview: string,
    chars: number,
    multiline: boolean,
  ) => Promise<ClipboardAnswer>;
  /** Applies an allowed OSC 52 store. Defaults to the Rust clipboard
   *  command (works without focus or a user gesture). */
  writeClipboard?: (text: string) => Promise<void>;
  /**
   * The "Add project…" modal. Resolves `{path, name}` or null to
   * cancel. `browse` is the native folder picker the modal should offer, or
   * null for none — the app passes null outside Tauri.
   *
   * REPLACES the earlier `promptPath?: () => Promise<string | null>` seam: the
   * flow now collects a NAME too, so a path-only answer can no longer express
   * it.
   */
  promptAddProject?: (
    browse: (() => Promise<string | null>) | null,
  ) => Promise<AddProjectAnswer | null>;
  /**
   * Whether the add-project modal offers "Browse…" at all. Defaults to
   * `inTauri()` — the picker must never be reachable outside Tauri; the
   * plain-browser dev page falls back to the typed-path field only. jsdom
   * tests set it true and stub `api.pickDirectory`.
   */
  canBrowseDirectories?: boolean;
  /** The command editor: `Edit command…` passes the row's current
   *  definition, `+ Add command` / `Add ▸` pass null. Resolves the form or
   *  null to cancel. Defaults to the in-app `commandDialog`. */
  promptCommand?: (initial: CommandForm | null, title: string) => Promise<CommandForm | null>;
  /** The WORKSPACE command editor: same editor with the
   *  working_dir hint changed to "absolute path (or empty for home)". Defaults
   *  to `commandDialog(initial, { title, workdirHint })`. */
  promptWorkspaceCommand?: (
    initial: CommandForm | null,
    title: string,
  ) => Promise<CommandForm | null>;
  /** `Delete command "<name>"` confirm. Defaults to an in-app modal. */
  confirmDeleteCommand?: (name: string) => Promise<boolean>;
  /** `Rename agent…`: resolves the typed name (verbatim) or null to
   *  cancel. Defaults to the in-app prompt pre-filled with `current`. */
  promptAgentName?: (current: string) => Promise<string | null>;
  /** `Remove agent` confirm; `live` says the agent is running and will be
   *  stopped. Defaults to an in-app modal. */
  confirmRemoveAgent?: (name: string, live: boolean) => Promise<boolean>;
  /** The once-per-start offer to resume agents the app's quit or crash cut
   *  off: true = Resume all. Defaults to an in-app modal whose safe answer
   *  is Not now. */
  confirmResumeAll?: (message: string) => Promise<boolean>;
  /** Which of a tool's sessions to continue (newest first); null cancels.
   *  Defaults to an in-app modal listing them. */
  chooseSession?: (message: string, sessions: ipc.KnownSession[]) => Promise<string | null>;
  /** How long a resume that found no agent program waits before its one
   *  automatic retry (ms). */
  programRetryMs?: number;
  /** A failed yml mutation's reason (name clash, containment, write error)
   *  shown to the user. Defaults to an in-app OK modal. */
  showError?: (message: string) => Promise<void>;
  /** Adding a project whose chappa.yml is the linked workspace file: the
   *  offer to rename the workspace file (`message` says why); true = rename.
   *  Defaults to an in-app modal. */
  confirmWorkspaceRename?: (message: string) => Promise<boolean>;
  /** The rename itself. Defaults to the Tauri command. */
  renameWorkspaceFile?: () => Promise<ipc.WorkspaceFileStatusDto>;
  /** Settings source. Defaults to the app-wide store; tests inject
   *  one built on a fake ipc so the gear/pane journeys are drivable. */
  settings?: SettingsStore;
  /** Clock for the notification center's timestamps. Date.now by
   *  default — injected here at the APP layer so tests pin time. */
  now?: () => number;
  /** Ctrl+click file opening (home dir, existence check, editor launch).
   *  Defaults to the Tauri commands. */
  files?: FileOpenerApi;
  /** The sources listing behind the rail's views and Settings ▸ Sources.
   *  Defaults to the app-wide store. */
  sources?: SourcesStore;
  /** What the source views call: judged actions, running one, opening a
   *  checked link. Defaults to the Tauri commands. */
  sourceActions?: Pick<SourceViewDeps, "actions" | "run" | "openLink" | "panel">;
  /** The stack-job commands; tests pass a fake. */
  stackJobs?: StackJobsApi;
  /** The automation engine (runs, actions, the stop switch). Defaults to
   *  the Tauri commands; a build without them shows no runs. */
  automation?: AutomationApi;
  /** What data safety holds back (blocks in force, agents inside them,
   *  held deliveries). Defaults to the Tauri command and its broadcast. */
  dataSafety?: DataSafetyApi;
  /** A work item's own project (its Create project / Open project entry).
   *  Defaults to the Tauri commands and in-app dialogs. */
  workItemProjects?: WorkItemProjectsApi;
}

/** The work-item project seam: what Rust says the entry does, the create
 *  itself, and the question asked before a folder is created or added. */
export interface WorkItemProjectsApi {
  state(key: string): Promise<ipc.WorkItemProjectDto>;
  create(key: string): Promise<ipc.ProjectInfoDto>;
  confirm(message: string, okLabel: string): Promise<boolean>;
}

const tauriWorkItemProjects: WorkItemProjectsApi = {
  state: ipc.workItemProject,
  create: ipc.createWorkItemProject,
  confirm: (message, okLabel) => confirmDialog(message, { okLabel }),
};

/** The question before a work item's project is made: which folder, and
 *  whether it is new or already there (its files are kept as they are). */
export function workItemProjectQuestion(key: string, state: ipc.WorkItemProjectDto): string {
  if (state.state === "add") {
    return (
      `${state.folder} already exists. Add it as the project ${key} and switch to it?

` +
      "Nothing in the folder is changed and nothing runs."
    );
  }
  if (state.state === "create") {
    return (
      `Create the folder ${state.folder} and add it as the project ${key}?

` +
      "The project starts empty: no chappa.yml is written and nothing runs."
    );
  }
  return "";
}

/** The data-safety seam: the state now, and its changes. */
export interface DataSafetyApi {
  state(): Promise<ipc.DataSafetyStateDto>;
  listen(handler: (state: ipc.DataSafetyStateDto) => void): Promise<() => void>;
}

const tauriDataSafety: DataSafetyApi = {
  state: ipc.dataSafetyState,
  listen: (handler) => ipc.listenEvent<ipc.DataSafetyStateDto>(ipc.DATA_SAFETY_EVENT, handler),
};

/** The source views this build renders, in rail order. A later view joins
 *  by adding its name here and its page to `ensureSourceView`. */
const BUILT_VIEWS: readonly RailView[] = ["work", "prs", "attention", "environment"];

/** Whether this build has a page for `view` (a built source view, or a page
 *  tab, which is always built). */
function isBuiltView(view: PageView): boolean {
  return isNavPageTab(view) || BUILT_VIEWS.includes(view);
}

/** A page's name as its tab and its back arrow say it. */
function pageLabel(view: PageView): string {
  return isNavPageTab(view) ? NAV_LABELS[view] : VIEW_LABELS[view];
}

const tauriSourceActions: Pick<SourceViewDeps, "actions" | "run" | "preview" | "openLink" | "panel"> = {
  actions: (sourceId, view, key, owner) => ipc.sourceActions(sourceId, view, key, owner),
  run: ipc.sourceRunAction,
  preview: ipc.sourcePreviewAction,
  openLink: ipc.openSourceLink,
  panel: ipc.sourcePanel,
};

const APP_CSS = `
.chappa-app{position:fixed;inset:0;display:flex;background:var(--ui-bg);color:var(--ui-text);font-family:var(--ui-font-sans);}
/* The project tiles: every stored project as its badge, in a row atop the
   Projects tab's sidebar, then the add button. The expanded project wears a
   ring; a project that is not open is dimmed. */
.chappa-badge-bar{flex:none;display:flex;flex-direction:row;flex-wrap:nowrap;align-items:center;gap:8px;padding:10px 10px 6px;box-sizing:border-box;}
.chappa-badge-bar-list{padding:3px 2px;}
.chappa-badge-bar-item{border:0;background:none;padding:2px;border-radius:10px;cursor:pointer;opacity:.5;line-height:0;}
.chappa-badge-bar-item.open{opacity:1;}
/* Shown at start-up but not opened yet: its launch waits for a click. */
.chappa-badge-bar-item.deferred{opacity:.75;}
.chappa-badge-bar-item.expanded.deferred{box-shadow:0 0 0 2px var(--ui-text-muted);}
.chappa-badge-bar-item:hover{opacity:1;}
.chappa-badge-bar-item.file-problem{position:relative;opacity:1;box-shadow:0 0 0 2px var(--ui-danger);}
.chappa-badge-bar-item .chappa-file-problem-marker{position:absolute;top:-4px;right:-4px;line-height:1;}
.chappa-badge-bar-item.expanded{box-shadow:0 0 0 2px var(--ui-text-strong);}
.chappa-badge-bar-add{width:32px;height:32px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-lg);background:var(--ui-bg-control);color:var(--ui-text-muted);font:16px var(--ui-font-mono);line-height:1;cursor:pointer;padding:0;}
.chappa-badge-bar-add:hover{background:var(--ui-bg-control-hover);color:var(--ui-text);}
.chappa-rail{width:var(--chappa-sidebar-width,260px);min-width:var(--chappa-sidebar-width,260px);border-right:1px solid var(--ui-divider);display:flex;flex-direction:column;background:var(--ui-bg-rail);}
.chappa-rail[hidden]{display:none;}
.chappa-rail-header{padding:5px 10px 4px;border-top:1px solid var(--ui-border-subtle);font:var(--ui-header-size) var(--ui-header-font);color:var(--ui-text-faint);letter-spacing:.06em;}
.chappa-project-bar{position:relative;padding:8px 8px 4px;border-bottom:1px solid var(--ui-border-subtle);}
.chappa-project-switcher{display:block;width:100%;padding:6px 8px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);text-align:left;cursor:pointer;}
.chappa-project-switcher:hover{background:var(--ui-bg-control-hover);}
.chappa-project-menu{position:absolute;top:36px;left:8px;right:8px;z-index:30;max-height:240px;overflow-y:auto;background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);padding:4px;box-shadow:0 4px 16px var(--ui-shadow);}
.chappa-project-option,.chappa-project-add{display:block;width:100%;text-align:left;background:none;border:0;color:var(--ui-text);padding:6px 8px;border-radius:var(--ui-radius-sm);font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;}
.chappa-project-option:hover,.chappa-project-add:hover{background:var(--ui-bg-menu-hover);}
/* The switcher row is [open project | ✎ rename]. */
.chappa-project-row{display:flex;align-items:center;gap:2px;}
.chappa-project-row .chappa-project-option{display:flex;align-items:center;gap:8px;flex:1 1 auto;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-project-rename{flex:none;width:22px;height:22px;border:0;border-radius:var(--ui-radius-sm);background:none;color:var(--ui-text-faint);font:var(--ui-size-small) var(--ui-font-mono);line-height:1;cursor:pointer;padding:0;}
.chappa-project-rename:hover{background:var(--ui-bg-menu-hover);color:var(--ui-text);}
.chappa-project-remove{flex:none;display:flex;align-items:center;justify-content:center;width:22px;height:22px;border:0;border-radius:var(--ui-radius-sm);background:none;color:var(--ui-text-faint);font-size:var(--ui-size-small);line-height:1;cursor:pointer;padding:0;}
.chappa-project-remove:hover{background:var(--ui-bg-menu-hover);color:var(--ui-danger);}
.chappa-project-add{color:var(--ui-text-muted);border-top:1px solid var(--ui-border-control);margin-top:2px;padding-top:7px;}
/* The switcher row's × closes an OPEN project (stops everything). */
.chappa-project-close{flex:none;width:22px;height:22px;border:0;border-radius:var(--ui-radius-sm);background:none;color:var(--ui-text-faint);font:var(--ui-size-small) var(--ui-font-mono);line-height:1;cursor:pointer;padding:0;}
.chappa-project-close:hover{background:var(--ui-bg-menu-hover);color:var(--ui-danger);}
/* Collapsed open projects: one-line summary rows above the
   expanded project's section. The row is a DIV holding two sibling buttons
   (expand | ×) — the renderProjectMenu rule: nesting the × inside the row
   button would be invalid HTML. */
.chappa-project-summaries{display:flex;flex-direction:column;}
.chappa-project-summary{display:flex;align-items:center;gap:6px;width:100%;padding:6px 10px;box-sizing:border-box;border-bottom:1px solid var(--ui-border-subtle);color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;}
.chappa-project-summary:hover{background:var(--ui-bg-hover);}
.chappa-project-summary-expand{flex:1 1 auto;min-width:0;display:flex;align-items:center;gap:6px;padding:0;border:0;background:none;color:inherit;font:inherit;text-align:left;cursor:pointer;}
.chappa-project-summary-name{flex:1 1 auto;font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
/* Idle projects (nothing running, nothing needing attention) fold away:
   a filter box above the rows reveals one by name, a trailing line unfolds
   them all. */
.chappa-project-filter-wrap{padding:4px 8px;border-bottom:1px solid var(--ui-border-subtle);}
.chappa-project-filter{display:block;width:100%;box-sizing:border-box;padding:4px 8px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-sans);outline:none;}
.chappa-project-filter:focus{border-color:var(--ui-text-muted);}
.chappa-project-idle-line{display:block;width:100%;padding:5px 10px;border:0;border-bottom:1px solid var(--ui-border-subtle);background:none;color:var(--ui-text-faint);font:var(--ui-size-small) var(--ui-font-sans);text-align:left;cursor:pointer;}
.chappa-project-idle-line:hover,.chappa-project-idle-line:focus-visible{background:var(--ui-bg-hover);color:var(--ui-text-muted);}
.chappa-project-section{padding:8px 8px 2px;border-bottom:1px solid var(--ui-border-subtle);}
/* Two rows (2026-08-31: the 42b sync button crammed the header and
   made the name unreadable): row 1 = the name alone, full width; row 2 =
   status pill left, S/A/P actions right. */
.chappa-project-header{display:flex;align-items:center;gap:6px;padding:2px 2px 6px;}
.chappa-project-header-badge{flex:none;display:flex;}
.chappa-project-option-name{flex:1 1 auto;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-project-name{flex:1 1 auto;min-width:0;font:var(--ui-size-body) var(--ui-font-sans);font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-project-pill{flex:1 1 auto;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-project-pill.running{color:var(--ui-ok);}
.chappa-project-actions{display:flex;gap:4px;}
.chappa-project-action{flex:none;width:20px;height:20px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-caption) var(--ui-font-mono);cursor:pointer;}
.chappa-project-action:hover{background:var(--ui-bg-control-hover);color:var(--ui-text);}
.chappa-process-row{position:relative;display:flex;align-items:flex-start;gap:var(--ui-row-gap);padding:var(--ui-row-pad-y) 6px;border-radius:var(--ui-radius-md);cursor:pointer;}
.chappa-process-row:hover{background:var(--ui-bg-hover);}
.chappa-process-row.active{background:var(--ui-bg-selected);}
.chappa-process-row.active::before{content:"";position:absolute;left:0;top:0;bottom:0;width:var(--ui-active-bar-width);background:var(--ui-active-bar);border-radius:0 2px 2px 0;}
.chappa-process-info{flex:1 1 auto;min-width:0;}
.chappa-process-title{display:flex;align-items:center;gap:4px;}
.chappa-process-name{font:var(--ui-size-body) var(--ui-font-sans);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-process-badge{flex:none;font:var(--ui-size-micro) var(--ui-font-mono);letter-spacing:.05em;color:var(--ui-text-muted);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:0 4px;}
.chappa-process-badge.auto{color:var(--ui-starting);border-color:var(--ui-starting-border);}
.chappa-rail-runas{flex:none;font:var(--ui-size-micro) var(--ui-font-mono);color:var(--ui-text-muted);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:0 4px;}
.chappa-process-cmd{font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;margin-top:2px;}
.chappa-process-side{flex:none;display:flex;flex-direction:column;align-items:flex-end;gap:4px;}
.chappa-status-pill{font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);}
.chappa-status-pill.running{color:var(--ui-ok);}
.chappa-status-pill.starting{color:var(--ui-starting);}
.chappa-status-pill.stopping{color:var(--ui-starting);}
.chappa-status-pill.failed{color:var(--ui-danger);}
.chappa-process-actions{display:flex;gap:4px;}
.chappa-process-btn{flex:none;width:18px;height:18px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-micro) var(--ui-font-mono);cursor:pointer;padding:0;}
.chappa-process-btn:hover:not(:disabled){background:var(--ui-bg-control-hover);color:var(--ui-text);}
.chappa-process-btn:disabled{opacity:.35;cursor:default;}
.chappa-rail-header{position:relative;display:flex;align-items:center;gap:6px;}
.chappa-rail-header-label{flex:1 1 auto;white-space:nowrap;}
.chappa-new-term,.chappa-project-term-add,.chappa-project-term-more,.chappa-process-add,.chappa-workspace-cmd-add,.chappa-new-agent,.chappa-dashboard-open{flex:none;width:20px;height:20px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-mono);line-height:1;cursor:pointer;padding:0;}
.chappa-new-term:hover,.chappa-project-term-add:hover,.chappa-project-term-more:hover,.chappa-process-add:hover:not(:disabled),.chappa-workspace-cmd-add:hover,.chappa-new-agent:hover,.chappa-dashboard-open:hover{background:var(--ui-bg-control-hover);color:var(--ui-text);}
.chappa-dashboard-open{display:inline-flex;align-items:center;justify-content:center;}
.chappa-dashboard-open.open{background:var(--ui-bg-selected);color:var(--ui-text);}
.chappa-process-add:disabled{opacity:.35;cursor:default;}
.chappa-new-term-menu,.chappa-project-term-menu{position:absolute;top:22px;right:0;z-index:30;min-width:170px;max-height:240px;overflow-y:auto;background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);padding:4px;box-shadow:0 4px 16px var(--ui-shadow);}
.chappa-new-term-option,.chappa-project-term-option{display:block;width:100%;text-align:left;background:none;border:0;color:var(--ui-text);padding:6px 8px;border-radius:var(--ui-radius-sm);font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;}
.chappa-new-term-option:hover,.chappa-project-term-option:hover{background:var(--ui-bg-menu-hover);}
.chappa-new-term-empty,.chappa-project-term-empty{padding:6px 8px;color:var(--ui-text-faint);font:var(--ui-size-small) var(--ui-font-sans);}
/* The project TERMINALS subsection. House pattern for a section
   header: uppercase and muted, a hairline rule, a count at the right edge.
   The add affordances sit ON that header line (2026-08-15). */
.chappa-project-terms{padding:0 0 4px;}
.chappa-subsection-header{position:relative;display:flex;align-items:center;gap:6px;padding:5px 2px 4px;border-top:1px solid var(--ui-border-subtle);font:var(--ui-header-size) var(--ui-header-font);color:var(--ui-text-faint);letter-spacing:.06em;}
.chappa-subsection-label{flex:1 1 auto;}
.chappa-subsection-count{flex:none;color:var(--ui-text-faint);}
.chappa-subsection-count.running{color:var(--ui-ok);}
/* The project COMMANDS subsection: the same house header, its count reading
   running/total, the add affordance ON the header line like TERMINALS. */
.chappa-project-processes{padding:0 0 4px;}
.chappa-project-term-list{display:flex;flex-direction:column;}
/* The workspace block: a group title sets the workspace COMMANDS and
   TERMINALS sections off from the expanded project's, so the two TERMINALS
   lines read as different scopes. */
.chappa-workspace-header{margin-top:8px;padding:6px 10px 2px;font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text-muted);}
/* The workspace COMMANDS subsection: house header above the workspace
   TERMINALS section, aligned with the project section's own headers. */
.chappa-workspace-cmds{padding:0 8px 2px;}
/* The workspace AGENTS subsection: the unbound agents (and those of a
   non-expanded project), as a forest under the same house header. */
.chappa-workspace-agents{padding:0 8px 4px;}
/* The project AGENTS subsection (agents nest under their
   project). The header is the
   same house subsection header as TERMINALS (its N/M count reads
   running/total); the row list and the New agent spawner reuse the
   terminal-row / workspace-spawner classes, so no parallel widget CSS. */
.chappa-project-agents{padding:0 0 4px;}
.chappa-rail-list{flex:1 1 auto;overflow-y:auto;padding:0 6px 8px;}
/* Each sidebar part's own scroll container (the projects part and the
   Workspace part scroll separately). */
.chappa-rail-scroll{flex:1 1 auto;min-height:0;overflow-y:auto;overscroll-behavior:contain;}
/* The workspace TERMINALS list takes only the room its rows need, so AGENTS
   sits right under it instead of being pushed to the bottom edge. */
.chappa-rail-part-body > .chappa-rail-list{flex:none;overflow-y:visible;}
/* margin-top:auto pins the footer to the rail's bottom edge even when the
   workspace TERMINALS list above it is folded away (hidden = no flex spacer). */
.chappa-rail-footer{flex:none;margin-top:auto;display:flex;align-items:center;gap:4px;border-top:1px solid var(--ui-border-subtle);padding:6px;}
.chappa-rail-gear{flex:1 1 auto;display:flex;align-items:center;gap:8px;min-width:0;padding:7px 8px;border:0;border-radius:var(--ui-radius-md);background:none;color:var(--ui-text-muted);font:var(--ui-size-body) var(--ui-font-sans);text-align:left;cursor:pointer;}
.chappa-rail-gear:hover{background:var(--ui-bg-hover);color:var(--ui-text);}
.chappa-rail-gear.open{background:var(--ui-bg-selected);color:var(--ui-text);}
.chappa-rail-item{display:flex;align-items:center;gap:var(--ui-row-gap);width:100%;padding:var(--ui-rail-item-pad-y) 8px;border:0;border-radius:var(--ui-radius-md);background:none;color:inherit;font:var(--ui-size-body) var(--ui-font-sans);text-align:left;cursor:pointer;}
.chappa-rail-item:hover{background:var(--ui-bg-hover);}
.chappa-rail-item.active{background:var(--ui-bg-selected);}
.chappa-rail-item.active::before{content:"";position:absolute;left:0;width:var(--ui-active-bar-width);align-self:stretch;background:var(--ui-active-bar);border-radius:0 2px 2px 0;}
.chappa-status-dot{width:8px;height:8px;border-radius:50%;flex:none;background:var(--ui-idle);}
.chappa-status-dot.running{background:var(--ui-ok);}
.chappa-status-dot.starting{background:var(--ui-starting);}
.chappa-status-dot.failed{background:var(--ui-danger);}
.chappa-status-dot.exited{background:var(--ui-idle);}
.chappa-status-dot.stopped{background:var(--ui-idle);}
.chappa-rail-name{flex:1 1 auto;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
/* The per-terminal cpu readout. Fixed width, always present (empty
   when idle) so a row never reflows or re-truncates its label when stats start
   or stop arriving. */
.chappa-rail-cpu{flex:none;width:30px;text-align:right;color:var(--ui-text-faint);font:var(--ui-size-caption) var(--ui-font-mono);}
.chappa-rail-activity{width:8px;height:8px;border-radius:50%;flex:none;background:var(--ui-accent);}
.chappa-rail-bell{flex:none;color:var(--ui-warn);font-size:var(--ui-size-caption);line-height:1;}
.chappa-exit-code{flex:none;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-muted);background:var(--ui-bg-inset);border-radius:var(--ui-radius-sm);padding:0 5px;}
.chappa-rail-close{flex:none;border:0;background:none;color:var(--ui-text-faint);font-size:var(--ui-size-title);line-height:1;cursor:pointer;padding:0 2px;border-radius:var(--ui-radius-sm);}
/* Agents: the header-line ＋ spawner (both AGENTS headers) + its menu, the
   model tag, the container dot (status-coloured), the bridge-fault attention
   ring, and the close-verification toast. */
.chappa-new-agent{display:inline-flex;align-items:center;justify-content:center;}
.chappa-new-agent-menu{position:absolute;top:22px;right:0;z-index:31;min-width:200px;max-height:240px;overflow-y:auto;background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);padding:4px;box-shadow:0 4px 16px var(--ui-shadow);}
.chappa-new-agent-option{display:block;width:100%;text-align:left;background:none;border:0;color:var(--ui-text);padding:4px 8px;border-radius:var(--ui-radius-sm);font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;}
.chappa-new-agent-option:hover{background:var(--ui-bg-menu-hover);}
.chappa-new-agent-empty{display:block;width:100%;text-align:left;border:0;background:none;cursor:pointer;border-radius:var(--ui-radius-sm);padding:4px 8px;color:var(--ui-text-faint);font:var(--ui-size-small) var(--ui-font-sans);}
.chappa-new-agent-empty:hover{background:var(--ui-bg-menu-hover);color:var(--ui-text);}
.chappa-rail-model{flex:none;max-width:90px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--ui-text-faint);font:var(--ui-size-caption) var(--ui-font-mono);}
.chappa-rail-container{width:7px;height:7px;border-radius:2px;flex:none;background:var(--ui-idle);}
.chappa-rail-container.running{background:var(--ui-ok);}
.chappa-rail-container.exited,.chappa-rail-container.missing{background:var(--ui-danger);}
.chappa-rail-item.attention{box-shadow:inset 0 0 0 1px var(--ui-attention);}
/* Json transport: the rail tag, the typed agent-waiting
   ring (accent, distinct from the amber heuristic badge), the transcript
   host (a column flex so the log scrolls and the box stays put). */
.chappa-rail-transport{flex:none;color:var(--ui-accent);font:var(--ui-size-micro) var(--ui-font-mono);letter-spacing:.06em;border:1px solid var(--ui-accent-soft-border);border-radius:3px;padding:0 3px;line-height:14px;}
.chappa-rail-held{${SECURE_HELD_CHIP_CSS}}
.chappa-rail-item.attention[data-attention="agent-waiting"]{box-shadow:inset 0 0 0 1px var(--ui-accent);}
/* Subagent nesting. A child row indents one dot-column per depth
   (the VALUE is the visual cap --chappa-sub-depth, min(depth,3); the model
   depth is unbounded) and draws the dashed tree connector: an elbow from the
   PARENT's status-dot column into the child's own dot, plus a vertical guide
   descending that column so a sibling chain reads as one tree. Dashed,
   the idle colour, 1px. The LAST child's vertical stops at its dot. */
.chappa-rail-child{padding-left:calc(8px + var(--chappa-sub-depth,0)*14px);}
.chappa-rail-child::before{content:"";position:absolute;left:15px;top:0;width:1px;height:100%;border-left:1px dashed var(--ui-idle);opacity:.55;}
.chappa-rail-child-last::before{height:50%;}
.chappa-rail-child::after{content:"";position:absolute;left:15px;top:50%;width:calc(var(--chappa-sub-depth,0)*14px - 4px);border-top:1px dashed var(--ui-idle);opacity:.55;}
/* The active bar and the connector both used ::before, and the
   2-class .active rule won — a FOCUSED child row lost its dashed guide. For child rows the active bar is
   painted with an inset box-shadow instead, and the guide is re-declared at higher specificity. */
.chappa-rail-item.chappa-rail-child.active{box-shadow:inset var(--ui-active-bar-width) 0 0 var(--ui-active-bar);}
.chappa-rail-item.chappa-rail-child.active::before{left:15px;top:0;width:1px;height:100%;background:none;border-left:1px dashed var(--ui-idle);border-radius:0;opacity:.55;}
.chappa-rail-item.chappa-rail-child-last.active::before{height:50%;}
.chappa-panel-host.chappa-transcript-host.active{display:flex;flex-direction:column;}
.chappa-transcript{flex:1 1 auto;min-height:0;}
.chappa-toast-stack{position:fixed;left:12px;bottom:12px;z-index:56;display:flex;flex-direction:column;gap:6px;max-width:360px;}
.chappa-toast{background:var(--ui-bg-menu);border:1px solid var(--ui-warn);border-radius:var(--ui-radius-md);padding:7px 10px;color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-sans);box-shadow:0 4px 16px var(--ui-shadow);cursor:pointer;}
.chappa-rail-close:hover{color:var(--ui-danger);}
.chappa-stack{flex:1 1 auto;display:flex;flex-direction:column;min-width:0;position:relative;}
.chappa-stack-empty{margin:auto;padding:24px;max-width:420px;text-align:center;color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-sans);}
/* The project context menu's Remove entry is the destructive one. */
.chappa-project-ctx-remove{color:var(--ui-danger);}
.chappa-project-ctx-remove:hover{background:var(--ui-danger-bg);color:var(--ui-danger-strong);}
.chappa-process-activity{width:8px;height:8px;border-radius:50%;flex:none;background:var(--ui-accent);}
.chappa-process-bell{flex:none;color:var(--ui-warn);font-size:var(--ui-size-caption);line-height:1;}
.chappa-row-menu{position:fixed;z-index:40;display:none;min-width:170px;background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);padding:4px;box-shadow:0 4px 16px var(--ui-shadow);}
.chappa-row-menu-item{display:block;width:100%;text-align:left;background:none;border:0;color:var(--ui-text);padding:4px 8px;border-radius:var(--ui-radius-sm);font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;}
.chappa-row-menu-item:hover{background:var(--ui-bg-menu-hover);}
.chappa-row-submenu-parent{position:relative;}
.chappa-row-submenu{position:absolute;left:100%;top:0;display:none;min-width:180px;background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);padding:4px;box-shadow:0 4px 16px var(--ui-shadow);}
.chappa-row-submenu.open{display:block;}
/* The full command menu: muted section label, disabled mutations,
   the per-card favorite star, and the chappa.yml load-error line that
   explains why editing is off. */
.chappa-row-menu-label{padding:6px 8px 2px;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);letter-spacing:.04em;}
.chappa-row-menu-item:disabled{color:var(--ui-text-disabled);cursor:default;}
.chappa-row-menu-item:disabled:hover{background:none;}
.chappa-row-menu-sep{height:1px;margin:4px 6px;background:var(--ui-border);}
.chappa-process-star{flex:none;border:0;background:none;color:var(--ui-text-disabled);font-size:var(--ui-size-small);line-height:1;cursor:pointer;padding:0 2px;border-radius:3px;}
.chappa-process-star:hover{color:var(--ui-text);}
.chappa-process-star.on{color:var(--ui-warn);}
.chappa-project-yml-error.has-problem{border:0;padding:0;background:none;font:inherit;}
.chappa-project-yml-error{display:none;margin:0 2px 8px;padding:6px 8px;border:1px solid var(--ui-danger-border);border-radius:var(--ui-radius-md);background:var(--ui-danger-bg);color:var(--ui-danger-fg);font:var(--ui-size-small) var(--ui-font-mono);white-space:pre-wrap;word-break:break-word;}
.chappa-panel-host{display:none;flex:1 1 auto;min-width:0;min-height:0;}
.chappa-panel-host.active{display:block;}
/* A stopped record row: dimmed, with the start button on hover (the space is
   reserved so the hover never reflows the name). */
.chappa-record-row .chappa-rail-name{color:var(--ui-text-muted);}
.chappa-status-dot.dim{opacity:.6;}
.chappa-record-start{flex:none;margin-left:auto;border:0;background:none;color:var(--ui-text-muted);font-size:var(--ui-size-caption);line-height:1;cursor:pointer;padding:0 2px;border-radius:var(--ui-radius-sm);visibility:hidden;}
.chappa-record-row:hover .chappa-record-start{visibility:visible;}
.chappa-rail-summary{flex:none;color:var(--ui-text-faint);font-size:var(--ui-size-small);line-height:1;}
.chappa-record-start:hover{color:var(--ui-ok);}
/* ACTIVE section: running processes + badged live terminals across
   ALL open projects, the first section of the workspace block. The header
   stays when there are no rows (it carries the dashboard button).
   Attention rows (undismissed bell/notify badge) keep their place and carry
   the accent ring; the header counts them. */
.chappa-active-section{padding:0 8px 4px;}
.chappa-active-label{flex:1 1 auto;}
.chappa-active-count{flex:none;color:var(--ui-text-faint);}
.chappa-active-need{flex:none;border:0;border-radius:var(--ui-radius-sm);background:none;color:var(--ui-warn);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:0 4px;}
.chappa-active-need:hover{background:var(--ui-bg-hover);}
.chappa-active-need[hidden]{display:none;}
/* A set space: the list is --chappa-active-rows rows tall whatever runs and
   scrolls inside, so rows starting and stopping never move what is below. */
.chappa-active-list{--chappa-active-row-h:calc(var(--ui-size-body) * 1.4 + 2 * var(--ui-row-pad-y));height:calc(var(--chappa-active-rows, 5) * var(--chappa-active-row-h));overflow-y:auto;overscroll-behavior:contain;}
.chappa-active-row{position:relative;display:flex;align-items:center;gap:var(--ui-row-gap);width:100%;height:var(--chappa-active-row-h);box-sizing:border-box;padding:var(--ui-row-pad-y) 8px;border:0;border-radius:var(--ui-radius-md);background:none;color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);text-align:left;cursor:pointer;}
.chappa-active-row:hover{background:var(--ui-bg-hover);}
.chappa-active-row.attention{box-shadow:inset 0 0 0 1px var(--ui-accent);}
.chappa-active-attention{flex:none;color:var(--ui-warn);font-size:var(--ui-size-caption);line-height:1;}
.chappa-active-activity{width:8px;height:8px;border-radius:50%;flex:none;background:var(--ui-accent);}
/* The rail footer's notification bell + unread count, NEXT TO the
   settings gear. The banner stack and center drawer style themselves
   (notify_banners.ts / notify_drawer.ts). */
.chappa-notify-bell{position:relative;flex:none;display:flex;align-items:center;justify-content:center;width:32px;height:30px;border:0;border-radius:var(--ui-radius-md);background:none;color:var(--ui-text-muted);font-size:var(--ui-size-body);line-height:1;cursor:pointer;padding:0;}
.chappa-notify-bell:hover{background:var(--ui-bg-hover);color:var(--ui-text);}
.chappa-notify-bell-count{position:absolute;top:0;right:0;min-width:14px;height:14px;border-radius:7px;background:var(--ui-accent);color:var(--ui-text-on-fill);font:600 9px var(--ui-font-mono);line-height:14px;text-align:center;padding:0 3px;box-sizing:border-box;}
`;

// --- the bell glyph ----------------------------------------------------------

/**
 * Monochrome outline bell, stroked in `currentColor`: the rail footer's
 * grey + hover and the amber attention accents all
 * come from the CSS
 * `color` on the wrapping element. The 🔔 emoji this replaces ignored CSS
 * color entirely — Windows drew the full-color Segoe glyph, gold in a
 * monochrome rail (2026-08-31).
 */
function bellIcon(): SVGSVGElement {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "1em");
  svg.setAttribute("height", "1em");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.style.display = "block";
  const body = document.createElementNS(NS, "path");
  body.setAttribute("d", "M18 8a6 6 0 0 0-12 0c0 7-3 9-3 9h18s-3-2-3-9");
  const clapper = document.createElementNS(NS, "path");
  clapper.setAttribute("d", "M13.73 21a2 2 0 0 1-3.46 0");
  svg.append(body, clapper);
  return svg;
}

/** Four squares in a grid — the dashboard entry on the ACTIVE header; same
 *  currentColor treatment as [`bellIcon`]. */
function gridIcon(): SVGSVGElement {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.5");
  svg.setAttribute("aria-hidden", "true");
  svg.style.display = "block";
  for (const [x, y] of [[2, 2], [9, 2], [2, 9], [9, 9]]) {
    const r = document.createElementNS(NS, "rect");
    r.setAttribute("x", String(x));
    r.setAttribute("y", String(y));
    r.setAttribute("width", "5");
    r.setAttribute("height", "5");
    r.setAttribute("rx", "1");
    svg.appendChild(r);
  }
  return svg;
}

/** Outline trash can, same currentColor treatment as [`bellIcon`] — the 🗑
 *  emoji has the identical colored-glyph problem the bell had. */
function trashIcon(): SVGSVGElement {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "1em");
  svg.setAttribute("height", "1em");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.style.display = "block";
  const lid = document.createElementNS(NS, "path");
  lid.setAttribute("d", "M3 6h18M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2");
  const can = document.createElementNS(NS, "path");
  can.setAttribute("d", "M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6");
  svg.append(lid, can);
  return svg;
}

// --- remembered browse directory ----------------------------------

/**
 * Where the next "Browse…" starts. localStorage, NOT settings.json: this is
 * pure UI convenience state with no schema, no validation and no meaning to
 * Rust — putting it in settings.json would grow the settings DTO (and its
 * clamp/round-trip contract) for a breadcrumb, which is overkill. Losing it
 * costs one extra click.
 */
const LAST_PROJECT_DIR_KEY = "chappa-ai.lastProjectDir";

/** Close-pane requests closer together than this are one key press (see
 *  `closeActiveByShortcut`). Shorter than the OS key-repeat delay, so two
 *  deliberate presses still close two panes. */
export const CLOSE_SHORTCUT_REPEAT_MS = 200;
/** The longest a restart waits for the stop before it: the longest grace
 *  period a program can be given (60 s) plus the kill and its settling,
 *  with room to spare. A lost end event cannot hang a restart past it. */
const STOP_WAIT_MS = 75_000;

/** How many sessions the picker lists, newest first: the conversations a
 *  person might mean are the recent ones, and a long row of buttons is
 *  harder to read than to rule out. */
const SESSION_CHOICES = 6;

/** The header-line add glyph (fullwidth plus: it centres in a 20px square
 *  where the ASCII plus sits low). */
const PLUS_GLYPH = "＋";

/** localStorage, or null where there is none (SSR/jsdom-without-storage) or
 *  where touching it throws (a webview with storage disabled). */
function safeStorage(): Storage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

function readLastProjectDir(): string | undefined {
  try {
    return safeStorage()?.getItem(LAST_PROJECT_DIR_KEY) ?? undefined;
  } catch {
    return undefined;
  }
}

/**
 * Remember where to open the picker next time: the PARENT of the project just
 * added, so the following add lands among its siblings. Starting INSIDE the
 * project you just registered would be one level too deep — "consecutive adds
 * start nearby" means the workspace folder, not the project itself.
 *
 * `parentDirectory` (dialog.ts, the folderBaseName split discipline) owns the
 * boundary regime: `C:\chappa-ai` remembers `C:\` (never the drive-RELATIVE `C:`,
 * which resolves against the drive's per-process CWD and opened the picker
 * somewhere arbitrary), `/chappa-ai` remembers `/`, and a parentless path (relative,
 * bare drive, bare root) stores NOTHING — the old code stored the path itself.
 */
function rememberProjectDir(path: string): void {
  const parent = parentDirectory(path);
  if (parent === null) return;
  try {
    safeStorage()?.setItem(LAST_PROJECT_DIR_KEY, parent);
  } catch {
    // Storage full or disabled: the breadcrumb is optional, the add is not.
  }
}

/** The font-affecting slice of a settings value: bare family name, CSS px
 *  size, dimensionless line height. Panels re-measure only when this changes. */
function fontSignature(s: Settings): string {
  return `${s.fontFamily}|${s.fontSize}|${s.lineHeight}`;
}

let appStylesInjected = false;

function injectAppStyles(): void {
  if (appStylesInjected || typeof document === "undefined") return;
  appStylesInjected = true;
  const el = document.createElement("style");
  el.textContent = APP_CSS + SIDEBAR_SECTIONS_CSS + RAIL_SPLIT_CSS + NAV_BAR_CSS + LAYOUT_CSS + SORTABLE_CSS + SOURCE_PICKER_CSS;
  document.head.appendChild(el);
}

/** A New agent spawner (the workspace AGENTS header; the
 *  project AGENTS section shares it): the button plus its dropdown of the
 *  ENABLED agent tools. One builder renders both surfaces so the affordance
 *  is literally the same widget — same classes, same option anatomy, same
 *  dismiss discipline; only the pick callback differs (the workspace one
 *  keeps the binding, the section one names the project explicitly). */
interface AgentSpawner {
  btn: HTMLButtonElement;
  menu: HTMLElement;
  hide: () => void;
}

export class App {
  private readonly root: HTMLElement;
  private readonly api: TerminalApi;
  private readonly confirmResumeAll: (message: string) => Promise<boolean>;
  private readonly chooseSession: (message: string, sessions: ipc.KnownSession[]) => Promise<string | null>;
  private readonly programRetryMs: number;
  /** The resume offer was considered for this start (it is made once). */
  private resumeOfferDone = false;
  private readonly railList: HTMLElement;
  private readonly railCount: HTMLElement;
  private readonly stack: HTMLElement;
  /** Every term id the app has accounted for — spawned by it,
   *  adopted from the backend, or referenced by a project/workspace process
   *  row — the dedup set behind `term://created` and the mount reconcile.
   *  Kept separate from `entries` because adopted PROCESS terminals have no
   *  rail row (they render as their project's command card) yet must not be
   *  re-adopted by a later broadcast. */
  private readonly seen = new Set<number>();
  // --- workspace commands -----------------------------------------
  /** The COMMANDS subsection of the workspace area, directly ABOVE the
   *  workspace TERMINALS section: house header (label + count + `+ Add
   *  command`) and the command-card rows. Built ONCE, updated in place. */
  private readonly wsCmdsEl: HTMLElement;
  private readonly wsCmdCount: HTMLElement;
  private readonly wsCmdList: HTMLElement;
  /** What the COMMANDS subsection last rendered (the projectTermsSig
   *  precedent). */
  private wsCmdsSig = "\u0000never-rendered";
  private readonly wsCmds = new Map<string, WorkspaceCommandRow>();
  /** The REDUCED per-command context menu (Start/Stop, Edit
   *  command…, Copy command, Delete command). ONE reused element. */
  private readonly wsCmdMenu: HTMLElement;
  private wsCmdMenuFor: string | null = null;
  /** The agent row context menu (live and stopped agents, both AGENTS
   *  surfaces). ONE reused element, rebuilt on every open because its items
   *  depend on the row's state. */
  private readonly agentMenu: HTMLElement;
  /** The row the agent menu was opened on: its record and/or terminal. */
  private agentMenuFor: { recordId: string | null; termId: number | null } | null = null;
  private readonly lru = new GlLru(8);
  private entries = new Map<number, RailEntry>();
  /** `agent://event`s that arrived for an id we have not adopted
   *  yet (spawn response in flight), replayed after adopt. Bounded. */
  private readonly pendingAgentEvents = new Map<number, ipc.AgentEventEvent[]>();
  private activeId: number | null = null;
  /** Closes the panes of jobs that ended done (see job_panes). */
  private readonly jobPanes: JobPaneCloser;
  private readonly promptCommand: (
    initial: CommandForm | null,
    title: string,
  ) => Promise<CommandForm | null>;
  private readonly promptWorkspaceCommand: (
    initial: CommandForm | null,
    title: string,
  ) => Promise<CommandForm | null>;
  private readonly confirmDeleteCommand: (name: string) => Promise<boolean>;
  private readonly promptAgentName: (current: string) => Promise<string | null>;
  private readonly confirmRemoveAgent: (name: string, live: boolean) => Promise<boolean>;
  private readonly showError: (message: string) => Promise<void>;
  private readonly confirmWorkspaceRename: (message: string) => Promise<boolean>;
  private readonly renameWorkspaceFile: () => Promise<ipc.WorkspaceFileStatusDto>;
  private readonly workItemProjects: WorkItemProjectsApi;
  private readonly confirmClose: (name: string) => Promise<boolean>;
  private readonly confirmTrust: (prompt: ipc.TrustPromptData, slot?: TrustShow) => Promise<boolean>;
  /** One live trust prompt per project file and for the workspace file. */
  private readonly trustSlots = new TrustSlots();
  private readonly staleTrustGraceMs: number;
  private readonly confirmProjectClose: (name: string, running: string[]) => Promise<boolean>;
  private readonly confirmProjectRemove: (name: string, running: string[]) => Promise<boolean>;
  /** OSC 52 stores from terminal output go through this (see clipboard_gate.ts). */
  private readonly clipboardGate: ClipboardGate;
  private readonly promptAddProject: (
    browse: (() => Promise<string | null>) | null,
  ) => Promise<AddProjectAnswer | null>;
  private readonly canBrowseDirectories: boolean;
  /** Keys of the modal dialogs currently on screen. The dialogs are async, so
   *  a second × press (or a Ctrl+Shift+W held down) would otherwise stack a
   *  second copy of the same question over the first. */
  private readonly pendingDialogs = new Set<string>();
  /** Project ids whose `open_project` invoke is in flight (the pendingDialogs
   *  pattern). The `openProjects.has` guard only covers COMPLETED opens: two
   *  overlapping opens of the same id would both reach Rust, whose
   *  reset-idempotency kills the first call's fresh runtime. */
  private readonly pendingProjectOpens = new Set<number>();

  // --- settings ---------------------------------------------------
  private readonly settings: SettingsStore;
  private readonly gear: HTMLButtonElement;
  private readonly newTermMenu: HTMLElement;
  private readonly newTermMenuBtn: HTMLButtonElement;
  // --- agents (shares the spawner) -------------------------
  private readonly agentTools: AgentToolsStore;
  /** The New agent spawners (the workspace affordance, the
   *  project-section spawner): one shared builder, one option renderer —
   *  the affordance is the same widget on both surfaces, and at most one of
   *  the two menus is open at a time. */
  private readonly agentSpawners: AgentSpawner[] = [];
  private readonly newAgentSpawner!: AgentSpawner;
  /** The workspace AGENTS subsection: header (label + running/total count +
   *  the ＋ spawner) above the unbound-agent forest. */
  private readonly wsAgentsEl: HTMLElement;
  private readonly wsAgentList: HTMLElement;
  private readonly wsAgentCount: HTMLElement;
  /** The close-verification toast stack (bottom-left, so it never fights the
   *  notification banners bottom-right). */
  private readonly toasts: HTMLElement;
  private settingsPane: SettingsPane | null = null;
  private unsubscribeSettings: (() => void) | null = null;
  /** The font triple the open panels were last told about — CSS px size, bare
   *  family name, dimensionless line height. Only a change in THIS triple
   *  re-measures panels; the other settings need no per-panel work (wheel
   *  speed and synthetic marks are broadcast to the actors Rust-side). */
  private fontSig = "";

  // --- project view ----------------------------------------------
  private readonly switcher: HTMLButtonElement;
  private readonly projectMenu: HTMLElement;
  private readonly projectSection: HTMLElement;
  private readonly projectNameEl: HTMLElement;
  /** The expanded project's badge, repainted with the header. */
  private readonly projectBadgeEl: HTMLElement;
  /** The project COMMANDS subsection: header (label + running/total count +
   *  the header-line add button) above the command cards. */
  private readonly projectProcessesEl: HTMLElement;
  private readonly projectCmdList: HTMLElement;
  private readonly projectCmdCount: HTMLElement;
  private readonly projectCmdAdd: HTMLButtonElement;
  // --- project terminals -----------------------------------------
  /** The TERMINALS subsection: header line (label + count + ＋ + ▾) and the
   *  bound-terminal rows. Built ONCE and updated in place — rebuilding it per
   *  render would tear the open profile menu out from under its own click. */
  private readonly projectTermsEl: HTMLElement;
  private readonly projectTermCount: HTMLElement;
  private readonly projectTermList: HTMLElement;
  private readonly projectTermMenu: HTMLElement;
  private readonly projectTermMenuBtn: HTMLButtonElement;
  private projects = new Map<number, ipc.ProjectInfoDto>();
  /** The badge bar down the left edge: one badge per stored project, the
   *  expanded one ringed, plus the add button. */
  private readonly badgeBar: HTMLElement;
  private readonly badgeBarList: HTMLElement;
  /** The tiles' one-line strip, with its arrows. */
  private readonly tileScroller: HScroller;
  // --- project agents --------------------------------------------
  /** The AGENTS subsection of the expanded project (agents nest under their
   *  project): header
   *  line (label + N/M count + New agent) and the bound agent rows. Built
   *  ONCE and updated in place by renderProjectAgents — the projectTermsEl
   *  precedent. */
  private readonly projectAgentsEl: HTMLElement;
  private readonly projectAgentCount: HTMLElement;
  private readonly projectAgentList: HTMLElement;
  /** What the AGENTS subsection last rendered (the projectTermsSig precedent):
   *  renderRail tails into it on EVERY event, and most change nothing a
   *  bound agent row shows. Sentinel start so the first render always builds. */
  private projectAgentsSig = "\u0000never-rendered";
  // --- scratchpads ------------------------------------------------
  /** The read-only SCRATCHPADS subsection under the expanded project: rows
   *  (name, age, actor, revision) → content modal with Copy. Agents write
   *  through chappa-ai-mcp; this is the human's read path. */
  private readonly scratchpads: ScratchpadsSection;
  // --- multi-project rail ----------------------------------------
  /** Every OPEN project's state, keyed by project id, in open order. */
  private openProjects = new Map<number, ProjectState>();
  /** The ONE project rendering the full section (header, picker, TERMINALS,
   *  COMMANDS). Replaces the `activeProjectId` everywhere it meant
   *  "the project the rail is showing" — every other open project renders a
   *  one-line summary row and keeps running untouched. */
  private expandedProjectId: number | null = null;
  /** Summary rows of the collapsed open projects: the filter box, the
   *  rows themselves and the trailing idle line, in that order. */
  private readonly projectSummariesEl: HTMLElement;
  private readonly projectRowsEl: HTMLElement;
  private readonly projectFilterWrap: HTMLElement;
  private readonly projectFilter: HTMLInputElement;
  private readonly idleLine: HTMLButtonElement;
  /** The idle line was unfolded (this session only). */
  private showIdleProjects = false;
  /** What the rows were last built from (shown ids, idle line, filter box),
   *  so a pass that changes nothing rebuilds nothing. */
  private projectRowsSig = "";
  // --- edit-project pane + project context menu ------------------
  /** The Edit-project pane: a full-window
   *  overlay reaching project settings (Name / sync / Notification level) plus
   *  an OVERVIEW card. Built lazily on first open, like the settings pane. */
  private editPane: EditPane | null = null;
  /** The project context menu: ONE element reused by the expanded
   *  project header and every collapsed summary row, with the three entries
   *  Edit project… / Close project / Remove project…. */
  private readonly projectCtxMenu: HTMLElement;
  private readonly projectCtxOpen: HTMLButtonElement;
  private readonly projectCtxEdit: HTMLButtonElement;
  private readonly projectCtxClose: HTMLButtonElement;
  private readonly projectCtxRemove: HTMLButtonElement;
  /** Which project the open project context menu targets (a collapsed
   *  project's row can target a not-yet-expanded id). */
  private projectCtxMenuFor: number | null = null;
  // --- ACTIVE section --------------------------------------------
  /** The ACTIVE section at the top of the rail: house header + one row per
   *  running/starting process and per badged live terminal, across ALL open
   *  projects. The header stays with no rows (it holds the dashboard
   *  button); the list is just empty. */
  private readonly activeSection: HTMLElement;
  private readonly activeCount: HTMLElement;
  /** "N need you": hidden with nobody waiting; pressed, it brings the
   *  first waiting row into view and fronts it. */
  private readonly activeNeedBtn: HTMLButtonElement;
  private readonly activeList: HTMLElement;
  /** What the ACTIVE section last rendered (the projectTermsSig precedent):
   *  the render hooks fire on every rail/process repaint, and most events
   *  change nothing an ACTIVE row shows. Sentinel start so the first render
   *  always builds. */
  private activeSig = "0000never-rendered";
  // --- the dashboard ----------------------------------------------
  /** The ACTIVE header's grid button: opens (or leaves) the dashboard. */
  private readonly dashboardBtn: HTMLButtonElement;
  /** The page of cards, built lazily on first open and mounted in the stack
   *  like the record pane. */
  private dashboard: Dashboard | null = null;
  /** The review-and-push page, built on first use. */
  private pushReviewPage: PushReviewPage | null = null;
  /** A pull request's own page (diff, files, threads, checks). */
  private prPage: PrPage | null = null;
  /** The forge hosts pull requests open in-app from (the defaults until
   *  the app's list is read). */
  private forgeHostNames: Set<string> = new Set(["github.com", "dev.azure.com"]);
  /** Contained agents' asks to have their work pushed (Needs you rows). */
  private pushAsks: ipc.PushReviewAskDto[] = [];
  private toolProposalPage: ToolProposalPage | null = null;
  /** The agent tool proposals waiting for the person. */
  private toolAsks: ipc.ToolProposalAskDto[] = [];
  private automationApprovalPage: AutomationApprovalPage | null = null;
  /** Stored automations that wait for approval, and agents' proposals. */
  private automationsWaiting: ipc.AutomationListedDto[] = [];
  private automationAsks: ipc.AutomationProposalAskDto[] = [];
  /** Folders whose agent settings refused an agent's spawn. */
  private agentFilesAsks: ipc.AgentFilesAskDto[] = [];
  /** Agent setups whose posture changed between two starts (Needs you). */
  private postureWarnings: ipc.AgentPostureWarningDto[] = [];
  /** Project environments that wait for the person. */
  private environmentsWaiting: ipc.EnvWaitingDto[] = [];
  /** What the stack showed before the dashboard, restored on Back. */
  private dashboardPrev: PagePrev = null;
  // --- the source views -------------------------------------------
  /** The sources listing (Settings ▸ Sources and the rail views share it). */
  private readonly sources: SourcesStore;
  /** The cached payloads the views read, kept current from the store. */
  private readonly viewsData: SourceViewsData;
  private readonly sourceActionsApi: Pick<SourceViewDeps, "actions" | "run" | "openLink" | "panel">;
  private readonly stackJobsApi: StackJobsApi;
  /** The activity bar: a tab per view and one for the projects. */
  private readonly activityBar: ActivityBar;
  /** The project sidebar, shown while the Projects tab is selected. */
  private readonly rail: HTMLElement;
  /** The rail's projects part and Workspace part, each scrolling on its own,
   *  with the divider between them. */
  private readonly railSplit: RailSplit;
  /** The handle on the sidebar's inner edge. */
  private readonly sidebarGrip: SidebarResizer;
  /** The sidebar's sections, per group, as the sorters and the order
   *  apply see them. */
  private readonly sidebarSections: SortableSection[] = [];
  private readonly sectionSorters: SectionSorter[] = [];
  /** The section order last drawn (the full, normalized list). */
  private sectionOrder: string[] = [];
  /** A window resize waiting for its frame (the sidebar refits to it). */
  private layoutFrame: number | null = null;
  /** The "N sources need review" hint at the foot of the activity bar. */
  private readonly reviewHint: HTMLButtonElement;
  /** Each view's source selector, built with its page. */
  private readonly pickers = new Map<NavViewTab, SourcePicker>();
  /** The Environment model of the one picked stack, rebuilt with the full
   *  model (or when the pick moves). */
  private environmentPickModel: { pick: string; model: EnvironmentModel } | null = null;
  /** The pages, built on first open and mounted in the stack. */
  private prsView: PrsView | null = null;
  private needsYouView: NeedsYouView | null = null;
  private workView: WorkView | null = null;
  /** The open "Start work from text" dialog. */
  private workTextDialog: WorkTextDialog | null = null;
  private environmentView: EnvironmentView | null = null;
  /** The Automation tab's page, built on first open. */
  private automationView: AutomationView | null = null;
  private readonly automationApi: AutomationApi;
  /** What the automation engine last answered. */
  private automationLoad: RunsLoad = { status: "loading" };
  /** The run each Work and PR row links to, rebuilt with every answer. */
  private automationLinks = new RunLinks([]);
  /** Bumped per read, so a slow answer never replaces a newer one. */
  private automationSeq = 0;
  /** Which view is on screen, and where its arrow returns. */
  private openViewName: PageView | null = null;
  private viewPrev: PagePrev = null;
  /** Each view off screen: where its arrow returned when it was left, so
   *  its tab comes back to the same place (session only). */
  private readonly viewPlaces = new Map<PageView, PagePrev>();
  /** What the Projects tab showed when a view was opened over it: the
   *  terminal or card it returns to. */
  private projectsPlace: PagePrev = null;
  /** The merged PRs model, rebuilt when a PRs payload moves. */
  private prsModel: PrsModel | null = null;
  /** The merged Work rows with the PRs joined to them (for the PRs view's
   *  item-key chips), rebuilt when a Work or PRs payload or the listing moves. */
  private workJoinModel: WorkModel | null = null;
  /** The Environment model, rebuilt when an environment payload moves. */
  private environmentModel: EnvironmentModel | null = null;
  /** The Needs you model as last built (the rail badge reads its count). */
  private needsYouModel: NeedsYouModel | null = null;
  /** Agent settings files git would commit, by path (`agent://agent-settings`). */
  private readonly agentSettings = new Map<string, AgentSettingsWarning>();
  /** The linked workspace file's problem while it does not load. */
  private workspaceProblem: ipc.FileProblemDto | null = null;
  /** Which file problems were announced (once per file and content). */
  private readonly problemNotices = new ProblemNotices();
  /** The rail's Workspace group title (it carries the problem marker). */
  private wsGroupHeader: HTMLElement | null = null;
  private readonly dataSafetyApi: DataSafetyApi;
  /** What Rust enforces for data safety, as last sent. */
  private dataSafety: ipc.DataSafetyStateDto = EMPTY_DATA_SAFETY;
  private dataSafetySig = "";
  /** Seen-id baselines behind the sources' Needs you notifications. */
  private readonly baselines = new SeenBaselines();
  /** The sources the baselines know, so a source that left is forgotten. */
  private baselineSources = new Set<string>();
  /** A stopped record's newest stored line (its tail's last line, or a json
   *  agent's last text), read from the ledger once per dashboard opening. */
  private readonly dashTails = new Map<string, string | null>();
  /** Ledger reads in flight for `dashTails` (one per record). */
  private readonly dashTailReads = new Set<string>();
  /** A live json agent's newest text event (first line), by term id: the
   *  card's line while it has no summary. */
  private readonly lastText = new Map<number, string>();
  /** What the TERMINALS subsection last rendered (the settings-pane
   *  profileSig precedent): renderRail tails into renderProjectTerminals on
   *  EVERY event, and most of them change nothing a bound-terminal row shows.
   *  Sentinel start so the first render always builds. */
  private projectTermsSig = "\u0000never-rendered";
  // --- durable records + the record pane --------------------------
  /** Stored agent and shell records, keyed by record id — the second map
   *  beside `entries` (keyed by term id): a stopped record has no terminal
   *  and so no entry. Command records are not here; they are the COMMANDS
   *  rows. */
  private readonly records = new Map<string, RecordRow>();
  /** The card a row shows when no terminal is attached: one lazily built
   *  instance re-rendered per activation. `paneFor` names what it fronts
   *  (null while hidden). */
  private recordPane: RecordPane | null = null;
  private paneFor: PaneTarget | null = null;
  /** Bumped per pane render, so a slow tail fetch never paints over the
   *  card of a row activated after it. */
  private paneSeq = 0;
  /** The pane each scope (an open project's id, or null for the workspace)
   *  last had on screen, so switching back to a project shows what was
   *  being worked on there. Session only: term ids do not outlive the app. */
  private readonly lastPane = new Map<number | null, PaneMemo>();
  /** What the stack says while it shows no pane. */
  private readonly stackEmpty: HTMLElement;
  /** The line above an exited panel: what happened + the start action. */
  private readonly frozenStrip: FrozenStrip;
  /** The project AGENTS header's add button + menu (Ctrl+T on a project
   *  row's card opens it). */
  private readonly projectAgentSpawner: AgentSpawner;

  // --- notification levels ---------------------------------------
  /** Whether the chappa-ai WINDOW has focus. Half of the focused rule: "if
   *  the terminal is the active panel and the window is focused, suppress
   *  ENTIRELY". Seeded from document.hasFocus(), then kept by focus/blur. */
  private windowFocused = true;
  /** The per-command context menu (the first submenu in the app).
   *  ONE menu element reused by every row — the panel.ts pattern. */
  private readonly rowMenu: HTMLElement;
  private readonly rowMenuPrimary: HTMLButtonElement;
  /** Force stop: offered on a live command, it skips the grace period. */
  private readonly rowMenuForce: HTMLButtonElement;
  /** Who waits for a row's clean stop to be over (a restart). */
  private readonly stopWaiters = new Map<ProcessRow, Array<() => void>>();
  private readonly wsStopWaiters = new Map<WorkspaceCommandRow, Array<() => void>>();
  private readonly rowMenuCopy: HTMLButtonElement;
  private readonly rowSubmenuParent: HTMLElement;
  private readonly rowSubmenu: HTMLElement;
  /** Which command the open context menu belongs to (project-scoped: two
   *  open projects can share a process name). */
  private rowMenuFor: { projectId: number; name: string } | null = null;
  // --- the full command menu --------------------------------------
  private readonly rowMenuFavorite: HTMLButtonElement;
  private readonly rowMenuRename: HTMLButtonElement;
  private readonly rowMenuEdit: HTMLButtonElement;
  private readonly rowMenuDelete: HTMLButtonElement;
  /** `Add ▸` / `Duplicate to ▸` / `Duplicate all commands to ▸` — rendered
   *  LAZILY on open (the notification submenu renders on menu show), so the
   *  closed menu never carries stale project lists. */
  private readonly rowAddParent: HTMLElement;
  private readonly rowAddSub: HTMLElement;
  private readonly rowDupParent: HTMLElement;
  private readonly rowDupSub: HTMLElement;
  private readonly rowDupAllParent: HTMLElement;
  private readonly rowDupAllSub: HTMLElement;
  /** The chappa.yml load-error line above the COMMANDS rows. */
  private readonly projectYmlErrorEl: HTMLElement;

  // --- notification center ----------------------------------------
  /** The session-only event ring behind the drawer, banners and bell badge. */
  private readonly center: NotifyCenter;
  /** Bottom-right in-app banner stack (the focused-window osNotify surface). */
  private readonly banners: NotifyBanners;
  /** Source and app notices: their toasts and the tray in the drawer. */
  private readonly notices: NoticesController;
  private unsubscribeNotices: (() => void) | null = null;
  /** The rail-footer bell (next to the gear) + its unread count chip. */
  private readonly bellBtn: HTMLButtonElement;
  private readonly bellCount: HTMLElement;
  /** The right-side center drawer, built lazily on first open. */
  private drawer: NotifyDrawer | null = null;
  private unsubscribeCenter: (() => void) | null = null;
  private readonly brokerAsks: BrokerAsks;
  private unsubscribeBroker: (() => void) | null = null;
  private readonly now: () => number;
  /** Per terminal, the last bell / text notification and the center entry
   *  it made: a bell and a text sent together are one event. */
  private readonly attention: AttentionMerge<CenterEntry>;
  /** Unbinds for the shared capture-phase dismiss registrations (dismiss.ts
   *  — it replaced the four hand-rolled menu copies). */
  private readonly dismissUnbinds: Array<() => void> = [];

  // --- process stats ----------------------------------------------
  /** `term://stats` samples, keyed by term id: the rail row's `N%` chip and
   *  its mem/subprocess tooltip. The hint bar's copy lives on the panel. */
  private readonly stats = new StatsStore();

  /** Click-time file opening, and the home dir path bases expand `~` with
   *  (null until `mount` has asked, or when the OS reports none). */
  private readonly files: FileOpenerApi;
  private home: string | null = null;

  /** Ctrl+click on a file path in a terminal: the panel flashes the
   *  returned message (a missing file, an editor that would not start). */
  private readonly openPath = (target: OpenPathTarget): Promise<string | null> =>
    openFileTarget(this.files, target);

  /** The same for a transcript, which has no flash surface: a failure
   *  becomes a toast instead. */
  private readonly openPathToast = async (target: OpenPathTarget): Promise<null> => {
    const message = await openFileTarget(this.files, target);
    if (message) this.showToast(message);
    return null;
  };

  constructor(opts: AppOptions) {
    this.api = typingSeen(opts.api ?? tauriApi, (id) => this.center.markWaitingRead(id));
    this.files = opts.files ?? tauriFileOpener;
    this.settings = opts.settings ?? settingsStore;
    this.agentTools = opts.agentTools ?? agentToolsStore;
    this.now = opts.now ?? Date.now;
    this.center = new NotifyCenter({ now: this.now });
    this.attention = new AttentionMerge<CenterEntry>(this.now);
    this.sources = opts.sources ?? sourcesStore;
    this.sourceActionsApi = opts.sourceActions ?? tauriSourceActions;
    this.stackJobsApi = opts.stackJobs ?? tauriStackJobs;
    this.automationApi = opts.automation ?? tauriAutomationApi;
    this.dataSafetyApi = opts.dataSafety ?? tauriDataSafety;
    this.viewsData = new SourceViewsData(this.sources, (change) => this.onSourceData(change));
    this.jobPanes = new JobPaneCloser({
      enabled: () => this.settings.get().closeSuccessfulJobPanes,
      closable: (termId) => this.jobPaneClosable(termId),
      close: (termId) => this.forceClosePanel(termId),
      say: (text) => this.showToast(text),
      warn: (text) => this.showToast(text, "warn"),
      setTimer: (fn, ms) => void setTimeout(fn, ms),
    });
    this.sources.subscribe?.((listing) => this.jobPanes.observe(listing.sources));
    this.root = opts.root;
    this.root.textContent = "";
    // The flex-row layout (rail | stack) lives on this class; without it the
    // stack collapses to height 0 and every panel is "hidden" (zero-size
    // host) forever — no acks, no resize, black pane (found on the
    // host; jsdom tests cannot see layout).
    this.root.classList.add("chappa-app");
    injectAppStyles();

    const rail = document.createElement("aside");
    rail.className = "chappa-rail";
    rail.setAttribute("aria-label", "Projects");
    this.rail = rail;
    // The activity bar: the views span every project, so they live here
    // rather than in one project's sidebar; the Projects tab is the sidebar.
    this.activityBar = new ActivityBar((tab) => this.selectTab(tab));

    // Project switcher dropdown + process section atop the rail.
    const projectBar = document.createElement("div");
    projectBar.className = "chappa-project-bar";
    this.switcher = document.createElement("button");
    this.switcher.className = "chappa-project-switcher";
    this.switcher.textContent = "Project…";
    // preventDefault keeps the hidden terminal textarea focused while the menu
    // toggles; the click still fires (this is the clickable that opens it).
    this.switcher.addEventListener("mousedown", (e) => e.preventDefault());
    this.switcher.addEventListener("click", () => this.toggleProjectMenu());
    this.projectMenu = document.createElement("div");
    this.projectMenu.className = "chappa-project-menu";
    this.projectMenu.style.display = "none";
    projectBar.append(this.switcher, this.projectMenu);
    // Capture-phase dismiss (the shared helper): a press inside the
    // menu must not hide it before the option's click can land. Preserved
    // drift: NO anchor exclusion (the switcher's press-while-open
    // close-then-reopen is long-standing) and NO Escape.
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.projectMenu.style.display !== "none",
        dismiss: () => this.hideProjectMenu(),
        inside: [this.projectMenu],
      }),
    );

    // ACTIVE section: the cross-project running/needs-attention
    // rows, first under the Workspace title. House header (uppercase muted +
    // hairline + right count, the chappa-subsection pattern); the list is
    // rebuilt behind the activeSig guard. The header stays even with no
    // rows: it carries the dashboard button.
    this.activeSection = document.createElement("section");
    this.activeSection.className = "chappa-active-section";
    const activeHeader = document.createElement("div");
    activeHeader.className = "chappa-subsection-header chappa-active-header";
    const activeLabel = document.createElement("span");
    // Section-OWN classes (styled identically): pinned tests reach
    // the TERMINALS subsection count via an unscoped ".chappa-subsection-count"
    // query, and this section renders before it in the DOM.
    activeLabel.className = "chappa-active-label";
    activeLabel.textContent = "ACTIVE";
    this.activeCount = document.createElement("span");
    this.activeCount.className = "chappa-active-count";
    this.activeCount.textContent = "0";
    this.activeNeedBtn = document.createElement("button");
    this.activeNeedBtn.type = "button";
    this.activeNeedBtn.className = "chappa-active-need";
    this.activeNeedBtn.title = "Show the first row that needs you";
    this.activeNeedBtn.hidden = true;
    this.activeNeedBtn.addEventListener("mousedown", (e) => e.preventDefault());
    this.activeNeedBtn.addEventListener("click", (e) => {
      // The header toggles the section; this press must not collapse it.
      e.stopPropagation();
      this.jumpToNeedingRow();
    });
    // The dashboard entry: the header-line square button every section
    // header uses for its action, with a grid glyph.
    this.dashboardBtn = document.createElement("button");
    this.dashboardBtn.type = "button";
    this.dashboardBtn.className = "chappa-dashboard-open";
    this.dashboardBtn.title = "Dashboard: every row of the open projects and the workspace";
    this.dashboardBtn.setAttribute("aria-label", "Dashboard");
    this.dashboardBtn.append(gridIcon());
    this.dashboardBtn.addEventListener("mousedown", (e) => e.preventDefault());
    this.dashboardBtn.addEventListener("click", () => this.toggleDashboard());
    activeHeader.append(activeLabel, this.activeNeedBtn, this.activeCount, this.dashboardBtn);
    this.activeList = document.createElement("div");
    this.activeList.className = "chappa-active-list";
    this.applyActiveRows(this.settings.get().activeRows);
    this.activeSection.append(activeHeader, this.activeList);
    makeCollapsibleSection({
      header: activeHeader,
      body: this.activeList,
      storageKey: "workspace.active",
      icon: "active",
    });

    // Collapsed open projects: one-line summary rows, kept above
    // the expanded project's full section.
    this.projectSummariesEl = document.createElement("div");
    this.projectSummariesEl.className = "chappa-project-summaries";
    this.projectFilterWrap = document.createElement("div");
    this.projectFilterWrap.className = "chappa-project-filter-wrap";
    this.projectFilterWrap.hidden = true;
    this.projectFilter = document.createElement("input");
    this.projectFilter.type = "search";
    this.projectFilter.className = "chappa-project-filter";
    this.projectFilter.placeholder = "Filter projects";
    this.projectFilter.setAttribute("aria-label", "Filter the open projects");
    this.projectFilter.spellcheck = false;
    this.projectFilter.addEventListener("input", () => this.renderProjectSummaries());
    this.projectFilter.addEventListener("keydown", (e) => this.onProjectFilterKey(e));
    // Left empty with nothing to reveal, the box goes once the person leaves it.
    this.projectFilter.addEventListener("blur", () => {
      if (!this.projectRowsPlan().filterBox) this.projectFilterWrap.hidden = true;
    });
    this.projectFilterWrap.append(this.projectFilter);
    this.projectRowsEl = document.createElement("div");
    this.projectRowsEl.className = "chappa-project-summary-rows";
    this.projectRowsEl.addEventListener("keydown", (e) => this.onProjectRowsKey(e));
    this.idleLine = document.createElement("button");
    this.idleLine.type = "button";
    this.idleLine.className = "chappa-project-idle-line";
    this.idleLine.hidden = true;
    this.idleLine.addEventListener("mousedown", (e) => e.preventDefault());
    this.idleLine.addEventListener("click", () => {
      this.showIdleProjects = !this.showIdleProjects;
      this.renderProjectSummaries();
    });
    this.projectSummariesEl.append(this.projectFilterWrap, this.projectRowsEl, this.idleLine);

    this.projectSection = document.createElement("section");
    this.projectSection.className = "chappa-project-section";
    this.projectSection.style.display = "none";
    this.projectBadgeEl = document.createElement("span");
    this.projectBadgeEl.className = "chappa-project-header-badge";
    this.projectNameEl = document.createElement("span");
    this.projectNameEl.className = "chappa-project-name";
    // COMMANDS subsection: the same house header as TERMINALS (its count
    // reads running/total) with the add affordance ON the header line, then
    // one card per command. Zero commands shows just the header.
    this.projectProcessesEl = document.createElement("div");
    this.projectProcessesEl.className = "chappa-project-processes";
    const cmdsHeader = document.createElement("div");
    cmdsHeader.className = "chappa-subsection-header";
    const cmdsLabel = document.createElement("span");
    cmdsLabel.className = "chappa-subsection-label";
    cmdsLabel.textContent = "COMMANDS";
    this.projectCmdCount = document.createElement("span");
    this.projectCmdCount.className = "chappa-subsection-count";
    this.projectCmdCount.textContent = "0/0";
    this.projectCmdAdd = document.createElement("button");
    this.projectCmdAdd.className = "chappa-process-add";
    this.projectCmdAdd.textContent = PLUS_GLYPH;
    this.projectCmdAdd.title = "Add a command to chappa.yml";
    this.projectCmdAdd.addEventListener("mousedown", (e) => e.preventDefault());
    this.projectCmdAdd.addEventListener("click", () => {
      if (this.expandedProjectId !== null) void this.onAddCommand(this.expandedProjectId);
    });
    cmdsHeader.append(cmdsLabel, this.projectCmdCount, this.projectCmdAdd);
    this.projectCmdList = document.createElement("div");
    this.projectCmdList.className = "chappa-project-term-list chappa-project-cmd-list";
    this.projectProcessesEl.append(cmdsHeader, this.projectCmdList);
    makeCollapsibleSection({
      header: cmdsHeader,
      body: this.projectCmdList,
      storageKey: "project.commands",
      icon: "commands",
    });
    const projectHeader = document.createElement("div");
    projectHeader.className = "chappa-project-header";
    projectHeader.title = `project header actions: ${shortcutLabel("Mod+Shift+S/A/P")}`;
    // Right-click the expanded project header for the project
    // context menu (Edit project… / Close project / Remove project…).
    projectHeader.addEventListener("contextmenu", (e) =>
      this.showProjectCtxMenu(e, this.expandedProjectId),
    );
    const headerActions = document.createElement("div");
    headerActions.className = "chappa-project-actions";
    const btnAuto = this.headerButton("S", "Start auto-starting");
    const btnAll = this.headerButton("A", "Start all");
    const btnStop = this.headerButton("P", "Stop all");
    btnAuto.addEventListener("click", () => void this.startAuto());
    btnAll.addEventListener("click", () => void this.startAll());
    btnStop.addEventListener("click", () => void this.stopAll());
    headerActions.append(btnAuto, btnAll, btnStop);
    // One line: the name, then the actions. The running/total count lives
    // on the COMMANDS header; the sync toggle and the notification-level
    // picker live in the Edit-project pane.
    projectHeader.append(this.projectBadgeEl, this.projectNameEl, headerActions);

    // TERMINALS subsection. The project section has a TERMINALS
    // subsection between the header/picker and the COMMANDS rows:
    // house section header (uppercase muted + hairline + right count) with the
    // add affordance ON the header line — a small `+` (and the profile `▾` if
    // cheap, same menu as the rail's) at the right of the TERMINALS header.
    // Deliberate (2026-08-15): the add affordances ride the
    // header line, NOT a separate '+ Add terminal' row.
    this.projectTermsEl = document.createElement("div");
    this.projectTermsEl.className = "chappa-project-terms";
    const termsHeader = document.createElement("div");
    termsHeader.className = "chappa-subsection-header";
    const termsLabel = document.createElement("span");
    termsLabel.className = "chappa-subsection-label";
    termsLabel.textContent = "TERMINALS";
    this.projectTermCount = document.createElement("span");
    this.projectTermCount.className = "chappa-subsection-count";
    this.projectTermCount.textContent = "0";
    const termsAdd = document.createElement("button");
    termsAdd.className = "chappa-project-term-add";
    termsAdd.textContent = PLUS_GLYPH;
    termsAdd.title = "New terminal in this project";
    termsAdd.addEventListener("mousedown", (e) => e.preventDefault());
    termsAdd.addEventListener("click", () => {
      this.hideProjectTermMenu();
      this.newProjectShell();
    });
    this.projectTermMenuBtn = document.createElement("button");
    this.projectTermMenuBtn.className = "chappa-project-term-more";
    this.projectTermMenuBtn.textContent = "▾";
    this.projectTermMenuBtn.title = "New project terminal from a shell profile";
    this.projectTermMenuBtn.addEventListener("mousedown", (e) => e.preventDefault());
    this.projectTermMenuBtn.addEventListener("click", () => this.toggleProjectTermMenu());
    this.projectTermMenu = document.createElement("div");
    this.projectTermMenu.className = "chappa-project-term-menu";
    this.projectTermMenu.style.display = "none";
    termsHeader.append(termsLabel, this.projectTermCount, termsAdd, this.projectTermMenuBtn, this.projectTermMenu);
    this.projectTermList = document.createElement("div");
    this.projectTermList.className = "chappa-project-term-list";
    this.projectTermsEl.append(termsHeader, this.projectTermList);
    makeCollapsibleSection({
      header: termsHeader,
      body: this.projectTermList,
      storageKey: "project.terminals",
      icon: "terminal",
    });
    // Same capture-phase dismiss as the rail's menu (shared helper).
    // Preserved drift: the ▾ toggle is anchor-excluded; no Escape.
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.projectTermMenu.style.display !== "none",
        dismiss: () => this.hideProjectTermMenu(),
        inside: [this.projectTermMenu, this.projectTermMenuBtn],
      }),
    );

    // "parse failed → all mutations disabled in UI with a visible
    // reason" — the reason sits right above the rows it disables.
    this.projectYmlErrorEl = document.createElement("div");
    this.projectYmlErrorEl.className = "chappa-project-yml-error";
    // AGENTS subsection: between the TERMINALS subsection and
    // SCRATCHPADS — agents nest under their project, where the work they
    // are doing lives. House header (uppercase muted +
    // hairline + right count) with the count reading running/total (`N/M`),
    // and the SAME New agent spawner the workspace header has — the
    // shared builder, its pick spawning with THIS project's id. Rendered even
    // at 0/0: discoverability is the point (could not find agent
    // creation today); zero rows under it, no empty-state text.
    this.projectAgentsEl = document.createElement("div");
    this.projectAgentsEl.className = "chappa-project-agents";
    const agentsHeader = document.createElement("div");
    agentsHeader.className = "chappa-subsection-header";
    const agentsLabel = document.createElement("span");
    agentsLabel.className = "chappa-subsection-label";
    agentsLabel.textContent = "AGENTS";
    this.projectAgentCount = document.createElement("span");
    this.projectAgentCount.className = "chappa-subsection-count";
    this.projectAgentCount.textContent = "0/0";
    // The section spawner names the project explicitly; the
    // workspace spawner keeps the fallback chain.
    const agentsSpawner = this.buildAgentSpawner((toolId) =>
      void this.spawnAgent(toolId, this.expandedProjectId),
    );
    this.projectAgentSpawner = agentsSpawner;
    agentsHeader.append(agentsLabel, this.projectAgentCount, agentsSpawner.btn, agentsSpawner.menu);
    this.projectAgentList = document.createElement("div");
    this.projectAgentList.className = "chappa-project-term-list";
    this.projectAgentsEl.append(agentsHeader, this.projectAgentList);
    makeCollapsibleSection({
      header: agentsHeader,
      body: this.projectAgentList,
      storageKey: "project.agents",
      icon: "agents",
    });
    // SCRATCHPADS subsection: below COMMANDS, same house header.
    this.scratchpads = new ScratchpadsSection({ api: opts.scratchpads, modalContainer: this.root });
    this.projectSection.append(
      projectHeader,
      this.projectTermsEl,
      this.projectYmlErrorEl,
      this.projectProcessesEl,
      this.projectAgentsEl,
      this.scratchpads.element,
    );

    const header = document.createElement("div");
    header.className = "chappa-rail-header";
    const headerLabel = document.createElement("span");
    headerLabel.className = "chappa-rail-header-label";
    headerLabel.textContent = "TERMINALS";
    this.railCount = document.createElement("span");
    this.railCount.className = "chappa-subsection-count";
    this.railCount.textContent = "0";
    // New-terminal affordances: the ＋ is today's behaviour (the
    // platform default shell, empty command); the ▾ offers the ENABLED shell
    // profiles. Disabled profiles never appear.
    const newTerm = document.createElement("button");
    newTerm.className = "chappa-new-term";
    newTerm.textContent = PLUS_GLYPH;
    newTerm.title = `New terminal (${shortcutLabel("Mod+Shift+T")})`;
    newTerm.addEventListener("mousedown", (e) => e.preventDefault());
    newTerm.addEventListener("click", () => {
      this.hideNewTermMenu();
      void this.newShell();
    });
    this.newTermMenuBtn = document.createElement("button");
    this.newTermMenuBtn.className = "chappa-new-term";
    this.newTermMenuBtn.textContent = "▾";
    this.newTermMenuBtn.title = "New terminal from a shell profile";
    this.newTermMenuBtn.addEventListener("mousedown", (e) => e.preventDefault());
    this.newTermMenuBtn.addEventListener("click", () => this.toggleNewTermMenu());
    this.newTermMenu = document.createElement("div");
    this.newTermMenu.className = "chappa-new-term-menu";
    this.newTermMenu.style.display = "none";
    // The workspace New agent spawner (it rides the workspace AGENTS header
    // built below): the ENABLED agent tools; a pick spawns a WORKSPACE agent
    // (no project, whichever project is expanded) with an empty prompt. Built
    // by the SHARED spawner builder — the project AGENTS section's spawner is
    // the other instance, and the scope it passes is the only difference.
    this.newAgentSpawner = this.buildAgentSpawner((toolId) => void this.launchWorkspaceAgent(toolId), () => {
      this.hideNewTermMenu();
    });
    header.append(headerLabel, this.railCount, newTerm, this.newTermMenuBtn, this.newTermMenu);
    this.toasts = document.createElement("div");
    this.toasts.className = "chappa-toast-stack";
    // Same capture-phase dismiss as the project menu (shared helper, task
    // 35). Preserved drift: the ▾ toggle is anchor-excluded; no Escape.
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.newTermMenu.style.display !== "none",
        dismiss: () => this.hideNewTermMenu(),
        inside: [this.newTermMenu, this.newTermMenuBtn],
      }),
    );

    this.railList = document.createElement("div");
    this.railList.className = "chappa-rail-list";
    // The workspace TERMINALS section (this `header` + the rail list below it)
    // folds like the project sections; it carries the same terminal icon.
    makeCollapsibleSection({
      header,
      body: this.railList,
      storageKey: "workspace.terminals",
      icon: "terminal",
    });

    // The workspace AGENTS subsection: the mirror of the project one. Every
    // agent that is not in the expanded project's section renders here as a
    // forest (children under their spawning parent); the header carries the
    // running/total count and the ＋ spawner built above.
    this.wsAgentsEl = document.createElement("div");
    this.wsAgentsEl.className = "chappa-workspace-agents";
    const wsAgentsHeader = document.createElement("div");
    wsAgentsHeader.className = "chappa-subsection-header";
    const wsAgentsLabel = document.createElement("span");
    wsAgentsLabel.className = "chappa-subsection-label";
    wsAgentsLabel.textContent = "AGENTS";
    this.wsAgentCount = document.createElement("span");
    this.wsAgentCount.className = "chappa-subsection-count";
    this.wsAgentCount.textContent = "0/0";
    wsAgentsHeader.append(wsAgentsLabel, this.wsAgentCount, this.newAgentSpawner.btn, this.newAgentSpawner.menu);
    this.wsAgentList = document.createElement("div");
    this.wsAgentList.className = "chappa-project-term-list chappa-workspace-agent-list";
    this.wsAgentsEl.append(wsAgentsHeader, this.wsAgentList);
    makeCollapsibleSection({
      header: wsAgentsHeader,
      body: this.wsAgentList,
      storageKey: "workspace.agents",
      icon: "agents",
    });

    // The activity bar's foot: the review hint, the gear, the bell.
    const footer = this.activityBar.footer;
    this.reviewHint = document.createElement("button");
    this.reviewHint.type = "button";
    this.reviewHint.className = "chappa-views-hint";
    this.reviewHint.hidden = true;
    this.reviewHint.title = "Review what a new source asks for in Settings ▸ Sources";
    this.reviewHint.addEventListener("mousedown", (e) => e.preventDefault());
    this.reviewHint.addEventListener("click", () => this.openSettings("sources"));
    this.gear = document.createElement("button");
    this.gear.className = "chappa-rail-gear";
    this.gear.title = "Settings";
    const gearGlyph = document.createElement("span");
    gearGlyph.textContent = "⚙";
    const gearLabel = document.createElement("span");
    gearLabel.textContent = "Settings";
    this.gear.append(gearGlyph, gearLabel);
    this.gear.addEventListener("mousedown", (e) => e.preventDefault());
    this.gear.addEventListener("click", () => this.toggleSettings());
    // The notification bell + unread count, NEXT TO the gear.
    this.bellBtn = document.createElement("button");
    this.bellBtn.className = "chappa-notify-bell";
    this.bellBtn.title = "Notifications";
    const bellGlyph = document.createElement("span");
    bellGlyph.append(bellIcon());
    this.bellCount = document.createElement("span");
    this.bellCount.className = "chappa-notify-bell-count";
    this.bellCount.style.display = "none";
    this.bellBtn.append(bellGlyph, this.bellCount);
    this.bellBtn.addEventListener("mousedown", (e) => e.preventDefault());
    this.bellBtn.addEventListener("click", () => this.toggleDrawer());
    footer.append(this.reviewHint, this.gear, this.bellBtn);

    // The workspace COMMANDS subsection. House header DIRECTLY ABOVE
    // the workspace TERMINALS section (label + count + the header-line add
    // button), then the command-card rows. Zero rows still
    // shows just the header — no empty-state text (same rule as TERMINALS).
    this.wsCmdsEl = document.createElement("div");
    this.wsCmdsEl.className = "chappa-project-terms chappa-workspace-cmds";
    const wsHeader = document.createElement("div");
    wsHeader.className = "chappa-subsection-header";
    const wsLabel = document.createElement("span");
    wsLabel.className = "chappa-subsection-label";
    wsLabel.textContent = "COMMANDS";
    this.wsCmdCount = document.createElement("span");
    this.wsCmdCount.className = "chappa-subsection-count";
    this.wsCmdCount.textContent = "0";
    const wsAdd = document.createElement("button");
    wsAdd.className = "chappa-workspace-cmd-add";
    wsAdd.textContent = PLUS_GLYPH;
    wsAdd.title = "Add a workspace command";
    wsAdd.addEventListener("mousedown", (e) => e.preventDefault());
    wsAdd.addEventListener("click", () => void this.addWorkspaceCommand());
    wsHeader.append(wsLabel, this.wsCmdCount, wsAdd);
    this.wsCmdList = document.createElement("div");
    this.wsCmdList.className = "chappa-project-term-list chappa-workspace-cmd-list";
    this.wsCmdsEl.append(wsHeader, this.wsCmdList);
    makeCollapsibleSection({
      header: wsHeader,
      body: this.wsCmdList,
      storageKey: "workspace.commands",
      icon: "commands",
    });

    // The workspace block's group title: the workspace COMMANDS + TERMINALS
    // sections sit under it, set off from the expanded project's sections.
    const wsGroupHeader = document.createElement("div");
    wsGroupHeader.className = "chappa-workspace-header";
    wsGroupHeader.textContent = "Workspace";
    this.wsGroupHeader = wsGroupHeader;

    // Two parts, each scrolling on its own: the projects part (picker bar,
    // summary rows, the expanded project) and the Workspace part under its
    // title: ACTIVE first (the cross-project overview), then COMMANDS
    // directly ABOVE the workspace TERMINALS header (`header`) and its rail
    // list, then AGENTS. A project with many commands or terminals scrolls
    // inside its own part instead of pushing the Workspace block off the end.
    // Which parts show and their order are settings (applied live).
    this.railSplit = new RailSplit({
      projectsHead: projectBar,
      projects: [this.projectSummariesEl, this.projectSection],
      workspace: [wsGroupHeader, this.activeSection, this.wsCmdsEl, header, this.railList, this.wsAgentsEl],
    });
    this.applySidebarLayout(this.settings.get());
    rail.append(this.railSplit.el);
    // The sidebar's sections, each its own block: the order they are drawn
    // in is a setting, changed by dragging a header or from its menu.
    const scratchpadsHeader = this.scratchpads.element.querySelector<HTMLElement>(".chappa-subsection-header")!;
    this.sidebarSections.push(
      { id: "workspace.active", header: activeHeader, els: [this.activeSection] },
      { id: "workspace.commands", header: wsHeader, els: [this.wsCmdsEl] },
      { id: "workspace.terminals", header, els: [header, this.railList] },
      { id: "workspace.agents", header: wsAgentsHeader, els: [this.wsAgentsEl] },
      { id: "project.terminals", header: termsHeader, els: [this.projectTermsEl] },
      // The parse-error line stays right above the commands it disables.
      { id: "project.commands", header: cmdsHeader, els: [this.projectYmlErrorEl, this.projectProcessesEl] },
      { id: "project.agents", header: agentsHeader, els: [this.projectAgentsEl] },
      { id: "project.scratchpads", header: scratchpadsHeader, els: [this.scratchpads.element] },
    );
    for (const group of ["workspace", "project"]) {
      const sections = this.sidebarSections.filter((s) => sectionGroup(s.id) === group);
      this.sectionSorters.push(
        new SectionSorter({
          sections: () => sections,
          onMove: (id, beforeId) => this.moveSidebarSection(id, beforeId),
          menuHost: this.root,
        }),
      );
    }
    this.sidebarGrip = new SidebarResizer({
      sidebar: rail,
      side: () => this.settings.get().sidebarSide,
      width: () => this.settings.get().sidebarWidth,
      commit: (px) => void this.settings.update({ sidebarWidth: px }),
    });

    this.stack = document.createElement("main");
    this.stack.className = "chappa-stack";
    // First in the column, so it sits above whichever panel is showing and
    // the panel shrinks under it rather than being covered.
    this.frozenStrip = new FrozenStrip();
    this.stack.appendChild(this.frozenStrip.el);
    this.stackEmpty = document.createElement("div");
    this.stackEmpty.className = "chappa-stack-empty";
    this.stackEmpty.hidden = true;
    this.stack.appendChild(this.stackEmpty);

    // The per-command context menu. Built once, reused by every row;
    // it lives in the app root (not document.body) so it tears down with the
    // app and cannot outlive it.
    this.rowMenu = document.createElement("div");
    this.rowMenu.className = "chappa-row-menu";
    // Inline display is the source of truth for open/closed (the project- and
    // new-terminal-menu convention); the class rule is only the initial paint.
    this.rowMenu.style.display = "none";
    // The command-row context menu, in this order (completes it):
    // Start · Add to favorites
    // · Copy command · [Clear output — no reset command exposed, omitted] ·
    // Disable automatic renaming · "Lesser used" · Notification level ▸ · Edit
    // command… · Add ▸ · Duplicate to ▸ · Duplicate all commands to ▸ ·
    // Delete command "<name>".
    this.rowMenuPrimary = this.rowMenuItem("Start");
    // Built here, placed after the primary item only while the command is
    // live (see showRowMenu).
    this.rowMenuForce = this.rowMenuItem("Force stop");
    this.rowMenuForce.classList.add("chappa-row-menu-force");
    this.rowMenuForce.remove();
    this.rowMenuFavorite = this.rowMenuItem("Add to favorites");
    this.rowMenuFavorite.classList.add("chappa-row-menu-favorite");
    this.rowMenuCopy = this.rowMenuItem("Copy command");
    this.rowMenuRename = this.rowMenuItem("Disable automatic renaming");
    this.rowMenuRename.classList.add("chappa-row-menu-rename");
    const lesser = document.createElement("div");
    lesser.className = "chappa-row-menu-label";
    lesser.textContent = "Lesser used";
    this.rowMenu.appendChild(lesser);
    this.rowSubmenuParent = document.createElement("div");
    this.rowSubmenuParent.className = "chappa-row-submenu-parent";
    const subToggle = this.rowMenuItem("Notification level ▸", this.rowSubmenuParent);
    subToggle.classList.add("chappa-row-submenu-toggle");
    this.rowSubmenu = document.createElement("div");
    this.rowSubmenu.className = "chappa-row-submenu";
    this.rowSubmenuParent.appendChild(this.rowSubmenu);
    this.rowMenu.appendChild(this.rowSubmenuParent);
    // Hover OR click opens the submenu: hover is the pointer path, and a
    // click is the keyboard-less fallback and what jsdom can drive.
    this.rowSubmenuParent.addEventListener("mouseenter", () => this.openRowSubmenu());
    subToggle.addEventListener("click", () => this.openRowSubmenu());
    this.rowMenuEdit = this.rowMenuItem("Edit command…");
    this.rowMenuEdit.classList.add("chappa-row-menu-edit");
    [this.rowAddParent, this.rowAddSub] = this.rowSubmenuPair("Add ▸", "chappa-row-add");
    [this.rowDupParent, this.rowDupSub] = this.rowSubmenuPair("Duplicate to ▸", "chappa-row-dup");
    [this.rowDupAllParent, this.rowDupAllSub] = this.rowSubmenuPair(
      "Duplicate all commands to ▸",
      "chappa-row-dup-all",
    );
    this.rowMenuDelete = this.rowMenuItem("Delete command");
    this.rowMenuDelete.classList.add("chappa-row-menu-delete");
    this.rowMenuPrimary.addEventListener("click", () => this.onRowMenuPrimary());
    this.rowMenuForce.addEventListener("click", () => this.onRowMenuForce());
    this.rowMenuFavorite.addEventListener("click", () => this.onRowMenuFavorite());
    this.rowMenuCopy.addEventListener("click", () => void this.onRowMenuCopy());
    this.rowMenuRename.addEventListener("click", () => this.onRowMenuRename());
    this.rowMenuEdit.addEventListener("click", () => void this.onRowMenuEdit());
    this.rowMenuDelete.addEventListener("click", () => void this.onRowMenuDelete());
    // Capture-phase dismiss with the inside-guard (shared helper):
    // a press INSIDE the menu (submenu included — a descendant) must not hide
    // it before the item's click can land. This copy is one of the two WITH
    // Escape (preserved drift).
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.rowMenu.style.display !== "none",
        dismiss: () => this.hideRowMenu(),
        inside: [this.rowMenu],
        escape: true,
      }),
    );

    // The project context menu: right-click the expanded project
    // header or a collapsed summary row. Three entries IN ORDER (the
    // a fuller menu — Commands/Add/Go to… — is out of
    // scope): Edit project…, Close project, Remove project…. A CLOSED
    // project (its badge in the badge bar) gets Open, Edit project…, Remove
    // from list… instead: nothing to close, and removing it stops nothing.
    // The same capture-phase dismiss with Escape as the command-row menu,
    // anchored to the one surface.
    this.projectCtxMenu = document.createElement("div");
    this.projectCtxMenu.className = "chappa-row-menu chappa-project-ctx";
    this.projectCtxMenu.style.display = "none";
    this.projectCtxOpen = this.rowMenuCtxItem("Open");
    this.projectCtxEdit = this.rowMenuCtxItem("Edit project…");
    this.projectCtxClose = this.rowMenuCtxItem("Close project");
    this.projectCtxRemove = this.rowMenuCtxItem("Remove project…");
    this.projectCtxRemove.classList.add("chappa-project-ctx-remove");
    this.projectCtxOpen.addEventListener("click", () => this.onProjectCtxOpen());
    this.projectCtxEdit.addEventListener("click", () => this.onProjectCtxEdit());
    this.projectCtxClose.addEventListener("click", () => this.onProjectCtxClose());
    this.projectCtxRemove.addEventListener("click", () => this.onProjectCtxRemove());
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.projectCtxMenu.style.display !== "none",
        dismiss: () => this.hideProjectCtxMenu(),
        inside: [this.projectCtxMenu],
        escape: true,
      }),
    );

    // Window focus: half of the focused-terminal rule. jsdom fires
    // both events, so the tests drive the real path.
    if (typeof document !== "undefined" && typeof document.hasFocus === "function") {
      this.windowFocused = document.hasFocus();
    }
    window.addEventListener("focus", this.onWindowFocus);
    window.addEventListener("blur", this.onWindowBlur);
    // A desktop app never shows the webview's browser menu (Back / Refresh /
    // Print / Inspect — hit on a rail row, seen on the host).
    // Custom menus (terminal pane, command rows) preventDefault at their own
    // targets; this catches everywhere else. Text fields keep the native
    // menu (right-click copy/paste); devtools stays on F12 in dev builds.
    document.addEventListener("contextmenu", this.suppressNativeMenu);

    // The REDUCED workspace-command context menu — Start, Stop,
    // Edit command…, Copy command, Delete command. NO favorites, notification
    // level, YML badge, rename or Duplicate-to (a reduced subset). One
    // reused element, like rowMenu.
    this.wsCmdMenu = document.createElement("div");
    this.wsCmdMenu.className = "chappa-row-menu chappa-ws-cmd-menu";
    this.wsCmdMenu.style.display = "none";
    const wsStart = this.wsCmdMenuItem("Start", "chappa-ws-cmd-start");
    const wsStop = this.wsCmdMenuItem("Stop", "chappa-ws-cmd-stop");
    const wsEdit = this.wsCmdMenuItem("Edit command…", "chappa-ws-cmd-edit");
    const wsCopy = this.wsCmdMenuItem("Copy command", "chappa-ws-cmd-copy");
    const wsDelete = this.wsCmdMenuItem("Delete command", "chappa-ws-cmd-delete");
    const wsTarget = (): WorkspaceCommandRow | null =>
      this.wsCmdMenuFor ? (this.wsCmds.get(this.wsCmdMenuFor) ?? null) : null;
    wsStart.addEventListener("click", () => {
      const r = wsTarget();
      this.hideWsCmdMenu();
      if (r) void this.startWorkspace(r.name);
    });
    wsStop.addEventListener("click", () => {
      const r = wsTarget();
      this.hideWsCmdMenu();
      if (r) void this.stopWorkspace(r.name);
    });
    wsEdit.addEventListener("click", () => {
      const r = wsTarget();
      this.hideWsCmdMenu();
      if (r) void this.editWorkspaceCommand(r.name);
    });
    wsCopy.addEventListener("click", () => {
      const r = wsTarget();
      this.hideWsCmdMenu();
      if (r) this.copyWorkspaceCommand(r);
    });
    wsDelete.addEventListener("click", () => {
      const r = wsTarget();
      this.hideWsCmdMenu();
      if (r) void this.deleteWorkspaceCommand(r.name);
    });
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.wsCmdMenu.style.display !== "none",
        dismiss: () => this.hideWsCmdMenu(),
        inside: [this.wsCmdMenu],
      }),
    );

    // The agent row menu: same element class and dismiss (with Escape) as
    // the command-row menu; its items are rebuilt per open (showAgentMenu).
    this.agentMenu = document.createElement("div");
    this.agentMenu.className = "chappa-row-menu chappa-agent-menu";
    this.agentMenu.style.display = "none";
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => this.agentMenu.style.display !== "none",
        dismiss: () => this.hideAgentMenu(),
        inside: [this.agentMenu],
        escape: true,
      }),
    );

    // The project tiles, atop the Projects sidebar: built once, repainted
    // with the switcher (renderProjectBar).
    this.badgeBar = document.createElement("div");
    this.badgeBar.className = "chappa-badge-bar";
    this.badgeBar.setAttribute("role", "group");
    this.badgeBar.setAttribute("aria-label", "Project tiles");
    // One line of tiles that scrolls sideways, with an arrow at each end
    // while more tiles are out of view.
    this.tileScroller = makeHScroller("Projects");
    this.badgeBarList = this.tileScroller.track;
    this.badgeBarList.classList.add("chappa-badge-bar-list");
    const barAdd = document.createElement("button");
    barAdd.type = "button";
    barAdd.className = "chappa-badge-bar-add";
    barAdd.textContent = PLUS_GLYPH;
    barAdd.title = "Add project…";
    barAdd.addEventListener("mousedown", (e) => e.preventDefault());
    barAdd.addEventListener("click", () => void this.addProjectFlow());
    this.badgeBar.append(this.tileScroller.el, barAdd);
    // Pinned atop the projects part (above the picker bar): hidden with it.
    this.railSplit.part("projects").prepend(this.badgeBar);

    this.root.append(
      this.activityBar.el,
      rail,
      // Right after the sidebar: the stylesheet hides it with a hidden
      // sidebar by that adjacency.
      this.sidebarGrip.el,
      this.stack,
      this.rowMenu,
      this.projectCtxMenu,
      this.wsCmdMenu,
      this.agentMenu,
      this.toasts,
    );
    this.applyWindowLayout(this.settings.get());
    window.addEventListener("resize", this.onWindowResize);
    // Banner stack: bottom-right INSIDE the window, in the app root
    // so it tears down with the app. The drawer is built lazily on first open.
    this.banners = new NotifyBanners({
      container: this.root,
      onFocus: (entry) => this.focusCenterEntry(entry),
      onOpenCenter: () => this.openDrawer(),
      projectLabel: (id) => this.projectLabel(id),
    });
    this.unsubscribeCenter = this.center.subscribe(() => this.updateBellBadge());
    // Notices are read again whenever the sources listing moves (every
    // `term://sources` event reloads it, a `notices` one included): a
    // source raising, changing or withdrawing one, or losing its trust.
    this.notices = new NoticesController({
      list: async () => (ipc.inTauri() ? ipc.listNotices() : []),
      runAction: (n) => this.runNoticeAction(n),
      openSettings: (page) => this.openSettings(page),
      container: this.toasts,
    });
    // A source's warnings and errors stand in the bell while they hold, and
    // those asking the person to act are Needs you rows.
    this.notices.subscribe(() => {
      syncNoticeBell(this.center, this.notices.active);
      this.renderNeedsYou();
    });
    this.unsubscribeNotices = this.sources.subscribe?.(() => void this.notices.refresh()) ?? null;
    this.brokerAsks = opts.brokerAsks ?? appBrokerAsks;
    const offNew = this.brokerAsks.onNew((ask) => this.noteBrokerAsk(ask));
    // The waiting calls are Needs you rows: the list changing repaints it.
    const offList = this.brokerAsks.subscribe(() => this.renderNeedsYou());
    this.unsubscribeBroker = () => {
      offNew();
      offList();
    };
    // In-app modals, never the webview's native dialogs — those render the
    // origin ("localhost:5173 says") and ignore the app palette entirely.
    this.confirmClose =
      opts.confirm ??
      ((name) => confirmDialog(`Close terminal "${name}"?`, { okLabel: "Close" }));
    this.confirmTrust =
      opts.confirmProjectTrust ??
      ((prompt, slot) =>
        trustDialog(
          "Trust this project's commands? Trusting covers everything listed below, exactly as written; " +
            "what runs automatically then starts without asking.",
          { kind: "file", data: prompt },
          { okLabel: "Run", signal: slot?.signal, notice: slot?.changedAgain ? CHANGED_AGAIN_TEXT : undefined },
        ));
    this.staleTrustGraceMs = opts.staleTrustGraceMs ?? 1500;
    this.confirmProjectClose =
      opts.confirmProjectClose ??
      ((name, running) =>
        confirmDialog(
          `Close project "${name}"? This stops:\n\n${running.join("\n")}`,
          { okLabel: "Close" },
        ));
    this.confirmProjectRemove =
      opts.confirmProjectRemove ??
      ((name, running) =>
        confirmDialog(
          `Remove project "${name}" from chappa-ai?\n\nThe folder and its ` +
            `chappa.yml stay on disk. Removed with the project: its command ` +
            `and agent records and their run history, what its sources kept, ` +
            `and its trust, favorites and notification levels.` +
            (running.length > 0 ? `\n\nThis stops:\n${running.join("\n")}` : ""),
          { okLabel: "Remove" },
        ));
    this.clipboardGate = new ClipboardGate({
      mode: () => this.settings.get().clipboardWrites,
      confirm:
        opts.confirmClipboardWrite ??
        ((label, preview, chars, multiline) =>
          // Deny holds focus and a stray Enter denies: this prompt can open
          // while the user is typing into the terminal that caused it.
          choiceDialog<ClipboardAnswer>(
            `The terminal "${label}" wants to set the clipboard to:\n\n${preview}\n\n` +
              `(${chars} characters; ␣ is a space, ␊ a line break.)` +
              (multiline
                ? " It is more than one line: pasted into a shell, every line runs."
                : "") +
              `\n\nAllow and Deny hold for this terminal until it closes; ` +
              `text of more than one line always asks again.`,
            { label: "Deny", value: "deny" },
            [
              { label: "Allow once", value: "once" },
              { label: "Allow", value: "always" },
            ],
          )),
      write: opts.writeClipboard ?? ((text) => ipc.writeClipboardText(text)),
      notice: (message) => this.showToast(message),
    });
    this.canBrowseDirectories = opts.canBrowseDirectories ?? ipc.inTauri();
    this.promptAddProject =
      opts.promptAddProject ?? ((browse) => addProjectDialog({ browse }));
    this.promptCommand =
      opts.promptCommand ?? ((initial, title) => commandDialog(initial, { title }));
    this.promptWorkspaceCommand =
      opts.promptWorkspaceCommand ??
      ((initial, title) =>
        commandDialog(initial, { title, workdirHint: "absolute path (or empty for home)" }));
    this.confirmDeleteCommand =
      opts.confirmDeleteCommand ??
      // No "from chappa.yml": the definition may live in the
      // native store or workspace.json — naming the yml was wrong for both.
      ((name) =>
        confirmDialog(`Delete command "${name}"?`, { okLabel: "Delete" }));
    this.promptAgentName =
      opts.promptAgentName ??
      ((current) => promptDialog("Rename agent", { value: current, okLabel: "Rename" }));
    this.confirmRemoveAgent =
      opts.confirmRemoveAgent ??
      ((name, live) =>
        confirmDialog(
          `Remove agent "${name}"? Its run history goes with it.` +
            (live ? "\n\nIt is running and will be stopped." : ""),
          { okLabel: "Remove" },
        ));
    this.showError =
      opts.showError ?? (async (message) => void (await confirmDialog(message, { okLabel: "OK" })));
    this.confirmResumeAll =
      opts.confirmResumeAll ??
      ((message) =>
        choiceDialog<boolean>(message, { label: "Not now", value: false }, [{ label: "Resume all", value: true }]));
    this.programRetryMs = opts.programRetryMs ?? 4_000;
    this.chooseSession =
      opts.chooseSession ??
      ((message, sessions) =>
        choiceDialog<string | null>(
          message,
          { label: "Cancel", value: null },
          sessions.slice(0, SESSION_CHOICES).map((s) => ({ label: sessionChoiceLabel(s, this.now()), value: s.session_id })),
        ));
    this.confirmWorkspaceRename =
      opts.confirmWorkspaceRename ??
      ((message) => confirmDialog(message, { okLabel: "Rename", safeDefault: true }));
    this.renameWorkspaceFile = opts.renameWorkspaceFile ?? (() => ipc.renameWorkspaceFile());
    this.workItemProjects = opts.workItemProjects ?? tauriWorkItemProjects;
  }

  /**
   * Run one modal dialog under `key`, ignoring a re-entrant request for the
   * same key while the first is still on screen. Resolves null for the ignored
   * call — a null answer means "no decision was taken", which every caller
   * treats as "do nothing".
   */
  private async ask<T>(key: string, run: () => Promise<T>): Promise<T | null> {
    if (this.pendingDialogs.has(key)) return null;
    this.pendingDialogs.add(key);
    try {
      return await run();
    } finally {
      this.pendingDialogs.delete(key);
    }
  }

  /**
   * A project's trust prompt for `content` (the hash it was built from). A
   * prompt open for other content of the same project is replaced; one open
   * for this content keeps the decision (null here). "superseded": a newer
   * prompt took over — the caller sends nothing.
   */
  private askProjectTrust(id: number, content: string, prompt: ipc.TrustPromptData): Promise<TrustAnswer | null> {
    return this.trustSlots.ask(`trust:${id}`, content, (slot) => this.confirmTrust(prompt, slot));
  }

  /**
   * A trust answer the backend refused. "Changed after the prompt was
   * shown" needs no dialog: when newer content was (or is about to be)
   * asked about, that prompt already asks again; otherwise a toast says it,
   * never a modal that could land behind another one. Any other refusal goes
   * to `other` (null: say nothing).
   */
  private async trustRefused(
    key: string,
    content: string,
    err: unknown,
    other: ((message: string) => Promise<void>) | null,
  ): Promise<void> {
    if (!isStaleTrust(err)) {
      if (other) await other(errorText(err));
      return;
    }
    if (this.trustSlots.hasNewer(key, content)) return;
    // The change that made the answer stale is usually on its way as a
    // reload: give its prompt a moment to arrive before saying anything.
    if (this.staleTrustGraceMs > 0) await new Promise((r) => setTimeout(r, this.staleTrustGraceMs));
    if (this.trustSlots.hasNewer(key, content)) return;
    this.showToast(`${errorText(err)}.`, "warn");
  }

  /** Start the app: project switcher + event wiring + keyboard listener.
   *  BLANK START: no shell is auto-spawned — the app opens with an
   *  empty stack and the rail affordances. Only the stored `auto_start`
   *  workspace commands spawn, each with its own frames channel. */
  async mount(): Promise<void> {
    this.wireEvents();
    window.addEventListener("keydown", this.onWindowKeydown);
    // Capture phase: the hotkey is the app's, so a focused terminal never
    // receives it.
    window.addEventListener("keydown", this.onWorkTextHotkey, true);
    // Settings load ONCE, before the first spawn: a panel built at the
    // default font and re-measured a beat later would make ConPTY
    // reflow-repaint its first prompt row (the host-run bug).
    await this.startSettings();
    // Before any panel exists: every path base is computed once, at spawn.
    this.home = await this.files.homeDir().catch(() => null);
    await this.loadProjects();
    // The stored records first, so the adoption below binds each live
    // terminal to its record's row instead of adding a second one.
    await this.loadRecords();
    // After projects load, adopt every live terminal the app does
    // not already know (backend spawns that happened while the app was closed
    // or reloading — the vite-reload orphan / parked item).
    await this.reconcileAdoption();
    await this.loadWorkspaceCommands();
    // The workspace file before the auto-starts: its trusted auto-start
    // commands start with the app-only ones, and all of them before the
    // open project is restored.
    await this.checkWorkspaceFile();
    await this.startAutoStartWorkspace();
    // The source views follow the listing from here on; Needs you is in the
    // rail from the first paint, the other views as sources appear.
    this.viewsData.start();
    void this.sources.load();
    void this.sources.listen();
    void this.notices.refresh();
    void this.startDataSafety();
    void this.startAutomation();
    this.restoreNav();
    void this.offerResumeAll();
  }

  /** After the app quit or crashed with agents running: offer, once per
   *  start, to resume the ones that can be continued exactly (see
   *  `resumeCandidates`). Every agent offered is remembered whatever the
   *  answer, so the same ones are never offered again. */
  private async offerResumeAll(): Promise<void> {
    if (this.resumeOfferDone) return;
    this.resumeOfferDone = true;
    const candidates = resumeCandidates(
      this.records.values(),
      (recordId) => {
        const rec = this.records.get(recordId);
        return rec ? this.resumeFacts(rec).canResume : false;
      },
      readOffered(),
    );
    if (candidates.length === 0) return;
    rememberOffered(candidates.map((c) => c.runUuid));
    const yes = await this.ask("resume-all", () => this.confirmResumeAll(resumeOfferMessage(candidates)));
    if (!yes) return;
    for (const c of candidates) {
      // Started meanwhile (by hand, or from elsewhere): nothing to resume.
      if (this.liveTermOf(c.recordId) !== null) continue;
      await this.startRecordRow(c.recordId, { resume: true, sessionId: c.sessionId });
    }
  }

  /** Whether the app can list the sessions of `rec`'s tool for its folder:
   *  a claude tool running on the host as the person. */
  private canPickSession(rec: RecordRow): boolean {
    const tool = rec.agent ? this.agentTools.byId(rec.agent.toolId) : undefined;
    return (
      this.api.agentSessions !== undefined &&
      tool?.tool_type === "claude" &&
      tool.runtime.kind === "host" &&
      !tool.run_as
    );
  }

  /** Before a resume with no session named: when the record's saved id is
   *  missing, or is not among the sessions its tool keeps for the folder,
   *  ask which one to continue. Answers the picked id, `undefined` when no
   *  question was needed (the resume goes on as asked), or null when it
   *  was cancelled or there was nothing to pick. Only an id from the list
   *  is ever passed on; the resume checks its shape again. */
  private async pickSession(rec: RecordRow): Promise<string | null | undefined> {
    const list = this.api.agentSessions;
    if (!list) return undefined;
    let dto: ipc.AgentSessionsDto;
    try {
      dto = await list(rec.recordId);
    } catch {
      return undefined;
    }
    const name = recordLabel(rec);
    if (dto.saved === null && (!dto.listable || dto.sessions.length === 0)) {
      await this.showError(`"${name}" has no saved session, and none of its tool's sessions were found for its folder.`);
      return null;
    }
    if (!needsSessionPicker(dto)) return undefined;
    const message =
      dto.saved === null
        ? `"${name}" has no saved session. Choose the conversation to continue:`
        : `The session "${name}" saved (…${dto.saved.slice(-8)}) is not among its tool's sessions for this folder. Choose the conversation to continue:`;
    const choice = await this.ask(`pick-session:${rec.recordId}`, () => this.chooseSession(message, dto.sessions));
    if (!choice) return null;
    return dto.sessions.some((s) => s.session_id === choice) ? choice : null;
  }

  /** Come back where the last run left off: its tab selected and, as the
   *  At launch setting says, its project shown (opened without starting
   *  anything) or re-opened. A project with live terminals after a reload is
   *  left for the user to expand: opening it again would reset its runtime
   *  and stop them. */
  private restoreNav(): void {
    const mode = this.settings.get().atLaunch;
    const id = readNavProject();
    if (mode !== "nothing" && id !== null && this.projects.has(id) && this.expandedProjectId === null) {
      const live = [...this.entries.values()].some((e) => this.centerAttribution(e).projectId === id);
      if (this.openProjects.has(id)) this.expandProject(id);
      else if (!live) void this.openProject(id, mode === "select-last");
    }
    const tab = readNavTab();
    if (tab !== null && tab !== "projects" && this.tabViews().includes(tab)) this.openSourceView(tab);
    this.renderRailViews();
  }

  /** Follow what data safety holds back: the state now, then every change.
   *  Without a backend (a test with no seam) it stays empty. */
  /** Follow the automation engine: every change it announces is read
   *  afresh. Without one (a build or test with no engine) the tab shows no
   *  runs and nothing else changes. */
  private async startAutomation(): Promise<void> {
    try {
      await this.automationApi.listen(() => void this.loadAutomation());
    } catch {
      // No change events: the first read, Refresh and each action still read.
    }
    await this.loadAutomation();
  }

  /** Read the runs, then repaint what shows them: the tab, its page, the
   *  gates in Needs you and the chips on Work and PR rows. A failed read
   *  keeps the last answer on screen beside the error. */
  private async loadAutomation(): Promise<void> {
    const seq = ++this.automationSeq;
    let next: RunsLoad;
    try {
      const data = await this.automationApi.runs();
      next = {
        status: "ready",
        data: {
          stopped: data?.stopped === true,
          runs: Array.isArray(data?.runs) ? data.runs : [],
          missed: Array.isArray(data?.missed) ? data.missed : [],
          intakeProblem: typeof data?.intakeProblem === "string" ? data.intakeProblem : null,
        },
        asOf: this.now(),
      };
    } catch (e) {
      const prev = this.automationLoad;
      next = engineMissing(e)
        ? { status: "missing" }
        : {
            status: "error",
            message: e instanceof Error ? e.message : String(e),
            data: prev.status === "ready" || prev.status === "error" ? prev.data : null,
            asOf: prev.status === "ready" || prev.status === "error" ? prev.asOf : null,
          };
    }
    if (seq !== this.automationSeq) return;
    this.automationLoad = next;
    this.automationLinks = new RunLinks(loadedRuns(next));
    this.automationView?.update(next);
    this.renderSourceViews();
  }

  /** An action on a run, as of the revision its page showed; a refusal is
   *  said and the runs are read again either way. */
  private async automationAct(run: AutomationRunDto, action: RunActionDto): Promise<void> {
    try {
      await this.automationApi.act(run.id, run.revision, action);
    } catch (e) {
      this.showToast(`The automation run did not take that: ${e instanceof Error ? e.message : String(e)}`, "error");
      throw e;
    } finally {
      void this.loadAutomation();
    }
  }

  /** A person's action on a draft: a refusal is said, and the runs are read
   *  again either way. */
  private async automationDraft(what: string, go: () => Promise<unknown>): Promise<void> {
    try {
      await go();
    } catch (e) {
      const text = e instanceof Error ? e.message : String(e);
      if (!text.includes("cancelled")) this.showToast(`Could not ${what} the draft: ${text}`, "error");
      throw e;
    } finally {
      void this.loadAutomation();
    }
  }

  /** Post a draft as the person: the app's preview of exactly what goes
   *  (the forge call and text, or the branch and files a push commits),
   *  their confirmation, a second one when the item changed since it was
   *  made, then the post (a push asks for the security key). */
  private async automationDraftPost(run: AutomationRunDto, d: DraftDto): Promise<void> {
    await this.automationDraft("post", async () => {
      const p = await ipc.automationDraftPreview(d.id);
      let text: string;
      let digest: string | null = null;
      if (p.kind === "push") {
        if (p.refused) throw new Error(p.refused);
        const files = p.files.map((f) => `${f.status} ${visibleText(f.path)}`).join("\n");
        text = `Commit and push to ${visibleText(p.branch)} on ${visibleText(p.remote)}?\n\n${visibleText(d.body)}\n\n${files || "(no changed files)"}\n\nThe push asks for your security key.`;
      } else {
        digest = p.preview.digest;
        text = `${visibleText(p.preview.title)}\n\n${visibleText(p.preview.call)}\n\n${visibleText(p.preview.text)}`;
      }
      if (!(await confirmDialog(text, { okLabel: p.kind === "push" ? "Push" : "Post" }))) return;
      let olderOk = false;
      if (d.olderItem) {
        olderOk = await confirmDialog(`${visibleText(run.item.key)} changed after this draft was made. Post it anyway?`, { okLabel: "Post anyway" });
        if (!olderOk) return;
      }
      const ref = await ipc.automationDraftPost(d.id, digest, olderOk);
      this.showToast(ref ? `Posted ${visibleText(ref)}` : "Posted", "info");
    });
  }

  /** "Run now" on a run or on a missed-time notice; what it did is said
   *  and the runs are read again. */
  private async automationRunNow(target: RunNowTarget): Promise<void> {
    const runNow = this.automationApi.runNow;
    if (!runNow) return;
    try {
      const n = await runNow(target);
      this.showToast(n > 0 ? `Started ${n === 1 ? "the run" : `${n} runs`} now; the limits still decide when each step runs.` : "Nothing was held: those runs go on their own.", "info");
    } catch (e) {
      this.showToast(`Could not run it now: ${e instanceof Error ? e.message : String(e)}`, "error");
    }
    await this.loadAutomation();
  }

  private async automationDismissMissed(gap: number): Promise<void> {
    try {
      await this.automationApi.dismissMissed?.(gap);
    } catch (e) {
      this.showToast(`Could not dismiss the notice: ${e instanceof Error ? e.message : String(e)}`, "error");
    }
    await this.loadAutomation();
  }

  /** The missed-time notices as the first Needs you section. */
  private automationMissedSection(): NeedsYouSection | null {
    const load = this.automationLoad;
    const missed = load.status === "ready" ? load.data.missed : load.status === "error" ? load.data?.missed : undefined;
    return missedSection(missed ?? [], {
      runNow: (gap) => void this.automationRunNow({ gap }),
      dismiss: (gap) => void this.automationDismissMissed(gap),
    });
  }

  /** The row menu's "Start automation" entries: what the engine says can
   *  start on the row, each confirmed before it starts. */
  private async automationStarts(view: "work" | "prs", sourceId: string, key: string): Promise<MenuEntry[]> {
    const api = this.automationApi;
    const options = api.startOptions;
    const start = api.start;
    if (!options || !start) return [];
    const list = await options(sourceId, view, key);
    return list.map((o) => {
      const label = visibleText(o.label);
      return {
        label: `Start automation: ${label}`,
        title: `Start "${label}" on ${visibleText(key)} now`,
        run: () =>
          void (async () => {
            const ok = await confirmDialog(`Start the automation "${label}" on ${visibleText(key)}?\n\nIt starts now, outside any run window; the limits still apply.`, { okLabel: "Start" });
            if (!ok) return;
            try {
              await start(sourceId, view, key, o.id);
              await this.loadAutomation();
              this.showToast(`Started "${label}".`, "info");
            } catch (e) {
              this.showToast(`Could not start "${label}": ${e instanceof Error ? e.message : String(e)}`, "error");
            }
          })(),
      };
    });
  }

  private async automationSetStopped(stopped: boolean): Promise<void> {
    try {
      await this.automationApi.setStopped(stopped);
    } catch (e) {
      this.showToast(`Could not ${stopped ? "stop" : "allow"} the automation runs: ${e instanceof Error ? e.message : String(e)}`, "error");
    }
    await this.loadAutomation();
  }

  /** The Automation tab's bar state: the gates waiting on the person as its
   *  count, a warning dot for a parked run when nothing waits, quieter
   *  while there is no run at all. */
  private automationTabState(): NavTabState {
    const runs = loadedRuns(this.automationLoad);
    const waiting = runs.reduce((n, r) => n + openGates(r).length, 0);
    const parked = runs.some((r) => r.state === "parked");
    return {
      visible: true,
      idle: runs.length === 0,
      count: waiting,
      dot: waiting === 0 && parked ? "warn" : null,
      title:
        waiting > 0
          ? `Automation: ${waiting} waiting on you`
          : parked
            ? "Automation: a run is parked"
            : runs.length > 0
              ? `Automation: ${runs.length} ${runs.length === 1 ? "run" : "runs"}`
              : "Automation: no runs yet",
    };
  }

  /** What the Work and PRs views draw a row's automation chip from. */
  private automationRowLinks(): AutomationRowLinks {
    return {
      find: (view, refs) => this.automationLinks.find(view, refs),
      open: (runId) => void this.openAutomationRun(runId),
      starts: (view, sourceId, key) => this.automationStarts(view, sourceId, key),
    };
  }

  /** Drill into an automation run's page (from a gate in Needs you, a chip
   *  on a Work or PR row): the Automation tab opens over what is on screen
   *  and its arrow comes back. A run no longer listed is said instead. */
  openAutomationRun(runId: string): boolean {
    if (!loadedRuns(this.automationLoad).some((r) => r.id === runId)) {
      this.showToast("That automation run is no longer listed.", "error");
      return true;
    }
    this.openSourceView("automation", { drill: true });
    return this.ensureAutomationView().openRun(runId);
  }

  /** An agent record a visit launched, in the record pane (the Projects
   *  tab's), by id: the record the app keeps, never an address a run named. */
  private openAutomationRecord(recordId: string): void {
    if (!this.records.has(recordId)) {
      this.showToast("That agent record is not here any more.", "error");
      return;
    }
    this.showRecordPane({ kind: "record", recordId });
  }

  /** Build the Automation tab's page on first open and mount it. */
  private ensureAutomationView(): AutomationView {
    if (!this.automationView) {
      this.automationView = new AutomationView({
        now: this.now,
        onClose: () => this.closeSourceView(),
        refresh: () => this.loadAutomation(),
        setStopped: (stopped) => this.automationSetStopped(stopped),
        runNowMissed: (gap) => this.automationRunNow({ gap }),
        dismissMissed: (gap) => this.automationDismissMissed(gap),
        runNow: (run) => this.automationRunNow({ runId: run.id }),
        act: (run, action) => this.automationAct(run, action),
        confirm: (text, okLabel) => confirmDialog(text, { okLabel }),
        openItem: (run) => this.openViewAt(itemView(run), run.item.key, run.item.sourceId),
        openLink: (sourceId, url) => this.sourceActionsApi.openLink(sourceId, url),
        openRecord: (recordId) => this.openAutomationRecord(recordId),
        drafts: {
          edit: (d, title, body) => this.automationDraft("edit", () => ipc.automationDraftEdit(d.id, title, body)),
          discard: (d) => this.automationDraft("discard", () => ipc.automationDraftDiscard(d.id)),
          rerun: (d) => this.automationDraft("make again", () => ipc.automationDraftRerun(d.id)),
          post: (run, d) => this.automationDraftPost(run, d),
        },
      });
      this.stack.appendChild(this.automationView.host);
      this.automationView.update(this.automationLoad);
    }
    return this.automationView;
  }

  private async startDataSafety(): Promise<void> {
    try {
      await this.dataSafetyApi.listen((s) => this.onDataSafety(s));
      this.onDataSafety(await this.dataSafetyApi.state());
    } catch {
      // No data-safety backend: nothing is blocked as far as the views know.
    }
  }

  /** A new data-safety state: the rail (held markers), Needs you and the
   *  Work page repaint when it moved. */
  private onDataSafety(state: ipc.DataSafetyStateDto): void {
    const sig = JSON.stringify(state);
    if (sig === this.dataSafetySig) return;
    this.dataSafetySig = sig;
    this.dataSafety = state;
    this.renderRail();
    this.renderSourceViews();
    this.markDraftWaits();
  }

  /** Each pane where something automated waits for the person's unsent
   *  line says so on the pane itself, where they are typing: the message
   *  goes once they send or clear the line (or release it on the row). */
  private markDraftWaits(): void {
    for (const [id, entry] of this.entries) {
      const waiting = waitsOnDraft(this.dataSafety, id);
      const marker = entry.host.querySelector<HTMLElement>(":scope > .chappa-draft-wait");
      if (waiting && !marker) {
        const el = document.createElement("div");
        el.className = "chappa-draft-wait";
        el.textContent = DRAFT_WAIT_TEXT;
        el.title = "Automation never types into a line you have not sent.";
        el.style.cssText = `position:absolute;top:6px;right:12px;z-index:5;pointer-events:none;background:var(--ui-bg);${SECURE_HELD_CHIP_CSS}`;
        entry.host.append(el);
      } else if (!waiting && marker) {
        marker.remove();
      }
    }
  }

  /** The person goes through what is held for pane `id`, oldest first:
   *  release one (typed into the pane now), drop it, or keep holding (which
   *  stops). Keep holding has focus: nothing goes out without a choice. */
  private async reviewHeld(id: number): Promise<void> {
    for (const entry of heldEntries(this.dataSafety, id)) {
      const answer = await choiceDialog<"keep" | "drop" | "release">(
        heldQuestion(entry),
        { label: "Keep holding", value: "keep" },
        [
          { label: "Drop", value: "drop" },
          { label: "Release", value: "release" },
        ],
      );
      if (answer === "keep") return;
      try {
        if (answer === "release") await ipc.releaseHeldDelivery(entry.id);
        else await ipc.dropHeldDelivery(entry.id);
      } catch (err) {
        console.warn("[held] could not", answer, "held message", entry.id, err);
      }
    }
  }

  /** Boot the settings store and subscribe: a font change re-measures every
   *  open panel. Wheel speed and synthetic prompt marks need NO frontend
   *  work — `set_settings` broadcasts them to every open actor and new spawns
   *  read them server-side. */
  private async startSettings(): Promise<void> {
    const s = await this.settings.load();
    this.fontSig = fontSignature(s);
    this.applyActiveRows(s.activeRows);
    this.applySidebarLayout(s);
    this.applyWindowLayout(s);
    this.unsubscribeSettings = this.settings.subscribe((next) => this.onSettingsChanged(next));
  }

  /** The icon bar's edge, the sidebar's side and width, and the order of
   *  its sections, as the settings say. A drag of the sidebar's edge in
   *  progress keeps the width it is drawing. */
  private applyWindowLayout(s: Settings): void {
    const prefs = layoutPrefs(s);
    if (!this.sidebarGrip.dragging) {
      applyWindowLayout({ root: this.root, sidebar: this.rail, navBar: this.activityBar }, prefs, window.innerWidth);
    }
    this.drawSectionOrder(prefs.sectionOrder);
  }

  private drawSectionOrder(order: string[]): void {
    this.sectionOrder = order;
    for (const group of ["workspace", "project"]) {
      applySectionOrder(
        this.sidebarSections.filter((sec) => sectionGroup(sec.id) === group),
        order,
      );
    }
  }

  /** A section dropped in front of another (or at its group's end): drawn
   *  at once, then remembered. */
  private moveSidebarSection(id: string, beforeId: string | null): void {
    const next = moveSectionBefore(this.sectionOrder, id, beforeId);
    this.drawSectionOrder(next);
    void this.settings.update({ sidebarSectionOrder: next });
  }

  /** The window was resized: the sidebar keeps to its share of it. One
   *  refit per frame. */
  private readonly onWindowResize = (): void => {
    if (typeof requestAnimationFrame === "undefined") {
      this.applyWindowLayout(this.settings.get());
      return;
    }
    if (this.layoutFrame !== null) return;
    this.layoutFrame = requestAnimationFrame(() => {
      this.layoutFrame = null;
      this.applyWindowLayout(this.settings.get());
    });
  };

  /** Which rail parts show, in which order. Hiding a part only detaches it:
   *  nothing in it stops or closes, and the app keeps rendering into it. An
   *  action that would land in a hidden part (a notification opening a
   *  project's pane, adding a project, an agent spawning another) still opens
   *  its pane in the main area; the sidebar stays as the person set it. */
  private applySidebarLayout(s: Settings): void {
    this.railSplit.configure(s.sidebarShows, s.sidebarOrder);
  }

  private onSettingsChanged(s: Settings): void {
    this.applyActiveRows(s.activeRows);
    this.applySidebarLayout(s);
    this.applyWindowLayout(s);
    this.syncProjectRows();
    const sig = fontSignature(s);
    if (sig === this.fontSig) return;
    this.fontSig = sig;
    for (const entry of this.entries.values()) {
      // setFontMetrics awaits the face, re-measures and resizes; the WebGL
      // renderer's own setMetrics resets the atlas and requests a full frame
      // when family/size changed, so there is nothing to duplicate here.
      void entry.panel.setFontMetrics(s.fontFamily, s.fontSize, s.lineHeight);
    }
  }

  /** Ctrl+Shift+T: open a fresh shell panel. `profile` names a
   *  shell profile from the new-terminal menu; without it the Rust
   *  side resolves the platform default shell, exactly as before.
   *
   *  `projectId` BINDS the new shell to a project: same spawn path,
   *  one extra association on the entry — the existing spawn path is reused,
   *  never forked. */
  async newShell(cwd?: string, profile?: string, projectId?: number): Promise<void> {
    const host = document.createElement("div");
    host.className = "chappa-panel-host";
    this.stack.appendChild(host);
    const projectRoot = projectId !== undefined ? (this.projects.get(projectId)?.path ?? cwd ?? null) : null;
    const panel = new TerminalPanel({
      container: host,
      api: this.api,
      settings: this.settings,
      cwd,
      profile,
      projectId,
      active: false,
      pathBase: baseFor(
        projectId !== undefined ? { kind: "projectShell", projectRoot } : { kind: "workspaceShell", spawnCwd: cwd ?? null },
        this.home,
      ),
      openPath: this.openPath,
      onCreated: (id) => this.onCreated(id, panel, host, profile ?? "shell", projectId),
    });
    try {
      await panel.start();
    } catch (err) {
      // Not in Tauri, or spawn failed: surface, don't leave an empty host.
      console.error(`[chappa-ai] failed to spawn shell: ${err}`);
      host.remove();
    }
  }

  /** Add the rail row the moment the terminal id is known, then reconcile so
   *  a term://status event that raced the create can't leave us at "starting". */
  private onCreated(
    id: number,
    panel: PanelHost,
    host: HTMLElement,
    name: string,
    projectId?: number,
  ): void {
    // The id is OURS now — a `term://created` broadcast (or the
    // mount reconcile) must not adopt it into a duplicate row.
    this.seen.add(id);
    this.entries.set(id, {
      id,
      panel,
      host,
      name,
      status: "starting",
      exitCode: null,
      title: null,
      activity: false,
      bell: false,
      attention: null,
      // A project-bound shell renders in that project's TERMINALS
      // subsection instead of the workspace rail.
      ...(projectId === undefined
        ? {}
        : { kind: "project-shell" as const, projectShell: { projectId } }),
    });
    this.lruAcquire(id);
    this.activate(id);
    this.renderRail();
    void this.reconcile();
  }

  // --- adopt backend-spawned terminals ------------------------------

  /** `term://created` — a terminal the app did NOT initiate appeared on the
   *  backend (MCP/control spawn, agent spawn, project process). Adopt it as a
   *  rail row in the right section; no pane until the user clicks it. */
  /** A terminal to bring to the front once it is adopted (see
   *  `showTerminalSoon`). */
  private showAfterAdopt: number | null = null;

  private applyCreated(p: ipc.TerminalCreatedEvent): void {
    // A spawn this window made itself (a shell from the ＋) learns its record
    // only from this broadcast: bind it, so closing the row leaves the record.
    const own = this.seen.has(p.term_id) ? this.entries.get(p.term_id) : undefined;
    // A command's own pane needs nothing from its announcement: the card
    // (not a record row) is its surface.
    if (own && p.kind === "process") return;
    if (own && p.record_id && !own.recordId) {
      this.entries.set(p.term_id, { ...own, recordId: p.record_id });
      this.bindRecord(p.record_id, p.term_id, {
        name: p.name,
        kind: p.kind,
        project_id: p.project_id,
        agent_tool_id: p.agent_tool_id,
        parent_id: p.parent_process_id ?? null,
        record_kind: p.record_kind,
      });
      this.renderRail();
      return;
    }
    this.adopt({
      term_id: p.term_id,
      name: p.name,
      kind: p.kind,
      project_id: p.project_id,
      agent_tool_id: p.agent_tool_id,
      // The broadcast carries the parent so the row nests immediately.
      run_as: p.run_as ?? null,
      parent_id: p.parent_process_id ?? null,
      record_id: p.record_id ?? null,
      record_kind: p.record_kind,
      ended_at_ms: p.last_run?.ended_at_ms ?? null,
      summary: runSummary(p.last_run),
    });
    if (this.showAfterAdopt === p.term_id) {
      this.showAfterAdopt = null;
      this.activate(p.term_id);
    }
  }

  /** The stored agent, shell and source-job records (`list_records`), as
   *  stopped rows until a terminal binds to them. */
  private async loadRecords(): Promise<void> {
    let list: ipc.RecordDto[];
    try {
      list = (await this.api.listRecords()) ?? [];
    } catch {
      return; // not in Tauri / transient — rows still bind as terminals appear
    }
    for (const r of list) {
      if (r.kind === "command") continue;
      if (this.records.has(r.record_id)) continue;
      this.records.set(r.record_id, recordRowFromDto(r));
    }
    // An agent record's card and menu read its tool (resume command, session
    // capture), so the tools are known before the first stopped row renders.
    if (list.some((r) => r.kind === "agent")) await this.agentTools.load().catch(() => {});
    this.renderRail();
  }

  /** Attach terminal `termId` to record `recordId`, creating the record row
   *  from the spawn's facts when this window has not seen it yet (a spawn
   *  made after launch). Command terminals have no record row here. */
  private bindRecord(
    recordId: string,
    termId: number,
    f: {
      name: string;
      kind: "terminal" | "agent" | "process";
      project_id: number | null;
      agent_tool_id: number | null;
      parent_id: number | null;
      /** The record's kind when the row kind does not say it (a job). */
      record_kind?: ipc.RecordKind;
    },
  ): void {
    if (f.kind === "process") return;
    let rec = this.records.get(recordId);
    if (!rec) {
      rec = {
        recordId,
        kind: f.record_kind === "job" ? "job" : f.kind,
        name: f.name,
        projectId: f.project_id,
        status: "running",
        termId: null,
        lastRun: null,
        agent:
          f.kind === "agent"
            ? {
                toolId: f.agent_tool_id ?? 0,
                parentRecordId: f.parent_id !== null ? (this.entries.get(f.parent_id)?.recordId ?? null) : null,
                favorite: false,
                disableAutoRename: false,
                notificationLevel: null,
              }
            : null,
        terminal: f.kind === "terminal" && f.record_kind !== "job" ? { shellProfile: null, cwd: null } : null,
        job: null,
        starting: false,
      };
      this.records.set(recordId, rec);
      // A job's origin (source, action, job id) is on the stored record;
      // the broadcast does not carry it.
      if (rec.kind === "job") void this.refreshRecordFacts(recordId);
    }
    rec.termId = termId;
    if (this.paneFor?.kind === "record" && this.paneFor.recordId === recordId && !rec.starting) {
      // Its card was showing: the row is live now, so is its pane.
      this.hideRecordPane();
    }
  }

  /** The mount reconcile: adopt every LIVE terminal the app does not already
   *  know — the vite-reload / app-was-closed orphan case (the parked
   *  item). Runs after projects load so placement (bound agents) is resolved.
   *  The reconcile row (`list_terminals`' RailRow) builds the SAME shape the
   *  created broadcast does, so both ingest paths place a row identically.
   */
  private async reconcileAdoption(): Promise<void> {
    try {
      const list = await this.api.listTerminals();
      if (!list) return;
      for (const t of list) {
        this.adopt({
          term_id: t.id,
          name: t.name,
          kind: t.kind ?? "terminal",
          project_id: t.project_id ?? null,
          agent_tool_id: t.agent_tool_id ?? null,
          parent_id: t.parent_process_id ?? null,
          run_as: t.run_as ?? null,
          record_id: t.record_id ?? null,
          status: t.status as RailStatus,
          exit_code: t.exit_code ?? null,
          ended_at_ms: t.last_run?.ended_at_ms ?? null,
          summary: runSummary(t.last_run),
          program_status: t.program_status ?? null,
          stopping: t.stopping ?? false,
        });
      }
    } catch {
      // Not in Tauri / transient — a later term://created catches up.
    }
  }

  /** Adopt a terminal into the rail, placing it by kind/binding:
   *   - agent bound to the EXPANDED project → that project's AGENTS section;
   *   - agent unbound → workspace agents;
   *   - plain terminal → workspace TERMINALS;
   *   - process → NO rail row (it renders as its project's command card, or
   *     with no project as the workspace command's card) —
   *     the id is still remembered so a later broadcast/reconcile does not
   *     re-adopt it.
   *  The row uses the shared anatomy + close ×; no panel yet (placeholder),
   *  built on first click via [`realizeAdopted`]. Idempotent by id.
   */
  private adopt(f: {
    term_id: number;
    name: string;
    kind: "terminal" | "agent" | "process";
    project_id: number | null;
    agent_tool_id: number | null;
    /** An agent row's account, when it is not you. */
    run_as?: string | null;
    /** The spawning process's id — the forest nests this row under
     *  it when that parent is on the same surface. */
    parent_id: number | null;
    /** The record the terminal runs for: a stopped row showing it binds
     *  the terminal in place (no second row). */
    record_id?: string | null;
    /** The record's kind when the row kind does not say it (a job). */
    record_kind?: ipc.RecordKind;
    /** The snapshot's status (the reconcile knows it; a broadcast is a
     *  fresh spawn, so "starting"). */
    status?: RailStatus;
    exit_code?: number | null;
    ended_at_ms?: number | null;
    /** The current run's summary as the snapshot knows it. */
    summary?: RunSummary | null;
    /** What the program last reported, as the snapshot knows it. */
    program_status?: ipc.ProgramStatus | null;
    /** A clean stop of the run is under way, as the snapshot knows it. */
    stopping?: boolean;
  }): void {
    const id = f.term_id;
    if (this.seen.has(id) || this.entries.has(id)) return;
    this.seen.add(id);
    const host = document.createElement("div");
    const status = f.status ?? "starting";
    let entry: RailEntry = {
      id,
      panel: this.placeholderPanel(host),
      host,
      name: f.name,
      status,
      exitCode: f.exit_code ?? null,
      title: null,
      activity: false,
      bell: false,
      attention: null,
      adopted: true,
      kind: "shell",
      endedAtMs: isLive(status) ? null : (f.ended_at_ms ?? null),
      ...(f.record_id && f.kind !== "process" ? { recordId: f.record_id } : {}),
      ...(f.summary ? { summary: f.summary } : {}),
      ...(f.program_status && isLive(status) ? { programStatus: f.program_status } : {}),
      ...(f.stopping && f.kind !== "process" ? { stopping: true } : {}),
    };
    if (f.kind === "agent") {
      entry = {
        ...entry,
        kind: "agent",
        agent: {
          toolId: f.agent_tool_id ?? 0,
          toolType: "custom",
          model: null,
          runtime: { kind: "host" },
          projectId: f.project_id,
          container: null,
          bridge: "ok",
          transport: "tty",
          parentId: f.parent_id,
          runAs: f.run_as ?? null,
        },
      };
    } else if (f.kind === "process" && f.project_id === null) {
      // A workspace command (a restart's announcement, or a run the mount
      // reconcile found): its card in COMMANDS is its row.
      entry = { ...entry, kind: "workspace-command", workspaceCommand: { name: f.name } };
    } else if (f.kind === "process") {
      entry = {
        ...entry,
        kind: "process",
        process: { projectId: f.project_id ?? 0, name: f.name },
      };
      // A process terminal renders as its project's command card, not a rail
      // row — but it must still live in `entries` so clicking its card (or a
      // reconcile) can realize a live pane. The id is already `seen` above.
    } else if (f.project_id !== null) {
      // A shell opened under a project (another window, or a restart of the
      // webview) belongs in that project's TERMINALS section.
      entry = { ...entry, kind: "project-shell", projectShell: { projectId: f.project_id } };
    }
    this.entries.set(id, entry);
    if (entry.recordId) this.bindRecord(entry.recordId, id, f);
    this.renderRail();
  }

  /** The inert panel an adopted row holds until its first click: no panel
   *  yet, the row alone. Realized by [`realizeAdopted`] the moment the user
   *  focuses the row. */
  private placeholderPanel(host: HTMLElement): PanelHost {
    return {
      host,
      start: () => Promise.reject(new Error("adopted terminal has no panel until attach")),
      setActive: () => {},
      focusInput: () => {},
      pasteText: () => {},
      setFontMetrics: async () => {},
      setSubprocessCount: () => {},
      glLive: false,
      releaseGlContext: () => {},
      restoreGlContext: () => {},
      setPathBase: () => {},
      dispose: () => {},
    };
  }

  /** First click on an adopted row: build the real pane, wiring it via
   *  `attach_terminal` (frames flow from the FULL resync; input/resize/scroll
   *  are the ordinary commands after that), then activate like any panel. */
  private async realizeAdopted(id: number): Promise<void> {
    const existing = this.entries.get(id);
    if (!existing?.adopted) return;
    const host = document.createElement("div");
    host.className = "chappa-panel-host";
    this.stack.appendChild(host);
    const panel = new TerminalPanel({
      container: host,
      api: this.api,
      settings: this.settings,
      active: false,
      spawn: (onFrame, dims) => this.attachAdoptedChannel(id, onFrame, dims),
      openPath: this.openPath,
    });
    try {
      await panel.start();
    } catch (err) {
      // Nothing to show — drop the host and keep the (unattached) row.
      console.error(`[chappa-ai] failed to attach adopted terminal ${id}: ${err}`);
      host.remove();
      return;
    }
    const base = this.entries.get(id);
    if (!base) {
      host.remove();
      return;
    }
    this.entries.set(id, { ...base, panel, host, adopted: false });
    this.lruAcquire(id);
    this.activate(id);
  }

  /** The attach seam for a realized adopted row: hand the panel's frames
   *  channel to `attach_terminal` and answer the (known) id. */
  private attachAdoptedChannel(
    id: number,
    onFrame: (buf: ArrayBuffer) => void,
    _dims?: { cols: number; rows: number },
  ): Promise<number> {
    const frames = ipc.makeProjectFramesChannel((data) => {
      onFrame(data instanceof ArrayBuffer ? data : Uint8Array.from(data).buffer);
    });
    return this.api.attachTerminal(id, frames).then(() => id);
  }

  /** Bring `id` into the GL budget (acquire; evict the LRU victim if over 8). */
  private lruAcquire(id: number): void {
    const entry = this.entries.get(id);
    if (!entry || !entry.panel.glLive) return;
    const evict = this.lru.acquire(id);
    if (evict !== null && evict !== id) {
      this.entries.get(evict)?.panel.releaseGlContext();
      this.lru.release(evict);
    }
  }

  /** Hydrate rail statuses from the Rust snapshot (list_terminals). */
  private async reconcile(): Promise<void> {
    try {
      const list = await this.api.listTerminals();
      if (!list) return;
      for (const t of list) {
        const entry = this.entries.get(t.id);
        if (!entry) continue;
        this.entries.set(
          t.id,
          railReducer(entry, {
            type: "status",
            status: t.status as RailStatus,
            exitCode: t.exit_code ?? null,
          }),
        );
      }
      this.renderRail();
    } catch {
      /* not in tauri, or transient — the pump's events will catch up */
    }
  }

  /** Make `id` the visible, focused terminal. */
  activate(id: number): void {
    // An ADOPTED row has no pane yet — the click builds it via
    // attach_terminal (realizeAdopted re-invokes this once realized).
    const pending = this.entries.get(id);
    if (pending?.adopted) {
      void this.realizeAdopted(id);
      return;
    }
    // The person is looking at it now: what it waited on them for is seen.
    this.center.markWaitingRead(id);
    if (this.activeId === id) {
      // Same panel re-clicked: the click just moved DOM focus off the
      // terminal's textarea — give it back so typing works.
      const again = this.entries.get(id);
      again?.panel.focusInput();
      if (again) this.showOwner(this.scopeOf(again));
      return;
    }
    this.hideRecordPane();
    this.hideDashboard();
    this.hideSourceView();
    this.activeId = id;
    for (const [entryId, entry] of this.entries) {
      const active = entryId === id;
      // Host visibility BEFORE setActive: setActive(true) focuses the hidden
      // textarea, and focus() inside a display:none subtree is a silent
      // no-op (first click on a rail row/card typed nothing until
      // a second click; jsdom cannot see this — its focus ignores CSS).
      entry.host.classList.toggle("active", active);
      entry.panel.setActive(active);
      if (active) {
        // Restore any LRU-released context, then re-budget.
        entry.panel.restoreGlContext();
        this.lruAcquire(entryId);
        this.entries.set(
          entryId,
          railReducer(this.entries.get(entryId)!, { type: "activate" }),
        );
      }
    }
    // Process rows mirror the activation (the accent marker is how you can
    // tell which project pane the stack is showing). Activating a card also
    // clears ITS badges — same "shown until activate" rule as the rail.
    // Every open project's rows are walked: a collapsed project's row DOM is
    // detached but its badge STATE must still clear on activation (// "per-terminal badges persist until activation").
    for (const state of this.openProjects.values()) {
      for (const row of state.processRows.values()) {
        const isActive = row.termId === id;
        if (isActive && (row.bell || row.activity)) {
          row.bell = false;
          row.activity = false;
          this.updateProcessBadges(row);
        }
      }
    }
    this.rememberShown(id);
    this.renderRail();
  }

  /** Terminal `id` is the pane on screen: its scope remembers it, and the
   *  sidebar shows the project it belongs to. */
  private rememberShown(id: number): void {
    const shown = this.entries.get(id);
    if (!shown) return;
    const scope = this.scopeOf(shown);
    this.lastPane.set(scope, { termId: id });
    this.showOwner(scope);
  }

  // --- which project the pane on screen belongs to -----------------

  /** The scope a pane lives in, the way the sidebar files it: its open
   *  project, or null for the workspace (plain shells, workspace commands,
   *  unbound agents, and anything of a project that is not open). */
  private scopeOf(entry: RailEntry): number | null {
    return this.openScope(this.centerAttribution(entry).projectId);
  }

  /** `projectId` when that project is open, else the workspace (null). */
  private openScope(projectId: number | null): number | null {
    return projectId !== null && this.openProjects.has(projectId) ? projectId : null;
  }

  /** The pane on screen belongs to `scope`: when that is an open project
   *  other than the expanded one, expand it (without moving the pane), so
   *  the sidebar header always names the project of the pane being typed
   *  into. A workspace pane leaves the expanded project as it is. */
  private showOwner(scope: number | null): void {
    if (scope !== null && scope !== this.expandedProjectId) this.expandProject(scope, { follow: false });
  }

  /** What `scope` shows when it comes to the front: the pane it last had on
   *  screen while that is still there, else its top running agent (the
   *  first live row in its AGENTS order), else nothing. A remembered card
   *  whose row has a terminal again answers that terminal. */
  private scopePick(scope: number | null): { termId: number } | { pane: PaneTarget } | null {
    const memo = this.lastPane.get(scope);
    if (memo !== undefined) {
      if ("termId" in memo) {
        const entry = this.entries.get(memo.termId);
        if (entry && this.scopeOf(entry) === scope) return memo;
      } else if (this.paneView(memo.pane) && this.openScope(this.paneScope(memo.pane)) === scope) {
        const termId = this.paneTerminal(memo.pane);
        return termId !== null ? { termId } : memo;
      }
    }
    const top = this.topRunningAgent(scope);
    return top === null ? null : { termId: top };
  }

  /** The terminal attached to a card's row, or null. */
  private paneTerminal(target: PaneTarget): number | null {
    const termId =
      target.kind === "command"
        ? (this.rowFor(target.projectId, target.name)?.termId ?? null)
        : target.kind === "workspace-command"
          ? (this.wsCmds.get(target.name)?.termId ?? null)
          : this.liveTermOf(target.recordId);
    return termId !== null && this.entries.has(termId) ? termId : null;
  }

  /** The first running agent of `scope` in its AGENTS section's order
   *  (favorites first, children under their parent), or null. */
  private topRunningAgent(scope: number | null): number | null {
    const rows: Array<[number, RailEntry]> = [];
    for (const [id, entry] of this.entries) {
      if (entry.kind === "agent" && this.scopeOf(entry) === scope) rows.push([id, entry]);
    }
    for (const { item } of forestRows(this.agentItems(rows, []), this.liveTermOf)) {
      if (item.type === "entry" && isLive(item.entry.status)) return item.id;
    }
    return null;
  }

  /**
   * Bring `scope`'s pane to the front after a switch (see {@link scopePick}).
   * With nothing to show, a workspace pane on screen stays (it belongs to no
   * project, so it is never another project's); any other pane steps back
   * and the stack says so. A page on screen (the dashboard, a view) stays
   * where it is; the same choice applies to what its back arrow returns to.
   * Either way keyboard focus never stays in a terminal of another scope.
   */
  private followScope(scope: number | null): void {
    const pick = this.scopePick(scope);
    const settle = (shown: PagePrev): PagePrev => (pick === null && this.isWorkspacePane(shown) ? shown : pick);
    if (this.dashboard?.active) {
      this.dashboardPrev = retarget(this.dashboardPrev, settle(innermostPane(this.dashboardPrev)));
      this.dashboard.setBackTo(this.backToText(this.dashboardPrev));
    } else if (this.openViewName !== null) {
      this.projectsPlace = settle(this.projectsPlace);
      this.viewPrev = retarget(this.viewPrev, settle(innermostPane(this.viewPrev)));
      this.sourcePage(this.openViewName)?.setBackTo(this.backToText(this.viewPrev));
    } else {
      const shown: PagePrev =
        this.paneFor !== null ? { pane: this.paneFor } : this.activeId !== null ? { termId: this.activeId } : null;
      const next = settle(shown);
      if (next === null) {
        this.stepBackForPage();
        this.renderRail();
      } else if (next !== shown) {
        this.returnTo(next);
      }
    }
    this.dropForeignFocus();
  }

  /** Whether `shown` is a terminal or card of the workspace. */
  private isWorkspacePane(shown: PagePrev): boolean {
    if (!shown || "view" in shown) return false;
    if ("pane" in shown) return this.paneView(shown.pane) !== null && this.openScope(this.paneScope(shown.pane)) === null;
    const entry = this.entries.get(shown.termId);
    return entry !== undefined && this.scopeOf(entry) === null;
  }

  /** Blur a terminal that holds keyboard focus but is not the one on
   *  screen: typing must never land in a pane the user cannot see. */
  private dropForeignFocus(): void {
    const focused = typeof document !== "undefined" ? document.activeElement : null;
    if (!(focused instanceof HTMLElement)) return;
    for (const [id, entry] of this.entries) {
      if (id !== this.activeId && entry.host.contains(focused)) {
        focused.blur();
        return;
      }
    }
  }

  /** After the pane on screen went away: the newest other pane of what the
   *  sidebar shows (the expanded project or the workspace), else nothing.
   *  Never a pane of a collapsed project, which would switch projects. */
  private showAfterClose(): void {
    const ids: number[] = [];
    for (const [id, entry] of this.entries) {
      const scope = this.scopeOf(entry);
      if (scope === null || scope === this.expandedProjectId) ids.push(id);
    }
    if (ids.length > 0) this.activate(ids[ids.length - 1]);
  }

  /** The stack's empty state: shown while no terminal, card or page is. */
  private syncStackEmpty(): void {
    const empty = this.activeId === null && this.paneFor === null && !this.dashboard?.active && this.openViewName === null;
    this.stackEmpty.hidden = !empty;
    if (!empty) return;
    const id = this.expandedProjectId;
    const where = id === null ? "the workspace" : `“${this.projects.get(id)?.name ?? `project ${id}`}”`;
    this.stackEmpty.textContent = `Nothing open in ${where}. Pick a command, terminal or agent in the sidebar.`;
  }

  /** Ctrl+PgUp/PgDn cycle, wrapping. */
  private cycle(dir: 1 | -1): void {
    const ids = [...this.entries.keys()];
    if (ids.length === 0) return;
    const idx = ids.indexOf(this.activeId ?? -1);
    const next = ((idx < 0 ? 0 : idx) + dir + ids.length) % ids.length;
    this.activate(ids[next]);
  }

  /** Middle-click/× close; running terminals get a confirmation. Async
   *  because the confirmation is an in-app modal, not `window.confirm`. */
  async closePanel(id: number): Promise<void> {
    const entry = this.entries.get(id);
    if (!entry) return;
    // Already stopping: a second close does not shorten the grace period
    // (the row's Force stop does).
    if (entry.stopping) return;
    const running = entry.status === "starting" || entry.status === "running";
    // A source job's pane is its runner: closing it would end the job
    // part-way, so the job is cancelled instead (the pane ends with it).
    const job = running ? runningJobInPane(this.sources.get().sources, id) : null;
    if (job) {
      await this.ask(`close:${id}`, () => this.cancelJobInPane(id, job.sourceId, job.job));
      return;
    }
    if (running) {
      const ok = await this.ask(`close:${id}`, () =>
        this.confirmClose(entry.title ?? entry.name),
      );
      if (ok !== true) return;
      // The panel can have gone away while the modal was up (an exit, a
      // closeAll teardown) — forceClosePanel would be a no-op, but re-checking
      // keeps the intent readable.
      if (!this.entries.has(id)) return;
      // A job's pane still running is stopped cleanly: it reads
      // "Stopping…" and goes once nothing it started is left.
      if (this.isJobPane(entry)) {
        void this.stopJobPane(id);
        return;
      }
    }
    this.forceClosePanel(id);
  }

  /** Whether `entry` is the pane a source opened for one of its jobs. */
  private isJobPane(entry: RailEntry): boolean {
    return entry.recordId !== undefined && this.records.get(entry.recordId)?.kind === "job";
  }

  /** Stop a job's pane cleanly (closing it once the stop is over, which
   *  the `term://closed` broadcast says). A pane Rust closed at once goes
   *  now. */
  private async stopJobPane(id: number, force = false): Promise<void> {
    let answer: ipc.StopTerminalAnswer = "closed";
    try {
      answer = await this.api.stopTerminal(id, force);
    } catch {
      // Not in Tauri / transient: the close below still drops the row.
    }
    if (answer === "stopping") {
      this.applyStopping(id);
      return;
    }
    if (this.entries.has(id)) this.dropEntry(id, false);
  }

  /** The × of a row that is stopping: Force stop. */
  private async forceStopTerminal(id: number): Promise<void> {
    try {
      await this.api.stopTerminal(id, true);
    } catch {
      // Not in Tauri / transient: the row keeps waiting for its close.
    }
  }

  /** `term://stopping`: the row reads "Stopping…" until its close (or,
   *  for a pane that stays, its `term://stopped`). A command's own row says
   *  so through its process status instead. */
  private applyStopping(id: number): void {
    const entry = this.entries.get(id);
    if (!entry || entry.kind === "process" || entry.stopping) return;
    entry.stopping = true;
    this.renderRail();
  }

  /** `term://stopped`: the clean stop of a pane that stays is over. */
  private applyStopped(id: number): void {
    const entry = this.entries.get(id);
    if (!entry || !entry.stopping) return;
    entry.stopping = false;
    this.renderRail();
  }

  /** Closing a running job's pane: cancel the job (asked first); a source
   *  that cannot cancel leaves the choice to close the pane anyway. */
  private async cancelJobInPane(id: number, sourceId: string, job: ipc.SourceJobDto): Promise<boolean> {
    const ok = await confirmDialog(cancelQuestion(job), { okLabel: "Cancel the job", cancelLabel: "Keep it running", safeDefault: true });
    if (!ok) return false;
    let refused: string;
    try {
      const outcome = await ipc.sourceCancelJob(sourceId, job.jobId);
      if (outcome.accepted) {
        this.showToast(outcome.message);
        return true;
      }
      refused = outcome.message;
    } catch (e) {
      refused = e instanceof Error ? e.message : String(e);
    }
    const anyway = await confirmDialog(
      `${jobLabel(job)} could not be cancelled: ${refused}\n\nClose its pane anyway? The job stops part-way.`,
      { okLabel: "Close anyway", safeDefault: true },
    );
    if (anyway && this.entries.has(id)) void this.stopJobPane(id);
    return anyway;
  }

  /** Whether a done job's pane may close on its own: it still exists,
   *  nobody typed or scrolled in it, and it is not the pane on screen. */
  private jobPaneClosable(termId: number): boolean {
    const entry = this.entries.get(termId);
    if (!entry || entry.panel.userTouched) return false;
    if (this.activeId === termId) return false;
    const focused = document.activeElement;
    return !(focused && entry.host.contains(focused));
  }

  /** Close `id` unconditionally (app teardown — never prompts). Process
   *  panels are stopped via stop_project_process (which closes the terminal
   *  and updates the process lifecycle), then disposed. Agent panels (task
   *  31) close through `closeTerminal` HERE — the answer is the container-
   *  side verification, toasted when it is not `gone`. */
  private forceClosePanel(id: number): void {
    const entry = this.entries.get(id);
    if (!entry) return;
    let closeViaPanel = true;
    // An ADOPTED row never spawned the terminal — closing it is the
    // backend terminal's own close_terminal, exactly like an agent's (the
    // pane, if any, was attached into an existing terminal). Adopted AGENT
    // rows fall through to the agent branch below; adopted shells/processes
    // are covered here. The agent branch additionally toasts the container
    // verification, so adopted agents keep BOTH behaviors.
    if (entry.adopted && entry.kind !== "agent" && entry.kind !== "process") {
      void this.api.closeTerminal(id).catch(() => {});
    }
    if (entry.kind === "agent") {
      closeViaPanel = false;
      const label = this.entryLabel(entry);
      void this.api
        .closeTerminal(id)
        .then((verification) => {
          if (verification && verification !== "gone") {
            this.showToast(`${label}: container-side process ${verification}`, verification);
          }
        })
        .catch(() => {});
    }
    if (entry.kind === "process" && entry.process) {
      const { projectId, name } = entry.process;
      void this.api.stopProjectProcess(projectId, name).catch(() => {});
      const row = this.rowFor(projectId, name);
      if (row && row.panel === entry.panel) {
        row.termId = null;
        row.status = "stopped";
        this.processRowChanged(row);
      }
    }
    this.dropEntry(id, closeViaPanel);
  }

  /** Tear down an entry's DOM/state WITHOUT any backend call — the
   *  `term://closed` drop path (the backend already closed the terminal), and
   *  the shared tail of [`forceClosePanel`] (whose backend calls ran above).
   *  Idempotent by id: a missing entry is a no-op, so the frontend's own ×
   *  path (which called close_terminal → the backend broadcasts term://closed)
   *  does not double-remove. An adopted row with no panel yet (placeholder)
   *  simply disappears. */
  private dropEntry(id: number, closeViaPanel: boolean): void {
    if (!this.entries.has(id)) return;
    const entry = this.entries.get(id)!;
    // A process row (command card) references this entry's panel — keep it
    // consistent without re-stopping (the backend already stopped it).
    if (entry.kind === "process" && entry.process) {
      const row = this.rowFor(entry.process.projectId, entry.process.name);
      if (row && row.panel === entry.panel) {
        row.termId = null;
        row.status = "stopped";
        this.processRowChanged(row);
      }
    }
    entry.panel.dispose(closeViaPanel);
    this.entries.delete(id);
    // The id is free again: a command restarted by the backend comes back
    // under the same id, and its announcement must adopt it onto the
    // command's row (a `seen` id is never adopted).
    this.seen.delete(id);
    this.lru.release(id);
    // The row is gone, so its last sample is too — a recycled term id
    // must never inherit the previous terminal's `N%`.
    this.stats.forget(id);
    this.attention.forget(id);
    this.center.dropWaiting(id);
    // Likewise its clipboard answer: "allowed" is for that terminal only.
    this.clipboardGate.forget(id);
    this.lastText.delete(id);
    entry.host.remove();
    // A recorded row outlives its terminal: the record turns back into a
    // stopped row (its run's outcome, or "stopped" for a close while live).
    const rec = entry.recordId ? this.records.get(entry.recordId) : undefined;
    if (rec && rec.termId === id) {
      rec.termId = null;
      rec.status = isLive(entry.status) ? "stopped" : entry.status;
      // The stored run takes the same title when its end is recorded; the
      // row reads it now rather than after the next listing.
      if (entry.title?.trim()) rec.lastTitle = entry.title.trim();
    }
    if (this.activeId === id) {
      this.activeId = null;
      if (rec) {
        // The row is still there, so its pane stays in front: the card. Not
        // remembered: a pane that was closed is gone for a later switch back.
        this.showRecordPane({ kind: "record", recordId: rec.recordId }, { remember: false });
      } else {
        this.showAfterClose();
      }
    }
    this.renderRail();
  }

  /** Close every panel (app teardown, no confirmations). Every OPEN
   *  project's process panels are `entries` too (a collapsed project's panels
   *  stay in the stack, hidden), so this loop stops ALL open
   *  projects' processes, not just the expanded one's; forceClosePanel routes
   *  each `process` entry through stop_project_process on its OWN project. */
  closeAll(): void {
    for (const id of [...this.entries.keys()]) this.forceClosePanel(id);
    this.openProjects.clear();
    this.expandedProjectId = null;
    this.unsubscribeSettings?.();
    this.unsubscribeSettings = null;
    this.railSplit.dispose();
    this.sidebarGrip.dispose();
    for (const sorter of this.sectionSorters.splice(0)) sorter.dispose();
    window.removeEventListener("resize", this.onWindowResize);
    if (this.layoutFrame !== null && typeof cancelAnimationFrame !== "undefined") cancelAnimationFrame(this.layoutFrame);
    this.layoutFrame = null;
    this.settingsPane?.dispose();
    this.scratchpads.dispose();
    this.settingsPane = null;
    this.editPane?.dispose();
    this.editPane = null;
    this.dashboard?.dispose();
    this.dashboard = null;
    this.viewsData.dispose();
    this.prsView?.dispose();
    this.prsView = null;
    this.automationView?.dispose();
    this.automationView = null;
    this.needsYouView?.dispose();
    this.needsYouView = null;
    this.openViewName = null;
    this.banners.dispose();
    this.drawer?.dispose();
    this.drawer = null;
    this.unsubscribeNotices?.();
    this.unsubscribeNotices = null;
    this.notices.dispose();
    this.unsubscribeCenter?.();
    this.unsubscribeCenter = null;
    this.unsubscribeBroker?.();
    this.unsubscribeBroker = null;
    for (const unbind of this.dismissUnbinds) unbind();
    this.dismissUnbinds.length = 0;
    window.removeEventListener("focus", this.onWindowFocus);
    window.removeEventListener("blur", this.onWindowBlur);
    document.removeEventListener("contextmenu", this.suppressNativeMenu);
  }

  /** Swallow the webview's native context menu except on editable fields. */
  private readonly suppressNativeMenu = (e: MouseEvent): void => {
    const t = e.target as HTMLElement | null;
    if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t?.isContentEditable) {
      return;
    }
    e.preventDefault();
  };

  /**
   * The close-pane shortcut (Mod+Shift+W): close the active pane, with the
   * usual confirmation for a running one.
   */
  closeActiveByShortcut(): void {
    if (!this.firstCloseRequest()) return;
    if (this.activeId !== null) void this.closePanel(this.activeId);
  }

  /**
   * Cmd+W on macOS, from the key or from the menu bar's Close Pane (which
   * carries the same key): it closes what is in front, never something
   * hidden behind it. With the focus in a dialog, or a page (Settings, a
   * view, a drill-in page) on screen, that is the dialog or page, as its
   * Escape or back arrow would; otherwise the active pane, as
   * {@link closeActiveByShortcut}. `focus` is where the key was pressed.
   */
  closeByCmdW(focus: Element | null = document.activeElement): void {
    if (!this.firstCloseRequest()) return;
    closeForCmdW(focus, () => {
      if (this.activeId !== null) void this.closePanel(this.activeId);
    });
  }

  /** One Cmd+W can reach both the page's keydown and the native menu's key
   *  equivalent, so a request right after another is the same press and is
   *  ignored: it must not close the next pane (or page) too. */
  private firstCloseRequest(): boolean {
    const now = performance.now();
    if (now - this.lastCloseShortcutAt < CLOSE_SHORTCUT_REPEAT_MS) return false;
    this.lastCloseShortcutAt = now;
    return true;
  }

  private lastCloseShortcutAt = -Infinity;

  /** OS file drop → quoted paths pasted into the active terminal. This is
   *  the ONE code path for drops (quotePaths → normal paste, bracketed-paste
   *  guard applies): Tauri's default drag-drop interception means the webview
   *  never receives an HTML5 drop with usable paths, so wireEvents feeds this
   *  from `tauri://drag-drop` (InputController's own drop handler only covers
   *  configs with the interception disabled — same quotePaths route). */
  handleFileDrop(paths: string[]): void {
    if (paths.length === 0 || this.activeId === null) return;
    this.entries.get(this.activeId)?.panel.pasteText(quotePaths(paths));
  }

  /** The "Start work from text" hotkey, when the person set one. */
  private onWorkTextHotkey = (e: KeyboardEvent): void => {
    const chord = hotkeyOf(e);
    // A saved chord the app has since taken for itself stays the app's.
    if (chord === null || chord !== readHotkey() || hotkeyRefusal(e) !== null || this.workTextDialog?.isCapturing) return;
    e.preventDefault();
    e.stopPropagation();
    void this.startWorkFromText();
  };

  /**
   * "Start work from text…" (the Work view's button, or the hotkey): read
   * the clipboard now, for this action only, and show what its text names.
   * Run again while the dialog is open, it takes the clipboard's text again.
   */
  private async startWorkFromText(): Promise<void> {
    let text = "";
    try {
      text = await ipc.readClipboardText();
    } catch (e) {
      this.showToast(`Cannot read the clipboard: ${e instanceof Error ? e.message : String(e)}`, "error");
    }
    if (this.workTextDialog?.isOpen) {
      this.workTextDialog.setText(text);
      return;
    }
    this.workTextDialog = new WorkTextDialog(
      {
        sources: () => this.viewsData.current.sources,
        rows: () => this.currentWorkJoins().all.map((r) => ({ id: r.id, key: r.key, sourceId: r.sourceId, title: r.title, url: r.url })),
        openLink: (sourceId, url) => this.sourceActionsApi.openLink(sourceId, url),
        showInWork: (rowId) => this.openViewAt("work", rowId),
        searchWork: (query) => this.searchWorkFor(query),
        agentTools: () => this.agentTools.load(),
        draftReply: (toolId, draftText) => withAgentFilesTrust(() => ipc.draftReply(toolId, draftText)),
        agentEvents: (id, since) => ipc.getAgentEvents(id, since),
        closeAgent: (id) => ipc.closeTerminal(id),
        copyText: (reply) => (navigator.clipboard ? navigator.clipboard.writeText(reply) : ipc.writeClipboardText(reply)),
        say: (msg, kind) => this.showToast(msg, kind === "error" ? "error" : "info"),
        now: this.now,
        wait: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
        onClosed: () => {
          this.workTextDialog = null;
        },
      },
      text,
    );
  }

  /** Open Work filtered by `query`, every source's items considered. */
  private searchWorkFor(query: string): void {
    if (!this.railViews().includes("work")) {
      this.showToast("No source serves work items.", "error");
      return;
    }
    if (!isAll(this.viewPick("work"))) writeViewSource("work", null);
    this.openSourceView("work", { drill: true });
    this.renderSourceViews();
    this.workView?.searchFor(query);
  }

  private onWindowKeydown = (e: KeyboardEvent): void => {
    if (isRefreshKey(e)) {
      // F5 and the app modifier + R are the webview's reload keys: a reload
      // would drop every pane, so it never runs. A terminal that took the
      // key (a shell's history search) has it already; the open source
      // view refreshes only when the focus is in it.
      e.preventDefault();
      const page = this.focusedSourcePage();
      if (page && !e.repeat) void page.refreshNow();
      return;
    }
    const tab = navTabFor(e);
    if (tab !== null) {
      // Ctrl+Shift+1…5 (Cmd+1…5 on macOS): the activity bar's tabs.
      e.preventDefault();
      this.selectTab(tab);
      return;
    }
    if (isPanelShortcut(e)) {
      e.preventDefault();
      if (e.key === "PageUp") this.cycle(-1);
      else if (e.key === "PageDown") this.cycle(1);
      else if (e.key.toLowerCase() === "t") void this.newShell();
      else if (e.key.toLowerCase() === "w" && e.shiftKey) this.closeActiveByShortcut();
      // Unshifted, only macOS's Cmd+W gets here (isPanelShortcut).
      else if (e.key.toLowerCase() === "w") {
        this.closeByCmdW(e.target instanceof Element ? e.target : document.activeElement);
      }
      return;
    }
    if (isProjectShortcut(e)) {
      // Project-header keys: S start auto-starting,
      // A start all, P stop all. The terminal never sees these (input.ts
      // reserves them).
      e.preventDefault();
      const k = e.key.toLowerCase();
      if (k === "s") void this.startAuto();
      else if (k === "a") void this.startAll();
      else if (k === "p") void this.stopAll();
    }
  };

  /** Quit while jobs run in panes? "Quit anyway" lets the exit through. */
  private async askQuit(p: ipc.QuitBlockedDto): Promise<void> {
    const ok = await this.ask("quit", () =>
      confirmDialog(quitQuestion(p.jobs), { okLabel: "Quit anyway", cancelLabel: "Keep running", safeDefault: true }),
    );
    if (ok === true) await ipc.confirmQuit().catch(() => {});
  }

  private async wireEvents(): Promise<void> {
    if (!ipc.inTauri()) return;
    const on = <T>(event: string, apply: (payload: T) => void): void => {
      void ipc.listenEvent<T>(event, apply).catch(() => {});
    };
    // A terminal the app did NOT spawn appeared on the backend —
    // adopt it into a rail row (placed by kind/binding; pane attaches on click).
    on<ipc.TerminalCreatedEvent>("term://created", (p) => this.applyCreated(p));
    // The backend CLOSED a terminal (the frontend × is one source,
    // but so are control/MCP close_terminal, project stop, and close_on_exit).
    // Drop the row/panel locally — no backend call (it is already gone). An
    // unknown id is a no-op; the frontend's own × path must not double-remove
    // (this is idempotent by id — the entry is already deleted).
    on<ipc.TerminalClosedEvent>("term://closed", (p) => this.dropEntry(p.term_id, false));
    // A clean stop of a row's run began: it reads "Stopping…" until the
    // `term://closed` that ends it.
    on<ipc.TerminalStoppingEvent>("term://stopping", (p) => this.applyStopping(p.term_id));
    // The clean stop of a pane that stays (a cancelled job's) is over: it
    // shows how its run ended, and its × closes it again.
    on<ipc.TerminalStoppingEvent>("term://stopped", (p) => this.applyStopped(p.term_id));
    // An agent's ask to review and push its work started or stopped waiting.
    on<unknown>("push-reviews-changed", () => void this.refreshPushAsks());
    void this.refreshPushAsks();
    // An agent proposed agent tools, or a proposal was settled.
    on<unknown>("tool-proposals-changed", () => void this.refreshToolAsks());
    void this.refreshToolAsks();
    // An automation was approved, a role mapped, or an agent proposed one.
    // The store is a folder the person may edit by hand, so it is read
    // again now and then as well.
    on<unknown>(ipc.AUTOMATIONS_CHANGED_EVENT, () => void this.refreshAutomationAsks());
    void this.refreshAutomationAsks();
    window.setInterval(() => void this.refreshAutomationAsks(), 30_000);
    // A folder's agent settings refused an agent's spawn, or were trusted.
    on<unknown>("agent-files-changed", () => void this.refreshAgentFilesAsks());
    // A check of a start folder's agent files that takes a while shows its
    // count, with Cancel (the start is refused, nothing is trusted).
    const walkProgress = new AgentFilesProgress();
    document.body.appendChild(walkProgress.element);
    on<ipc.AgentFilesWalkEventDto>(ipc.AGENT_FILES_WALK_EVENT, (p) => walkProgress.update(p));
    // Every other launch the person starts (a resumed or restarted record, a
    // drafted reply, a source's agent action) asks about the folder's agent
    // files the same way the New agent launch does.
    setAgentFilesAsker((folder, contained) => this.askAgentFiles(folder, contained));
    void this.refreshAgentFilesAsks();
    // A start found its agent setup changed since its last start (a toast
    // now, and a Needs you row until dismissed), or one was dismissed.
    on<ipc.AgentPostureWarningDto | null>("agent-posture-changed", (w) => {
      if (w) this.showToast(warningToast(w), "warn");
      void this.refreshPostureWarnings();
    });
    void this.refreshPostureWarnings();
    // A project environment was verified, went stale, or has an update
    // proposed: Needs you and an open project's settings read it again.
    on<unknown>(ipc.PROJECT_ENVIRONMENTS_EVENT, () => {
      void this.refreshEnvironmentsWaiting();
      this.editPane?.reloadEnvironments();
    });
    void this.refreshEnvironmentsWaiting();
    // Rust held a quit because jobs run in panes here: ask.
    on<ipc.QuitBlockedDto>(ipc.QUIT_BLOCKED_EVENT, (p) => void this.askQuit(p));
    // A run learned its provider session: keep it on the record's newest
    // run, so the card and menu offer to resume it once the agent stops.
    on<ipc.TerminalSessionEvent>("term://session", (p) => {
      const recordId = p.record_id ?? this.entries.get(p.term_id)?.recordId ?? null;
      const rec = recordId ? this.records.get(recordId) : undefined;
      if (!rec) return;
      rec.lastRun = rec.lastRun
        ? { ...rec.lastRun, session: p.session }
        : { status: "running", started_at_ms: this.now(), session: p.session };
      // The newest session the record had, from here on.
      rec.savedSession = {
        run_uuid: p.run_uuid ?? rec.lastRun.run_uuid ?? "",
        started_at_ms: rec.lastRun.started_at_ms,
        ended_at_ms: rec.lastRun.ended_at_ms ?? null,
        session: p.session,
      };
      this.renderDashboard();
    });
    // A run posted (or replaced) its summary: the frozen strip and the
    // record card show it without a reload.
    on<ipc.TerminalSummaryEvent>("term://summary", (p) => this.applySummary(p));
    // The program said what it is doing: attention, a badge, a notification.
    on<ipc.TerminalProgramStatusEvent>("term://program_status", (p) => this.applyProgramStatus(p));
    on<ipc.TerminalEventDto>("term://status", (p) => {
      const entry = this.entries.get(p.term_id);
      if (!entry) return;
      this.entries.set(
        p.term_id,
        railReducer(entry, {
          type: "status",
          status: (p.status ?? entry.status) as RailStatus,
          exitCode: p.exit_code ?? null,
          at: this.now(),
        }),
      );
      // A program that has ended waits for nothing.
      if (!isLive(this.entries.get(p.term_id)!.status)) this.center.dropWaiting(p.term_id);
      this.renderRail();
    });
    // The start found no program to run: the frozen strip says so.
    on<{ term_id: number; program_missing?: boolean }>("term://exited", (p) => {
      const entry = this.entries.get(p.term_id);
      if (!entry?.agent || !p.program_missing) return;
      this.entries.set(p.term_id, railReducer(entry, { type: "programMissing" }));
      if (p.term_id === this.activeId) this.renderFrozenStrip();
    });
    on<ipc.TerminalEventDto>("term://title", (p) => this.applyTitle(p));
    on<ipc.TerminalEventDto>("term://activity", (p) => this.applyActivity(p));
    on<ipc.TerminalEventDto>("term://bell", (p) => this.applyBell(p));
    // Process stats: rail `N%` + the panel hint bar's subprocess
    // count. Low-rate (2s tick, material changes only) — same emit-only shape
    // as term://activity above.
    on<ipc.TerminalStatsEvent>("term://stats", (p) => this.applyStats(p));
    // The docker-exec bridge probe's transitions (once each).
    on<ipc.AgentBridgeEvent>("agent://bridge", (p) => this.applyBridge(p));
    on<ipc.AgentReapEvent>("agent://reap", (p) => this.applyReap(p));
    // A launch the pre-launch secret scan let through with something to
    // say (findings under the warn policy, or a scan that did not finish).
    on<ipc.SecretScanNoticeEvent>("agent://secret-scan", (p) => this.applySecretScanNotice(p));
    on<ipc.AgentSettingsEvent>("agent://agent-settings", (p) => this.applyAgentSettings(p));
    // The warnings the app kept from before this start (until resolved).
    void ipc
      .agentSettingsWarnings()
      .then((all) => this.setStandingAgentSettings(all))
      .catch(() => undefined);
    // A json-transport agent's typed events.
    on<ipc.AgentEventEvent>("agent://event", (p) => this.applyAgentEvent(p));
    // Tauri intercepts OS drag-drop before the webview sees it; the drop
    // event carries the real OS paths (HTML5 File objects never do here).
    on<{ paths?: string[] }>("tauri://drag-drop", (p) => {
      this.handleFileDrop(p.paths ?? []);
    });
    // The macOS menu bar's File ▸ Close Pane (Cmd+W): what is in front
    // (a dialog, a page, else the pane), never the window.
    on<unknown>(ipc.MENU_CLOSE_PANE_EVENT, () => this.closeByCmdW());
    // OSC 9/777/99 notifications: the Rust pump no longer toasts on its own
    // — everything routes through the decision function.
    on<ipc.TerminalEventDto>("term://notify", (p) => this.applyNotify(p));
    // OSC 52 clipboard stores: the pump forwards them unapplied; the gate
    // applies the clipboardWrites setting.
    on<ipc.TerminalEventDto>("term://clipboard", (p) => this.applyClipboard(p));
    // Project process rows: the process-row lifecycle source. The
    // registry's term://status stays the per-terminal source; this carries
    // the project-scoped status, exit code and (for respawns) stable term id.
    on<ipc.ProjectProcessStatusEvent>("project://process_status", (p) => {
      this.applyProcessStatus(p);
    });
    // Workspace-command card status (the appointed terminal still
    // emits term://status for its rail row).
    on<ipc.WorkspaceStatusEvent>("workspace://status", (p) => this.applyWorkspaceStatus(p));
    on<ipc.WorkspaceFileStatusDto>("workspace://file", (s) => void this.applyWorkspaceFile(s));
    // Chappa.yml changed on disk (a hand edit, or our
    // own write-back echoing through the watcher) — re-fetch the rows, or show
    // the reason.
    on<ipc.ProjectYmlReloadedEvent>("project://yml_reloaded", (p) => {
      void this.applyYmlReloaded(p);
    });
    // An agent (chappa-ai-mcp → control surface) asked to start a
    // process. Rust cannot fabricate the frames Channel a spawn needs, so
    // the request lands here and takes the exact rail-click path.
    on<ipc.ProjectStartRequestedEvent>("project://start_requested", (p) => {
      this.applyStartRequested(p);
    });
  }

  /** `term://title` — an OSC title. A process or agent whose row has
   *  `Disable automatic renaming` set keeps its name (the event is dropped
   *  before the reducer, so nothing downstream ever sees the title). */
  private applyTitle(p: ipc.TerminalEventDto): void {
    const entry = this.entries.get(p.term_id);
    if (!entry) return;
    if (entry.kind === "process" && entry.process) {
      const row = this.rowFor(entry.process.projectId, entry.process.name);
      if (row?.disableAutoRename) return;
    }
    // The same guard for an agent: the flag lives on its record.
    if (entry.agent && this.agentRecordOf(entry)?.agent?.disableAutoRename) return;
    this.entries.set(p.term_id, railReducer(entry, { type: "title", title: p.title ?? "" }));
    this.renderRail();
  }

  /** `project://yml_reloaded`. */
  private async applyYmlReloaded(p: ipc.ProjectYmlReloadedEvent): Promise<void> {
    const state = this.openProjects.get(p.project_id);
    if (!state) return;
    state.ymlError = p.error;
    state.folderUnavailable = false; // a reload read the folder's file
    state.ymlProblem =
      p.error === null
        ? null
        : (p.problem ?? {
            kind: "project",
            file: `${this.projects.get(p.project_id)?.path ?? "."}/chappa.yml`,
            message: p.error,
            hint: null,
            key: null,
            line: null,
            contentHash: null,
          });
    this.fileProblemChanged(`project:${p.project_id}`, this.projectFileLabel(p.project_id), state.ymlProblem, p.project_id);
    if (p.error !== null) {
      // Rows stay as they were (Rust restarted/removed nothing); only the
      // reason and the disabled mutations change.
      if (this.expandedProjectId === p.project_id) this.renderProject();
      return;
    }
    const seq = ++state.reloadSeq;
    let rows: ipc.ProjectProcessDto[];
    try {
      rows = await this.api.listProjectProcesses(p.project_id);
    } catch {
      return; // the next reload (or mutation answer) carries the rows
    }
    // A newer source (a later reload, or a mutation's answer) landed while
    // this fetch was in flight: its snapshot is stale — drop it.
    if (this.openProjects.get(p.project_id)?.reloadSeq !== seq) return;
    this.applyProcessList(p.project_id, rows);
    if (p.trust_pending) void this.reloadTrustGate(p.project_id, p.trust_prompt ?? null, p.trust_hash);
    // The content on disk is trusted now (reverted, or trusted elsewhere):
    // a prompt still open about other content has nothing left to decide.
    else this.trustSlots.settle(`trust:${p.project_id}`, p.trust_hash ?? "trusted");
  }

  /** The trust gate re-armed by a reload of UNTRUSTED content (
   *  review: trust is per content hash, so an external edit of chappa.yml is
   *  gated exactly like an open). Rust already stopped the affected running
   *  processes; Run records the hash — the user starts them by hand (a reload
   *  never auto-starts). Content with no prompt (nothing in it runs without
   *  a click) is recorded silently, as at open. */
  private async reloadTrustGate(id: number, prompt: ipc.TrustPromptData | null, hash?: string): Promise<void> {
    if (!this.openProjects.has(id)) return;
    const key = `trust:${id}`;
    const content = hash ?? JSON.stringify(prompt);
    let run = true;
    if (prompt) {
      const answer = await this.askProjectTrust(id, content, prompt);
      // null: this content's prompt is already on screen and owns the
      // answer; superseded: newer content's prompt replaced this one.
      if (answer === null || answer === "superseded") return;
      run = answer;
    } else {
      // Nothing in this content runs unasked: an open prompt about older
      // content has nothing left to decide.
      this.trustSlots.settle(key, content);
    }
    try {
      await this.api.confirmProjectTrust(id, run, hash);
    } catch (err) {
      // Nothing was trusted; the gate re-arms on the next reload/open. A
      // transient failure stays quiet, as before.
      if (run) await this.trustRefused(key, content, err, null);
    }
  }

  /** Adopt a fresh row list for an open project (a reload's
   *  re-fetch, or a mutation command's answer). Rows that survive by name
   *  keep their panel/host/badges and take the new definition + status; rows
   *  that vanished dispose their panel; new names get fresh rows. Order
   *  follows the list (= the file). */
  private applyProcessList(id: number, dtos: ipc.ProjectProcessDto[]): void {
    const state = this.openProjects.get(id);
    if (!state) return;
    const next = new Map<string, ProcessRow>();
    for (const dto of dtos) {
      const existing = state.processRows.get(dto.name);
      if (!existing) {
        next.set(dto.name, this.rowFromDto(id, dto));
        continue;
      }
      existing.command = dto.command;
      existing.autoStart = dto.autoStart;
      existing.autoRestart = dto.autoRestart;
      existing.restartWhenChanged = dto.restartWhenChanged ?? [];
      existing.workingDir = dto.workingDir ?? null;
      existing.env = dto.env ?? {};
      existing.favorite = dto.favorite ?? false;
      existing.disableAutoRename = dto.disableAutoRename ?? false;
      existing.notificationLevel = dto.notificationLevel;
      existing.notify = dto.notify ?? null;
      existing.status = dto.status as RailStatus;
      existing.exitCode = dto.exitCode;
      existing.recordId = dto.recordId ?? existing.recordId;
      existing.lastRun = dto.lastRun ?? existing.lastRun;
      // Rust dropped the terminal (a reload stopped it): the panel is stale.
      // A restart-in-place keeps the id, so a same-id answer keeps the panel.
      if (dto.termId === null && existing.termId !== null) this.disposeProcessPanel(existing);
      next.set(dto.name, existing);
    }
    for (const [name, row] of state.processRows) {
      if (next.has(name)) continue;
      this.disposeProcessPanel(row);
      if (this.paneFor?.kind === "command" && this.paneFor.projectId === id && this.paneFor.name === name) {
        this.hideRecordPane();
      }
    }
    state.processRows = next;
    if (this.expandedProjectId === id) {
      this.renderProject();
    } else {
      this.refreshProjectSummary(id);
      this.renderActiveSection();
    }
  }

  /** One process row from its wire DTO (open + reload). The `??` fallbacks
   *  keep a pre-answer (no definition/toggle fields) loadable. */
  private rowFromDto(projectId: number, p: ipc.ProjectProcessDto): ProcessRow {
    return {
      projectId,
      name: p.name,
      command: p.command,
      status: p.status as RailStatus,
      autoStart: p.autoStart,
      autoRestart: p.autoRestart,
      restartWhenChanged: p.restartWhenChanged ?? [],
      workingDir: p.workingDir ?? null,
      env: p.env ?? {},
      masked: p.masked ?? [],
      favorite: p.favorite ?? false,
      disableAutoRename: p.disableAutoRename ?? false,
      exitCode: p.exitCode,
      termId: p.termId,
      panel: null,
      host: null,
      notificationLevel: p.notificationLevel,
      notify: p.notify ?? null,
      recordId: p.recordId ?? null,
      lastRun: p.lastRun ?? null,
      stopping: p.stopping ?? false,
      bell: false,
      activity: false,
      el: null,
      pill: null,
      bellEl: null,
      activityEl: null,
      startBtn: null,
      stopBtn: null,
      restartBtn: null,
    };
  }

  /** Apply one `project://start_requested` event: start the named process
   *  of that project if it is open here (idempotent on a live process — same
   *  guard as a click). Unknown project/process = ignored. */
  private applyStartRequested(p: ipc.ProjectStartRequestedEvent): void {
    if (!this.rowFor(p.project_id, p.name)) return;
    void this.startProcess(p.project_id, p.name);
  }

  /** Apply one `project://process_status` event to its process row (extracted
   *  from the Tauri event wiring so the interaction tests can drive it). */
  private applyProcessStatus(p: ipc.ProjectProcessStatusEvent): void {
    // Boundary: the row is addressed by (project_id, name) — two open
    // projects can each own a process of the same name, and this event must
    // land on ITS project's row only.
    const row = this.rowFor(p.project_id, p.name);
    if (!row) return;
    const wasStopping = row.stopping ?? false;
    row.stopping = p.stopping ?? false;
    row.status = (p.status ?? row.status) as RailStatus;
    row.exitCode = p.exit_code ?? null;
    if (p.term_id !== null && p.term_id !== undefined) row.termId = p.term_id;
    // The end of a clean stop: the row is stopped now that nothing it
    // started is left, and only now does its pane go.
    if (wasStopping && !row.stopping && row.status === "stopped") {
      this.finishProcessStop(row);
      return;
    }
    // Noticing prompts only, its output marked nothing while it ran: an
    // exit it did not mean is the notice, unless its pane is on screen.
    if (
      isErrorExit(row.status, row.exitCode) &&
      !row.activity &&
      this.commandNotice(row.notify) === "prompts" &&
      !this.commandShown(row.termId, this.paneFor?.kind === "command" && this.paneFor.projectId === row.projectId && this.paneFor.name === row.name)
    ) {
      row.activity = true;
      this.updateProcessBadges(row);
      this.aggregateBadge(row.projectId, "activity");
    }
    this.processRowChanged(row);
  }

  // --- notification events ----------------------------------------
  //
  // Every bell/notify goes through `notifications.decide` — the ONE decision
  // point. The old unconditional badge (which badged even the focused pane) is
  // gone: the focused-terminal rule says a focused terminal's event is
  // "suppress[ed] ENTIRELY — no OS notification AND no badge".

  /** `term://activity` — a hidden panel produced output. Not a notification
   *  event (no level, never an OS toast), but it shares the badge plumbing so
   *  a process card can show it too. */
  private applyActivity(p: ipc.TerminalEventDto): void {
    const entry = this.entries.get(p.term_id);
    if (!entry || p.term_id === this.activeId) return;
    // A command noticing prompts only: its output alone marks nothing (a
    // server's log lines are not news); bells, notifications, `blocked` and
    // an error exit still do, on their own paths.
    if (this.noticesPromptsOnly(entry)) return;
    // Same split as badgeEntry: process terminals have no rail row — the card
    // is their only badge surface, and the rail rebuild would change nothing.
    if (entry.kind === "process") {
      this.markProcessCard(entry, "activity");
      return;
    }
    this.entries.set(p.term_id, railReducer(entry, { type: "activity" }));
    // A collapsed project's bound terminal has no visible row — aggregate
    // onto its summary; the entry badge itself persists for expand.
    if (entry.kind === "project-shell" && entry.projectShell) {
      this.aggregateBadge(entry.projectShell.projectId, "activity");
    }
    this.renderRail();
  }

  /** Whether `entry` is a command (a project's or the workspace's) whose
   *  notice mode is `prompts`. Agents and plain terminals always notice
   *  output. */
  private noticesPromptsOnly(entry: RailEntry): boolean {
    if (entry.kind === "process" && entry.process) {
      const row = this.rowFor(entry.process.projectId, entry.process.name);
      return this.commandNotice(row?.notify) === "prompts";
    }
    if (entry.kind === "workspace-command" && entry.workspaceCommand) {
      return this.commandNotice(this.wsCmds.get(entry.workspaceCommand.name)?.notify) === "prompts";
    }
    return false;
  }

  /** `term://stats` — one terminal's process-tree cost. Not a
   *  notification event: no level, no badge, no OS toast, and it never marks a
   *  terminal as needing attention. Purely the two readouts.
   *
   *  Both gates matter. Rust already suppresses immaterial change, so an
   *  unchanged payload here is a redelivery or an exit's second zero — either
   *  way it must not cost a rail rebuild, which is the whole point of the
   *  "reserve the space" rule: stats appearing must not jitter or
   *  re-truncate row labels. */
  private applyStats(p: ipc.TerminalStatsEvent): void {
    if (!this.stats.apply(p)) return;
    const entry = this.entries.get(p.term_id);
    if (!entry) return;
    entry.panel.setSubprocessCount(this.stats.get(p.term_id)?.subprocCount ?? 0);
    this.renderRail();
  }

  /** `term://bell` — a BEL. All = bell → OS notification too;
   *  Important = bell → badge only; None = badges silently. Bells carry no
   *  body, so the numeric-only rule never applies to them. */
  private applyBell(p: ipc.TerminalEventDto): void {
    const entry = this.entries.get(p.term_id);
    if (!entry) return;
    const d = decide("bell", this.levelForEntry(entry), p.term_id === this.activeId, this.windowFocused);
    this.routeAttention(p.term_id, entry, "bell", d, this.entryLabel(entry), "Bell");
  }

  /** `term://notify` — OSC 9/777/99. OSC 9 sends an empty title and the
   *  message as the body, so an empty title falls back to the terminal's
   *  display name (a titleless toast is unattributable). A program's own
   *  title loses its leading status symbols, the way its row name does. */
  private applyNotify(p: ipc.TerminalEventDto): void {
    const entry = this.entries.get(p.term_id);
    if (!entry) return;
    const body = typeof p.body === "string" ? p.body : "";
    const own = typeof p.title === "string" ? stripStatusSymbols(p.title.trim()) : "";
    const title = own !== "" ? own : this.entryLabel(entry);
    const d = decide("notify", this.levelForEntry(entry), p.term_id === this.activeId, this.windowFocused, body);
    this.routeAttention(p.term_id, entry, "notify", d, title, body);
  }

  /** A bell or text notification from the terminal itself: programs often
   *  send both for one moment, so the pair is merged into ONE event before
   *  routing (see `attention_merge.ts`). A text right after a bell takes
   *  over the bell's entry in place — same spot, same read state, so the
   *  unread count does not move — and alerts only if the bell did not; a
   *  bell right after text or another bell adds nothing. Suppressed events
   *  (the user is looking at that terminal) produce nothing, so they neither
   *  merge nor become something to merge into. */
  private routeAttention(
    termId: number,
    entry: RailEntry,
    kind: "bell" | "notify",
    d: { osNotify: boolean; badge: boolean },
    title: string,
    body: string,
  ): void {
    if (!d.badge && !d.osNotify) return;
    const verdict = this.attention.check(termId, kind);
    if (verdict.action === "drop") return;
    if (verdict.action === "replace") {
      const prior = verdict.entry;
      const input = { termId, ...this.centerAttribution(entry), kind, title, body, waiting: kind === "notify" && isWaitingMessage(title, body) };
      if (this.center.replace(prior, input)) {
        if (d.badge) this.badgeEntry(termId, entry);
        const alertNow = d.osNotify && !verdict.alerted;
        if (alertNow) this.alert(prior);
        else this.banners.update(prior);
        this.attention.remember(termId, kind, prior, verdict.alerted || alertNow);
        return;
      }
    }
    // The bell's entry is gone (the center was cleared): record the text
    // anew, but a toast the bell already raised is not raised twice.
    const already = verdict.action === "replace" && verdict.alerted;
    const waiting = kind === "notify" && isWaitingMessage(title, body);
    const routed = this.routeDecision(termId, entry, kind, already ? { ...d, osNotify: false } : d, title, body, waiting);
    if (routed) this.attention.remember(termId, kind, routed.entry, routed.alerted || already);
  }

  /** `term://clipboard` — an OSC 52 store. A terminal with no rail row is
   *  not one the user can see or attribute, so its store is dropped. */
  private applyClipboard(p: ipc.TerminalEventDto): void {
    const entry = this.entries.get(p.term_id);
    if (!entry || typeof p.text !== "string") return;
    // The row's own name, not its title: a program sets its title, and the
    // prompt must name the asking terminal in words the program cannot pick.
    void this.clipboardGate.handle(p.term_id, entry.name, p.text);
  }

  /**
   * Act on one `decide()` answer — the single decision point's single
   * OUTPUT point. `decide()` itself stays a pure
   * 2-output function; this caller maps its `osNotify` onto the toast-vs-
   * banner split:
   *  - window UNFOCUSED → OS toast (as before);
   *  - window FOCUSED → in-app banner instead (the terminal is necessarily
   *    a non-active terminal, else it was suppressed — an OS toast for
   *    a window you are looking at is the wrong tool, and dev-build toasts
   *    attribute to PowerShell with dead clicks).
   * Badge outcomes are unchanged.
   *
   * Center recording: "An event is RECORDED iff decide() produced any output
   * (badge or toast) — focused-suppressed events do NOT enter the center,
   * matching the measured behavior" (verdict: "a
   * focused terminal's produces nothing at all, center included").
   */
  private routeDecision(
    termId: number,
    entry: RailEntry,
    kind: "bell" | "notify",
    d: { osNotify: boolean; badge: boolean },
    title: string,
    body: string,
    waiting = false,
  ): { entry: CenterEntry; alerted: boolean } | null {
    if (d.badge) this.badgeEntry(termId, entry);
    if (!d.badge && !d.osNotify) return null; // suppressed entirely: never recorded
    const recorded = this.center.record({
      termId,
      ...this.centerAttribution(entry),
      kind,
      title,
      body,
      ...(waiting ? { waiting } : {}),
    });
    if (d.osNotify) this.alert(recorded);
    return { entry: recorded, alerted: d.osNotify };
  }

  /** The toast-vs-banner split for one center entry that should alert. */
  private alert(recorded: CenterEntry): void {
    if (this.windowFocused) this.banners.show(recorded);
    else void this.api.osNotify(recorded.title, recorded.body);
  }

  /** Center attribution for one entry: process terminals carry their process
   *  name + project; project-bound shells their display label + project;
   *  plain shells attribute name only (label, no project). */
  private centerAttribution(entry: RailEntry): {
    projectId: number | null;
    processName: string | null;
  } {
    if (entry.kind === "process" && entry.process) {
      return { projectId: entry.process.projectId, processName: entry.process.name };
    }
    if (entry.kind === "project-shell" && entry.projectShell) {
      return { projectId: entry.projectShell.projectId, processName: this.entryLabel(entry) };
    }
    // An agent spawned into a project attributes to it.
    return { projectId: entry.agent?.projectId ?? null, processName: this.entryLabel(entry) };
  }

  /** Banner-card / drawer-row click: the v1 implicit action — focus that
   *  terminal (expand its project when it has one and it is still open, then
   *  activate — the activateActiveRow shape). Activation is also what clears
   *  the badge. A terminal that no longer exists just expands the
   *  project (the entry stays readable in the center). */
  private focusCenterEntry(entry: CenterEntry): void {
    this.center.markRead(entry);
    if (entry.brokerAsk !== undefined) {
      // The person clicked the notification in this window: only now does
      // the approval window open.
      void this.brokerAsks.open(entry.brokerAsk);
      return;
    }
    if (entry.notice !== undefined) {
      this.openNoticeEntry(entry.notice);
      return;
    }
    if (entry.view !== undefined) {
      if (BUILT_VIEWS.includes(entry.view as RailView) && this.tabViews().includes(entry.view as RailView)) {
        this.openSourceView(entry.view as RailView);
      }
      return;
    }
    if (entry.projectId !== null && this.openProjects.has(entry.projectId)) {
      this.expandProject(entry.projectId, { follow: !this.entries.has(entry.termId) });
    }
    if (this.entries.has(entry.termId)) this.activate(entry.termId);
  }

  /** The footer bell's unread chip, driven by the center subscription. */
  private updateBellBadge(): void {
    const n = this.center.unread;
    this.bellCount.textContent = n > 99 ? "99+" : String(n);
    this.bellCount.style.display = n > 0 ? "block" : "none";
  }

  private ensureDrawer(): NotifyDrawer {
    if (!this.drawer) {
      this.drawer = new NotifyDrawer({
        center: this.center,
        container: this.root,
        onFocus: (entry) => this.focusCenterEntry(entry),
        projectLabel: (id) => this.projectLabel(id),
        now: this.now,
        // The bell is the drawer's toggle: without the anchor exclusion its
        // press would dismiss on mousedown and re-open on the same click
        // (the ▾-menu trap).
        anchors: [this.bellBtn],
        // Active notices sit above the history, so a dismissed toast can
        // still be found while its notice holds.
        tray: this.notices.tray,
      });
    }
    return this.drawer;
  }

  private openDrawer(): void {
    this.ensureDrawer().open();
  }

  private toggleDrawer(): void {
    this.ensureDrawer().toggle();
  }

  /** The terminal's display name (rail row / process card label). A stored
   *  title can be the EMPTY string (`term://title` with "" is kept verbatim),
   *  and `??` passes it through — an empty/whitespace title must fall back to
   *  the name or toasts fire unattributable (review finding). */
  private entryLabel(entry: RailEntry): string {
    const title = entry.title?.trim();
    return title ? title : entry.name;
  }

  /** Badge one entry. Shells badge via the rail reducer + rail render;
   *  process terminals badge ONLY their process card — renderRail skips
   *  process entries entirely, so writing reducer state + rebuilding the rail
   *  for them was pure churn per badged event (review finding). */
  private badgeEntry(id: number, entry: RailEntry): void {
    if (entry.kind === "process") {
      this.markProcessCard(entry, "bell");
      return;
    }
    this.entries.set(id, railReducer(entry, { type: "bell" }));
    // A collapsed project's bound terminal aggregates onto its summary row
    //; the entry badge itself persists for the next expand.
    if (entry.kind === "project-shell" && entry.projectShell) {
      this.aggregateBadge(entry.projectShell.projectId, "bell");
    }
    this.renderRail();
  }

  /** Light a process card's bell/activity badge in place (no row rebuild —
   *  updateProcessRow's rule: rebuilding drops focus mid-interaction). A
   *  collapsed project's card DOM is detached, but the row STATE persists and
   *  repaints on expand; the event also aggregates onto the summary row. */
  private markProcessCard(entry: RailEntry, kind: "bell" | "activity"): void {
    if (entry.kind !== "process" || !entry.process) return;
    const row = this.rowFor(entry.process.projectId, entry.process.name);
    if (!row || row.termId !== entry.id) return;
    if (kind === "bell") row.bell = true;
    else row.activity = true;
    this.updateProcessBadges(row);
    this.aggregateBadge(entry.process.projectId, kind);
    // A badge on a process card is an ATTENTION change for its
    // ACTIVE row, and this path never reaches renderRail or
    // processRowChanged — hook here too (activeSig-guarded).
    this.renderActiveSection();
  }

  /**
   * The level in force for one terminal: per-process override → project
   * default → 'all'.
   *
   * PROJECT-BOUND SHELLS resolve their OWNING project: a bound terminal
   * takes ITS project's default (then 'all'), regardless of which project is
   * active — this replaced the active-project hack for these terminals. No
   * per-terminal override exists for them yet (inherit-only), so the
   * override tier is null; the command-row submenu pattern is where one
   * would attach.
   *
   * PLAIN WORKSPACE SHELLS have no project: they follow the EXPANDED
   * project's default when one is expanded, else 'all'.
   * Rationale: the picker reads "Notification level" for the whole window's
   * current context, and a shell opened while working in a project is part of
   * that context — a user who silences a project would otherwise still be
   * toasted by the shell sitting next to it.
   */
  private levelForEntry(entry: RailEntry): Level {
    if (entry.kind === "process" && entry.process) {
      const row = this.rowFor(entry.process.projectId, entry.process.name);
      return resolveLevel(row?.notificationLevel, this.projectDefaultLevel(entry.process.projectId));
    }
    if (entry.kind === "project-shell" && entry.projectShell) {
      return resolveLevel(null, this.projectDefaultLevel(entry.projectShell.projectId));
    }
    if (entry.agent) {
      // An agent: its record's override, then its own project's default —
      // or, unbound, the plain-shell rule below.
      const project = entry.agent.projectId ?? this.expandedProjectId;
      return resolveLevel(this.agentRecordOf(entry)?.agent?.notificationLevel, this.projectDefaultLevel(project));
    }
    return resolveLevel(null, this.projectDefaultLevel(this.expandedProjectId));
  }

  /** The record an entry runs for, when it has one. */
  private agentRecordOf(entry: RailEntry): RecordRow | undefined {
    return entry.recordId ? this.records.get(entry.recordId) : undefined;
  }

  /** The stored RAW project default for `id` (null when no project / unset). */
  private projectDefaultLevel(id: number | null): string | null {
    if (id === null) return null;
    return this.projects.get(id)?.notificationLevel ?? null;
  }

  /** The EXPANDED project's state, or null when none is expanded. */
  private expandedState(): ProjectState | null {
    return this.expandedProjectId === null
      ? null
      : (this.openProjects.get(this.expandedProjectId) ?? null);
  }

  /** One process row, addressed by (project id, name) — never by name alone
   *  (the same name can exist in two open projects). */
  private rowFor(projectId: number, name: string): ProcessRow | undefined {
    return this.openProjects.get(projectId)?.processRows.get(name);
  }

  private readonly onWindowFocus = (): void => {
    this.windowFocused = true;
    this.recheckUnavailableFolders();
  };

  private readonly onWindowBlur = (): void => {
    this.windowFocused = false;
  };

  private renderRail(): void {
    this.railList.textContent = "";
    // Only plain WORKSPACE shells get rail rows: project processes and
    // project-bound terminals live in the project section (their panels are
    // still in `entries` for activation/LRU), and every agent renders in an
    // AGENTS section — the expanded project's or the workspace's.
    let count = 0;
    for (const [id, entry] of this.entries) {
      if (entry.kind === "process" || entry.kind === "workspace-command" || entry.kind === "project-shell" || entry.agent) {
        continue;
      }
      count += 1;
      this.railList.appendChild(this.buildTerminalRow(id, entry));
    }
    // Stopped workspace shells (and attached sources' job panes) follow the
    // live ones and count in the total.
    for (const rec of this.stoppedShellRecords()) {
      if (rec.projectId !== null) continue;
      count += 1;
      this.railList.appendChild(this.buildRecordRow(rec, "chappa-workspace-record-row"));
    }
    this.railCount.textContent = String(count);
    this.renderWorkspaceAgents();
    // The project subsections are the rail's sibling surfaces: every state
    // change that repaints one repaints the others, so a bound terminal's or
    // agent's status / title / badge lands without duplicating the call sites.
    this.renderProjectTerminals();
    this.renderProjectAgents();
    // ACTIVE re-derives with the rail too: entry status, titles and
    // shell badges all route through here. activeSig makes a no-change free.
    this.renderActiveSection();
    // The strip follows the shown entry's status the same way.
    this.renderFrozenStrip();
    this.syncCommandSelection();
    this.syncStackEmpty();
    this.syncSwitcherLabel();
  }

  /** The switcher names whose pane is in front: the expanded project's, or
   *  "Workspace" while a workspace pane is (it belongs to no project, so
   *  naming the expanded one would claim it); "Project…" with no project
   *  expanded. */
  private syncSwitcherLabel(): void {
    const id = this.expandedProjectId;
    const shown: PagePrev =
      this.paneFor !== null ? { pane: this.paneFor } : this.activeId !== null ? { termId: this.activeId } : null;
    const label =
      id === null
        ? "Project…"
        : this.isWorkspacePane(shown)
          ? "Workspace"
          : (this.projects.get(id)?.name ?? `project ${id}`);
    if (this.switcher.textContent !== label) this.switcher.textContent = label;
  }

  /** Whether a command card's pane is the one on screen: its live pane is
   *  the active entry, or its record card is the pane in front. */
  private commandShown(termId: number | null, isPaneTarget: boolean): boolean {
    if (this.paneFor !== null) return isPaneTarget;
    return termId !== null && termId === this.activeId;
  }

  /** Mark exactly the command card whose pane is on screen, in every
   *  COMMANDS section (each open project's and the workspace's), and clear
   *  the rest. Every way the pane changes (a click, the keyboard, a
   *  TERMINALS or ACTIVE row, a notification, a page) ends here. */
  private syncCommandSelection(): void {
    const target = this.paneFor;
    for (const s of this.openProjects.values()) {
      for (const r of s.processRows.values()) {
        const isTarget = target?.kind === "command" && target.projectId === r.projectId && target.name === r.name;
        r.el?.classList.toggle("active", this.commandShown(r.termId, isTarget));
      }
    }
    for (const r of this.wsCmds.values()) {
      const isTarget = target?.kind === "workspace-command" && target.name === r.name;
      r.el?.classList.toggle("active", this.commandShown(r.termId, isTarget));
    }
  }

  /** Records of `kind` with no terminal attached in this window: the
   *  stopped rows. */
  private stoppedRecords(kind: RecordRow["kind"]): RecordRow[] {
    const out: RecordRow[] = [];
    for (const rec of this.records.values()) {
      if (rec.kind !== kind) continue;
      if (rec.termId !== null && this.entries.has(rec.termId)) continue;
      out.push(rec);
    }
    return out;
  }

  /** The stopped rows of the TERMINALS sections: shells, and the panes
   *  sources opened for their jobs (live, those are terminal rows too). */
  private stoppedShellRecords(): RecordRow[] {
    return [...this.stoppedRecords("terminal"), ...this.stoppedRecords("job")];
  }

  /** Fill in a record's stored facts (a job's origin) from the list, for a
   *  row this window first learned from a broadcast. */
  private async refreshRecordFacts(recordId: string): Promise<void> {
    let list: ipc.RecordDto[];
    try {
      list = (await this.api.listRecords()) ?? [];
    } catch {
      return;
    }
    const dto = list.find((r) => r.record_id === recordId);
    const rec = this.records.get(recordId);
    if (!dto || !rec) return;
    rec.job = recordRowFromDto(dto).job;
    if (this.isPaneFor(recordId)) this.showRecordPane({ kind: "record", recordId });
    this.renderRail();
    this.renderDashboard();
  }

  /** A stopped agent record renders in the expanded project's AGENTS
   *  section by the same predicate as a live agent; otherwise in the
   *  workspace list. */
  private recordInExpandedSection(rec: RecordRow): boolean {
    return this.expandedProjectId !== null && rec.projectId === this.expandedProjectId;
  }

  /** The live term id of a record, or null when none is attached. */
  private readonly liveTermOf = (recordId: string): number | null => {
    const termId = this.records.get(recordId)?.termId ?? null;
    return termId !== null && this.entries.has(termId) ? termId : null;
  };

  /** One section's agent rows: live entries plus stopped records. */
  private agentItems(entries: Array<[number, RailEntry]>, recs: RecordRow[]): AgentItem[] {
    const items = [
      ...entries.map(([id, entry]): AgentItem => ({ type: "entry", id, entry })),
      ...recs.map((rec): AgentItem => ({ type: "record", rec })),
    ];
    // Favorites first within the surface, like COMMANDS; the sort is stable,
    // so the order otherwise holds and children still nest under parents.
    return items.sort((a, b) => Number(this.itemFavorite(b)) - Number(this.itemFavorite(a)));
  }

  /** Whether an agent row's record is a favorite. */
  private itemFavorite(item: AgentItem): boolean {
    const rec = item.type === "record" ? item.rec : this.agentRecordOf(item.entry);
    return rec?.agent?.favorite ?? false;
  }

  /** The filled star a favorite agent row wears after its name (the
   *  command card's star, display only: the menu is the toggle). */
  private favoriteStar(): HTMLElement {
    const star = document.createElement("span");
    star.className = "chappa-process-star on chappa-agent-star";
    star.textContent = "★";
    star.title = "Favorite";
    return star;
  }

  /** What a stopped row renders, for the sections' repaint signatures. */
  private recordSig(rec: RecordRow): string {
    return [rec.recordId, recordLabel(rec), rec.status, rec.agent?.favorite, this.isPaneFor(rec.recordId)].join("\u001f");
  }

  private isPaneFor(recordId: string): boolean {
    return this.paneFor?.kind === "record" && this.paneFor.recordId === recordId;
  }

  /**
   * One stopped row: a dim status dot and the name — no CPU chip, no ×
   * (closing is what made it a stopped row). Hover shows ▶, the command
   * card's start button; a click fronts the record card. Same row class as
   * a live row, so a section's row count is one per record either way.
   */
  private buildRecordRow(rec: RecordRow, extraClass: string, depth = 0, lastChild = false): HTMLElement {
    const row = document.createElement("button");
    row.className = "chappa-rail-item chappa-record-row";
    row.classList.add(extraClass);
    row.dataset.recordId = rec.recordId;
    row.classList.toggle("active", this.isPaneFor(rec.recordId));
    row.style.position = "relative";
    if (depth > 0) {
      row.classList.add("chappa-rail-child");
      if (lastChild) row.classList.add("chappa-rail-child-last");
      row.style.setProperty("--chappa-sub-depth", String(Math.min(depth, 3)));
    }
    const label = recordLabel(rec);
    row.title = `${label} (${rec.status})`;
    row.addEventListener("click", () => this.activateRecord(rec.recordId));
    const dot = document.createElement("span");
    dot.className = `chappa-status-dot ${rec.status} dim`;
    dot.title = rec.status;
    const name = document.createElement("span");
    name.className = "chappa-rail-name";
    name.textContent = label;
    row.append(dot, name);
    // The last run left a summary: a quiet marker, its first line as the
    // tooltip (the card shows the whole thing).
    const posted = runSummary(rec.lastRun);
    if (posted) {
      const marker = document.createElement("span");
      marker.className = "chappa-rail-summary";
      marker.textContent = "≡";
      marker.title = firstLine(posted.text);
      row.append(marker);
    }
    if (rec.kind === "agent") {
      row.classList.add("agent");
      if (rec.agent?.favorite) row.append(this.favoriteStar());
      row.addEventListener("contextmenu", (e) => this.showAgentMenu(e, rec.recordId, null));
      if (extraClass === "chappa-workspace-agent-row" && rec.projectId !== null) {
        const project = this.badgeFor(rec.projectId);
        project.classList.add("chappa-rail-project");
        row.append(project);
      }
    }
    // A job is run again from its source, never from its row: no ▶.
    if (rec.kind === "job") {
      row.classList.add("chappa-job-row");
      if (rec.job) row.title = `${rec.name} (${rec.status}) — ${rec.job.sourceLabel}`;
      return row;
    }
    const start = document.createElement("button");
    start.className = "chappa-record-start";
    start.textContent = "▶";
    start.title = startLabel(rec.kind).replace("▶ ", "");
    start.addEventListener("mousedown", (e) => e.preventDefault());
    start.addEventListener("click", (e) => {
      e.stopPropagation();
      void this.startRecordRow(rec.recordId);
    });
    row.append(start);
    return row;
  }

  /** Click on a stopped row: front its card (a row whose terminal is
   *  attached activates that terminal instead). */
  activateRecord(recordId: string): void {
    const rec = this.records.get(recordId);
    if (!rec) return;
    const termId = this.liveTermOf(recordId);
    if (termId !== null) {
      this.activate(termId);
      return;
    }
    this.showRecordPane({ kind: "record", recordId });
  }

  /**
   * The workspace AGENTS subsection: every agent row NOT in the expanded
   * project's section (unbound agents, and agents of an open-but-collapsed or
   * never-opened project) — the mirror image of that section's predicate, so
   * a row can never render twice or vanish. Rendered as a forest with a FLAT
   * running/total count, exactly like the project section.
   */
  private renderWorkspaceAgents(): void {
    const rows: Array<[number, RailEntry]> = [];
    for (const [id, entry] of this.entries) {
      if (entry.agent && !this.agentInExpandedSection(entry)) rows.push([id, entry]);
    }
    const recs = this.stoppedRecords("agent").filter((r) => !this.recordInExpandedSection(r));
    // Stopped records count in the total, never in the running half.
    const running = rows.filter(([, e]) => isLive(e.status)).length;
    this.wsAgentList.textContent = "";
    for (const { item, depth, lastChild } of forestRows(this.agentItems(rows, recs), this.liveTermOf)) {
      this.wsAgentList.appendChild(
        item.type === "entry"
          ? this.buildTerminalRow(item.id, item.entry, "chappa-workspace-agent-row", depth, lastChild)
          : this.buildRecordRow(item.rec, "chappa-workspace-agent-row", depth, lastChild),
      );
    }
    this.wsAgentCount.textContent = `${running}/${rows.length + recs.length}`;
  }

  /** An agent row that renders in the EXPANDED project's AGENTS
   *  subsection — `agent.projectId` names it and it is the one project
   *  carrying the section. The mirror image of the rail's exclusion above. */
  private agentInExpandedSection(entry: RailEntry): boolean {
    return (
      entry.kind === "agent" &&
      this.expandedProjectId !== null &&
      entry.agent?.projectId === this.expandedProjectId
    );
  }

  /**
   * One terminal row: status dot, name/title, activity + bell badges, exit
   * code and ×. Shared by the workspace rail, the project TERMINALS and the
   * project AGENTS subsections — the "same row anatomy as the rail,
   * shared code where it exists (do NOT fork renderRail; extract the row
   * builder if needed)".
   *
   * `extraClass` marks the subsection variant so tests and CSS can address
   * it; the anatomy itself is identical by construction.
   *
   * Nesting: `depth > 0` adds `chappa-rail-child` (the indent is a
   * CSS custom property `--chappa-sub-depth`, whose VALUE is capped at 3 — a
   * visual cap only) and `lastChild` adds `chappa-rail-child-last`, so the
   * CSS draws the dashed tree connector with the guide stopping at the last
   * child's dot. Everything else on the row is unchanged.
   */
  private buildTerminalRow(
    id: number,
    entry: RailEntry,
    extraClass?: string,
    depth = 0,
    lastChild = false,
  ): HTMLElement {
    const row = document.createElement("button");
    row.className = "chappa-rail-item";
    if (extraClass) row.classList.add(extraClass);
    row.classList.toggle("active", id === this.activeId);
    row.style.position = "relative";
    if (depth > 0) {
      row.classList.add("chappa-rail-child");
      if (lastChild) row.classList.add("chappa-rail-child-last");
      // The INDENT value is the visual cap (3); the model depth is unbounded.
      row.style.setProperty("--chappa-sub-depth", String(Math.min(depth, 3)));
    }
    row.title = entry.title ?? entry.name;
    row.addEventListener("click", () => this.activate(id));
    row.addEventListener("auxclick", (e) => {
      if (e.button === 1) void this.closePanel(id);
    });

    const dot = document.createElement("span");
    dot.className = `chappa-status-dot ${entry.status}`;
    dot.title = entry.status;
    const name = document.createElement("span");
    name.className = "chappa-rail-name";
    name.textContent = entry.title ?? entry.name;
    // The `N%` readout. The span is ALWAYS in the row at a fixed width,
    // empty when there is nothing to show: stats appearing and disappearing
    // must not jitter the row or
    // re-truncate the
    // label, and the only way to guarantee that is to reserve the space rather
    // than add and remove an element. Running terminals only — a stopped
    // shell's last reading is a stale number pretending to be live.
    const cpu = document.createElement("span");
    cpu.className = "chappa-rail-cpu";
    const stats = entry.status === "running" ? this.stats.get(id) : null;
    const chip = stats ? statsChip(stats) : "";
    cpu.textContent = chip;
    if (chip) cpu.title = statsTooltip(stats!);
    row.append(dot, name);
    // Agent rows: a muted model tag after the name, a container
    // state dot for docker-exec runtimes (tooltip: status + uptime +
    // bridge), and the attention ring on a bridge fault.
    if (entry.agent) {
      row.classList.add("agent");
      if (this.agentRecordOf(entry)?.agent?.favorite) row.append(this.favoriteStar());
      row.addEventListener("contextmenu", (e) => this.showAgentMenu(e, entry.recordId ?? null, id));
      // On the WORKSPACE surface a bound agent wears its project's badge:
      // the row is there because its project is not the expanded one, so the
      // title alone cannot say where it works.
      if (extraClass === "chappa-workspace-agent-row" && entry.agent.projectId !== null) {
        const project = this.badgeFor(entry.agent.projectId);
        project.classList.add("chappa-rail-project");
        row.append(project);
      }
      if (entry.agent.model) {
        const model = document.createElement("span");
        model.className = "chappa-rail-model";
        model.textContent = entry.agent.model;
        model.title = `model ${entry.agent.model}`;
        row.append(model);
      }
      // A CLI that runs as another account says which.
      if (entry.agent.runAs) {
        const account = document.createElement("span");
        account.className = "chappa-rail-runas";
        account.textContent = runAsLabel(entry.agent.runAs);
        account.title = `runs as the local account ${entry.agent.runAs}`;
        row.append(account);
      }
      if (entry.agent.runtime.kind === "docker_exec") {
        const container = document.createElement("span");
        const status = entry.agent.container?.status ?? "unknown";
        container.className = `chappa-rail-container ${status}`;
        container.title = containerTooltip(entry.agent);
        row.append(container);
      }
      if (bridgeFault(entry.agent)) {
        row.classList.add("attention");
        row.dataset.bridge = entry.agent.bridge;
      }
      // The transport tag and the typed agent-waiting ring.
      if (entry.agent.transport === "json") {
        const transport = document.createElement("span");
        transport.className = "chappa-rail-transport";
        transport.textContent = "json";
        transport.title = "structured transport (machine-mode JSON, transcript view)";
        row.append(transport);
      }
    }
    // Deliveries from MCP, the control surface and timers held back (by
    // data safety, or because an agent's message met a question on this
    // pane's screen): how many wait. A click lets the person release or
    // drop each one.
    const held = heldCount(this.dataSafety, id);
    if (held > 0) {
      const marker = document.createElement("span");
      marker.className = "chappa-rail-held";
      marker.textContent = heldText(held);
      marker.title = heldTitle(heldEntries(this.dataSafety, id));
      marker.addEventListener("click", (e) => {
        e.stopPropagation();
        void this.reviewHeld(id);
      });
      row.append(marker);
    }
    // The typed attention tier (agent-waiting, or a program reporting
    // `blocked`): read off the entry, never recomputed here.
    if (isWaiting(entry)) {
      row.classList.add("attention");
      row.dataset.attention = "agent-waiting";
      row.title = `${row.title} — ${entry.attention === "agent-waiting" ? "waiting for your input" : "blocked, waiting for you"}`;
    } else if (entry.attention !== null) {
      row.classList.add("attention");
      row.dataset.attention = entry.attention;
    }
    row.append(cpu);

    if (entry.activity) {
      const activity = document.createElement("span");
      activity.className = "chappa-rail-activity";
      activity.title = "produced output while hidden";
      row.append(activity);
    }
    if (entry.bell) {
      const bell = document.createElement("span");
      bell.className = "chappa-rail-bell";
      bell.append(bellIcon());
      bell.title = "bell rang while hidden";
      row.append(bell);
    }
    if (entry.status === "exited" || entry.status === "failed") {
      const code = document.createElement("span");
      code.className = "chappa-exit-code";
      code.textContent = entry.exitCode === null ? "?" : String(entry.exitCode);
      code.title = `exit code ${code.textContent}`;
      row.append(code);
    }
    // A run being stopped cleanly says so until it is gone, and its × cuts
    // the grace period short.
    const stopping = entry.stopping === true;
    if (stopping) {
      const pill = document.createElement("span");
      pill.className = "chappa-status-pill stopping";
      pill.textContent = "Stopping…";
      row.append(pill);
    }

    const close = document.createElement("button");
    close.className = "chappa-rail-close";
    close.textContent = "×";
    close.title = stopping ? "Force stop" : "Close";
    close.addEventListener("click", (e) => {
      e.stopPropagation();
      if (stopping) void this.forceStopTerminal(id);
      else void this.closePanel(id);
    });
    row.append(close);
    return row;
  }

  // --- settings pane + new-terminal menu --------------------------

  /** Gear click: open/close the full-window settings view. The pane is built
   *  lazily and kept (its subscription is what re-syncs controls after a Rust
   *  clamp). The pane has no outside-click dismiss, so the gear
   *  no longer needs registering as its anchor. */
  private ensureSettingsPane(): SettingsPane {
    if (!this.settingsPane) {
      this.settingsPane = new SettingsPane({
        store: this.settings,
        agentTools: this.agentTools,
        projects: this.projectsSettingsApi(),
        workspace: this.workspaceSettingsApi(),
        sources: this.sources,
        restartSource: (source) => this.restartSource(source),
        addSource: this.addSourceDeps(),
        onClose: () => {
          this.gear.classList.remove("open");
          if (this.activeId !== null) this.entries.get(this.activeId)?.panel.focusInput();
        },
        showTerminal: (id) => this.showTerminalSoon(id),
        openAutomationApproval: (target) => void this.openAutomationApproval(target),
      });
    }
    return this.settingsPane;
  }

  /** What Settings ▸ Sources ▸ Add source calls: the broker for the
   *  service and its token, the project list, and the same save as Add
   *  command (its answer adopted the same way). */
  private addSourceDeps(): AddSourceDeps {
    return {
      addService: (def) => realBrokerApi.addService(def),
      setToken: (service, token) => realBrokerApi.setToken(service, token),
      allowPlainHttp: (service, host) => realBrokerApi.allowPlainHttp(service, host),
      serviceNames: async () => (await realBrokerApi.state()).services.map((s) => s.name),
      projects: async () => (await ipc.listProjects()).map((p) => ({ id: p.id, name: p.name })),
      saveProcess: async (projectId, def) => {
        const rows = await this.api.saveProjectProcess(projectId, null, def);
        this.applyMutationAnswer(projectId, rows);
      },
      test: (kind, service, repos) => ipc.addSourceTest(kind, service, repos),
      nodeCheck: () => ipc.addSourceNodeCheck(),
      confirm: (message, okLabel) => confirmDialog(message, { okLabel, safeDefault: true }),
    };
  }

  /** What the Settings Projects tab reads and calls: the stored list with
   *  the open flag, and the app's own rename / identity / remove / add flows
   *  (their validation, confirms and repaints included). */
  private projectsSettingsApi(): ProjectsSettingsApi {
    return {
      list: () =>
        [...this.projects.values()].map((p) => ({
          id: p.id,
          name: p.name,
          path: p.path,
          initials: p.initials ?? null,
          color: p.color ?? null,
          open: this.openProjects.has(p.id),
          secretScan: p.secretScan ?? null,
        })),
      rename: async (id, name) => {
        const err = await this.renameProjectApply(id, name);
        if (err) throw new Error(err);
      },
      setIdentity: (id, initials, color) => this.setProjectIdentityApply(id, initials, color),
      setSecretScan: async (id, enabled) => {
        await this.api.setProjectSecretScan(id, enabled);
        const current = this.projects.get(id);
        if (current) {
          this.projects.set(id, { ...current, secretScan: enabled });
          this.settingsPane?.refreshProjects();
        }
      },
      remove: (id) => this.removeProjectFlow(id),
      add: () => this.addProjectFlow(),
      stackLine: async (id) => ipc.stackChoiceLine(await ipc.projectStackChoice(id)),
    };
  }

  /** Show terminal `id`, which the backend just started for the person (a
   *  CLI login): settings close, and the terminal comes to the front as soon
   *  as this window knows it (its `term://created` broadcast may land before
   *  or after the command's answer). */
  showTerminalSoon(id: number): void {
    if (this.settingsPane?.isOpen()) {
      this.settingsPane.close();
      this.gear.classList.remove("open");
    }
    if (this.entries.has(id)) {
      this.showAfterAdopt = null;
      this.activate(id);
    } else {
      this.showAfterAdopt = id;
    }
  }

  toggleSettings(): void {
    const pane = this.ensureSettingsPane();
    pane.toggleOpen();
    this.gear.classList.toggle("open", pane.isOpen());
  }

  /** Open settings on one tab — the deep link the empty New agent menu
   *  takes to the Agents tab. */
  openSettings(tab?: SettingsTab): void {
    const pane = this.ensureSettingsPane();
    pane.open(tab);
    this.gear.classList.add("open");
  }

  /** The settings overlay, once opened (tests drive its controls). */
  get settingsPaneElement(): HTMLElement | null {
    return this.settingsPane?.element ?? null;
  }

  private toggleNewTermMenu(): void {
    if (this.newTermMenu.style.display === "none") {
      this.renderNewTermMenu();
      this.newTermMenu.style.display = "block";
      this.revealRailMenu(this.newTermMenu);
    } else {
      this.hideNewTermMenu();
    }
  }

  private hideNewTermMenu(): void {
    this.newTermMenu.style.display = "none";
  }

  /** The profile list: "Default shell" plus every ENABLED shell profile.
   *  A disabled profile is absent — that is what the enable toggle means.
   *
   *  Shared with the project TERMINALS subsection's ▾ ("the profile
   *  ▾ if the rail's menu reuses cheaply"). The class names are per-host so
   *  each surface's selectors keep matching only its OWN menu; the option set
   *  and the spawn semantics are one implementation. */
  private fillProfileMenu(
    menu: HTMLElement,
    optionClass: string,
    emptyClass: string,
    pick: (profile?: string) => void,
  ): void {
    menu.textContent = "";
    const option = (label: string, profile?: string): void => {
      const btn = document.createElement("button");
      btn.className = optionClass;
      btn.textContent = label;
      if (profile) btn.dataset.profile = profile;
      btn.addEventListener("mousedown", (e) => e.stopPropagation());
      btn.addEventListener("click", () => pick(profile));
      menu.appendChild(btn);
    };
    option("Default shell");
    const enabled = this.settings.get().shellProfiles.filter((p) => p.enabled);
    for (const p of enabled) option(p.name, p.name);
    if (enabled.length === 0) {
      const empty = document.createElement("div");
      empty.className = emptyClass;
      empty.textContent = "No enabled shell profiles";
      menu.appendChild(empty);
    }
  }

  private renderNewTermMenu(): void {
    this.fillProfileMenu(this.newTermMenu, "chappa-new-term-option", "chappa-new-term-empty", (profile) => {
      this.hideNewTermMenu();
      void this.newShell(undefined, profile);
    });
  }

  // --- agents (shares the spawner) -------------------------

  /**
   * Build a New agent spawner: the button plus its dropdown of the
   * ENABLED agent tools. ONE builder for both surfaces (the workspace
   * AGENTS header and the project AGENTS section) — the affordance
   * is the same widget, not a copy: same classes, same option anatomy, same
   * dismiss discipline. `pick` is the only difference (the workspace spawner
   * keeps the binding, the section one names the project explicitly);
   * `onOpen` runs when the menu opens (the workspace spawner also closes the
   * terminal menu — the behaviour).
   */
  private buildAgentSpawner(pick: (toolId: number) => void, onOpen?: () => void): AgentSpawner {
    const btn = document.createElement("button");
    btn.className = "chappa-new-agent";
    btn.textContent = PLUS_GLYPH;
    btn.title = "New agent";
    btn.addEventListener("mousedown", (e) => e.preventDefault());
    const menu = document.createElement("div");
    menu.className = "chappa-new-agent-menu";
    menu.style.display = "none";
    const hide = (): void => {
      menu.style.display = "none";
    };
    const spawner: AgentSpawner = { btn, menu, hide };
    btn.addEventListener("click", () => {
      if (menu.style.display === "none") {
        // One New agent menu at a time: opening one closes the other
        // surface's (the workspace and project spawners are siblings in the
        // rail), the terminal-menu behaviour for the workspace one.
        for (const s of this.agentSpawners) if (s !== spawner) s.hide();
        onOpen?.();
        this.fillAgentMenu(menu, pick);
        menu.style.display = "block";
        this.revealRailMenu(menu);
        // The store loads lazily (boot never loads it), so a cold session —
        // or a tool added in the settings pane of a PREVIOUS session — showed
        // "No enabled agent tools" until settings happened to load the list
        // (2026-08-31). Refresh on open and refill if still showing;
        // the sync fill above keeps the menu instant when the cache is warm.
        void this.agentTools.load().then(() => {
          if (menu.style.display !== "none") this.fillAgentMenu(menu, pick);
        });
      } else {
        hide();
      }
    });
    this.agentSpawners.push(spawner);
    // Same capture-phase dismiss as the other rail menus (shared
    // helper). Preserved drift: the button is anchor-excluded; no Escape.
    this.dismissUnbinds.push(
      registerDismiss({
        isOpen: () => menu.style.display !== "none",
        dismiss: hide,
        inside: [menu, btn],
      }),
    );
    return spawner;
  }

  /** Hide every New agent menu (a pick closes the menus before it spawns). */
  private hideAgentMenus(): void {
    for (const s of this.agentSpawners) s.hide();
  }

  /** ENABLED tools only — a disabled tool is absent, exactly like a disabled
   *  shell profile. */
  private fillAgentMenu(menu: HTMLElement, pick: (toolId: number) => void): void {
    menu.textContent = "";
    const tools = this.agentTools.enabled();
    for (const tool of tools) {
      const btn = document.createElement("button");
      btn.className = "chappa-new-agent-option";
      btn.dataset.toolId = String(tool.id);
      btn.textContent = tool.model ? `${tool.name} · ${tool.model}` : tool.name;
      btn.title = `${tool.tool_type} · ${tool.runtime.kind === "docker_exec" ? tool.runtime.container : tool.runtime.kind}`;
      btn.addEventListener("mousedown", (e) => e.stopPropagation());
      btn.addEventListener("click", () => {
        this.hideAgentMenus();
        pick(tool.id);
      });
      menu.appendChild(btn);
    }
    if (tools.length === 0) {
      // A deep link, not a dead end: the line opens the Agents tab.
      const empty = document.createElement("button");
      empty.type = "button";
      empty.className = "chappa-new-agent-empty";
      empty.textContent = "No enabled agent tools — add one in Settings";
      empty.title = "Open the Agents settings";
      empty.addEventListener("mousedown", (e) => e.preventDefault());
      empty.addEventListener("click", () => {
        this.hideAgentMenus();
        this.openSettings("agents");
      });
      menu.appendChild(empty);
    }
  }

  /**
   * Spawn an agent from tool `toolId` into project `projectId` (cwd + the
   * identity env's CHAPPA_AI_PROJECT_ID), or into the workspace when it is
   * null, with an EMPTY prompt. Same panel path as a shell; the `spawn` seam
   * (the project-process precedent) calls `spawn_agent` with the frames
   * channel and keeps the response so the entry carries the agent block from
   * the first render. Every caller names its scope: the project AGENTS
   * section's spawner its project, the workspace spawner none. There is no
   * fallback to the expanded project — an agent added from the workspace
   * must not land in whichever project happens to be open.
   *
   * `start.workingDir` is the folder to start in (a workspace agent's
   * chosen folder; remembered for its tool once the spawn succeeds), and
   * `start.startInHome` the person's "Start anyway" from the home-folder
   * warning, which a refusal for the home folder or a root raises here.
   */
  async spawnAgent(
    toolId: number,
    projectId: number | null = null,
    launchAnyway?: string,
    start: { workingDir?: string; startInHome?: boolean; agentFilesAsked?: boolean } = {},
  ): Promise<ipc.SpawnAgentResponseDto | null> {
    const tool = this.agentTools.byId(toolId);
    if (!tool) return null;
    const project = projectId ?? undefined;
    const workingDir = start.workingDir !== undefined ? { working_dir: start.workingDir } : {};
    const host = document.createElement("div");
    host.className = "chappa-panel-host";
    this.stack.appendChild(host);
    let response: ipc.SpawnAgentResponseDto | null = null;
    // The entry's agent block from the spawn response — shared by both
    // panel kinds so the rail row is right from the first render.
    const adopt = (id: number, panel: PanelHost): void => {
      const resp = response!;
      // `onCreated` activates the pane while it still looks like a plain
      // shell, which would file it as the workspace's; what the workspace
      // remembered is put back below once the agent's project is known.
      const workspacePane = this.lastPane.get(null);
      this.onCreated(id, panel, host, resp.name);
      const entry = this.entries.get(id);
      if (!entry) return;
      this.entries.set(id, {
        ...entry,
        kind: "agent",
        agent: {
          toolId: resp.agent.tool_id,
          toolType: resp.agent.tool_type,
          model: resp.agent.model,
          runtime: resp.agent.runtime,
          projectId: resp.agent.project_id ?? project ?? null,
          container: resp.container ?? resp.agent.container,
          bridge: resp.agent.bridge,
          transport: resp.agent.transport ?? "tty",
          // User-spawned agents are roots (the Tauri command route
          // passes no actor, so the spawn records `null`); a backend-spawned
          // child nests under its recorded parent.
          parentId: resp.agent.parent_process_id ?? null,
          runAs: resp.agent.run_as ?? null,
        },
        ...(resp.record_id ? { recordId: resp.record_id } : {}),
      });
      if (resp.record_id) {
        this.bindRecord(resp.record_id, id, {
          name: resp.name,
          kind: "agent",
          project_id: resp.agent.project_id ?? project ?? null,
          agent_tool_id: resp.agent.tool_id,
          parent_id: resp.agent.parent_process_id ?? null,
        });
      }
      // The pane was activated before it was known to be this project's
      // agent: file it under its project now.
      const filed = this.entries.get(id);
      if (filed && this.scopeOf(filed) !== null) {
        if (workspacePane) this.lastPane.set(null, workspacePane);
        else this.lastPane.delete(null);
      }
      if (this.activeId === id) this.rememberShown(id);
      this.renderRail();
      // The spawn's container probe carries the mounts: from here on the
      // agent's container paths map to the host. Synchronous with `onCreated`,
      // so a transcript renders its first block with them.
      const mounts = (resp.container ?? resp.agent.container)?.mounts;
      if (resp.agent.runtime.kind === "docker_exec" && mounts) {
        panel.setPathBase(this.containerPathBase(resp.agent.runtime, mounts));
      }
      // The spawn response's typed waiting fact goes through the SAME path
      // as a live `awaiting_input` event (ring + notify decision) — an
      // agent that was already waiting when we adopted it badges too.
      if (resp.agent.awaiting_input) this.markAgentWaiting(id);
      // Events that raced the adopt (the Rust side emits from the first
      // line, before the spawn response resolves) replay through the normal
      // path now that the entry exists.
      const pending = this.pendingAgentEvents.get(id);
      this.pendingAgentEvents.delete(id);
      for (const e of pending ?? []) this.applyAgentEvent(e);
    };
    // A json-transport tool gets the transcript view, not a
    // terminal — same host, same activation/focus discipline, no frames.
    // Container agents print container paths: they resolve inside the exec
    // workdir and reach the host only through mounts, which the tool
    // definition does not carry — none map until the spawn response's probe
    // reports them (see `adopt`).
    const runtime = tool.runtime;
    const pathBase =
      runtime.kind === "docker_exec"
        ? this.containerPathBase(runtime, [])
        : baseFor(
            {
              kind: "agent",
              projectRoot: project !== undefined ? (this.projects.get(project)?.path ?? null) : null,
              spawnCwd: null,
            },
            this.home,
          );
    const panel: PanelHost =
      tool.transport === "json"
        ? new TranscriptPanel({
            container: host,
            api: this.api,
            active: false,
            spawn: async () => {
              const frames = ipc.makeProjectFramesChannel(() => {});
              response = await this.api.spawnAgent(
                { agent_tool_id: toolId, project_id: project, ...workingDir },
                frames,
                launchAnyway ?? null,
                start.startInHome,
              );
              return response.term_id;
            },
            onCreated: (id) => adopt(id, panel),
            onSent: (id) => this.setAgentWaiting(id, false),
            pathBase,
            openPath: this.openPathToast,
          })
        : new TerminalPanel({
            container: host,
            api: this.api,
            settings: this.settings,
            active: false,
            spawn: async (onFrame, dims) => {
              const frames = ipc.makeProjectFramesChannel((data) => {
                onFrame(data instanceof ArrayBuffer ? data : Uint8Array.from(data).buffer);
              });
              response = await this.api.spawnAgent(
                { agent_tool_id: toolId, project_id: project, ...workingDir, cols: dims?.cols, rows: dims?.rows },
                frames,
                launchAnyway ?? null,
                start.startInHome,
              );
              return response.term_id;
            },
            onCreated: (id) => adopt(id, panel),
            pathBase,
            openPath: this.openPath,
          });
    try {
      await panel.start();
    } catch (err) {
      host.remove();
      // The agent would start in the home folder or at a root: warn, and
      // start it elsewhere, or there after all, only on the person's word.
      // Asked once per launch; a second refusal is shown as is.
      const exposed = exposedRefusal(err);
      if (exposed !== null && !start.startInHome) {
        const answer = await offerExposedStart(exposed, (title, at) => this.api.pickDirectory(title, at));
        if (answer?.kind === "anyway") return this.spawnAgent(toolId, projectId, launchAnyway, { ...start, startInHome: true });
        if (answer?.kind === "choose") return this.spawnAgent(toolId, projectId, launchAnyway, { workingDir: answer.folder });
        return null;
      }
      // What the folder's agent settings run on their own is not trusted:
      // its trust prompt, and on Trust the same launch once more. Asked
      // once per launch; a second refusal is shown as is.
      const agentFiles = parseAgentFilesRefusal(err);
      if (agentFiles && !start.agentFilesAsked) {
        if (await this.askAgentFiles(agentFiles.folder, agentFiles.contained)) {
          return this.spawnAgent(toolId, projectId, launchAnyway, { ...start, agentFilesAsked: true });
        }
        return null;
      }
      // The pre-launch secret scan refused: name the findings (file and
      // rule, never a value) and offer to acknowledge them; on Acknowledge
      // the same launch is tried once more.
      const block = parseSecretScanBlock(err);
      // The scan did not finish: no findings to acknowledge, but the person
      // may launch this one agent anyway, with a note that goes on its
      // journal. Asked once per launch; a second refusal is shown as is.
      if (block?.incomplete && launchAnyway === undefined) {
        const note = await offerLaunchAnyway(block);
        if (note !== null) return this.spawnAgent(toolId, projectId, note, start);
        return null;
      }
      if (block && !block.incomplete && project !== undefined) {
        const acknowledged = await offerAcknowledge(block, project).catch((e) => {
          void this.showError(String(e instanceof Error ? e.message : e));
          return false;
        });
        if (acknowledged) return this.spawnAgent(toolId, projectId, undefined, start);
        return null;
      }
      // Refused (busy guard names the processes), disabled, or the spawn
      // itself failed: surface the reason, drop the empty host.
      console.error(`[chappa-ai] failed to spawn agent: ${err}`);
      void this.showError(String(err instanceof Error ? err.message : err));
      return null;
    }
    if (projectId === null && start.workingDir !== undefined) rememberFolder(toolId, start.workingDir);
    return response;
  }

  /**
   * Launch a workspace agent (no project) from tool `toolId`, asking where
   * it starts: the folder last chosen for the tool, or the app's scratch
   * folder for agents, or a folder picked now. A container tool reads its
   * container's folder, so it starts as before, without asking.
   */
  async launchWorkspaceAgent(toolId: number): Promise<ipc.SpawnAgentResponseDto | null> {
    const tool = this.agentTools.byId(toolId);
    if (!tool) return null;
    if (tool.runtime.kind === "docker_exec") return this.spawnAgent(toolId, null);
    const scratch = this.api.agentStartFolder ? await this.api.agentStartFolder().catch(() => null) : null;
    const choice = await chooseStartFolder(tool.name, rememberedFolder(toolId), scratch, (title, at) =>
      this.api.pickDirectory(title, at),
    );
    if (choice === null) return null;
    return this.spawnAgent(toolId, null, undefined, choice.folder !== null ? { workingDir: choice.folder } : {});
  }

  /** `agent://agent-settings` — a check (a project opened, an agent launched
   *  or exited) found agent settings files that can be committed, or one was
   *  resolved: a notification per new file and the Needs you entries from
   *  the app's standing list (with "Add to .gitignore" when the file is not
   *  tracked). Never a block. */
  private applyAgentSettings(p: ipc.AgentSettingsEvent): void {
    const entry = p.term_id === null ? undefined : this.entries.get(p.term_id);
    for (const file of p.files) {
      this.center.record({
        termId: p.term_id ?? 0,
        projectId: entry?.agent?.projectId ?? null,
        processName: entry?.name ?? null,
        kind: "notify",
        title: file.exposure === "tracked" ? "An agent settings file is committed" : "An agent settings file can be committed",
        body: file.message,
      });
    }
    this.setStandingAgentSettings(p.all);
  }

  /** Replace the Needs you agent settings rows with the app's standing list. */
  private setStandingAgentSettings(all: ipc.AgentSettingsWarningDto[]): void {
    const next = standingAgentSettings(all, (root, path, line) => void this.addAgentSettingsIgnore(root, path, line));
    this.agentSettings.clear();
    for (const [path, w] of next) this.agentSettings.set(path, w);
    this.renderNeedsYou();
  }

  /** The confirm-gated "Add to .gitignore". */
  private async addAgentSettingsIgnore(projectRoot: string, path: string, line: string): Promise<void> {
    const ok = await confirmDialog(`Add this line to ${projectRoot}/.gitignore?\n\n${line}`, {
      okLabel: "Add to .gitignore",
      cancelLabel: "Cancel",
      safeDefault: true,
    });
    if (!ok) return;
    try {
      await ipc.addAgentSettingsIgnore(projectRoot, line);
      this.agentSettings.delete(path);
      this.renderNeedsYou();
    } catch (err) {
      void this.showError(String(err instanceof Error ? err.message : err));
    }
  }

  /** `agent://secret-scan` — a launch went ahead with a warning or without
   *  a complete scan: one notification-center entry naming the folder and
   *  the findings (file and rule only). */
  private applySecretScanNotice(p: ipc.SecretScanNoticeEvent): void {
    const { title, body } = noticeText(p.notice);
    const entry = this.entries.get(p.term_id);
    this.center.record({
      termId: p.term_id,
      projectId: entry?.agent?.projectId ?? null,
      processName: entry?.name ?? null,
      kind: "notify",
      title,
      body,
    });
  }

  /**
   * `agent://event` — one typed event from a json agent. The
   * transcript panel renders it; two kinds also touch the rail:
   *  - `awaiting_input` sets the `agent-waiting` attention (rail ring, ACTIVE
   *    top-sort) AND runs through the SAME notify decision as an OSC 9 —
   *    badge / banner / OS toast / center per the terminal's level, no new
   *    decision path;
   *  - `turn_started` clears it (an MCP send whose receipt we never saw
   *    still clears the ring when the CLI acknowledges).
   */
  private applyAgentEvent(p: ipc.AgentEventEvent): void {
    const id = p.id ?? p.term_id;
    const entry = this.entries.get(id);
    if (!entry) {
      // Not adopted yet (the spawn response is still in flight): keep it,
      // bounded, and replay it through this same path after adopt.
      this.bufferPreAdoptEvent(id, p);
      return;
    }
    if (entry.panel instanceof TranscriptPanel) entry.panel.apply(p);
    if (p.kind === "text" && typeof p.payload.text === "string" && p.payload.thinking !== true) {
      const line = firstLine(p.payload.text).trim();
      if (line) {
        this.lastText.set(id, line);
        this.renderDashboard();
      }
    }
    if (!entry.agent) return;
    if (p.kind === "awaiting_input") {
      this.markAgentWaiting(id);
    } else if (p.kind === "turn_started") {
      this.setAgentWaiting(id, false);
    }
  }

  /** Hold an `agent://event` for an id with no entry yet. Small and
   *  bounded: a few ids, a ring per id (the oldest drop first — the Rust
   *  ring's `get_agent_events` replay covers the transcript anyway; what
   *  must not be lost is the LAST waiting fact). */
  private bufferPreAdoptEvent(id: number, p: ipc.AgentEventEvent): void {
    let list = this.pendingAgentEvents.get(id);
    if (!list) {
      if (this.pendingAgentEvents.size >= PRE_ADOPT_EVENT_IDS_MAX) {
        const oldest = this.pendingAgentEvents.keys().next().value;
        if (oldest !== undefined) this.pendingAgentEvents.delete(oldest);
      }
      list = [];
      this.pendingAgentEvents.set(id, list);
    }
    list.push(p);
    if (list.length > PRE_ADOPT_EVENTS_PER_ID) list.splice(0, list.length - PRE_ADOPT_EVENTS_PER_ID);
  }

  /** The agent said it wants input: the `agent-waiting` tier AND the same
   *  notify decision as an OSC 9 — badge / banner / OS toast / center per
   *  the terminal's level, no new decision path. Idempotent while already
   *  waiting (a replayed + live duplicate notifies once). */
  private markAgentWaiting(id: number): void {
    if (!this.setAgentWaiting(id, true)) return;
    const fresh = this.entries.get(id);
    if (!fresh) return;
    const body = "waiting for your input";
    const d = decide("notify", this.levelForEntry(fresh), id === this.activeId, this.windowFocused, body);
    this.routeDecision(id, fresh, "notify", d, this.entryLabel(fresh), body, true);
  }

  /**
   * `term://program_status` — the program reported what it is doing.
   *  - `blocked`: the agent-waiting tier (rail ring, ACTIVE and dashboard
   *    order) and the SAME notify decision an agent waiting for input runs,
   *    titled with the process name;
   *  - `done` / `failed`: the bell's decision, so a hidden row badges until
   *    it is viewed (activation clears it like any bell);
   *  - `working` / `idle`: take down what `blocked` / `done` / `failed` put
   *    up (a bell that really rang stays).
   * A repeat of the current status is not news.
   */
  applyProgramStatus(p: ipc.TerminalProgramStatusEvent): void {
    const entry = this.entries.get(p.term_id);
    if (!entry || !isLive(entry.status) || entry.programStatus === p.status) return;
    let next = railReducer(entry, { type: "programStatus", status: p.status });
    this.entries.set(p.term_id, next);
    if (entry.statusBadge && !next.statusBadge && entry.kind === "process" && entry.process) {
      const row = this.rowFor(entry.process.projectId, entry.process.name);
      if (row && row.termId === entry.id) {
        row.bell = false;
        this.updateProcessBadges(row);
      }
    }
    const active = p.term_id === this.activeId;
    // Any other report means it is no longer waiting on the person.
    if (p.status !== "blocked") this.center.dropWaiting(p.term_id);
    if (p.status === "blocked") {
      const body = "blocked, waiting for you";
      const d = decide("notify", this.levelForEntry(next), active, this.windowFocused, body);
      this.routeDecision(p.term_id, next, "notify", d, this.entryLabel(next), body, true);
    } else if (p.status === "done" || p.status === "failed") {
      const d = decide("bell", this.levelForEntry(next), active, this.windowFocused);
      this.routeDecision(p.term_id, next, "bell", d, this.entryLabel(next), p.status);
      if (d.badge) {
        next = railReducer(this.entries.get(p.term_id) ?? next, { type: "statusBadge" });
        this.entries.set(p.term_id, next);
      }
    }
    if (entry.kind === "process") {
      // Process rows have no rail row: their card and ACTIVE row show it.
      this.renderActiveSection();
      this.renderDashboard();
    } else {
      this.renderRail();
    }
  }

  /** A running process card whose terminal reports `blocked`. */
  private processWaiting(row: ProcessRow): boolean {
    const entry = row.termId !== null ? this.entries.get(row.termId) : undefined;
    return entry !== undefined && isWaiting(entry);
  }

  /** Flip the typed waiting tier on an agent entry through the reducer
   *  (rail + ACTIVE re-derive). Returns whether anything changed — false
   *  for a non-agent, an unchanged tier, or a dead entry (never waiting). */
  private setAgentWaiting(id: number, waiting: boolean): boolean {
    // Answered, or its turn started: "waiting for your input" is over.
    if (!waiting) this.center.dropWaiting(id);
    const entry = this.entries.get(id);
    if (!entry?.agent) return false;
    const next = railReducer(entry, { type: "attention", attention: waiting ? "agent-waiting" : null });
    if (next.attention === entry.attention) return false;
    this.entries.set(id, next);
    this.renderRail();
    return true;
  }

  /** `agent://bridge` — one transition of the docker-exec probe. The row
   *  gains/loses the attention ring; the container dot + tooltip refresh. */
  private applyBridge(p: ipc.AgentBridgeEvent): void {
    const entry = this.entries.get(p.id ?? p.term_id);
    if (!entry?.agent) return;
    this.entries.set(entry.id, {
      ...entry,
      agent: { ...entry.agent, bridge: p.bridge, container: p.container ?? entry.agent.container },
    });
    // A container that came back may have been recreated with other mounts.
    if (entry.agent.runtime.kind === "docker_exec" && p.container?.mounts) {
      entry.panel.setPathBase(this.containerPathBase(entry.agent.runtime, p.container.mounts));
    }
    this.renderRail();
  }

  /** Where a container agent's paths resolve: its exec workdir inside the
   *  container, reaching the host through `mounts`. */
  private containerPathBase(runtime: Extract<ipc.AgentRuntimeDto, { kind: "docker_exec" }>, mounts: Mount[]): PathBase {
    return baseFor(
      { kind: "agent", projectRoot: null, spawnCwd: null, mounts, containerCwd: runtime.workdir ?? null },
      this.home,
    );
  }

  /** `agent://reap` — a backend sweep reaped N orphaned marker
   *  processes in a container. Backend-originated, not bound to any terminal:
   *  recorded straight into the notification center (ONE entry per
   *  container), which bumps the bell unread. */
  private applyReap(p: ipc.AgentReapEvent): void {
    const title = "Orphan reaper";
    const body = `Reaped ${p.count} orphaned agent processes in ${p.container}`;
    this.center.record({
      termId: 0,
      projectId: null,
      processName: null,
      kind: "notify",
      title,
      body,
    });
  }

  /** The active notices; none while the app is still being built (a
   *  source event can repaint Needs you before the notices exist). */
  private activeNotices(): Notice[] {
    return this.notices ? this.notices.active : [];
  }

  /** A notice's bell entry was clicked: the settings page it points to,
   *  else Needs you where its action is (when that view is in play), else
   *  the source's own place in Settings. A notice already withdrawn opens
   *  nothing (its entry is on its way out). */
  private openNoticeEntry(uid: string): void {
    const n = this.notices.active.find((x) => x.uid === uid);
    if (!n) return;
    const page = noticeSettings(n);
    if (page) {
      this.openSettings(page);
      return;
    }
    if (asksToAct(n) && this.tabViews().includes("attention")) {
      this.openSourceView("attention");
      return;
    }
    this.openSettings("sources");
  }

  /** A notice's one action, run exactly as the same action on a view: the
   *  source's current verdict, its confirm (naming the source), then the
   *  outcome said. */
  private async runNoticeAction(n: Notice): Promise<void> {
    const action = n.action;
    if (n.origin !== "source" || !n.sourceId || !action) return;
    try {
      const entries = await ipc.sourceActions(n.sourceId, "notices", n.id);
      const entry = entries.find((e) => e.action.id === action.id);
      if (!entry) {
        this.showToast(`${action.label}: the source no longer offers it.`, "error");
        return;
      }
      const state = actionButtonState(entry);
      if (state.hidden || state.disabled) {
        this.showToast(`${action.label}: ${state.title}`, "error");
        return;
      }
      const outcome = await runAction(n.sourceId, n.sourceLabel, "notices", n.id, entry);
      if (!outcome) return;
      const text = outcomeText(outcome);
      if (text) this.showToast(text, outcome.kind === "uncertain" ? "error" : "info");
    } catch (e) {
      this.showToast(`${action.label}: ${e instanceof Error ? e.message : String(e)}`, "error");
    }
  }

  /** A transient bottom-left toast (the close verification when it
   *  is not `gone`). Auto-dismisses; click dismisses. A message naming an
   *  internal error's reference gets "Copy details" and stays longer. */
  private showToast(text: string, kind = "info"): void {
    const el = document.createElement("div");
    el.className = "chappa-toast";
    el.dataset.kind = kind;
    el.textContent = text;
    const reference = errorRefOf(text);
    if (reference !== null) {
      el.appendChild(
        copyDetailsButton(reference, {
          detail: (r) => ipc.errorDetail(r),
          write: (t) => ipc.writeClipboardText(t),
        }),
      );
    }
    el.addEventListener("click", () => el.remove());
    this.toasts.appendChild(el);
    setTimeout(() => el.remove(), reference === null ? 8000 : 30000);
  }

  // --- project view ----------------------------------------------

  /** A small header action button (S/A/P). */
  private headerButton(label: string, title: string): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.className = "chappa-project-action";
    btn.textContent = label;
    btn.title = title;
    return btn;
  }

  /** One process-row lifecycle button. */
  private processButton(
    label: string,
    title: string,
    onActivate: () => void,
  ): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.className = "chappa-process-btn";
    btn.textContent = label;
    btn.title = title;
    btn.addEventListener("click", onActivate);
    return btn;
  }

  /** Hydrate the switcher dropdown from the stored projects. */
  private async loadProjects(): Promise<void> {
    try {
      const projects = await this.api.listProjects();
      this.projects.clear();
      for (const p of projects) this.projects.set(p.id, p);
    } catch {
      // Not in Tauri, or the store isn't initialized: an empty switcher.
    }
    this.renderProjectMenu();
  }

  /** The badge bar: one badge per stored project in list order. A click
   *  expands an open project, or opens (and so expands) a closed one. */
  private renderProjectBar(): void {
    this.badgeBarList.textContent = "";
    for (const p of this.projects.values()) {
      const item = document.createElement("button");
      item.type = "button";
      item.className = "chappa-badge-bar-item";
      item.dataset.id = String(p.id);
      const open = this.openProjects.has(p.id);
      const shownOnly = !!this.openProjects.get(p.id)?.deferredLaunch;
      item.classList.toggle("open", open);
      item.classList.toggle("expanded", p.id === this.expandedProjectId);
      item.classList.toggle("deferred", shownOnly);
      item.title = shownOnly ? `${p.name} (not started: click to open)` : open ? p.name : `${p.name} (closed)`;
      item.setAttribute("aria-pressed", String(p.id === this.expandedProjectId));
      item.appendChild(projectBadge(p, "bar"));
      // preventDefault keeps the terminal textarea focused (the switcher's
      // own pattern); the click still lands.
      item.addEventListener("mousedown", (e) => e.preventDefault());
      item.addEventListener("click", () => {
        // The ringed badge is a pressed toggle: clicking it again collapses
        // the project, leaving the workspace overview.
        if (this.openProjects.get(p.id)?.deferredLaunch) void this.openProject(p.id);
        else if (p.id === this.expandedProjectId) this.collapseProject();
        else if (this.openProjects.has(p.id)) this.expandProject(p.id);
        else void this.openProject(p.id);
      });
      // Open or closed, the badge offers the project menu; its entries
      // follow the project's state.
      item.addEventListener("contextmenu", (e) => this.showProjectCtxMenu(e, p.id));
      this.badgeBarList.appendChild(item);
    }
    this.tileScroller.update();
    const selected = this.badgeBarList.querySelector<HTMLElement>(".chappa-badge-bar-item.expanded");
    if (selected) this.tileScroller.reveal(selected);
    // The tiles and the collapsed rows were just rebuilt: their markers too.
    this.renderFileProblemMarkers();
  }

  private renderProjectMenu(): void {
    this.projectMenu.textContent = "";
    for (const p of this.projects.values()) {
      // The row is a flex pair — the open button plus a ✎ rename.
      // (Nesting the ✎ inside the option button would be invalid HTML and its
      // click would open the project on the way out.)
      const row = document.createElement("div");
      row.className = "chappa-project-row";
      const opt = document.createElement("button");
      opt.className = "chappa-project-option";
      opt.dataset.id = String(p.id);
      const optName = document.createElement("span");
      optName.className = "chappa-project-option-name";
      optName.textContent = p.name;
      opt.append(projectBadge(p), optName);
      opt.title = p.path;
      opt.addEventListener("mousedown", (e) => e.stopPropagation());
      opt.addEventListener("click", () => {
        this.hideProjectMenu();
        void this.openProject(p.id);
      });
      const rename = document.createElement("button");
      rename.className = "chappa-project-rename";
      rename.dataset.id = String(p.id);
      rename.textContent = "✎";
      rename.title = `Edit "${p.name}"…`;
      rename.addEventListener("mousedown", (e) => e.stopPropagation());
      rename.addEventListener("click", (e) => {
        // The row is not a button, but the click still reaches the menu's own
        // handlers; stop it so ✎ never doubles as "open this project".
        e.stopPropagation();
        this.hideProjectMenu();
        this.openEditPane(p.id);
      });
      // Remove (2026-08-31: "no way to remove projects" — the Rust
      // command predates this affordance). Every row offers it; the flow
      // always confirms, so a stray click destroys nothing.
      const remove = document.createElement("button");
      remove.className = "chappa-project-remove";
      remove.dataset.id = String(p.id);
      remove.append(trashIcon());
      remove.title = `Remove "${p.name}" from chappa-ai (files stay on disk)`;
      remove.addEventListener("mousedown", (e) => e.stopPropagation());
      remove.addEventListener("click", (e) => {
        e.stopPropagation();
        this.hideProjectMenu();
        void this.removeProjectFlow(p.id);
      });
      row.append(opt, rename, remove);
      // An OPEN project's row also offers "Close project" — the
      // EXPLICIT close (stops processes, disposes panels). A closed project
      // has nothing to close, so no ×.
      if (this.openProjects.has(p.id)) {
        const closeBtn = document.createElement("button");
        closeBtn.className = "chappa-project-close";
        closeBtn.dataset.id = String(p.id);
        closeBtn.textContent = "×";
        closeBtn.title = `Close project "${p.name}" (stops its processes)`;
        closeBtn.addEventListener("mousedown", (e) => e.stopPropagation());
        closeBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          this.hideProjectMenu();
          void this.closeProjectFlow(p.id);
        });
        row.append(closeBtn);
      }
      this.projectMenu.appendChild(row);
    }
    const add = document.createElement("button");
    add.className = "chappa-project-add";
    add.textContent = "＋ Add project…";
    add.addEventListener("mousedown", (e) => e.stopPropagation());
    add.addEventListener("click", () => {
      this.hideProjectMenu();
      void this.addProjectFlow();
    });
    this.projectMenu.appendChild(add);
    // The switcher is the "projects changed" repaint: the bar and the
    // Settings Projects tab follow it.
    this.renderProjectBar();
    this.settingsPane?.refreshProjects();
    this.workView?.projectsChanged();
  }

  private toggleProjectMenu(): void {
    if (this.projectMenu.style.display === "none") {
      this.renderProjectMenu();
      this.projectMenu.style.display = "block";
      this.placeProjectMenu();
    } else {
      this.hideProjectMenu();
    }
  }

  /** The picker bar can sit low in the rail (the projects part below the
   *  Workspace part, or a short projects part pushed down by a long
   *  Workspace one): open the menu upward when downward would run past the
   *  window and there is room above. */
  private placeProjectMenu(): void {
    this.projectMenu.classList.remove("chappa-menu-up");
    const menu = this.projectMenu.getBoundingClientRect();
    const bar = this.projectMenu.parentElement?.getBoundingClientRect();
    if (bar && menu.bottom > window.innerHeight && bar.top >= menu.height) {
      this.projectMenu.classList.add("chappa-menu-up");
    }
  }

  /** A dropdown anchored on a section header inside a sidebar part: scroll
   *  that part so the whole menu shows, instead of leaving it cut off at the
   *  part's edge. */
  private revealRailMenu(menu: HTMLElement): void {
    menu.scrollIntoView?.({ block: "nearest" });
  }

  private hideProjectMenu(): void {
    this.projectMenu.style.display = "none";
  }

  /** The "Add project…" affordance: the path+name modal, then
   *  register and open. `name` is the user's explicit (edited) choice, or
   *  null when the field was never touched — the modal's prefill is only a
   *  preview, and null lets Rust apply ITS default (a project file `name:`,
   *  then the folder basename), which the preview cannot know about. */
  private async addProjectFlow(): Promise<void> {
    // The picker starts at the remembered directory (the parent of the last
    // added project). Outside Tauri there is no picker at all.
    const browse = this.canBrowseDirectories
      ? () => this.api.pickDirectory("Choose a project directory", readLastProjectDir())
      : null;
    const answer = await this.ask("addProject", () => this.promptAddProject(browse));
    if (!answer) return;
    const { path, name } = answer;
    if (!path) return;
    try {
      await this.registerAndOpen(path, name);
    } catch (err) {
      // The folder's chappa.yml is the workspace file: one file is never
      // read as both, so the add is refused; renaming the workspace file
      // frees the name, and the add goes through.
      if (isWorkspaceFileClash(err)) {
        await this.offerWorkspaceRename(path, name, err);
        return;
      }
      // 2026-08-31 ("adding a project failed (nothing happened)"): this
      // used to be a console.error and nothing else. Surface the reason.
      await this.showError(`Could not add project: ${err}`);
    }
  }

  /** A work item's Create project / Open project: the folder for work item
   *  projects is asked for first when none is set; then the project that
   *  has the item's folder opens, or (after a confirm) the folder is
   *  created or added as a project named after the key. Either way the
   *  window switches to it. Rust decides every step and refuses a key that
   *  cannot be a folder name. */
  private async workItemProjectFlow(key: string): Promise<void> {
    const api = this.workItemProjects;
    try {
      let state = await api.state(key);
      if (state.state === "unset") {
        const picked = this.canBrowseDirectories
          ? await this.api.pickDirectory("Choose the folder for work item projects", readLastProjectDir())
          : null;
        if (!picked) {
          if (!this.canBrowseDirectories) {
            await this.showError("Set the folder for work item projects in Settings ▸ Sources first.");
          }
          return;
        }
        await this.settings.update({ workItemFolder: picked });
        state = await api.state(key);
        // The store kept something else (a refused value): say so rather
        // than asking again in a loop.
        if (state.state === "unset") {
          await this.showError("The folder for work item projects was not saved.");
          return;
        }
      }
      if (state.state === "refused") {
        await this.showError(`Could not make a project for ${key}: ${state.reason}`);
        return;
      }
      let project: ipc.ProjectInfoDto;
      if (state.state === "open") {
        project = state.project;
      } else {
        const ok = await api.confirm(
          workItemProjectQuestion(key, state),
          state.state === "add" ? "Add project" : "Create project",
        );
        if (!ok) return;
        try {
          project = await api.create(key);
        } catch (err) {
          if (isWorkspaceFileClash(err)) {
            await this.offerWorkspaceRename(state.folder, key, err);
            return;
          }
          throw err;
        }
      }
      await this.switchToProject(project);
    } catch (err) {
      await this.showError(`Could not make a project for ${key}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  /** Bring `project` up: adopt its row, go back to the Projects tab from
   *  the page on screen, and open (or just expand) it. */
  private async switchToProject(project: ipc.ProjectInfoDto): Promise<void> {
    this.projects.set(project.id, project);
    this.renderProjectMenu();
    this.showProjectsTab();
    this.hideDashboard();
    await this.openProject(project.id);
  }

  /** The add-project clash with the workspace file: say so, offer the
   *  rename, and add the folder once it is done. */
  private async offerWorkspaceRename(
    path: string,
    name: string | null | undefined,
    err: unknown,
  ): Promise<void> {
    const reason = err instanceof Error ? err.message : String(err);
    const message = `Could not add project: ${reason}\n\n${renameText(`chappa.yml in ${path}`)}`;
    if (!(await this.confirmWorkspaceRename(message))) return;
    try {
      await this.renameWorkspaceFile();
      await this.reloadWorkspaceRows();
      this.settingsPane?.refreshWorkspace();
      await this.registerAndOpen(path, name);
    } catch (again) {
      await this.showError(`Could not add project: ${again}`);
    }
  }

  /** The add flow's success path: register with Rust, adopt the answered row,
   *  remember the directory for the next Browse…, open. */
  private async registerAndOpen(
    path: string,
    name: string | null | undefined,
  ): Promise<void> {
    const p = await this.api.addProject(path, name);
    this.projects.set(p.id, p);
    rememberProjectDir(path);
    this.renderProjectMenu();
    await this.openProject(p.id);
  }

  /** Open a stored project: fresh chappa.yml → process rows (status stopped,
   *  nothing spawned) → trust gate (Run starts the auto-start commands).
   *
   *  "opening a project no longer closes the previous one" — the
   *  previously expanded project collapses to a summary row and keeps
   *  running. An ALREADY-open id just expands, WITHOUT reaching the Rust
   *  command: `open_project` is idempotent Rust-side by RESETTING the runtime
   *  (it closes the project's live terminals and rebuilds process state from
   *  a fresh yml read), which would kill exactly the background processes a
   *  switch must keep. */
  async openProject(id: number, deferLaunch = false): Promise<void> {
    const open = this.openProjects.get(id);
    if (open) {
      this.expandProject(id);
      // Shown at start-up without its launch: opening it is that launch.
      const deferred = open.deferredLaunch;
      if (deferred && !deferLaunch) {
        delete open.deferredLaunch;
        this.renderProjectBar();
        await this.runLaunchGate(id, deferred);
      }
      return;
    }
    // In-flight guard: the check above runs BEFORE the first await, so a
    // second overlapping open of the same id would also reach the Rust
    // command — and open_project's reset-idempotency would tear down the
    // first call's runtime. Second caller returns; the live open owns it.
    if (this.pendingProjectOpens.has(id)) return;
    this.pendingProjectOpens.add(id);
    try {
      await this.openProjectInner(id, deferLaunch);
    } finally {
      this.pendingProjectOpens.delete(id);
    }
  }

  /** The body of {@link openProject}, guarded by `pendingProjectOpens`. */
  private async openProjectInner(id: number, deferLaunch: boolean): Promise<void> {
    let result: ipc.OpenProjectResult;
    try {
      result = await this.api.openProject(id);
    } catch (err) {
      console.error(`[chappa-ai] failed to open project ${id}: ${err}`);
      return;
    }
    await this.adoptOpenResult(id, result, deferLaunch);
  }

  /** Re-check every open project whose folder was missing when it opened. */
  private recheckUnavailableFolders(): void {
    for (const [id, state] of this.openProjects) {
      if (state.folderUnavailable) void this.recheckFolder(id);
    }
  }

  /** Ask Rust to open a project whose folder was unavailable again. Still
   *  missing: nothing changes. Back: the stale read-only state is dropped and
   *  the fresh answer is adopted like any open, so the trust gate judges the
   *  file as usual (a changed chappa.yml still asks). A project that is not
   *  the expanded one keeps its launch until the person opens it. */
  private async recheckFolder(id: number): Promise<void> {
    if (this.pendingProjectOpens.has(id)) return;
    this.pendingProjectOpens.add(id);
    try {
      let result: ipc.OpenProjectResult;
      try {
        result = await this.api.openProject(id);
      } catch {
        return; // the next focus tries again
      }
      if (result.folderUnavailable != null || !this.openProjects.get(id)?.folderUnavailable) return;
      const expanded = this.expandedProjectId;
      this.closeProjectState(id);
      await this.adoptOpenResult(id, result, expanded !== id);
      if (expanded !== null && expanded !== id) this.expandProject(expanded);
    } finally {
      this.pendingProjectOpens.delete(id);
    }
  }

  private async adoptOpenResult(id: number, result: ipc.OpenProjectResult, deferLaunch: boolean): Promise<void> {
    const unavailable = result.folderUnavailable ?? null;
    const state: ProjectState = {
      id,
      processRows: new Map(),
      ymlError: unavailable,
      folderUnavailable: unavailable !== null,
      reloadSeq: 0,
      bell: false,
      activity: false,
      summaryEl: null,
      summaryPill: null,
      summaryBellEl: null,
      summaryActivityEl: null,
    };
    this.openProjects.set(id, state);
    // Adopt the open answer's notification default AND sync flag onto the
    // stored row (the switcher list came from list_projects, which may have
    // predated a change).
    const stored = this.projects.get(id);
    this.projects.set(
      id,
      stored
        ? {
            ...stored,
            notificationLevel: result.project.notificationLevel,
          }
        : { ...result.project, id },
    );
    for (const p of result.processes) {
      state.processRows.set(p.name, this.rowFromDto(id, p));
    }
    // The fresh project expands; the previously expanded one (if any)
    // collapses to a summary row — its processes, panels and terminals are
    // untouched.
    // A project whose folder is not there has nothing to trust or start.
    if (deferLaunch && unavailable === null) state.deferredLaunch = result;
    this.expandProject(id);
    if (deferLaunch || unavailable !== null) {
      this.renderProjectBar();
      return;
    }
    await this.runLaunchGate(id, result);
  }

  /** An opened project's launch: the trust gate, then its auto-start
   *  commands. */
  private async runLaunchGate(id: number, result: ipc.OpenProjectResult): Promise<void> {
    // Trust gate: an untrusted chappa.yml hash arms one Run/Cancel trust
    // dialog listing every command the file defines; Run records the hash
    // and proceeds. A trusted hash skips straight to auto-start.
    if (result.trustPending && !result.trustPrompt) {
      // Rust sends no prompt only when nothing in the file would run
      // without a click (no auto-start command, no stack): a dialog over it
      // is noise (a bare chappa.yml). Record the hash as trusted so the gate
      // doesn't re-arm on every open; there are no commands to start.
      this.trustSlots.settle(`trust:${id}`, result.trustHash);
      try {
        await this.api.confirmProjectTrust(id, true, result.trustHash);
      } catch {
        /* transient — the gate re-arms on the next open */
      }
      return;
    }
    if (result.trustPending) {
      const prompt = result.trustPrompt;
      const content = result.trustHash || JSON.stringify(prompt);
      const run = prompt ? await this.askProjectTrust(id, content, prompt) : null;
      // null = this content's gate is already on screen; the live dialog
      // owns the decision, so this open must not answer it a second time.
      // superseded = the file changed and the newer prompt decides; a reload
      // never auto-starts, so neither does this open.
      if (run === null || run === "superseded") return;
      let trusted = false;
      try {
        await this.api.confirmProjectTrust(id, run, result.trustHash);
        trusted = run;
      } catch (err) {
        // Nothing was trusted: the file changed while the dialog was open
        // (its reload brings a fresh prompt for the new content), or a
        // transient IPC failure (the gate re-arms on the next open). Either
        // way nothing auto-starts — the loaded definitions may not be the
        // ones the prompt listed.
        if (run) void this.trustRefused(`trust:${id}`, content, err, null);
      }
      // The gate's Run targets the project THIS open answered for, even if
      // another project was expanded while the dialog sat on screen.
      if (trusted) void this.startAuto(id);
    } else {
      void this.startAuto(id);
    }
  }

  /** A project-bound shell or an agent spawned into the project
   *: both close with the project and are listed in its
   *  close confirm. Process entries have their own lifecycle. */
  private boundToProject(entry: RailEntry, projectId: number): boolean {
    if (entry.kind === "project-shell") return entry.projectShell?.projectId === projectId;
    if (entry.kind === "agent") return entry.agent?.projectId === projectId;
    return false;
  }

  /** Stop one open project's running processes, dispose its panels + bound
   *  terminals, and forget its state (the body of the EXPLICIT
   *  "Close project" — a mere switch never runs this). */
  private closeProjectState(id: number): void {
    const state = this.openProjects.get(id);
    if (!state) return;
    for (const row of state.processRows.values()) {
      if (row.status === "starting" || row.status === "running") {
        void this.api.stopProjectProcess(row.projectId, row.name).catch(() => {});
      }
      this.disposeProcessPanel(row);
    }
    state.processRows.clear();
    // "Project terminals of a closed project close too (normal close flow)".
    // forceClosePanel is the dispose → close_terminal path, no per-terminal
    // confirm: the project-level confirm already spoke for everything.
    for (const [termId, entry] of [...this.entries]) {
      if (this.boundToProject(entry, id)) this.forceClosePanel(termId);
    }
    if (this.paneFor?.kind === "command" && this.paneFor.projectId === id) this.hideRecordPane();
    state.summaryEl?.remove();
    this.openProjects.delete(id);
    // Its trust prompt has nothing left to decide.
    this.trustSlots.close(`trust:${id}`);
    if (state.ymlProblem) this.fileProblemChanged(`project:${id}`, "", null, id);
    if (this.expandedProjectId === id) {
      this.expandedProjectId = null;
      writeNavProject(null);
      this.syncSwitcherLabel();
      this.renderProject();
    }
    this.renderProjectSummaries();
    // Closing a BACKGROUND project (rows dropped above, no bound
    // terminals to route through forceClosePanel → renderRail) otherwise
    // leaves its rows in ACTIVE until the next unrelated repaint.
    this.renderActiveSection();
  }

  /** Start one process: build a fresh panel bound to its spawn, then start it
   *  through start_project_process. Idempotent on a live process. */
  private async startProcess(projectId: number, name: string): Promise<void> {
    const row = this.rowFor(projectId, name);
    if (!row) return;
    if (row.status === "starting" || row.status === "running") return;
    // Non-reentrant: flip to "starting" BEFORE the first await so a concurrent
    // second caller (double-click, or startAuto racing a row click) hits the
    // guard above instead of disposing the in-flight panel and double-spawning.
    row.status = "starting";
    this.updateProcessRow(row);
    // A dead process (exited/failed) keeps its panel for scrollback, but that
    // panel's terminal id and frames channel are consumed — panel.start() is
    // idempotent and would hand back the dead id without ever reaching Rust
    // (regression: manual re-start stuck on "starting"). A re-start always
    // begins from a fresh panel bound to a fresh spawn, matching the Rust
    // side, which forces a fresh term id on every user start.
    if (row.panel) this.disposeProcessPanel(row);
    if (!row.panel) {
      const host = document.createElement("div");
      host.className = "chappa-panel-host";
      this.stack.appendChild(host);
      const panel = new TerminalPanel({
        container: host,
        api: this.api,
        settings: this.settings,
        active: false,
        spawn: (onFrame) => this.spawnProcessChannel(row.projectId, name, onFrame),
        pathBase: baseFor(
          {
            kind: "projectCommand",
            projectRoot: this.projects.get(row.projectId)?.path ?? null,
            workingDir: row.workingDir,
          },
          this.home,
        ),
        openPath: this.openPath,
      });
      row.panel = panel;
      row.host = host;
    }
    const panel = row.panel;
    try {
      const termId = await panel.start();
      this.registerProcessPanel(row, termId);
    } catch (err) {
      // Spawn failed (bad command, working_dir escape, …): surface and reset.
      // The optimistic "starting" above must not stick on a failed spawn.
      console.error(`[chappa-ai] failed to start process ${name}: ${err}`);
      this.disposeProcessPanel(row);
      row.status = "failed";
      this.processRowChanged(row);
      // Refused because the project's content is not trusted: ask now, and
      // start it once the person chose Run.
      if (String(err).includes(ipc.UNTRUSTED_START) && (await this.askTrustToStart(projectId))) {
        row.status = "stopped";
        await this.startProcess(projectId, name);
      }
    }
  }

  /** The trust prompt for a start the content's missing trust refused;
   *  true when the person chose Run and the content is trusted now. */
  private async askTrustToStart(projectId: number): Promise<boolean> {
    if (!this.api.projectTrustPrompt) return false;
    let prompt: ipc.TrustPromptDto;
    try {
      prompt = await this.api.projectTrustPrompt(projectId);
    } catch {
      return false;
    }
    const run = await this.askProjectTrust(projectId, prompt.hash, prompt.prompt);
    // null: this content's prompt is already open; superseded: newer
    // content's prompt replaced it. Neither is a Run for this start.
    if (run !== true) return false;
    try {
      await this.api.confirmProjectTrust(projectId, true, prompt.hash);
      return true;
    } catch (err) {
      // The content changed while the prompt was open: its reload asks again.
      void this.trustRefused(`trust:${projectId}`, prompt.hash, err, null);
      return false;
    }
  }

  /** Focus a command's pane: its panel when one exists (running OR exited-
   *  with-scrollback), else the record card for the command. */
  private activateProcess(projectId: number, name: string): void {
    const row = this.rowFor(projectId, name);
    if (!row) return;
    if (row.termId !== null && this.entries.has(row.termId)) {
      this.activate(row.termId);
    } else {
      this.showRecordPane({ kind: "command", projectId, name });
    }
  }

  // --- the record pane --------------------------------------------

  private ensureRecordPane(): RecordPane {
    if (!this.recordPane) {
      this.recordPane = new RecordPane({
        onAction: (id) => {
          const target = this.paneFor;
          if (!target) return;
          if (id === "resume" && target.kind === "record") void this.startRecordRow(target.recordId, { resume: true });
          else void this.startPaneTarget(target);
        },
        onNewAgent: () => {
          const target = this.paneFor;
          if (target) this.openAgentMenuFor(this.paneScope(target));
        },
      });
      this.stack.appendChild(this.recordPane.host);
    }
    return this.recordPane;
  }

  /** The card for a pane target, built from its record and newest run
   *  (null when the target no longer exists). */
  private paneView(target: PaneTarget): { view: RecordView; recordId: string | null } | null {
    const now = this.now();
    if (target.kind === "command") {
      const row = this.rowFor(target.projectId, target.name);
      if (!row) return null;
      return { view: recordView({ kind: "command", name: row.name, lastRun: row.lastRun }, now), recordId: row.recordId };
    }
    if (target.kind === "workspace-command") {
      const row = this.wsCmds.get(target.name);
      if (!row) return null;
      return { view: recordView({ kind: "command", name: row.name, lastRun: row.lastRun }, now), recordId: row.recordId };
    }
    const rec = this.records.get(target.recordId);
    if (!rec) return null;
    const { canResume, captures } = this.resumeFacts(rec);
    return {
      // Headed by the record's own name: a title is the last thing some
      // program said, and a failed start leaves its launcher's.
      view: recordView(
        { kind: rec.kind, name: rec.name, lastRun: rec.lastRun, savedSession: rec.savedSession, canResume, captures, job: rec.job },
        now,
      ),
      recordId: rec.recordId,
    };
  }

  /** What an agent record's tool can do about sessions: whether it has a
   *  resume command (or is a per-turn json CLI that continues by id), and
   *  whether it captures ids at all. Shells have neither. */
  private resumeFacts(rec: RecordRow): { canResume: boolean; captures: boolean } {
    const tool = rec.agent ? this.agentTools.byId(rec.agent.toolId) : undefined;
    if (!tool) return { canResume: false, captures: false };
    const canResume =
      (tool.resume_argv?.length ?? 0) > 0 || (tool.transport === "json" && tool.tool_type === "opencode");
    return { canResume, captures: (tool.session_capture?.kind ?? "none") !== "none" };
  }

  /** The project a pane target belongs to (null = the workspace). */
  private paneScope(target: PaneTarget): number | null {
    if (target.kind === "command") return target.projectId;
    if (target.kind === "workspace-command") return null;
    return this.records.get(target.recordId)?.projectId ?? null;
  }

  /** Front the record card: every real panel deactivates (the stack must not
   *  keep showing the previous row), the target's row takes the active
   *  marker, and the newest run's tail is fetched under the card. The card
   *  is what its scope remembers having on screen unless `remember` is
   *  false (a card that only stands in for a pane just closed). */
  private showRecordPane(target: PaneTarget, opts: { remember?: boolean } = {}): void {
    const built = this.paneView(target);
    if (!built) return;
    this.hideDashboard();
    this.hideSourceView();
    this.activeId = null;
    for (const entry of this.entries.values()) {
      entry.panel.setActive(false);
      entry.host.classList.remove("active");
    }
    const pane = this.ensureRecordPane();
    this.paneFor = target;
    const seq = ++this.paneSeq;
    pane.show(built.view);
    pane.setActive(true);
    const scope = this.openScope(this.paneScope(target));
    if (opts.remember !== false) this.lastPane.set(scope, { pane: target });
    this.showOwner(scope);
    this.renderRail();
    if (built.recordId) void this.loadPaneRun(target, built.recordId, seq);
  }

  /** The newest run with its tail, for the card on screen. A fetch that
   *  lands after another activation is dropped. */
  private async loadPaneRun(target: PaneTarget, recordId: string, seq: number): Promise<void> {
    let runs: ipc.RunDto[];
    try {
      runs = (await this.api.getRecordRuns(recordId, 1)) ?? [];
    } catch {
      return; // the stored head already rendered; the tail just stays empty
    }
    if (target.kind === "record") await this.refreshSavedSession(target.recordId);
    const run = runs[0];
    if (!run || seq !== this.paneSeq || !this.recordPane?.active) return;
    if (target.kind === "record") {
      const rec = this.records.get(target.recordId);
      if (rec) rec.lastRun = run;
    } else if (target.kind === "command") {
      const row = this.rowFor(target.projectId, target.name);
      if (row) row.lastRun = run;
    } else {
      const row = this.wsCmds.get(target.name);
      if (row) row.lastRun = run;
    }
    const built = this.paneView(target);
    if (built) this.recordPane.refresh(built.view);
    this.recordPane.setTail({ kind: run.tail_kind, lines: run.tail ?? [] });
  }

  /** Read which session a resume of an agent record would continue: a run
   *  this window did not start may have changed it. */
  private async refreshSavedSession(recordId: string): Promise<void> {
    if (this.records.get(recordId)?.kind !== "agent") return;
    let list: ipc.RecordDto[];
    try {
      list = (await this.api.listRecords()) ?? [];
    } catch {
      return; // what the row knew stays
    }
    const saved = list.find((r) => r.record_id === recordId)?.resume_session;
    const rec = this.records.get(recordId);
    if (rec && saved !== undefined) rec.savedSession = saved;
  }

  private hideRecordPane(): void {
    this.paneFor = null;
    this.recordPane?.setActive(false);
  }

  /** The card's primary action: start the row through its own start path. */
  private async startPaneTarget(target: PaneTarget): Promise<void> {
    if (target.kind === "command") await this.startProcess(target.projectId, target.name);
    else if (target.kind === "workspace-command") await this.startWorkspace(target.name);
    else await this.startRecordRow(target.recordId);
  }

  /** Ctrl+T on a card: the AGENTS header's add menu of the row's scope —
   *  the expanded project's when the row is its, else the workspace's. */
  private openAgentMenuFor(projectId: number | null): void {
    const spawner =
      projectId !== null && projectId === this.expandedProjectId ? this.projectAgentSpawner : this.newAgentSpawner;
    if (spawner.menu.style.display === "none") spawner.btn.click();
  }

  /**
   * Start a stopped agent or shell record into this window: a fresh panel
   * whose spawn is `start_record` with the panel's frames channel (an agent
   * gets a NEW session). The terminal binds to the record's row in place.
   * A record whose terminal is live just activates it; an exited one that
   * is still attached is replaced (the backend closes it on start, so the
   * local panel goes without a close call of its own).
   */
  async startRecordRow(
    recordId: string,
    opts: { resume?: boolean; sessionId?: string; retried?: boolean } = {},
  ): Promise<void> {
    const rec = this.records.get(recordId);
    if (!rec || rec.starting) return;
    // A source job is history: running it again is the source's action.
    if (rec.kind === "job") return;
    const attachedId = this.liveTermOf(recordId);
    const attached = attachedId !== null ? this.entries.get(attachedId) : undefined;
    if (attachedId !== null && attached && isLive(attached.status)) {
      this.activate(attachedId);
      return;
    }
    // A retry goes on with what was already answered.
    if (opts.resume && opts.sessionId === undefined && !opts.retried && rec.kind === "agent") {
      rec.starting = true;
      const picked = await this.pickSession(rec).finally(() => {
        rec.starting = false;
      });
      if (picked === null) return;
      if (picked !== undefined) opts = { ...opts, sessionId: picked };
    }
    rec.starting = true;
    if (attachedId !== null) this.dropEntry(attachedId, false);
    let tool = rec.agent ? this.agentTools.byId(rec.agent.toolId) : undefined;
    if (rec.agent && !tool) {
      await this.agentTools.load().catch(() => {});
      tool = this.agentTools.byId(rec.agent.toolId);
    }
    const host = document.createElement("div");
    host.className = "chappa-panel-host";
    this.stack.appendChild(host);
    const projectRoot = rec.projectId !== null ? (this.projects.get(rec.projectId)?.path ?? null) : null;
    const pathBase =
      rec.kind === "agent"
        ? tool?.runtime.kind === "docker_exec"
          ? this.containerPathBase(tool.runtime, [])
          : baseFor({ kind: "agent", projectRoot, spawnCwd: null }, this.home)
        : baseFor(
            rec.projectId !== null
              ? { kind: "projectShell", projectRoot }
              : { kind: "workspaceShell", spawnCwd: rec.terminal?.cwd ?? null },
            this.home,
          );
    const start = async (onFrame: (buf: ArrayBuffer) => void): Promise<number> => {
      const frames = ipc.makeProjectFramesChannel((data) => {
        onFrame(data instanceof ArrayBuffer ? data : Uint8Array.from(data).buffer);
      });
      if (opts.resume) {
        // The provider continues the saved conversation. No saved session
        // falls through to a plain start (nothing to continue); a refusal
        // is reported, never papered over with a fresh session.
        try {
          const resumed = await withAgentFilesTrust(() => this.api.resumeRecord(recordId, frames, opts.sessionId));
          return resumed.term_id;
        } catch (err) {
          if (!ipc.isResumeFailure(err) || err.kind !== "no_session") throw err;
        }
      }
      const answer = await withAgentFilesTrust(() => this.api.startRecord(recordId, frames));
      if (answer.term_id === null) throw new Error(`${rec.name} did not start a terminal`);
      return answer.term_id;
    };
    const bind = (id: number, panel: PanelHost): void => {
      this.seen.add(id);
      // The created broadcast can beat this answer and adopt the id first;
      // its placeholder (no pane yet) gives way to the real panel.
      this.entries.get(id)?.panel.dispose(false);
      const base: RailEntry = {
        id,
        panel,
        host,
        name: rec.name,
        status: "starting",
        exitCode: null,
        title: null,
        activity: false,
        bell: false,
        attention: null,
        recordId,
      };
      const entry: RailEntry =
        rec.kind === "agent"
          ? {
              ...base,
              kind: "agent",
              agent: {
                toolId: rec.agent?.toolId ?? 0,
                toolType: tool?.tool_type ?? "custom",
                model: tool?.model ?? null,
                runtime: tool?.runtime ?? { kind: "host" },
                projectId: rec.projectId,
                container: null,
                bridge: "ok",
                transport: tool?.transport ?? "tty",
                parentId: null,
              },
            }
          : rec.projectId !== null
            ? { ...base, kind: "project-shell", projectShell: { projectId: rec.projectId } }
            : { ...base, kind: "shell" };
      this.entries.set(id, entry);
      rec.termId = id;
      rec.status = "starting";
      rec.starting = false;
      this.lruAcquire(id);
      this.activate(id);
      this.renderRail();
      void this.reconcile();
      const pending = this.pendingAgentEvents.get(id);
      this.pendingAgentEvents.delete(id);
      for (const e of pending ?? []) this.applyAgentEvent(e);
    };
    const panel: PanelHost =
      tool?.transport === "json"
        ? new TranscriptPanel({
            container: host,
            api: this.api,
            active: false,
            spawn: () => start(() => {}),
            onCreated: (id) => bind(id, panel),
            onSent: (id) => this.setAgentWaiting(id, false),
            pathBase,
            openPath: this.openPathToast,
          })
        : new TerminalPanel({
            container: host,
            api: this.api,
            settings: this.settings,
            active: false,
            spawn: (onFrame) => start(onFrame),
            onCreated: (id) => bind(id, panel),
            pathBase,
            openPath: this.openPath,
          });
    try {
      await panel.start();
    } catch (err) {
      console.error(`[chappa-ai] failed to start ${rec.name}: ${err}`);
      host.remove();
      rec.starting = false;
      this.renderRail();
      if (ipc.isResumeFailure(err)) {
        // Back to the card, which says what the provider said and still
        // offers to try again, and a fresh start beside it.
        this.showRecordPane({ kind: "record", recordId });
        if (err.kind === "program_missing") {
          this.recordPane?.setFailure(err.message);
          // The program may be back in a moment: one more try by itself.
          // The provider was never asked, so nothing it refused is repeated.
          if (opts.retried) return;
          await new Promise((resolve) => setTimeout(resolve, this.programRetryMs));
          // Removed, or started by hand meanwhile: nothing left to retry.
          const id = this.liveTermOf(recordId);
          const entry = id !== null ? this.entries.get(id) : undefined;
          if (this.records.get(recordId) !== rec || rec.starting || (entry && isLive(entry.status))) return;
          await this.startRecordRow(recordId, { ...opts, retried: true });
          return;
        }
        const text = err.kind === "resume_rejected" ? err.provider_text || err.message : err.message;
        this.recordPane?.setFailure(`Resume failed: ${text}`);
        return;
      }
      void this.showError(String(err instanceof Error ? err.message : err));
    }
  }

  /** A `term://summary`: the entry's current run (the frozen strip) and
   *  the record's newest run (the card) take the posted text; a card on
   *  screen for that record redraws its summary block. */
  applySummary(p: ipc.TerminalSummaryEvent): void {
    const summary: RunSummary = { text: p.summary, source: p.summary_source };
    const entry = this.entries.get(p.term_id);
    if (entry) this.entries.set(p.term_id, railReducer(entry, { type: "summary", summary }));
    const recordId = p.record_id ?? entry?.recordId ?? null;
    const holder = recordId ? this.runHolderOf(recordId) : undefined;
    if (holder) {
      const run = holder.lastRun;
      // The same run (or one whose uuid is unknown) takes the summary; an
      // older stored head gives way to the run that is posting.
      holder.lastRun =
        run && (!run.run_uuid || !p.run_uuid || run.run_uuid === p.run_uuid)
          ? { ...run, summary: p.summary, summary_source: p.summary_source }
          : {
              ...(p.run_uuid ? { run_uuid: p.run_uuid } : {}),
              status: "running",
              started_at_ms: this.now(),
              summary: p.summary,
              summary_source: p.summary_source,
            };
      const target = this.paneFor;
      if (target && this.recordPane?.active) {
        const built = this.paneView(target);
        if (built && built.recordId === recordId) this.recordPane.setSummary(built.view.summary);
      }
    }
    // A stopped record row grows its marker (renderRail redraws the strip
    // too); otherwise only the strip over the active panel can change.
    if (recordId && this.records.has(recordId)) this.renderRail();
    else {
      if (entry && entry.id === this.activeId) this.renderFrozenStrip();
      // A command's card on the dashboard shows it too.
      this.renderDashboard();
    }
  }

  /** Whatever row keeps a record's newest run: a stopped/bound record row,
   *  or a project / workspace command row. */
  private runHolderOf(recordId: string): RecordRow | ProcessRow | WorkspaceCommandRow | undefined {
    const rec = this.records.get(recordId);
    if (rec) return rec;
    for (const s of this.openProjects.values()) {
      for (const row of s.processRows.values()) if (row.recordId === recordId) return row;
    }
    for (const row of this.wsCmds.values()) if (row.recordId === recordId) return row;
    return undefined;
  }

  // --- the frozen strip -------------------------------------------

  /** Show the strip above the active panel while its entry is dead (the
   *  output stays readable under it), hide it otherwise. */
  private renderFrozenStrip(): void {
    const entry = this.activeId !== null ? this.entries.get(this.activeId) : undefined;
    const rec = entry?.recordId ? (this.records.get(entry.recordId) ?? null) : null;
    const state = entry && !entry.adopted ? paneState(rec, entry) : null;
    if (!entry || !state || state.kind !== "frozen") {
      if (this.frozenStrip.shown) this.frozenStrip.hide();
      return;
    }
    const text = frozenStripText(
      {
        status: state.status,
        exitCode: state.exitCode,
        endedAtMs: entry.endedAtMs ?? null,
        problem: entry.programMissing ? PROGRAM_MISSING_TEXT : null,
      },
      this.now(),
    );
    this.frozenStrip.show(text, this.frozenStart(entry, rec), entry.summary ?? null);
  }

  /** What the strip's button starts: the record, the project command, or
   *  the workspace command behind the entry — nothing for an ephemeral row. */
  private frozenStart(entry: RailEntry, rec: RecordRow | null): { label: string; run: () => void } | null {
    if (rec?.kind === "job") return null;
    if (rec) return { label: startLabel(rec.kind), run: () => void this.startRecordRow(rec.recordId) };
    if (entry.kind === "process" && entry.process) {
      const { projectId, name } = entry.process;
      return { label: startLabel("command"), run: () => void this.startProcess(projectId, name) };
    }
    for (const row of this.wsCmds.values()) {
      if (row.termId === entry.id) {
        const name = row.name;
        return { label: startLabel("command"), run: () => void this.startWorkspace(name) };
      }
    }
    return null;
  }

  // --- the dashboard ----------------------------------------------
  //
  // A page in the stack, beside the panels and the record card: one card per
  // row of every open project plus the workspace. It reads the same row state
  // the rail does and repaints from the same hooks as ACTIVE
  // (renderActiveSection's head); starting, stopping and jumping go through
  // the rail's own handlers.

  private ensureDashboard(): Dashboard {
    if (!this.dashboard) {
      this.dashboard = new Dashboard({
        onJump: (key) => this.dashboardJump(key),
        onAction: (key, action) => this.dashboardAction(key, action),
        onClose: () => this.closeDashboard(),
        loadRuns: (key) => this.dashboardRuns(key),
      });
      this.stack.appendChild(this.dashboard.host);
    }
    return this.dashboard;
  }

  /** The ACTIVE header's grid button: open the dashboard, or leave it. */
  toggleDashboard(): void {
    if (this.dashboard?.active) this.closeDashboard();
    else this.openDashboard();
  }

  /** Front the dashboard: the panel or card on screen steps back (and comes
   *  back on Back), the stored lines are read afresh. */
  openDashboard(): void {
    const dash = this.ensureDashboard();
    if (dash.active) return;
    // One page at a time: a source view on screen hands over what IT covered.
    const fromView = this.openViewName !== null ? this.projectsPlace : undefined;
    this.hideSourceView();
    this.dashboardPrev =
      fromView !== undefined
        ? fromView
        : this.paneFor !== null
          ? { pane: this.paneFor }
          : this.activeId !== null
            ? { termId: this.activeId }
            : null;
    this.stepBackForPage();
    this.dashTails.clear();
    dash.setBackTo(this.backToText(this.dashboardPrev));
    dash.setActive(true);
    this.dashboardBtn.classList.add("open");
    // Clears the rows' active markers and the strip; its ACTIVE tail paints
    // the dashboard.
    this.renderRail();
  }

  /** Back (or Escape): leave the dashboard for what it covered. */
  closeDashboard(): void {
    const prev = this.dashboardPrev;
    if (!this.hideDashboard()) return;
    this.returnTo(prev);
  }

  /** Show what a page covered (its back arrow's target). A view that left
   *  the rail meanwhile is skipped for what it covered. */
  private returnTo(prev: PagePrev): void {
    if (!prev) {
      // Nothing to return to: the stack's empty state, not a blank.
      this.syncStackEmpty();
      return;
    }
    if ("termId" in prev) {
      if (this.entries.has(prev.termId)) this.activate(prev.termId);
      else this.syncStackEmpty();
      return;
    }
    if ("pane" in prev) {
      this.showRecordPane(prev.pane);
      return;
    }
    if (!isBuiltView(prev.view) || !this.tabViews().includes(prev.view)) {
      this.returnTo(prev.prev);
      return;
    }
    this.openSourceView(prev.view, { prev: prev.prev });
  }

  /** How a back arrow names what it returns to ("Back to …"). */
  private backToText(prev: PagePrev): string {
    if (!prev) return "the workspace";
    if ("view" in prev) return pageLabel(prev.view);
    if ("termId" in prev) {
      const entry = this.entries.get(prev.termId);
      return entry ? `“${this.entryLabel(entry)}”` : "the workspace";
    }
    const pane = prev.pane;
    return pane.kind === "record" ? "the run" : `“${pane.name}”`;
  }

  /** Take the dashboard off screen (something else is being shown). Answers
   *  whether it was showing. */
  private hideDashboard(): boolean {
    if (!this.dashboard?.active) return false;
    this.dashboard.setActive(false);
    this.dashboardBtn.classList.remove("open");
    this.dashboardPrev = null;
    return true;
  }

  /** Repaint the dashboard from the current rows (nothing while closed). */
  private renderDashboard(): void {
    if (!this.dashboard?.active) return;
    const groups = this.dashboardGroups();
    this.dashboard.update(groups, this.now());
    this.readDashboardTails(groups);
  }

  /** The cards, grouped: each open project in open order, then the
   *  workspace. Records of projects that are not open are left out. */
  private dashboardGroups(): DashGroupInput[] {
    const byProject = new Map<number, CardInput[]>();
    for (const id of this.openProjects.keys()) byProject.set(id, []);
    const workspace: CardInput[] = [];
    const place = (projectId: number | null, card: CardInput): void => {
      if (projectId === null) workspace.push(card);
      else byProject.get(projectId)?.push(card);
    };
    for (const state of this.openProjects.values()) {
      for (const row of state.processRows.values()) {
        place(state.id, {
          key: `cmd:${state.id}:${row.name}`,
          kind: "command",
          name: row.name,
          recordId: row.recordId,
          lastRun: row.lastRun,
          live: this.commandLive(row.status, row.exitCode, row.termId, row.bell, row.activity),
          lastText: row.recordId ? this.dashTails.get(row.recordId) : null,
        });
      }
    }
    for (const row of this.wsCmds.values()) {
      const entry = row.termId !== null ? this.entries.get(row.termId) : undefined;
      place(null, {
        key: `ws:${row.name}`,
        kind: "command",
        name: row.name,
        recordId: row.recordId,
        lastRun: row.lastRun,
        live: this.commandLive(row.status, row.exitCode, row.termId, entry?.bell ?? false, entry?.activity ?? false),
        lastText: row.recordId ? this.dashTails.get(row.recordId) : null,
      });
    }
    for (const rec of this.records.values()) {
      const termId = this.liveTermOf(rec.recordId);
      const entry = termId !== null ? this.entries.get(termId) : undefined;
      const { canResume, captures } = this.resumeFacts(rec);
      place(rec.projectId, {
        key: `rec:${rec.recordId}`,
        kind: rec.kind,
        name: entry ? this.entryLabel(entry) : recordLabel(rec),
        recordId: rec.recordId,
        lastRun: rec.lastRun,
        savedSession: rec.savedSession,
        canResume,
        captures,
        job: rec.job,
        live: termId !== null && entry ? this.entryLive(termId, entry) : null,
        lastText: (termId !== null ? this.lastText.get(termId) : undefined) ?? this.dashTails.get(rec.recordId) ?? null,
      });
    }
    // Live rows without a record (an ephemeral agent): live facts only.
    const wsTerms = new Set([...this.wsCmds.values()].map((r) => r.termId));
    for (const [id, entry] of this.entries) {
      if (entry.recordId || entry.kind === "process" || entry.kind === "workspace-command" || wsTerms.has(id)) continue;
      place(entry.agent?.projectId ?? entry.projectShell?.projectId ?? null, {
        key: `term:${id}`,
        kind: entry.agent ? "agent" : "terminal",
        name: this.entryLabel(entry),
        recordId: null,
        lastRun: null,
        live: this.entryLive(id, entry),
        lastText: this.lastText.get(id) ?? null,
      });
    }
    const groups: DashGroupInput[] = [];
    for (const [id, cards] of byProject) {
      const project = this.projects.get(id);
      groups.push({
        key: `p:${id}`,
        name: this.projectLabel(id),
        badge: () => this.badgeFor(id),
        badgeSig: `${project?.name ?? ""}\u001f${project?.initials ?? ""}\u001f${project?.color ?? ""}`,
        cards,
      });
    }
    groups.push({ key: "ws", name: "Workspace", badge: null, badgeSig: "", cards: workspace });
    return groups;
  }

  /** An attached terminal's facts for its card. Attention as the rail
   *  derives it: the typed waiting tier, else a bell or a bridge fault. */
  private entryLive(termId: number, entry: RailEntry): CardLive {
    return {
      status: entry.status,
      exitCode: entry.exitCode,
      endedAtMs: entry.endedAtMs ?? null,
      attention: isWaiting(entry) ? "agent-waiting" : entry.bell || bridgeFault(entry.agent) ? "badge" : null,
      activity: entry.activity,
      stats: this.stats.get(termId),
      summary: entry.summary ?? null,
      programStatus: entry.programStatus ?? null,
    };
  }

  /** A command row's facts: its lifecycle status is the row's own (the
   *  process events), the rest comes from its terminal while one is
   *  attached. Null for a stopped command with no terminal. */
  private commandLive(
    status: RailStatus,
    exitCode: number | null,
    termId: number | null,
    bell: boolean,
    activity: boolean,
  ): CardLive | null {
    const entry = termId !== null ? this.entries.get(termId) : undefined;
    if (!entry && !isLive(status)) return null;
    return {
      status,
      exitCode,
      endedAtMs: entry?.endedAtMs ?? null,
      attention: entry && isWaiting(entry) ? "agent-waiting" : bell ? "badge" : null,
      activity,
      stats: termId !== null ? this.stats.get(termId) : null,
      summary: entry?.summary ?? null,
      programStatus: entry?.programStatus ?? null,
    };
  }

  /** Read the newest stored run of every stopped card once per opening:
   *  its head replaces a stale one on the row (the run that just ended),
   *  and its last line fills a card that has no summary. A card seen live
   *  is read again when it stops. */
  private readDashboardTails(groups: DashGroupInput[]): void {
    for (const group of groups) {
      for (const card of group.cards) {
        const id = card.recordId;
        if (!id) continue;
        if (card.live !== null && isLive(card.live.status as RailStatus)) {
          this.dashTails.delete(id);
          continue;
        }
        if (card.live !== null || this.dashTails.has(id) || this.dashTailReads.has(id)) continue;
        this.dashTailReads.add(id);
        void this.api
          .getRecordRuns(id, 1)
          .then((runs) => {
            const run = runs?.[0];
            const holder = this.runHolderOf(id);
            // Only a row that is still stopped takes the stored head.
            if (run && holder && !this.holderAttached(holder)) holder.lastRun = run;
            this.dashTails.set(id, run ? tailLine(run) : null);
          })
          .catch(() => {
            this.dashTails.set(id, null);
          })
          .finally(() => {
            this.dashTailReads.delete(id);
            this.renderDashboard();
          });
      }
    }
  }

  /** Whether a run holder has a terminal attached in this window. */
  private holderAttached(holder: RecordRow | ProcessRow | WorkspaceCommandRow): boolean {
    return holder.termId !== null && this.entries.has(holder.termId);
  }

  /** A card's run history: the record's ledger, newest first. */
  private async dashboardRuns(key: string): Promise<ipc.RunDto[] | null> {
    const recordId = this.dashboardRecordId(key);
    if (!recordId) return null;
    return (await this.api.getRecordRuns(recordId)) ?? [];
  }

  /** The record behind a card key, when it has one. */
  private dashboardRecordId(key: string): string | null {
    const target = parseDashKey(key);
    if (!target) return null;
    if (target.kind === "rec") return target.recordId;
    if (target.kind === "cmd") return this.rowFor(target.projectId, target.name)?.recordId ?? null;
    if (target.kind === "ws") return this.wsCmds.get(target.name)?.recordId ?? null;
    return null;
  }

  /** A card click: front its row — its terminal when one is attached, else
   *  its record card — expanding its project the way an ACTIVE row does. */
  private dashboardJump(key: string): void {
    const target = parseDashKey(key);
    if (!target) return;
    if (target.kind === "cmd") {
      this.expandProject(target.projectId, { follow: false });
      this.activateProcess(target.projectId, target.name);
    } else if (target.kind === "ws") {
      const row = this.wsCmds.get(target.name);
      if (!row) return;
      if (row.termId !== null && this.entries.has(row.termId)) this.activate(row.termId);
      else this.showRecordPane({ kind: "workspace-command", name: row.name });
    } else if (target.kind === "rec") {
      const rec = this.records.get(target.recordId);
      if (!rec) return;
      if (rec.projectId !== null && this.openProjects.has(rec.projectId)) this.expandProject(rec.projectId, { follow: false });
      this.activateRecord(rec.recordId);
    } else {
      const entry = this.entries.get(target.termId);
      if (!entry) return;
      const project = entry.agent?.projectId ?? entry.projectShell?.projectId ?? null;
      if (project !== null && this.openProjects.has(project)) this.expandProject(project, { follow: false });
      this.activate(target.termId);
    }
  }

  /** A card's hover action, through the handler the rail uses for that
   *  row: the command start/stop/restart paths, `startRecordRow` (and its
   *  resume) for records, the row × (with its confirm) to stop a terminal. */
  private dashboardAction(key: string, action: CardActionId): void {
    const target = parseDashKey(key);
    if (!target) return;
    if (target.kind === "cmd") {
      const { projectId, name } = target;
      if (action === "start" || action === "resume") void this.startProcess(projectId, name);
      else if (action === "stop") void this.stopProcess(projectId, name);
      else void this.restartProcess(projectId, name);
    } else if (target.kind === "ws") {
      if (action === "start" || action === "resume") void this.startWorkspace(target.name);
      else if (action === "stop") void this.stopWorkspace(target.name);
      else void this.restartWorkspace(target.name);
    } else if (target.kind === "rec") {
      const termId = this.liveTermOf(target.recordId);
      if (action === "start") void this.startRecordRow(target.recordId);
      else if (action === "resume") void this.startRecordRow(target.recordId, { resume: true });
      else if (termId === null) return;
      else if (action === "stop") void this.closePanel(termId);
      else void this.restartAgent(target.recordId, termId);
    } else if (action === "stop") {
      void this.closePanel(target.termId);
    }
  }

  /** Stop one process (idempotent: a non-running process stays put — the
   *  stopped command keeps no pane) and dispose its panel. */
  private async stopProcess(projectId: number, name: string, force = false): Promise<void> {
    const row = this.rowFor(projectId, name);
    if (!row) return;
    let answer: ipc.StopAnswer | void = undefined;
    try {
      answer = force
        ? await this.api.stopProjectProcess(projectId, name, true)
        : await this.api.stopProjectProcess(projectId, name);
    } catch {
      // Not in Tauri / transient — the process row still reflects the event.
    }
    if (answer && answer.stopping) {
      // A running command has its grace period to clean up: the row reads
      // "Stopping…" and the pane stays until the event that says the stop
      // is over (which may already have landed).
      if (row.status === "starting" || row.status === "running") {
        row.stopping = true;
        this.processRowChanged(row);
      }
      return;
    }
    this.finishProcessStop(row);
  }

  /** A stop is over: the row reads stopped and its pane goes. Stopping the
   *  command the stack is showing lands on ITS stopped pane, not on whatever
   *  panel the dispose fallback would activate. */
  private finishProcessStop(row: ProcessRow): void {
    row.stopping = false;
    row.status = "stopped";
    row.exitCode = null;
    const wasFocused = row.termId !== null && this.activeId === row.termId;
    this.disposeProcessPanel(row);
    if (wasFocused) this.showRecordPane({ kind: "command", projectId: row.projectId, name: row.name });
    this.processRowChanged(row);
    const waiters = this.stopWaiters.get(row) ?? [];
    this.stopWaiters.delete(row);
    for (const done of waiters) done();
  }

  /** Resolves once `row`'s clean stop is over (or after a bound, so a lost
   *  event cannot hang a restart). */
  private untilStopped(row: ProcessRow): Promise<void> {
    if (!row.stopping) return Promise.resolve();
    return new Promise((resolve) => {
      const waiters = this.stopWaiters.get(row) ?? [];
      waiters.push(resolve);
      this.stopWaiters.set(row, waiters);
      setTimeout(resolve, STOP_WAIT_MS);
    });
  }

  /** Restart = stop if live, then start (a stopped process just starts).
   *  The start waits for the stop to finish, so the new run finds the old
   *  one's ports free. */
  private async restartProcess(projectId: number, name: string): Promise<void> {
    await this.stopProcess(projectId, name);
    const row = this.rowFor(projectId, name);
    if (row) await this.untilStopped(row);
    await this.startProcess(projectId, name);
  }

  /** Settings ▸ Sources' Restart on a launched source that is down: the
   *  same restart as the command's own row, a workspace command or a
   *  project's process (Rust starts nothing whose content is not trusted).
   *  A project that is not open has no row to restart, so it says so
   *  instead of doing nothing. */
  private async restartSource(source: Source): Promise<void> {
    const o = source.origin;
    if (o.kind !== "launched") return;
    if (o.project_id === null) {
      if (!this.wsCmds.has(o.command)) throw new Error(`The workspace command "${o.command}" is no longer listed.`);
      await this.restartWorkspace(o.command);
      return;
    }
    if (!this.rowFor(o.project_id, o.command)) {
      throw new Error(`Open its project to restart "${o.command}".`);
    }
    await this.restartProcess(o.project_id, o.command);
  }

  // --- workspace commands -----------------------------------------

  /** Fetch the stored workspace commands and rebuild the COMMANDS rows (blank
   *  start: mount spawns nothing — this only seeds the command list). */
  async loadWorkspaceCommands(): Promise<void> {
    let rows: Map<string, WorkspaceCommandRow> = new Map();
    try {
      const list = await this.api.listWorkspaceCommands();
      rows = new Map(list.map((dto) => [dto.name, wsRowFromDto(dto)]));
    } catch {
      // Not in Tauri / transient — the COMMANDS section stays empty.
    }
    this.wsCmds.clear();
    for (const [name, row] of rows) this.wsCmds.set(name, row);
    this.wsCmdsSig = "\u0000never-rendered";
    this.renderWorkspaceCmds();
  }

  /** The `up-all` seed: `auto_start` commands start at launch, after settings
   *  and the command list load — each with its own frames channel (the
   *  webview-only artifact Rust cannot fabricate). */
  private async startAutoStartWorkspace(): Promise<void> {
    for (const row of this.wsCmds.values()) {
      if (row.autoStart && row.runnable !== false) await this.startWorkspace(row.name);
    }
  }

  /** Re-read the workspace rows after the workspace file changed state
   *  (linked, unlinked, edited, trusted): rows that stay keep their panels,
   *  rows that went away lose theirs. */
  private async reloadWorkspaceRows(): Promise<void> {
    let list: ipc.WorkspaceCommandDto[];
    try {
      list = await this.api.listWorkspaceCommands();
    } catch {
      return;
    }
    const next = new Map<string, WorkspaceCommandRow>();
    for (const dto of list) {
      const row = wsRowFromDto(dto);
      const old = this.wsCmds.get(dto.name);
      if (old) {
        row.panel = old.panel;
        row.host = old.host;
      }
      next.set(dto.name, row);
    }
    for (const [name, old] of this.wsCmds) if (!next.has(name)) this.disposeWorkspacePanel(old);
    this.wsCmds.clear();
    for (const [name, row] of next) this.wsCmds.set(name, row);
    this.wsCmdsSig = "\u0000never-rendered";
    this.renderWorkspaceCmds();
  }

  /** At launch: a linked workspace file whose content is not trusted asks
   *  first (nothing in it starts otherwise). */
  private async checkWorkspaceFile(): Promise<void> {
    let status: ipc.WorkspaceFileStatusDto;
    try {
      status = await ipc.workspaceFileStatus();
    } catch {
      return; // not in Tauri / no workspace state
    }
    this.setWorkspaceProblem(status);
    await this.askWorkspaceTrust(status);
  }

  /** The workspace file's problem from its status: kept for the rail and
   *  Needs you, announced once per content. */
  private setWorkspaceProblem(status: ipc.WorkspaceFileStatusDto | null | undefined): void {
    this.workspaceProblem = statusProblem(status);
    this.fileProblemChanged("workspace", "The workspace file", this.workspaceProblem, null);
  }

  /** "chappa.yml of <project>" for project `id`. */
  private projectFileLabel(id: number): string {
    return `chappa.yml of ${this.projects.get(id)?.name ?? `project ${id}`}`;
  }

  /** A file started or stopped failing to load: one notification the first
   *  time each content fails (not again until the file changes), then the
   *  rail markers and Needs you follow. `problem` null = it loads. */
  private fileProblemChanged(key: string, label: string, problem: ipc.FileProblemDto | null, projectId: number | null): void {
    if (this.problemNotices.take(key, problem) && problem) {
      const { title, body } = fileProblemNotice(label, problem);
      const recorded = this.center.record({ termId: 0, projectId, processName: null, kind: "notify", title, body, view: "attention" });
      if (this.windowFocused) this.banners.show(recorded);
      else void this.api.osNotify(title, body);
    }
    this.renderFileProblemMarkers();
    this.renderNeedsYou();
  }

  /** Open a file that is not loaded at its line (a failure is a toast). */
  private openProblemFile(p: ipc.FileProblemDto): void {
    void this.openPathToast({ path: p.file, ...(p.line ? { line: p.line } : {}) });
  }

  /** The files not loaded, as Needs you lists them: the workspace file
   *  first, then the open projects in open order. */
  /** Read the folders waiting for an agent settings review and repaint
   *  Needs you. */
  private async refreshAgentFilesAsks(): Promise<void> {
    try {
      this.agentFilesAsks = await ipc.agentFilesWaiting();
    } catch {
      return;
    }
    this.renderNeedsYou();
  }

  /** Read the project environments waiting for the person and repaint
   *  Needs you. */
  private async refreshEnvironmentsWaiting(): Promise<void> {
    try {
      this.environmentsWaiting = (await ipc.projectEnvironmentsWaiting()) ?? [];
    } catch {
      return;
    }
    this.renderNeedsYou();
  }

  private environmentRows(): ProjectEnvironmentRow[] {
    return this.environmentsWaiting.map((waiting) => ({
      waiting,
      open: () => this.openEditPane(waiting.projectId),
    }));
  }

  /** Read the changed agent setups again and repaint Needs you. */
  private async refreshPostureWarnings(): Promise<void> {
    try {
      this.postureWarnings = (await ipc.agentPostureWarnings()) ?? [];
    } catch {
      return;
    }
    this.renderNeedsYou();
  }

  private postureWarningRows(): PostureWarningRow[] {
    return this.postureWarnings.map((warning) => ({
      warning,
      dismiss: () => {
        void ipc.agentPostureDismiss(warning.id).then(
          () => this.refreshPostureWarnings(),
          (err: unknown) => void this.showError(errorText(err)),
        );
      },
    }));
  }

  private agentFilesRows(): AgentFilesRow[] {
    return this.agentFilesAsks.map((ask) => {
      const entry = this.entries.get(ask.processId);
      return {
        ask,
        agent: entry ? this.entryLabel(entry) : `agent ${ask.processId}`,
        review: () => void this.askAgentFiles(ask.folder, ask.contained === true),
      };
    });
  }

  /** The trust prompt for what agents started in `folder` run on their own
   *  (as a contained agent's container sees it, when `contained`); true
   *  once the folder is trusted as it is now. */
  private async askAgentFiles(folder: string, contained = false): Promise<boolean> {
    try {
      return await askAgentFilesTrust(
        folder,
        {
          ...tauriAgentFiles,
          confirm: (question, prompt) => trustDialog(question, { kind: "file", data: prompt }, { okLabel: "Trust" }),
        },
        contained,
      );
    } catch (err) {
      if (isStaleTrust(err)) this.showToast(`${errorText(err)}.`, "warn");
      else if (!errorText(err).includes("cancelled")) void this.showError(errorText(err));
      return false;
    }
  }

  /** Read the waiting push asks again and repaint Needs you. */
  private async refreshPushAsks(): Promise<void> {
    try {
      this.pushAsks = await ipc.pushReviewWaiting();
    } catch {
      return;
    }
    this.renderNeedsYou();
  }

  private pushReviewRows(): PushReviewRow[] {
    return this.pushAsks.map((ask) => ({
      ask,
      project: ask.projectId !== null ? (this.projects.get(ask.projectId)?.name ?? null) : null,
      open: () => void this.openPushReview(ask.processId),
    }));
  }

  /** Read the waiting agent tool proposals again and repaint Needs you. */
  private async refreshToolAsks(): Promise<void> {
    void this.toolProposalPage?.refresh();
    try {
      this.toolAsks = (await ipc.toolProposalsWaiting()) ?? [];
    } catch {
      return;
    }
    this.renderNeedsYou();
  }

  private toolProposalRows(): ToolProposalRow[] {
    return this.toolAsks.map((ask) => ({ ask, open: () => void this.openToolProposal(ask.id) }));
  }

  /** Open the review page of proposal `id`. */
  private async openToolProposal(id: string): Promise<void> {
    if (!this.toolProposalPage) {
      this.toolProposalPage = new ToolProposalPage({
        edit: (tool, save) => this.ensureSettingsPane().agentsSection.editProposed(tool, save),
        onClose: () => {
          if (this.activeId !== null) this.entries.get(this.activeId)?.panel.focusInput();
        },
        onDone: (text) => this.showToast(text),
        onSaved: () => void this.agentTools.load().catch(() => undefined),
      });
      this.root.appendChild(this.toolProposalPage.host);
    }
    await this.toolProposalPage.open(id, this.needsYouView?.active ? VIEW_LABELS.attention : "the workspace");
  }

  /** Read the automations waiting for approval again and repaint Needs you. */
  private async refreshAutomationAsks(): Promise<void> {
    if (!ipc.inTauri()) return;
    void this.automationApprovalPage?.refresh();
    try {
      const [listed, asks] = await Promise.all([ipc.automationsList(), ipc.automationProposalsWaiting()]);
      this.automationsWaiting = (listed ?? []).filter((a) => a.standing !== "approved");
      this.automationAsks = asks ?? [];
    } catch {
      return;
    }
    this.renderNeedsYou();
  }

  private automationApprovalRows(): AutomationApprovalRow[] {
    return [
      ...this.automationAsks.map((proposal) => ({ proposal, open: () => void this.openAutomationApproval({ kind: "proposal", id: proposal.id }) })),
      ...this.automationsWaiting.map((stored) => ({ stored, open: () => void this.openAutomationApproval({ kind: "stored", id: stored.id }) })),
    ];
  }

  /** Open the approval page of a stored automation or a proposal. */
  private async openAutomationApproval(target: ApprovalTarget): Promise<void> {
    if (!this.automationApprovalPage) {
      this.automationApprovalPage = new AutomationApprovalPage({
        onClose: () => {
          if (this.activeId !== null) this.entries.get(this.activeId)?.panel.focusInput();
          void this.refreshAutomationAsks();
        },
        onDone: (text) => this.showToast(text),
      });
      this.root.appendChild(this.automationApprovalPage.host);
    }
    await this.automationApprovalPage.open(target, this.needsYouView?.active ? VIEW_LABELS.attention : "the workspace");
  }

  /** Read the forge host list again (it changes in Settings). */
  private refreshForgeHosts(): void {
    if (!ipc.inTauri()) return;
    forgeHosts().then(
      (hosts) => (this.forgeHostNames = new Set(hosts.map((h) => h.host))),
      () => undefined,
    );
  }

  /** Open the pull request at `url` on its own page, over the view it was
   *  opened from. */
  openPullRequest(url: string, backTo = "PRs"): void {
    if (!this.prPage) {
      this.prPage = new PrPage({
        onClose: () => {
          if (this.prsView?.active) this.prsView.host.focus?.();
          else if (this.activeId !== null) this.entries.get(this.activeId)?.panel.focusInput();
        },
      });
      this.root.appendChild(this.prPage.host);
    }
    this.refreshForgeHosts();
    void this.prPage.open(url, backTo);
  }

  /** Open the review page for agent `termId`'s worktree. */
  private async openPushReview(termId: number): Promise<void> {
    if (!this.pushReviewPage) {
      this.pushReviewPage = new PushReviewPage({
        onClose: () => {
          if (this.activeId !== null) this.entries.get(this.activeId)?.panel.focusInput();
        },
        onDone: (text) => this.showToast(text),
      });
      this.root.appendChild(this.pushReviewPage.host);
    }
    const entry = this.entries.get(termId);
    const ask = this.pushAsks.find((a) => a.processId === termId);
    const agent = entry ? this.entryLabel(entry) : (ask?.agent ?? `agent ${termId}`);
    const backTo = this.needsYouView?.active
      ? VIEW_LABELS.attention
      : this.activeId !== null && this.entries.has(this.activeId)
        ? `“${this.entryLabel(this.entries.get(this.activeId)!)}”`
        : "the workspace";
    await this.pushReviewPage.open(termId, agent, backTo);
  }

  private fileProblemRows(): FileProblemRow[] {
    const rows: FileProblemRow[] = [];
    const open = (p: ipc.FileProblemDto) => () => this.openProblemFile(p);
    if (this.workspaceProblem) {
      const p = this.workspaceProblem;
      rows.push({ key: "workspace", label: "The workspace file", problem: p, ...(p.file ? { open: open(p) } : {}) });
    }
    for (const state of this.openProjects.values()) {
      const p = state.ymlProblem;
      if (p) rows.push({ key: `project:${state.id}`, label: this.projectFileLabel(state.id), problem: p, open: open(p) });
    }
    return rows;
  }

  /** The warning markers on the rail: the Workspace group title, and each
   *  project's tile and collapsed row, while its file does not load. */
  private renderFileProblemMarkers(): void {
    const header = this.wsGroupHeader;
    if (header) {
      header.querySelector(".chappa-file-problem-marker")?.remove();
      if (this.workspaceProblem) header.appendChild(problemMarker(this.workspaceProblem));
    }
    for (const state of this.openProjects.values()) {
      const row = state.summaryEl?.querySelector(".chappa-project-summary-expand");
      row?.querySelector(".chappa-file-problem-marker")?.remove();
      if (row && state.ymlProblem) row.insertBefore(problemMarker(state.ymlProblem), row.querySelector(".chappa-project-pill"));
    }
    for (const item of this.badgeBarList.querySelectorAll<HTMLElement>(".chappa-badge-bar-item")) {
      item.querySelector(".chappa-file-problem-marker")?.remove();
      const p = this.openProjects.get(Number(item.dataset.id))?.ymlProblem;
      item.classList.toggle("file-problem", !!p);
      if (p) item.appendChild(problemMarker(p));
    }
  }

  /** The workspace file's trust prompt, when its content is not trusted:
   *  exactly what the file runs; Trust records it (the person's key approves
   *  it) and answers the auto-start commands that may start now. */
  private async askWorkspaceTrust(status: ipc.WorkspaceFileStatusDto | null | undefined): Promise<string[]> {
    // Anything but a status naming an untrusted, loaded file asks nothing
    // (no workspace state answers nothing at all).
    if (status?.path && status.trusted && !status.error && status.trustHash) {
      // Trusted content now: a prompt still open about other content has
      // nothing left to decide.
      this.trustSlots.settle(WORKSPACE_TRUST, status.trustHash);
    }
    if (!status?.path || status.trusted || status.error || !status.trustHash) return [];
    const hash = status.trustHash;
    const ok = await this.askWorkspaceTrustDialog(status.prompt, hash);
    // null/superseded: a prompt for this or newer content decides instead.
    if (ok !== true) return [];
    try {
      const answer = await ipc.trustWorkspaceFile(hash);
      await this.reloadWorkspaceRows();
      return answer.start;
    } catch (err) {
      await this.trustRefused(WORKSPACE_TRUST, hash, err, (m) =>
        this.showError(`The workspace file was not trusted: ${m}`),
      );
      return [];
    }
  }

  /** The workspace file's one live trust prompt, for content `hash`. */
  private askWorkspaceTrustDialog(prompt: ipc.TrustPromptData | null, hash: string): Promise<TrustAnswer | null> {
    if (!prompt) return Promise.resolve(false);
    return this.trustSlots.ask(WORKSPACE_TRUST, hash, (slot) =>
      trustDialog(
        "Trust the workspace file's commands? Trusting covers everything listed below, exactly as written; " +
          "what runs automatically then starts at every launch without asking, and its sources are connected.",
        { kind: "file", data: prompt },
        { okLabel: "Trust", signal: slot.signal, notice: slot.changedAgain ? CHANGED_AGAIN_TEXT : undefined },
      ),
    );
  }

  /** `workspace://file`: the workspace file was linked, unlinked, changed on
   *  disk or trusted. The rows follow it; untrusted content asks. */
  private async applyWorkspaceFile(status: ipc.WorkspaceFileStatusDto): Promise<void> {
    this.setWorkspaceProblem(status);
    await this.reloadWorkspaceRows();
    this.settingsPane?.refreshWorkspace();
    for (const name of await this.askWorkspaceTrust(status)) await this.startWorkspace(name);
  }

  /** What the Settings Workspace tab reads and calls. */
  private workspaceSettingsApi(): WorkspaceSettingsApi {
    return {
      status: () => ipc.workspaceFileStatus(),
      rows: () => this.api.listWorkspaceCommands(),
      pick: () => ipc.pickWorkspaceFile(),
      link: (path) => ipc.linkWorkspaceFile(path),
      unlink: () => ipc.unlinkWorkspaceFile(),
      rename: () => this.renameWorkspaceFile(),
      confirmRename: (path) =>
        confirmDialog(renameText(path), { okLabel: "Rename", safeDefault: true }),
      trust: (hash) => ipc.trustWorkspaceFile(hash),
      confirmTrust: async (prompt, hash) => (await this.askWorkspaceTrustDialog(prompt, hash)) === true,
      confirmUnlink: (path) =>
        confirmDialog(
          `Unlink the workspace file ${path}?\n\nIts commands stop and its sources disconnect. The file stays on disk.`,
          { okLabel: "Unlink", safeDefault: true },
        ),
      changed: async (start) => {
        await this.reloadWorkspaceRows();
        for (const name of start) await this.startWorkspace(name);
      },
      openFile: (p) => this.openProblemFile(p),
    };
  }

  /** The frames-channel spawn a workspace command panel uses. */
  private spawnWorkspaceChannel(
    name: string,
    onFrame: (buf: ArrayBuffer) => void,
  ): Promise<number> {
    const frames = ipc.makeWorkspaceFramesChannel((data) => {
      onFrame(data instanceof ArrayBuffer ? data : Uint8Array.from(data).buffer);
    });
    return this.api.startWorkspaceCommand(name, frames);
  }

  /** Start one workspace command: build a fresh panel bound to its spawn and
   *  start it through startWorkspaceCommand. Idempotent on a live command. */
  async startWorkspace(name: string): Promise<void> {
    const row = this.wsCmds.get(name);
    if (!row) return;
    if (row.status === "starting" || row.status === "running") return;
    // Non-reentrant: flip to "starting" before the first await (the
    // startProcess precedent).
    row.status = "starting";
    this.updateWorkspaceRow(row);
    if (row.host) this.disposeWorkspacePanel(row);
    const host = document.createElement("div");
    host.className = "chappa-panel-host";
    this.stack.appendChild(host);
    const panel = new TerminalPanel({
      container: host,
      api: this.api,
      settings: this.settings,
      active: false,
      spawn: (onFrame) => this.spawnWorkspaceChannel(name, onFrame),
      pathBase: baseFor({ kind: "workspaceCommand", workingDir: row.workingDir, spawnCwd: null }, this.home),
      openPath: this.openPath,
    });
    row.host = host;
    row.panel = panel;
    try {
      const termId = await panel.start();
      this.registerWorkspacePanel(row, termId);
    } catch (err) {
      // Spawn failed (bad command, relative working_dir, …): surface + reset.
      console.error(`[chappa-ai] failed to start workspace command ${name}: ${err}`);
      this.disposeWorkspacePanel(row);
      row.status = "failed";
      this.updateWorkspaceRow(row);
    }
  }

  /** Register a started command's panel as the workspace command's entry: no
   *  project attribution (notifications follow the plain-shell rule), and no
   *  TERMINALS row — the command's card is its only row. */
  private registerWorkspacePanel(row: WorkspaceCommandRow, termId: number): void {
    if (!row.panel || !row.host) return;
    this.seen.add(termId);
    row.termId = termId;
    row.status = "starting";
    this.entries.set(termId, {
      id: termId,
      panel: row.panel,
      host: row.host,
      name: row.name,
      status: "starting",
      exitCode: null,
      title: null,
      activity: false,
      bell: false,
      attention: null,
      kind: "workspace-command",
      workspaceCommand: { name: row.name },
    });
    this.lruAcquire(termId);
    this.activate(termId);
    this.updateWorkspaceRow(row);
    this.renderRail();
  }

  /** Tear down a workspace command's panel + host and unregister its entry. */
  private disposeWorkspacePanel(row: WorkspaceCommandRow): void {
    if (row.termId !== null) {
      const wasActive = this.activeId === row.termId;
      // A run adopted after a backend restart has a pane of its own (not
      // the row's): it goes with the row's.
      const live = this.entries.get(row.termId);
      if (live && live.panel !== row.panel) {
        live.panel.dispose(false);
        live.host.remove();
      }
      this.entries.delete(row.termId);
      this.lru.release(row.termId);
      this.stats.forget(row.termId);
      this.attention.forget(row.termId);
      this.center.dropWaiting(row.termId);
      this.clipboardGate.forget(row.termId);
      if (wasActive) {
        this.activeId = null;
        this.showAfterClose();
      }
    }
    if (row.panel) {
      row.panel.dispose();
      row.panel = null;
    }
    if (row.host) {
      row.host.remove();
      row.host = null;
    }
    row.termId = null;
  }

  /** Stop one command (idempotent) and dispose its panel. */
  async stopWorkspace(name: string, force = false): Promise<void> {
    const row = this.wsCmds.get(name);
    if (!row) return;
    let answer: ipc.StopAnswer | void = undefined;
    try {
      answer = force
        ? await this.api.stopWorkspaceCommand(name, true)
        : await this.api.stopWorkspaceCommand(name);
    } catch {
      // Not in Tauri / transient — the row still reflects the event.
    }
    if (answer && answer.stopping) {
      // The grace period: "Stopping…" until the event that says it is over.
      if (row.status === "starting" || row.status === "running") {
        row.stopping = true;
        this.updateWorkspaceRow(row);
      }
      return;
    }
    this.finishWorkspaceStop(row);
  }

  /** A workspace command's stop is over: stopped, and its pane goes. */
  private finishWorkspaceStop(row: WorkspaceCommandRow): void {
    row.stopping = false;
    row.status = "stopped";
    row.exitCode = null;
    this.disposeWorkspacePanel(row);
    this.updateWorkspaceRow(row);
    const waiters = this.wsStopWaiters.get(row) ?? [];
    this.wsStopWaiters.delete(row);
    for (const done of waiters) done();
  }

  /** Restart = stop if live, then start (a stopped command just starts).
   *  The start waits for the stop to finish. */
  async restartWorkspace(name: string): Promise<void> {
    await this.stopWorkspace(name);
    const row = this.wsCmds.get(name);
    if (row?.stopping) {
      await new Promise<void>((resolve) => {
        const waiters = this.wsStopWaiters.get(row) ?? [];
        waiters.push(resolve);
        this.wsStopWaiters.set(row, waiters);
        setTimeout(resolve, STOP_WAIT_MS);
      });
    }
    await this.startWorkspace(name);
  }

  /** `+ Add command` — the editor, with the workspace working-dir
   *  hint ("absolute path (or empty for home)"). */
  private async addWorkspaceCommand(): Promise<void> {
    const form = await this.promptWorkspaceCommand(null, "Add command");
    if (!form) return;
    try {
      const rows = await this.api.saveWorkspaceCommand(null, defFromForm(form));
      this.applyWorkspaceMutation(rows);
    } catch (err) {
      await this.showError(`Could not add command: ${err}`);
    }
  }

  /** `Edit command…` — same editor, pre-filled from the row, same hint. */
  private async editWorkspaceCommand(name: string): Promise<void> {
    const row = this.wsCmds.get(name);
    if (!row) return;
    const form = await this.promptWorkspaceCommand(wsFormFromRow(row), "Edit command");
    if (!form) return;
    try {
      const rows = await this.api.saveWorkspaceCommand(row.name, defFromForm(form));
      this.applyWorkspaceMutation(rows);
    } catch (err) {
      await this.showError(`Could not edit command: ${err}`);
    }
  }

  /** `Delete command "<name>"` (confirm). A running command is
   *  stopped Rust-side. */
  private async deleteWorkspaceCommand(name: string): Promise<void> {
    const row = this.wsCmds.get(name);
    if (!row) return;
    const ok = await this.confirmDeleteCommand(name);
    if (!ok) return;
    try {
      this.wsCmds.delete(name);
      this.disposeWorkspacePanel(row);
      this.wsCmdsSig = "\u0000never-rendered";
      this.renderWorkspaceCmds();
      const rows = await this.api.deleteWorkspaceCommand(name);
      this.applyWorkspaceMutation(rows);
    } catch (err) {
      await this.showError(`Could not delete command: ${err}`);
    }
  }

  /** `Copy command` — the row's command line to the clipboard. */
  private copyWorkspaceCommand(row: WorkspaceCommandRow): void {
    try {
      void navigator.clipboard.writeText(row.command);
    } catch {
      /* clipboard unavailable (jsdom) — nothing to do */
    }
  }

  /** Adopt a store-mutation answer into the rows (Rust returns the rows). */
  private applyWorkspaceMutation(rows: ipc.WorkspaceCommandDto[]): void {
    const next = new Map(rows.map((dto) => [dto.name, wsRowFromDto(dto)]));
    // Dispose panels of any command that disappeared (deleted).
    for (const name of this.wsCmds.keys()) {
      if (!next.has(name)) {
        const gone = this.wsCmds.get(name);
        if (gone) this.disposeWorkspacePanel(gone);
      }
    }
    this.wsCmds.clear();
    for (const [name, row] of next) this.wsCmds.set(name, row);
    this.wsCmdsSig = "\u0000never-rendered";
    this.renderWorkspaceCmds();
  }

  /** `workspace://status` — update one command row in place. */
  applyWorkspaceStatus(p: ipc.WorkspaceStatusEvent): void {
    const row = this.wsCmds.get(p.name);
    if (!row) return;
    const wasStopping = row.stopping ?? false;
    row.stopping = p.stopping ?? false;
    if (wasStopping && !row.stopping && p.status === "stopped") {
      this.finishWorkspaceStop(row);
      return;
    }
    row.status = (p.status as RailStatus) ?? row.status;
    row.exitCode = p.exit_code ?? null;
    if (p.term_id !== null) row.termId = p.term_id;
    else if (row.status === "stopped" || row.status === "failed") row.termId = null;
    this.updateWorkspaceRow(row);
  }

  /** Right-click a workspace command row: open the reduced context menu. */
  private showWsCmdMenu(e: MouseEvent, name: string): void {
    e.preventDefault();
    this.hideWsCmdMenu();
    this.wsCmdMenuFor = name;
    this.wsCmdMenu.style.display = "block";
    const rect = this.wsCmdMenu.getBoundingClientRect();
    const x = Math.min(e.clientX, window.innerWidth - rect.width - 4);
    const y = Math.min(e.clientY, window.innerHeight - rect.height - 4);
    this.wsCmdMenu.style.left = `${Math.max(0, x)}px`;
    this.wsCmdMenu.style.top = `${Math.max(0, y)}px`;
  }

  private hideWsCmdMenu(): void {
    this.wsCmdMenu.style.display = "none";
    this.wsCmdMenuFor = null;
  }

  /** Render the COMMANDS rows (guarded by wsCmdsSig — most events change
   *  nothing a row shows). */
  private renderWorkspaceCmds(): void {
    // A command that came or went is an ACTIVE change too.
    this.renderActiveSection();
    const rows = [...this.wsCmds.values()];
    const count = rows.length;
    if (this.wsCmdCount.textContent !== String(count)) {
      this.wsCmdCount.textContent = String(count);
    }
    const sig = `${count}:${rows.map((r) => `${r.name}=${r.status}`).join(",")}:${this.wsCmds.size}`;
    if (sig === this.wsCmdsSig) return;
    this.wsCmdsSig = sig;
    this.wsCmdList.textContent = "";
    for (const row of rows) this.wsCmdList.appendChild(this.buildWorkspaceCmdRow(row));
  }

  /** One COMMANDS card: status pill, name, command text, start/stop/restart.
   *  Reuses the process-card anatomy; REDUCED context menu on right-click. */
  private buildWorkspaceCmdRow(row: WorkspaceCommandRow): HTMLElement {
    const el = document.createElement("div");
    el.className = "chappa-process-row";

    const info = document.createElement("div");
    info.className = "chappa-process-info";
    const title = document.createElement("div");
    title.className = "chappa-process-title";
    const nameEl = document.createElement("span");
    nameEl.className = "chappa-process-name";
    nameEl.textContent = row.name;
    nameEl.title = row.command;
    if (row.autoStart) {
      const auto = document.createElement("span");
      auto.className = "chappa-process-badge auto";
      auto.textContent = "AUTO";
      auto.title = "auto_start: runs at app launch";
      title.append(auto);
    }
    title.append(nameEl);
    const cmd = document.createElement("div");
    cmd.className = "chappa-process-cmd";
    cmd.textContent = row.command;
    info.append(title, cmd);

    const side = document.createElement("div");
    side.className = "chappa-process-side";
    const pill = document.createElement("span");
    pill.className = "chappa-status-pill";
    const actions = document.createElement("div");
    actions.className = "chappa-process-actions";
    const startBtn = this.processButton("▶", "Start", () => void this.startWorkspace(row.name));
    // While a stop is under way the same button is Force stop.
    const stopBtn = this.processButton("■", "Stop", () => void this.stopWorkspace(row.name, row.stopping === true));
    const restartBtn = this.processButton("⟳", "Restart", () => void this.restartWorkspace(row.name));
    actions.append(startBtn, stopBtn, restartBtn);
    side.append(pill, actions);
    el.append(info, side);
    el.addEventListener("click", (e) => {
      if ((e.target as Element).closest(".chappa-process-btn")) return;
      if (row.termId !== null && this.entries.has(row.termId)) this.activate(row.termId);
      else this.showRecordPane({ kind: "workspace-command", name: row.name });
    });
    el.addEventListener("contextmenu", (e) => this.showWsCmdMenu(e, row.name));

    row.el = el;
    row.pill = pill;
    row.startBtn = startBtn;
    row.stopBtn = stopBtn;
    row.restartBtn = restartBtn;
    this.updateWorkspaceRow(row);
    return el;
  }

  /** In-place status refresh for one command row. */
  private updateWorkspaceRow(row: WorkspaceCommandRow): void {
    // Every workspace-command change lands here; its dashboard card and its
    // ACTIVE row too (activeSig makes a no-change pass free).
    this.renderActiveSection();
    if (!row.el || !row.pill) return;
    const stopping = row.stopping === true;
    row.pill.textContent = stopping ? "Stopping…" : row.status;
    row.pill.className = `chappa-status-pill ${stopping ? "stopping" : row.status}`;
    const live = row.status === "starting" || row.status === "running";
    if (row.startBtn) row.startBtn.disabled = live;
    if (row.stopBtn) {
      row.stopBtn.disabled = !live;
      row.stopBtn.title = stopping ? "Force stop" : "Stop";
    }
    if (row.restartBtn) row.restartBtn.disabled = false;
    row.el.classList.toggle(
      "active",
      this.commandShown(row.termId, this.paneFor?.kind === "workspace-command" && this.paneFor.name === row.name),
    );
  }

  /** The state the S/A/P chords (and the trust gate's Run) target: the given
   *  project, else the EXPANDED one ("S/A/P chords target the
   *  expanded project"). */
  private chordState(projectId?: number): ProjectState | null {
    if (projectId !== undefined) return this.openProjects.get(projectId) ?? null;
    return this.expandedState();
  }

  /** `S` — start the auto-starting processes (and the trust gate's Run). */
  async startAuto(projectId?: number): Promise<void> {
    const state = this.chordState(projectId);
    if (!state) return;
    for (const row of state.processRows.values()) {
      if (row.autoStart) await this.startProcess(state.id, row.name);
    }
  }

  /** `A` — start every process. */
  async startAll(projectId?: number): Promise<void> {
    const state = this.chordState(projectId);
    if (!state) return;
    for (const name of state.processRows.keys()) await this.startProcess(state.id, name);
  }

  /** `P` — stop every process. */
  async stopAll(projectId?: number): Promise<void> {
    const state = this.chordState(projectId);
    if (!state) return;
    for (const row of state.processRows.values()) {
      if (row.status === "starting" || row.status === "running") {
        await this.stopProcess(state.id, row.name);
      }
    }
  }

  /** The frames-channel spawn a project-process panel uses: the webview side
   *  of `start_project_process` (the Rust side spawns the chappa.yml command and
   *  returns the registry id). */
  private spawnProcessChannel(
    projectId: number,
    name: string,
    onFrame: (buf: ArrayBuffer) => void,
  ): Promise<number> {
    const frames = ipc.makeProjectFramesChannel((data) => {
      onFrame(data instanceof ArrayBuffer ? data : Uint8Array.from(data).buffer);
    });
    return this.api.startProjectProcess(projectId, name, frames);
  }

  /** Register a started process's panel as a "process" rail entry (activat-
   *  able, LRU-tracked, but rendered in the project section, not the rail). */
  private registerProcessPanel(row: ProcessRow, termId: number): void {
    if (!row.panel || !row.host) return;
    this.seen.add(termId);
    row.termId = termId;
    row.status = "starting";
    this.entries.set(termId, {
      id: termId,
      panel: row.panel,
      host: row.host,
      name: row.name,
      status: "starting",
      exitCode: null,
      title: null,
      activity: false,
      bell: false,
      attention: null,
      kind: "process",
      process: { projectId: row.projectId, name: row.name },
    });
    this.lruAcquire(termId);
    this.activate(termId);
    this.processRowChanged(row);
  }

  /** Tear down a process's panel + host and unregister its entry. */
  private disposeProcessPanel(row: ProcessRow): void {
    if (row.termId !== null) {
      const wasActive = this.activeId === row.termId;
      // A run adopted after a backend restart has a pane of its own (not
      // the row's): it goes with the row's.
      const live = this.entries.get(row.termId);
      if (live && live.panel !== row.panel) {
        live.panel.dispose(false);
        live.host.remove();
      }
      this.entries.delete(row.termId);
      this.lru.release(row.termId);
      this.stats.forget(row.termId);
      this.attention.forget(row.termId);
      this.center.dropWaiting(row.termId);
      this.clipboardGate.forget(row.termId);
      if (wasActive) {
        this.activeId = null;
        this.showAfterClose();
      }
    }
    if (row.panel) {
      row.panel.dispose();
      row.panel = null;
    }
    if (row.host) {
      row.host.remove();
      row.host = null;
    }
    row.termId = null;
    // The badges described a terminal that no longer exists.
    row.bell = false;
    row.activity = false;
    this.updateProcessBadges(row);
  }

  /** Build the project section: header pill + TERMINALS subsection + one row
   *  per process.
   *
   *  The old guard also hid the section when `processRows.size === 0`. Now
   *  an open project ALWAYS shows its section: the TERMINALS
   *  subsection is the only way to add a project terminal, and a chappa.yml with
   *  no commands would otherwise leave it unreachable. */
  private renderProject(): void {
    const state = this.expandedState();
    if (!state) {
      this.projectSection.style.display = "none";
      this.renderProjectTerminals();
      this.renderProjectAgents();
      this.scratchpads.setProject(undefined);
      this.renderActiveSection();
      return;
    }
    this.projectSection.style.display = "block";
    this.renderProjectTerminals();
    this.renderProjectAgents();
    // The subsection re-fetches only when the expanded project
    // actually changes (this runs on every rail event).
    this.scratchpads.setProject(state.id);
    // The load-error line, and the mutation surfaces it disables.
    this.projectYmlErrorEl.textContent = !state.ymlError
      ? ""
      : state.folderUnavailable
        ? `Folder unavailable — its commands are shown read-only; starting and editing ` +
          `are refused until the folder is back:\n${state.ymlError}`
        : "";
    // A chappa.yml that does not load is the error block every surface
    // shows (what it means, the fix, the line, Open file).
    const problem = !state.folderUnavailable ? state.ymlProblem ?? null : null;
    this.projectYmlErrorEl.classList.toggle("has-problem", problem !== null);
    if (problem) {
      this.projectYmlErrorEl.appendChild(
        problemBlock(problem, { open: (p) => this.openProblemFile(p), stillRunning: state.processRows.size > 0 }),
      );
    }
    this.projectYmlErrorEl.style.display = state.ymlError ? "block" : "none";
    this.projectCmdList.textContent = "";
    // Favorites first within COMMANDS; a stable sort keeps the file
    // order inside each group.
    const rows = [...state.processRows.values()].sort(
      (a, b) => Number(b.favorite) - Number(a.favorite),
    );
    for (const row of rows) {
      this.projectCmdList.appendChild(this.buildProcessRow(row));
    }
    this.projectCmdAdd.disabled = state.ymlError !== null;
    this.projectCmdAdd.title = state.ymlError
      ? `editing disabled: ${state.ymlError}`
      : "Add a command to chappa.yml";
    this.refreshProjectHeader();
    // Open/expand runs through here without touching renderRail or
    // any process row — and opening a SECOND project is what turns the
    // owning-project tags on (they sign into activeSig).
    this.renderActiveSection();
  }

  // --- multi-project rail -----------------------------------------

  /**
   * Expand one OPEN project: it renders the full section, the previously
   * expanded one collapses to a summary row. Switching is expand/collapse
   * only, nothing stops — no lifecycle call anywhere on this path.
   *
   * The pane follows the project (see {@link followScope}): its remembered
   * pane, else its top running agent, else nothing. `follow: false` is for
   * a caller about to front a pane of this project itself (a jump from an
   * ACTIVE row, the dashboard, a notification), so nothing else is shown —
   * and activated, clearing its badges — on the way.
   */
  expandProject(id: number, opts: { follow?: boolean } = {}): void {
    const state = this.openProjects.get(id);
    if (!state || this.expandedProjectId === id) return;
    this.expandedProjectId = id;
    if (state.folderUnavailable) void this.recheckFolder(id);
    writeNavProject(id);
    // Badge-clearing rule (decided): the AGGREGATED summary badge
    // clears on expand — it means "something happened while collapsed", and
    // expanding is looking. Per-terminal / per-card badges persist until that
    // terminal is activated (the rule, untouched).
    state.bell = false;
    state.activity = false;
    // The stopped-command pane is project-scoped: don't keep fronting a
    // collapsed project's empty state.
    if (this.paneFor?.kind === "command" && this.paneFor.projectId !== id) this.hideRecordPane();
    this.syncSwitcherLabel();
    this.renderProject();
    this.renderProjectSummaries();
    // The workspace rail's exclusion of bound agents keys off the
    // EXPANDED project, and this is the one switch path that changes it
    // without any entry change (no close, no spawn) — re-render the rail so a
    // bound agent falls back to the workspace list (or back into its
    // project's AGENTS section) the moment the switch happens. The sig
    // guards make the re-derivation of the other subsections a no-op.
    this.renderRail();
    if (opts.follow !== false) this.followScope(id);
  }

  /**
   * Collapse the expanded project so the sidebar shows only the Workspace
   * block plus one summary row per open project — the overview. Nothing
   * stops: the project stays open and its summary row keeps updating in
   * place. Reached by clicking the ringed badge again (a pressed toggle);
   * clicking any badge or summary row expands again. Closing a project
   * still expands the most recently opened remaining one, so this is the
   * one path to the no-project view while projects are open. The pane
   * follows to the workspace's own (a project's pane is not left in front
   * while no project is named).
   */
  collapseProject(): void {
    if (this.expandedProjectId === null) return;
    this.expandedProjectId = null;
    writeNavProject(null);
    // A command's card is project-scoped; nothing is expanded now.
    if (this.paneFor?.kind === "command") this.hideRecordPane();
    this.syncSwitcherLabel();
    this.renderProject();
    this.renderProjectSummaries();
    // Bound agents fall back to the workspace list when no project is
    // expanded — the same re-derivation expandProject triggers.
    this.renderRail();
    this.followScope(null);
  }

  /**
   * The EXPLICIT "Close project": confirm when anything is running
   * (listing what will stop), then stop processes + dispose panels + close
   * the project's terminals — today's closeProject behaviour, now opt-in.
   * Nothing running skips the confirm.
   */
  async closeProjectFlow(id: number): Promise<void> {
    const state = this.openProjects.get(id);
    if (!state) return;
    // "Confirm when anything is running, listing what will stop" — that is
    // the running PROCESSES plus the project's live bound TERMINALS (they
    // close too, with no per-terminal confirm of their own).
    const running = [...state.processRows.values()]
      .filter((r) => r.status === "starting" || r.status === "running")
      .map((r) => r.name);
    for (const entry of this.entries.values()) {
      if (this.boundToProject(entry, id) && (entry.status === "starting" || entry.status === "running")) {
        running.push(this.entryLabel(entry));
      }
    }
    if (running.length > 0) {
      const ok = await this.ask(`closeProject:${id}`, () =>
        this.confirmProjectClose(this.projects.get(id)?.name ?? `project ${id}`, running),
      );
      if (ok !== true) return;
      // The project can have gone away while the modal was up.
      if (!this.openProjects.has(id)) return;
    }
    this.closeProjectState(id);
    // Keep the one-expanded invariant: closing the expanded project while
    // others stay open expands the most recently opened remaining one.
    if (this.expandedProjectId === null && this.openProjects.size > 0) {
      const remaining = [...this.openProjects.keys()];
      this.expandProject(remaining[remaining.length - 1]);
    }
  }

  /**
   * Forget a stored project (the switcher row's 🗑; the Rust `remove_project`
   * command predates this affordance). Confirm ALWAYS — even closed, removal
   * forgets chappa-side state (trust, favorites, notification levels); the
   * folder and its chappa.yml stay on disk. Rust stops any live processes and
   * drops the runtime; the frontend then closes the local project view like
   * an explicit close (no second confirm) and drops the switcher row.
   */
  async removeProjectFlow(id: number): Promise<void> {
    const name = this.projects.get(id)?.name ?? `project ${id}`;
    const running: string[] = [];
    const state = this.openProjects.get(id);
    if (state) {
      for (const r of state.processRows.values()) {
        if (r.status === "starting" || r.status === "running") running.push(r.name);
      }
      for (const entry of this.entries.values()) {
        if (this.boundToProject(entry, id) && (entry.status === "starting" || entry.status === "running")) {
          running.push(this.entryLabel(entry));
        }
      }
    }
    const ok = await this.ask(`removeProject:${id}`, () => this.confirmProjectRemove(name, running));
    if (ok !== true) return;
    try {
      await this.api.removeProject(id);
    } catch (err) {
      await this.showError(`Could not remove project: ${err}`);
      return;
    }
    if (this.openProjects.has(id)) this.closeProjectState(id);
    if (this.expandedProjectId === null && this.openProjects.size > 0) {
      const remaining = [...this.openProjects.keys()];
      this.expandProject(remaining[remaining.length - 1]);
    }
    this.projects.delete(id);
    this.renderProjectMenu();
  }

  /** Rebuild the collapsed-project summary rows (open order, minus the
   *  expanded one, minus the idle ones the setting folds away). Rebuilt
   *  whole on open/expand/close and when a project turns busy or idle;
   *  STATUS updates between rebuilds land in place via
   *  refreshProjectSummary. */
  private renderProjectSummaries(): void {
    const plan = this.projectRowsPlan();
    this.projectRowsSig = this.projectRowsSigOf(plan);
    // The row about to be rebuilt may hold the keyboard: put it back on the
    // same project's new row (or the filter box) afterwards.
    const focusedId = this.focusedSummaryId();
    this.projectRowsEl.textContent = "";
    const shown = new Set(plan.shown);
    for (const state of this.openProjects.values()) {
      if (state.id === this.expandedProjectId || !shown.has(state.id)) {
        state.summaryEl = null;
        state.summaryPill = null;
        state.summaryBellEl = null;
        state.summaryActivityEl = null;
        continue;
      }
      this.projectRowsEl.appendChild(this.buildSummaryRow(state));
    }
    // A focused box stays while the person is in it, even once the last
    // idle project turns busy, so it never vanishes under their typing.
    this.projectFilterWrap.hidden = !plan.filterBox && document.activeElement !== this.projectFilter;
    this.idleLine.hidden = !plan.idleLine;
    this.idleLine.textContent = idleLineLabel(plan.idleCount, this.showIdleProjects);
    this.idleLine.setAttribute("aria-expanded", String(this.showIdleProjects));
    if (focusedId !== null) {
      const again = this.summaryExpandButtons().find((b) => b.closest<HTMLElement>(".chappa-project-summary")?.dataset.projectId === String(focusedId));
      if (again) again.focus();
      else if (!this.projectFilterWrap.hidden) this.projectFilter.focus();
    }
    // Open/expand/close all pass through here: the bar's ring follows.
    this.renderProjectBar();
  }

  /** The collapsed open projects as the idle rule sees them. Active means
   *  something of the project is in the ACTIVE list (a running command, a
   *  terminal with news, an agent waiting), a terminal or agent of it is
   *  live, or a bell landed on its row while collapsed. */
  private projectRowsPlan(activeRows: ActiveRow[] = this.collectActiveRows()): ProjectRowsPlan {
    const busy = new Set<number>();
    for (const row of activeRows) if (row.projectId !== null) busy.add(row.projectId);
    const candidates: ProjectRowCandidate[] = [];
    for (const state of this.openProjects.values()) {
      if (state.id === this.expandedProjectId) continue;
      let active = busy.has(state.id) || state.bell;
      if (!active) {
        for (const entry of this.entries.values()) {
          if ((entry.status === "starting" || entry.status === "running") && this.boundToProject(entry, state.id)) {
            active = true;
            break;
          }
        }
      }
      candidates.push({ id: state.id, name: this.projectLabel(state.id), active });
    }
    return planProjectRows({
      candidates,
      hideIdle: this.settings.get().sidebarHideIdleProjects,
      showIdle: this.showIdleProjects,
      filter: this.projectFilter.value,
    });
  }

  private projectRowsSigOf(plan: ProjectRowsPlan): string {
    return [plan.shown.join(","), plan.idleCount, plan.idleLine, plan.filterBox].join("|");
  }

  /** Rebuild the rows only when a project turned busy or idle (or the
   *  setting changed): the ACTIVE pass calls this on every change, and a
   *  rebuild for nothing would cost a running row its hover. */
  private syncProjectRows(activeRows?: ActiveRow[]): void {
    const plan = this.projectRowsPlan(activeRows);
    if (this.projectRowsSigOf(plan) === this.projectRowsSig) return;
    this.renderProjectSummaries();
  }

  /** The listed rows' expand buttons, top to bottom. A folded row is not
   *  in the list at all, so keyboard movement never lands on one. */
  private summaryExpandButtons(): HTMLButtonElement[] {
    return [...this.projectRowsEl.querySelectorAll<HTMLButtonElement>(".chappa-project-summary-expand")];
  }

  /** The project whose row's expand button holds the keyboard, if any. */
  private focusedSummaryId(): number | null {
    const active = document.activeElement;
    if (!(active instanceof HTMLElement) || !this.projectRowsEl.contains(active)) return null;
    const id = active.closest<HTMLElement>(".chappa-project-summary")?.dataset.projectId;
    return id === undefined ? null : Number(id);
  }

  /** In the filter box: Enter opens the first listed match, Escape clears
   *  the text, Down arrow moves into the rows. */
  private onProjectFilterKey(e: KeyboardEvent): void {
    if (e.key === "Enter") {
      const first = this.summaryExpandButtons()[0];
      const id = first?.closest<HTMLElement>(".chappa-project-summary")?.dataset.projectId;
      if (id === undefined) return;
      e.preventDefault();
      this.projectFilter.value = "";
      this.expandProject(Number(id));
    } else if (e.key === "Escape") {
      if (this.projectFilter.value === "") return;
      e.preventDefault();
      e.stopPropagation();
      this.projectFilter.value = "";
      this.renderProjectSummaries();
    } else if (e.key === "ArrowDown") {
      const first = this.summaryExpandButtons()[0];
      if (!first) return;
      e.preventDefault();
      first.focus();
    }
  }

  /** Up and Down arrows move between the listed rows; Up from the first
   *  goes back to the filter box when it shows. */
  private onProjectRowsKey(e: KeyboardEvent): void {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const buttons = this.summaryExpandButtons();
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (at < 0) return;
    e.preventDefault();
    const next = e.key === "ArrowDown" ? at + 1 : at - 1;
    if (next >= 0 && next < buttons.length) buttons[next].focus();
    else if (next < 0 && !this.projectFilterWrap.hidden) this.projectFilter.focus();
  }

  /** One collapsed project's one-line summary row: name + running-count pill
   *  + aggregated bell/activity badge + ×.
   *
   *  The row is a DIV holding the expand button and the × as SIBLINGS — the
   *  renderProjectMenu rule ("nesting the ✎ inside the option button would be
   *  invalid HTML"). Both buttons are tabbable: Enter/Space on the expand
   *  button expands (its click bubbles to the row's delegated handler, the
   *  process-card pattern), on the × it closes. */
  private buildSummaryRow(state: ProjectState): HTMLElement {
    const row = document.createElement("div");
    row.className = "chappa-project-summary";
    row.dataset.projectId = String(state.id);
    const projectName = this.projects.get(state.id)?.name ?? `project ${state.id}`;
    row.title = projectName;
    // Right-click a collapsed summary row for the same project
    // context menu as the expanded header.
    row.addEventListener("contextmenu", (e) => this.showProjectCtxMenu(e, state.id));
    // preventDefault keeps the terminal textarea focused (the switcher's own
    // pattern); the click still expands.
    row.addEventListener("mousedown", (e) => e.preventDefault());
    // The WHOLE row is the expand target (padding and gaps included), with
    // only the × excluded — the buildProcessRow precedent.
    row.addEventListener("click", (e) => {
      if ((e.target as Element).closest(".chappa-project-summary-close")) return;
      this.expandProject(state.id);
    });

    const expand = document.createElement("button");
    expand.className = "chappa-project-summary-expand";
    expand.title = `Expand project "${projectName}"`;
    const name = document.createElement("span");
    name.className = "chappa-project-summary-name";
    name.textContent = projectName;
    const pill = document.createElement("span");
    pill.className = "chappa-project-pill";
    const activityEl = document.createElement("span");
    activityEl.className = "chappa-rail-activity";
    activityEl.title = "a hidden terminal produced output";
    const bellEl = document.createElement("span");
    bellEl.className = "chappa-rail-bell";
    bellEl.append(bellIcon());
    bellEl.title = "bell or notification while collapsed";
    expand.append(this.badgeFor(state.id), name, pill, activityEl, bellEl);
    const close = document.createElement("button");
    close.className = "chappa-rail-close chappa-project-summary-close";
    close.textContent = "×";
    close.title = `Close project "${projectName}" (stops its processes)`;
    close.addEventListener("mousedown", (e) => e.stopPropagation());
    close.addEventListener("click", (e) => {
      e.stopPropagation();
      void this.closeProjectFlow(state.id);
    });
    row.append(expand, close);

    state.summaryEl = row;
    state.summaryPill = pill;
    state.summaryBellEl = bellEl;
    state.summaryActivityEl = activityEl;
    this.refreshProjectSummary(state.id);
    return row;
  }

  /** In-place refresh of one collapsed project's summary row (running count
   *  + aggregated badges). No-op while the project is expanded (no row). */
  private refreshProjectSummary(projectId: number): void {
    const state = this.openProjects.get(projectId);
    if (!state || !state.summaryEl) return;
    const { running, total } = this.runningCount(state);
    state.summaryPill!.textContent = `${running}/${total}`;
    state.summaryPill!.classList.toggle("running", running > 0);
    state.summaryBellEl!.style.display = state.bell ? "inline" : "none";
    state.summaryActivityEl!.style.display = state.activity ? "inline-block" : "none";
  }

  /** Aggregate one badge-worthy event onto its project's summary row. Only
   *  COLLAPSED projects aggregate — the expanded one shows its per-row
   *  badges instead. */
  private aggregateBadge(projectId: number, kind: "bell" | "activity"): void {
    if (projectId === this.expandedProjectId) return;
    const state = this.openProjects.get(projectId);
    if (!state) return;
    if (kind === "bell") state.bell = true;
    else state.activity = true;
    this.refreshProjectSummary(projectId);
    // A bell on an idle project's folded row is attention: the row shows.
    if (kind === "bell") this.syncProjectRows();
  }

  // --- the source views -------------------------------------------
  //
  // Pages in the stack beside the dashboard, one page at a time: opening a
  // view steps back whatever was on screen (Back restores it), and opening
  // the dashboard or a row hides the view. Their data is the sources'
  // cached payloads (`viewsData`) and, for Needs you, the attention the
  // ACTIVE section derives, read from the same render hooks.

  /** The views with live data, in rail order: Needs you unless switched
   *  off, the others while a trusted source serves them. Links between
   *  views (a Needs you row, a PR chip) only lead into these. */
  private railViews(): RailView[] {
    const listing = this.viewsData.current;
    const served = new Set(visibleViews(listing));
    return RAIL_VIEWS.filter(
      (v) => BUILT_VIEWS.includes(v) && (v === "attention" ? !listing.hiddenViews.includes(v) : served.has(v)),
    );
  }

  /** The views the activity bar lists: every built view not switched off
   *  in Settings, served or not (an unserved one says how to add a source),
   *  so the bar keeps its shape as sources come and go; then the pages no
   *  source feeds, always. */
  private tabViews(): PageView[] {
    const hidden = new Set(this.viewsData.current.hiddenViews);
    return [...RAIL_VIEWS.filter((v) => BUILT_VIEWS.includes(v) && !hidden.has(v)), ...NAV_PAGE_TABS];
  }

  /** The tab on screen: the open view's, else Projects. */
  private currentTab(): NavTab {
    return this.openViewName ?? "projects";
  }

  /** Repaint the activity bar behind its signature (Needs you with its
   *  badge, PRs with the PRs that need the user, Environment with its alert
   *  dot), show the project sidebar only under the Projects tab, and, while
   *  any source awaits the trust answer, the hint that opens Settings ▸
   *  Sources. A source that is merely down adds nothing: its kept data
   *  still shows. */
  private renderRailViews(): void {
    const tabs = this.tabViews();
    const served = new Set(this.railViews());
    const count = this.needsYouModel?.count ?? 0;
    const prsCount = tabs.includes("prs") ? prsNeedingYou(this.currentPrsModel()).yes.length : 0;
    const envLevel = tabs.includes("environment") ? this.currentEnvironmentModel().alertLevel : null;
    const from = (view: RailView): string => {
      const labels = servedBy(this.viewsData.current, view).map((s) => s.label);
      return labels.length > 0 ? `${VIEW_LABELS[view]} from ${labels.join(", ")}` : `${VIEW_LABELS[view]}: no source serves it yet`;
    };
    const view = (v: RailView, extra: Partial<NavTabState>): NavTabState => ({
      visible: tabs.includes(v),
      idle: v !== "attention" && !served.has(v),
      title: from(v),
      ...extra,
    });
    this.activityBar.update(this.currentTab(), {
      work: view("work", {}),
      attention: view("attention", { count, title: count > 0 ? `${count} waiting on you` : "Nothing needs you" }),
      prs: view("prs", { count: prsCount, ...(prsCount > 0 ? { title: `${from("prs")}: ${prsCount} need you` } : {}) }),
      environment: view("environment", {
        dot: envLevel,
        ...(envLevel ? { title: `${from("environment")}: ${envLevel === "bad" ? "something is broken" : "a warning"}` } : {}),
      }),
      automation: this.automationTabState(),
      projects: { visible: true, title: "Projects: commands, terminals, agents and scratchpads" },
    });
    this.rail.hidden = this.openViewName !== null;
    const review = this.viewsData.current.sources.filter((s) => s.status === "needs_review").length;
    this.reviewHint.hidden = review === 0;
    this.reviewHint.textContent = review === 1 ? "1 source to review" : `${review} sources to review`;
  }

  /** An activity bar tab (a click, Enter, or its Ctrl+Shift+digit / Cmd+digit). */
  selectTab(tab: NavTab): void {
    if (tab === "projects") this.showProjectsTab();
    else if (this.tabViews().includes(tab)) this.openSourceView(tab);
  }

  /** The Projects tab: the view on screen keeps its place for its own tab,
   *  and the project sidebar comes back with what was on screen when it
   *  was left (a terminal, a card, or nothing). */
  showProjectsTab(): void {
    if (!this.hideSourceView()) return;
    this.returnTo(this.projectsPlace);
  }

  /** The sources a view's selector offers: every trusted source serving
   *  it (for Needs you, serving anything Needs you reads) that has rows in
   *  it now; a source with nothing to show is no choice. Environment lists
   *  every stack: each is its own environment even while it reports
   *  nothing. */
  private pickerOptions(view: RailView): PickerOption[] {
    const listing = this.viewsData.current;
    const names = view === "attention" ? ["work", "prs", "attention"].filter((v) => !this.viewsData.hidden(v)) : [view];
    const withRows = view === "environment" ? null : this.sourcesWithRows(view);
    // A source that adds to a stack shown here is part of that stack, not a
    // stack of its own; a stack is named by its answer's title.
    const joins = view === "environment" ? this.environmentJoins() : null;
    const seen = new Set<string>();
    const out: PickerOption[] = [];
    for (const s of listing.sources) {
      if (!s.trusted || seen.has(s.id) || !s.views.some((v) => names.includes(v.name))) continue;
      if (withRows && !withRows.has(s.id)) continue;
      if (joins?.into.has(s.id)) continue;
      seen.add(s.id);
      out.push({ id: s.id, label: joins?.title.get(s.id) ?? s.label });
    }
    return out;
  }

  /** Which Environment answers join another source's stack. */
  private environmentJoins(): EnvJoins {
    return environmentJoins(this.viewsData.payloadsFor("environment"), this.viewsData.current.sources);
  }

  /** The sources that put at least one row into a view: Work's merged rows
   *  (an overlay source counts on the rows it adds to), the PRs' origins,
   *  Needs you's rows and the actions on them. */
  private sourcesWithRows(view: RailView): Set<string> {
    const out = new Set<string>();
    if (view === "work") {
      for (const r of this.currentWorkJoins().all) for (const c of r.contributions) out.add(c.sourceId);
    } else if (view === "prs") {
      for (const r of this.currentPrRows()) for (const o of r.origins) out.add(o.sourceId);
    } else if (view === "attention") {
      for (const s of this.needsYouModel?.sections ?? []) {
        for (const r of s.rows) {
          if (r.sourceId) out.add(r.sourceId);
          for (const t of r.actions) out.add(t.sourceId);
        }
      }
    }
    return out;
  }

  /** The source a view is narrowed to: the remembered pick while it is
   *  still offered, else every source (Environment: the first stack). */
  private viewPick(view: RailView): string | null {
    return resolvePick(this.pickerOptions(view), readViewSource(view), view !== "environment");
  }

  /** The selector above a view's page, built with the page. */
  private paintPicker(view: RailView): void {
    const picker = this.pickers.get(view);
    picker?.update(this.pickerOptions(view), this.viewPick(view), view !== "environment");
  }

  /** A pick in a view's selector: remembered, and the page repaints. */
  private pickSource(view: RailView, id: string): void {
    writeViewSource(view, id === ALL_SOURCES && view !== "environment" ? null : id);
    this.renderSourceViews();
  }

  /**
   * Front a source view. Each tab keeps its own place: a view left for
   * another tab comes back as it was (its drilled-in pages, and the view it
   * was drilled into from), unless what that place shows is gone. Leaving
   * the Projects tab remembers what it showed (the record of where its
   * sidebar's content was), which is what a view's arrow returns to.
   * `drill`: opened from a row of the view on screen, so Back returns to
   * that view. `prev`: where Back returns, when the caller knows (a step
   * back through a chain of views).
   */
  openSourceView(view: PageView, opts: { drill?: boolean; prev?: PagePrev } = {}): void {
    if (!isBuiltView(view) || this.openViewName === view) return;
    const from: PagePrev = this.openViewName !== null ? { view: this.openViewName, prev: this.viewPrev } : null;
    if (this.openViewName !== null) {
      this.hideSourceView();
    } else if (this.dashboard?.active) {
      this.projectsPlace = this.dashboardPrev;
      this.hideDashboard();
    } else {
      this.projectsPlace = this.paneFor !== null ? { pane: this.paneFor } : this.activeId !== null ? { termId: this.activeId } : null;
    }
    const kept = this.viewPlaces.get(view);
    this.viewPlaces.delete(view);
    const prev: PagePrev =
      opts.prev !== undefined
        ? opts.prev
        : opts.drill
          ? (from ?? this.projectsPlace)
          : kept && "view" in kept
            ? kept
            : this.projectsPlace;
    const page = isNavPageTab(view) ? this.ensureAutomationView() : this.ensureSourceView(view);
    this.stepBackForPage();
    this.viewPrev = prev;
    this.openViewName = view;
    page.setBackTo(this.backToText(prev));
    page.setActive(true);
    writeNavTab(view);
    this.renderSourceViews();
    // After the repaint, so the kept pages have seen the latest answers.
    const listed = new Set(this.viewsData.current.sources.filter((s) => s.trusted).map((s) => s.id));
    page.dropStale((id) => listed.has(id));
    // Clears the rows' active markers and the strip.
    this.renderRail();
    this.renderRailViews();
  }

  /** Back (or Escape) at a view's top: the view it was drilled into from,
   *  else the Projects tab with what the view covered. The view's place is
   *  spent: its tab opens at the top next time. */
  closeSourceView(): void {
    const view = this.openViewName;
    if (view === null) return;
    let prev = this.viewPrev;
    while (prev && "view" in prev && !this.tabViews().includes(prev.view)) prev = prev.prev;
    if (prev && "view" in prev) {
      this.openSourceView(prev.view, { prev: prev.prev });
    } else {
      this.hideSourceView();
      this.returnTo(prev);
    }
    this.viewPlaces.delete(view);
  }

  /** Take the open view off screen, keeping its place for its tab. Answers
   *  whether one was showing. */
  private hideSourceView(): boolean {
    const view = this.openViewName;
    if (view === null) return false;
    this.sourcePage(view)?.setActive(false);
    this.viewPlaces.set(view, this.viewPrev);
    this.openViewName = null;
    this.viewPrev = null;
    writeNavTab("projects");
    this.renderRailViews();
    return true;
  }

  /** Forget where a view was left (it was switched off): its top next time. */
  private resetViewPlace(view: PageView): void {
    this.viewPlaces.delete(view);
    this.sourcePage(view)?.resetPlace();
  }

  /** Every panel and the record card step back for a page (the dashboard
   *  or a view). */
  private stepBackForPage(): void {
    this.hideRecordPane();
    this.activeId = null;
    for (const entry of this.entries.values()) {
      entry.panel.setActive(false);
      entry.host.classList.remove("active");
    }
    this.syncCommandSelection();
  }

  /** The open source view, when the focus is in it (on its page or a page
   *  drilled into from it). */
  private focusedSourcePage(): PrsView | NeedsYouView | WorkView | EnvironmentView | AutomationView | null {
    if (this.openViewName === null) return null;
    const page = this.sourcePage(this.openViewName);
    const focus = document.activeElement;
    return page && focus instanceof Node && page.host.contains(focus) ? page : null;
  }

  /** A source page's Refresh: poll now the views feeding it (a view
   *  switched off feeds nothing), of the source it is narrowed to.
   *  Environment draws on every stack's answers, so it asks them all.
   *  Rust skips what is polling already or just was, silently: the button
   *  keeps spinning for a poll in flight and otherwise nothing happens.
   *  Answers whether a poll runs. */
  private async refreshSourcePage(view: RailView): Promise<boolean> {
    const feeds = PAGE_FEEDS[view].filter((v) => v === view || !this.viewsData.hidden(v));
    const pick = view === "environment" ? null : this.viewPick(view);
    try {
      const report = await ipc.refreshSourceViews([...feeds], isAll(pick) ? null : pick);
      return refreshStarted(report);
    } catch (e) {
      this.showToast(`Could not refresh: ${e instanceof Error ? e.message : String(e)}`, "error");
      return false;
    }
  }

  private sourcePage(view: PageView): PrsView | NeedsYouView | WorkView | EnvironmentView | AutomationView | null {
    if (view === "automation") return this.automationView;
    if (view === "work") return this.workView;
    if (view === "prs") return this.prsView;
    if (view === "attention") return this.needsYouView;
    if (view === "environment") return this.environmentView;
    return null;
  }

  /** Build a view's page on first open and mount it in the stack. */
  private ensureSourceView(view: RailView): PrsView | NeedsYouView | WorkView | EnvironmentView {
    const deps: SourceViewDeps = {
      ...this.sourceActionsApi,
      // A file a source names (a secret-scan finding) opens like a
      // ctrl+clicked path: checked on disk first, a failure as a toast.
      openFile: (path, line) => void this.openPathToast(line === undefined ? { path } : { path, line }),
      onClose: () => this.closeSourceView(),
      openSourcesSettings: () => this.openSettings("sources"),
      say: (text, kind) => this.showToast(text, kind === "error" ? "error" : "info"),
      now: this.now,
      refresh: () => this.refreshSourcePage(view),
    };
    // Every page carries the selector its sources fill (hidden with one).
    const mount = (page: PrsView | NeedsYouView | WorkView | EnvironmentView): void => {
      const picker = new SourcePicker(view === "environment" ? "Stack" : "Source", (id) => this.pickSource(view, id));
      page.pickerSlot.appendChild(picker.el);
      this.pickers.set(view, picker);
      this.stack.appendChild(page.host);
    };
    if (view === "work") {
      if (!this.workView) {
        this.workView = new WorkView({
          ...deps,
          openView: (target, key) => this.openViewAt(target, key),
          startFromText: () => void this.startWorkFromText(),
          itemProject: {
            state: (key) => this.workItemProjects.state(key),
            run: (key) => void this.ask("workItemProject", () => this.workItemProjectFlow(key)),
          },
          automation: this.automationRowLinks(),
        });
        mount(this.workView);
      }
      return this.workView;
    }
    if (view === "prs") {
      if (!this.prsView) {
        this.prsView = new PrsView({
          ...deps,
          openView: (target, key) => this.openViewAt(target, key),
          openPullRequest: (url) => this.openPullRequest(url, "PRs"),
          readsPullRequest: (url) => onForgeHost(url, this.forgeHostNames),
          automation: this.automationRowLinks(),
        });
        this.refreshForgeHosts();
        mount(this.prsView);
      }
      return this.prsView;
    }
    if (view === "environment") {
      if (!this.environmentView) {
        this.environmentView = new EnvironmentView({
          ...deps,
          jobs: {
            api: this.stackJobsApi,
            projectOf: (id) => {
              const origin = this.sources.byId(id)?.origin;
              return origin?.kind === "launched" ? origin.project_id : null;
            },
          },
          fixes: {
            command: (sourceId, name) => {
              const row = this.fixCommandRow(sourceId, name);
              return row && row.status !== "starting" && row.status !== "running" ? { command: row.command } : null;
            },
            runCommand: (sourceId, name) => this.runFixCommand(sourceId, name),
            engine: { state: () => ipc.containedEngineState(), start: () => ipc.startPodmanMachine() },
          },
        });
        mount(this.environmentView);
      }
      return this.environmentView;
    }
    if (!this.needsYouView) {
      this.needsYouView = new NeedsYouView({
        ...deps,
        selectTerminal: (key) => this.selectAttentionRow(key),
        openView: (target, key, sourceId) => this.openViewAt(target, key, sourceId),
        openBrokerAsk: (id) => void this.brokerAsks.open(id),
      });
      mount(this.needsYouView);
      // The gates walk with the keyboard: Down / j and Up / k from one to
      // the next, Enter opening the run.
      const host = this.needsYouView.host;
      bindListKeys(host, {
        entries: () => [...host.querySelectorAll<HTMLElement>('.chappa-needs-row[data-kind="gate"] .chappa-sv-title')],
        fromHost: true,
      });
    }
    return this.needsYouView;
  }

  /** The command an alert's fix names, of the project the stack source is
   *  launched from (the workspace file's when it belongs to no project):
   *  the row its ▶ starts. Attached sources have no commands here. */
  private fixCommandRow(sourceId: string, name: string): { command: string; status: RailStatus } | undefined {
    const origin = this.sources.byId(sourceId)?.origin;
    if (origin?.kind !== "launched") return undefined;
    const projectId: number | null = origin.project_id;
    return projectId === null ? this.wsCmds.get(name) : this.rowFor(projectId, name);
  }

  /** An alert's command fix: a confirm that shows the command exactly as
   *  its row does, then the row's own start (which asks for trust when the
   *  project's content is not trusted, as the ▶ does). */
  private async runFixCommand(sourceId: string, name: string): Promise<void> {
    const row = this.fixCommandRow(sourceId, name);
    if (!row) {
      this.showToast(`The command ${name} is not here any more.`, "error");
      return;
    }
    if (!(await confirmDialog(`Run ${name}?\n\n${row.command}`, { okLabel: "Run" }))) return;
    const origin = this.sources.byId(sourceId)?.origin;
    if (origin?.kind !== "launched") return;
    const projectId: number | null = origin.project_id;
    if (projectId === null) await this.startWorkspace(name);
    else await this.startProcess(projectId, name);
  }

  /** A link from one view into another (a Needs you row, a Work item's PR
   *  chip): drill into the view (its arrow comes back) and bring the item
   *  into view; on Environment the row's source picks between stacks
   *  sharing a component id. False when the view is not in the rail. */
  private openViewAt(target: string, key: string, sourceId?: string | null): boolean {
    if (target === "automation") return this.openAutomationRun(key);
    const v = target as RailView;
    if (!BUILT_VIEWS.includes(v) || !this.railViews().includes(v)) return false;
    // The item may sit outside the source the view is narrowed to: Work and
    // PRs widen to every source, Environment turns to the stack that has it.
    if (v === "work" || v === "prs") {
      if (!isAll(this.viewPick(v))) writeViewSource(v, null);
    } else if (v === "environment") {
      const stack = sourceId ?? this.currentEnvironmentModel().blocks.find((b) => b.groups.some((g) => g.rows.some((r) => r.id === key)))?.sourceId;
      if (stack && this.pickerOptions(v).some((o) => o.id === stack)) writeViewSource(v, stack);
    }
    this.openSourceView(v, { drill: true });
    // Already on screen: repaint under the pick made above.
    this.renderSourceViews();
    if (v === "work" && this.workView && !this.workView.focus(key)) this.showToast(`${key} is not in the Work list.`, "error");
    if (v === "prs" && this.prsView) {
      if (!this.prsView.focus(key)) this.showToast(`${key} is not in the PRs list.`, "error");
    }
    if (v === "environment") this.environmentView?.focus(key, sourceId ?? undefined);
    return true;
  }

  /** A source payload was re-read (or, with null, the listing moved):
   *  notifications first, then every surface that shows source data. */
  private onSourceData(change: { sourceId: string; view: DataView } | null): void {
    if (change === null || change.view === "prs") this.prsModel = null;
    if (change === null || change.view === "prs" || change.view === "work") this.workJoinModel = null;
    if (change === null || change.view === "environment") {
      this.environmentModel = null;
      this.environmentPickModel = null;
    }
    if (change) {
      this.noteSourceNews(change.sourceId, change.view);
    } else {
      const ids = new Set(this.viewsData.current.sources.map((s) => s.id));
      for (const id of this.baselineSources) if (!ids.has(id)) this.baselines.forget(id);
      this.baselineSources = ids;
      // A stack that left takes its drift entry with it.
      this.center.drop((e) => {
        const key = e.key ?? "";
        return key.startsWith(DRIFT_KEY) && !ids.has(key.slice(DRIFT_KEY.length));
      });
    }
    // A view switched off in Settings closes back to what it covered and
    // forgets its place (one that merely lost its sources stays, saying so).
    if (this.openViewName !== null && !this.tabViews().includes(this.openViewName)) this.closeSourceView();
    for (const v of [...this.viewPlaces.keys()]) if (!this.tabViews().includes(v)) this.resetViewPlace(v);
    this.renderSourceViews();
  }

  /** The merged PRs model, rebuilt only after a PRs payload moved. */
  private currentPrsModel(): PrsModel {
    this.prsModel ??= buildPrsModel(this.viewsData.payloadsFor("prs"), this.viewsData.needsUpdate());
    return this.prsModel;
  }

  /** Every PR row the PRs view holds, once each (a review sits in two tabs). */
  private currentPrRows(): PrRow[] {
    const prs = this.currentPrsModel();
    const seen = new Set<string>();
    return [...prs.mine, ...prs.reviewing, ...prs.all].flatMap((g) => g.rows).filter((r) => !seen.has(r.id) && !!seen.add(r.id));
  }

  /** The Work rows merged across sources with the PRs joined to them,
   *  rebuilt only after a Work or PRs payload (or the listing) moved. */
  private currentWorkJoins(): WorkModel {
    const sources = this.viewsData.current.sources;
    this.workJoinModel ??= buildWorkModel(this.viewsData.payloadsFor("work"), {
      needsUpdate: this.viewsData.needsUpdate(),
      filter: { assignedOnly: false, text: "" },
      sources,
      prRows: this.currentPrRows(),
      keyMatch: keyMatchOf(sources),
    });
    return this.workJoinModel;
  }

  /** The Environment model, rebuilt only after an environment payload moved. */
  private currentEnvironmentModel(): EnvironmentModel {
    this.environmentModel ??= buildEnvironmentModel(this.viewsData.payloadsFor("environment"), this.viewsData.needsUpdate(), this.viewsData.current.sources);
    return this.environmentModel;
  }

  /** The Environment model of the picked stack (the full model when
   *  nothing narrower is picked). */
  private pickedEnvironmentModel(): EnvironmentModel {
    const pick = this.viewPick("environment");
    if (isAll(pick) || this.pickerOptions("environment").length < 2) return this.currentEnvironmentModel();
    if (this.environmentPickModel?.pick !== pick) {
      // The picked stack's answer and the answers that add to it.
      const payloads = environmentPayloadsFor(this.viewsData.payloadsFor("environment"), pick, this.environmentJoins());
      this.environmentPickModel = { pick: pick!, model: buildEnvironmentModel(payloads, this.viewsData.needsUpdate(), this.viewsData.current.sources) };
    }
    return this.environmentPickModel.model;
  }

  /** Repaint the open view and the Needs you badge. */
  private renderSourceViews(): void {
    this.renderNeedsYou();
    if (this.openViewName !== null && !isNavPageTab(this.openViewName)) this.paintPicker(this.openViewName);
    if (this.workView?.active) {
      const data = this.viewsData;
      // PR chips open in the PRs view only while it is in the rail and lists them.
      const prs = this.railViews().includes("prs") ? this.currentPrsModel() : null;
      const loadedPrs = new Set(prs ? [...prs.mine, ...prs.reviewing, ...prs.all].flatMap((g) => g.rows.map((r) => r.id)) : []);
      this.workView.update({
        payloads: filterPayloads(data.payloadsFor("work"), this.viewPick("work")),
        needsUpdate: data.needsUpdate(),
        loadedPrs,
        servedBy: servedBy(data.current, "work").map((s) => s.label),
        unserved: unservedText(data.current, "work", "work items"),
        versions: data.versions(),
        sources: data.current.sources,
        prRows: prs ? this.currentPrRows() : [],
        dataSafety: this.dataSafety.blocks,
      });
    }
    if (this.environmentView?.active) {
      this.environmentView.update({
        model: this.pickedEnvironmentModel(),
        servedBy: servedBy(this.viewsData.current, "environment").map((s) => s.label),
        unserved: unservedText(this.viewsData.current, "environment", "an environment"),
        versions: this.viewsData.versions(),
        sources: this.viewsData.current.sources,
      });
    }
    if (this.prsView?.active) {
      // Item-key chips open Work only while it is in the rail.
      const work = this.railViews().includes("work") ? this.currentWorkJoins() : null;
      const pick = this.viewPick("prs");
      const shown = filterPayloads(this.viewsData.payloadsFor("prs"), pick);
      this.prsView.update({
        model: isAll(pick) ? this.currentPrsModel() : buildPrsModel(shown, this.viewsData.needsUpdate()),
        shown,
        servedBy: servedBy(this.viewsData.current, "prs").map((s) => s.label),
        unserved: unservedText(this.viewsData.current, "prs", "pull requests"),
        versions: this.viewsData.versions(),
        workItems: work?.joins.byPr,
        sources: this.viewsData.current.sources,
      });
    }
  }

  /** Rebuild Needs you (cheap: the PRs model is cached) and repaint its
   *  badge, and the page while it shows. A view switched off in Settings
   *  feeds nothing into it. */
  private renderNeedsYou(): void {
    const data = this.viewsData;
    const model = buildNeedsYou({
      terminals: this.terminalAttention(),
      work: data.hidden("work") ? [] : data.payloadsFor("work"),
      prs: data.hidden("prs") ? null : this.currentPrsModel(),
      attention: data.payloadsFor("attention"),
      needsUpdate: data.needsUpdate(),
      agentSettings: [...this.agentSettings.values()],
      brokerAsks: this.brokerAsks?.pending ?? [],
      fileProblems: this.fileProblemRows(),
      pushReviews: this.pushReviewRows(),
      toolProposals: this.toolProposalRows(),
      automationApprovals: this.automationApprovalRows(),
      agentFiles: this.agentFilesRows(),
      postureWarnings: this.postureWarningRows(),
      projectEnvironments: this.environmentRows(),
      notices: this.activeNotices(),
      openSettings: (page) => this.openSettings(page),
      automationGates: gateSections(loadedRuns(this.automationLoad), this.now()),
      automationMissed: this.automationMissedSection(),
    });
    this.needsYouModel = model;
    this.renderRailViews();
    if (!this.needsYouView?.active) return;
    // The badge counts every source; the page shows the picked one (with no
    // terminals or app-level rows, which belong to no source).
    const pick = this.viewPick("attention");
    const pickedPrs = data.hidden("prs") ? [] : filterPayloads(data.payloadsFor("prs"), pick);
    const shown = isAll(pick)
      ? model
      : buildNeedsYou({
          terminals: [],
          terminalsSection: false,
          work: data.hidden("work") ? [] : filterPayloads(data.payloadsFor("work"), pick),
          prs: pickedPrs.length ? buildPrsModel(pickedPrs, data.needsUpdate()) : null,
          attention: filterPayloads(data.payloadsFor("attention"), pick),
          needsUpdate: data.needsUpdate().filter((n) => n.sourceId === pick),
          notices: this.activeNotices().filter((n) => n.sourceId === pick),
          openSettings: (page) => this.openSettings(page),
          automationGates: gateSections(loadedRuns(this.automationLoad).filter((r) => r.item.sourceId === pick), this.now()),
        });
    this.needsYouView.update({ model: shown, versions: data.versions() });
  }

  /** The ACTIVE rows that want the user, as Needs you lists them: the rail's
   *  own attention (waiting / blocked above a bell), never re-derived. */
  private terminalAttention(): TerminalAttention[] {
    const out: TerminalAttention[] = [];
    for (const row of this.collectActiveRows()) {
      if (row.attention === null) continue;
      const entry = row.termId !== null ? this.entries.get(row.termId) : undefined;
      out.push({
        key: activeRowKey(row),
        name: row.name,
        project: row.projectId !== null ? this.projectLabel(row.projectId) : null,
        attention: row.attention,
        programStatus: entry?.programStatus ?? null,
      });
    }
    return out;
  }

  /** A Needs you terminal row's click: the ACTIVE row's own activation. */
  private selectAttentionRow(key: string): void {
    const row = this.collectActiveRows().find((r) => activeRowKey(r) === key);
    if (row) {
      this.activateActiveRow(row);
      return;
    }
    // A row raised for another reason (an agent next to blocked data) may
    // not be among the attention rows: go to its terminal directly.
    const termId = /^term:(\d+)$/.exec(key)?.[1];
    if (termId !== undefined && this.entries.has(Number(termId))) this.activate(Number(termId));
  }

  /**
   * One (source, view) payload was re-read: turn what is new in it into
   * notifications, through the same center, banner and OS-toast routing as
   * a terminal's. The baseline moves whether or not anything is shown, so a
   * view switched back on does not replay what came in while it was off.
   * Terminal attention is not handled here: it notifies on its own path.
   */
  private noteSourceNews(sourceId: string, view: DataView): void {
    const p = this.viewsData.payload(sourceId, view);
    if (!p) return;
    const result = pollResult(view, p, view === "prs" ? buildPrsModel([p]) : undefined);
    if (view === "environment" && result.ok) this.noteDrift(sourceId, p.sourceLabel, environmentDrift(p));
    const news = this.baselines.update(
      sourceId,
      view,
      result,
      (id) => view === "prs" && this.baselines.seenElsewhere("prs", id, sourceId),
    );
    if (news.length === 0 || this.viewsData.hidden("attention") || this.viewsData.hidden(view)) return;
    // Environment news opens (and is "being looked at" in) its own view.
    const opens: RailView = view === "environment" ? "environment" : "attention";
    for (const n of news) {
      const d = decide("notify", "all", this.openViewName === opens, this.windowFocused, n.body);
      if (!d.badge && !d.osNotify) continue;
      const recorded = this.center.record({
        termId: 0,
        projectId: null,
        processName: p.sourceLabel,
        kind: "notify",
        title: n.title,
        body: n.body,
        view: opens,
      });
      if (d.osNotify) {
        if (this.windowFocused) this.banners.show(recorded);
        else void this.api.osNotify(n.title, n.body);
      }
    }
  }

  /**
   * A broker call started waiting for the person: a notification that says
   * what (the sentence, the service, the exact call), through the same
   * center, banner and OS-notification routing as the rest. It never opens
   * the approval window: that waits for a click on the notification or the
   * waiting list.
   */
  private noteBrokerAsk(ask: ipc.BrokerPendingDto): void {
    const title = `Waiting for your approval: ${ask.say}`;
    const body = `${ask.service}: ${exactText(ask.exact)}`;
    const recorded = this.center.record({
      termId: 0,
      projectId: null,
      processName: ask.actor.label,
      kind: "notify",
      title,
      body,
      brokerAsk: ask.id,
    });
    if (this.windowFocused) this.banners.show(recorded);
    else void this.api.osNotify(title, body);
  }

  /** A stack's drift as ONE standing center entry: added when a component
   *  first runs older commits than its branch, rewritten (and unread again)
   *  when what drifted changes, and gone once nothing has drifted — rebuilt,
   *  or kept as built. A poll that failed changes nothing (the caller skips
   *  it). Center only: a warning is never a toast. */
  private noteDrift(sourceId: string, sourceLabel: string, lines: string[]): void {
    const shown = lines.length > 0 && !this.viewsData.hidden("environment");
    this.center.standing(
      `${DRIFT_KEY}${sourceId}`,
      shown
        ? {
            termId: 0,
            projectId: null,
            processName: sourceLabel,
            kind: "notify",
            title: "The stack runs older commits than its branches",
            body: lines.join("; "),
            view: "environment",
          }
        : null,
    );
  }

  // --- ACTIVE section ---------------------------------------------
  //
  // READS existing state only: process rows, rail entries and
  // their badges. No event handling of its own, no parallel store —
  // attention IS the badge, and it clears exactly when the badge clears
  // (activation). Re-derived from the render passes that already run: the
  // tails of renderRail, processRowChanged, markProcessCard, renderProject
  // and closeProjectState all call renderActiveSection(), and the activeSig
  // guard makes the no-visible-change case free.

  /**
   * The current ACTIVE rows, across ALL open projects, in a stable order —
   * open projects in open order (each project's running commands in
   * chappa.yml order), then the running workspace commands, then badged or
   * active live terminals in entries order.
   *
   * Attention never re-sorts: a row that starts wanting the user stays where
   * it is (moving it would move whatever is under the pointer); the ring and
   * the header's "need you" count say so instead.
   *
   * A command's terminal never yields a separate terminal row: its command
   * row is its one surface and carries the terminal's badge as attention.
   */
  private collectActiveRows(): ActiveRow[] {
    const live = (s: RailStatus): boolean => s === "starting" || s === "running";
    const rows: ActiveRow[] = [];
    for (const state of this.openProjects.values()) {
      for (const row of state.processRows.values()) {
        if (!live(row.status)) continue;
        rows.push({
          kind: "process",
          projectId: state.id,
          name: row.name,
          termId: row.termId,
          processName: row.name,
          status: row.status,
          attention: this.processWaiting(row) ? "agent-waiting" : row.bell ? "badge" : null,
          activity: row.activity,
        });
      }
    }
    // Workspace commands: named by the command, like a project's. Their
    // badges live on the terminal entry (they have no card badge of their
    // own), so the row reads them from there.
    for (const row of this.wsCmds.values()) {
      if (!live(row.status)) continue;
      const entry = row.termId !== null ? this.entries.get(row.termId) : undefined;
      rows.push({
        kind: "process",
        projectId: null,
        name: row.name,
        termId: row.termId,
        processName: row.name,
        status: row.status,
        attention: entry && isWaiting(entry) ? "agent-waiting" : entry?.bell ? "badge" : null,
        activity: entry?.activity ?? false,
      });
    }
    for (const [id, entry] of this.entries) {
      // A command's row above is its surface.
      if (entry.kind === "process" || entry.kind === "workspace-command") continue;
      if (!live(entry.status)) continue;
      // A bridge fault is attention at the `badge` tier (the
      // reserved `agent-waiting` slot is the typed awaiting-input).
      const fault = bridgeFault(entry.agent);
      // The typed awaiting_input fact is the `agent-waiting` tier
      // on the entry itself — it outranks the heuristic badge and clears on
      // the next send, not on activation.
      const waiting = isWaiting(entry);
      if (!entry.bell && !entry.activity && !fault && !waiting) continue;
      rows.push({
        kind: "terminal",
        projectId: this.centerAttribution(entry).projectId,
        name: this.activeTerminalName(entry),
        termId: id,
        processName: null,
        status: entry.status,
        attention: waiting ? "agent-waiting" : entry.bell || fault ? "badge" : null,
        activity: entry.activity,
      });
    }
    return rows;
  }

  /** A terminal row's name: its title, unless the title is only a
   *  program's path, then the entry's own name. */
  private activeTerminalName(entry: RailEntry): string {
    const title = entry.title?.trim();
    return title && !isProgramPathTitle(title) ? title : entry.name;
  }

  /** The notice mode in force for a command (its own, else the setting). */
  private commandNotice(own: ipc.ActivityNotice | null | undefined): ipc.ActivityNotice {
    return commandNotice(own, this.settings.get().commandActivityNotice);
  }

  /** Give the ACTIVE list its fixed room: `rows` rows tall whatever runs,
   *  so rows coming and going never move the sections below it. */
  private applyActiveRows(rows: number): void {
    this.activeList.style.setProperty("--chappa-active-rows", String(rows));
  }

  /** The header's "need you" press: scroll the first row that wants the
   *  user into view and front it. */
  private jumpToNeedingRow(): void {
    const row = this.collectActiveRows().find((r) => r.attention !== null);
    if (!row) return;
    const key = activeRowKey(row);
    const el = [...this.activeList.querySelectorAll<HTMLElement>(".chappa-active-row")].find(
      (e) => e.dataset.key === key,
    );
    el?.scrollIntoView?.({ block: "nearest" });
    this.activateActiveRow(row);
  }

  /** Rebuild the ACTIVE section behind the activeSig guard (the
   *  projectTermsSig precedent — the hooks fire per event and most events
   *  change nothing an ACTIVE row shows). Empty ⇒ an empty list under the
   *  header. */
  private renderActiveSection(): void {
    // The dashboard repaints on exactly the events ACTIVE does (it diffs per
    // card, so a no-change pass is cheap; closed, it costs nothing).
    this.renderDashboard();
    // So does Needs you: its terminal rows are this section's attention.
    this.renderNeedsYou();
    const rows = this.collectActiveRows();
    // A project that starts something shows its row at once; one whose
    // last thing stopped folds away (unless it is the selected one).
    this.syncProjectRows(rows);
    const multi = this.openProjects.size > 1;
    // "\u001f" (fields) / "\u001e" (rows) — the ESCAPE SEQUENCES, never literal control bytes
    // in source (the projectTermsSig rule) — separate fields and rows; none
    // of the joined pieces can contain them in practice. The owning-project
    // tag is part of what a row renders, so it signs too (shown only when
    // more than one project is open).
    const sig = rows
      .map((r) =>
        [
          r.kind,
          r.projectId ?? "",
          r.processName ?? "",
          r.termId ?? "",
          r.name,
          r.status,
          r.attention ?? "",
          r.activity,
          multi && r.projectId !== null ? this.projectLabel(r.projectId) : "",
        ].join("\u001f"),
      )
      .join("\u001e");
    if (sig === this.activeSig) return;
    this.activeSig = sig;
    // Rebuilt in place: the list keeps its scroll position (and its fixed
    // height), so a row arriving does not jump what is on screen.
    const scroll = this.activeList.scrollTop;
    this.activeList.textContent = "";
    this.activeCount.textContent = String(rows.length);
    const needing = rows.filter((r) => r.attention !== null).length;
    this.activeNeedBtn.hidden = needing === 0;
    this.activeNeedBtn.textContent = `${needing} need you`;
    for (const row of rows) {
      this.activeList.appendChild(this.buildActiveRow(row, multi));
    }
    this.activeList.scrollTop = scroll;
  }

  /** A project's display name (tag text / fallbacks). */
  private projectLabel(id: number): string {
    return this.projects.get(id)?.name ?? `project ${id}`;
  }

  /** A project's badge (initials on its colour), titled by the full name;
   *  an unknown id derives both from the label fallback. */
  private badgeFor(id: number): HTMLSpanElement {
    return projectBadge(this.projects.get(id) ?? { name: this.projectLabel(id) });
  }

  /** One ACTIVE row: status dot, name, owning-project tag (muted, only when
   *  more than one project is open), activity dot, attention marker. */
  private buildActiveRow(row: ActiveRow, showProjectTag: boolean): HTMLElement {
    const el = document.createElement("button");
    el.className = "chappa-active-row";
    el.dataset.kind = row.kind;
    el.dataset.key = activeRowKey(row);
    if (row.projectId !== null) el.dataset.projectId = String(row.projectId);
    if (row.attention !== null) el.classList.add("attention");
    el.title = row.name;
    // preventDefault keeps the terminal textarea focused (the switcher's own
    // pattern); the click still lands.
    el.addEventListener("mousedown", (e) => e.preventDefault());
    el.addEventListener("click", () => this.activateActiveRow(row));
    // The row is a button, so the keyboard's menu key and Shift+F10 raise
    // this same event on it.
    el.addEventListener("contextmenu", (e) => this.showActiveRowMenu(e, row));

    const dot = document.createElement("span");
    dot.className = `chappa-status-dot ${row.status}`;
    dot.title = row.status;
    const name = document.createElement("span");
    name.className = "chappa-rail-name";
    name.textContent = row.name;
    el.append(dot, name);
    if (showProjectTag && row.projectId !== null) {
      const tag = this.badgeFor(row.projectId);
      tag.classList.add("chappa-active-project");
      el.append(tag);
    }
    // Marker classes are the section's OWN (chappa-active-*, never the rail's
    // chappa-rail-bell/-activity): the badge state renders on BOTH surfaces and
    // shared classes would double every unscoped badge query.
    if (row.activity) {
      const activity = document.createElement("span");
      activity.className = "chappa-active-activity";
      activity.title = "produced output while hidden";
      el.append(activity);
    }
    if (row.attention !== null) {
      const mark = document.createElement("span");
      mark.className = "chappa-active-attention";
      if (row.attention === "agent-waiting") mark.textContent = "⌨";
      else mark.append(bellIcon());
      mark.title = row.attention === "agent-waiting" ? "waiting for your input" : "needs attention";
      el.dataset.attention = row.attention;
      el.append(mark);
    }
    return el;
  }

  /** ACTIVE row click: expand the owning project (project-scoped rows), then
   *  activate the terminal — or, for a process, its pane via activateProcess
   *  (which fronts the stopped pane when the panel is gone). Activation is
   *  what clears the badge, so attention clears exactly here (rule,
   *  no parallel store). */
  private activateActiveRow(row: ActiveRow): void {
    if (row.projectId !== null) this.expandProject(row.projectId, { follow: false });
    if (row.kind === "process" && row.projectId !== null && row.processName !== null) {
      // Re-resolved by (projectId, name) — a captured termId could predate a
      // respawn (the keying rule).
      this.activateProcess(row.projectId, row.processName);
    } else if (row.kind === "process" && row.processName !== null) {
      // A workspace command, re-resolved by name: the dashboard card's jump.
      this.dashboardJump(activeRowKey(row));
    } else if (row.termId !== null && this.entries.has(row.termId)) {
      this.activate(row.termId);
    }
  }

  /** ACTIVE row right-click: the menu the row's home surface opens, on the
   *  same target. The target is re-resolved the way the click resolves it
   *  (project and command name, workspace command name, or terminal id), so
   *  a row painted before a respawn or a removal never acts on a stale
   *  object; a target that is gone opens nothing. A plain terminal has no
   *  menu on its home row, so it has none here either. */
  private showActiveRowMenu(e: MouseEvent, row: ActiveRow): void {
    if (row.kind === "process") {
      if (row.processName === null) return;
      if (row.projectId !== null) {
        const target = this.rowFor(row.projectId, row.processName);
        if (target) this.showRowMenu(e, target);
      } else if (this.wsCmds.has(row.processName)) {
        this.showWsCmdMenu(e, row.processName);
      }
      return;
    }
    const entry = row.termId !== null ? this.entries.get(row.termId) : undefined;
    if (entry?.agent) this.showAgentMenu(e, entry.recordId ?? null, row.termId);
  }

  // --- project terminals ------------------------------------------

  /**
   * The TERMINALS subsection rows + count: every entry BOUND to the open
   * project. Closing the project (switching away) keeps its terminals
   * alive but hides the section with the rest of the project UI;
   * re-opening shows them again — which falls out of filtering by
   * `activeProjectId` here, since the entries themselves are never touched by
   * a project switch.
   */
  private renderProjectTerminals(): void {
    const rows: Array<[number, RailEntry]> = [];
    if (this.expandedProjectId !== null) {
      for (const [id, entry] of this.entries) {
        if (entry.kind !== "project-shell" || entry.projectShell?.projectId !== this.expandedProjectId) {
          continue;
        }
        rows.push([id, entry]);
      }
    }
    // Stopped shells of the expanded project, after the live ones.
    const recs =
      this.expandedProjectId === null
        ? []
        : this.stoppedShellRecords().filter((r) => r.projectId === this.expandedProjectId);
    // Cheap signature over what a row actually renders (id, displayed title,
    // status, badges, active accent). "\u001f" — the ESCAPE SEQUENCE, never a
    // literal control byte in source — is the join separator; none of the
    // joined pieces can contain it in practice.
    const sig = [
      ...rows.map(([id, e]) =>
        [id, e.title ?? e.name, e.status, e.bell, e.activity, e.stopping === true, id === this.activeId].join("\u001f"),
      ),
      ...recs.map((r) => this.recordSig(r)),
    ].join("\u001e");
    if (sig === this.projectTermsSig) return;
    this.projectTermsSig = sig;
    this.projectTermList.textContent = "";
    for (const [id, entry] of rows) {
      this.projectTermList.appendChild(this.buildTerminalRow(id, entry, "chappa-project-term-row"));
    }
    for (const rec of recs) {
      this.projectTermList.appendChild(this.buildRecordRow(rec, "chappa-project-term-row"));
    }
    this.projectTermCount.textContent = String(rows.length + recs.length);
  }

  /**
   * The AGENTS subsection rows + N/M count: every agent entry
   * BOUND to the expanded project, `N` = running/starting, `M` = total
   * listed. The header + spawner render even at 0/0 — discoverability is
   * the point — with zero rows under it and no empty-state text.
   * The workspace rail's exclusion is the SAME predicate
   * (agentInExpandedSection), so a bound row renders exactly once: under its
   * project while it is the expanded one, in the workspace list otherwise
   * (nothing may vanish from the rail). The row is the shared
   * buildTerminalRow — the workspace agent-row pieces verbatim (status dot,
   * title plumbing, the model tag / container dot / bridge ring and
   * the typed attention tier, bell/activity badges, exit code, close ×,
   * click = focus its panel).
   */
  private renderProjectAgents(): void {
    const rows: Array<[number, RailEntry]> = [];
    if (this.expandedProjectId !== null) {
      for (const [id, entry] of this.entries) {
        if (this.agentInExpandedSection(entry)) rows.push([id, entry]);
      }
    }
    // The N/M count stays FLAT over every agent row on this surface,
    // subagents included — parent + child + another root running, one exited
    // root → 3/4. `rows.length` counts each bound agent once; children are
    // never double-counted and never skipped.
    const recs =
      this.expandedProjectId === null
        ? []
        : this.stoppedRecords("agent").filter((r) => this.recordInExpandedSection(r));
    // Stopped records count in M (the total), never in N.
    const running = rows.filter(([, e]) => isLive(e.status)).length;
    const total = rows.length + recs.length;
    // The rows render as a FOREST (children nested under their
    // spawning parent). The `render` list feeds both the signature (which
    // includes depth, so an orphan promotion repaints) and the DOM.
    const render = forestRows(this.agentItems(rows, recs), this.liveTermOf);
    // Cheap signature over what a row actually renders (the
    // renderProjectTerminals precedent, plus the agent-only facts the row
    // shows: the typed attention tier and the bridge state that rings it,
    // and the nesting depth so promotion/closure repaints).
    const sig = [
      `${running}/${total}`,
      render
        .map(({ item, depth }) =>
          item.type === "record"
            ? [this.recordSig(item.rec), depth].join("\u001f")
            : [
                item.id,
                item.entry.title ?? item.entry.name,
                item.entry.status,
                item.entry.bell,
                item.entry.activity,
                item.entry.attention,
                item.entry.agent?.bridge,
                this.itemFavorite(item),
                item.id === this.activeId,
                depth,
                heldCount(this.dataSafety, item.id),
              ].join("\u001f"),
        )
        .join("\u001e"),
    ].join("\u001e");
    if (sig === this.projectAgentsSig) return;
    this.projectAgentsSig = sig;
    this.projectAgentList.textContent = "";
    for (const { item, depth, lastChild } of render) {
      this.projectAgentList.appendChild(
        item.type === "entry"
          ? this.buildTerminalRow(item.id, item.entry, "chappa-project-agent-row", depth, lastChild)
          : this.buildRecordRow(item.rec, "chappa-project-agent-row", depth, lastChild),
      );
    }
    this.projectAgentCount.textContent = `${running}/${total}`;
  }

  /** The subsection's ＋ / profile pick: `+` spawns the default shell
   *  (profile menu: that profile) with `cwd = project root`. The root is the
   *  stored project's own path. */
  private newProjectShell(profile?: string): void {
    const id = this.expandedProjectId;
    if (id === null) return;
    void this.newShell(this.projects.get(id)?.path, profile, id);
  }

  private toggleProjectTermMenu(): void {
    if (this.projectTermMenu.style.display === "none") {
      this.fillProfileMenu(
        this.projectTermMenu,
        "chappa-project-term-option",
        "chappa-project-term-empty",
        (profile) => {
          this.hideProjectTermMenu();
          this.newProjectShell(profile);
        },
      );
      this.projectTermMenu.style.display = "block";
      this.revealRailMenu(this.projectTermMenu);
    } else {
      this.hideProjectTermMenu();
    }
  }

  private hideProjectTermMenu(): void {
    this.projectTermMenu.style.display = "none";
  }

  /** One process row: name, AUTO/YML badges, command line, status pill, and
   *  start/stop/restart. Status updates land in place via updateProcessRow. */
  private buildProcessRow(row: ProcessRow): HTMLElement {
    const { projectId, name } = row;
    const el = document.createElement("div");
    el.className = "chappa-process-row";

    const info = document.createElement("div");
    info.className = "chappa-process-info";
    const title = document.createElement("div");
    title.className = "chappa-process-title";
    const nameEl = document.createElement("span");
    nameEl.className = "chappa-process-name";
    nameEl.textContent = name;
    nameEl.title = row.command;
    // The favorite star — the card's own toggle for `Add to
    // favorites` (chappa-side only, projects.json).
    const star = document.createElement("button");
    star.className = "chappa-process-star";
    star.classList.toggle("on", row.favorite);
    star.textContent = row.favorite ? "★" : "☆";
    star.title = row.favorite ? "Remove from favorites" : "Add to favorites";
    star.addEventListener("mousedown", (e) => e.preventDefault());
    star.addEventListener("click", (e) => {
      e.stopPropagation();
      this.toggleFavorite(projectId, name);
    });
    title.append(star, nameEl);
    if (row.autoStart) {
      const auto = document.createElement("span");
      auto.className = "chappa-process-badge auto";
      auto.textContent = "AUTO";
      auto.title = "auto_start: runs when the project opens (after the trust gate)";
      title.append(auto);
    }
    const cmd = document.createElement("div");
    cmd.className = "chappa-process-cmd";
    cmd.textContent = row.command;
    info.append(title, cmd);

    const side = document.createElement("div");
    side.className = "chappa-process-side";
    const pill = document.createElement("span");
    pill.className = "chappa-status-pill";
    const actions = document.createElement("div");
    actions.className = "chappa-process-actions";
    const startBtn = this.processButton("▶", "Start", () => void this.startProcess(projectId, name));
    // While a stop is under way the same button is Force stop.
    const stopBtn = this.processButton("■", "Stop", () => void this.stopProcess(projectId, name, row.stopping === true));
    const restartBtn = this.processButton("⟳", "Restart", () => void this.restartProcess(projectId, name));
    actions.append(startBtn, stopBtn, restartBtn);
    side.append(pill, actions);
    el.append(info, side);
    // The WHOLE card is the way BACK to a process's panel (its only auto-
    // activation is at start) — the handler sits on the row so the padding
    // and the gaps around the info column are clickable too, with only the
    // action buttons excluded. (twice: first there was no way
    // back at all, then only the info column's own box took the click.)
    el.addEventListener("click", (e) => {
      if ((e.target as Element).closest(".chappa-process-btn")) return;
      this.activateProcess(projectId, name);
    });
    // Right-click opens the per-command menu. A separate listener so the
    // click-to-activate path above
    // is untouched.
    el.addEventListener("contextmenu", (e) => this.showRowMenu(e, row));

    // Card badges: a hidden process terminal's bell/activity has no
    // rail row to land on, so it lands here. Built once and toggled in place.
    const activityEl = document.createElement("span");
    activityEl.className = "chappa-process-activity";
    activityEl.title = "produced output while hidden";
    activityEl.style.display = "none";
    const bellEl = document.createElement("span");
    bellEl.className = "chappa-process-bell";
    bellEl.append(bellIcon());
    bellEl.title = "bell or notification while hidden";
    bellEl.style.display = "none";
    title.append(activityEl, bellEl);

    // Build-time active accent: re-expanding a project whose process panel is
    // STILL the active pane rebuilds this card, and activate() only toggles
    // rows that existed when it ran — without this the accent silently
    // dropped until the next activation/status event.
    el.classList.toggle(
      "active",
      this.commandShown(
        row.termId,
        this.paneFor?.kind === "command" && this.paneFor.projectId === row.projectId && this.paneFor.name === row.name,
      ),
    );

    row.el = el;
    row.pill = pill;
    row.bellEl = bellEl;
    row.activityEl = activityEl;
    row.startBtn = startBtn;
    row.stopBtn = stopBtn;
    row.restartBtn = restartBtn;
    this.updateProcessRow(row);
    this.updateProcessBadges(row);
    return el;
  }

  /** Show/hide a card's badges from `row.bell`/`row.activity`, in place. */
  private updateProcessBadges(row: ProcessRow): void {
    if (row.bellEl) row.bellEl.style.display = row.bell ? "inline" : "none";
    if (row.activityEl) row.activityEl.style.display = row.activity ? "inline-block" : "none";
  }

  /** One process row's state changed: repaint the row in place, then the two
   *  aggregate surfaces that summarize it — the expanded project's header
   *  pill and (when the row's project is collapsed) its summary row. Every
   *  mutation site targets the row's OWN project, so `row.projectId` is
   *  always the summary to refresh. */
  private processRowChanged(row: ProcessRow): void {
    this.updateProcessRow(row);
    this.refreshProjectHeader();
    this.refreshProjectSummary(row.projectId);
    // ACTIVE lists running/starting processes: every lifecycle /
    // status mutation funnels through here, so this tail is its process-side
    // rebuild hook (renderRail's tail is the terminal side).
    this.renderActiveSection();
  }

  /** In-place status refresh for one process row (no section rebuild — that
   *  would drop focus mid-interaction). */
  private updateProcessRow(row: ProcessRow): void {
    if (!row.el || !row.pill) return;
    const stopping = row.stopping === true;
    row.pill.textContent = stopping ? "Stopping…" : row.status;
    row.pill.className = `chappa-status-pill ${stopping ? "stopping" : row.status}`;
    const live = row.status === "starting" || row.status === "running";
    if (row.startBtn) row.startBtn.disabled = live;
    if (row.stopBtn) {
      row.stopBtn.disabled = !live;
      row.stopBtn.title = stopping ? "Force stop" : "Stop";
    }
    if (row.restartBtn) row.restartBtn.disabled = false;
  }

  /** Running/total for one open project's rows. */
  private runningCount(state: ProjectState): { running: number; total: number } {
    const running = [...state.processRows.values()].filter(
      (r) => r.status === "starting" || r.status === "running",
    ).length;
    return { running, total: state.processRows.size };
  }

  /** The header status pill: `running/total Running`. The header
   *  is quiet — the sync toggle and the notification-level
   *  picker live in the Edit-project pane. Also repaints the pane when it is
   *  open (renames and sync flips land here). */
  private refreshProjectHeader(): void {
    const state = this.expandedState();
    const project = this.projects.get(this.expandedProjectId ?? -1);
    this.projectNameEl.textContent = project?.name ?? (this.expandedProjectId !== null ? `project ${this.expandedProjectId}` : "");
    this.projectBadgeEl.textContent = "";
    if (this.expandedProjectId !== null) this.projectBadgeEl.appendChild(this.badgeFor(this.expandedProjectId));
    const { running, total } = state ? this.runningCount(state) : { running: 0, total: 0 };
    this.projectCmdCount.textContent = `${running}/${total}`;
    this.projectCmdCount.classList.toggle("running", running > 0);
    this.editPane?.refresh();
  }

  // --- notification level UI (relocated to the Edit pane in 44) ----

  /** Persist a new project default and adopt it locally (the resolution for
   *  every inheriting command changes with it).
   *
   *  "all" is sent as a CLEAR (level null): 'all' is already the bottom of
   *  the resolution chain, so an explicit "all" and an unset field resolve
   *  identically — and clearing keeps a never-customized projects.json entry
   *  byte-identical (review finding). This mapping is PROJECT-level
   *  only: a per-process "all" override is meaningful (it beats a project
   *  default of "none") and is persisted verbatim by chooseRowLevel.
   *
   *  On a failed write the optimistic value is REVERTED and the pane
   *  re-syncs — a silently swallowed failure left the UI filtering with a
   *  level that never landed on disk (review finding). */
  private setProjectLevel(projectId: number, level: Level): void {
    const stored = this.projects.get(projectId);
    const prev = stored?.notificationLevel ?? null;
    const wire = level === "all" ? null : level;
    if (stored) this.projects.set(projectId, { ...stored, notificationLevel: wire });
    void this.api.setNotificationLevel(projectId, null, wire).catch(() => {
      const cur = this.projects.get(projectId);
      if (cur) this.projects.set(projectId, { ...cur, notificationLevel: prev });
      this.editPane?.refresh();
    });
    this.editPane?.refresh();
  }

  // --- edit-project pane ------------------------------------------

  /** The live snapshot the Edit pane reads: header + the expanded-or-not
   *  project's stored row + its running counts + yml load state. */
  private editPaneInfo(id: number): ProjectEditInfo | null {
    const project = this.projects.get(id);
    if (!project) return null;
    const state = this.openProjects.get(id);
    const { running, total } = state ? this.runningCount(state) : { running: 0, total: 0 };
    return {
      name: project.name,
      path: project.path,
      initials: project.initials ?? null,
      color: project.color ?? null,
      notificationLevel: project.notificationLevel,
      ymlError: state?.ymlError ?? null,
      running,
      total,
      open: state !== undefined,
    };
  }

  /** Open the Edit-project pane for a project, open or closed (the badge
   *  menu reaches closed ones). Built lazily like the settings pane. */
  openEditPane(id: number): void {
    if (!this.projects.has(id)) return;
    if (!this.editPane) {
      this.editPane = new EditPane({
        info: (pid) => this.editPaneInfo(pid),
        rename: async (pid, name) => {
          const err = await this.renameProjectApply(pid, name);
          if (err) throw err;
        },
        setLevel: (pid, level) => this.setProjectLevel(pid, level),
        setIdentity: (pid, initials, color) => this.setProjectIdentityApply(pid, initials, color),
        openProject: (pid) => this.openProject(pid),
        // Read through the backend only in the app itself.
        environments: ipc.inTauri() ? { ...IPC_ENVIRONMENTS_API, say: (text) => this.showToast(text, "warn") } : undefined,
      });
    }
    this.editPane.open(id);
  }

  /** The Edit-project pane, once opened (tests drive its controls). */
  get editPaneElement(): HTMLElement | null {
    return this.editPane?.element ?? null;
  }

  /** Persist a badge identity and repaint every surface that wears it: the
   *  header, the collapsed summaries, the switcher, and (through renderRail)
   *  the workspace agent rows and the ACTIVE list. */
  private async setProjectIdentityApply(id: number, initials: string | null, color: string | null): Promise<void> {
    const current = this.projects.get(id);
    if (!current) return;
    await this.api.setProjectIdentity(id, initials, color);
    this.projects.set(id, { ...current, initials, color });
    if (this.expandedProjectId === id) this.refreshProjectHeader();
    this.renderProjectSummaries();
    this.renderProjectMenu();
    // The ACTIVE signature does not cover identity: force its repaint.
    this.activeSig = "\u0000identity-changed";
    this.renderRail();
    this.editPane?.refresh();
  }

  /** Apply a rename (the ✎ flow's body). Returns an error string on failure
   *  (null on success / no-op), so the pane can revert its field. */
  private async renameProjectApply(id: number, name: string): Promise<string | null> {
    const current = this.projects.get(id);
    if (!current) return "no such project";
    const trim = name.trim();
    // Blank is a refusal, not a rename-to-nothing (Rust refuses it too); an
    // unchanged name is a no-op rather than a pointless write.
    if (trim === "" || trim === current.name) return null;
    try {
      await this.api.renameProject(id, trim);
    } catch (err) {
      return String(err);
    }
    this.projects.set(id, { ...current, name: trim });
    if (this.expandedProjectId === id) {
      this.syncSwitcherLabel();
      this.refreshProjectHeader();
    }
    this.renderProjectSummaries(); // a collapsed row's name follows too
    this.renderProjectMenu();
    this.editPane?.refresh(); // a pane open on a non-expanded project's title
    return null;
  }

  // --- per-command context menu -----------------------------------
  //
  // The command-row menu, v1 subset: Start/Stop, Copy
  // command, Clear output …, Delete, keeping the submenu pattern. Clear output
  // and Delete command are leftovers and stay unbuilt here; this
  // adds the menu itself plus `Notification level ▸ (All / Important / None,
  // checkmark on current)`.

  private rowMenuItem(label: string, parent?: HTMLElement): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.className = "chappa-row-menu-item";
    btn.textContent = label;
    (parent ?? this.rowMenu).appendChild(btn);
    return btn;
  }

  /** A workspace-command context-menu item (appended to wsCmdMenu). */
  private wsCmdMenuItem(label: string, cls: string): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.className = `chappa-row-menu-item ${cls}`;
    btn.textContent = label;
    this.wsCmdMenu.appendChild(btn);
    return btn;
  }

  /** A `label ▸` menu row with its (initially empty) submenu; hover or click
   *  opens it, closing the other submenus. Same pattern as the notification
   *  submenu, whose parent/sub fields predate this helper. */
  private rowSubmenuPair(
    label: string,
    cls: string,
    menu: HTMLElement = this.rowMenu,
    open: (sub: HTMLElement) => void = (sub) => this.openRowSubmenu(sub),
  ): [HTMLElement, HTMLElement] {
    const parent = document.createElement("div");
    parent.className = "chappa-row-submenu-parent";
    const toggle = this.rowMenuItem(label, parent);
    toggle.classList.add("chappa-row-submenu-toggle", `${cls}-toggle`);
    const sub = document.createElement("div");
    sub.className = `chappa-row-submenu ${cls}`;
    parent.appendChild(sub);
    menu.appendChild(parent);
    parent.addEventListener("mouseenter", () => {
      if (!toggle.disabled) open(sub);
    });
    toggle.addEventListener("click", () => open(sub));
    return [parent, sub];
  }

  /** A context-menu item appended to `menu` (the project menu by default). */
  private rowMenuCtxItem(label: string, menu: HTMLElement = this.projectCtxMenu): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.className = "chappa-row-menu-item";
    btn.textContent = label;
    btn.dataset.action = label;
    menu.appendChild(btn);
    return btn;
  }

  /** Right-click on the expanded project header, a collapsed summary row or
   *  a badge: the project context menu. An open project offers Edit project…
   *  / Close project / Remove project…; a closed one Open / Edit project… /
   *  Remove from list…. preventDefault so the webview's native menu never
   *  joins. */
  private showProjectCtxMenu(e: MouseEvent, id: number | null): void {
    e.preventDefault();
    if (id === null || !this.projects.has(id)) return;
    // A collapsed row or a badge can target a project that is NOT the
    // expanded one.
    this.projectCtxMenuFor = id;
    if (this.openProjects.has(id)) {
      this.projectCtxRemove.textContent = "Remove project…";
      this.projectCtxRemove.dataset.action = "Remove project…";
      this.projectCtxMenu.replaceChildren(this.projectCtxEdit, this.projectCtxClose, this.projectCtxRemove);
    } else {
      this.projectCtxRemove.textContent = "Remove from list…";
      this.projectCtxRemove.dataset.action = "Remove from list…";
      this.projectCtxMenu.replaceChildren(this.projectCtxOpen, this.projectCtxEdit, this.projectCtxRemove);
    }
    this.projectCtxMenu.style.display = "block";
    const rect = this.projectCtxMenu.getBoundingClientRect();
    const left = Math.max(0, Math.min(e.clientX, window.innerWidth - rect.width));
    const top = Math.max(0, Math.min(e.clientY, window.innerHeight - rect.height));
    this.projectCtxMenu.style.left = `${left}px`;
    this.projectCtxMenu.style.top = `${top}px`;
  }

  private hideProjectCtxMenu(): void {
    this.projectCtxMenu.style.display = "none";
  }

  private onProjectCtxOpen(): void {
    const id = this.projectCtxMenuFor;
    this.hideProjectCtxMenu();
    if (id !== null) void this.openProject(id);
  }

  private onProjectCtxEdit(): void {
    const id = this.projectCtxMenuFor;
    this.hideProjectCtxMenu();
    if (id !== null) this.openEditPane(id);
  }

  private onProjectCtxClose(): void {
    const id = this.projectCtxMenuFor;
    this.hideProjectCtxMenu();
    if (id !== null) void this.closeProjectFlow(id);
  }

  private onProjectCtxRemove(): void {
    const id = this.projectCtxMenuFor;
    this.hideProjectCtxMenu();
    if (id !== null) void this.removeProjectFlow(id);
  }

  /** Right-click on a command row. */
  private showRowMenu(e: MouseEvent, row: ProcessRow): void {
    // preventDefault so the webview's native menu never appears alongside.
    e.preventDefault();
    this.rowMenuFor = { projectId: row.projectId, name: row.name };
    // Only the APPLICABLE lifecycle item is offered: Start on a stopped
    // command, Stop on a live one.
    const live = row.status === "starting" || row.status === "running";
    this.rowMenuPrimary.textContent = live ? "Stop" : "Start";
    this.rowMenuPrimary.dataset.action = live ? "stop" : "start";
    if (live) this.rowMenuPrimary.after(this.rowMenuForce);
    else this.rowMenuForce.remove();
    // The toggles read their current state off the row…
    this.rowMenuFavorite.textContent = row.favorite ? "Remove from favorites" : "Add to favorites";
    this.rowMenuRename.textContent = row.disableAutoRename
      ? "Enable automatic renaming"
      : "Disable automatic renaming";
    this.rowMenuDelete.textContent = `Delete command "${row.name}"`;
    // …and every yml MUTATION is disabled — with the reason as its tooltip —
    // while the file fails to load ("never write while a load error is
    // outstanding").
    const error = this.openProjects.get(row.projectId)?.ymlError ?? null;
    for (const item of [
      this.rowMenuEdit,
      this.rowMenuDelete,
      this.rowAddParent.querySelector<HTMLButtonElement>("button")!,
      this.rowDupParent.querySelector<HTMLButtonElement>("button")!,
      this.rowDupAllParent.querySelector<HTMLButtonElement>("button")!,
    ]) {
      item.disabled = error !== null;
      item.title = error ? `editing disabled: ${error}` : "";
    }
    this.renderRowSubmenu(row);
    this.closeRowSubmenu();
    // Show first, then clamp: the menu must be laid out to measure. A raw
    // clientX/clientY near the bottom/right edge puts the menu offscreen
    // (review finding); jsdom reports 0×0 rects, so the clamp is a
    // no-op there.
    this.rowMenu.style.display = "block";
    const rect = this.rowMenu.getBoundingClientRect();
    const left = Math.max(0, Math.min(e.clientX, window.innerWidth - rect.width));
    const top = Math.max(0, Math.min(e.clientY, window.innerHeight - rect.height));
    this.rowMenu.style.left = `${left}px`;
    this.rowMenu.style.top = `${top}px`;
  }

  /** The `Notification level ▸` submenu: Inherit + the three levels, with the
   *  checkmark on the RESOLVED state — the override when one is set, else the
   *  Inherit row (whose label names what is being inherited). */
  private renderRowSubmenu(row: ProcessRow): void {
    this.rowSubmenu.textContent = "";
    this.fillLevelSubmenu(
      this.rowSubmenu,
      row.notificationLevel,
      this.projectDefaultLevel(row.projectId),
      (level) => this.chooseRowLevel(row.projectId, row.name, level),
    );
  }

  /** The level rows of a `Notification level ▸` submenu — shared by the
   *  command and agent menus: Inherit (naming what it inherits) and the
   *  three levels, the checkmark on the override when one is set, else on
   *  Inherit. `choose(null)` clears the override. */
  private fillLevelSubmenu(
    sub: HTMLElement,
    rawOverride: string | null,
    rawDefault: string | null,
    choose: (level: Level | null) => void,
  ): void {
    const override = parseLevel(rawOverride);
    const inherited = resolveLevel(null, rawDefault);
    const item = (label: string, checked: boolean, level: Level | null): void => {
      const btn = this.rowMenuItem("", sub);
      // A fixed-width check column keeps the labels aligned whether or not the
      // row is the current one (a bare "✓ " prefix would shift them).
      const mark = document.createElement("span");
      mark.className = "chappa-row-check";
      mark.style.cssText = "display:inline-block;width:14px;";
      mark.textContent = checked ? "✓" : "";
      btn.append(mark, label);
      btn.dataset.level = level ?? "inherit";
      if (checked) btn.dataset.checked = "true";
      btn.addEventListener("click", () => choose(level));
    };
    item(`Inherit (${LEVEL_LABELS[inherited]})`, override === null, null);
    for (const level of LEVELS) item(LEVEL_LABELS[level], override === level, level);
  }

  /** A submenu choice: null = Inherit (the override is CLEARED). On a failed
   *  write the optimistic override is reverted (review finding). */
  private chooseRowLevel(projectId: number, name: string, level: Level | null): void {
    const row = this.rowFor(projectId, name);
    this.hideRowMenu();
    if (!row) return;
    const prev = row.notificationLevel;
    row.notificationLevel = level;
    void this.api.setNotificationLevel(projectId, name, level).catch(() => {
      const cur = this.rowFor(projectId, name);
      if (cur) cur.notificationLevel = prev;
    });
  }

  private onRowMenuPrimary(): void {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    if (target === null) return;
    const row = this.rowFor(target.projectId, target.name);
    if (!row) return;
    if (row.status === "starting" || row.status === "running") {
      void this.stopProcess(target.projectId, target.name);
    } else {
      void this.startProcess(target.projectId, target.name);
    }
  }

  /** "Force stop": kill now, the grace period skipped (or cut short). */
  private onRowMenuForce(): void {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    if (target === null) return;
    void this.stopProcess(target.projectId, target.name, true);
  }

  /** "Copy command" → the OS clipboard. A menu click is a user gesture, so
   *  `navigator.clipboard` works here; `write_clipboard_text` exists for the
   *  OSC 52 path, which has no gesture to lean on. */
  private async onRowMenuCopy(): Promise<void> {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    const row = target === null ? undefined : this.rowFor(target.projectId, target.name);
    if (!row) return;
    try {
      await navigator.clipboard.writeText(row.command);
    } catch {
      // Clipboard write denied or unavailable — nothing else to try.
    }
  }

  /** Open one submenu (the notification one by default), closing the rest.
   *  The submenus render on open: `Add ▸` is one item, the two
   *  Duplicate ones list every STORED project (the current one included —
   *  a same-project duplicate is the ` copy` case). Disabled while the
   *  project's chappa.yml fails to load. */
  private openRowSubmenu(sub: HTMLElement = this.rowSubmenu): void {
    this.closeRowSubmenu();
    const target = this.rowMenuFor;
    if (target && sub !== this.rowSubmenu) {
      sub.textContent = "";
      const disabled = (this.openProjects.get(target.projectId)?.ymlError ?? null) !== null;
      if (disabled) return; // the parent is disabled too; nothing to open
      if (sub === this.rowAddSub) {
        const item = this.rowMenuItem("+ Add command", sub);
        item.classList.add("chappa-row-add-command");
        item.addEventListener("click", () => {
          this.hideRowMenu();
          void this.onAddCommand(target.projectId);
        });
      } else {
        const all = sub === this.rowDupAllSub;
        for (const project of this.projects.values()) {
          const item = this.rowMenuItem(project.name, sub);
          item.dataset.projectId = String(project.id);
          item.addEventListener("click", () => {
            this.hideRowMenu();
            // Duplicate all sends NO names: Rust enumerates the freshly
            // loaded source file, so a row snapshot lagging a side edit
            // cannot fail the batch.
            void this.duplicateCommands(target.projectId, all ? [] : [target.name], project.id, all);
          });
        }
      }
    }
    sub.classList.add("open");
  }

  private closeRowSubmenu(): void {
    for (const sub of this.rowMenu.querySelectorAll<HTMLElement>(".chappa-row-submenu")) {
      sub.classList.remove("open");
    }
  }

  private hideRowMenu(): void {
    this.closeRowSubmenu();
    // The lazily rendered submenus are emptied so a stale project list can
    // never show on the next open.
    for (const sub of [this.rowAddSub, this.rowDupSub, this.rowDupAllSub]) sub.textContent = "";
    this.rowMenu.style.display = "none";
  }

  // --- menu actions --------------------------------------------------

  /** `Add to favorites` / `Remove from favorites` from the menu. */
  private onRowMenuFavorite(): void {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    if (target) this.toggleFavorite(target.projectId, target.name);
  }

  /** Optimistic favorite toggle, persisted to projects.json (never the yml);
   *  reverted if the write fails. Re-renders the section so the row moves
   *  into/out of the favorites group. */
  private toggleFavorite(projectId: number, name: string): void {
    const row = this.rowFor(projectId, name);
    if (!row) return;
    const prev = row.favorite;
    row.favorite = !prev;
    if (this.expandedProjectId === projectId) this.renderProject();
    void this.api.setProcessFavorite(projectId, name, row.favorite).catch(() => {
      const cur = this.rowFor(projectId, name);
      if (cur) cur.favorite = prev;
      if (this.expandedProjectId === projectId) this.renderProject();
    });
  }

  /** `Disable automatic renaming` / its inverse — the same optimistic
   *  pattern; `applyTitle` reads the flag. */
  private onRowMenuRename(): void {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    const row = target === null ? undefined : this.rowFor(target.projectId, target.name);
    if (!row) return;
    const prev = row.disableAutoRename;
    row.disableAutoRename = !prev;
    void this.api.setProcessAutoRename(row.projectId, row.name, row.disableAutoRename).catch(() => {
      const cur = this.rowFor(row.projectId, row.name);
      if (cur) cur.disableAutoRename = prev;
    });
  }

  /** `Edit command…`: the editor pre-filled from the row; Save writes the yml
   *  (a changed name is a position-preserving rename Rust-side). */
  private async onRowMenuEdit(): Promise<void> {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    const row = target === null ? undefined : this.rowFor(target.projectId, target.name);
    if (!row) return;
    const form = await this.ask(`edit:${row.projectId}:${row.name}`, () =>
      this.promptCommand(formFromRow(row), "Edit command"),
    );
    if (!form) return;
    await this.saveCommand(row.projectId, row.name, form);
  }

  /** A mutation command's answer is the newest row source: it supersedes any
   *  reload fetch still in flight (see `ProjectState.reloadSeq`). */
  private applyMutationAnswer(projectId: number, rows: ipc.ProjectProcessDto[]): void {
    const state = this.openProjects.get(projectId);
    if (!state) return;
    state.reloadSeq += 1;
    this.applyProcessList(projectId, rows);
  }

  /** The COMMANDS header add button / `Add ▸ + Add command` (menu). */
  private async onAddCommand(projectId: number): Promise<void> {
    if (!this.openProjects.has(projectId)) return;
    const form = await this.ask(`add:${projectId}`, () => this.promptCommand(null, "Add command"));
    if (!form) return;
    await this.saveCommand(projectId, null, form);
  }

  /** The save behind edit + add: Rust validates, backs up once, writes
   *  atomically, reloads, and answers the rows — adopted verbatim. A refusal
   *  (name clash, containment, load error) surfaces through `showError`.
   *  The concurrent-change refusal ("chappa.yml changed on disk"
   *  guard) additionally re-opens the editor pre-filled with the SAME form —
   *  the modal keeps its values so re-apply is one click;
   *  the rail rows are already the on-disk version (Rust reloaded on
   *  refusal). */
  private async saveCommand(
    projectId: number,
    originalName: string | null,
    form: CommandForm,
  ): Promise<void> {
    try {
      const rows = await this.api.saveProjectProcess(projectId, originalName, defFromForm(form));
      this.applyMutationAnswer(projectId, rows);
    } catch (err) {
      await this.showError(`Could not save command: ${err}`);
      if (String(err).includes("changed on disk")) {
        const key = originalName === null ? `add:${projectId}` : `edit:${projectId}:${originalName}`;
        const title = originalName === null ? "Add command" : "Edit command";
        const again = await this.ask(key, () => this.promptCommand(form, title));
        if (again) await this.saveCommand(projectId, originalName, again);
      }
    }
  }

  /** `Delete command "<name>"`: confirm, then Rust stops it (if running) and
   *  removes it from the file. */
  private async onRowMenuDelete(): Promise<void> {
    const target = this.rowMenuFor;
    this.hideRowMenu();
    const row = target === null ? undefined : this.rowFor(target.projectId, target.name);
    if (!row) return;
    const ok = await this.ask(`delete:${row.projectId}:${row.name}`, () =>
      this.confirmDeleteCommand(row.name),
    );
    if (!ok) return;
    try {
      const rows = await this.api.deleteProjectProcess(row.projectId, row.name);
      this.applyMutationAnswer(row.projectId, rows);
    } catch (err) {
      await this.showError(`Could not delete command: ${err}`);
    }
  }

  /** `Duplicate to ▸` / `Duplicate all commands to ▸`: only the TARGET's
   *  chappa.yml is written; when the target is open in the rail its rows are
   *  adopted from the answer (it hot-reloads). */
  private async duplicateCommands(
    sourceId: number,
    names: string[],
    targetId: number,
    all = false,
  ): Promise<void> {
    if (names.length === 0 && !all) return;
    try {
      const rows = await this.api.duplicateProjectProcesses(sourceId, names, targetId);
      if (this.openProjects.has(targetId)) this.applyMutationAnswer(targetId, rows);
    } catch (err) {
      await this.showError(`Could not duplicate: ${err}`);
    }
  }

  // --- agent row context menu ----------------------------------------
  //
  // Right-click on an agent row, live or stopped, in either AGENTS surface.
  // The items come from `agentMenuEntries(record, terminal)`; everything
  // stored (favorite, name, renaming, level) is written to the agent RECORD
  // and mirrored onto the row optimistically, reverted if the write fails.

  /** The record and live terminal the agent menu is acting on. The record
   *  is looked up through the terminal when the row was a live one (its
   *  record id can arrive after the row was drawn). */
  private agentMenuTarget(): { rec: RecordRow | null; termId: number | null; entry: RailEntry | null } {
    const target = this.agentMenuFor;
    if (!target) return { rec: null, termId: null, entry: null };
    const fromTerm = target.termId !== null ? this.entries.get(target.termId) : undefined;
    const recordId = fromTerm?.recordId ?? target.recordId;
    const rec = recordId ? (this.records.get(recordId) ?? null) : null;
    const termId = target.termId ?? (rec ? this.liveTermOf(rec.recordId) : null);
    const entry = termId !== null ? (this.entries.get(termId) ?? null) : null;
    return { rec, termId: entry ? termId : null, entry };
  }

  /** The project an agent row belongs to (its record's, else its live
   *  entry's), or null for a workspace agent. */
  private agentProjectOf(rec: RecordRow | null, entry: RailEntry | null): number | null {
    return rec ? rec.projectId : (entry?.agent?.projectId ?? null);
  }

  /** Right-click on an agent row. */
  private showAgentMenu(e: MouseEvent, recordId: string | null, termId: number | null): void {
    e.preventDefault();
    this.agentMenuFor = { recordId, termId };
    const { rec, entry } = this.agentMenuTarget();
    if (!rec && !entry) return;
    this.renderAgentMenu(rec, entry);
    this.agentMenu.style.display = "block";
    const rect = this.agentMenu.getBoundingClientRect();
    const left = Math.max(0, Math.min(e.clientX, window.innerWidth - rect.width));
    const top = Math.max(0, Math.min(e.clientY, window.innerHeight - rect.height));
    this.agentMenu.style.left = `${left}px`;
    this.agentMenu.style.top = `${top}px`;
  }

  private renderAgentMenu(rec: RecordRow | null, entry: RailEntry | null): void {
    this.agentMenu.textContent = "";
    const record = rec
      ? {
          termId: rec.termId,
          name: rec.name,
          agent: rec.agent,
          sessionId: offeredSession(rec.lastRun, rec.savedSession)?.session.session_id ?? null,
          canResume: this.resumeFacts(rec).canResume,
          canPickSession: this.canPickSession(rec),
        }
      : null;
    const terminal = entry
      ? { status: entry.status, exitCode: entry.exitCode, bell: entry.bell, contained: entry.agent?.runtime.kind === "contained" }
      : null;
    for (const item of agentMenuEntries(record, terminal)) {
      if (item.type === "separator") {
        const sep = document.createElement("div");
        sep.className = "chappa-row-menu-sep";
        this.agentMenu.appendChild(sep);
        continue;
      }
      if (item.type === "submenu") {
        const action = item.action;
        const [parent, sub] = this.rowSubmenuPair(item.label, `chappa-agent-${action}`, this.agentMenu, (s) =>
          this.openAgentSubmenu(action, s),
        );
        const toggle = parent.querySelector<HTMLButtonElement>("button")!;
        toggle.dataset.action = action;
        toggle.disabled = item.disabled;
        toggle.title = item.title ?? "";
        sub.dataset.action = action;
        continue;
      }
      const action = item.action;
      const btn = this.rowMenuCtxItem(item.label, this.agentMenu);
      btn.dataset.action = action;
      btn.classList.add(`chappa-agent-menu-${action}`);
      // The destructive entry wears the project menu's Remove styling.
      if (action === "remove") btn.classList.add("chappa-project-ctx-remove");
      btn.disabled = item.disabled;
      btn.title = item.title ?? "";
      btn.addEventListener("click", () => this.onAgentMenuAction(action));
    }
  }

  private closeAgentSubmenus(): void {
    for (const sub of this.agentMenu.querySelectorAll<HTMLElement>(".chappa-row-submenu")) {
      sub.classList.remove("open");
    }
  }

  private hideAgentMenu(): void {
    this.closeAgentSubmenus();
    this.agentMenu.textContent = "";
    this.agentMenu.style.display = "none";
  }

  /** Open one of the agent menu's submenus, filled for the current row. */
  private openAgentSubmenu(action: "level" | "add", sub: HTMLElement): void {
    this.closeAgentSubmenus();
    sub.textContent = "";
    const { rec, entry } = this.agentMenuTarget();
    if (action === "level") {
      if (!rec?.agent) return;
      const recordId = rec.recordId;
      this.fillLevelSubmenu(sub, rec.agent.notificationLevel, this.projectDefaultLevel(rec.projectId), (level) =>
        this.chooseAgentLevel(recordId, level),
      );
    } else {
      this.fillAgentAddSubmenu(sub, this.agentProjectOf(rec, entry));
    }
    sub.classList.add("open");
  }

  /**
   * `Add ▸` for an agent row: what the row's own scope can add from its
   * section headers. A project agent offers that project's Command… (the
   * project command editor; off while the project is closed or its
   * chappa.yml fails to load), Terminal (a shell in the project) and
   * Agent ▸ (spawned into the project); a workspace agent offers the
   * workspace command editor, a workspace shell and the workspace AGENTS
   * spawner's pick. Either way a spawned agent is a root, not a child.
   */
  private fillAgentAddSubmenu(sub: HTMLElement, projectId: number | null): void {
    const add = (label: string, cls: string, run: () => void, disabledWhy: string | null = null): void => {
      const btn = this.rowMenuItem(label, sub);
      btn.classList.add(cls);
      btn.disabled = disabledWhy !== null;
      btn.title = disabledWhy ?? "";
      btn.addEventListener("click", () => {
        this.hideAgentMenu();
        run();
      });
    };
    if (projectId !== null) {
      const state = this.openProjects.get(projectId);
      const why = !state
        ? "open the project to add a command"
        : state.ymlError
          ? `editing disabled: ${state.ymlError}`
          : null;
      add("Command…", "chappa-agent-add-command", () => void this.onAddCommand(projectId), why);
      add("Terminal", "chappa-agent-add-terminal", () => {
        void this.newShell(this.projects.get(projectId)?.path, undefined, projectId);
      });
    } else {
      add("Command…", "chappa-agent-add-command", () => void this.addWorkspaceCommand());
      add("Terminal", "chappa-agent-add-terminal", () => void this.newShell());
    }
    const [, agents] = this.rowSubmenuPair("Agent ▸", "chappa-agent-add-agent", sub, (s) => {
      s.classList.add("open");
      this.fillAgentToolsSubmenu(s, projectId);
      // The tool list loads lazily; refill once it is fresh.
      void this.agentTools.load().then(() => {
        if (s.classList.contains("open")) this.fillAgentToolsSubmenu(s, projectId);
      });
    });
    agents.dataset.action = "add-agent";
  }

  /** The ENABLED agent tools as menu rows; a pick spawns into the row's
   *  project (a workspace row takes the workspace spawner's path). */
  private fillAgentToolsSubmenu(sub: HTMLElement, projectId: number | null): void {
    sub.textContent = "";
    const tools = this.agentTools.enabled();
    for (const tool of tools) {
      const btn = this.rowMenuItem(tool.model ? `${tool.name} · ${tool.model}` : tool.name, sub);
      btn.dataset.toolId = String(tool.id);
      btn.addEventListener("click", () => {
        this.hideAgentMenu();
        if (projectId === null) void this.launchWorkspaceAgent(tool.id);
        else void this.spawnAgent(tool.id, projectId);
      });
    }
    if (tools.length === 0) {
      const btn = this.rowMenuItem("No enabled agent tools", sub);
      btn.disabled = true;
    }
  }

  private onAgentMenuAction(action: AgentMenuAction): void {
    const { rec, termId, entry } = this.agentMenuTarget();
    this.hideAgentMenu();
    switch (action) {
      case "start":
        if (rec) void this.startRecordRow(rec.recordId);
        return;
      case "stop":
        if (termId !== null) void this.closePanel(termId);
        return;
      case "restart":
        if (rec && termId !== null) void this.restartAgent(rec.recordId, termId);
        return;
      case "favorite":
        if (rec?.agent) this.writeAgentRecord(rec.recordId, { favorite: !rec.agent.favorite });
        return;
      case "rename":
        if (rec) void this.renameAgent(rec.recordId);
        return;
      case "auto-rename":
        if (rec?.agent) this.writeAgentRecord(rec.recordId, { disable_auto_rename: !rec.agent.disableAutoRename });
        return;
      case "dismiss":
        if (termId !== null && entry) {
          this.entries.set(termId, railReducer(entry, { type: "activate" }));
          this.renderRail();
        }
        return;
      case "resume":
        if (rec) void this.startRecordRow(rec.recordId, { resume: true });
        return;
      case "review-push":
        if (termId !== null) void this.openPushReview(termId);
        return;
      case "remove":
        if (rec) void this.removeAgent(rec.recordId);
        return;
    }
  }

  /** Restart = stop then start: the live terminal is closed (and awaited —
   *  starting a record whose terminal is still live answers that same
   *  terminal), then the record starts a fresh run in this window. */
  private async restartAgent(recordId: string, termId: number): Promise<void> {
    if (!this.entries.has(termId)) return;
    try {
      await this.api.closeTerminal(termId);
    } catch {
      // Already gone: the start below is what matters.
    }
    this.dropEntry(termId, false);
    await this.startRecordRow(recordId);
  }

  /** Apply `patch` to the record's row state (and its live row's name), as
   *  it will be stored. */
  private applyAgentPatch(recordId: string, patch: ipc.AgentRecordPatchDto): void {
    const rec = this.records.get(recordId);
    if (!rec?.agent) return;
    if (patch.favorite !== undefined) rec.agent.favorite = patch.favorite;
    if (patch.disable_auto_rename !== undefined) rec.agent.disableAutoRename = patch.disable_auto_rename;
    if (patch.notification_level !== undefined) rec.agent.notificationLevel = patch.notification_level;
    if (patch.name !== undefined) {
      rec.name = patch.name;
      const termId = this.liveTermOf(recordId);
      const entry = termId !== null ? this.entries.get(termId) : undefined;
      // The stored name replaces any title the terminal set.
      if (termId !== null && entry) this.entries.set(termId, { ...entry, name: patch.name, title: null });
    }
  }

  /** Optimistic write of an agent record's row state: the row repaints at
   *  once and the previous state comes back if the store refuses. */
  private writeAgentRecord(recordId: string, patch: ipc.AgentRecordPatchDto): void {
    const rec = this.records.get(recordId);
    if (!rec?.agent) return;
    const undo: ipc.AgentRecordPatchDto = {};
    if (patch.favorite !== undefined) undo.favorite = rec.agent.favorite;
    if (patch.disable_auto_rename !== undefined) undo.disable_auto_rename = rec.agent.disableAutoRename;
    if (patch.notification_level !== undefined) undo.notification_level = rec.agent.notificationLevel;
    if (patch.name !== undefined) undo.name = rec.name;
    const liveId = this.liveTermOf(recordId);
    const prevTitle = liveId !== null ? (this.entries.get(liveId)?.title ?? null) : null;
    this.applyAgentPatch(recordId, patch);
    this.renderRail();
    void this.api.updateAgentRecord(recordId, patch).catch(async (err) => {
      this.applyAgentPatch(recordId, undo);
      const termId = this.liveTermOf(recordId);
      const cur = termId !== null ? this.entries.get(termId) : undefined;
      if (undo.name !== undefined && termId !== null && cur) this.entries.set(termId, { ...cur, title: prevTitle });
      this.renderRail();
      await this.showError(`Could not update agent: ${err}`);
    });
  }

  /** A notification-level pick; null = Inherit (the override is cleared). */
  private chooseAgentLevel(recordId: string, level: Level | null): void {
    this.hideAgentMenu();
    this.writeAgentRecord(recordId, { notification_level: level });
  }

  /** `Rename agent…`: the new name goes to the record and the row, and a
   *  manual name turns automatic renaming off — otherwise the next title the
   *  agent sets would replace it. A blank or unchanged answer does nothing. */
  private async renameAgent(recordId: string): Promise<void> {
    const rec = this.records.get(recordId);
    if (!rec) return;
    const answer = await this.ask(`rename-agent:${recordId}`, () => this.promptAgentName(rec.name));
    if (answer === null) return;
    const name = answer.trim();
    const current = this.records.get(recordId);
    if (!current || name === "" || name === current.name) return;
    this.writeAgentRecord(recordId, { name, disable_auto_rename: true });
  }

  /** `Remove agent`: confirm, then remove the record and its history (the
   *  backend closes a live terminal first). The row goes; it does not turn
   *  back into a stopped row. */
  private async removeAgent(recordId: string): Promise<void> {
    const rec = this.records.get(recordId);
    if (!rec) return;
    const liveId = this.liveTermOf(recordId);
    const running = liveId !== null && isLive(this.entries.get(liveId)?.status ?? "stopped");
    const ok = await this.ask(`remove-agent:${recordId}`, () => this.confirmRemoveAgent(rec.name, running));
    if (ok !== true) return;
    try {
      await this.api.removeRecord(recordId);
    } catch (err) {
      await this.showError(`Could not remove agent: ${err}`);
      return;
    }
    this.forgetRecord(recordId);
  }

  /** Drop a removed record's row: its terminal (if still here) goes without
   *  becoming a stopped row, and a card showing it closes. */
  private forgetRecord(recordId: string): void {
    const rec = this.records.get(recordId);
    if (!rec) return;
    this.records.delete(recordId);
    if (this.paneFor?.kind === "record" && this.paneFor.recordId === recordId) this.hideRecordPane();
    if (rec.termId !== null && this.entries.has(rec.termId)) this.dropEntry(rec.termId, false);
    this.renderRail();
  }
}

/** What a dashboard card key names. A command name may contain `:`, so a
 *  project command's name is everything after its project id. */
type DashTarget =
  | { kind: "cmd"; projectId: number; name: string }
  | { kind: "ws"; name: string }
  | { kind: "rec"; recordId: string }
  | { kind: "term"; termId: number };

function parseDashKey(key: string): DashTarget | null {
  const cmd = /^cmd:(\d+):([\s\S]*)$/.exec(key);
  if (cmd) return { kind: "cmd", projectId: Number(cmd[1]), name: cmd[2] };
  if (key.startsWith("ws:")) return { kind: "ws", name: key.slice(3) };
  if (key.startsWith("rec:")) return { kind: "rec", recordId: key.slice(4) };
  const term = /^term:(\d+)$/.exec(key);
  if (term) return { kind: "term", termId: Number(term[1]) };
  return null;
}

/** The editor's initial form from a row. */
function formFromRow(row: ProcessRow): CommandForm {
  return {
    name: row.name,
    command: row.command,
    workingDir: row.workingDir ?? "",
    autoStart: row.autoStart,
    autoRestart: row.autoRestart,
    restartWhenChanged: [...row.restartWhenChanged],
    env: Object.entries(row.env),
    notify: row.notify ?? null,
    ...(row.masked?.length ? { masked: [...row.masked] } : {}),
  };
}

/** The wire definition from a form. `env` stays an ordered pair
 *  list all the way to Rust — an object would be alphabetized by serde_json
 *  before IndexMap ever saw it. */
function defFromForm(form: CommandForm): ipc.ProcessDefDto {
  return {
    name: form.name,
    command: form.command,
    workingDir: form.workingDir === "" ? null : form.workingDir,
    autoStart: form.autoStart,
    autoRestart: form.autoRestart,
    restartWhenChanged: form.restartWhenChanged,
    env: form.env.map(([k, v]) => [k, v]),
    ...(form.notify !== undefined ? { notify: form.notify } : {}),
  };
}

/** A workspace-command row from a stored DTO. */
function wsRowFromDto(dto: ipc.WorkspaceCommandDto): WorkspaceCommandRow {
  return {
    name: dto.name,
    command: dto.command,
    status: (dto.status as RailStatus) ?? "stopped",
    autoStart: dto.autoStart,
    autoRestart: dto.autoRestart,
    restartWhenChanged: [...dto.restartWhenChanged],
    workingDir: dto.workingDir ?? null,
    env: dto.env,
    masked: dto.masked ?? [],
    exitCode: dto.exitCode,
    termId: dto.termId,
    recordId: dto.recordId ?? null,
    lastRun: dto.lastRun ?? null,
    group: dto.group ?? "app",
    runnable: dto.runnable ?? true,
    notify: dto.notify ?? null,
    panel: null,
    host: null,
    el: null,
    pill: null,
    startBtn: null,
    stopBtn: null,
    restartBtn: null,
  };
}

/** A stored agent, shell or source-job record as its row. Nothing is
 *  attached until a live terminal (list_terminals / term://created) binds
 *  to it. */
function recordRowFromDto(r: ipc.RecordDto): RecordRow {
  const status = r.status as RailStatus;
  return {
    recordId: r.record_id,
    kind: r.kind === "agent" ? "agent" : r.kind === "job" ? "job" : "terminal",
    name: r.name,
    projectId: r.project_id,
    // Shown only while nothing is attached, when "running" cannot be true.
    status: isLive(status) ? "stopped" : status,
    termId: null,
    lastRun: r.last_run,
    lastTitle: r.last_run?.title ?? null,
    savedSession: r.resume_session ?? null,
    agent: r.agent
      ? {
          toolId: r.agent.tool_id,
          parentRecordId: r.agent.parent_record_id,
          favorite: r.agent.favorite ?? false,
          disableAutoRename: r.agent.disable_auto_rename ?? false,
          notificationLevel: r.agent.notification_level ?? null,
        }
      : null,
    terminal: r.terminal ? { shellProfile: r.terminal.shell_profile, cwd: r.terminal.cwd } : null,
    job: r.job
      ? {
          sourceId: r.job.source_id,
          sourceLabel: r.job.source_label,
          actionLabel: r.job.action_label || r.job.action_id,
          jobId: r.job.job_id,
        }
      : null,
    starting: false,
  };
}

/** The editor's initial form from a workspace-command row. */
function wsFormFromRow(row: WorkspaceCommandRow): CommandForm {
  return {
    name: row.name,
    command: row.command,
    workingDir: row.workingDir ?? "",
    autoStart: row.autoStart,
    autoRestart: row.autoRestart,
    restartWhenChanged: [...row.restartWhenChanged],
    env: Object.entries(row.env),
    notify: row.notify ?? null,
    ...(row.masked?.length ? { masked: [...row.masked] } : {}),
  };
}
