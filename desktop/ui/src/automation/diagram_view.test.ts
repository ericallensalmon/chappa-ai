// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { AutomationDiagram, LINE_MAX, NAME_MAX } from "./diagram_view";
import type { Journey } from "./overlay";
import { bytesOf, clone, ITEM_TO_PR, MY_PR_FEEDBACK } from "./test-utils";

function mount(): AutomationDiagram {
  const d = new AutomationDiagram();
  document.body.appendChild(d.element);
  return d;
}

const $ = <T extends Element = Element>(d: AutomationDiagram, sel: string): T => {
  const el = d.element.querySelector<T>(sel);
  if (!el) throw new Error(`no ${sel}`);
  return el;
};

function pointer(target: Element, type: string, x: number, y: number): void {
  target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, button: 0 }));
}

function click(target: Element): void {
  pointer(target, "pointerdown", 5, 5);
  pointer(target, "pointerup", 5, 5);
}

/** By attribute value, not a selector: step names may hold quotes. */
function node(d: AutomationDiagram, id: string): SVGGElement {
  const el = [...d.element.querySelectorAll<SVGGElement>(".chappa-adiag-node")].find((n) => n.getAttribute("data-node") === id);
  if (!el) throw new Error(`no node ${id}`);
  return el;
}
const edge = (d: AutomationDiagram, id: string): SVGGElement => $(d, `.chappa-adiag-edge[data-edge="${id}"]`);

afterEach(() => {
  document.body.replaceChildren();
});

describe("automation diagram", () => {
  it("draws every step, line and junction of the definition", () => {
    const d = mount();
    expect(d.show({ mode: "definition", bytes: bytesOf(ITEM_TO_PR) })).toEqual([]);
    const steps = [...d.element.querySelectorAll(".chappa-adiag-node[data-kind=step]")].map((n) => n.getAttribute("data-node"));
    expect(steps.sort()).toEqual(Object.keys(ITEM_TO_PR.steps).map((s) => `step:${s}`).sort());
    expect(d.element.querySelectorAll(".chappa-adiag-junction").length).toBe(8);
    expect(d.element.querySelector('.chappa-adiag-edge[data-edge="step:fix>step:review"]')?.hasAttribute("data-back")).toBe(true);
    expect($(d, ".chappa-adiag-problems").hasAttribute("hidden")).toBe(true);
  });

  it("selecting a junction opens that step's whole routing table", () => {
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(ITEM_TO_PR) });
    click($(d, '.chappa-adiag-junction[data-step="review"]'));
    expect(d.selection).toEqual({ kind: "junction", step: "review" });
    const panel = $<HTMLElement>(d, ".chappa-adiag-panel");
    expect(panel.hidden).toBe(false);
    const rows = [...panel.querySelectorAll("tr[data-row]")];
    expect(rows.map((r) => r.textContent)).toEqual([
      "1findings.blocking > 0 and visits < 3fix",
      "2findings.blocking > 0Needs youStill blocking after 3 rounds",
      "3otherwisevalidate",
    ]);
    expect(rows.every((r) => r.hasAttribute("data-selected"))).toBe(true);
    expect(edge(d, "step:review>step:fix").hasAttribute("data-selected")).toBe(true);
    expect(edge(d, "step:intake>step:project").hasAttribute("data-selected")).toBe(false);
  });

  it("a row and its line highlight each other", () => {
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(ITEM_TO_PR) });
    click($(d, '.chappa-adiag-junction[data-step="review"]'));
    const row = $(d, 'tr[data-row="1"]');
    row.dispatchEvent(new MouseEvent("mouseenter"));
    expect(edge(d, "step:review>ask:review").hasAttribute("data-hovered")).toBe(true);
    row.dispatchEvent(new MouseEvent("mouseleave"));
    expect(edge(d, "step:review>ask:review").hasAttribute("data-hovered")).toBe(false);
    pointer($(d, '.chappa-adiag-edge[data-edge="step:review>step:validate"] path'), "pointermove", 1, 1);
    expect($(d, 'tr[data-row="2"]').hasAttribute("data-hovered")).toBe(true);
    expect($(d, 'tr[data-row="0"]').hasAttribute("data-hovered")).toBe(false);
  });

  it("drag pans and never selects; a click on the background clears the selection", () => {
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(ITEM_TO_PR) });
    const target = node(d, "step:plan");
    click(target);
    expect(d.selection).toEqual({ kind: "step", step: "plan" });
    const before = d.viewport;
    pointer(target, "pointerdown", 100, 100);
    pointer(target, "pointermove", 160, 130);
    pointer(target, "pointerup", 160, 130);
    expect(d.viewport.tx - before.tx).toBeCloseTo(60);
    expect(d.viewport.ty - before.ty).toBeCloseTo(30);
    expect(d.selection).toEqual({ kind: "step", step: "plan" });
    // The node did not move: dragging pans the view, not the drawing.
    expect(target.querySelector("rect")!.getAttribute("x")).toBe(String(d.layoutResult!.nodes.find((n) => n.id === "step:plan")!.x));
    click($(d, ".chappa-adiag-svg"));
    expect(d.selection).toBeNull();
    expect($<HTMLElement>(d, ".chappa-adiag-panel").hidden).toBe(true);
  });

  it("ctrl + wheel zooms and the detail on steps follows the zoom", () => {
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(ITEM_TO_PR) });
    const canvas = $(d, ".chappa-adiag-canvas");
    const svgEl = $(d, ".chappa-adiag-svg");
    const start = d.viewport.scale;
    const wheel = (deltaY: number, ctrlKey: boolean): void => {
      canvas.dispatchEvent(new WheelEvent("wheel", { deltaY, ctrlKey, bubbles: true, cancelable: true }));
    };
    wheel(-40, true);
    expect(d.viewport.scale).toBeGreaterThan(start);
    for (let i = 0; i < 12; i++) wheel(-40, true);
    expect(svgEl.getAttribute("data-detail")).toBe("full");
    for (let i = 0; i < 30; i++) wheel(40, true);
    expect(svgEl.getAttribute("data-detail")).toBe("name");
    const s = d.viewport.scale;
    wheel(30, false);
    expect(d.viewport.scale).toBe(s);
    $(d, '[data-action="fit"]').dispatchEvent(new MouseEvent("click"));
    expect(d.viewport.scale).not.toBe(s);
  });

  it("cuts long names short on the drawing and keeps them whole in the tooltip", () => {
    const def = clone(ITEM_TO_PR) as any;
    const long = "prepare-the-project-and-its-worktree-for-this-item";
    def.steps[long] = def.steps.project;
    delete def.steps.project;
    def.steps.intake.next[1].otherwise = long;
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(def) });
    const n = node(d, `step:${long}`);
    const name = n.querySelector(".chappa-adiag-name")!.textContent!;
    expect([...name].length).toBe(NAME_MAX);
    expect(name.endsWith("…")).toBe(true);
    expect(n.querySelector("title")!.textContent!.split("\n")[0]).toBe(long);
    for (const t of d.element.querySelectorAll(".chappa-adiag-l2, .chappa-adiag-l3")) {
      expect([...t.textContent!].length).toBeLessThanOrEqual(LINE_MAX);
    }
  });

  it("overlays a run: visited steps, counts, the current step and the matched rows", () => {
    const journey: Journey = {
      entry: 0,
      visits: [
        { step: "intake", row: 1 },
        { step: "project", row: 0 },
        { step: "plan", row: 0 },
        { step: "build", row: 0 },
        { step: "review", row: 0 },
        { step: "fix", row: 0 },
        { step: "review", row: null },
      ],
      current: "review",
    };
    const d = mount();
    expect(d.show({ mode: "run", bytes: bytesOf(ITEM_TO_PR), journey })).toEqual([]);
    expect(node(d, "step:review").hasAttribute("data-current")).toBe(true);
    expect(node(d, "step:fix").hasAttribute("data-visited")).toBe(true);
    expect(node(d, "step:publish").hasAttribute("data-unvisited")).toBe(true);
    expect(node(d, "step:review").querySelector(".chappa-adiag-count text")!.textContent).toBe("×2");
    expect(edge(d, "step:fix>step:review").getAttribute("data-taken")).toBe("1");
    expect(edge(d, "step:intake>ask:intake").hasAttribute("data-taken")).toBe(false);
    click(node(d, "step:review"));
    expect($(d, 'tr[data-row="0"]').getAttribute("data-matched")).toBe("1");
    expect($(d, 'tr[data-row="2"]').hasAttribute("data-matched")).toBe(false);
    expect($(d, ".chappa-adiag-panel").textContent).toContain("Visited 2 times");
    expect($(d, ".chappa-adiag-summary").textContent).toBe("7 visits");
  });

  it("reviews a change: added, changed and removed parts are marked, the rest is not", () => {
    const after = clone(MY_PR_FEEDBACK) as any;
    delete after.steps.push;
    after.steps.recheck.next[2].otherwise = "reply";
    after.steps.triage.role = "adversarial-reviewer";
    after.steps.notify = { kind: "script", run: "builtin:notify", next: [{ otherwise: "done" }] };
    after.steps.reply.next = [{ otherwise: "notify" }];
    const d = mount();
    expect(d.show({ mode: "change", bytes: bytesOf(after), before: bytesOf(MY_PR_FEEDBACK) })).toEqual([]);
    expect(node(d, "step:notify").getAttribute("data-mark")).toBe("added");
    expect(node(d, "step:push").getAttribute("data-mark")).toBe("removed");
    expect(node(d, "step:triage").getAttribute("data-mark")).toBe("changed");
    expect(node(d, "step:fix").getAttribute("data-mark")).toBe("same");
    expect(edge(d, "step:recheck>step:reply").getAttribute("data-mark")).toBe("changed");
    expect(edge(d, "step:push>step:reply").getAttribute("data-mark")).toBe("removed");
    expect(edge(d, "step:fix>step:recheck").getAttribute("data-mark")).toBe("same");
    expect($(d, '.chappa-adiag-junction[data-step="recheck"]').getAttribute("data-mark")).toBe("changed");
    expect($(d, '.chappa-adiag-junction[data-step="fix"]').hasAttribute("data-mark")).toBe(false);
    click($(d, '.chappa-adiag-junction[data-step="recheck"]'));
    const row = $(d, 'tr[data-row="2"]');
    expect(row.getAttribute("data-mark")).toBe("changed");
    expect(row.querySelector(".chappa-adiag-was")!.textContent).toBe("push");
    expect($(d, ".chappa-adiag-summary").textContent).toBe("1 added · 3 changed · 1 removed");
  });

  it("Escape clears a selection before it reaches the page", () => {
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(ITEM_TO_PR) });
    click(node(d, "step:plan"));
    const page = vi.fn();
    document.body.addEventListener("keydown", page);
    const canvas = $(d, ".chappa-adiag-canvas");
    canvas.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(d.selection).toBeNull();
    expect(page).not.toHaveBeenCalled();
    canvas.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(page).toHaveBeenCalledTimes(1);
  });
});

describe("the diagram shows what it was handed, exactly", () => {
  it("draws definition text only as text, with invisible and control characters made visible", () => {
    const def = clone(ITEM_TO_PR) as any;
    const evil = '<img src=x onerror="alert(1)">plan\u202Etxt.exe';
    def.steps[evil] = def.steps.plan;
    delete def.steps.plan;
    def.steps.project.next[0].otherwise = evil;
    def.steps[evil].role = "planner\u200B<b>bold</b>";
    def.steps.intake.next[0].ask = "Approve?\n<script>x()</script>";
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(def) });
    click(node(d, `step:${evil}`));
    // No markup from the definition became an element anywhere.
    expect(d.element.querySelectorAll("img, b, script").length).toBe(0);
    const name = node(d, `step:${evil}`).querySelector(".chappa-adiag-name")!.textContent!;
    expect(name.startsWith("<img src=x")).toBe(true);
    const panel = $<HTMLElement>(d, ".chappa-adiag-panel");
    expect(panel.querySelector("h3")!.textContent).toBe('<img src=x onerror="alert(1)">plan\\u{202e}txt.exe');
    expect(panel.textContent).toContain("planner\\u{200b}<b>bold</b>");
    expect(panel.textContent).not.toContain("\u202E");
    click(node(d, "ask:intake"));
    expect($(d, ".chappa-adiag-panel").textContent).toContain("Approve?\u240A<script>x()</script>");
  });

  it("shows a step's command and prompt whole in the side panel where the drawing cuts them short", () => {
    const def = clone(ITEM_TO_PR) as any;
    const run = `builtin:classify ${"--flag ".repeat(40)}--last`;
    const prompt = `Plan the change. ${"Then check it again. ".repeat(20)}End.`;
    def.steps.intake.run = run;
    def.steps.intake.prompt = prompt;
    const d = mount();
    d.show({ mode: "definition", bytes: bytesOf(def) });
    click(node(d, "step:intake"));
    const dd = [...$(d, ".chappa-adiag-panel").querySelectorAll("dt")].map((dt) => [dt.textContent, dt.nextElementSibling!.textContent]);
    expect(dd).toContainEqual(["run", run]);
    expect(dd).toContainEqual(["prompt", prompt]);
    const second = node(d, "step:intake").querySelector(".chappa-adiag-l2")!.textContent!;
    expect(second.length).toBeLessThan(run.length);
  });

  it("lists every problem with the bytes and keeps exactly the bytes it drew", () => {
    const def = clone(ITEM_TO_PR) as any;
    def.steps.review.next.pop();
    const bytes = bytesOf(def);
    const d = mount();
    const problems = d.show({ mode: "definition", bytes });
    expect(problems).toEqual(['step "review": the routing table has no fallback row']);
    const box = $<HTMLElement>(d, ".chappa-adiag-problems");
    expect(box.hidden).toBe(false);
    expect(box.textContent).toBe('step "review": the routing table has no fallback row');
    expect(d.bytes).toBe(bytes);
    // Unreadable bytes draw nothing at all rather than a stale picture.
    expect(d.show({ mode: "definition", bytes: "{not json" })).toEqual(["the definition is not valid JSON"]);
    expect(d.element.querySelectorAll(".chappa-adiag-node").length).toBe(0);
  });
});
