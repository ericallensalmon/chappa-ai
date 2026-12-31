// The Needs you view's model, and the rules for when a source's news becomes
// a notification. Pure (no DOM, no ipc).
//
// Needs you is built by the app, not served by any one source. Its rows:
//  - calls to outside services waiting for the person's approval in the
//    credential broker (the same list the waiting pill counts), read by
//    their sentence, never by the raw command; a click opens that call's
//    approval window, as its notification does, and nothing opens it unasked;
//  - contained agents asking the person to commit and push their work: one
//    row each, its click (and its "Review and push") opening the review page;
//  - notices a source raises that ask the person to act (they carry an
//    action, or point to a settings page): one row each while the source
//    still lists it, always under the source's name;
//  - folders where an agent's spawn was refused because what their agent
//    settings run on their own is not trusted: one row each, with Review
//    (the folder's trust prompt);
//  - terminals and agents that want the user: the attention the rail and the
//    dashboard already derive (an agent waiting or a program reporting
//    `blocked` outranks a bell; `done` / `failed` sit at bell rank until the
//    row is viewed), handed in as the rail computed it, never re-derived;
//  - Work items with an approval pending, or whose current status may only be
//    left by a human;
//  - PRs that need the user (`attentionOf` in the PRs model: my PRs in
//    action / draft / ready, reviews the author answered, required
//    reviews not yet voted, and then threads of mine another reviewer
//    answered; my PRs waiting on reviewers are shown folded,
//    not counted; optional and team-only reviews never appear);
//  - the attention items sources serve, grouped under their own headings;
//  - project and workspace files that are not loaded (nothing from them runs
//    until they are fixed), first, each with Open file;
//  - automation gates: one entry per gate, one section per automation run
//    that waits (built by `automation/gates.ts`), each opening the run.
// The stack's own state (components in a red state, data-safety blocks, the
// relay's firewall findings, its banners) is not listed here: it lives in
// Environment, whose tab carries the alert dot, so this page holds only
// what waits on a decision of the person.
// Work items, terminals and pull requests always have their section (with
// a line saying nothing waits) while their view is in play, so an empty
// section reads as "checked, nothing", not as "missing".
// The rail badge counts the rows that wait on a decision: broker calls
// waiting, agents waiting and programs blocked, Work approvals, PRs and
// source attention. A
// terminal at bell rank (a bell, or a program that reported done / failed)
// is listed but not counted: a stray `\a` should not keep a number on the
// rail.

import { agentFilesSection, type AgentFilesRow } from "../agent_files";
import { postureWarningsSection, type PostureWarningRow } from "../agent_posture";
import { projectEnvironmentsSection, type ProjectEnvironmentRow } from "../project_environments";
import { attentionText, type CardAttention } from "../dashboard";
import { NOT_LOADED, shortReason, whereText } from "../file_problems";
import type * as ipc from "../ipc";
import { SETTINGS_PAGE_LABEL, asksToAct, noticeFrom, noticeSettings, type NoticeSettingsPage } from "../notices";
import { visibleText } from "../visible";
import { environmentNews } from "./environment_model";
import { prCopyId, type CopyData } from "./copy_menu";
import {
  itemsOf,
  oneLine,
  prsNeedingYou,
  readFreshness,
  restatesChips,
  summarizeFreshness,
  wrongContract,
  type Chip,
  type FreshnessSummary,
  type NeedsUpdate,
  type PrRow,
  type PrsModel,
  type Tone,
  type ViewPayload,
} from "./prs_model";

/** A terminal or agent row the rail says wants the user. */
export interface TerminalAttention {
  /** Stable while the row lives (`cmd:<project>:<name>` / `term:<id>`). */
  key: string;
  name: string;
  /** The owning project's name, or null for the workspace. */
  project: string | null;
  attention: Exclude<CardAttention, null>;
  programStatus: ipc.ProgramStatus | null;
}

/** One source's actions for a row: `source_actions(sourceId, view, key)`. */
export interface ActionTarget {
  sourceId: string;
  sourceLabel: string;
  view: string;
  /** The item's key; null for the view's (or page's) own actions. */
  key: string | null;
  /** Set when the actions are `sourceId`'s item actions on the row `key`
   *  of this OTHER source (a "Start work" on a tracker's row). */
  owner?: string;
}

/** Where an attention item's title leads. An automation gate leads to its
 *  run's page (`key` is the run id); a source's item never leads there. */
export type Opens = { view: "work" | "prs" | "environment" | "automation"; key: string } | { url: string } | null;

export interface NeedsYouRow {
  /** Stable across polls: `term:…`, `work:<source>|<key>`, `pr:<id>`,
   *  `env:<source>|<component id>`, `att:<source>|<id>`. */
  id: string;
  kind: "terminal" | "work" | "pr" | "environment" | "attention" | "broker" | "push" | "tools" | "agentFiles" | "projectEnvironment" | "notice" | "gate" | "posture";
  /** Leads with the item or process name; markdown links stripped. */
  title: string;
  /** Before the title in its own column: a PR's number, an item's key. */
  lead?: string;
  detail: string;
  /** Why it is here, as one small chip at the row's end (the detail line
   *  never says it again). */
  badge?: Chip;
  tone: Tone;
  /** A folded row: listed under its section's fold, not counted. */
  folded: boolean;
  /** Counted in the rail badge: false for folded rows and for terminals at
   *  bell rank, which are listed but do not wait on a decision. */
  counted: boolean;
  /** The source the row came from (null for terminals); a link it opens is
   *  checked against this source's trusted hosts. */
  sourceId: string | null;
  sourceLabel: string | null;
  /** Where its actions are read from: each run against its own source;
   *  `only` draws just those ids of the target's list. */
  actions: (ActionTarget & { only?: readonly string[] })[];
  /** Terminal rows: the rail key a click selects. */
  terminalKey?: string;
  /** Broker rows: the waiting call a click opens the approval window for. */
  brokerAsk?: string;
  opens: Opens;
  /** An app-side action (not a source's), drawn as one button. */
  local?: { label: string; run: () => void };
  /** What the row's copy menu offers: the item's key (a work item), its
   *  `repo#number` (a PR) or its `id` (an attention item), its title and
   *  its link. Absent: nothing to copy (terminals). */
  copy?: CopyData;
}

export interface NeedsYouSection {
  id: string;
  title: string;
  rows: NeedsYouRow[];
  /** Shown when the section has no rows (a standing section). */
  empty?: string;
}

export interface NeedsYouModel {
  sections: NeedsYouSection[];
  /** The counted rows: the rail badge. */
  count: number;
  freshness: FreshnessSummary;
  needsUpdate: NeedsUpdate[];
}

export interface NeedsYouInput {
  terminals: TerminalAttention[];
  /** The `work` payloads of the trusted sources serving it. */
  work: ViewPayload[];
  /** The merged PRs model, or null when the PRs view is not in play. */
  prs: PrsModel | null;
  /** The `attention` payloads of the trusted sources serving it. */
  attention: ViewPayload[];
  needsUpdate?: NeedsUpdate[];
  /** Terminals and agents have their section (empty or not); false for a
   *  page narrowed to one source. Default true. */
  terminalsSection?: boolean;
  /** Agent settings files git would commit, with the app's own action. */
  agentSettings?: AgentSettingsWarning[];
  /** The broker's calls waiting for the person (the waiting pill's list). */
  brokerAsks?: readonly ipc.BrokerPendingDto[];
  /** Project and workspace files that are not loaded. */
  fileProblems?: FileProblemRow[];
  /** Agents asking the person to review and push their work. */
  pushReviews?: readonly PushReviewRow[];
  /** Agent tools agents proposed. */
  toolProposals?: readonly ToolProposalRow[];
  /** Automations waiting for the person's approval, and agents' proposals. */
  automationApprovals?: readonly AutomationApprovalRow[];
  /** Folders whose agent settings refused an agent's spawn. */
  agentFiles?: readonly AgentFilesRow[];
  /** Agent setups whose posture changed between two starts. */
  postureWarnings?: readonly PostureWarningRow[];
  /** Project environments that wait for the person (a failed verify, a
   *  proposed update, a credential the broker cannot serve). */
  projectEnvironments?: readonly ProjectEnvironmentRow[];
  /** The active notices (only those asking the person to act are listed). */
  notices?: readonly ipc.NoticeDto[];
  /** The automation gates, one section per automation run that waits
   *  (`gateSections`). */
  automationGates?: readonly NeedsYouSection[];
  /** The periods automation could not run, with "Run now" (`missedSection`):
   *  listed first. */
  automationMissed?: NeedsYouSection | null;
  /** Opens a settings page a notice points to. */
  openSettings?: (page: NoticeSettingsPage) => void;
}

const NOTICE_BADGE: Record<ipc.NoticeDto["level"], Chip> = {
  error: { text: "error", tone: "bad" },
  warn: { text: "warning", tone: "warn" },
  info: { text: "notice", tone: "info" },
};

/** The section for notices that ask the person to act: one counted row
 *  each, its detail line starting with who raised it, its action read from
 *  the source (just that one), and the way to the settings page it points
 *  to in the app's own words. */
export function noticesSection(
  notices: readonly ipc.NoticeDto[],
  openSettings?: (page: NoticeSettingsPage) => void,
): NeedsYouSection | null {
  const asks = notices.filter(asksToAct);
  if (!asks.length) return null;
  return {
    id: "notices",
    title: "Notices from sources",
    rows: asks.map((n) => {
      const page = noticeSettings(n);
      const badge = NOTICE_BADGE[n.level] ?? NOTICE_BADGE.info;
      return {
        id: `notice:${n.uid}`,
        kind: "notice" as const,
        title: visibleText(n.title),
        detail: [noticeFrom(n), n.detail ? visibleText(firstLine(n.detail)) : null].filter(Boolean).join(" · "),
        badge,
        tone: badge.tone,
        folded: false,
        counted: true,
        sourceId: n.sourceId,
        sourceLabel: n.sourceLabel,
        actions: n.action && n.sourceId
          ? [{ sourceId: n.sourceId, sourceLabel: n.sourceLabel, view: "notices", key: n.id, only: [n.action.id] }]
          : [],
        opens: null,
        ...(page && openSettings ? { local: { label: SETTINGS_PAGE_LABEL[page], run: () => openSettings(page) } } : {}),
        copy: { id: n.id, title: n.title, url: null },
      };
    }),
  };
}

/** One agent's ask to review and push its work, as Needs you lists it. */
export interface PushReviewRow {
  ask: ipc.PushReviewAskDto;
  /** The agent's project's name, or null. */
  project: string | null;
  /** Opens the review page for the agent. */
  open: () => void;
}

/** The section for agents asking to have their work committed and pushed:
 *  one counted row each, leading with the agent, the branch and remote the
 *  app recorded, and the message it proposes (its own words, made visible
 *  character for character). */
export function pushReviewSection(rows: readonly PushReviewRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "push-reviews",
    title: "Work to review and push",
    rows: rows.map((r) => ({
      id: `push:${r.ask.id}`,
      kind: "push",
      title: `${visibleText(r.ask.agent)} asks to push ${visibleText(r.ask.branch)}`,
      detail: [
        r.project ? `project ${visibleText(r.project)}` : null,
        `to ${visibleText(r.ask.remote)}`,
        `"${visibleText(firstLine(r.ask.message))}"`,
        `waiting ${waitedText(r.ask.ageSecs)}`,
      ]
        .filter(Boolean)
        .join(" · "),
      badge: { text: "review", tone: "warn" },
      tone: "warn",
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      local: { label: "Review and push", run: r.open },
    })),
  };
}

/** One agent's proposal of agent tools, as Needs you lists it. */
export interface ToolProposalRow {
  ask: ipc.ToolProposalAskDto;
  /** Opens its review page. */
  open: () => void;
}

/** The section for agent tools agents proposed: one counted row per
 *  proposal, with the tools' names and the agent's reason (its own words,
 *  made visible character for character). */
export function toolProposalSection(rows: readonly ToolProposalRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "tool-proposals",
    title: "Agent tools to review",
    rows: rows.map((r) => ({
      id: `tools:${r.ask.id}`,
      kind: "tools",
      title: `${visibleText(r.ask.agent)} proposes ${r.ask.tools.length === 1 ? "an agent tool" : `${r.ask.tools.length} agent tools`}`,
      detail: [
        r.ask.tools.map((t) => visibleText(t)).join(", "),
        r.ask.reason ? `"${visibleText(firstLine(r.ask.reason))}"` : null,
        `waiting ${waitedText(r.ask.ageSecs)}`,
      ]
        .filter(Boolean)
        .join(" · "),
      badge: { text: "review", tone: "warn" },
      tone: "warn",
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      local: { label: "Review", run: r.open },
    })),
  };
}

/** One automation waiting for approval: a stored one that is new, changed
 *  or not approvable as it is, or an agent's proposal. */
export type AutomationApprovalRow =
  | { stored: ipc.AutomationListedDto; open: () => void }
  | { proposal: ipc.AutomationProposalAskDto; open: () => void };

/** The section for automations to approve: one counted row each. Nothing in
 *  it runs until the person approves it with the key on its page. */
export function automationApprovalSection(rows: readonly AutomationApprovalRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "automation-approvals",
    title: "Automations to approve",
    rows: rows.map((r): NeedsYouRow => {
      let id: string;
      let title: string;
      let detail: string;
      if ("proposal" in r) {
        const p = r.proposal;
        id = `automation-proposal:${p.id}`;
        title = `${visibleText(p.agent)} proposes the automation ${visibleText(p.label ?? p.automationId)}`;
        detail = [p.reason ? `"${visibleText(firstLine(p.reason))}"` : null, `waiting ${waitedText(p.ageSecs)}`].filter(Boolean).join(" · ");
      } else {
        const a = r.stored;
        id = `automation:${a.id}`;
        const name = visibleText(a.label ?? a.id);
        title =
          a.standing === "changed"
            ? `${name} changed since you approved it`
            : a.standing === "problem"
              ? `${name} cannot be approved as it is`
              : `${name} is new and inert until you approve it`;
        detail = [visibleText(a.file), a.problems[0] ? visibleText(a.problems[0]) : null].filter(Boolean).join(" · ");
      }
      return {
        id,
        kind: "tools" as const,
        title,
        detail,
        badge: { text: "review", tone: "warn" as const },
        tone: "warn" as const,
        folded: false,
        counted: true,
        sourceId: null,
        sourceLabel: null,
        actions: [],
        opens: null,
        local: { label: "Review", run: r.open },
      };
    }),
  };
}

/** A commit message's subject line. */
function firstLine(text: string): string {
  const end = text.search(/\r?\n/);
  return end < 0 ? text : text.slice(0, end);
}

/** "just now", "2 min", "1 h 5 min". */
export function waitedText(secs: number): string {
  const m = Math.floor(Math.max(0, secs) / 60);
  if (m < 1) return "just now";
  if (m < 60) return `${m} min`;
  return `${Math.floor(m / 60)} h${m % 60 ? ` ${m % 60} min` : ""}`;
}

/** The section for broker calls waiting for the person: one row each, its
 *  title the call's sentence (what the rule or the app says it does, made
 *  visible character for character: these words come from a project file or
 *  an agent's call, and must read as what they are), who asks, through which
 *  service and how long it has waited. The exact command is in the approval
 *  window the row opens. */
export function brokerSection(asks: readonly ipc.BrokerPendingDto[]): NeedsYouSection | null {
  if (!asks.length) return null;
  return {
    id: "broker",
    title: "Calls waiting for your approval",
    rows: asks.map((a) => ({
      id: `broker:${a.id}`,
      kind: "broker",
      title: visibleText(a.say),
      detail: [
        visibleText(a.actor.label),
        a.actor.project ? `project ${visibleText(a.actor.project)}` : null,
        `through ${visibleText(a.service)}`,
        `waiting ${waitedText(a.ageSecs)}`,
      ].filter(Boolean).join(" · "),
      badge: { text: a.guess ? "not in the policy" : "approval", tone: a.highlight || a.guess ? "bad" : "warn" },
      tone: a.highlight ? "bad" : "warn",
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      brokerAsk: a.id,
    })),
  };
}

/** A file that is not loaded, as Needs you lists it. */
export interface FileProblemRow {
  /** Stable while the file is listed: `project:<id>` or `workspace`. */
  key: string;
  /** Whose file it is: "The workspace file", "chappa.yml of web". */
  label: string;
  problem: ipc.FileProblemDto;
  /** Opens the file at its line. */
  open?: () => void;
}

/** The section for files that are not loaded: one counted row each, bad
 *  tone, with Open file. */
export function fileProblemsSection(rows: FileProblemRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "file-problems",
    title: "Files not loaded",
    rows: rows.map((r) => ({
      id: `file:${r.key}`,
      kind: "attention",
      title: r.label,
      detail: `${whereText(r.problem)}: ${shortReason(r.problem)}`,
      badge: { text: "not loaded", tone: "bad", title: NOT_LOADED },
      tone: "bad",
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      ...(r.open ? { local: { label: "Open file", run: r.open } } : {}),
    })),
  };
}

/** One agent settings file warning as Needs you lists it. */
export interface AgentSettingsWarning {
  projectRoot: string;
  file: ipc.AgentSettingsFileDto;
  /** "Add to .gitignore" (absent for a tracked file, which needs a person). */
  addToGitignore?: () => void;
}

/** The standing warnings as the app keeps them, by file path, each with
 *  "Add to .gitignore" when the file is not tracked and inside its project
 *  (`add` runs the confirm-gated action). Replaces whatever was listed:
 *  the app's list is the one truth, so a resolved warning goes away. */
export function standingAgentSettings(
  all: ipc.AgentSettingsWarningDto[],
  add: (projectRoot: string, path: string, line: string) => void,
): Map<string, AgentSettingsWarning> {
  const out = new Map<string, AgentSettingsWarning>();
  for (const w of all) {
    const warning: AgentSettingsWarning = { projectRoot: w.projectRoot, file: w.file };
    const line = w.file.ignoreLine;
    if (w.file.exposure === "not-ignored" && line) {
      warning.addToGitignore = () => add(w.projectRoot, w.file.path, line);
    }
    out.set(w.file.path, warning);
  }
  return out;
}

/** The section for agent settings files git would commit. A tracked file
 *  is `bad` and has no action: it must come out of the index and its
 *  secrets be rotated, which is not automated. */
export function agentSettingsSection(warnings: AgentSettingsWarning[]): NeedsYouSection | null {
  if (!warnings.length) return null;
  return {
    id: "agent-settings",
    title: "Agent settings files",
    rows: warnings.map((w) => {
      const tracked = w.file.exposure === "tracked";
      return {
        id: `agent-settings:${w.file.path}`,
        kind: "attention",
        title: w.file.path,
        detail: w.file.message,
        tone: tracked ? "bad" : "warn",
        folded: false,
        counted: true,
        sourceId: null,
        sourceLabel: null,
        actions: [],
        opens: null,
        ...(!tracked && w.addToGitignore ? { local: { label: "Add to .gitignore", run: w.addToGitignore } } : {}),
      };
    }),
  };
}

const str = (v: unknown): string | null => (typeof v === "string" ? v : null);
const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;

const SEVERITY_TONE: Record<string, Tone> = { info: "info", warn: "warn", bad: "bad" };

/** A Work item's reason to need the user, or null when it has none.
 *  `detail` is the notification's sentence; the row shows `badge` and the
 *  rest of what it knows (`line`), so the reason is not said twice. */
export function workAttention(raw: unknown): { key: string; name: string; title: string; detail: string; line: string; badge: Chip; url: string | null } | null {
  const item = obj(raw);
  const key = str(item?.key);
  const ls = obj(item?.localStatus);
  if (!item || !key || !ls) return null;
  const name = oneLine(str(item.title) ?? "");
  const title = name ? `${key} ${name}` : key;
  const url = str(item.url);
  const label = oneLine(str(ls.label) ?? str(ls.id) ?? "") || "this status";
  const pending = obj(ls.pendingApproval);
  if (pending && str(pending.to)) {
    const by = str(pending.by);
    const note = str(pending.note);
    const to = oneLine(pending.to as string);
    const detail = `approve the move to ${to}${by ? `, asked by ${by}` : ""}${note ? `: ${oneLine(note)}` : ""}`;
    const line = `${label} → ${to}${by ? `, asked by ${by}` : ""}${note ? `: ${oneLine(note)}` : ""}`;
    return { key, name, title, detail, line, badge: { text: "approval asked", tone: "warn", title: "A move waits for your approval" }, url };
  }
  if (ls.gate === "human-exit") {
    return {
      key,
      name,
      title,
      detail: `${label}: only a person can move it out`,
      line: label,
      badge: { text: "needs a person", tone: "warn", title: "Only a person can move it out of this status" },
      url,
    };
  }
  return null;
}

/** The detail line of a PR notification: where it is and the first reason. */
function prDetail(row: PrRow): string {
  const where = `${row.repo}${row.number}`;
  return row.reasons.length ? `${where} · ${row.reasons[0]}` : where;
}

/** A PR row's muted line: its repo, and the first reason its badge does
 *  not already say. */
function prLine(row: PrRow, badge: Chip | undefined): string {
  const reason = row.reasons.find((r) => !badge || !restatesChips(r, [badge]));
  return [row.repo, reason].filter(Boolean).join(" | ");
}

function readOpens(v: unknown): Opens {
  const o = obj(v);
  if (!o) return null;
  const url = str(o.url);
  if (url) return { url };
  const view = str(o.view);
  const key = str(o.key);
  if (key && (view === "work" || view === "prs" || view === "environment")) return { view, key };
  return null;
}

/** Build the Needs you sections and the badge count. */
export function buildNeedsYou(input: NeedsYouInput): NeedsYouModel {
  const sections: NeedsYouSection[] = [];
  const stale: NeedsUpdate[] = [];
  const noteStale = (s: NeedsUpdate): void => {
    if (!stale.some((x) => x.sourceId === s.sourceId)) stale.push({ sourceId: s.sourceId, sourceLabel: s.sourceLabel });
  };
  for (const s of [...(input.needsUpdate ?? []), ...(input.prs?.needsUpdate ?? [])]) noteStale(s);
  const addStale = (p: ViewPayload): boolean => {
    if (!wrongContract(p.payload)) return false;
    noteStale(p);
    return true;
  };

  if (input.automationMissed?.rows.length) sections.push(input.automationMissed);
  const unloaded = fileProblemsSection(input.fileProblems ?? []);
  if (unloaded) sections.push(unloaded);
  const broker = brokerSection(input.brokerAsks ?? []);
  if (broker) sections.push(broker);
  const pushes = pushReviewSection(input.pushReviews ?? []);
  if (pushes) sections.push(pushes);
  const proposals = toolProposalSection(input.toolProposals ?? []);
  if (proposals) sections.push(proposals);
  for (const gate of input.automationGates ?? []) if (gate.rows.length) sections.push(gate);
  const automations = automationApprovalSection(input.automationApprovals ?? []);
  if (automations) sections.push(automations);
  const agentFiles = agentFilesSection(input.agentFiles ?? []);
  if (agentFiles) sections.push(agentFiles);
  const postures = postureWarningsSection(input.postureWarnings ?? []);
  if (postures) sections.push(postures);
  const environments = projectEnvironmentsSection(input.projectEnvironments ?? []);
  if (environments) sections.push(environments);
  const notices = noticesSection(input.notices ?? [], input.openSettings);
  if (notices) sections.push(notices);

  const settingsFiles = agentSettingsSection(input.agentSettings ?? []);
  if (settingsFiles) sections.push(settingsFiles);

  const workRows: NeedsYouRow[] = [];
  const workUsable = input.work.filter((p) => !addStale(p));
  for (const p of workUsable) {
    for (const raw of itemsOf(p.payload)) {
      const w = workAttention(raw);
      if (!w) continue;
      workRows.push({
        id: `work:${p.sourceId}|${w.key}`,
        kind: "work",
        title: w.name || w.key,
        lead: w.key,
        detail: w.line,
        badge: w.badge,
        tone: "warn",
        folded: false,
        counted: true,
        sourceId: p.sourceId,
        sourceLabel: p.sourceLabel,
        actions: Array.isArray(obj(raw)?.actions) && (obj(raw)!.actions as unknown[]).length > 0
          ? [{ sourceId: p.sourceId, sourceLabel: p.sourceLabel, view: "work", key: w.key }]
          : [],
        opens: w.url ? { url: w.url } : null,
        copy: { id: w.key, title: w.name || null, url: w.url },
      });
    }
  }
  if (workUsable.length || workRows.length) sections.push({ id: "work", title: "Work items", rows: workRows, empty: "No work item is waiting on you." });

  // Terminals and agents: waiting / blocked first, then bell rank, each in
  // the rail's own order.
  const terms = [
    ...input.terminals.filter((t) => t.attention === "agent-waiting"),
    ...input.terminals.filter((t) => t.attention === "badge"),
  ];
  if (terms.length || input.terminalsSection !== false) {
    sections.push({
      id: "terminals",
      title: "Terminals and agents",
      empty: "No terminal or agent is waiting for you.",
      rows: terms.map((t) => ({
        id: `term:${t.key}`,
        kind: "terminal",
        title: t.name,
        detail: t.project ?? "",
        badge: { text: attentionText({ attention: t.attention, programStatus: t.programStatus }), tone: t.attention === "agent-waiting" ? "info" : "warn" },
        tone: t.attention === "agent-waiting" ? "info" : "warn",
        folded: false,
        counted: t.attention === "agent-waiting",
        sourceId: null,
        sourceLabel: null,
        actions: [],
        terminalKey: t.key,
        opens: null,
      })),
    });
  }

  if (input.prs) {
    const { yes, folded } = prsNeedingYou(input.prs);
    const prRow = (r: PrRow, isFolded: boolean): NeedsYouRow => ({
      id: `pr:${r.id}`,
      kind: "pr",
      title: r.title,
      lead: r.number,
      detail: prLine(r, r.status[0]),
      ...(r.status[0] ? { badge: r.status[0] } : {}),
      tone: r.bucket === "action" ? "bad" : isFolded ? "muted" : r.bucket === "otherreplies" ? "info" : "warn",
      folded: isFolded,
      counted: !isFolded,
      sourceId: r.primary.sourceId,
      sourceLabel: r.primary.sourceLabel,
      actions: r.origins
        .filter((o) => o.hasActions)
        .map((o) => ({ sourceId: o.sourceId, sourceLabel: o.sourceLabel, view: "prs", key: o.key })),
      // The PRs view shows it with its reasons and chips; that view is in
      // the rail whenever a PR row is here (a hidden view feeds no rows).
      opens: { view: "prs", key: r.primary.key },
      copy: { id: prCopyId(r.repo, r.number), title: r.title, url: r.url || null },
    });
    const rows = [...yes.map((r) => prRow(r, false)), ...folded.map((r) => prRow(r, true))];
    sections.push({ id: "prs", title: "Pull requests", rows, empty: "No pull request is waiting on you." });
  }

  // Source attention, under each item's own group, groups in first-seen order.
  const attentionUsable = input.attention.filter((p) => !addStale(p));
  const groups = new Map<string, NeedsYouRow[]>();
  for (const p of attentionUsable) {
    for (const raw of itemsOf(p.payload)) {
      const a = obj(raw);
      const id = str(a?.id);
      const title = oneLine(str(a?.title) ?? "");
      if (!a || !id || !title) continue;
      const group = oneLine(str(a.group) ?? "") || "Other";
      const row: NeedsYouRow = {
        id: `att:${p.sourceId}|${id}`,
        kind: "attention",
        title,
        detail: oneLine(str(a.detail) ?? ""),
        tone: SEVERITY_TONE[str(a.severity) ?? ""] ?? "info",
        folded: false,
        counted: true,
        sourceId: p.sourceId,
        sourceLabel: p.sourceLabel,
        actions:
          Array.isArray(a.actions) && a.actions.length > 0
            ? [{ sourceId: p.sourceId, sourceLabel: p.sourceLabel, view: "attention", key: id }]
            : [],
        opens: readOpens(a.opens),
        copy: { id, title, url: str(obj(a.opens)?.url) },
      };
      const at = groups.get(group);
      if (at) at.push(row);
      else groups.set(group, [row]);
    }
  }
  for (const [group, rows] of groups) sections.push({ id: `group:${group}`, title: group, rows });

  const fed = [...workUsable, ...attentionUsable];
  const freshness = summarizeFreshness(fed);
  if (input.prs) {
    freshness.errors.push(...input.prs.freshness.errors);
    freshness.refreshing ||= input.prs.freshness.refreshing;
  }
  const count = sections.reduce((n, s) => n + s.rows.filter((r) => r.counted).length, 0);
  return { sections, count, freshness, needsUpdate: stale };
}

// ---- notification rules ---------------------------------------------------

/** One item a source's poll reports as needing the user. */
export interface NewsItem {
  /** Stable key: a PR's forge/repo/number, an attention item's `id`, a Work
   *  item's `key`. */
  id: string;
  /** What the notification leads with: the item's name. */
  name: string;
  body: string;
}

/** The outcome of one poll of one (source, view). */
export type PollResult =
  | { ok: true; items: NewsItem[]; partial?: boolean }
  | { ok: false };

export interface NewsNotification {
  title: string;
  body: string;
  /** The items it announces (one, or the whole batch of a summary). */
  ids: string[];
}

/** New items in one update at or above this many collapse into one summary. */
export const SUMMARY_AT = 5;

/**
 * Seen-id baselines per (source, view), and what a poll result turns into:
 * - the first successful poll sets the baseline silently;
 * - a failed poll keeps the previous ids (and says nothing);
 * - a partial poll (the source reported errors beside what it served) adds
 *   its ids but forgets none, so an item a failing search dropped does not
 *   announce itself again when the search recovers;
 * - ids not in the baseline are news: one notification each, or one summary
 *   when there are {@link SUMMARY_AT} or more;
 * - a notification leads with the item's name, never the source's label.
 */
export class SeenBaselines {
  private readonly seen = new Map<string, Set<string>>();

  /** Apply one poll result; answers the notifications it warrants. An item
   *  `known` says the user already heard about (another source serving the
   *  same PR) joins the baseline without a notification. */
  update(sourceId: string, view: string, result: PollResult, known: (id: string) => boolean = () => false): NewsNotification[] {
    if (!result.ok) return [];
    const k = `${sourceId}\u001f${view}`;
    const before = this.seen.get(k);
    const ids = new Set(result.items.map((i) => i.id));
    if (!before) {
      this.seen.set(k, ids);
      return [];
    }
    const fresh = result.items.filter(
      (i, at) => !before.has(i.id) && !known(i.id) && result.items.findIndex((j) => j.id === i.id) === at,
    );
    this.seen.set(k, result.partial ? new Set([...before, ...ids]) : ids);
    return newsFor(fresh);
  }

  /** Forget a source (it went away); its next poll is a first one again. */
  forget(sourceId: string): void {
    for (const k of [...this.seen.keys()]) if (k.startsWith(`${sourceId}\u001f`)) this.seen.delete(k);
  }

  /** Whether a source other than `sourceId` already has `id` in its
   *  baseline of `view`. */
  seenElsewhere(view: string, id: string, sourceId: string): boolean {
    for (const [k, ids] of this.seen) {
      const [s, v] = k.split("\u001f");
      if (v === view && s !== sourceId && ids.has(id)) return true;
    }
    return false;
  }

  /** Whether (source, view) has a baseline yet. */
  has(sourceId: string, view: string): boolean {
    return this.seen.has(`${sourceId}\u001f${view}`);
  }
}

/** The notifications for a batch of new items. */
export function newsFor(items: NewsItem[]): NewsNotification[] {
  if (items.length === 0) return [];
  if (items.length >= SUMMARY_AT) {
    const names = items.map((i) => i.name);
    return [
      {
        title: `${names[0]} and ${items.length - 1} more need you`,
        body: names.slice(1, 4).join(", ") + (items.length > 4 ? ", …" : ""),
        ids: items.map((i) => i.id),
      },
    ];
  }
  return items.map((i) => ({ title: i.name, body: i.body, ids: [i.id] }));
}

/** What one source's poll of `view` reports as needing the user, ready for
 *  {@link SeenBaselines.update}. `prs` must be the model of THIS source's
 *  payload alone (ids are per source). A poll the app saw fail (its own
 *  freshness carries an error) or with no payload yet is a failure. */
export function pollResult(view: "work" | "prs" | "attention" | "environment", p: ViewPayload, prs?: PrsModel): PollResult {
  if (p.payload === null || p.payload === undefined || (p.freshness?.errors?.length ?? 0) > 0 || wrongContract(p.payload)) {
    return { ok: false };
  }
  const partial = (readFreshness(obj(p.payload)?.freshness).errors?.length ?? 0) > 0;
  const items: NewsItem[] = [];
  if (view === "work") {
    for (const raw of itemsOf(p.payload)) {
      const w = workAttention(raw);
      if (w) items.push({ id: w.key, name: w.title, body: w.detail });
    }
  } else if (view === "prs") {
    for (const r of prs ? prsNeedingYou(prs).yes : []) items.push({ id: r.id, name: r.title, body: prDetail(r) });
  } else if (view === "environment") {
    // Red components and bad alerts; a recovery or a warning is never news.
    items.push(...environmentNews(p));
  } else {
    for (const raw of itemsOf(p.payload)) {
      const a = obj(raw);
      const id = str(a?.id);
      const title = oneLine(str(a?.title) ?? "");
      if (id && title) items.push({ id, name: title, body: oneLine(str(a?.detail) ?? "") });
    }
  }
  return { ok: true, items, ...(partial ? { partial } : {}) };
}
