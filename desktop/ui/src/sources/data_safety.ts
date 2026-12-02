// Data safety in the views: which Work rows a stack's data-safety block
// covers, and the "held" marker of an agent whose deliveries wait. Pure (no DOM, no ipc).
//
// Rust enforces the block (no agent starts in a covered folder, deliveries to
// running agents there are held) and sends what is in force through
// `data_safety_state` / `term://data-safety`. The webview only shows it:
//  - the Work row of the bound item (or any row whose folder is covered) gets
//    a `bad` badge "agents blocked — data safety", and its detail a banner
//    that leads to Environment, where the block is acknowledged;
//  - the block itself is shown and acknowledged in Environment (its tab
//    carries the alert dot); Needs you does not list it;
//  - an agent row with held deliveries says how many ("held: 2 messages").
// The agent buttons themselves are disabled by Rust's verdict, with the
// reason as their tooltip, like any other disabled action.

import type * as ipc from "../ipc";
import type { Chip } from "./prs_model";

export const EMPTY_DATA_SAFETY: ipc.DataSafetyStateDto = { blocks: [], agents: [], held: [] };

/** The badge a covered Work row wears, per check. */
export const BLOCKED_BADGE_TEXT = "agents blocked — data safety";
export const SECRETS_BADGE_TEXT = "agents blocked — possible secrets";

/** Whether a block is the stack's secret scan (else its data safety). */
export function isSecretBlock(b: { kind?: ipc.AgentBlockKind }): boolean {
  return b.kind === "secretScan";
}

function badgeText(b: ipc.DataSafetyBlockDto): string {
  return isSecretBlock(b) ? SECRETS_BADGE_TEXT : BLOCKED_BADGE_TEXT;
}

/** A folder for comparison: forward slashes, no trailing slash, no Windows
 *  verbatim prefix, and lowercase when it is a Windows path (Rust compares
 *  those ignoring case; this only decides which rows wear a badge). */
export function normFolder(path: string): string {
  let p = path.replace(/^\\\\\?\\/, "").replace(/\\/g, "/");
  while (p.length > 1 && p.endsWith("/")) p = p.slice(0, -1);
  return /^[a-z]:/i.test(p) ? p.toLowerCase() : p;
}

/** `child` is `root` or below it, by whole path parts. */
export function folderInside(root: string, child: string): boolean {
  const r = normFolder(root);
  const c = normFolder(child);
  return c === r || c.startsWith(r.endsWith("/") ? r : `${r}/`);
}

/** What a Work row needs for the match. */
export interface RowRef {
  key: string;
  folder: string | null;
  owner: { manifestId: string } | null;
  ownerRef: { source: string; key: string } | null;
}

/** The block covering a Work row: the one bound to its item (by the owning
 *  source's manifest id and the key), else one naming its folder or a folder
 *  above it. Null when none does. */
export function blockForRow(row: RowRef, blocks: readonly ipc.DataSafetyBlockDto[]): ipc.DataSafetyBlockDto | null {
  const source = row.owner?.manifestId ?? row.ownerRef?.source ?? null;
  const key = row.ownerRef?.key ?? row.key;
  for (const b of blocks) {
    if (b.bound && b.bound.source !== null && b.bound.source === source && b.bound.key === key) return b;
  }
  if (row.folder) {
    for (const b of blocks) if (b.folders.some((f) => folderInside(f, row.folder!))) return b;
  }
  return null;
}

/** Mark the rows a block covers: each gets `dataSafety` (the block, or
 *  null) and, when covered, the badge after its own. In place: the model's
 *  groups hold the same row objects. */
export function markDataSafety(
  rows: (RowRef & { badges: Chip[]; dataSafety?: ipc.DataSafetyBlockDto | null })[],
  blocks: readonly ipc.DataSafetyBlockDto[],
): void {
  for (const row of rows) {
    const block = blockForRow(row, blocks);
    row.dataSafety = block;
    if (block && !row.badges.some((b) => b.text === badgeText(block))) row.badges = [...row.badges, blockedBadge(block)];
  }
}

/** The row's badge for a block: the reason is its tooltip. */
export function blockedBadge(block: ipc.DataSafetyBlockDto): Chip {
  return { text: badgeText(block), tone: "bad", title: block.reason };
}

/** The item panel's banner for a block. */
export function blockedBanner(block: ipc.DataSafetyBlockDto): { title: string; lines: string[] } {
  if (isSecretBlock(block)) {
    return {
      title: `Agents are blocked here: the secret scan of ${block.instance} found possible secrets or did not finish`,
      lines: [block.reason, "No new agent starts in this item's folders until the scan is clean or acknowledged in Environment."],
    };
  }
  return {
    title: `Agents are blocked here: the data on ${block.instance} may be real`,
    lines: [block.reason, "No new agent starts in this item's folders until the check is clean or acknowledged in Environment."],
  };
}

/** "held: 1 message" / "held: 3 messages". */
export function heldText(count: number): string {
  return `held: ${count} message${count === 1 ? "" : "s"}`;
}

/** How many deliveries are held for a pane. */
export function heldCount(state: ipc.DataSafetyStateDto, termId: number): number {
  return state.held.find((h) => h.termId === termId)?.count ?? 0;
}

/** The deliveries held for a pane, oldest first. */
export function heldEntries(state: ipc.DataSafetyStateDto, termId: number): ipc.HeldEntryDto[] {
  return (state.heldItems ?? []).filter((h) => h.pane === termId);
}

/** The held marker's tooltip: why messages to this pane wait. */
export function heldTitle(entries: ipc.HeldEntryDto[]): string {
  const screen = entries.some((h) => h.kind === "screen");
  const draft = entries.some((h) => h.kind === "draft");
  const safety = entries.some((h) => h.kind === "data-safety");
  const parts: string[] = [];
  if (draft) {
    parts.push(
      "A message waits because you have typed text into this pane and not sent it: automation never types into your line. It goes once you send or clear your line.",
    );
  }
  if (screen) {
    parts.push("An agent's message waits because a question is on this pane's screen: an agent may not answer it for you.");
  }
  if (safety || (!screen && !draft)) {
    parts.push("Messages to this agent are held: the data next to its folder may be real. They are delivered once the block clears in Environment.");
  }
  parts.push("Click to release or drop them.");
  return parts.join(" ");
}

/** The marker a pane shows while automated input waits on the person's
 *  unsent line. */
export const DRAFT_WAIT_TEXT = "message waiting — finish or clear your line";

/** Whether something automated waits for the person's line in pane
 *  `termId` (the pane then shows {@link DRAFT_WAIT_TEXT}). */
export function waitsOnDraft(state: ipc.DataSafetyStateDto, termId: number): boolean {
  return heldEntries(state, termId).some((h) => h.kind === "draft");
}

/** The question shown for one held delivery. */
export function heldQuestion(entry: ipc.HeldEntryDto): string {
  const from = entry.from.startsWith("agent:") ? `agent process ${entry.from.slice(6)}` : entry.from;
  const text = entry.firstLine === "" ? "(an empty line: Enter alone)" : `“${entry.firstLine}”`;
  return `A message from ${from} is held for this pane:\n\n${text}\n\n${entry.reason}\n\nRelease it to type it into the pane now, or drop it.`;
}
