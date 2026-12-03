// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { SectionsBlock, readSection, readSections, type SectionsContext } from "./sections";
import { fixture } from "./test-utils";
import type { Section } from "./types";
import type { SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

function deps(over: Partial<SourceViewDeps> = {}): SourceViewDeps {
  return {
    actions: vi.fn(async (): Promise<ipc.SourceActionDto[]> => []),
    run: vi.fn(async () => ({ kind: "done", message: "" }) as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: vi.fn(),
    now: () => 0,
    ...over,
  };
}

const ctx = (over: Partial<SectionsContext> = {}): SectionsContext => ({ sourceId: "fx", target: null, version: "fx:1", reason: "not here", ...over });

const LATENCY = {
  id: "endpoints",
  title: "Latency by endpoint",
  columns: [
    { key: "p99", label: "p99", kind: "metric", sortable: true },
    { key: "calls", label: "Calls", kind: "number", sortable: true },
    { key: "owner", label: "Owner" },
    { key: "state", label: "State", kind: "chip" },
  ],
  rows: [
    {
      label: "/search",
      value: "p99 182 ms",
      links: [{ label: "Trace", url: "https://registry.example/t/1" }],
      badges: [{ text: "hot", tone: "warn" }],
      cells: { p99: { metric: { value: 182, baseline: 170, better: "lower", format: "duration-ms" } }, calls: 1234, owner: "search team", state: { text: "slow", tone: "bad" } },
    },
    { label: "/login", cells: { p99: { metric: { value: 90, baseline: 120, better: "lower", format: "duration-ms" } }, calls: 50 } },
    { label: "/health", cells: { calls: 9000, owner: { text: "infra", tone: "muted" } } },
  ],
  more: { label: "Show quiet endpoints", rows: [{ label: "/quiet", cells: { p99: 40, calls: 2 } }] },
};

function mount(section: Section, d = deps()): { block: SectionsBlock; root: HTMLElement; d: SourceViewDeps } {
  const block = new SectionsBlock(d);
  document.body.appendChild(block.el);
  block.update([section], ctx());
  return { block, root: block.el, d };
}

const q = <T extends Element = HTMLElement>(root: Element, sel: string): T => root.querySelector<T>(sel)!;
const all = (root: Element, sel: string): HTMLElement[] => [...root.querySelectorAll<HTMLElement>(sel)];
const labels = (root: Element): string[] => all(root, "tbody .chappa-tbl-label-text").map((e) => e.textContent!);
const header = (root: Element, key: string): HTMLElement => all(root, "thead th").find((th) => th.dataset.col === key)!;
const sortButton = (root: Element, key: string): HTMLButtonElement => header(root, key).querySelector("button")!;

describe("a table section", () => {
  it("draws a table: the label column first, cells by key, numbers right, missing cells blank, links and badges by the label", () => {
    const { root } = mount(readSection(LATENCY)!);
    const table = q(root, "table.chappa-tbl");
    // Inside the sideways scroller, which leaves the vertical wheel alone.
    expect(table.closest(".chappa-hscroll-track")).not.toBeNull();
    expect(all(root, "thead th").map((th) => [th.dataset.col, th.dataset.align, th.textContent])).toEqual([
      ["label", "left", ""],
      ["p99", "right", "p99"],
      ["calls", "right", "Calls"],
      ["owner", "left", "Owner"],
      ["state", "left", "State"],
    ]);
    expect(labels(root)).toEqual(["/search", "/login", "/health"]);
    const first = all(root, "tbody tr")[0];
    expect(q(first, "th").classList.contains("chappa-tbl-label")).toBe(true);
    expect(q(first, "th").getAttribute("scope")).toBe("row");
    expect(q(first, "th .chappa-sec-link").textContent).toBe("Trace");
    expect(q(first, "th .chappa-sv-chip").textContent).toBe("hot");
    const cells = all(first, "td");
    expect(cells.map((c) => c.dataset.col)).toEqual(["p99", "calls", "owner", "state"]);
    expect(q(cells[0], ".chappa-metric-value").textContent).toBe("182 ms");
    expect([cells[1].textContent, cells[1].dataset.align, cells[1].title]).toEqual(["1.23k", "right", "1.23k"]);
    expect([cells[2].textContent, cells[2].title]).toEqual(["search team", "search team"]);
    expect([q(cells[3], ".chappa-sv-chip").textContent, q(cells[3], ".chappa-sv-chip").dataset.tone]).toEqual(["slow", "bad"]);
    // /health has no p99 and no state: blank cells, still in place.
    const health = all(root, "tbody tr")[2];
    expect(all(health, "td").map((c) => c.textContent)).toEqual(["", "9k", "infra", ""]);
    expect(q(health, 'td[data-col="owner"]').dataset.tone).toBe("muted");
    // The summary `value` is for older app versions; the table does not draw it.
    expect(root.textContent).not.toContain("p99 182 ms");
  });

  it("a column keyed `label` places the row label where it stands", () => {
    const s = readSection({ id: "t", title: "T", columns: [{ key: "n", label: "N" }, { key: "label", label: "Endpoint", sortable: true }], rows: [{ label: "/a", cells: { n: 1 } }] })!;
    const { root } = mount(s);
    expect(all(root, "thead th").map((th) => th.dataset.col)).toEqual(["n", "label"]);
    expect(header(root, "label").textContent).toBe("Endpoint");
    expect(all(root, "tbody tr > *").map((c) => c.textContent)).toEqual(["1", "/a"]);
  });

  it("a `wide` label column widens the label cells past their default cap", () => {
    const s = readSection({ id: "t", title: "T", columns: [{ key: "label", label: "Endpoint", width: "wide" }, { key: "n", label: "N" }], rows: [{ label: "/a/very/long/endpoint/name/that/needs/room", cells: { n: 1 } }] })!;
    const { root } = mount(s);
    const labels = all(root, ".chappa-tbl-label");
    expect(labels.map((c) => c.dataset.width)).toEqual(["wide", "wide"]);
    // The label rule caps at 200px; the width rule must be more specific, or
    // the cap wins (drawing a table installs its stylesheet).
    expect(getComputedStyle(labels[1]).maxWidth).toBe("420px");
    expect(getComputedStyle(all(root, "tbody td")[0]).maxWidth).toBe("240px");
  });

  it("`more` rows join the same table behind the toggle", () => {
    const { root } = mount(readSection(LATENCY)!);
    const toggle = q<HTMLButtonElement>(root, ".chappa-sec-more");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(all(root, "table").length).toBe(1);
    toggle.click();
    expect(all(root, "table").length).toBe(1);
    expect(labels(root)).toEqual(["/search", "/login", "/health", "/quiet"]);
    // A number in a metric column is that metric's value.
    expect(q(all(root, "tbody tr")[3], ".chappa-metric-value").textContent).toBe("40");
    // And sorting takes them in.
    sortButton(root, "calls").click();
    expect(labels(root)).toEqual(["/quiet", "/login", "/search", "/health"]);
    q<HTMLButtonElement>(root, ".chappa-sec-more").click();
    expect(labels(root)).toEqual(["/login", "/search", "/health"]);
  });

  it("sorts by a header press: ascending, descending, as sent; the header keeps focus and says the order", () => {
    const { root } = mount(readSection(LATENCY)!);
    expect(header(root, "owner").querySelector("button")).toBeNull();
    const p99 = sortButton(root, "p99");
    expect(p99.type).toBe("button");
    expect(header(root, "p99").getAttribute("aria-sort")).toBe("none");
    p99.focus();
    p99.click();
    // By the metric's value; /health has none and goes last.
    expect(labels(root)).toEqual(["/login", "/search", "/health"]);
    expect(header(root, "p99").getAttribute("aria-sort")).toBe("ascending");
    // The table was redrawn and focus is back on the same header, so the
    // next Enter / Space sorts again.
    expect(document.activeElement).toBe(sortButton(root, "p99"));
    sortButton(root, "p99").click();
    expect(labels(root)).toEqual(["/search", "/login", "/health"]);
    expect(header(root, "p99").getAttribute("aria-sort")).toBe("descending");
    expect(q(header(root, "p99"), ".chappa-tbl-mark").textContent).toBe("▼");
    sortButton(root, "p99").click();
    expect(labels(root)).toEqual(["/search", "/login", "/health"]);
    expect(header(root, "p99").getAttribute("aria-sort")).toBe("none");
  });

  it("starts in the source's order and keeps the person's choice across polls of the section", () => {
    const sent = readSection({ ...LATENCY, sort: { key: "calls", dir: "desc" } })!;
    const { block, root } = mount(sent);
    expect(labels(root)).toEqual(["/health", "/search", "/login"]);
    expect(header(root, "calls").getAttribute("aria-sort")).toBe("descending");
    sortButton(root, "p99").click();
    expect(labels(root)).toEqual(["/login", "/search", "/health"]);
    // A re-poll with new numbers keeps the person's order.
    const next = structuredClone(LATENCY);
    (next.rows[1] as { cells: { p99: { metric: { value: number } } } }).cells.p99.metric.value = 500;
    block.update([readSection({ ...next, sort: { key: "calls", dir: "desc" } })!], ctx());
    expect(labels(root)).toEqual(["/search", "/login", "/health"]);
  });

  it("draws the table's notices, and the Environment-free body otherwise unchanged", () => {
    const s = readSection({ id: "t", title: "T", columns: [{ key: "a" }], rows: Array.from({ length: 205 }, (_, i) => ({ label: `r${i}` })) })!;
    const { root } = mount(s);
    expect(all(root, "tbody tr").length).toBe(200);
    expect(q(root, ".chappa-tbl-notice").textContent).toBe("Showing 200 of 205 rows.");
  });
});

describe("a metric", () => {
  it("in a cell: value, change with arrow, its tone on the change, the sentence as label and tooltip", () => {
    const { root } = mount(readSection(LATENCY)!);
    const m = q(all(root, "tbody tr")[0], ".chappa-metric");
    expect(m.getAttribute("aria-label")).toBe("/search p99 182 ms, up 12 ms (7%) from baseline 170 ms, worse");
    expect(m.title).toBe(m.getAttribute("aria-label"));
    expect(m.dataset.judged).toBe("bad");
    const change = q(m, ".chappa-metric-change");
    expect([change.textContent, change.dataset.tone]).toEqual(["↑ +12 ms (+7%)", "bad"]);
    expect(q(m, ".chappa-metric-value").dataset.tone).toBeUndefined();
    const better = q(all(root, "tbody tr")[1], ".chappa-metric-change");
    expect([better.textContent, better.dataset.tone]).toEqual(["↓ −30 ms (−25%)", "ok"]);
  });

  it("within the noise is muted ≈; a target alone says 'target …'; the source's tone wins", () => {
    const s = readSection({
      id: "t",
      title: "T",
      columns: [{ key: "m", label: "p99" }],
      rows: [
        { label: "noise", cells: { m: { metric: { value: 172, baseline: 170, better: "lower", noise: { pct: 5 }, format: "duration-ms" } } } },
        { label: "target", cells: { m: { metric: { value: 230, target: 200, better: "lower", format: "duration-ms" } } } },
        { label: "override", cells: { m: { tone: "warn", metric: { value: 150, baseline: 170, better: "lower" } } } },
      ],
    })!;
    const { root } = mount(s);
    const [noise, target, override] = all(root, ".chappa-metric");
    expect([q(noise, ".chappa-metric-change").textContent, q(noise, ".chappa-metric-change").dataset.tone]).toEqual(["≈ +2 ms (+1%)", "muted"]);
    expect([q(target, ".chappa-metric-change").textContent, q(target, ".chappa-metric-change").dataset.tone]).toEqual(["target 200 ms", "bad"]);
    expect(target.getAttribute("aria-label")).toBe("target p99 230 ms, target 200 ms, misses it");
    expect(q(override, ".chappa-metric-change").dataset.tone).toBe("warn");
  });

  it("a numeric trend is a sparkline with the last point marked; a word is an arrow glyph", () => {
    const s = readSection({
      id: "t",
      title: "T",
      rows: [
        { label: "p99", value: "182 ms", metric: { value: 182, trend: [170, 175, 190, 182], format: "duration-ms" } },
        { label: "p50", metric: { value: 90, trend: "down" } },
      ],
    })!;
    const { root } = mount(s);
    const [p99, p50] = all(root, ".chappa-metric");
    const spark = q(p99, "svg.chappa-metric-spark");
    expect(spark.getAttribute("aria-hidden")).toBe("true");
    expect(q(spark, "polyline").getAttribute("points")!.split(" ").length).toBe(4);
    expect(q(spark, "circle").getAttribute("cx")).toBe("46");
    expect(q(p50, ".chappa-metric-trend").textContent).toBe("↘");
  });

  it("as a plain row's value, in place of the summary; the row's tone wins over the numbers'", () => {
    const s = readSection({
      id: "t",
      title: "T",
      rows: [{ label: "p99", value: "182 ms", tone: "warn", metric: { value: 182, baseline: 170, better: "lower", format: "duration-ms" } }, { label: "plain", value: "as before" }],
    })!;
    const { root } = mount(s);
    expect(all(root, "table").length).toBe(0);
    const [row, plain] = all(root, ".chappa-sec-row");
    expect(q(row, ".chappa-sec-value .chappa-metric-value").textContent).toBe("182 ms");
    expect(q(row, ".chappa-metric").getAttribute("aria-label")).toBe("p99 182 ms, up 12 ms (7%) from baseline 170 ms, worse");
    expect(q(row, ".chappa-metric-change").dataset.tone).toBe("warn");
    expect(q(plain, ".chappa-sec-value").textContent).toBe("as before");
  });
});

describe("tables and metrics are data", () => {
  it("no HTML gets in through a table's columns, cells, links or metrics", async () => {
    const evil = '<img src=x onerror="window.__tablePwned=1">';
    const s = readSection({
      id: evil,
      title: evil,
      columns: [
        { key: evil, label: evil, sortable: true },
        { key: "m", label: evil, kind: "metric" },
        { key: "c", label: evil, kind: "chip" },
        { key: "d", label: evil, kind: "date" },
        { key: "l", label: evil, kind: "link" },
      ],
      rows: [
        {
          label: evil,
          links: [{ label: evil, url: "https://registry.example/x" }],
          badges: [{ text: evil, title: evil }],
          cells: {
            [evil]: { text: evil, sort: evil },
            m: { metric: { value: 1, unit: evil, baseline: 0.5, trend: [1, 2] } },
            c: { text: evil },
            d: evil,
            l: { text: evil, link: { label: evil, url: "https://registry.example/y" } },
          },
          metric: { value: 1, unit: evil },
        },
      ],
      more: { label: evil, rows: [{ label: evil, cells: { [evil]: evil } }] },
    })!;
    const { root } = mount(s);
    q<HTMLButtonElement>(root, ".chappa-sec-more").click();
    q<HTMLButtonElement>(root, ".chappa-tbl-sort").click();
    await FLUSH();
    expect(root.querySelector("img")).toBeNull();
    expect(all(root, "*").some((e) => [...e.attributes].some((a) => a.name.startsWith("on")))).toBe(false);
    expect((window as unknown as Record<string, unknown>).__tablePwned).toBeUndefined();
    expect(q(root, "thead th[data-col='m']").textContent).toContain("<img src=x");
    expect(q(root, "td[data-col='c']").textContent).toContain("<img src=x");
    expect(q(root, ".chappa-metric").getAttribute("aria-label")).toContain("<img src=x");
  });

  it("a cell's link opens only through the checked opener, with the section's source", async () => {
    const d = deps({ openLink: vi.fn(async () => Promise.reject(new Error("registry.example is not approved for this source."))) });
    const s = readSection({
      id: "t",
      title: "T",
      columns: [{ key: "l", label: "Log", kind: "link" }],
      rows: [{ label: "build", cells: { l: { text: "Run 7", link: { label: "ignored", url: "https://registry.example/runs/7" } } } }],
    })!;
    const open = vi.spyOn(window, "open").mockImplementation(() => null);
    const { root } = mount(s, d);
    const btn = q<HTMLButtonElement>(root, "td[data-col='l'] .chappa-sec-link");
    expect(btn.textContent).toBe("Run 7");
    btn.click();
    await FLUSH();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://registry.example/runs/7");
    expect(open).not.toHaveBeenCalled();
    expect(d.say).toHaveBeenCalledWith("registry.example is not approved for this source.", "error");
    open.mockRestore();
  });
});

describe("old payloads and the fixture", () => {
  it("sections without columns or metrics draw exactly as before", () => {
    const old = readSections(fixture("panel-checks").sections).filter((s) => !s.columns && !s.chart);
    expect(old.length).toBeGreaterThan(0);
    const { root } = mount(old[0]);
    expect(all(root, "table").length).toBe(0);
    expect(all(root, ".chappa-metric").length).toBe(0);
    const sent = [...old[0].rows, ...(old[0].more?.rows ?? [])];
    expect(all(root, ".chappa-sec-row").map((r) => r.querySelector(".chappa-sec-label")!.textContent)).toEqual(sent.map((r) => r.label));
    expect(all(root, ".chappa-sec-value").map((v) => v.textContent)).toEqual(sent.map((r) => r.value));
  });

  it("the fixture's table reads clean: metrics within noise, worse, better and target-only", () => {
    const t = readSections(fixture("panel-checks").sections).find((s) => s.columns)!;
    expect(t).toBeDefined();
    expect(t.notices).toBeUndefined();
    const { root } = mount(t);
    const tones = all(root, "td .chappa-metric-change").map((c) => c.dataset.tone);
    expect(new Set(tones)).toEqual(new Set(["muted", "bad", "ok"]));
    expect(all(root, ".chappa-metric-target").length).toBeGreaterThan(0);
    expect(all(root, ".chappa-metric-spark").length).toBeGreaterThan(0);
  });
});
