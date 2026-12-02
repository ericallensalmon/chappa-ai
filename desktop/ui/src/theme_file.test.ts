// Theme files are data: every value is checked against its token's type and
// bounds, and a file with anything else in it is not applied at all.
import { describe, expect, it } from "vitest";
import { COMFORTABLE, DARK, TOKEN_NAMES, contrastFailures, termChromeFor } from "./theme";
import { checkToken, fontStack, parseThemeFile, terminalTokens, tokenKind, validateTheme } from "./theme_file";

const ANSI = [
  "#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
  "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#ffffff",
];

function good(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    version: 1,
    name: "Harbour",
    base: "dark",
    tokens: { accent: "#4fa3ff", "chip-bg": "rgba(79,163,255,0.12)", "row-pad-y": "4px", "card-pad": "6px 9px" },
    terminal: { foreground: "#E0E0E0", background: "#101418", cursor: "#4fa3ff", selection: "rgba(79,163,255,.3)", ansi: ANSI },
    density: "compact",
    fonts: { ui: "Geist Mono", terminal: "JetBrains Mono", terminalSize: 13 },
    icons: "bold",
    ...over,
  };
}

const errorsOf = (raw: unknown): string[] => validateTheme(raw).errors;

describe("a theme file's terminal overlays", () => {
  it("a light terminal on a dark theme gets the light overlay set, a matching one keeps the theme's", () => {
    const lightTerm = { foreground: "#202020", background: "#fafafa", ansi: ANSI };
    const flipped = parseThemeFile(JSON.stringify(good({ terminal: lightTerm }))).theme!;
    expect(terminalTokens(flipped)).toEqual({ ...termChromeFor("light"), "term-bg": "#fafafa" });
    const same = parseThemeFile(JSON.stringify(good())).theme!;
    expect(terminalTokens(same)).toEqual({ "term-bg": "#101418", "term-selection": "rgba(79,163,255,.3)" });
    const darkOnLight = parseThemeFile(JSON.stringify(good({ base: "light", tokens: {} }))).theme!;
    expect(terminalTokens(darkOnLight)).toMatchObject({ ...termChromeFor("dark"), "term-bg": "#101418" });
  });

  it("rejects overlay colours the theme sets that would not read over its terminal", () => {
    expect(errorsOf(good({ tokens: { "term-hud-fg": "#2a2a2a" } }))).toEqual([
      expect.stringMatching(/^term-hud-fg on term-hud-bg: contrast \d\.\d\d is below 4\.5$/),
    ]);
    expect(errorsOf(good({ tokens: { "term-pill-bg": "#9aa0aa" } }))[0]).toMatch(/^term-pill-fg on term-pill-bg:/);
    expect(errorsOf(good({ tokens: { "term-hud-fg": "#ffffff", "term-pill-bg": "#000000" } }))).toEqual([]);
  });
});

describe("a theme file", () => {
  it("validates into CSS-ready tokens, a terminal palette and its extras", () => {
    const { theme, errors } = parseThemeFile(JSON.stringify(good()));
    expect(errors).toEqual([]);
    expect(theme).toMatchObject({
      name: "Harbour",
      base: "dark",
      density: "compact",
      icons: "bold",
      fonts: { ui: "Geist Mono", terminal: "JetBrains Mono", terminalSize: 13 },
    });
    expect(theme!.tokens).toEqual({
      accent: "#4fa3ff",
      "chip-bg": "rgba(79,163,255,0.12)",
      "row-pad-y": "4px",
      "card-pad": "6px 9px",
      "font-sans": fontStack("Geist Mono"),
    });
    // Short and upper-case hex come out as #rrggbb.
    expect(theme!.terminal).toEqual({
      ansi: ANSI,
      foreground: "#e0e0e0",
      background: "#101418",
      cursor: "#4fa3ff",
      selection: "rgba(79,163,255,.3)",
    });
    expect(terminalTokens(theme!)).toEqual({ "term-bg": "#101418", "term-selection": "rgba(79,163,255,.3)" });
  });

  it("needs only a version, a name and a base", () => {
    const { theme, errors } = validateTheme({ version: 1, name: "Plain", base: "light" });
    expect(errors).toEqual([]);
    expect(theme).toMatchObject({ base: "light", tokens: {}, terminal: null, icons: "default" });
  });

  it("rejects raw CSS, url(), imports, scripts and markup in any value", () => {
    for (const hostile of [
      "red;}body{display:none",
      "url(https://example.com/x.png)",
      "URL(data:image/png;base64,AAAA)",
      "@import 'x.css'",
      "expression(alert(1))",
      "javascript:alert(1)",
      "<script>alert(1)</script>",
      "var(--ui-accent);color:red",
      "var(--other-thing)",
      "#12345",
      "rgb(256,0,0)",
      "rgba(0,0,0,2)",
    ]) {
      expect(errorsOf(good({ tokens: { accent: hostile } })).length, hostile).toBeGreaterThan(0);
      expect(errorsOf(good({ tokens: { "row-pad-y": hostile } })).length, hostile).toBeGreaterThan(0);
      expect(errorsOf(good({ tokens: { "header-font": hostile } })).length, hostile).toBeGreaterThan(0);
      expect(errorsOf(good({ terminal: { ...(good().terminal as object), background: hostile } })).length).toBeGreaterThan(0);
      expect(errorsOf(good({ terminal: { ...(good().terminal as object), selection: hostile } })).length).toBeGreaterThan(0);
    }
  });

  it("rejects values out of range for their token", () => {
    expect(errorsOf(good({ tokens: { "size-body": "9px" } }))).toEqual([`size-body: "9px" must be a length from 10px to 24px`]);
    expect(errorsOf(good({ tokens: { "size-body": "0px" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "size-body": "200px" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "row-pad-y": "-2px" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "row-pad-y": "2em" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "card-pad": "1px 2px 3px" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "active-bar-width": "9px" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "colhead-weight": "900" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "colhead-case": "small-caps" } })).length).toBe(1);
    expect(errorsOf(good({ fonts: { terminalSize: 30 } })).length).toBe(1);
    expect(errorsOf(good({ fonts: { terminalSize: 12.5 } })).length).toBe(1);
    // The bounds themselves pass.
    expect(errorsOf(good({ tokens: { "size-body": "10px", "size-title": "24px", "row-pad-y": "0px" } }))).toEqual([]);
  });

  it("rejects fonts the app does not ship", () => {
    expect(errorsOf(good({ tokens: { "font-mono": "Comic Sans MS" } }))[0]).toContain("is not one of the app's fonts");
    expect(errorsOf(good({ fonts: { ui: "Papyrus" } })).length).toBe(1);
    expect(errorsOf(good({ fonts: { terminal: "system" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "font-mono": "JetBrains Mono", "font-sans": "system" } }))).toEqual([]);
  });

  it("rejects a theme whose core text falls below the contrast floor", () => {
    const errors = errorsOf(good({ tokens: { bg: "#808080", text: "#8a8a8a" } }));
    expect(errors.some((e) => e.startsWith("text on bg: contrast"))).toBe(true);
    // Text equal to its background, the hostile case.
    expect(errorsOf(good({ tokens: { text: "#0d0e10" } })).some((e) => e.includes("text on bg"))).toBe(true);
    // A transparent core colour cannot be shown to read.
    expect(errorsOf(good({ tokens: { text: "transparent" } })).some((e) => e.includes("not a plain colour"))).toBe(true);
    // The terminal's foreground on its background too.
    const terminal = { ...(good().terminal as object), foreground: "#151a1f" };
    expect(errorsOf(good({ terminal })).some((e) => e.startsWith("terminal foreground on background"))).toBe(true);
  });

  it("reports unknown keys and tokens instead of dropping them, and needs the right version", () => {
    expect(errorsOf(good({ css: "body{}" }))).toEqual([`unknown key "css"`]);
    expect(errorsOf(good({ tokens: { "made-up": "#fff" } }))).toEqual([`unknown token "made-up"`]);
    expect(errorsOf(good({ terminal: { ...(good().terminal as object), bold: "#fff" } }))).toEqual([`terminal: unknown key "bold"`]);
    expect(errorsOf(good({ version: 2 }))).toEqual([`"version" must be 1`]);
    expect(errorsOf(good({ base: "sepia" })).length).toBe(1);
    expect(errorsOf(good({ name: "" })).length).toBe(1);
    expect(errorsOf(good({ name: "a\u0007b" })).length).toBe(1);
    expect(errorsOf(good({ icons: "emoji" })).length).toBe(1);
    expect(errorsOf(good({ density: "tiny" })).length).toBe(1);
    expect(errorsOf(good({ terminal: { ...(good().terminal as object), ansi: ANSI.slice(1) } })).length).toBe(1);
    expect(parseThemeFile("{not json").errors[0]).toMatch(/^not JSON/);
    expect(errorsOf([1, 2]).length).toBe(1);
  });

  it("allows a reference to another colour token, but not one that never resolves", () => {
    expect(errorsOf(good({ tokens: { "chip-bg": "var(--ui-accent)" } }))).toEqual([]);
    expect(errorsOf(good({ tokens: { "chip-bg": "var(--ui-size-body)" } })).length).toBe(1);
    expect(errorsOf(good({ tokens: { "chip-bg": "var(--ui-chip-bg)" } })).length).toBe(1);
    const loop = errorsOf(good({ tokens: { "chip-bg": "var(--ui-chip-ok-bg)", "chip-ok-bg": "var(--ui-chip-bg)" } }));
    expect(loop.some((e) => e.includes("does not resolve"))).toBe(true);
  });

  it("a theme file can set the chart palette, frame, band opacity and height; out-of-grammar values are refused", () => {
    const tokens = {
      "chart-1": "#ff8800",
      "chart-8": "var(--ui-accent)",
      "chart-grid": "rgba(255,255,255,0.08)",
      "chart-band-opacity": "0.25",
      "chart-height": "200px",
    };
    const parsed = validateTheme(good({ tokens }));
    expect(parsed.errors).toEqual([]);
    expect(parsed.theme!.tokens).toMatchObject(tokens);
    expect(checkToken("chart-band-opacity", "1.5").error).toBe('chart-band-opacity: "1.5" must be a number from 0 to 1');
    expect(checkToken("chart-band-opacity", "0.2;}body{x:1").error).toBeTruthy();
    expect(checkToken("chart-band-opacity", "var(--ui-accent)").error).toBeTruthy();
    expect(checkToken("chart-height", "40px").error).toBe('chart-height: "40px" must be a length from 80px to 320px');
    expect(checkToken("chart-3", "url(x)").error).toBeTruthy();
  });

  it("knows a kind for every token, and the built-ins pass their own checks", () => {
    for (const name of TOKEN_NAMES) {
      const value = name in COMFORTABLE ? COMFORTABLE[name] : DARK[name];
      expect(tokenKind(name)).toBeTruthy();
      if (tokenKind(name).t === "font") continue; // stacks, not face names
      expect(checkToken(name, value), name).toEqual({ value });
    }
    expect(contrastFailures({ ...DARK, ...COMFORTABLE })).toEqual([]);
  });
});
