import { describe, expect, it } from "vitest";
import { readSection } from "./sections";
import { alignOf, cellText, COLUMNS_MAX, nextSort, readCell, readColumns, readSort, ROWS_MAX, sortRows, type SortState } from "./table";
import type { SectionRow, TableColumn } from "./types";

describe("reading a table section", () => {
  it("reads columns leniently: a key is required, the first of a key stands, unknown words are left out", () => {
    const { columns, notice } = readColumns([
      { key: "p99", label: "p99", align: "right", kind: "metric", width: "narrow", sortable: true },
      { key: "p99", label: "again" },
      { key: "", label: "no key" },
      { label: "no key" },
      "p50",
      { key: "owner", align: "middle", kind: "avatar", width: "huge", sortable: "yes" },
    ]);
    expect(notice).toBeNull();
    expect(columns).toEqual([
      { key: "p99", label: "p99", align: "right", kind: "metric", width: "narrow", sortable: true },
      { key: "owner", label: "owner" },
    ]);
    expect(readColumns("nope").columns).toEqual([]);
  });

  it("keeps 12 columns and 200 rows (counting `more`), each with a notice", () => {
    const columns = Array.from({ length: COLUMNS_MAX + 3 }, (_, i) => ({ key: `c${i}`, label: `C${i}` }));
    const row = (i: number) => ({ label: `r${i}`, cells: { c0: i } });
    const s = readSection({
      id: "t",
      title: "T",
      columns,
      rows: Array.from({ length: 150 }, (_, i) => row(i)),
      more: { label: "More", rows: Array.from({ length: 100 }, (_, i) => row(150 + i)) },
    })!;
    expect(s.columns!.length).toBe(COLUMNS_MAX);
    expect(s.rows.length).toBe(150);
    expect(s.more!.rows.length).toBe(ROWS_MAX - 150);
    expect(s.notices).toEqual([`Showing ${COLUMNS_MAX} of ${COLUMNS_MAX + 3} columns.`, `Showing ${ROWS_MAX} of 250 rows.`]);
    const big = readSection({ id: "t", title: "T", columns: [{ key: "a" }], rows: Array.from({ length: 300 }, (_, i) => row(i)), more: { label: "M", rows: [row(1)] } })!;
    expect([big.rows.length, big.more]).toEqual([ROWS_MAX, undefined]);
  });

  it("reads cells leniently: text, finite numbers and checked objects; others and unknown keys dropped", () => {
    expect(readCell("  two\nlines ")).toEqual({ text: "two lines" });
    expect(readCell(4.5)).toEqual({ value: 4.5 });
    for (const bad of ["", "   ", NaN, Infinity, null, [], true, {}, { tone: "bad" }, { value: "4" }, { link: { label: "x" } }]) expect(readCell(bad)).toBeNull();
    expect(
      readCell({ text: "ok", value: 3, unit: "ms", tone: "warn", link: { label: "Log", url: "https://ci.example/1" }, metric: { value: 1 }, sort: 9, colour: "red" }),
    ).toEqual({ text: "ok", value: 3, unit: "ms", tone: "warn", link: { label: "Log", url: "https://ci.example/1" }, metric: { value: 1 }, sort: 9 });
    expect(readCell({ text: "x", tone: "purple", sort: NaN, metric: { value: "1" } })).toEqual({ text: "x" });
    expect(readCell({ text: "x".repeat(600) })!.text!.length).toBe(500);

    const s = readSection({
      id: "t",
      title: "T",
      columns: [{ key: "a" }, { key: "b" }],
      rows: [{ label: "r", value: "summary", cells: { a: "x", b: { tone: "bad" }, c: "not a column", label: "not drawn" } }, { label: "", cells: { a: 1 } }],
    })!;
    expect(s.rows).toEqual([{ label: "r", value: "summary", cells: { a: { text: "x" } } }]);
  });

  it("a starting order needs a known column (or the label)", () => {
    const cols: TableColumn[] = [{ key: "p99", label: "p99" }];
    expect(readSort({ key: "p99", dir: "desc" }, cols)).toEqual({ key: "p99", dir: "desc" });
    expect(readSort({ key: "p99", dir: "sideways" }, cols)).toEqual({ key: "p99", dir: "asc" });
    expect(readSort({ key: "label" }, cols)).toEqual({ key: "label", dir: "asc" });
    expect(readSort({ key: "p50" }, cols)).toBeNull();
    expect(readSort("p99", cols)).toBeNull();
  });

  it("a section without usable columns reads as before, cells and all ignored", () => {
    const plain = { id: "p", title: "P", rows: [{ label: "a", value: "1", cells: { x: "y" } }] };
    expect(readSection(plain)).toEqual({ id: "p", title: "P", collapsed: false, rows: [{ label: "a", value: "1" }] });
    expect(readSection({ ...plain, columns: [{ label: "no key" }], sort: { key: "x" } })).toEqual(readSection(plain));
  });
});

describe("what a cell shows", () => {
  const col = (over: Partial<TableColumn> = {}): TableColumn => ({ key: "c", label: "C", ...over });
  it("text, else the number compactly with its unit, else a date, else the link's label", () => {
    expect(cellText({ text: "hi", value: 3 }, col())).toBe("hi");
    expect(cellText({ value: 1234, unit: "ms" }, col())).toBe("1.23k ms");
    expect(cellText({ value: 12 }, col({ kind: "number" }))).toBe("12");
    const t = new Date(2026, 0, 15, 9, 5).getTime();
    expect(cellText({ value: t }, col({ kind: "date" }))).toBe("Jan 15 09:05");
    expect(cellText({ text: "not a date" }, col({ kind: "date" }))).toBe("not a date");
    expect(cellText({ link: { label: "Log", url: "https://x.example" } }, col({ kind: "link" }))).toBe("Log");
    expect(cellText({ metric: { value: 1400, format: "duration-ms" } }, col())).toBe("1.4 s");
  });

  it("numbers and metrics align right by default; a column's own alignment wins", () => {
    const rows: SectionRow[] = [{ label: "a", cells: { n: { value: 1 }, t: { text: "x" }, m: { metric: { value: 1 } } } }, { label: "b" }];
    expect(alignOf({ key: "n", label: "" }, rows)).toBe("right");
    expect(alignOf({ key: "t", label: "" }, rows)).toBe("left");
    expect(alignOf({ key: "m", label: "" }, rows)).toBe("right");
    expect(alignOf({ key: "t", label: "", kind: "number" }, rows)).toBe("right");
    expect(alignOf({ key: "n", label: "", align: "center" }, rows)).toBe("center");
    expect(alignOf({ key: "n", label: "", kind: "text" }, rows)).toBe("left");
    expect(alignOf({ key: "empty", label: "" }, rows)).toBe("left");
  });
});

describe("sorting a table", () => {
  const cols: TableColumn[] = [
    { key: "p99", label: "p99", kind: "metric", sortable: true },
    { key: "name", label: "Name", sortable: true },
    { key: "when", label: "When", kind: "date", sortable: true },
  ];
  const rows: SectionRow[] = [
    { label: "c", cells: { p99: { metric: { value: 300 } }, name: { text: "item 10" }, when: { text: "2026-01-15T10:00:00Z" } } },
    { label: "a", cells: { p99: { value: 100 }, name: { text: "Item 2" }, when: { value: Date.UTC(2026, 0, 15, 9) } } },
    { label: "b", cells: { name: { text: "item 1", sort: "zzz" } } },
    { label: "d", cells: { p99: { metric: { value: 200 }, sort: 50 }, name: { text: "item 2" } } },
  ];
  const order = (s: SortState | null, key = "label"): string[] => sortRows(rows, cols, s).map((r) => (key === "label" ? r.label : ""));

  it("by the cell's sort, else the metric's value, else the number; missing cells last both ways", () => {
    expect(order({ key: "p99", dir: "asc" })).toEqual(["d", "a", "c", "b"]);
    expect(order({ key: "p99", dir: "desc" })).toEqual(["c", "a", "d", "b"]);
  });

  it("texts numeric aware and case-blind, stable for equal ones; a cell's sort overrides its text", () => {
    // "Item 2" and "item 2" compare equal: sent order stands.
    expect(order({ key: "name", dir: "asc" })).toEqual(["a", "d", "c", "b"]);
    expect(order({ key: "name", dir: "desc" })).toEqual(["b", "c", "a", "d"]);
  });

  it("dates by time, the label column by the label; none = as sent", () => {
    expect(order({ key: "when", dir: "asc" })).toEqual(["a", "c", "b", "d"]);
    expect(order({ key: "label", dir: "desc" })).toEqual(["d", "c", "b", "a"]);
    expect(order(null)).toEqual(["c", "a", "b", "d"]);
  });

  it("numbers before texts in one column", () => {
    const mixed: SectionRow[] = [{ label: "t", cells: { x: { text: "n/a" } } }, { label: "n", cells: { x: { value: 5 } } }];
    expect(sortRows(mixed, [{ key: "x", label: "X" }], { key: "x", dir: "asc" }).map((r) => r.label)).toEqual(["n", "t"]);
  });

  it("a header press cycles ascending, descending, as sent; another column starts ascending", () => {
    expect(nextSort(null, "p99")).toEqual({ key: "p99", dir: "asc" });
    expect(nextSort({ key: "p99", dir: "asc" }, "p99")).toEqual({ key: "p99", dir: "desc" });
    expect(nextSort({ key: "p99", dir: "desc" }, "p99")).toBeNull();
    expect(nextSort({ key: "p99", dir: "desc" }, "name")).toEqual({ key: "name", dir: "asc" });
  });
});
