import { describe, expect, it } from "vitest";

import type { DiffRowDto, PrFileDto, ThreadDto } from "./forge_ipc";
import {
  DIFF_MODE_KEY,
  anchorId,
  checksSummary,
  fileTree,
  flattenTree,
  foldRows,
  looksLikePrUrl,
  onForgeHost,
  openGap,
  readDiffMode,
  rowAnchor,
  rowKeys,
  sideAnchor,
  splitRows,
  threadsByLine,
  totalsText,
  wholeFileRows,
  writeDiffMode,
} from "./pr_page_model";

const ctx = (o: number, n: number, text = "x"): DiffRowDto => ({ kind: "context", old: o, new: n, text, cut: 0 });
const add = (n: number, text = "+"): DiffRowDto => ({ kind: "added", old: null, new: n, text, cut: 0 });
const del = (o: number, text = "-"): DiffRowDto => ({ kind: "removed", old: o, new: null, text, cut: 0 });

function file(path: string, over: Partial<PrFileDto> = {}): PrFileDto {
  return {
    path,
    oldPath: null,
    status: "modified",
    additions: 1,
    deletions: 1,
    binary: false,
    kind: "file",
    oldBlob: "aaaa111",
    newBlob: "bbbb222",
    viewed: false,
    ...over,
  };
}

describe("line anchors", () => {
  it("anchor removed rows on the left in the old blob and the rest on the right in the new", () => {
    expect(rowAnchor("a.rs", del(4), "o1", "n1")).toEqual({ path: "a.rs", side: "left", line: 4, blob: "o1" });
    expect(rowAnchor("a.rs", add(5), "o1", "n1")).toEqual({ path: "a.rs", side: "right", line: 5, blob: "n1" });
    expect(rowAnchor("a.rs", ctx(3, 6), "o1", "n1")).toEqual({ path: "a.rs", side: "right", line: 6, blob: "n1" });
    expect(sideAnchor("a.rs", ctx(3, 6), "left", "o1", "n1")).toEqual({ path: "a.rs", side: "left", line: 3, blob: "o1" });
    expect(sideAnchor("a.rs", add(6), "left", "o1", "n1")).toBeNull();
    expect(JSON.parse(anchorId({ path: "a.rs", side: "left", line: 3, blob: null }))).toEqual(["a.rs", "left", 3, null]);
  });

  it("place threads by side and line, a context row answering for both sides", () => {
    const t = (id: string, side: "left" | "right", line: number, path = "a.rs"): ThreadDto => ({
      id,
      path,
      side,
      line,
      originalLine: line,
      outdated: false,
      resolved: false,
      status: null,
      comments: [],
    });
    const by = threadsByLine([t("1", "right", 6), t("2", "left", 3), t("3", "right", 6, "b.rs")], "a.rs");
    expect(by.get("right:6")?.map((x) => x.id)).toEqual(["1"]);
    expect(rowKeys(ctx(3, 6))).toEqual(["right:6", "left:3"]);
    expect(rowKeys(del(3))).toEqual(["left:3"]);
    expect(rowKeys(add(6))).toEqual(["right:6"]);
  });
});

describe("the diff views", () => {
  const rows: DiffRowDto[] = [
    ...Array.from({ length: 10 }, (_, i) => ctx(i + 1, i + 1)),
    del(11),
    add(11),
    ...Array.from({ length: 30 }, (_, i) => ctx(i + 12, i + 12)),
    add(42),
    ...Array.from({ length: 5 }, (_, i) => ctx(i + 42, i + 43)),
  ];

  it("fold long unchanged runs into gaps around the changes", () => {
    const segs = foldRows(rows, 3);
    expect(segs.map((s) => s.kind)).toEqual(["gap", "rows", "gap", "rows", "gap"]);
    expect(segs[0]).toEqual({ kind: "gap", from: 0, to: 6 });
    expect(segs[1]).toEqual({ kind: "rows", from: 7, to: 14 });
  });

  it("open a gap a step at a time from either end, or all of it", () => {
    const gap = { from: 15, to: 38 };
    expect(openGap(gap, "down", 5)).toEqual([15, 19]);
    expect(openGap(gap, "up", 5)).toEqual([34, 38]);
    expect(openGap(gap, "all", 5)).toEqual([15, 38]);
    const segs = foldRows(rows, 3, [openGap(gap, "all")]);
    expect(segs.filter((s) => s.kind === "gap").length).toBe(2);
  });

  it("changes only keeps no context", () => {
    const segs = foldRows(rows, 0).filter((s) => s.kind === "rows");
    expect(segs).toEqual([
      { kind: "rows", from: 10, to: 11 },
      { kind: "rows", from: 42, to: 42 },
    ]);
  });

  it("side by side pairs a removed run with the added run after it", () => {
    const r = [ctx(1, 1), del(2), del(3), add(2), ctx(4, 3), add(4)];
    expect(splitRows(r)).toEqual([
      { left: 0, right: 0 },
      { left: 1, right: 3 },
      { left: 2, right: null },
      { left: 4, right: 4 },
      { left: null, right: 5 },
    ]);
  });

  it("the whole-file view is the new side, every line", () => {
    const r = [ctx(1, 1), del(2), add(2), ctx(3, 3)];
    expect(wholeFileRows(r)).toEqual([0, 2, 3]);
  });

  it("remember the chosen view", () => {
    const store = new Map<string, string>();
    const s = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    expect(readDiffMode(s)).toBe("unified");
    writeDiffMode("split", s);
    expect(store.get(DIFF_MODE_KEY)).toBe("split");
    expect(readDiffMode(s)).toBe("split");
    store.set(DIFF_MODE_KEY, "bogus");
    expect(readDiffMode(s)).toBe("unified");
  });
});

describe("files and facts", () => {
  it("build a folder tree with counts, single folders joined", () => {
    const tree = fileTree([file("src/app/main.rs", { additions: 3, deletions: 0 }), file("src/app/lib.rs"), file("README.md")]);
    const flat = flattenTree(tree).map(({ node, depth }) => `${depth}:${node.name}:${node.files}:+${node.additions}`);
    expect(flat).toEqual(["0:src/app:2:+4", "1:lib.rs:1:+1", "1:main.rs:1:+3", "0:README.md:1:+1"]);
  });

  it("sum the change and the viewed files", () => {
    expect(totalsText([file("a", { viewed: true }), file("b", { additions: null, deletions: null })])).toBe("2 files · +1 −1 · 1 of 2 viewed");
  });

  it("summarize the checks with the worst first", () => {
    const c = (state: "success" | "failure" | "pending" | "skipped") => ({ name: state, state, description: "", kind: "check", blocking: false });
    expect(checksSummary([])).toEqual({ text: "No checks", tone: "muted" });
    expect(checksSummary([c("success"), c("failure"), c("pending"), c("skipped")])).toEqual({
      text: "4 checks: 1 failing, 1 pending, 1 passed, 1 skipped or neutral",
      tone: "bad",
    });
    expect(checksSummary([c("success")]).tone).toBe("ok");
  });

  it("recognize pull request addresses", () => {
    expect(looksLikePrUrl("https://github.com/o/r/pull/12")).toBe(true);
    expect(looksLikePrUrl(" https://dev.azure.com/org/p/_git/r/pullrequest/3 ")).toBe(true);
    expect(looksLikePrUrl("https://github.com/o/r/issues/12")).toBe(false);
    expect(looksLikePrUrl("javascript:alert(1)")).toBe(false);
  });

  it("tell which addresses are on a forge host the app reads", () => {
    const hosts = new Set(["github.com", "dev.azure.com"]);
    expect(onForgeHost("https://GitHub.com/o/r/pull/1", hosts)).toBe(true);
    expect(onForgeHost("https://org.visualstudio.com/p/_git/r/pullrequest/1", hosts)).toBe(true);
    expect(onForgeHost("https://github.com.evil.example/o/r/pull/1", hosts)).toBe(false);
    expect(onForgeHost("not a url", hosts)).toBe(false);
  });
});
