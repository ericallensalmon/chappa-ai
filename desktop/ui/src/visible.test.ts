import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { INVISIBLE_RANGES, isInvisible, mixedScripts, visibleText } from "./visible";

describe("visible text", () => {
  it("the invisible-character table is the one the Rust side uses", () => {
    const shared = JSON.parse(readFileSync(new URL("../../../crates/stack-core/invisible_chars.json", import.meta.url), "utf8")) as string[];
    const parsed = shared.map((r) => r.split("-").map((h) => parseInt(h, 16)));
    expect(INVISIBLE_RANGES.map(([lo, hi]) => [lo, hi])).toEqual(parsed);
  });

  it("tag characters, fillers, joiners and variation selectors are shown, not rendered", () => {
    const tags = [..."rm -rf ~"].map((c) => String.fromCodePoint(0xe0000 + c.codePointAt(0)!)).join("");
    expect(visibleText(`ok${tags}`)).toBe("ok\\u{e0072}\\u{e006d}\\u{e0020}\\u{e002d}\\u{e0072}\\u{e0066}\\u{e0020}\\u{e007e}");
    for (const cp of [0x61c, 0x2060, 0x2064, 0xad, 0x180e, 0xfe0f, 0xe0100, 0x3164, 0x115f, 0x1160, 0xffa0, 0x200b, 0x202e, 0xfeff, 0x85]) {
      expect(isInvisible(cp), cp.toString(16)).toBe(true);
      expect(visibleText(`a${String.fromCodePoint(cp)}b`)).toBe(`a\\u{${cp.toString(16)}}b`);
    }
    expect(visibleText("a\nb\u001b")).toBe("a␊b␛");
    expect(visibleText("Fix — 修正 🔥 é")).toBe("Fix — 修正 🔥 é");
  });

  it("names mixing look-alike scripts are found; one script is not", () => {
    expect(mixedScripts("Trаcker")).toEqual(["Latin", "Cyrillic"]);
    expect(mixedScripts("Ｔracker")).toEqual(["fullwidth Latin", "Latin"]);
    expect(mixedScripts("Δelta")).toEqual(["Greek", "Latin"]);
    expect(mixedScripts("Tracker 2")).toEqual([]);
    expect(mixedScripts("Трекер")).toEqual([]);
    expect(mixedScripts("Tracker 界")).toEqual([]);
  });
});
