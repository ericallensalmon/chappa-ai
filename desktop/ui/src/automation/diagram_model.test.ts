import { describe, expect, it } from "vitest";
import { readAutomation } from "./definition";
import { highlightFor, panelFor, selectionExists } from "./diagram_model";
import { buildGraph, layout } from "./layout";
import { bytesOf, ITEM_TO_PR } from "./test-utils";

const a = readAutomation(bytesOf(ITEM_TO_PR)).automation!;
const l = layout(buildGraph(a), a);

describe("diagram selection and highlight", () => {
  it("a step shows its details; its junction or a line shows its routing table", () => {
    expect(panelFor({ kind: "step", step: "review" }, l)).toEqual({ kind: "step", step: "review" });
    expect(panelFor({ kind: "junction", step: "review" }, l)).toEqual({ kind: "routing", step: "review" });
    expect(panelFor({ kind: "edge", edge: "step:review>ask:review" }, l)).toEqual({ kind: "routing", step: "review" });
    expect(panelFor({ kind: "edge", edge: "entry:0>step:intake" }, l)).toEqual({ kind: "entry", entry: 0 });
    expect(panelFor({ kind: "node", node: "ask:review" }, l)).toEqual({ kind: "node", node: "ask:review" });
    expect(panelFor(null, l)).toEqual({ kind: "none" });
  });

  it("a junction highlights every line out of its step and every row", () => {
    const h = highlightFor(l, { kind: "junction", step: "review" }, null);
    expect([...h.selectedEdges].sort()).toEqual(["step:review>ask:review", "step:review>step:fix", "step:review>step:validate"]);
    expect([...h.selectedRows].sort()).toEqual([0, 1, 2]);
    expect(h.node).toBe("step:review");
  });

  it("a line highlights its rows; a row highlights its line", () => {
    const sel = { kind: "edge", edge: "step:review>step:validate" } as const;
    expect([...highlightFor(l, sel, null).selectedRows]).toEqual([2]);
    const rowHover = highlightFor(l, sel, { kind: "row", step: "review", row: 1 });
    expect([...rowHover.hoveredEdges]).toEqual(["step:review>ask:review"]);
    expect([...rowHover.hoveredRows]).toEqual([1]);
    const lineHover = highlightFor(l, sel, { kind: "edge", edge: "step:review>step:fix" });
    expect([...lineHover.hoveredRows]).toEqual([0]);
  });

  it("hovering a line of another step lights the line but no row of the open table", () => {
    const h = highlightFor(l, { kind: "junction", step: "review" }, { kind: "edge", edge: "step:intake>ask:intake" });
    expect([...h.hoveredEdges]).toEqual(["step:intake>ask:intake"]);
    expect(h.hoveredRows.size).toBe(0);
  });

  it("a person gate highlights the lines into it", () => {
    const h = highlightFor(l, { kind: "node", node: "ask:review" }, null);
    expect([...h.selectedEdges]).toEqual(["step:review>ask:review"]);
  });

  it("a selection that no longer exists selects nothing", () => {
    expect(selectionExists(l, { kind: "step", step: "gone" })).toBe(false);
    expect(panelFor({ kind: "step", step: "gone" }, l)).toEqual({ kind: "none" });
    const h = highlightFor(l, { kind: "edge", edge: "nope" }, null);
    expect(h.node).toBeNull();
    expect(h.selectedEdges.size).toBe(0);
  });
});
