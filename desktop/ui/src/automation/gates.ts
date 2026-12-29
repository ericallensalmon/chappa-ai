// The Needs you sections fed by automation gates: one entry per open gate,
// grouped by automation run (one section per run that waits), each saying
// in one sentence what is asked. The entry opens the run's page, where the
// gate is answered; nothing is answered from the list itself.
//
// The ask, the item's title and the step's label come from automation
// files, items and agent output: they are shown made visible character for
// character, never as markup.

import type { NeedsYouRow, NeedsYouSection } from "../sources/needs_you";
import { waitedText } from "../sources/needs_you";
import { visibleText } from "../visible";
import { openGates, visitLabel } from "./runs_model";
import type { AutomationRunDto } from "./runs_types";

/** The id prefix of the gate sections (one per run). */
export const GATE_SECTION_PREFIX = "automation-run:";

/** A Needs you row id for a gate. */
export const gateRowId = (gateId: string): string => `gate:${gateId}`;

/** The sections for the gates open in `runs`, runs in the order given;
 *  a run with no open gate has none. */
export function gateSections(runs: readonly AutomationRunDto[], now: number): NeedsYouSection[] {
  const out: NeedsYouSection[] = [];
  const seen = new Set<string>();
  for (const run of runs) {
    const gates = openGates(run).filter((g) => !seen.has(g.id) && !!seen.add(g.id));
    if (gates.length === 0) continue;
    const automation = visibleText(run.automationLabel || run.automationId);
    const item = visibleText(run.item.title || run.item.key);
    out.push({
      id: `${GATE_SECTION_PREFIX}${run.id}`,
      title: `${automation}: ${item}`,
      rows: gates.map((g): NeedsYouRow => {
        const opened = Date.parse(g.openedUtc);
        const waited = Number.isFinite(opened) ? waitedText((now - opened) / 1000) : null;
        return {
          id: gateRowId(g.id),
          kind: "gate",
          title: visibleText(g.ask),
          lead: visibleText(run.item.key),
          detail: [visitLabel(run, g.step, g.visit), waited ? `waiting ${waited}` : null].filter(Boolean).join(" · "),
          badge: g.key
            ? { text: "security key", tone: "warn", title: "Answering this needs the security key" }
            : { text: "decision", tone: "warn", title: "The automation run waits for your decision" },
          tone: "warn",
          folded: false,
          counted: true,
          // The run's item names the source: the page narrowed to that
          // source still lists the gate.
          sourceId: run.item.sourceId,
          sourceLabel: null,
          actions: [],
          opens: { view: "automation", key: run.id },
        };
      }),
    });
  }
  return out;
}
