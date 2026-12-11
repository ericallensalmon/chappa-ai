import { describe, expect, it } from "vitest";
import { idleLineLabel, matchesProjectFilter, planProjectRows, type ProjectRowCandidate } from "./idle_projects";

const ROWS: ProjectRowCandidate[] = [
  { id: 1, name: "alpha", active: false },
  { id: 2, name: "Beta", active: true },
  { id: 3, name: "gamma", active: false },
];

const plan = (over: Partial<Parameters<typeof planProjectRows>[0]> = {}) =>
  planProjectRows({ candidates: ROWS, hideIdle: true, showIdle: false, filter: "", ...over });

describe("planProjectRows", () => {
  it("lists only the active rows by default, with the idle line and the filter box", () => {
    expect(plan()).toEqual({ shown: [2], idleCount: 2, idleLine: true, filterBox: true });
  });

  it("unfolded, it lists every row in order and keeps the line to fold them", () => {
    expect(plan({ showIdle: true })).toEqual({ shown: [1, 2, 3], idleCount: 2, idleLine: true, filterBox: true });
  });

  it("a filter lists the matching rows, idle or not, and the idle line steps aside", () => {
    expect(plan({ filter: "a" })).toEqual({ shown: [1, 2, 3], idleCount: 2, idleLine: false, filterBox: true });
    expect(plan({ filter: " GAM " }).shown).toEqual([3]);
    expect(plan({ filter: "zzz" })).toEqual({ shown: [], idleCount: 2, idleLine: false, filterBox: true });
    // Spaces alone are no filter.
    expect(plan({ filter: "   " }).shown).toEqual([2]);
  });

  it("with nothing idle there is no line and no box, unless the box holds text", () => {
    const busy = ROWS.map((r) => ({ ...r, active: true }));
    expect(plan({ candidates: busy })).toEqual({ shown: [1, 2, 3], idleCount: 0, idleLine: false, filterBox: false });
    expect(plan({ candidates: busy, filter: "be" })).toEqual({ shown: [2], idleCount: 0, idleLine: false, filterBox: true });
  });

  it("with the setting off every row is listed, filter or not, with no line and no box", () => {
    for (const filter of ["", "alpha"]) {
      expect(plan({ hideIdle: false, filter })).toEqual({ shown: [1, 2, 3], idleCount: 2, idleLine: false, filterBox: false });
    }
  });

  it("no rows: nothing to show", () => {
    expect(plan({ candidates: [] })).toEqual({ shown: [], idleCount: 0, idleLine: false, filterBox: false });
  });
});

describe("matchesProjectFilter", () => {
  it("matches a substring ignoring case and the filter's own spaces", () => {
    expect(matchesProjectFilter("Chappa-AI", "ppa-a")).toBe(true);
    expect(matchesProjectFilter("Chappa-AI", " AI ")).toBe(true);
    expect(matchesProjectFilter("Chappa-AI", "x")).toBe(false);
    expect(matchesProjectFilter("anything", "")).toBe(true);
  });
});

describe("idleLineLabel", () => {
  it("says what a click does, singular and plural", () => {
    expect(idleLineLabel(1, false)).toBe("1 idle project");
    expect(idleLineLabel(3, false)).toBe("3 idle projects");
    expect(idleLineLabel(1, true)).toBe("Hide 1 idle project");
    expect(idleLineLabel(3, true)).toBe("Hide 3 idle projects");
  });
});
