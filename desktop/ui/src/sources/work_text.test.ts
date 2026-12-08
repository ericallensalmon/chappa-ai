import { describe, expect, it } from "vitest";
import type * as ipc from "../ipc";
import {
  FOUND_MAX,
  LINK_MAX,
  SCAN_TEXT_MAX,
  draftProgress,
  draftTools,
  findWorkRefs,
  hostFirst,
  keyOfLink,
  linksIn,
  parseDraft,
  searchSuggestion,
  type WorkTextRow,
  type WorkTextSource,
} from "./work_text";
import { issueLinkRules } from "./issue_links";

const PATTERN = "[A-Z]{2,5}-\\d{1,6}";

const source = (over: Partial<ipc.SourceDto> = {}): WorkTextSource =>
  ({
    id: "trk",
    label: "Tracker",
    trusted: true,
    trust: { linkHosts: ["tracker.example"] },
    issueKeys: { pattern: PATTERN, url: "https://tracker.example/browse/{key}", host: "tracker.example" },
    ...over,
  }) as WorkTextSource;

const row = (key: string, over: Partial<WorkTextRow> = {}): WorkTextRow => ({
  id: `trk|${key}`,
  key,
  sourceId: "trk",
  title: `Title of ${key}`,
  url: `https://tracker.example/browse/${key}`,
  ...over,
});

const keysOf = (text: string, sources = [source()], rows: WorkTextRow[] = []): string[] =>
  findWorkRefs(text, sources, rows).map((r) => `${r.how}:${r.key}`);

describe("start work from text: finding work items", () => {
  it("finds keys only with a trusted source's declared pattern, and names the source", () => {
    const refs = findWorkRefs("Could you look at ABC-12 and XY-7? Not abc-3 or ABC-1234567.", [source()], [row("ABC-12")]);
    expect(refs.map((r) => r.key)).toEqual(["ABC-12", "XY-7"]);
    expect(refs[0]).toMatchObject({ sourceId: "trk", sourceLabel: "Tracker", how: "key", rowId: "trk|ABC-12", title: "Title of ABC-12", url: "https://tracker.example/browse/ABC-12" });
    expect(refs[1]).toMatchObject({ rowId: null, url: "https://tracker.example/browse/XY-7" });
  });

  it("an untrusted source, or one without a declared pattern, finds nothing", () => {
    expect(keysOf("ABC-12", [source({ trusted: false })])).toEqual([]);
    expect(keysOf("ABC-12", [source({ issueKeys: null })])).toEqual([]);
    // Key-shaped text alone is not a match without a pattern that finds it.
    expect(keysOf("ABC-12", [])).toEqual([]);
  });

  // A pattern outside the bounded grammar is never compiled or run: a
  // pattern a backtracking engine could stall on finds nothing, at once.
  it("a key pattern outside the bounded grammar is never run", () => {
    for (const pattern of ["(a+)+$", "[A-Z]+-\\d+", "(A|AA)*B", "\\w+"]) {
      const s = source({ issueKeys: { pattern, url: "https://tracker.example/browse/{key}" } });
      expect(issueLinkRules([s])).toEqual([]);
      const t = performance.now();
      expect(findWorkRefs(`${"a".repeat(SCAN_TEXT_MAX)}!`, [s], [])).toEqual([]);
      expect(performance.now() - t).toBeLessThan(1000);
    }
  });

  it("a long text is cut before it is scanned, and the matches are capped", () => {
    const many = Array.from({ length: FOUND_MAX + 20 }, (_, i) => `AB-${i + 1}`).join(" ");
    expect(findWorkRefs(many, [source()], [])).toHaveLength(FOUND_MAX);
    const late = `${"x ".repeat(SCAN_TEXT_MAX)}ABC-1`;
    expect(keysOf(late)).toEqual([]);
    const t = performance.now();
    findWorkRefs("AB-1 ".repeat(200_000), [source()], []);
    expect(performance.now() - t).toBeLessThan(2000);
  });

  it("a key whose link would leave the source's declared hosts is not offered", () => {
    const offHost = source({ trust: { linkHosts: ["other.example"] } as ipc.SourceTrustDto });
    expect(keysOf("ABC-12", [offHost])).toEqual([]);
  });

  it("a tracker link counts only when it is built on the source's URL template, on its host", () => {
    const text = [
      "see https://tracker.example/browse/ABC-12.",
      "and <https://tracker.example/browse/DE-4?focus=1>",
      "not https://tracker.example.evil.test/browse/FG-5",
      "not https://evil.test/tracker.example/browse/HI-6",
      "not http://tracker.example/browse/JK-7",
      "not https://tracker.example/browse/LM-8x",
      "not https://user@tracker.example/browse/NO-9",
    ].join("\n");
    const refs = findWorkRefs(text, [source({ issueKeys: { pattern: "[A-Z]{2,5}-\\d{1,6}", url: "https://tracker.example/browse/{key}" } })], []);
    const links = refs.filter((r) => r.how === "link").map((r) => r.key);
    expect(links).toEqual(["ABC-12", "DE-4"]);
    // The keys in the text that are not tracker links are still found as
    // keys, each opening on the declared host, never on the text's.
    for (const r of refs) expect(new URL(r.url!).host).toBe("tracker.example");
  });

  it("a link equal to a loaded item's own link names that item", () => {
    const s = source({ issueKeys: null });
    const r = row("ABC-12", { url: "https://tracker.example/items/991" });
    const refs = findWorkRefs("look: https://tracker.example/items/991/", [s], [r]);
    expect(refs).toEqual([expect.objectContaining({ key: "ABC-12", how: "link", rowId: "trk|ABC-12", url: "https://tracker.example/items/991" })]);
    // Off the source's declared hosts, the same equality is not enough.
    const off = row("ABC-12", { url: "https://elsewhere.test/items/991" });
    expect(findWorkRefs("https://elsewhere.test/items/991", [s], [off])).toEqual([]);
  });

  it("links are read from running text with a bounded scan", () => {
    expect(linksIn("a https://x.test/a, (https://y.test/b) 'https://z.test/c'! xhttps://no.test")).toEqual([
      "https://x.test/a",
      "https://y.test/b",
      "https://z.test/c",
    ]);
    expect(linksIn(`https://x.test/${"a".repeat(LINK_MAX)}`)).toEqual([]);
    const [rule] = issueLinkRules([source()]);
    expect(keyOfLink("https://tracker.example/browse/ABC-1/comments", rule)).toBe("ABC-1");
    expect(keyOfLink("https://tracker.example/browse/ABC-1#c2", rule)).toBe("ABC-1");
    expect(keyOfLink("https://tracker.example/browse/abc-1", rule)).toBeNull();
  });

  it("links are shown host first", () => {
    expect(hostFirst("https://tracker.example/browse/ABC-1?x=1")).toEqual({ host: "tracker.example", rest: "/browse/ABC-1?x=1" });
    expect(hostFirst("https://tracker.example:8443/")).toEqual({ host: "tracker.example:8443", rest: "" });
    expect(hostFirst("not a url")).toBeNull();
  });

  it("a text without a key offers its first line as a search", () => {
    expect(searchSuggestion("\n\n  Login   page broken \nmore")).toBe("Login page broken");
    expect(searchSuggestion("   ")).toBe("");
    expect(searchSuggestion("x".repeat(500))).toHaveLength(80);
  });
});

describe("draft reply: reading the agent's answer", () => {
  const ev = (seq: number, kind: ipc.AgentEventKind, payload: Record<string, unknown> = {}): ipc.AgentEventDto => ({ id: 1, seq, ts: seq, kind, payload });

  it("splits the answer into its summary and reply", () => {
    expect(parseDraft("SUMMARY: They want the report.\nREPLY:\nHi,\n\nFriday works.\n")).toEqual({ summary: "They want the report.", reply: "Hi,\n\nFriday works." });
    expect(parseDraft("Summary:\nAsks for a date.\nReply: Monday.")).toEqual({ summary: "Asks for a date.", reply: "Monday." });
    expect(parseDraft("Just a reply.")).toEqual({ summary: "", reply: "Just a reply." });
  });

  it("is done at the end of the first turn, failed on an error, and counts tool use", () => {
    expect(draftProgress([ev(1, "turn_started")])).toEqual({ state: "working", toolCalls: 0 });
    expect(draftProgress([ev(1, "turn_started"), ev(2, "text", { text: "thinking", thinking: true }), ev(3, "text", { text: "SUMMARY: a\nREPLY: b" }), ev(4, "turn_ended", {})])).toEqual({
      state: "done",
      answer: "SUMMARY: a\nREPLY: b",
      toolCalls: 0,
    });
    expect(draftProgress([ev(1, "tool_call", { phase: "call" }), ev(2, "tool_call", { phase: "result" }), ev(3, "turn_ended", { result: "REPLY: ok" })])).toEqual({
      state: "done",
      answer: "REPLY: ok",
      toolCalls: 1,
    });
    expect(draftProgress([ev(1, "error", { message: "rate limited" })])).toMatchObject({ state: "failed", reason: "rate limited" });
    expect(draftProgress([ev(1, "turn_ended", { result: "" })])).toMatchObject({ state: "failed" });
  });

  it("offers only enabled tools whose CLI reads the text from standard input", () => {
    const tool = (id: number, tool_type: ipc.AgentToolType, enabled = true): ipc.AgentToolDto => ({ id, name: `t${id}`, tool_type, enabled }) as ipc.AgentToolDto;
    expect(draftTools([tool(1, "claude"), tool(2, "opencode"), tool(3, "codex"), tool(4, "claude", false)]).map((t) => t.id)).toEqual([1]);
    const docker = { ...tool(5, "claude"), runtime: { kind: "docker_exec" } } as ipc.AgentToolDto;
    const other = { ...tool(6, "claude"), run_as: "helper" } as ipc.AgentToolDto;
    expect(draftTools([docker, other])).toEqual([]);
  });
});
