import { describe, expect, it } from "vitest";
import { conditionText, readAutomation, readConditions, stableJson, whenText } from "./definition";
import { bytesOf, clone, ITEM_TO_PR, MY_PR_FEEDBACK, SAMPLES } from "./test-utils";

describe("reading an automation from its canonical bytes", () => {
  it("reads every sample without a problem", () => {
    for (const def of Object.values(SAMPLES)) {
      const r = readAutomation(bytesOf(def));
      expect(r.problems).toEqual([]);
      expect(r.automation?.steps.length).toBe(Object.keys(def.steps).length);
    }
  });

  it("keeps the step order the bytes give and every routing row in order", () => {
    const a = readAutomation(bytesOf(ITEM_TO_PR)).automation!;
    expect(a.steps.map((s) => s.name)).toEqual(Object.keys(JSON.parse(stableJson(ITEM_TO_PR)).steps));
    const review = a.steps.find((s) => s.name === "review")!;
    expect(review.rows.map((r) => [r.index, r.target, r.otherwise])).toEqual([
      [0, "fix", false],
      [1, "needs-you", false],
      [2, "validate", true],
    ]);
    expect(review.rows[1].ask).toBe("Still blocking after 3 rounds");
    expect(whenText(review.rows[0])).toBe("findings.blocking > 0 and visits < 3");
    expect(whenText(review.rows[2])).toBe("otherwise");
  });

  it("reads the map shorthand and the tagged list form the same way", () => {
    const p: string[] = [];
    const short = readConditions({ labels: { has: "x" }, visits: { lt: 3 }, "origin.delegated": true }, "t", p);
    const tagged = readConditions(
      [
        { field: "labels", op: "has", value: "x" },
        { field: "visits", op: "lt", value: 3 },
        { field: "origin.delegated", op: "eq", value: true },
      ],
      "t",
      p,
    );
    expect(p).toEqual([]);
    expect(short).toEqual(tagged);
    expect(short.map(conditionText)).toEqual(["labels has x", "visits < 3", "origin.delegated = true"]);
  });

  it("keeps a condition kind it does not know as text instead of dropping it", () => {
    const p: string[] = [];
    const c = readConditions({ expr: "item.age_days > 3 && pr.role == 'mine'" }, "t", p);
    expect(c).toEqual([{ kind: "other", text: "expr item.age_days > 3 && pr.role == 'mine'" }]);
  });

  it("reads one automation out of the automations wrapper", () => {
    const both = new TextEncoder().encode(stableJson({ automations: { a: ITEM_TO_PR, b: MY_PR_FEEDBACK } }));
    expect(readAutomation(both, "b").automation?.id).toBe("b");
    expect(readAutomation(both).problems).toEqual(["the definition holds several automations; name one"]);
    expect(readAutomation(both, "c").problems).toEqual(['no automation "c" in the definition']);
  });

  it("names each malformed shape instead of drawing part of it quietly", () => {
    const cases: [(d: any) => void, string][] = [
      [(d) => (d.steps.intake.next = [{ goto: "project", when: { a: 1 } }]), 'step "intake": the routing table has no fallback row'],
      [(d) => (d.steps.intake.next = []), 'step "intake": has no routing table'],
      [(d) => (d.steps.intake.next = [{ otherwise: "project" }, { when: { a: 1 }, goto: "plan" }]), 'step "intake": the fallback row must be the last and only one'],
      [(d) => (d.steps.intake.next = [{ when: { a: 1 }, goto: "nowhere" }, { otherwise: "project" }]), 'step "intake" row 1: no step "nowhere"'],
      [(d) => (d.steps.intake.kind = "magic"), 'step "intake": kind must be script, agent or wait'],
      [(d) => (d.entry = []), "the automation has no entry point"],
      [(d) => (d.entry = [{ on: "pr", at: "ghost" }]), 'entry 1: no step "ghost"'],
      [(d) => (d.steps.intake.next = [{ when: { a: { gt: 1, nope: 2 } }, goto: "plan" }, { otherwise: "project" }]), 'step "intake" row 1: "a" mixes operators with other keys'],
      [(d) => (d.steps.intake.next = [{ goto: "plan" }, { otherwise: "project" }]), 'step "intake" row 1: a row without a condition must be the fallback'],
      [(d) => (d.steps.done = { kind: "script", next: [{ otherwise: "park" }] }), 'step "done": the name is reserved'],
    ];
    for (const [change, problem] of cases) {
      const d = clone(ITEM_TO_PR);
      change(d);
      expect(readAutomation(bytesOf(d)).problems).toContain(problem);
    }
  });

  it("refuses bytes that are not UTF-8 JSON", () => {
    expect(readAutomation(new Uint8Array([0x7b, 0xff, 0x7d])).problems).toEqual(["the definition is not valid UTF-8"]);
    expect(readAutomation("{steps:").problems).toEqual(["the definition is not valid JSON"]);
    expect(readAutomation("[]").problems).toEqual(["the definition is not a map"]);
    expect(readAutomation("{}").problems).toEqual(["the automation has no steps"]);
  });
});

describe("stable JSON", () => {
  it("does not depend on key order", () => {
    expect(stableJson({ b: 1, a: { d: [1, { y: 2, x: 1 }], c: null } })).toBe('{"a":{"c":null,"d":[1,{"x":1,"y":2}]},"b":1}');
  });
});
