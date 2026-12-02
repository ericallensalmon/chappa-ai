// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { readdirSync, readFileSync } from "node:fs";
import { Appearance } from "./appearance";
import { join } from "node:path";
import {
  COMFORTABLE,
  COMPACT,
  CONTRAST_PAIRS,
  DARK,
  LIGHT,
  TOKEN_NAMES,
  applyAppearance,
  clampDensity,
  clampThemeChoice,
  contrastFailures,
  contrastRatio,
  parseColor,
  resolveTokens,
  tokenCss,
} from "./theme";

const SRC = join(process.cwd(), "src");

function sources(dir = SRC): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = join(dir, e.name);
    if (e.isDirectory()) return e.name === "__snapshots__" ? [] : sources(p);
    return e.name.endsWith(".ts") && !e.name.endsWith(".test.ts") ? [p] : [];
  });
}

afterEach(() => {
  document.head.querySelector("style[data-theme-tokens]")?.remove();
  delete document.documentElement.dataset.theme;
  delete document.documentElement.dataset.density;
});

describe("the token tables", () => {
  it("Dark and Light name the same tokens, and so do both densities", () => {
    expect(Object.keys(LIGHT)).toEqual(Object.keys(DARK));
    expect(Object.keys(COMPACT)).toEqual(Object.keys(COMFORTABLE));
    expect(new Set(TOKEN_NAMES).size).toBe(TOKEN_NAMES.length);
  });

  it("every var(--ui-…) the UI reads is a token, and every reference resolves", () => {
    const used = new Set<string>();
    for (const f of [...sources(), join(process.cwd(), "index.html")]) {
      for (const m of readFileSync(f, "utf8").matchAll(/var\(--ui-([a-z0-9-]+)\)/g)) used.add(m[1]);
    }
    expect(used.size).toBeGreaterThan(100);
    expect([...used].filter((n) => !TOKEN_NAMES.includes(n))).toEqual([]);
    for (const base of [DARK, LIGHT]) {
      for (const density of [COMFORTABLE, COMPACT]) {
        const all = { ...base, ...density };
        for (const name of TOKEN_NAMES) expect(resolveTokens(`var(--ui-${name})`, all)).not.toContain("var(");
      }
    }
  });

  it("compact never sets UI text below 10px and keeps every size in px", () => {
    for (const [name, value] of Object.entries(COMPACT)) {
      const resolved = resolveTokens(`var(--ui-${name})`, COMPACT);
      for (const px of resolved.split(" ")) expect(px).toMatch(/^\d+(\.\d+)?px$/);
      if (name.startsWith("size-")) expect(parseFloat(resolved)).toBeGreaterThanOrEqual(10);
      expect(value).not.toBe("");
    }
  });

  it("resolves references between tokens and leaves an unknown name as written", () => {
    expect(resolveTokens("color:var(--ui-chip-ok-fg);")).toBe("color:#3fb950;");
    expect(resolveTokens("color:var(--ui-chip-ok-fg);", { ...LIGHT })).toBe("color:#1a7f37;");
    expect(resolveTokens("x:var(--ui-no-such-token)")).toBe("x:var(--ui-no-such-token)");
  });

  it("unknown choices fall back to Dark and comfortable", () => {
    expect(clampThemeChoice("light")).toBe("light");
    expect(clampThemeChoice("system")).toBe("system");
    expect(clampThemeChoice("neon")).toBe("dark");
    expect(clampThemeChoice(undefined)).toBe("dark");
    expect(clampDensity("compact")).toBe("compact");
    expect(clampDensity("tiny")).toBe("comfortable");
  });
});

describe("contrast", () => {
  it("measures the WCAG ratio of plain colours only", () => {
    expect(contrastRatio("#000", "#ffffff")).toBeCloseTo(21, 5);
    expect(contrastRatio("rgb(255,255,255)", "#fff")).toBeCloseTo(1, 5);
    expect(contrastRatio("#777", "#fff")).toBeCloseTo(4.48, 2);
    expect(parseColor("rgba(0,0,0,.5)")).toBeNull();
    expect(parseColor("transparent")).toBeNull();
    expect(contrastRatio("var(--ui-text)", "#fff")).toBeNull();
  });

  it("both built-in themes pass the floor", () => {
    expect(contrastFailures({ ...DARK })).toEqual([]);
    expect(contrastFailures({ ...LIGHT })).toEqual([]);
    expect(CONTRAST_PAIRS.length).toBeGreaterThan(10);
  });

  it("a theme with unreadable core text, or a core colour that is not a plain colour, is named", () => {
    const failures = contrastFailures({ ...DARK, text: "#111214", "text-muted": "transparent" });
    expect(failures.find((f) => f.startsWith("text on bg:"))).toMatch(/^text on bg: contrast 1\.\d\d is below 4\.5$/);
    expect(failures).toContain("text-muted on bg: not a plain colour");
  });
});

describe("applying", () => {
  it("publishes the tokens on :root, first in <head>, and marks the base and density", () => {
    document.head.appendChild(document.createElement("style"));
    applyAppearance("light", "compact");
    const sheet = document.head.querySelector<HTMLStyleElement>("style[data-theme-tokens]")!;
    expect(document.head.firstElementChild).toBe(sheet);
    expect(sheet.textContent).toContain(":root{--ui-bg:#ffffff;");
    expect(sheet.textContent).toContain("--ui-size-body:12px;");
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(document.documentElement.dataset.density).toBe("compact");
    expect(document.documentElement.style.colorScheme).toBe("light");
    // Re-applying replaces the sheet instead of stacking another.
    applyAppearance("dark", "comfortable");
    expect(document.head.querySelectorAll("style[data-theme-tokens]")).toHaveLength(1);
    expect(sheet.textContent).toContain(":root{--ui-bg:#0d0e10;");
  });

  it("a token set overrides the base's values and cannot add names the base lacks", () => {
    applyAppearance("dark", "comfortable", { accent: "#ff00aa", "made-up": "red" });
    const css = document.head.querySelector("style[data-theme-tokens]")!.textContent!;
    expect(css).toContain("--ui-accent:#ff00aa;");
    expect(css).toContain("--ui-text:#d6d8dc;");
    expect(css).not.toContain("made-up");
  });

  it("tokenCss writes one custom property per token", () => {
    expect(tokenCss({ a: "1px", b: "#000" })).toBe(":root{--ui-a:1px;--ui-b:#000;}");
  });

  it("Follow system tracks the OS setting live", () => {
    let light = false;
    const listeners: Array<() => void> = [];
    const query = {
      get matches() {
        return light;
      },
      addEventListener: (_: string, fn: () => void) => listeners.push(fn),
      removeEventListener: () => {},
    };
    const win = Object.assign(Object.create(window), { matchMedia: () => query, document }) as Window & typeof globalThis;
    const look = new Appearance(win);
    look.set("system", "comfortable");
    expect(document.documentElement.dataset.theme).toBe("dark");
    light = true;
    for (const fn of listeners) fn();
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(document.head.querySelector("style[data-theme-tokens]")!.textContent).toContain("--ui-bg:#ffffff;");
    // A fixed choice ignores the OS.
    look.set("dark", "comfortable");
    for (const fn of listeners) fn();
    expect(document.documentElement.dataset.theme).toBe("dark");
    look.dispose();
  });
});
