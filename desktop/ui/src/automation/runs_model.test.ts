import { describe, expect, it } from "vitest";
import {
  RunLinks,
  buildRunsModel,
  countsText,
  currentText,
  durationText,
  elapsedText,
  openGates,
  runActions,
  sendBackTargets,
  stateChip,
  stepStrip,
  visitLabel,
  visitTimeline,
  whereText,
} from "./runs_model";
import type { AutomationRunState } from "./runs_types";
import { NOW, gate, run, visit } from "./runs_fixtures";

describe("grouping and filtering", () => {
  it("groups runs by automation in the engine's order and ranks what waits on the person first", () => {
    const data = {
      stopped: false,
      runs: [
        run("a", { state: "done", updatedUtc: "2026-01-15T10:29:00Z" }),
        run("b", { automationId: "feedback", automationLabel: "Feedback on my PR" }),
        run("c", { state: "waiting-person", gates: [gate("g1")], updatedUtc: "2026-01-15T09:00:00Z" }),
        run("d", { state: "running", updatedUtc: "2026-01-15T10:20:00Z" }),
      ],
    };
    const m = buildRunsModel(data, { waitingOnly: false, now: NOW });
    expect(m.groups.map((g) => g.label)).toEqual(["Work item to pull request", "Feedback on my PR"]);
    expect(m.groups[0].rows.map((r) => r.id)).toEqual(["c", "d", "a"]);
    expect(m.groups[1].rows.map((r) => r.id)).toEqual(["b"]);
    expect(m.running).toBe(2);
    expect(m.waiting).toBe(1);
    expect(m.total).toBe(4);
    expect(m.counts).toBe("2 running · 1 waiting on you");
  });

  it("the waiting-on-me filter keeps only runs with an open gate and drops empty groups, while the counts still cover every run", () => {
    const data = {
      stopped: true,
      runs: [run("a"), run("b", { automationId: "other", automationLabel: "Other", state: "waiting-person", gates: [gate("g1"), gate("g2")] })],
    };
    const m = buildRunsModel(data, { waitingOnly: true, now: NOW });
    expect(m.groups.map((g) => g.automationId)).toEqual(["other"]);
    expect(m.groups[0].rows.map((r) => r.id)).toEqual(["b"]);
    expect(m.running).toBe(1);
    expect(m.waiting).toBe(2);
    expect(m.stopped).toBe(true);
    expect(buildRunsModel({ stopped: false, runs: [run("a")] }, { waitingOnly: true, now: NOW }).groups).toEqual([]);
  });

  it("an automation with no label is named by its id", () => {
    const m = buildRunsModel({ stopped: false, runs: [run("a", { automationLabel: "" })] }, { waitingOnly: false, now: NOW });
    expect(m.groups[0].label).toBe("item-to-pr");
  });

  it("the counts line leaves out a zero wait", () => {
    expect(countsText(3, 0)).toBe("3 running");
    expect(countsText(0, 2)).toBe("0 running · 2 waiting on you");
  });
});

describe("state chips", () => {
  it("names each state with a tone, and carries the reason as the tooltip", () => {
    const states: AutomationRunState[] = ["queued", "running", "waiting-person", "waiting-external", "done", "parked", "stopped", "superseded"];
    expect(states.map((s) => [s, stateChip({ state: s, reason: null }).text, stateChip({ state: s, reason: null }).tone])).toEqual([
      ["queued", "queued", "muted"],
      ["running", "running", "info"],
      ["waiting-person", "waiting on you", "warn"],
      ["waiting-external", "waiting", "muted"],
      ["done", "done", "ok"],
      ["parked", "parked", "bad"],
      ["stopped", "stopped", "muted"],
      ["superseded", "superseded", "muted"],
    ]);
    expect(stateChip({ state: "parked", reason: "Failed twice" }).title).toBe("Failed twice");
  });

  it("an unknown state reads as itself, quietly", () => {
    expect(stateChip({ state: "paused" as AutomationRunState, reason: null })).toEqual({ text: "paused", tone: "muted" });
  });
});

describe("steps and rounds", () => {
  it("shows a step's second visit as its round", () => {
    const r = run("a");
    expect(visitLabel(r, "review", 1)).toBe("Review");
    expect(visitLabel(r, "review", 2)).toBe("Review (round 2)");
    expect(currentText(r)).toBe("Review (round 2)");
    expect(currentText(run("b", { currentStep: null, state: "done" }))).toBe("done");
    expect(visitLabel(r, "gone", 1)).toBe("gone");
  });

  it("the strip marks finished steps done, the current one, a failed one, and what has not run", () => {
    const r = run("a", { visits: [visit("intake", 1), visit("plan", 1, { state: "failed" }), visit("build", 1, { state: "started" })], currentStep: "build" });
    expect(stepStrip(r).map((s) => [s.id, s.state])).toEqual([
      ["intake", "done"],
      ["plan", "failed"],
      ["build", "current"],
      ["review", "todo"],
      ["fix", "todo"],
      ["publish", "todo"],
    ]);
    // A stopped run is at no step that moves: its step is not "current".
    expect(stepStrip({ ...r, state: "stopped" }).find((s) => s.id === "build")?.state).toBe("todo");
  });

  it("says where the run runs and how long it took", () => {
    expect(whereText({ kind: "local" })).toBe("here");
    expect(whereText({ kind: "delegate", name: "night box" })).toBe("night box");
    expect(durationText(40_000)).toBe("40 s");
    expect(durationText(12 * 60_000)).toBe("12 min");
    expect(durationText(65 * 60_000)).toBe("1 h 5 min");
    expect(durationText(72 * 3_600_000)).toBe("3 d");
    expect(elapsedText({ startedUtc: "2026-01-15T10:00:00Z", endedUtc: null }, NOW)).toBe("30 min");
    expect(elapsedText({ startedUtc: "2026-01-15T10:00:00Z", endedUtc: "2026-01-15T10:10:00Z" }, NOW)).toBe("10 min");
    expect(elapsedText({ startedUtc: "nonsense", endedUtc: null }, NOW)).toBe("");
  });
});

describe("the run page model", () => {
  it("lists the visits oldest first with values, routing, findings and the record", () => {
    const r = run("a", {
      visits: [
        visit("review", 1, {
          values: { skill: "/reviewer", tool: "local-review" },
          result: "changes",
          routed: { row: 1, goto: "fix", why: "findings.blocking > 0" },
          findings: [{ kind: "issue", blocking: true, file: "src/a.ts", line: 42, claim: "Off by one", status: "open" }],
          recordId: "rec-1",
          agentTool: "reviewer",
        }),
        visit("fix", 1, { routed: { row: 2, goto: "needs-you", why: "" }, state: "failed", error: "exited without a report" }),
      ],
    });
    const t = visitTimeline(r, NOW);
    expect(t.map((v) => v.title)).toEqual(["Review", "Fix"]);
    expect(t[0].values).toEqual([
      { name: "skill", value: "/reviewer" },
      { name: "tool", value: "local-review" },
    ]);
    expect(t[0].routed).toBe("→ Fix (row 1): findings.blocking > 0");
    expect(t[0].findings).toEqual([{ text: "Off by one", chip: { text: "blocking · issue", tone: "bad" }, where: "src/a.ts:42" }]);
    expect(t[0].recordId).toBe("rec-1");
    expect(t[1].routed).toBe("→ Needs you (row 2)");
    expect(t[1].chip).toEqual({ text: "failed", tone: "bad" });
    expect(t[1].error).toBe("exited without a report");
  });

  it("offers send-back to visited steps other than the current one, and actions by state", () => {
    const r = run("a");
    expect(sendBackTargets(r).map((t) => t.id)).toEqual(["intake", "plan", "build", "fix"]);
    expect(runActions(r)).toEqual({ rerun: true, skip: true, sendBack: true, stop: true });
    expect(runActions({ ...r, state: "stopped" })).toEqual({ rerun: true, skip: false, sendBack: true, stop: false });
    expect(runActions({ ...r, state: "done", currentStep: null })).toEqual({ rerun: false, skip: false, sendBack: false, stop: false });
  });

  it("lists a gate the engine reported twice once", () => {
    expect(openGates(run("a", { gates: [gate("g"), gate("g"), gate("h")] })).map((g) => g.id)).toEqual(["g", "h"]);
  });
});

describe("the chip on Work and PR rows", () => {
  it("links a row to its item's run by any of the (source, key) pairs it is known under", () => {
    const links = new RunLinks([run("a"), run("p", { item: { kind: "pr", sourceId: "forge", key: "o/r#7", title: "PR", url: null } })]);
    expect(links.find("work", [{ sourceId: "other", key: "T-a" }])).toBeNull();
    expect(links.find("work", [{ sourceId: "x", key: "y" }, { sourceId: "tracker", key: "T-a" }])).toEqual({
      runId: "a",
      text: "Review (round 2)",
      tone: "info",
      title: "Work item to pull request: running. Open the automation run",
    });
    expect(links.find("prs", [{ sourceId: "forge", key: "o/r#7" }])?.runId).toBe("p");
    // A PR's key never links a work row of the same key, and the other way.
    expect(links.find("work", [{ sourceId: "forge", key: "o/r#7" }])).toBeNull();
  });

  it("prefers the live run over a finished one, warns while it waits, and ignores superseded runs", () => {
    const key = { kind: "work-item" as const, sourceId: "tracker", key: "T-1", title: "One", url: null };
    const links = new RunLinks([
      run("old", { item: key, state: "done", currentStep: null, updatedUtc: "2026-01-15T10:29:00Z" }),
      run("new", { item: key, state: "waiting-person", gates: [gate("g")], currentStep: "publish", updatedUtc: "2026-01-15T10:00:00Z" }),
      run("gone", { item: key, state: "superseded", updatedUtc: "2026-01-15T10:30:00Z" }),
    ]);
    expect(links.find("work", [{ sourceId: "tracker", key: "T-1" }])).toMatchObject({ runId: "new", text: "Publish", tone: "warn" });
    const finished = new RunLinks([run("old", { item: key, state: "done", currentStep: null })]);
    expect(finished.find("work", [{ sourceId: "tracker", key: "T-1" }])).toMatchObject({ runId: "old", text: "done", tone: "ok" });
  });
});
