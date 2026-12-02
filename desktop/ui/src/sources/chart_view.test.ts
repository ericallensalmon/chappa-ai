// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { SectionsBlock, readSection, readSections, type SectionsContext } from "./sections";
import { fixture } from "./test-utils";
import type { Section } from "./types";
import type { SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const at = (h: number, m = 0): number => new Date(2026, 0, 15, h, m).getTime();

function deps(over: Partial<SourceViewDeps> = {}): SourceViewDeps {
  return {
    actions: vi.fn(async (): Promise<ipc.SourceActionDto[]> => []),
    run: vi.fn(async () => ({ kind: "done", message: "" }) as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: vi.fn(),
    now: () => at(11),
    ...over,
  };
}

const ctx = (over: Partial<SectionsContext> = {}): SectionsContext => ({ sourceId: "fx", target: null, version: "fx:1", reason: "not here", ...over });

function chartSection(chart: Record<string, unknown>, extra: Record<string, unknown> = {}): Section {
  return readSection({ id: "latency", title: "Latency", kind: "timeseries", chart, rows: [{ label: "p99 now", value: "182 ms" }], ...extra })!;
}

const BASIC = {
  unit: "ms",
  series: [
    { id: "p99", label: "p99", points: [[at(9), 200], [at(9, 30), 260], [at(10), null], [at(10, 30), 182]] },
    { id: "p50", label: "p50", style: "step", points: [[at(9), 90], [at(10), 95], [at(10, 30), 92]] },
  ],
  refs: [{ label: "Target", value: 250, tone: "bad" }],
  bands: [{ label: "Error budget", from: 220, to: 250, tone: "warn" }],
  events: [{ t: at(9, 45), end: at(10), label: "Deploy #2", detail: "rolled out", link: { label: "Deploy log", url: "https://registry.example/deploys/2" } }],
};

function mount(section: Section, d = deps()): { block: SectionsBlock; root: HTMLElement; d: SourceViewDeps } {
  const block = new SectionsBlock(d);
  document.body.appendChild(block.el);
  block.update([section], ctx());
  return { block, root: block.el, d };
}

const q = <T extends Element = HTMLElement>(root: Element, sel: string): T => root.querySelector<T>(sel)!;
const all = (root: Element, sel: string): Element[] => [...root.querySelectorAll(sel)];
const key = (el: Element, k: string): void => void el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true }));

describe("a timeseries section", () => {
  it("draws a path per series, the ref with its label, the band, the event window, line and marker, above the rows", () => {
    const { root } = mount(chartSection(BASIC));
    const body = q(root, ".chappa-sec-body");
    expect(body.firstElementChild?.classList.contains("chappa-chart")).toBe(true);
    expect(q(body, ".chappa-sec-label").textContent).toBe("p99 now");
    const series = all(root, ".chappa-chart-series");
    expect(series.map((g) => g.getAttribute("data-series"))).toEqual(["p99", "p50"]);
    // The gap breaks p99 into two runs: one line and one lone dot.
    expect(q(series[0], ".chappa-chart-line").getAttribute("d")!.match(/M/g)!.length).toBe(1);
    expect(all(series[0], ".chappa-chart-dot").length).toBe(1);
    expect(q(series[1], ".chappa-chart-line").getAttribute("d")).toContain("H");
    expect(q(series[0], ".chappa-chart-line").getAttribute("style")).toBe("stroke:var(--ui-chart-1)");
    expect(q(series[1], ".chappa-chart-line").getAttribute("style")).toBe("stroke:var(--ui-chart-2)");
    const ref = q(root, ".chappa-chart-ref");
    expect([ref.getAttribute("data-style"), ref.getAttribute("style")]).toEqual(["dashed", "stroke:var(--ui-danger)"]);
    expect(q(root, ".chappa-chart-ref-label").textContent).toBe("Target 250 ms");
    expect(q(root, ".chappa-chart-band").getAttribute("style")).toBe("fill:var(--ui-warn)");
    expect(q(root, ".chappa-chart-band title").textContent).toBe("Error budget: 220 ms to 250 ms");
    expect(all(root, ".chappa-chart-window").length).toBe(1);
    expect(all(root, ".chappa-chart-event-line").length).toBe(1);
    expect(all(root, ".chappa-chart-marker").map((m) => m.getAttribute("aria-label"))).toEqual(["Event: Deploy #2, Jan 15 09:45"]);
    expect(all(root, ".chappa-chart-xtick").length).toBeGreaterThan(0);
    expect(all(root, ".chappa-chart-ytick").length).toBeGreaterThan(1);
    expect(q(root, ".chappa-chart-unit").textContent).toBe("ms");
    const plot = q(root, ".chappa-chart-plot");
    expect(plot.getAttribute("aria-label")).toBe(
      "Chart of p99, p50 in ms, Jan 15 09:00 to Jan 15 10:30. Latest: p99 182 ms, p50 92 ms. p99 crosses Target (250 ms). 1 event.",
    );
    expect(plot.tabIndex).toBe(0);
  });

  it("markers a few pixels apart merge into one that lists them all", () => {
    const events = [0, 1, 2].map((i) => ({ t: at(9, 40) + i * 1000, label: `e${i}`, tone: i === 1 ? "bad" : undefined }));
    const { root } = mount(chartSection({ ...BASIC, events: [...events, { t: at(10, 20), label: "apart" }] }));
    const markers = all(root, ".chappa-chart-marker") as HTMLButtonElement[];
    expect(markers.map((m) => m.textContent)).toEqual(["3", ""]);
    expect(markers[0].getAttribute("aria-label")).toBe("3 events: e0, e1, e2");
    expect(markers[0].style.getPropertyValue("--chart-mark")).toBe("var(--ui-danger)");
    markers[0].dispatchEvent(new FocusEvent("focus"));
    const pop = q(root, ".chappa-chart-pop");
    expect(pop.hidden).toBe(false);
    expect(all(pop, ".chappa-chart-pop-label").map((e) => e.textContent)).toEqual(["e0", "e1", "e2"]);
    // A click pins them open; Escape closes them and focus returns to the marker.
    markers[0].click();
    expect(markers[0].getAttribute("aria-expanded")).toBe("true");
    markers[0].dispatchEvent(new MouseEvent("mouseleave"));
    expect(pop.hidden).toBe(false);
    key(markers[0], "Escape");
    expect(markers[0].getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(markers[0]);
  });

  it("the legend hides and shows a series; the axis, summary and table follow; colours stay put", () => {
    const { root } = mount(chartSection(BASIC));
    const key99 = all(root, ".chappa-chart-key").find((k) => (k as HTMLElement).dataset.series === "p99") as HTMLButtonElement;
    expect(key99.getAttribute("aria-pressed")).toBe("true");
    key99.click();
    expect(all(root, ".chappa-chart-series").map((g) => g.getAttribute("data-series"))).toEqual(["p50"]);
    expect(q(root, ".chappa-chart-series .chappa-chart-line").getAttribute("style")).toBe("stroke:var(--ui-chart-2)");
    const hidden = all(root, ".chappa-chart-key").find((k) => (k as HTMLElement).dataset.series === "p99")!;
    expect(hidden.getAttribute("aria-pressed")).toBe("false");
    expect(q(root, ".chappa-chart-plot").getAttribute("aria-label")).toMatch(/^Chart of p50 in ms/);
    (hidden as HTMLButtonElement).click();
    expect(all(root, ".chappa-chart-series").length).toBe(2);
  });

  it("hover shows a crosshair and a tooltip with each shown series' value and the event there", () => {
    const { root } = mount(chartSection(BASIC));
    const plot = q(root, ".chappa-chart-plot");
    plot.dispatchEvent(new MouseEvent("mousemove", { clientX: 300, bubbles: true }));
    const tip = q(root, ".chappa-chart-tip");
    expect(tip.hidden).toBe(false);
    expect(all(root, ".chappa-chart-cross").length).toBe(1);
    expect(all(tip, ".chappa-chart-tip-row[data-series]").length).toBe(2);
    plot.dispatchEvent(new MouseEvent("mouseleave"));
    expect(tip.hidden).toBe(true);
    expect(all(root, ".chappa-chart-cross").length).toBe(0);
  });

  it("keyboard: ←/→ step point by point, Home/End jump, Escape clears; the values are spoken", () => {
    const { root } = mount(chartSection(BASIC));
    const plot = q(root, ".chappa-chart-plot");
    plot.focus();
    const tip = q(root, ".chappa-chart-tip");
    const when = (): string => q(tip, ".chappa-chart-tip-when").textContent!;
    const values = (): string[] => all(tip, ".chappa-chart-tip-row[data-series] b").map((b) => b.textContent!);
    key(plot, "Home");
    expect(when()).toBe("Jan 15 09:00");
    expect(values()).toEqual(["200 ms", "90 ms"]);
    key(plot, "ArrowRight");
    expect(when()).toBe("Jan 15 09:30");
    expect(values()).toEqual(["260 ms", "90 ms"]);
    key(plot, "ArrowRight");
    // p99's gap reads as a dash; the step series holds its value.
    expect([when(), ...values()]).toEqual(["Jan 15 10:00", "–", "95 ms"]);
    expect(all(tip, ".chappa-chart-tip-event").map((e) => e.textContent)).toEqual(["▲ Deploy #2"]);
    expect(q(root, ".chappa-chart-sr").textContent).toBe("Jan 15 10:00, p99 –, p50 95 ms, Deploy #2");
    key(plot, "End");
    expect(when()).toBe("Jan 15 10:30");
    key(plot, "ArrowRight");
    expect(when()).toBe("Jan 15 10:30");
    key(plot, "ArrowLeft");
    expect(when()).toBe("Jan 15 10:00");
    key(plot, "Escape");
    expect(tip.hidden).toBe(true);
  });

  it("Show data opens a plain table of the shown points", () => {
    const { root } = mount(chartSection(BASIC));
    const toggle = q<HTMLButtonElement>(root, ".chappa-chart-datatoggle");
    expect([toggle.textContent, toggle.getAttribute("aria-expanded"), q(root, ".chappa-chart-data").hidden]).toEqual(["Show data", "false", true]);
    toggle.click();
    const table = q(root, ".chappa-chart-table");
    expect(all(table, "th").map((t) => t.textContent)).toEqual(["Time", "p99 (ms)", "p50 (ms)"]);
    expect(all(table, "tbody tr").map((r) => all(r, "td").map((c) => c.textContent).join(" | "))).toEqual([
      "Jan 15 09:00 | 200 | 90",
      "Jan 15 09:30 | 260 | –",
      "Jan 15 10:00 | – | 95",
      "Jan 15 10:30 | 182 | 92",
    ]);
    expect(q(root, ".chappa-chart-datatoggle").textContent).toBe("Hide data");
  });

  it("a re-poll keeps the hidden series, the crosshair, the open table and the node; a vanished id is forgotten", () => {
    const { block, root } = mount(chartSection(BASIC));
    const chartEl = q(root, ".chappa-chart");
    all(root, ".chappa-chart-key").find((k) => (k as HTMLElement).dataset.series === "p50")!.dispatchEvent(new MouseEvent("click"));
    const plot = q(root, ".chappa-chart-plot");
    plot.focus();
    key(plot, "Home");
    q<HTMLButtonElement>(root, ".chappa-chart-datatoggle").click();
    const next = JSON.parse(JSON.stringify(BASIC)) as typeof BASIC;
    next.series[0].points.push([at(11), 170]);
    block.update([chartSection(next)], ctx({ version: "fx:2" }));
    expect(q(root, ".chappa-chart")).toBe(chartEl);
    expect(document.activeElement).toBe(plot);
    expect(all(root, ".chappa-chart-series").map((g) => g.getAttribute("data-series"))).toEqual(["p99"]);
    expect(q(root, ".chappa-chart-tip-when").textContent).toBe("Jan 15 09:00");
    expect(all(root, ".chappa-chart-table tbody tr").length).toBe(5);
    expect(q(root, ".chappa-sec-label").textContent).toBe("p99 now");
    // p50 goes and comes back: it is shown again.
    block.update([chartSection({ ...next, series: [next.series[0]] })], ctx({ version: "fx:3" }));
    block.update([chartSection(next)], ctx({ version: "fx:4" }));
    expect(all(root, ".chappa-chart-series").length).toBe(2);
  });

  it("no usable series says No data and still draws refs and events; notices show under the chart", () => {
    const { root } = mount(
      chartSection({ y: { scale: "log" }, series: [{ id: "x", points: [["bad", 1]] }], refs: [{ label: "Floor", value: -1 }], events: [{ t: at(9), label: "Start" }] }),
    );
    expect(q(root, ".chappa-chart-empty").textContent).toBe("No data");
    expect(all(root, ".chappa-chart-ref").length).toBe(1);
    expect(all(root, ".chappa-chart-marker").length).toBe(1);
    expect(all(root, ".chappa-chart-notice").map((n) => n.textContent)).toEqual(["A log scale needs values above zero; drawn on a linear scale."]);
    expect(q(root, ".chappa-chart-datatoggle").hidden).toBe(true);
  });

  it("no HTML gets in through any field: every source string is drawn as text", async () => {
    const evil = '<img src=x onerror="window.__chartPwned=1">';
    const { root } = mount(
      chartSection(
        {
          unit: evil,
          series: [{ id: evil, label: evil, points: [[at(9), 1], [at(10), 2]] }],
          refs: [{ label: evil, value: 1.5 }],
          bands: [{ label: evil, from: 1, to: 2 }],
          events: [{ t: at(9, 30), end: at(9, 40), label: evil, detail: evil, link: { label: evil, url: "https://registry.example/x" } }],
        },
        { title: evil },
      ),
    );
    const marker = q<HTMLButtonElement>(root, ".chappa-chart-marker");
    marker.click();
    const plot = q(root, ".chappa-chart-plot");
    plot.focus();
    key(plot, "End");
    q<HTMLButtonElement>(root, ".chappa-chart-datatoggle").click();
    await FLUSH();
    expect(root.querySelector("img")).toBeNull();
    expect(all(root, "*").some((e) => [...e.attributes].some((a) => a.name.startsWith("on")))).toBe(false);
    expect((window as unknown as Record<string, unknown>).__chartPwned).toBeUndefined();
    // The text arrives as written (one line, cut to its length).
    expect(q(root, ".chappa-chart-pop-label").textContent).toContain("<img src=x");
    expect(q(root, ".chappa-chart-key span:last-child").textContent).toContain("<img src=x");
  });

  it("an event's link opens only through the checked opener, with the section's source", async () => {
    const d = deps();
    const { root } = mount(chartSection(BASIC), d);
    const open = vi.spyOn(window, "open").mockImplementation(() => null);
    q<HTMLButtonElement>(root, ".chappa-chart-marker").click();
    const link = q<HTMLButtonElement>(root, ".chappa-chart-pop-link");
    expect([link.textContent, link.title]).toEqual(["Deploy log", "Open https://registry.example/deploys/2"]);
    link.click();
    await FLUSH();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://registry.example/deploys/2");
    expect(open).not.toHaveBeenCalled();
    open.mockRestore();
    // A refusal from the check is said, not swallowed.
    const refused = deps({ openLink: vi.fn(async () => Promise.reject(new Error("host not approved"))) });
    const other = mount(chartSection(BASIC), refused);
    q<HTMLButtonElement>(other.root, ".chappa-chart-marker").click();
    q<HTMLButtonElement>(other.root, ".chappa-chart-pop-link").click();
    await FLUSH();
    expect(refused.say).toHaveBeenCalledWith("host not approved", "error");
  });

  it("the fixture's checks page carries a chart that reads without a notice", () => {
    const sections = readSections(fixture("panel-checks").sections);
    const chart = sections.find((s) => s.kind === "timeseries")!;
    expect(chart.chart?.series.map((s) => s.id)).toEqual(["p99", "p50"]);
    expect([chart.chart?.refs?.length, chart.chart?.bands?.length, chart.chart?.events?.length]).toEqual([1, 1, 1]);
    expect(chart.chart?.notices).toEqual([]);
  });

  it("an old section payload reads and draws exactly as before: no chart", () => {
    const old = { id: "a", title: "A", rows: [{ label: "L", value: "v" }] };
    expect(readSection(old)).toEqual({ id: "a", title: "A", collapsed: false, rows: [{ label: "L", value: "v" }] });
    expect(readSection({ ...old, chart: { series: [] } })).toEqual(readSection(old));
    const { root } = mount(readSection(old)!);
    expect(root.querySelector(".chappa-chart")).toBeNull();
  });
});
