// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { setPlatform } from "../platform";
import { PanelPage } from "./panel_view";
import { PAGE_FEEDS, isRefreshKey, refreshStarted } from "./refresh";
import { REFRESH_START_GRACE_MS, ViewFrame, type SourceViewDeps } from "./view_common";

afterEach(() => {
  setPlatform(null);
  vi.useRealTimers();
});

const key = (over: Partial<KeyboardEvent>) =>
  ({ key: "", code: "", ctrlKey: false, metaKey: false, altKey: false, ...over }) as KeyboardEvent;

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

const fresh = (refreshing: boolean) => ({ asOf: null, refreshing, notices: [], errors: [] });

function deps(over: Partial<SourceViewDeps> = {}): SourceViewDeps {
  return {
    actions: async () => [],
    run: vi.fn(),
    openLink: async () => {},
    onClose: () => {},
    say: () => {},
    now: () => 0,
    ...over,
  } as SourceViewDeps;
}

describe("refresh keys", () => {
  it("are F5 and the app modifier + R, which are also the webview's reload keys", () => {
    setPlatform("other");
    expect(isRefreshKey(key({ key: "F5", code: "F5" }))).toBe(true);
    expect(isRefreshKey(key({ key: "F5", code: "F5", ctrlKey: true }))).toBe(true);
    expect(isRefreshKey(key({ key: "r", code: "KeyR", ctrlKey: true }))).toBe(true);
    expect(isRefreshKey(key({ key: "R", code: "KeyR", ctrlKey: true, shiftKey: true } as Partial<KeyboardEvent>))).toBe(true);
    expect(isRefreshKey(key({ key: "r", code: "KeyR" }))).toBe(false);
    expect(isRefreshKey(key({ key: "r", code: "KeyR", ctrlKey: true, altKey: true }))).toBe(false);
    expect(isRefreshKey(key({ key: "r", code: "KeyR", metaKey: true }))).toBe(false);
    expect(isRefreshKey(key({ key: "F6", code: "F6" }))).toBe(false);
    setPlatform("mac");
    expect(isRefreshKey(key({ key: "r", code: "KeyR", metaKey: true }))).toBe(true);
    expect(isRefreshKey(key({ key: "r", code: "KeyR", ctrlKey: true }))).toBe(false);
  });
});

describe("refresh outcomes", () => {
  it("count as started when any view polls now or was polling already", () => {
    const of = (...outcomes: ("queued" | "refreshing" | "just_refreshed")[]) => ({
      views: outcomes.map((outcome, i) => ({ sourceId: "s", view: `v${i}`, outcome })),
    });
    expect(refreshStarted(of("just_refreshed", "just_refreshed"))).toBe(false);
    expect(refreshStarted(of("queued"))).toBe(true);
    expect(refreshStarted(of("refreshing", "just_refreshed"))).toBe(true);
    expect(refreshStarted(of())).toBe(false);
  });

  it("each page asks only for the views it is drawn from", () => {
    // Work shows PR chips and PRs show item keys: each polls the other too.
    expect([...PAGE_FEEDS.work].sort()).toEqual(["prs", "work"]);
    expect([...PAGE_FEEDS.prs].sort()).toEqual(["prs", "work"]);
    expect([...PAGE_FEEDS.attention].sort()).toEqual(["attention", "prs", "work"]);
    expect(PAGE_FEEDS.environment).toEqual(["environment"]);
  });
});

describe("a view's Refresh", () => {
  it("is absent without a way to refresh", () => {
    const frame = new ViewFrame("Work", "work", () => {});
    expect(frame.host.querySelector('[data-action="refresh"]')).toBeNull();
  });

  it("asks once, spins until the poll it started has answered, and stops after the grace without one", async () => {
    vi.useFakeTimers();
    let answer!: (started: boolean) => void;
    const refresh = vi.fn(() => new Promise<boolean>((resolve) => (answer = resolve)));
    const frame = new ViewFrame("Work", "work", () => {}, refresh);
    const btn = frame.host.querySelector<HTMLButtonElement>('[data-action="refresh"]')!;
    expect(btn.title).toMatch(/F5/);
    btn.click();
    btn.click();
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(btn.classList.contains("spinning")).toBe(true);
    answer(true);
    await vi.advanceTimersByTimeAsync(0);
    // Asked, the start not heard of yet: still spinning.
    expect(btn.classList.contains("spinning")).toBe(true);
    frame.paintStatus(fresh(true), [], 0);
    expect(btn.classList.contains("spinning")).toBe(true);
    frame.paintStatus(fresh(false), [], 0);
    expect(btn.classList.contains("spinning")).toBe(false);

    // A start that never shows: the spinner gives up after the grace.
    void frame.refreshNow();
    answer(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(btn.classList.contains("spinning")).toBe(true);
    await vi.advanceTimersByTimeAsync(REFRESH_START_GRACE_MS + 1);
    expect(btn.classList.contains("spinning")).toBe(false);

    // Nothing started (just refreshed, or refused): it stops at once.
    void frame.refreshNow();
    answer(false);
    await vi.advanceTimersByTimeAsync(0);
    expect(btn.classList.contains("spinning")).toBe(false);
    frame.dispose();
  });

  it("an extra click while a poll runs or just ran is silent: it spins on, or nothing happens", async () => {
    const outcome = { started: true };
    const refresh = vi.fn(async () => outcome.started);
    const frame = new ViewFrame("Work", "work", () => {}, refresh);
    const btn = frame.host.querySelector<HTMLButtonElement>('[data-action="refresh"]')!;
    // A poll in flight: the click joins it and the button keeps spinning.
    frame.paintStatus(fresh(true), [], 0);
    btn.click();
    await FLUSH();
    expect(btn.classList.contains("spinning")).toBe(true);
    frame.paintStatus(fresh(false), [], 0);
    expect(btn.classList.contains("spinning")).toBe(false);
    // Polled a moment ago: nothing is asked of the source; no message.
    outcome.started = false;
    btn.click();
    await FLUSH();
    expect(btn.classList.contains("spinning")).toBe(false);
    frame.dispose();
  });

  it("refreshes the page drilled into on top instead of the view under it", async () => {
    const refresh = vi.fn(async () => true);
    const panel = vi.fn(async () => ({ title: "Deploys" }));
    const d = deps({ panel });
    const frame = new ViewFrame("Environment", "environment", () => {}, refresh);
    const page = new PanelPage(d, { sourceId: "s", sourceLabel: "Stack", label: "Deploys", endpoint: "/deploys" }, { title: "Deploys" }, () => frame.popSubpage(), 0);
    frame.pushSubpage(page);
    await frame.refreshNow();
    expect(panel).toHaveBeenCalledTimes(1);
    expect(refresh).not.toHaveBeenCalled();
    // Its own button too, joining a fetch on its way rather than doubling it.
    const btn = page.el.querySelector<HTMLButtonElement>('[data-action="refresh"]')!;
    btn.click();
    btn.click();
    expect(btn.classList.contains("spinning")).toBe(true);
    await FLUSH();
    expect(panel).toHaveBeenCalledTimes(2);
    expect(btn.classList.contains("spinning")).toBe(false);
    frame.popSubpage();
    await frame.refreshNow();
    expect(refresh).toHaveBeenCalledTimes(1);
    frame.dispose();
  });
});
