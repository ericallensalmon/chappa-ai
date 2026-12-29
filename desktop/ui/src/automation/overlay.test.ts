import { describe, expect, it } from "vitest";
import { readAutomation } from "./definition";
import { buildGraph } from "./layout";
import { runOverlay, type Journey } from "./overlay";
import { bytesOf, ITEM_TO_PR } from "./test-utils";

const a = readAutomation(bytesOf(ITEM_TO_PR)).automation!;
const g = buildGraph(a);

/** Two review rounds: blocking findings once, then clean; now validating. */
const JOURNEY: Journey = {
  entry: 0,
  visits: [
    { step: "intake", row: 1 },
    { step: "project", row: 0 },
    { step: "plan", row: 0 },
    { step: "build", row: 0 },
    { step: "review", row: 0 },
    { step: "fix", row: 0 },
    { step: "review", row: 2 },
    { step: "validate", row: null },
  ],
  current: "validate",
};

describe("run overlay", () => {
  it("counts visits per step and marks the steps reached", () => {
    const o = runOverlay(a, g, JOURNEY);
    expect(o.counts.get("review")).toBe(2);
    expect(o.counts.get("fix")).toBe(1);
    expect(o.counts.has("publish")).toBe(false);
    expect(o.visited.has("step:validate")).toBe(true);
    expect(o.visited.has("step:publish")).toBe(false);
    expect(o.problems).toEqual([]);
  });

  it("marks the lines taken, the loop included, and which row matched each time", () => {
    const o = runOverlay(a, g, JOURNEY);
    expect(o.taken.get("entry:0>step:intake")).toBe(1);
    expect(o.taken.get("step:review>step:fix")).toBe(1);
    expect(o.taken.get("step:fix>step:review")).toBe(1);
    expect(o.taken.get("step:review>step:validate")).toBe(1);
    expect(o.taken.has("step:intake>ask:intake")).toBe(false);
    expect([...o.matched.get("review")!]).toEqual([
      [0, 1],
      [2, 1],
    ]);
  });

  it("focuses the current step", () => {
    expect(runOverlay(a, g, JOURNEY).current).toBe("step:validate");
  });

  it("ends on the gate a run is waiting at", () => {
    const o = runOverlay(a, g, { entry: 0, visits: [{ step: "intake", row: 0 }], current: null });
    expect(o.current).toBe("ask:intake");
    expect(o.visited.has("ask:intake")).toBe(true);
    expect(o.taken.get("step:intake>ask:intake")).toBe(1);
  });

  it("names visits that do not fit the definition and draws no line for them", () => {
    const o = runOverlay(a, g, {
      entry: 5,
      visits: [
        { step: "ghost", row: 0 },
        { step: "intake", row: 9 },
      ],
      current: "ghost",
    });
    expect(o.problems).toEqual(["no entry point 6", 'visit 1: no step "ghost"', 'visit 2: step "intake" has no row 10', 'the current step "ghost" is not in the automation']);
    expect(o.taken.size).toBe(0);
  });
});
