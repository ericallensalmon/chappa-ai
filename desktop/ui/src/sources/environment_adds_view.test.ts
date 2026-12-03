// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { buildEnvironmentModel, type EnvSourceInfo } from "./environment_model";
import { EnvironmentView, type EnvironmentViewInput } from "./environment_view";
import { fixture, healthFixture, payload } from "./test-utils";
import type { SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const ok: ipc.ActionVerdictDto = { enabled: true, reason: null, hidden: false, cwd: null, tool: null };
const action = (a: Record<string, unknown> & { id: string; label: string }): ipc.SourceActionDto => ({
  action: { kind: "endpoint", mutates: false, confirm: null, params: null, note: null, ...a } as unknown as ipc.SourceActionDto["action"],
  verdict: ok,
  needsPrompt: false,
});

// What Rust judges for each source's own (`key: null`) actions: the stack
// knows only its own ids, the health source only its own.
const STACK_IDS = ["bring-up"];
const HEALTH_IDS = ["recheck-endpoints", "endpoint-health"];
function deps(): SourceViewDeps {
  return {
    actions: vi.fn(async (sourceId: string, _view: string, key: string | null) => {
      if (key !== null) return [];
      if (sourceId === "fx") return STACK_IDS.map((id) => action({ id, label: id }));
      if (sourceId === "hs") return HEALTH_IDS.map((id) => action({ id, label: id }));
      return [];
    }),
    run: vi.fn(async () => ({ kind: "done", message: "ok" }) as unknown as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: () => {},
    now: () => Date.parse("2026-01-15T10:03:00Z"),
  };
}

const listing = [
  { id: "fx", label: "Fixture", trusted: true, manifestId: "fixture", views: [] },
  { id: "hs", label: "Endpoint health", trusted: true, manifestId: "health", views: [] },
] as unknown as (ipc.SourceDto & EnvSourceInfo)[];

function input(over: Record<string, unknown> = {}): EnvironmentViewInput {
  const payloads = [
    payload("fx", fixture("environment"), { sourceLabel: "Fixture" }),
    payload("hs", { ...healthFixture("environment"), ...over }, { sourceLabel: "Endpoint health" }),
  ];
  return { model: buildEnvironmentModel(payloads, [], listing), servedBy: ["Fixture", "Endpoint health"], versions: { fx: 1, hs: 1 }, sources: listing };
}

const q = (v: EnvironmentView, sel: string) => v.host.querySelector<HTMLElement>(sel);
const all = (v: EnvironmentView, sel: string) => [...v.host.querySelectorAll<HTMLElement>(sel)];

beforeEach(() => window.localStorage.clear());
afterEach(() => document.querySelectorAll(".chappa-dialog-backdrop, .chappa-dialog").forEach((d) => d.remove()));

describe("EnvironmentView: parts another source adds", () => {
  it("draws them in the stack's block, after its own, each with a from chip", async () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    await FLUSH();
    expect(all(v, ".chappa-env-block").map((b) => b.dataset.source)).toEqual(["fx"]);
    expect(q(v, ".chappa-env-source")!.textContent).toBe("Fixture");
    // The banner comes after the stack's own, labelled.
    const banners = all(v, ".chappa-env-banners .chappa-banner");
    const added = banners[banners.length - 1];
    expect(added.dataset.banner).toBe("error-budget");
    expect(added.querySelector(".chappa-from")?.textContent).toBe("from Endpoint health");
    expect(banners.slice(0, -1).every((b) => b.querySelector(".chappa-from") === null)).toBe(true);
    // The warning is a header chip of its source.
    const chip = all(v, ".chappa-env-qchip").find((c) => c.dataset.from === "hs")!;
    expect(chip.textContent).toContain("/api/export");
    expect(chip.querySelector(".chappa-from")?.textContent).toBe("from Endpoint health");
    v.dispose();
  });

  it("its buttons, Details actions and panel are asked of and run through the adding source only", async () => {
    const d = deps();
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    v.update(input());
    await FLUSH();
    // The header holds the stack's buttons, then its own.
    const header = q(v, ".chappa-sv-header .chappa-sv-header-actions")!;
    expect([...header.querySelectorAll<HTMLElement>(".chappa-sv-action")].map((b) => b.dataset.action)).toEqual(["bring-up", "recheck-endpoints"]);
    header.querySelector<HTMLButtonElement>('[data-action="recheck-endpoints"]')!.click();
    await FLUSH();
    expect(d.run).toHaveBeenLastCalledWith("hs", "environment", null, "recheck-endpoints", false, null);
    // Its Details section, with its panel action, run through it.
    q(v, ".chappa-env-details-toggle")!.click();
    await FLUSH();
    v.update(input());
    await FLUSH();
    const grid = q(v, '.chappa-env-qdetails dl[data-section="endpoint-health"]')!;
    expect(grid.dataset.from).toBe("hs");
    const panelBtn = q(v, '.chappa-env-qdetails .chappa-sv-action[data-action="endpoint-health"]')!;
    panelBtn.click();
    await FLUSH();
    expect((d.run as ReturnType<typeof vi.fn>).mock.calls.at(-1)!.slice(0, 4)).toEqual(["hs", "environment", null, "endpoint-health"]);
    // Nothing of the adding source was asked of the stack, nor run as it.
    for (const call of (d.run as ReturnType<typeof vi.fn>).mock.calls) expect(call[0]).toBe("hs");
    v.host.remove();
    v.dispose();
  });

  it("the Details page lists the stack's sections, then the added ones labelled and run through their source", async () => {
    const d = deps();
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    v.update(input());
    q(v, ".chappa-env-details-toggle")!.click();
    q(v, ".chappa-env-qdetails .chappa-env-details-link")!.click();
    await FLUSH();
    const page = q(v, ".chappa-env-facts-page")!;
    const blocks = [...page.querySelectorAll<HTMLElement>(".chappa-secs")];
    expect(blocks.map((b) => b.dataset.from ?? "")).toEqual(["", "hs"]);
    expect(blocks[1].querySelector(".chappa-sec-head .chappa-from")?.textContent).toBe("from Endpoint health");
    expect(blocks[0].querySelector(".chappa-from")).toBeNull();
    blocks[1].querySelector<HTMLButtonElement>('.chappa-sv-action[data-action="endpoint-health"]')!.click();
    await FLUSH();
    expect((d.run as ReturnType<typeof vi.fn>).mock.calls.at(-1)!.slice(0, 4)).toEqual(["hs", "environment", null, "endpoint-health"]);
    v.host.remove();
    v.dispose();
  });

  it("a stack that is not here: the adding answer is its own entry with its title and a muted note", () => {
    const v = new EnvironmentView(deps());
    v.update(input({ adds: { source: "stack:elsewhere" }, title: "Prod health" }));
    expect(all(v, ".chappa-env-block").map((b) => b.dataset.source)).toEqual(["fx", "hs"]);
    const block = q(v, '.chappa-env-block[data-source="hs"]')!;
    expect(block.querySelector(".chappa-env-source")?.textContent).toBe("Prod health");
    expect(block.querySelector(".chappa-env-note")?.textContent).toBe("adds to stack:elsewhere, which is not here");
    expect(q(v, '.chappa-env-block[data-source="fx"] .chappa-env-note')!.textContent).toBe("");
    v.dispose();
  });
});
