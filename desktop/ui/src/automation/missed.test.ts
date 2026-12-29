// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { MISSED_SECTION_ID, canRunNow, clockText, delayChip, missedSection, missedText } from "./missed";
import { AutomationView, type AutomationViewDeps } from "./runs_view";
import { buildRunsModel } from "./runs_model";
import type { AutomationRunsDto, DelayDto, MissedNoticeDto } from "./runs_types";
import { NOW, run } from "./runs_fixtures";
import { buildNeedsYou } from "../sources/needs_you";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

const FROM = "2026-01-14T23:40:00Z";
const TO = "2026-01-15T06:55:00Z";

function notice(over: Partial<MissedNoticeDto> = {}): MissedNoticeDto {
  return { gap: 4, fromUtc: FROM, toUtc: TO, cause: "slept", delayed: ["a", "b", "c", "d"], missed: ["e"], missedWindows: 1, held: ["e"], ...over };
}

function delay(over: Partial<DelayDto> = {}): DelayDto {
  return { window: null, untilUtc: null, offer: false, late: null, ...over };
}

const time = (iso: string): string => new Date(iso).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });

afterEach(() => document.body.replaceChildren());

describe("missed-time notices", () => {
  it("say when automation did not run, why, and what it held up", () => {
    const text = missedText(notice());
    expect(text).toContain(`between ${time(FROM)} and `);
    expect(text).toContain(time(TO));
    expect(text).toContain("(the machine was asleep)");
    expect(text).toContain("4 runs were delayed, 1 run window was missed.");
    expect(missedText(notice({ cause: "closed", delayed: ["a"], missedWindows: 0 }))).toContain("(the app was closed). 1 run was delayed.");
    expect(missedText(notice({ cause: "stopped" }))).toContain("the app stopped without closing");
  });

  it("put the day in front of a time on another day", () => {
    expect(clockText(TO, TO)).toBe(time(TO));
    const other = clockText("2026-01-17T12:00:00Z", TO);
    expect(other.endsWith(time("2026-01-17T12:00:00Z"))).toBe(true);
    expect(other.length).toBeGreaterThan(time("2026-01-17T12:00:00Z").length);
  });

  it("become the first Needs you section, with Run now while they hold runs and Dismiss after", () => {
    const runNow = vi.fn();
    const dismiss = vi.fn();
    expect(missedSection([], { runNow, dismiss })).toBeNull();
    const section = missedSection([notice(), notice({ gap: 9, held: [] })], { runNow, dismiss })!;
    expect(section.id).toBe(MISSED_SECTION_ID);
    expect(section.rows.map((r) => r.local?.label)).toEqual(["Run now", "Dismiss"]);
    expect(section.rows.every((r) => r.counted)).toBe(true);
    section.rows[0].local!.run();
    expect(runNow).toHaveBeenCalledWith(4);
    section.rows[1].local!.run();
    expect(dismiss).toHaveBeenCalledWith(9);
    const model = buildNeedsYou({ terminals: [], terminalsSection: false, work: [], prs: null, attention: [], needsUpdate: [], automationMissed: section });
    expect(model.sections[0]?.id).toBe(MISSED_SECTION_ID);
  });
});

describe("a run's hold", () => {
  it("reads as its window, waiting for you, delayed or a missed window", () => {
    expect(delayChip(run("a", { state: "queued" }))).toBeNull();
    expect(delayChip(run("a", { state: "queued", delay: delay({ window: "22:00-06:00", untilUtc: TO }) }))?.text).toBe("window 22:00-06:00");
    expect(delayChip(run("a", { state: "queued", delay: delay({ offer: true }) }))?.text).toBe("waits for you");
    const late = { kind: "missed-window" as const, fromUtc: FROM, toUtc: TO, cause: "slept" as const, windowOpenedUtc: "2026-01-15T01:00:00Z", windowClosedUtc: "2026-01-15T02:00:00Z" };
    const missed = delayChip(run("a", { state: "queued", delay: delay({ window: "01:00-02:00", late }) }))!;
    expect(missed.text).toBe("missed window");
    expect(missed.title).toContain(time("2026-01-15T01:00:00Z"));
    expect(delayChip(run("a", { state: "running", delay: delay({ late: { ...late, kind: "delayed" } }) }))?.text).toBe("delayed");
    // Once the run finished, its old lateness is history, not a state.
    expect(delayChip(run("a", { state: "done", delay: delay({ late }) }))).toBeNull();
    expect(canRunNow(run("a", { state: "queued", delay: delay({ offer: true }) }))).toBe(true);
    expect(canRunNow(run("a", { state: "running", delay: delay({ window: "01:00-02:00" }) }))).toBe(false);
  });

  it("is the chip the runs list shows in place of queued", () => {
    const model = buildRunsModel({ stopped: false, runs: [run("a", { state: "queued", delay: delay({ offer: true }) })] }, { waitingOnly: false, now: NOW });
    expect(model.groups[0].rows[0].chip.text).toBe("waits for you");
  });
});

function deps(over: Partial<AutomationViewDeps> = {}): AutomationViewDeps {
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
    ...over,
  };
}

function mounted(data: AutomationRunsDto, over: Partial<AutomationViewDeps> = {}) {
  const d = deps(over);
  const view = new AutomationView(d);
  document.body.appendChild(view.host);
  view.setActive(true);
  view.update({ status: "ready", data, asOf: NOW });
  return { view, d, host: view.host };
}

const button = (root: ParentNode, text: string): HTMLButtonElement | undefined =>
  [...root.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === text);

describe("the Automation tab", () => {
  it("states a missed period above the runs with Run now for all it held, and Dismiss", async () => {
    const runNowMissed = vi.fn(async () => {});
    const dismissMissed = vi.fn(async () => {});
    const { host, view } = mounted({ stopped: false, runs: [run("e", { state: "queued" })], missed: [notice()] }, { runNowMissed, dismissMissed });
    const row = host.querySelector<HTMLElement>(".chappa-auto-missed-row")!;
    expect(row.textContent).toContain("4 runs were delayed, 1 run window was missed.");
    button(row, "Run now")!.click();
    await FLUSH();
    expect(runNowMissed).toHaveBeenCalledWith(4);
    button(row, "Dismiss")!.click();
    expect(dismissMissed).toHaveBeenCalledWith(4);
    // Nothing still held: no Run now.
    view.update({ status: "ready", data: { stopped: false, runs: [], missed: [notice({ held: [] })] }, asOf: NOW });
    expect(button(host.querySelector(".chappa-auto-missed-row")!, "Run now")).toBeUndefined();
    view.update({ status: "ready", data: { stopped: false, runs: [] }, asOf: NOW });
    expect(host.querySelector(".chappa-auto-missed-row")).toBeNull();
  });

  it("says why the intake rules are not in force", () => {
    const { host } = mounted({ stopped: false, runs: [], intakeProblem: "The intake file could not be read: line 3" });
    expect(host.querySelector(".chappa-sv-error")?.textContent).toBe("The intake file could not be read: line 3");
  });

  it("a held run's page offers Run now for that run alone", async () => {
    const runNow = vi.fn(async () => {});
    const { view, host } = mounted({ stopped: false, runs: [run("h", { state: "queued", delay: delay({ window: "22:00-06:00", untilUtc: TO }) }), run("r")] }, { runNow });
    view.openRun("h");
    const page = host.querySelector<HTMLElement>(".chappa-auto-run")!;
    expect(page.textContent).toContain("window 22:00-06:00");
    page.querySelector<HTMLButtonElement>('button[data-action="run-now"]')!.click();
    await FLUSH();
    expect(runNow).toHaveBeenCalledWith(expect.objectContaining({ id: "h" }));
    view.openRun("r");
    expect(host.querySelector('.chappa-auto-run button[data-action="run-now"]')).toBeNull();
  });
});
