// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RUNS_EMPTY, RUNS_EMPTY_WAITING, AutomationView, type AutomationViewDeps } from "./runs_view";
import type { RunsLoad } from "./runs_model";
import type { AutomationRunDto, AutomationRunsDto } from "./runs_types";
import { NOW, gate, run, visit } from "./runs_fixtures";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

function deps(over: Partial<AutomationViewDeps> = {}): AutomationViewDeps & { [K in keyof AutomationViewDeps]: ReturnType<typeof vi.fn> } {
  return {
    now: vi.fn(() => NOW),
    onClose: vi.fn(),
    refresh: vi.fn(async () => {}),
    setStopped: vi.fn(async () => {}),
    act: vi.fn(async () => {}),
    confirm: vi.fn(async () => true),
    openItem: vi.fn(() => true),
    openLink: vi.fn(async () => {}),
    openRecord: vi.fn(),
    ...over,
  } as never;
}

const ready = (data: AutomationRunsDto): RunsLoad => ({ status: "ready", data, asOf: NOW });

function mounted(data: AutomationRunsDto, over: Partial<AutomationViewDeps> = {}) {
  const d = deps(over);
  const view = new AutomationView(d);
  document.body.appendChild(view.host);
  view.setActive(true);
  view.update(ready(data));
  return { view, d, host: view.host };
}

const rowIds = (host: HTMLElement): string[] => [...host.querySelectorAll<HTMLElement>(".chappa-auto-row")].map((r) => r.dataset.id!);
const button = (root: ParentNode, text: string): HTMLButtonElement =>
  [...root.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === text)!;
const runPage = (host: HTMLElement): HTMLElement | null => host.querySelector<HTMLElement>(".chappa-auto-run");

beforeEach(() => localStorage.clear());
afterEach(() => document.body.replaceChildren());

describe("the runs list", () => {
  it("lists the runs grouped by automation with the item, the step strip, the step and round, state, where and time", () => {
    const { host } = mounted({
      stopped: false,
      runs: [run("a"), run("b", { automationId: "fb", automationLabel: "Feedback on my PR", executor: { kind: "delegate", name: "night box" }, state: "queued", currentStep: null, visits: [] })],
    });
    expect([...host.querySelectorAll(".chappa-auto-group .chappa-dt-group-label")].map((e) => e.textContent)).toEqual(["▾ Work item to pull request", "▾ Feedback on my PR"]);
    expect(rowIds(host)).toEqual(["a", "b"]);
    const a = host.querySelector<HTMLElement>('.chappa-auto-row[data-id="a"]')!;
    expect(a.querySelector(".chappa-dt-num")?.textContent).toBe("T-a");
    expect(a.querySelector(".chappa-dt-main")?.textContent).toBe("Item a");
    expect([...a.querySelectorAll<HTMLElement>(".chappa-auto-step")].map((s) => s.dataset.state)).toEqual(["done", "done", "done", "current", "done", "todo"]);
    expect(a.querySelector(".chappa-auto-c-current")?.textContent).toBe("Review (round 2)");
    expect(a.querySelector(".chappa-auto-c-state")?.textContent).toBe("running");
    expect(a.querySelector(".chappa-auto-c-where")?.textContent).toBe("here");
    expect(a.querySelector(".chappa-auto-c-elapsed")?.textContent).toBe("30 min");
    const b = host.querySelector<HTMLElement>('.chappa-auto-row[data-id="b"]')!;
    expect(b.querySelector(".chappa-auto-c-where")?.textContent).toBe("night box");
    expect(b.querySelector(".chappa-auto-c-current")?.textContent).toBe("queued");
    expect(host.querySelector(".chappa-auto-counts")?.textContent).toBe("1 running");
  });

  it("the Waiting on me filter shows only runs with an open gate, is remembered, and says when nothing waits", () => {
    const { view, host } = mounted({ stopped: false, runs: [run("a"), run("w", { state: "waiting-person", gates: [gate("g1")] })] });
    expect(host.querySelector(".chappa-auto-counts")?.textContent).toBe("1 running · 1 waiting on you");
    const filter = button(host, "Waiting on me");
    expect(filter.getAttribute("aria-pressed")).toBe("false");
    filter.click();
    expect(rowIds(host)).toEqual(["w"]);
    expect(filter.getAttribute("aria-pressed")).toBe("true");
    expect(localStorage.length).toBeGreaterThan(0);
    view.update(ready({ stopped: false, runs: [run("a")] }));
    expect(rowIds(host)).toEqual([]);
    expect(host.querySelector(".chappa-sv-empty")?.textContent).toBe(RUNS_EMPTY_WAITING);
  });

  it("with no runs, or no engine in this build, says how runs appear and offers no switch", () => {
    const { view, host } = mounted({ stopped: false, runs: [] });
    expect(host.querySelector(".chappa-sv-empty")?.textContent).toBe(RUNS_EMPTY);
    view.update({ status: "missing" });
    expect(host.querySelector(".chappa-sv-empty")?.textContent).toBe(RUNS_EMPTY);
    expect(host.querySelector<HTMLButtonElement>(".chappa-auto-stop")!.hidden).toBe(true);
    expect(host.querySelector<HTMLButtonElement>(".chappa-auto-filter")!.hidden).toBe(true);
    view.update({ status: "error", message: "database is locked", data: { stopped: false, runs: [run("a")] }, asOf: NOW });
    expect(rowIds(host)).toEqual(["a"]);
    expect(host.querySelector(".chappa-sv-error")?.textContent).toBe("Could not read the automation runs: database is locked");
  });

  it("the stop switch asks first, then stops everything; allowing runs again needs no confirm", async () => {
    const confirm = vi.fn(async () => false);
    const { view, d, host } = mounted({ stopped: false, runs: [run("a")] }, { confirm });
    const stop = host.querySelector<HTMLButtonElement>(".chappa-auto-stop")!;
    expect(stop.textContent).toBe("Stop all");
    stop.click();
    await FLUSH();
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(d.setStopped).not.toHaveBeenCalled();
    confirm.mockResolvedValue(true);
    stop.click();
    await FLUSH();
    expect(d.setStopped).toHaveBeenCalledWith(true);
    view.update(ready({ stopped: true, runs: [run("a")] }));
    expect(stop.textContent).toBe("Allow runs again");
    expect(stop.dataset.on).toBe("true");
    expect(host.querySelector(".chappa-sv-notice")?.textContent).toContain("Automations are stopped");
    confirm.mockClear();
    stop.click();
    await FLUSH();
    expect(confirm).not.toHaveBeenCalled();
    expect(d.setStopped).toHaveBeenLastCalledWith(false);
  });

  it("keyboard: Down / j walk the runs, Enter opens one", () => {
    const { host } = mounted({ stopped: false, runs: [run("a"), run("b"), run("c")] });
    host.focus();
    host.dispatchEvent(new KeyboardEvent("keydown", { key: "j", bubbles: true, cancelable: true }));
    const titles = [...host.querySelectorAll<HTMLElement>(".chappa-auto-row .chappa-dt-main")];
    expect(document.activeElement).toBe(titles[0]);
    titles[0].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
    expect(document.activeElement).toBe(titles[1]);
    titles[1].dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    expect(runPage(host)?.dataset.run).toBe(titles[1].closest<HTMLElement>(".chappa-auto-row")!.dataset.id);
  });
});

describe("the run page", () => {
  it("is drilled into from a row and left by its back arrow or Escape, back to the list", () => {
    const { view, d, host } = mounted({ stopped: false, runs: [run("a")] });
    host.querySelector<HTMLElement>('.chappa-auto-row[data-id="a"] .chappa-dt-main')!.click();
    const page = runPage(host)!;
    expect(page).not.toBeNull();
    expect(view.openRunId).toBe("a");
    const arrow = page.querySelector<HTMLButtonElement>(".chappa-back-arrow")!;
    expect(arrow.getAttribute("aria-label")).toBe("Back to Automation");
    expect(page.querySelector(".chappa-page-title")?.textContent).toBe("Work item to pull request: Item a");
    arrow.click();
    expect(runPage(host)).toBeNull();
    expect(view.openRun("a")).toBe(true);
    host.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    expect(runPage(host)).toBeNull();
    // At the list's top, Escape is the tab's own back.
    host.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    expect(d.onClose).toHaveBeenCalledTimes(1);
    expect(view.openRun("missing")).toBe(false);
  });

  it("shows the visit timeline with values, routing, findings and the agent record, which opens by id", () => {
    const r = run("a", {
      visits: [
        visit("review", 1, {
          values: { skill: "/reviewer" },
          routed: { row: 1, goto: "fix", why: "findings.blocking > 0" },
          findings: [{ kind: "issue", blocking: true, file: "src/a.ts", line: 3, claim: "Off by one", status: "open" }],
          recordId: "rec-9",
        }),
        visit("fix", 1, { state: "started", endedUtc: null }),
      ],
      currentStep: "fix",
    });
    const { view, d, host } = mounted({ stopped: false, runs: [r] });
    view.openRun("a");
    const page = runPage(host)!;
    const visits = [...page.querySelectorAll<HTMLElement>(".chappa-auto-visit")];
    expect(visits.map((v) => v.dataset.visit)).toEqual(["review#1", "fix#1"]);
    expect(visits[0].querySelector(".chappa-auto-values")?.textContent).toBe("skill = /reviewer");
    expect(visits[0].querySelector(".chappa-auto-routed")?.textContent).toBe("→ Fix (row 1): findings.blocking > 0");
    expect(visits[0].querySelector(".chappa-auto-finding")?.textContent).toBe("blocking · issue Off by one src/a.ts:3");
    visits[0].querySelector<HTMLButtonElement>("button[data-record]")!.click();
    expect(d.openRecord).toHaveBeenCalledWith("rec-9");
    expect(visits[1].querySelector("button[data-record]")).toBeNull();
  });

  it("asks for each action against the revision it showed; skip, send back and stop are confirmed first", async () => {
    const { view, d, host } = mounted({ stopped: false, runs: [run("a", { revision: 7 })] });
    view.openRun("a");
    const page = runPage(host)!;
    page.querySelector<HTMLButtonElement>('button[data-action="rerun"]')!.click();
    await FLUSH();
    expect(d.act).toHaveBeenLastCalledWith(expect.objectContaining({ id: "a", revision: 7 }), { kind: "rerun", step: "review" });
    vi.mocked(d.confirm).mockResolvedValueOnce(false);
    runPage(host)!.querySelector<HTMLButtonElement>('button[data-action="skip"]')!.click();
    await FLUSH();
    expect(d.act).toHaveBeenCalledTimes(1);
    runPage(host)!.querySelector<HTMLButtonElement>('button[data-action="skip"]')!.click();
    await FLUSH();
    expect(d.act).toHaveBeenLastCalledWith(expect.objectContaining({ revision: 7 }), { kind: "skip", step: "review" });
    const back = runPage(host)!.querySelector<HTMLSelectElement>(".chappa-auto-send-back")!;
    expect([...back.options].map((o) => o.value)).toEqual(["", "intake", "plan", "build", "fix"]);
    back.value = "plan";
    back.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(d.act).toHaveBeenLastCalledWith(expect.objectContaining({ revision: 7 }), { kind: "send-back", step: "plan" });
    runPage(host)!.querySelector<HTMLButtonElement>('button[data-action="stop"]')!.click();
    await FLUSH();
    expect(d.act).toHaveBeenLastCalledWith(expect.objectContaining({ revision: 7 }), { kind: "stop" });
    expect(d.confirm).toHaveBeenCalledTimes(4);
  });

  it("a gate on the page is answered with Continue, by its id", async () => {
    const { view, d, host } = mounted({ stopped: false, runs: [run("a", { state: "waiting-person", currentStep: "publish", gates: [gate("g1")] })] });
    view.openRun("a");
    const box = runPage(host)!.querySelector<HTMLElement>('.chappa-auto-gate[data-gate="g1"]')!;
    expect(box.querySelector(".chappa-auto-gate-ask")?.textContent).toBe("Publish the draft pull request?");
    box.querySelector<HTMLButtonElement>('button[data-action="continue"]')!.click();
    await FLUSH();
    expect(d.act).toHaveBeenCalledWith(expect.objectContaining({ id: "a" }), { kind: "continue", gate: "g1" });
  });

  it("a finished run offers no action, and a run the engine stops listing says so", () => {
    const { view, host } = mounted({ stopped: false, runs: [run("a", { state: "done", currentStep: null, endedUtc: "2026-01-15T10:20:00Z" })] });
    view.openRun("a");
    expect(runPage(host)!.querySelectorAll(".chappa-auto-run-actions > *").length).toBe(0);
    view.update(ready({ stopped: false, runs: [] }));
    expect(runPage(host)!.querySelector(".chappa-dt-page-gone")?.textContent).toBe("This automation run is no longer listed.");
    view.setActive(false);
    view.dropStale(() => true);
    expect(runPage(host)).toBeNull();
  });

  it("the run page opens the item's link only through the source's trusted-host check", () => {
    const opened = vi.spyOn(window, "open").mockImplementation(() => null);
    const { view, d, host } = mounted({ stopped: false, runs: [run("a")] });
    view.openRun("a");
    button(runPage(host)!, "Open ↗").click();
    expect(d.openLink).toHaveBeenCalledWith("tracker", "https://tracker.example/T-a");
    expect(opened).not.toHaveBeenCalled();
    expect(runPage(host)!.querySelector("a[href]")).toBeNull();
    button(runPage(host)!, "Show").click();
    expect(d.openItem).toHaveBeenCalledWith(expect.objectContaining({ id: "a" }));
    opened.mockRestore();
  });

  it("a run's ask, item, values and findings show their invisible characters made visible, as text", () => {
    const hostile: AutomationRunDto = run("a", {
      automationLabel: "Triage\u200b",
      item: { kind: "work-item", sourceId: "tracker", key: "T-1", title: "<img src=x onerror=alert(1)> Fix\u202e gpj.exe", url: null },
      state: "waiting-person",
      currentStep: "publish",
      gates: [gate("g1", { ask: "Approve?\u2066 <b>all</b>" })],
      visits: [
        visit("review", 1, {
          values: { skill: "/review\u200d" },
          findings: [{ kind: "nit", blocking: false, file: null, line: null, claim: "Looks fine\u202e <script>x</script>", status: "open" }],
        }),
      ],
    });
    const { view, host } = mounted({ stopped: false, runs: [hostile] });
    const row = host.querySelector<HTMLElement>('.chappa-auto-row[data-id="a"]')!;
    expect(row.querySelector(".chappa-dt-main")?.textContent).toBe("<img src=x onerror=alert(1)> Fix\\u{202e} gpj.exe");
    expect(host.querySelector(".chappa-auto-group .chappa-dt-group-label")?.textContent).toBe("▾ Triage\\u{200b}");
    view.openRun("a");
    const page = runPage(host)!;
    expect(page.querySelector(".chappa-auto-gate-ask")?.textContent).toBe("Approve?\\u{2066} <b>all</b>");
    expect(page.querySelector(".chappa-auto-values")?.textContent).toBe("skill = /review\\u{200d}");
    expect(page.querySelector(".chappa-auto-finding")?.textContent).toContain("Looks fine\\u{202e} <script>x</script>");
    expect(host.querySelector("img, script, b")).toBeNull();
  });
});
