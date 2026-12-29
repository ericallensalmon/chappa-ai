import { describe, expect, it } from "vitest";
import { edgeMark, lcsPairs, reviewChange, rowKey, type ChangeReview, type Mark } from "./change_review";
import { readAutomation, type Automation } from "./definition";
import { bytesOf, clone, ITEM_TO_PR, MY_PR_FEEDBACK } from "./test-utils";

const read = (d: unknown): Automation => readAutomation(bytesOf(d)).automation!;

/** Everything not marked "same", as `kind name: mark`. */
function differing(r: ChangeReview): string[] {
  const out: string[] = [];
  for (const [k, m] of r.steps) if (m !== "same") out.push(`step ${k}: ${m}`);
  for (const [k, m] of r.rows) if (m !== "same") out.push(`row ${k}: ${m}`);
  for (const [k, m] of r.entries) if (m !== "same") out.push(`entry ${k}: ${m}`);
  return out.sort();
}

describe("change review", () => {
  it("marks nothing when the definition did not change", () => {
    const r = reviewChange(read(ITEM_TO_PR), read(clone(ITEM_TO_PR)));
    expect(differing(r)).toEqual([]);
    expect(r.counts).toEqual({ added: 0, changed: 0, removed: 0 });
  });

  it("marks only the step whose prompt changed by one character", () => {
    const after = clone(ITEM_TO_PR) as any;
    after.steps.plan.prompt = "Plan it.";
    const before = clone(ITEM_TO_PR) as any;
    before.steps.plan.prompt = "Plan it!";
    expect(differing(reviewChange(read(before), read(after)))).toEqual(["step plan: changed"]);
  });

  it("marks a values-table change on its step", () => {
    const after = clone(ITEM_TO_PR) as any;
    after.steps.plan.values[0].set.skill = "/other";
    expect(differing(reviewChange(read(ITEM_TO_PR), read(after)))).toEqual(["step plan: changed"]);
  });

  it("marks an inserted row added and leaves the rows after it alone", () => {
    const after = clone(ITEM_TO_PR) as any;
    after.steps.review.next.splice(1, 0, { when: { "findings.questions": { gt: 0 } }, goto: "needs-you", ask: "Questions" });
    const r = reviewChange(read(ITEM_TO_PR), read(after));
    expect(differing(r)).toEqual([`row ${rowKey("review", 1)}: added`]);
    expect(r.union.steps.find((s) => s.name === "review")!.rows.map((x) => x.target)).toEqual(["fix", "needs-you", "needs-you", "validate"]);
  });

  it("marks a row whose target changed as changed, keeping what it was", () => {
    const after = clone(ITEM_TO_PR) as any;
    after.steps.validate.next[0].goto = "needs-you";
    const r = reviewChange(read(ITEM_TO_PR), read(after));
    expect(differing(r)).toEqual([`row ${rowKey("validate", 0)}: changed`]);
    expect(r.rowsBefore.get(rowKey("validate", 0))?.target).toBe("fix");
  });

  it("keeps a removed row in the merged table, marked removed", () => {
    const after = clone(ITEM_TO_PR) as any;
    after.steps.review.next.splice(1, 1);
    const r = reviewChange(read(ITEM_TO_PR), read(after));
    expect(differing(r)).toEqual([`row ${rowKey("review", 1)}: removed`]);
    expect(r.union.steps.find((s) => s.name === "review")!.rows.map((x) => x.target)).toEqual(["fix", "needs-you", "validate"]);
  });

  it("marks added and removed steps (and their entry points) as wholes", () => {
    const after = clone(MY_PR_FEEDBACK) as any;
    delete after.steps.push;
    after.steps.recheck.next[2].otherwise = "reply";
    after.steps.notify = { kind: "script", run: "builtin:notify", next: [{ otherwise: "done" }] };
    after.steps.reply.next = [{ otherwise: "notify" }];
    after.entry.push({ on: "manual", at: "fix" });
    const r = reviewChange(read(MY_PR_FEEDBACK), read(after));
    expect(differing(r)).toEqual([
      "entry 1: added",
      "row notify#0: added",
      "row push#0: removed",
      `row ${rowKey("recheck", 2)}: changed`,
      `row ${rowKey("reply", 0)}: changed`,
      "step notify: added",
      "step push: removed",
    ]);
    // A whole step counts once, not once per row.
    expect(r.counts).toEqual({ added: 2, changed: 2, removed: 1 });
    expect(r.union.steps.map((s) => s.name)).toContain("push");
  });

  it("marks everything added for a new automation", () => {
    const r = reviewChange(null, read(ITEM_TO_PR));
    expect([...r.steps.values()].every((m) => m === "added")).toBe(true);
    expect([...r.rows.values()].every((m) => m === "added")).toBe(true);
  });

  it("lines rows up by their longest common run", () => {
    expect(lcsPairs(["a", "b", "c"], ["a", "x", "b", "c"])).toEqual([
      [0, 0],
      [1, 2],
      [2, 3],
    ]);
  });

  it("marks a line by its rows", () => {
    const m = (xs: Mark[]): Mark => edgeMark(xs);
    expect(m(["added", "added"])).toBe("added");
    expect(m(["same", "removed"])).toBe("changed");
    expect(m([])).toBe("same");
  });
});
