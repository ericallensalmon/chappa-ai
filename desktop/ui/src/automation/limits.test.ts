// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { AutomationView, type AutomationViewDeps } from "./runs_view";
import { costText, keepAwakeText, usageText, visitTimeline } from "./runs_model";
import type { AutomationRunsDto, KeepAwakeDto } from "./runs_types";
import { NOW, run, visit } from "./runs_fixtures";
import { AutomationLimitsSection } from "../automation_limits_section";
import { clampAutomationLimits, clampSettings, defaultAutomationLimits, defaultSettings } from "../settings";
import { stubSettings } from "../term/test-utils";

const FLUSH = async (): Promise<void> => {
  await Promise.resolve();
  await Promise.resolve();
};

afterEach(() => document.body.replaceChildren());

function awake(over: Partial<KeepAwakeDto> = {}): KeepAwakeDto {
  return { on: true, wanted: true, held: true, problem: null, ...over };
}

function deps(): AutomationViewDeps {
  return {
    now: () => NOW,
    onClose: vi.fn(),
    refresh: vi.fn(async () => {}),
    setStopped: vi.fn(async () => {}),
    act: vi.fn(async () => {}),
    confirm: vi.fn(async () => true),
    openItem: vi.fn(() => true),
    openLink: vi.fn(async () => {}),
    openRecord: vi.fn(),
  };
}

function mounted(data: AutomationRunsDto) {
  const view = new AutomationView(deps());
  document.body.appendChild(view.host);
  view.setActive(true);
  view.update({ status: "ready", data, asOf: NOW });
  return { view, host: view.host };
}

describe("the automation limits as settings", () => {
  it("default to two agents, the floors and budgets, and keep-awake off", () => {
    expect(defaultSettings().automation).toEqual(defaultAutomationLimits());
    expect(defaultAutomationLimits()).toMatchObject({ maxAgents: 2, keepAwake: false });
  });

  it("a hand edit cannot switch a cap off, and a bad value resets only itself", () => {
    const l = clampAutomationLimits({ maxAgents: 0, runSpendCents: -1, visitMinutes: "x", requestsPerHour: 1e9, keepAwake: "yes", minFreeMemoryMb: 0 });
    expect(l.maxAgents).toBe(1);
    expect(l.runSpendCents).toBe(1);
    expect(l.visitMinutes).toBe(60);
    expect(l.requestsPerHour).toBe(10000);
    expect(l.keepAwake).toBe(false);
    expect(l.minFreeMemoryMb).toBe(0);
    expect(clampAutomationLimits(7)).toEqual(defaultAutomationLimits());
  });

  it("survive a whole-settings write of another setting", () => {
    const s = clampSettings({ ...defaultSettings(), automation: { ...defaultAutomationLimits(), maxAgents: 5, keepAwake: true } });
    const after = clampSettings({ ...s, fontSize: 16 });
    expect(after.automation.maxAgents).toBe(5);
    expect(after.automation.keepAwake).toBe(true);
  });

  it("are set on the Agents tab: dollars typed, cents stored, the clamped value shown, no Save button", async () => {
    const settings = stubSettings({}, (s) => clampSettings(s));
    await settings.store.load();
    const el = new AutomationLimitsSection({ settings: settings.store });
    document.body.appendChild(el.element);
    el.activate();
    const get = (key: string) => el.element.querySelector<HTMLInputElement>(`[data-setting="automation.${key}"]`)!;
    expect(get("maxAgents").value).toBe("2");
    expect(get("runSpendCents").value).toBe("5.00");
    expect(el.element.textContent).not.toMatch(/\bSave\b/);
    get("runSpendCents").value = "12.5";
    get("runSpendCents").dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.automation.runSpendCents).toBe(1250);
    get("maxAgents").value = "0";
    get("maxAgents").dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.automation.maxAgents).toBe(1);
    expect(get("maxAgents").value).toBe("1");
    const keep = get("keepAwake");
    expect(keep.checked).toBe(false);
    keep.checked = true;
    keep.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.automation.keepAwake).toBe(true);
    // The help says what it cannot prevent.
    expect(el.element.textContent).toContain("close the lid");
    el.dispose();
  });
});

describe("what a visit's agent used", () => {
  it("reads as model, tokens and cost, and as nothing when the tool reported none", () => {
    expect(usageText({ model: "opus-x", usage: { inputTokens: 1200, outputTokens: 300, cacheReadTokens: 0, cacheWriteTokens: 0, reasoningTokens: 0 }, costMicros: 120_000 })).toBe(
      "model opus-x · 1,200 in · 300 out · $0.12",
    );
    expect(usageText({})).toBeNull();
    expect(costText(5)).toBe("<$0.01");
    const t = visitTimeline(run("a", { visits: [visit("review", 1, { model: "m", costMicros: 2_000_000 })] }), NOW);
    expect(t[0].usage).toBe("model m · $2.00");
  });
});

describe("the keep-awake line in the header", () => {
  it("shows only while the setting is on and there is work, and says when the hold was refused", () => {
    expect(keepAwakeText(undefined)).toBeNull();
    expect(keepAwakeText(awake({ on: false }))).toBeNull();
    expect(keepAwakeText(awake({ wanted: false, held: false }))).toBeNull();
    expect(keepAwakeText(awake())).toEqual({ text: "Keeping the machine awake", warn: false });
    expect(keepAwakeText(awake({ held: false, problem: "no system bus" }))).toEqual({ text: "Could not keep the machine awake: no system bus", warn: true });
  });

  it("is in the Automation tab's header, and gone while automations are stopped", () => {
    const { view, host } = mounted({ stopped: false, runs: [run("a")], keepAwake: awake({ held: false, problem: "refused" }) });
    const line = host.querySelector<HTMLElement>(".chappa-auto-awake")!;
    expect(line.hidden).toBe(false);
    expect(line.textContent).toBe("Could not keep the machine awake: refused");
    expect(line.dataset.warn).toBe("true");
    view.update({ status: "ready", data: { stopped: true, runs: [run("a")], keepAwake: awake() }, asOf: NOW });
    expect(line.hidden).toBe(true);
  });
});
