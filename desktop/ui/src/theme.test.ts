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
  colorBase,
  compositeOver,
  parseColor,
  resolveTokens,
  termChromeFailures,
  termChromeFor,
  TERM_CHROME_PAIRS,
  TERM_CHROME_TOKENS,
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

describe("the chart tokens", () => {
  const PALETTE = Array.from({ length: 8 }, (_, i) => `chart-${i + 1}`);

  it("every built-in theme, dark and light, names the palette, the frame tokens and the chart height in both densities", () => {
    for (const base of [DARK, LIGHT]) {
      for (const name of [...PALETTE, "chart-grid", "chart-axis", "chart-crosshair", "chart-band-opacity"]) expect(base[name], name).toBeTruthy();
      expect(Number(base["chart-band-opacity"])).toBeGreaterThan(0);
      expect(Number(base["chart-band-opacity"])).toBeLessThan(1);
    }
    for (const density of [COMFORTABLE, COMPACT]) expect(density["chart-height"]).toMatch(/^\d+px$/);
  });

  it("each palette colour reads at least 3:1 on the surfaces a chart sits on, and no two neighbours repeat", () => {
    for (const base of [DARK, LIGHT]) {
      const all = { ...base, ...COMFORTABLE };
      for (const name of PALETTE) {
        const fg = resolveTokens(`var(--ui-${name})`, all);
        for (const bg of ["bg", "bg-raised"]) {
          expect(contrastRatio(fg, resolveTokens(`var(--ui-${bg})`, all)), `${name} on ${bg}`).toBeGreaterThanOrEqual(3);
        }
      }
      expect(new Set(PALETTE.map((n) => base[n])).size).toBe(8);
    }
  });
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

describe("terminal overlay chrome", () => {
  it("Dark keeps the overlays exactly as they were drawn", () => {
    const dark = termChromeFor("dark");
    expect(dark).toEqual({
      "term-hud-bg": "rgba(20,21,24,.85)",
      "term-hud-fg": "#9aa0aa",
      "term-pill-bg": "#2a2c31",
      "term-pill-fg": "#9aa0aa",
      "term-tip-bg": "#1b1d21",
      "term-tip-border": "#2a2c31",
      "term-tip-fg": "#9ecbff",
      "term-hint-bg": "#16181d",
      "term-hint-border": "#23262c",
      "term-hint-fg": "#8b949e",
      "term-flash-bg": "#2d1a1a",
      "term-flash-border": "#f85149",
      "term-flash-fg": "#f85149",
      "term-link-underline": "#5ea6ff",
    });
    expect(Object.keys(dark)).toEqual([...TERM_CHROME_TOKENS]);
  });

  it("reads over the terminal on both built-ins, and Light's overlays are light", () => {
    expect(termChromeFailures({ ...DARK, ...COMFORTABLE })).toEqual([]);
    expect(termChromeFailures({ ...LIGHT, ...COMFORTABLE })).toEqual([]);
    expect(TERM_CHROME_PAIRS.length).toBe(5);
    const light = termChromeFor("light");
    for (const bg of ["term-hud-bg", "term-pill-bg", "term-tip-bg", "term-hint-bg", "term-flash-bg"]) {
      expect(colorBase(compositeOver(light[bg], LIGHT["term-bg"])!), bg).toBe("light");
    }
  });

  it("lays a translucent overlay over the terminal before measuring, and names an unreadable pair", () => {
    expect(compositeOver("rgba(0,0,0,.5)", "#ffffff")).toBe("#808080");
    expect(compositeOver("#00000080", "#ffffff")).toBe("#7f7f7f");
    expect(compositeOver("#123456", "#ffffff")).toBe("#123456");
    expect(compositeOver("transparent", "#ffffff")).toBeNull();
    // Dark's translucent HUD over a white terminal lets enough white through
    // to lose its text: why a light terminal gets the light overlay set.
    const failures = termChromeFailures({ ...DARK, ...COMFORTABLE, "term-bg": "#ffffff" });
    expect(failures).toHaveLength(1);
    expect(termChromeFailures({ ...DARK, ...COMFORTABLE, "term-bg": "#ffffff", ...termChromeFor("light") })).toEqual([]);
    expect(failures[0]).toMatch(/^term-hud-fg on term-hud-bg: contrast \d\.\d\d is below 4\.5$/);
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
