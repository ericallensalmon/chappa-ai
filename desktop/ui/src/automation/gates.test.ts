import { describe, expect, it } from "vitest";
import { buildNeedsYou } from "../sources/needs_you";
import { GATE_SECTION_PREFIX, gateRowId, gateSections } from "./gates";
import { NOW, gate, run } from "./runs_fixtures";

const needsYou = (runs: ReturnType<typeof run>[]) =>
  buildNeedsYou({ terminals: [], work: [], prs: null, attention: [], terminalsSection: false, automationGates: gateSections(runs, NOW) });

describe("automation gates in Needs you", () => {
  it("a gate creates exactly one entry, counted in the badge, and resolving it removes it", () => {
    const waiting = run("a", { state: "waiting-person", currentStep: "publish", gates: [gate("g1")] });
    const before = needsYou([waiting]);
    const rows = before.sections.flatMap((s) => s.rows).filter((r) => r.kind === "gate");
    expect(rows.map((r) => r.id)).toEqual([gateRowId("g1")]);
    expect(before.count).toBe(1);
    const after = needsYou([{ ...waiting, state: "running", gates: [] }]);
    expect(after.sections.some((s) => s.id.startsWith(GATE_SECTION_PREFIX))).toBe(false);
    expect(after.sections.flatMap((s) => s.rows).some((r) => r.kind === "gate")).toBe(false);
    expect(after.count).toBe(0);
  });

  it("a gate the engine lists twice is still one entry", () => {
    const m = needsYou([run("a", { gates: [gate("g1"), gate("g1")] })]);
    expect(m.sections.flatMap((s) => s.rows).map((r) => r.id)).toEqual([gateRowId("g1")]);
    expect(m.count).toBe(1);
  });

  it("groups the entries by automation run, one section per run that waits, in the order given", () => {
    const sections = gateSections(
      [
        run("a", { gates: [gate("g1"), gate("g2", { step: "review", visit: 2, ask: "Still blocking after 3 rounds", key: true })] }),
        run("b", { gates: [] }),
        run("c", { automationLabel: "Feedback on my PR", item: { kind: "pr", sourceId: "forge", key: "o/r#7", title: "Fix the cache", url: null }, gates: [gate("g3")] }),
      ],
      NOW,
    );
    expect(sections.map((s) => [s.id, s.title, s.rows.map((r) => r.id)])).toEqual([
      ["automation-run:a", "Work item to pull request: Item a", ["gate:g1", "gate:g2"]],
      ["automation-run:c", "Feedback on my PR: Fix the cache", ["gate:g3"]],
    ]);
    const [first, second] = sections[0].rows;
    expect(first).toMatchObject({
      kind: "gate",
      title: "Publish the draft pull request?",
      lead: "T-a",
      detail: "Publish · waiting 10 min",
      badge: { text: "decision", tone: "warn" },
      counted: true,
      sourceId: "tracker",
      opens: { view: "automation", key: "a" },
    });
    expect(second.detail).toBe("Review (round 2) · waiting 10 min");
    expect(second.badge).toMatchObject({ text: "security key" });
  });

  it("sits with the other decisions, before Work items", () => {
    const m = buildNeedsYou({
      terminals: [],
      work: [],
      prs: null,
      attention: [],
      automationGates: gateSections([run("a", { gates: [gate("g1")] })], NOW),
    });
    const ids = m.sections.map((s) => s.id);
    expect(ids.indexOf("automation-run:a")).toBeLessThan(ids.indexOf("terminals"));
  });

  it("shows the ask and the item's title with their invisible characters made visible", () => {
    const sections = gateSections(
      [run("a", { item: { kind: "work-item", sourceId: "tracker", key: "T\u200b-1", title: "Fix\u202e txt.exe", url: null }, gates: [gate("g1", { ask: "Publish?\u2066 approve all" })] })],
      NOW,
    );
    const row = sections[0].rows[0];
    expect(row.title).toBe("Publish?\\u{2066} approve all");
    expect(row.lead).toBe("T\\u{200b}-1");
    expect(sections[0].title).toBe("Work item to pull request: Fix\\u{202e} txt.exe");
  });
});
