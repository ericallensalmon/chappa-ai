// What automation could not do, said plainly: the periods the engine could
// not run (the app closed, stopped, or the machine asleep) with the runs
// they delayed and the run windows they missed, and each run's own hold (its
// window, a changed item waiting for the person). Pure, apart from the
// times read in the local time zone.

import type { NeedsYouRow, NeedsYouSection } from "../sources/needs_you";
import type { Chip } from "../sources/prs_model";
import { visibleText } from "../visible";
import type { AutomationRunDto, MissedCause, MissedNoticeDto } from "./runs_types";

/** The Needs you section holding the notices. */
export const MISSED_SECTION_ID = "automation-missed";

const CAUSE: Record<MissedCause, string> = {
  closed: "the app was closed",
  stopped: "the app stopped without closing",
  slept: "the machine was asleep",
};

export function causeText(cause: MissedCause): string {
  return CAUSE[cause] ?? visibleText(String(cause));
}

const plural = (n: number, one: string, many: string): string => `${n} ${n === 1 ? one : many}`;

/** "23:40", with the day in front when it is not `relativeTo`'s day. */
export function clockText(iso: string, relativeTo?: string): string {
  const t = new Date(iso);
  if (!Number.isFinite(t.getTime())) return visibleText(iso);
  const time = t.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  const other = relativeTo ? new Date(relativeTo) : null;
  if (!other || !Number.isFinite(other.getTime()) || other.toDateString() === t.toDateString()) return time;
  return `${t.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" })} ${time}`;
}

/** "Automation did not run between 23:40 and 06:55 (the machine was
 *  asleep). 4 runs were delayed, 1 run window was missed." */
export function missedText(n: MissedNoticeDto): string {
  const parts: string[] = [];
  if (n.delayed.length) parts.push(`${plural(n.delayed.length, "run was", "runs were")} delayed`);
  if (n.missedWindows) parts.push(`${plural(n.missedWindows, "run window was", "run windows were")} missed`);
  const what = parts.length ? ` ${parts.join(", ")}.` : "";
  return `Automation did not run between ${clockText(n.fromUtc)} and ${clockText(n.toUtc, n.fromUtc)} (${causeText(n.cause)}).${what}`;
}

/** The chip a run shows instead of its state while something holds it or
 *  after a period held it up; null when nothing does. */
export function delayChip(run: Pick<AutomationRunDto, "state" | "delay">): Chip | null {
  const d = run.delay;
  if (!d) return null;
  const queued = run.state === "queued";
  if (queued && d.offer) {
    return { text: "waits for you", tone: "warn", title: "The item changed while an earlier run of it was under way or waited on you. Run now starts this one." };
  }
  const late = d.late;
  const live = run.state === "queued" || run.state === "running" || run.state === "waiting-external";
  if (live && late?.kind === "missed-window") {
    const window = late.windowOpenedUtc && late.windowClosedUtc ? ` (${clockText(late.windowOpenedUtc)}–${clockText(late.windowClosedUtc, late.windowOpenedUtc)})` : "";
    return { text: "missed window", tone: "warn", title: `Its run window${window} passed while ${causeText(late.cause)}.` };
  }
  if (live && late?.kind === "delayed") {
    return { text: "delayed", tone: "warn", title: `Held up between ${clockText(late.fromUtc)} and ${clockText(late.toUtc, late.fromUtc)}: ${causeText(late.cause)}.` };
  }
  if (queued && d.window) {
    const until = d.untilUtc ? `; it starts at ${clockText(d.untilUtc)}` : "";
    return { text: `window ${visibleText(d.window)}`, tone: "muted", title: `Waits for its run window (${visibleText(d.window)})${until}.` };
  }
  return null;
}

/** Whether "Run now" can do something for this run: it is held for its
 *  window or for the person. */
export function canRunNow(run: Pick<AutomationRunDto, "state" | "delay">): boolean {
  return run.state === "queued" && !!run.delay && (run.delay.offer || run.delay.window !== null);
}

export interface MissedActions {
  runNow(gap: number): void;
  dismiss(gap: number): void;
}

/** The notices as the top section of Needs you: one counted row each,
 *  "Run now" on those that still hold runs, a dismissal on the rest. */
export function missedSection(notices: readonly MissedNoticeDto[], act: MissedActions): NeedsYouSection | null {
  if (notices.length === 0) return null;
  return {
    id: MISSED_SECTION_ID,
    title: "Automation could not run",
    rows: notices.map((n): NeedsYouRow => {
      const runs = n.delayed.length + n.missed.length;
      return {
        id: `missed:${n.gap}`,
        kind: "notice",
        title: missedText(n),
        detail: n.held.length ? `${plural(n.held.length, "run waits", "runs wait")} for Run now` : `${plural(runs, "run", "runs")} picked up again on their own`,
        badge: { text: "missed", tone: "warn", title: "Automation did not run for a while" },
        tone: "warn",
        folded: false,
        counted: true,
        sourceId: null,
        sourceLabel: null,
        actions: [],
        opens: null,
        local: n.held.length ? { label: "Run now", run: () => act.runNow(n.gap) } : { label: "Dismiss", run: () => act.dismiss(n.gap) },
      };
    }),
  };
}
