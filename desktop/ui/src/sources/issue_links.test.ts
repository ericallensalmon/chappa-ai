// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { findKeys, issueLinkRules, linkPieces, onDeclaredHost, paintLinkedText, parseKeyPattern, type IssueLinkSource } from "./issue_links";
import { fixture } from "./test-utils";

const MANIFEST = fixture("manifest") as unknown as { linkHosts: string[]; issueKeys: { pattern: string; url: string } };
const DEFAULT = "[A-Z][A-Z0-9]{1,9}-\\d{1,7}";

const source = (over: Partial<ipc.SourceDto> = {}): IssueLinkSource =>
  ({ id: "fx", trusted: true, trust: { linkHosts: MANIFEST.linkHosts }, issueKeys: MANIFEST.issueKeys, ...over }) as IssueLinkSource;
const keys = (text: string, pattern: string): string[] => findKeys(text, parseKeyPattern(pattern)!).map(([a, b]) => text.slice(a, b));

describe("issue key patterns", () => {
  it("a tracker-style pattern finds whole keys only", () => {
    expect(keys("ABC-12: fix login, see ABC-3 and ABC-4x", DEFAULT)).toEqual(["ABC-12", "ABC-3"]);
    expect(keys("feature/ABC-123-retry", DEFAULT)).toEqual(["ABC-123"]);
    expect(keys("ABC-12345678", DEFAULT)).toEqual([]);
    expect(keys("abc-1 A-1", DEFAULT)).toEqual([]);
    expect(keys("fixes #42 and PR#7", "#\\d{1,6}")).toEqual(["#42"]);
    expect(keys("Change 5, follows up ABC-77", MANIFEST.issueKeys.pattern)).toEqual(["ABC-77"]);
  });

  // The same lists as the Rust reader's test: a pattern a backtracking
  // engine could stall on cannot be written, and the two readers agree.
  it("issue key patterns outside the grammar are refused", () => {
    for (const bad of [
      "",
      "(a+)+$",
      "[A-Z]+-\\d+",
      "A*",
      "A?B",
      "a|b",
      ".{1,5}",
      "[^A]",
      "\\w{2}",
      "[A-Z]{0,3}",
      "[A-Z]{1,33}",
      "[A-Z]{3,2}",
      "[A-Z]{1,999}",
      "[a-Z]",
      "[Z-A]",
      "[A-]",
      "[]",
      "[A-Z",
      "A{1,2",
      "ABCDEFGHI",
      "é",
      "[A-Z0-9]{1,9}[0-9]{1,3}",
      "A",
      "A".repeat(65),
    ]) {
      expect(parseKeyPattern(bad), bad).toBeNull();
    }
    for (const ok of [DEFAULT, "#\\d{1,6}", "![0-9]{1,6}", "[A-Z]{2,5}-[0-9]{1,6}", "PROJ-\\d{1,6}"]) {
      expect(parseKeyPattern(ok), ok).not.toBeNull();
    }
  });

  it("finding keys is one pass on hostile text", () => {
    const parts = parseKeyPattern("[A-Z]{1,32}-\\d{1,32}")!;
    const started = performance.now();
    expect(findKeys("A".repeat(200_000), parts)).toEqual([]);
    expect(findKeys("A-".repeat(100_000), parts)).toEqual([]);
    expect(performance.now() - started).toBeLessThan(2000);
  });
});

describe("issue key links", () => {
  it("a link opens only on a host the source declared", () => {
    const hosts = ["tracker.example", "dev.example.test:8443", "localhost:*"];
    expect(onDeclaredHost("https://tracker.example/browse/A-1", hosts)).toBe(true);
    expect(onDeclaredHost("https://TRACKER.example:443/browse/A-1", hosts)).toBe(true);
    expect(onDeclaredHost("https://dev.example.test:8443/x", hosts)).toBe(true);
    expect(onDeclaredHost("http://localhost:5173/x", hosts)).toBe(true);
    for (const bad of [
      "https://tracker.example:8443/x",
      "https://sub.tracker.example/x",
      "https://dev.example.test/x",
      "https://user@tracker.example/x",
      "javascript:alert(1)",
      "file:///etc/passwd",
      "not a url",
    ]) {
      expect(onDeclaredHost(bad, hosts), bad).toBe(false);
    }
  });

  it("issue key links only for a declared host and a trusted source; plain text otherwise", () => {
    const text = "Change 5, follows up ABC-77";
    expect(linkPieces(text, issueLinkRules([source()]))).toEqual([
      { text: "Change 5, follows up " },
      { text: "ABC-77", url: "https://registry.example/browse/ABC-77", sourceId: "fx" },
    ]);
    // The template's host is not one the source declared: plain text.
    const offHost = source({ issueKeys: { pattern: MANIFEST.issueKeys.pattern, url: "https://tracker.other.example/{key}" } });
    expect(linkPieces(text, issueLinkRules([offHost]))).toEqual([{ text }]);
    // Untrusted, no rule, a pattern outside the grammar, a template without
    // its one slot: no links.
    expect(issueLinkRules([source({ trusted: false })])).toEqual([]);
    expect(issueLinkRules([source({ issueKeys: null })])).toEqual([]);
    expect(issueLinkRules([source({ issueKeys: { pattern: "(A+)+", url: MANIFEST.issueKeys.url } })])).toEqual([]);
    expect(issueLinkRules([source({ issueKeys: { pattern: MANIFEST.issueKeys.pattern, url: "https://registry.example/x" } })])).toEqual([]);
    // The key is encoded into its slot, so it cannot reach another path.
    const hash = issueLinkRules([source({ issueKeys: { pattern: "#\\d{1,6}", url: "https://registry.example/issues/{key}" } })]);
    expect(linkPieces("see #12", hash)[1]).toEqual({ text: "#12", url: "https://registry.example/issues/%2312", sourceId: "fx" });
  });

  it("the first source whose key sits at a place wins it", () => {
    const other = source({ id: "two", issueKeys: { pattern: "[A-Z]{3}-\\d{2}", url: "https://dev.example.test/i/{key}" } });
    const pieces = linkPieces("ABC-77 and ABC-1", issueLinkRules([source(), other]));
    expect(pieces.filter((p) => "url" in p).map((p) => ("url" in p ? `${p.sourceId}:${p.text}` : ""))).toEqual(["fx:ABC-77", "fx:ABC-1"]);
  });

  it("draws text as text, keys as links through the checked opener, and nothing as HTML", () => {
    const deps = { openLink: vi.fn(async () => {}), say: vi.fn() };
    const p = document.createElement("div");
    const evil = "<img src=x onerror=alert(1)> ABC-77 <b>x</b>";
    paintLinkedText(p, evil, [source()], deps);
    expect(p.querySelector("img, b")).toBeNull();
    expect(p.textContent).toBe(evil);
    const link = p.querySelector<HTMLElement>(".chappa-issue-link")!;
    expect([link.textContent, link.dataset.url, link.tabIndex]).toEqual(["ABC-77", "https://registry.example/browse/ABC-77", 0]);
    const outer = vi.fn();
    p.addEventListener("click", outer);
    link.click();
    expect(deps.openLink).toHaveBeenCalledWith("fx", "https://registry.example/browse/ABC-77");
    expect(outer).not.toHaveBeenCalled();
    // Without a rule it is the plain text, and a repaint replaces the old.
    paintLinkedText(p, "ABC-77", undefined, deps);
    expect([p.childNodes.length, p.textContent]).toEqual([1, "ABC-77"]);
    // Inside a button the key is no focus stop of its own.
    const b = document.createElement("button");
    paintLinkedText(b, "ABC-77", [source()], deps);
    expect(b.querySelector<HTMLElement>(".chappa-issue-link")!.tabIndex).toBe(-1);
  });
});
