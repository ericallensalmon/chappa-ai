import { describe, expect, it } from "vitest";
import { readAutomation } from "./definition";
import { backEdges, boxesOverlap, buildGraph, layout, truncate, type Layout, type Point } from "./layout";
import { bytesOf, FAN_OUT, ITEM_TO_PR, MY_PR_FEEDBACK, SAMPLES } from "./test-utils";

function laid(def: unknown): Layout {
  const a = readAutomation(bytesOf(def)).automation!;
  return layout(buildGraph(a), a);
}

const strictlyInside = (p: Point, b: { x: number; y: number; w: number; h: number }): boolean =>
  p.x > b.x + 0.5 && p.x < b.x + b.w - 0.5 && p.y > b.y + 0.5 && p.y < b.y + b.h - 0.5;

describe("automation layout", () => {
  it("is deterministic: the same bytes give the same picture", () => {
    for (const def of Object.values(SAMPLES)) {
      expect(JSON.stringify(laid(def))).toBe(JSON.stringify(laid(def)));
    }
  });

  it("places no two nodes over each other", () => {
    for (const def of Object.values(SAMPLES)) {
      const l = laid(def);
      for (let i = 0; i < l.nodes.length; i++) {
        for (let j = i + 1; j < l.nodes.length; j++) {
          expect(boxesOverlap(l.nodes[i], l.nodes[j]), `${l.nodes[i].id} / ${l.nodes[j].id}`).toBe(false);
        }
      }
    }
  });

  it("routes no line through a node", () => {
    for (const def of Object.values(SAMPLES)) {
      const l = laid(def);
      for (const e of l.edges) {
        for (let k = 0; k + 1 < e.points.length; k++) {
          const a = e.points[k];
          const b = e.points[k + 1];
          for (let t = 0; t <= 20; t++) {
            const p = { x: a.x + ((b.x - a.x) * t) / 20, y: a.y + ((b.y - a.y) * t) / 20 };
            for (const n of l.nodes) expect(strictlyInside(p, n), `${e.id} crosses ${n.id}`).toBe(false);
          }
        }
      }
    }
  });

  it("flows left to right: every forward line ends in a later column", () => {
    for (const def of Object.values(SAMPLES)) {
      const l = laid(def);
      const col = new Map(l.nodes.map((n) => [n.id, n.layer]));
      for (const e of l.edges.filter((x) => !x.back)) expect(col.get(e.to)!).toBeGreaterThan(col.get(e.from)!);
    }
  });

  it("draws loops as back curves under the nodes", () => {
    const l = laid(ITEM_TO_PR);
    const back = l.edges.filter((e) => e.back).map((e) => e.id);
    expect(back).toEqual(["step:fix>step:review"]);
    const bottom = Math.max(...l.nodes.map((n) => n.y + n.h));
    const loop = l.edges.find((e) => e.back)!;
    expect(Math.max(...loop.points.map((p) => p.y))).toBeGreaterThan(bottom);
    // A self-loop is a back curve too.
    expect(laid(FAN_OUT).edges.filter((e) => e.back).map((e) => e.id)).toEqual(["step:wait>step:wait"]);
  });

  it("finds the loops from the entry points", () => {
    const a = readAutomation(bytesOf(MY_PR_FEEDBACK)).automation!;
    expect([...backEdges(buildGraph(a))]).toEqual(["step:recheck>step:fix"]);
  });

  it("puts Done in the last column and a person gate beside the step that asks", () => {
    const l = laid(ITEM_TO_PR);
    const last = Math.max(...l.nodes.map((n) => n.layer));
    expect(l.nodes.find((n) => n.id === "end:done")!.layer).toBe(last);
    expect(l.nodes.filter((n) => n.kind === "ask").map((n) => n.id)).toEqual(["ask:intake", "ask:review", "ask:validate"]);
  });

  it("gives every step with routing a junction marker", () => {
    const l = laid(ITEM_TO_PR);
    expect(l.junctions.map((j) => j.step).sort()).toEqual(Object.keys(ITEM_TO_PR.steps).sort());
  });

  it("merges rows that share a target onto one line and labels it", () => {
    const l = laid(FAN_OUT);
    const e = l.edges.find((x) => x.id === "step:sort>step:plan")!;
    expect(e.rows).toEqual([1]);
    expect(e.label).toBe("item.type = feature");
    const long = l.edges.find((x) => x.id === "step:sort>ask:sort")!;
    expect([...long.label].length).toBeLessThanOrEqual(22);
    expect(long.label.endsWith("…")).toBe(true);
  });

  it("truncates long labels with an ellipsis and leaves short ones alone", () => {
    expect(truncate("a-very-long-step-name-that-cannot-possibly-fit", 20)).toBe("a-very-long-step-na…");
    expect(truncate("short", 20)).toBe("short");
    expect([...truncate("😀".repeat(30), 10)].length).toBe(10);
  });
});
