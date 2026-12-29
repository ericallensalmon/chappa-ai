// One automation run drawn over its automation's diagram: which steps it
// visited and how often, which lines it took, which routing row matched on
// each visit, and where it is now.
//
// The journey is the backend's record of the run (its visits in order); this
// module only maps it onto the picture. It never decides a route itself: a
// visit whose matched row is unknown is drawn as visited without a line.

import { targetNodeId, entryNodeId, stepNodeId, type Graph } from "./layout";
import type { Automation } from "./definition";

export interface JourneyVisit {
  step: string;
  /** The routing row that matched when the visit finished (index into the
   *  step's table); null while it runs or if it failed before routing. */
  row: number | null;
}

export interface Journey {
  /** The entry point the run came in by. */
  entry: number | null;
  visits: JourneyVisit[];
  /** The step running or waiting now; null once the run has ended. */
  current: string | null;
}

export interface RunOverlay {
  /** Step name → visits. */
  counts: Map<string, number>;
  /** Node ids the run reached (steps, gates, ends). */
  visited: Set<string>;
  /** Edge id → times taken. */
  taken: Map<string, number>;
  /** Step name → row index → times it matched. */
  matched: Map<string, Map<number, number>>;
  /** Node id of where the run is now, or where it ended. */
  current: string | null;
  /** Visits that do not fit the definition (an unknown step or row). */
  problems: string[];
}

const bump = <K>(m: Map<K, number>, k: K): void => {
  m.set(k, (m.get(k) ?? 0) + 1);
};

export function runOverlay(a: Automation, g: Graph, j: Journey): RunOverlay {
  const names = new Set(a.steps.map((s) => s.name));
  const edgeIds = new Set(g.edges.map((e) => e.id));
  const counts = new Map<string, number>();
  const visited = new Set<string>();
  const taken = new Map<string, number>();
  const matched = new Map<string, Map<number, number>>();
  const problems: string[] = [];
  let last: string | null = null;

  if (j.entry !== null) {
    const e = a.entries.find((x) => x.index === j.entry);
    if (e) {
      visited.add(entryNodeId(e.index));
      const id = g.edges.find((x) => x.entry === e.index)?.id;
      if (id) bump(taken, id);
    } else problems.push(`no entry point ${j.entry + 1}`);
  }

  j.visits.forEach((v, i) => {
    if (!names.has(v.step)) {
      problems.push(`visit ${i + 1}: no step "${v.step}"`);
      return;
    }
    bump(counts, v.step);
    const node = stepNodeId(v.step);
    visited.add(node);
    last = node;
    if (v.row === null) return;
    const row = a.steps.find((s) => s.name === v.step)!.rows.find((r) => r.index === v.row);
    if (!row) {
      problems.push(`visit ${i + 1}: step "${v.step}" has no row ${v.row + 1}`);
      return;
    }
    const m = matched.get(v.step) ?? new Map<number, number>();
    bump(m, row.index);
    matched.set(v.step, m);
    const to = targetNodeId(v.step, row.target, names);
    const id = `${node}>${to}`;
    if (edgeIds.has(id)) bump(taken, id);
    // A route into a gate or an end reaches that node; one into a step is
    // shown when that step's own visit comes.
    if (!to.startsWith("step:")) {
      visited.add(to);
      last = to;
    }
  });

  let current: string | null = last;
  if (j.current !== null) {
    if (names.has(j.current)) current = stepNodeId(j.current);
    else problems.push(`the current step "${j.current}" is not in the automation`);
  }
  return { counts, visited, taken, matched, current, problems };
}
