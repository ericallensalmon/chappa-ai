// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { source } from "./test-utils";
import type { ReadCell } from "./table";
import {
  LIST_LAYOUT,
  headerTargets,
  layoutHead,
  layoutRow,
  offeredPrimary,
  paintLayoutRow,
  readViewLayout,
  rowCells,
  shownLayout,
  sortByCells,
  type LayoutSource,
} from "./view_layout";
import type { TableColumn } from "./types";

/** A listed source whose `view` declares `look` (the listing's shape). */
function declaring(id: string, view: string, look: { headerActions?: string[]; layout?: unknown }): LayoutSource {
  const s = source(id, [view], { label: id.toUpperCase() });
  s.views[0] = { ...s.views[0], ...look } as (typeof s.views)[0];
  return s;
}

const TABLE = { table: true, columns: [{ key: "title", label: "Title", sortable: true }, { key: "points", label: "Points", kind: "number" }], sort: { key: "points", dir: "desc" }, primary: [] };

describe("a view's declared look", () => {
  it("an old manifest's view, or one that declares nothing usable, is the built-in list", () => {
    expect(readViewLayout(undefined)).toEqual(LIST_LAYOUT);
    expect(readViewLayout(null)).toEqual(LIST_LAYOUT);
    expect(readViewLayout({ table: false, columns: [{ key: "a" }], sort: null, primary: [] })).toEqual(LIST_LAYOUT);
    expect(readViewLayout({ table: true, columns: [], sort: null, primary: [] })).toEqual(LIST_LAYOUT);
    expect(readViewLayout({ table: true, columns: [{ label: "no key" }] }).table).toBe(false);
    expect(shownLayout([source("a", ["work"])], ["a"], "work")).toEqual(LIST_LAYOUT);
  });

  it("a table keeps its columns, its starting order on one of them, and at most two distinct primary actions", () => {
    const l = readViewLayout({ ...TABLE, primary: ["a", "a", "", "b", "c"] });
    expect(l.table).toBe(true);
    expect(l.columns.map((c) => c.key)).toEqual(["title", "points"]);
    expect(l.sort).toEqual({ key: "points", dir: "desc" });
    expect(l.primary).toEqual(["a", "b"]);
    expect(readViewLayout({ ...TABLE, sort: { key: "nope", dir: "asc" } }).sort).toBeNull();
    expect(readViewLayout({ table: false, primary: ["x"] })).toEqual({ ...LIST_LAYOUT, primary: ["x"] });
  });

  it("the first shown source that declares a table decides the columns; a source not shown does not", () => {
    const sources = [source("a", ["work"]), declaring("b", "work", { layout: TABLE }), declaring("c", "work", { layout: { ...TABLE, columns: [{ key: "key" }] } })];
    expect(shownLayout(sources, ["a", "b", "c"], "work").columns.map((c) => c.key)).toEqual(["title", "points"]);
    expect(shownLayout(sources, ["a", "c"], "work").columns.map((c) => c.key)).toEqual(["key"]);
    expect(shownLayout(sources, ["a"], "work").table).toBe(false);
    expect(shownLayout(sources, ["b"], "prs").table).toBe(false);
  });

  it("header buttons are asked of each shown source that declares them, as the view's own and only those ids", () => {
    const sources = [declaring("a", "prs", { headerActions: ["sync", "sync", "new"] }), source("b", ["prs"]), declaring("c", "prs", { headerActions: ["x"] })];
    const shown = [
      { sourceId: "a", sourceLabel: "A" },
      { sourceId: "b", sourceLabel: "B" },
      { sourceId: "a", sourceLabel: "A" },
    ];
    expect(headerTargets(sources, shown, "prs")).toEqual([{ sourceId: "a", sourceLabel: "A", view: "prs", key: null, only: ["sync", "new"] }]);
    expect(headerTargets(sources, shown, "work")).toEqual([]);
    expect(headerTargets(undefined, shown, "prs")).toEqual([]);
  });

  it("a row offers a primary action only when the view declares it and the row carries it", () => {
    expect(offeredPrimary(["approve", "ship"], ["ping", "ship"])).toEqual(["ship"]);
    expect(offeredPrimary(["approve"], [])).toEqual([]);
    expect(offeredPrimary([], ["approve"])).toEqual([]);
  });

  it("a row's own cell takes the place of the built-in field; a cell that does not read is left out", () => {
    const columns: TableColumn[] = [{ key: "title", label: "T" }, { key: "points", label: "P" }, { key: "owner", label: "O" }];
    const builtin = { title: { text: "Built in" }, owner: { text: "Sam" } };
    expect(rowCells(columns, builtin, { title: "Own", points: 3, extra: "ignored" })).toEqual({ title: { text: "Own" }, points: { value: 3 }, owner: { text: "Sam" } });
    expect(rowCells(columns, builtin, { title: { nothing: true }, owner: null })).toEqual({ title: { text: "Built in" }, owner: { text: "Sam" } });
    expect(rowCells(columns, builtin, "not cells")).toEqual({ title: { text: "Built in" }, owner: { text: "Sam" } });
    // Inherited names are not fields: nothing but what was sent fills them.
    const odd: TableColumn[] = [{ key: "constructor", label: "C" }, { key: "__proto__", label: "P" }, { key: "toString", label: "S" }];
    expect(Object.keys(rowCells(odd, builtin, {}))).toEqual([]);
    const sent = rowCells(odd, builtin, JSON.parse('{"__proto__": "sent", "constructor": 2}'));
    expect([Object.getPrototypeOf(sent), sent["__proto__"], sent.constructor]).toEqual([null, { text: "sent" }, { value: 2 }]);
  });

  it("rows sort like a table section's: up, down, rows without the cell last, ties in their order", () => {
    const columns: TableColumn[] = [{ key: "n", label: "N", kind: "number", sortable: true }];
    const rows = [{ id: "a", n: 2 }, { id: "b", n: null }, { id: "c", n: 1 }, { id: "d", n: 2 }];
    const cellsOf = (r: (typeof rows)[0]) => ({ label: r.id, cells: (r.n === null ? {} : { n: { value: r.n } }) as Record<string, ReadCell> });
    const ids = (sort: { key: string; dir: "asc" | "desc" } | null) => sortByCells(rows, columns, sort, cellsOf).map((r) => r.id);
    expect(ids({ key: "n", dir: "asc" })).toEqual(["c", "a", "d", "b"]);
    expect(ids({ key: "n", dir: "desc" })).toEqual(["a", "d", "c", "b"]);
    expect(ids(null)).toEqual(["a", "b", "c", "d"]);
  });

  it("no markup from a source reaches the page through a column label, a cell, a link label or a summary line", () => {
    const evil = `<img src=x onerror="alert(1)">`;
    const columns: TableColumn[] = [
      { key: "title", label: evil, sortable: true },
      { key: "chip", label: evil, kind: "chip" },
      { key: "link", label: evil, kind: "link" },
      { key: "user", label: evil, kind: "user" },
    ];
    const head = layoutHead(columns, null, () => {});
    const r = layoutRow("x");
    const link = (l: { label: string; url: string }): HTMLElement => {
      const b = document.createElement("button");
      b.textContent = l.label;
      return b;
    };
    paintLayoutRow(r, columns, { title: { text: evil }, chip: { text: evil }, link: { text: evil, link: { label: evil, url: "https://registry.example/x" } }, user: { text: evil } }, evil, [evil], link);
    for (const el of [head, r.el]) {
      expect(el.querySelector("img")).toBeNull();
      expect(el.querySelector("[onerror]")).toBeNull();
    }
    expect([...head.querySelectorAll("[role=columnheader]")].map((h) => h.textContent?.replace(/[▲▼]/g, ""))).toEqual([evil, evil, evil, evil]);
    expect(r.title.textContent).toBe(evil);
    expect(r.sub.textContent).toBe(evil);
    expect(r.el.querySelector('[data-col="user"]')?.textContent).toBe(evil);
  });

  it("sortable headers are buttons that say the order, the title cell holds the button that opens the row", () => {
    const columns: TableColumn[] = [{ key: "key", label: "Key", sortable: true }, { key: "title", label: "Title" }];
    const sorted: string[] = [];
    const head = layoutHead(columns, { key: "key", dir: "desc" }, (k) => sorted.push(k));
    const [keyHead, titleHead] = [...head.querySelectorAll<HTMLElement>("[role=columnheader]")];
    expect(keyHead.getAttribute("aria-sort")).toBe("descending");
    keyHead.querySelector<HTMLButtonElement>("button")!.click();
    expect(sorted).toEqual(["key"]);
    expect(titleHead.querySelector("button")).toBeNull();
    const r = layoutRow("x");
    paintLayoutRow(r, columns, { key: { text: "ABC-1" } }, "Fallback title", [], () => document.createElement("span"));
    expect(r.title.tagName).toBe("BUTTON");
    expect(r.title.closest('[data-col="title"]')).not.toBeNull();
    expect(r.title.textContent).toBe("Fallback title");
  });
});
