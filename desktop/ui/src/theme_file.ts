// Theme files: a look as data, validated before anything of it is applied.
//
// A theme file is JSON, format version 1:
//
//   {
//     "version": 1,
//     "name": "Harbour",                       // 1..64 characters
//     "base": "dark" | "light",                // tokens not named inherit from it
//     "tokens": { "<token>": "<value>", … },   // optional; names from theme.ts
//     "terminal": {                            // optional
//       "foreground": "#rrggbb", "background": "#rrggbb",
//       "cursor": "#rrggbb",                   // optional, default foreground
//       "selection": "<colour>",               // optional, may be translucent
//       "ansi": [16 × "#rrggbb"]               // black … white, then bright
//     },
//     "density": "comfortable" | "compact",    // optional
//     "fonts": {                               // optional
//       "ui": "system" | "Geist Mono" | "JetBrains Mono",
//       "terminal": "Geist Mono" | "JetBrains Mono",
//       "terminalSize": 10..18
//     },
//     "icons": "default" | "bold" | "light" | "filled"   // optional
//   }
//
// Every token value has a type and a grammar: colours (`#rgb`, `#rrggbb`,
// `#rrggbbaa`, `rgb()`/`rgba()` with numbers in range, `transparent`, or
// `var(--ui-<colour token>)`), lengths in px within the token's bounds, a
// font weight, a letter case, an opacity from 0 to 1, a font from the
// bundled list. Nothing else is accepted: no raw CSS, selectors, `url()`,
// `@import`, scripts or markup can get through a grammar that only admits
// those shapes. Unknown keys and
// unknown tokens are errors, not silently dropped, so a typo is reported.
//
// A theme whose core text/background pairs fall below the contrast floor is
// rejected as a whole; the app then stays on Dark and shows why.

import { BUNDLED_FONTS, FONT_SIZE_MAX, FONT_SIZE_MIN } from "./settings";
import {
  COMFORTABLE,
  DENSITIES,
  ICON_SETS,
  TOKEN_NAMES,
  TERMINAL_ANSI_FLOOR,
  TERM_CHROME_PAIRS,
  builtinTheme,
  colorBase,
  termChromeFailures,
  termChromeFor,
  contrastFailures,
  contrastRatio,
  resolveTokens,
  type Density,
  type IconSet,
  type TerminalColors,
  type ThemeBase,
} from "./theme";

/** The format version this app reads and writes. */
export const THEME_FORMAT_VERSION = 1;
export const THEME_NAME_MAX = 64;

/** What the UI font of a theme may be. */
export const UI_FONTS = ["system", ...BUNDLED_FONTS] as const;
export type UiFont = (typeof UI_FONTS)[number];

/** A validated theme. */
export interface ThemeDef {
  name: string;
  base: ThemeBase;
  /** CSS-ready token values (fonts already turned into stacks). */
  tokens: Record<string, string>;
  terminal: (TerminalColors & { selection?: string }) | null;
  density?: Density;
  fonts?: { ui?: UiFont; terminal?: string; terminalSize?: number };
  icons: IconSet;
}

export interface ThemeParse {
  theme: ThemeDef | null;
  errors: string[];
}

type Kind =
  | { t: "colour" }
  | { t: "length"; min: number; max: number }
  | { t: "pad"; min: number; max: number }
  | { t: "weight" }
  | { t: "case" }
  | { t: "font" }
  | { t: "opacity" };

/** The kind (and bounds) of each token, by its role. */
export function tokenKind(name: string): Kind {
  if (name in COMFORTABLE) {
    if (name.startsWith("size-") || name === "header-size") return { t: "length", min: 10, max: 24 };
    if (name === "card-pad") return { t: "pad", min: 0, max: 32 };
    if (name === "active-bar-width") return { t: "length", min: 0, max: 8 };
    if (name === "row-min-height") return { t: "length", min: 16, max: 64 };
    if (name === "chart-height") return { t: "length", min: 80, max: 320 };
    if (name.startsWith("radius-")) return { t: "length", min: 0, max: 16 };
    return { t: "length", min: 0, max: 32 };
  }
  if (name === "colhead-weight") return { t: "weight" };
  if (name === "colhead-case") return { t: "case" };
  if (name === "colhead-size") return { t: "length", min: 10, max: 24 };
  if (name === "font-sans" || name === "font-mono" || name === "header-font") return { t: "font" };
  if (name.endsWith("-opacity")) return { t: "opacity" };
  return { t: "colour" };
}

const BYTE = "(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)";
const ALPHA = "(0|1|0?\\.\\d{1,3}|1\\.0{1,3})";
const COLOUR_RE = new RegExp(
  "^(#[0-9a-f]{3}|#[0-9a-f]{6}|#[0-9a-f]{8}|transparent|" +
    `rgb\\(\\s*${BYTE}\\s*,\\s*${BYTE}\\s*,\\s*${BYTE}\\s*\\)|` +
    `rgba\\(\\s*${BYTE}\\s*,\\s*${BYTE}\\s*,\\s*${BYTE}\\s*,\\s*${ALPHA}\\s*\\))$`,
);
const OPACITY_RE = new RegExp(`^${ALPHA}$`);
const REF_RE = /^var\(--ui-([a-z0-9-]+)\)$/;
const PX_RE = /^(\d{1,3})(\.\d)?px$/;
const HEX6_RE = /^#([0-9a-f]{3}|[0-9a-f]{6})$/;

/** The CSS stack for a font a theme names. */
export function fontStack(font: string): string | null {
  if (font === "system") return "system-ui,sans-serif";
  if (font === "monospace") return "ui-monospace,monospace";
  if ((BUNDLED_FONTS as readonly string[]).includes(font)) return `"${font}",ui-monospace,monospace`;
  return null;
}

function px(value: string, min: number, max: number): boolean {
  const m = PX_RE.exec(value);
  if (!m) return false;
  const n = Number(m[1] + (m[2] ?? ""));
  return n >= min && n <= max;
}

/** One token value checked against its kind: the CSS value, or why not. */
export function checkToken(name: string, raw: unknown): { value?: string; error?: string } {
  if (!TOKEN_NAMES.includes(name)) return { error: `unknown token "${name}"` };
  if (typeof raw !== "string") return { error: `${name}: must be a string` };
  const value = raw.trim().toLowerCase();
  const kind = tokenKind(name);
  // Another token of the same kind ("the same as the accent").
  const ref = REF_RE.exec(value);
  if (ref) {
    return ref[1] !== name && TOKEN_NAMES.includes(ref[1]) && tokenKind(ref[1]).t === kind.t
      ? { value }
      : { error: `${name}: "${raw}" is not a token of the same kind` };
  }
  switch (kind.t) {
    case "colour":
      return COLOUR_RE.test(value) ? { value } : { error: `${name}: "${raw}" is not a colour` };
    case "length":
      return px(value, kind.min, kind.max)
        ? { value }
        : { error: `${name}: "${raw}" must be a length from ${kind.min}px to ${kind.max}px` };
    case "pad": {
      const parts = value.split(/\s+/);
      return parts.length >= 1 && parts.length <= 2 && parts.every((p) => px(p, kind.min, kind.max))
        ? { value: parts.join(" ") }
        : { error: `${name}: "${raw}" must be one or two lengths from ${kind.min}px to ${kind.max}px` };
    }
    case "weight":
      return ["400", "500", "600", "700"].includes(value)
        ? { value }
        : { error: `${name}: "${raw}" must be 400, 500, 600 or 700` };
    case "case":
      return ["none", "uppercase", "lowercase", "capitalize"].includes(value)
        ? { value }
        : { error: `${name}: "${raw}" must be none, uppercase, lowercase or capitalize` };
    case "opacity":
      return OPACITY_RE.test(value) ? { value } : { error: `${name}: "${raw}" must be a number from 0 to 1` };
    case "font": {
      const stack = fontStack(raw.trim());
      return stack
        ? { value: stack }
        : { error: `${name}: "${raw}" is not one of the app's fonts (${["system", "monospace", ...BUNDLED_FONTS].join(", ")})` };
    }
  }
}

/** `#rgb` / `#rrggbb` → `#rrggbb` lower case, else null. */
export function hex6(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const v = raw.trim().toLowerCase();
  const m = HEX6_RE.exec(v);
  if (!m) return null;
  return m[1].length === 3 ? `#${[...m[1]].map((c) => c + c).join("")}` : v;
}

const TOP_KEYS = ["version", "name", "base", "tokens", "terminal", "density", "fonts", "icons"];
const TERMINAL_KEYS = ["foreground", "background", "cursor", "selection", "ansi"];
const FONT_KEYS = ["ui", "terminal", "terminalSize"];

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** Validate a theme file's text. Any error = no theme. */
export function parseThemeFile(text: string): ThemeParse {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch (e) {
    return { theme: null, errors: [`not JSON: ${(e as Error).message}`] };
  }
  return validateTheme(raw);
}

export function validateTheme(raw: unknown): ThemeParse {
  const errors: string[] = [];
  const fail = (): ThemeParse => ({ theme: null, errors });
  if (!isObject(raw)) {
    errors.push("a theme file is a JSON object");
    return fail();
  }
  for (const k of Object.keys(raw)) if (!TOP_KEYS.includes(k)) errors.push(`unknown key "${k}"`);
  if (raw.version !== THEME_FORMAT_VERSION) errors.push(`"version" must be ${THEME_FORMAT_VERSION}`);
  const name = typeof raw.name === "string" ? raw.name.trim() : "";
  const control = [...name].some((c) => c.charCodeAt(0) < 0x20 || c.charCodeAt(0) === 0x7f);
  if (!name || name.length > THEME_NAME_MAX || control) {
    errors.push(`"name" must be 1 to ${THEME_NAME_MAX} printable characters`);
  }
  const base = raw.base;
  if (base !== "dark" && base !== "light") errors.push(`"base" must be "dark" or "light"`);

  const tokens: Record<string, string> = {};
  if (raw.tokens !== undefined) {
    if (!isObject(raw.tokens)) errors.push(`"tokens" must be an object`);
    else {
      for (const [k, v] of Object.entries(raw.tokens)) {
        const r = checkToken(k, v);
        if (r.error) errors.push(r.error);
        else tokens[k] = r.value!;
      }
    }
  }

  let terminal: ThemeDef["terminal"] = null;
  if (raw.terminal !== undefined) {
    const t = raw.terminal;
    if (!isObject(t)) errors.push(`"terminal" must be an object`);
    else {
      for (const k of Object.keys(t)) if (!TERMINAL_KEYS.includes(k)) errors.push(`terminal: unknown key "${k}"`);
      const fg = hex6(t.foreground);
      const bg = hex6(t.background);
      const cursor = t.cursor === undefined ? fg : hex6(t.cursor);
      if (!fg) errors.push(`terminal.foreground must be #rrggbb`);
      if (!bg) errors.push(`terminal.background must be #rrggbb`);
      if (!cursor) errors.push(`terminal.cursor must be #rrggbb`);
      const ansi = Array.isArray(t.ansi) ? t.ansi.map(hex6) : null;
      if (!ansi || ansi.length !== 16 || ansi.some((c) => c === null)) {
        errors.push(`terminal.ansi must be 16 #rrggbb colours`);
      }
      let selection: string | undefined;
      if (t.selection !== undefined) {
        const s = typeof t.selection === "string" ? t.selection.trim().toLowerCase() : "";
        if (COLOUR_RE.test(s) && s !== "transparent") selection = s;
        else errors.push(`terminal.selection: "${String(t.selection)}" is not a colour`);
      }
      if (fg && bg) {
        const ratio = contrastRatio(fg, bg)!;
        if (ratio < TERMINAL_ANSI_FLOOR) {
          errors.push(`terminal foreground on background: contrast ${ratio.toFixed(2)} is below ${TERMINAL_ANSI_FLOOR}`);
        }
      }
      if (fg && bg && cursor && ansi && ansi.length === 16 && !ansi.includes(null)) {
        terminal = { ansi: ansi as string[], foreground: fg, background: bg, cursor };
        if (selection) terminal.selection = selection;
      }
    }
  }

  let density: Density | undefined;
  if (raw.density !== undefined) {
    if ((DENSITIES as readonly unknown[]).includes(raw.density)) density = raw.density as Density;
    else errors.push(`"density" must be ${DENSITIES.join(" or ")}`);
  }

  let fonts: ThemeDef["fonts"];
  if (raw.fonts !== undefined) {
    const f = raw.fonts;
    if (!isObject(f)) errors.push(`"fonts" must be an object`);
    else {
      fonts = {};
      for (const k of Object.keys(f)) if (!FONT_KEYS.includes(k)) errors.push(`fonts: unknown key "${k}"`);
      if (f.ui !== undefined) {
        if ((UI_FONTS as readonly unknown[]).includes(f.ui)) fonts.ui = f.ui as UiFont;
        else errors.push(`fonts.ui must be one of ${UI_FONTS.join(", ")}`);
      }
      if (f.terminal !== undefined) {
        if ((BUNDLED_FONTS as readonly unknown[]).includes(f.terminal)) fonts.terminal = f.terminal as string;
        else errors.push(`fonts.terminal must be one of ${BUNDLED_FONTS.join(", ")}`);
      }
      if (f.terminalSize !== undefined) {
        const n = f.terminalSize;
        if (typeof n === "number" && Number.isInteger(n) && n >= FONT_SIZE_MIN && n <= FONT_SIZE_MAX) fonts.terminalSize = n;
        else errors.push(`fonts.terminalSize must be a whole number from ${FONT_SIZE_MIN} to ${FONT_SIZE_MAX}`);
      }
    }
  }

  let icons: IconSet = "default";
  if (raw.icons !== undefined) {
    if ((ICON_SETS as readonly unknown[]).includes(raw.icons)) icons = raw.icons as IconSet;
    else errors.push(`"icons" must be one of ${ICON_SETS.join(", ")}`);
  }

  if (errors.length) return fail();
  const themeBase = base as ThemeBase;
  if (fonts?.ui) tokens["font-sans"] = fontStack(fonts.ui)!;
  // Everything the theme set must resolve to a plain value over its base
  // (a reference chain that never ends would leave a property unset).
  const merged = { ...builtinTheme(themeBase), ...COMFORTABLE, ...tokens };
  for (const k of Object.keys(tokens)) {
    if (resolveTokens(`var(--ui-${k})`, merged).includes("var(")) errors.push(`${k}: its reference does not resolve`);
  }
  errors.push(...contrastFailures(merged));
  // Overlay chrome the theme colours itself must stay readable over its
  // terminal; pairs it leaves alone come from a built-in set that does.
  const withTerminal = { ...builtinTheme(themeBase), ...COMFORTABLE, ...terminalTokens({ base: themeBase, terminal }), ...tokens };
  const own = new Set(Object.keys(tokens));
  const chromeFails = new Set(
    TERM_CHROME_PAIRS.filter(([fg, bg]) => own.has(fg) || own.has(bg)).map(([fg, bg]) => `${fg} on ${bg}:`),
  );
  errors.push(...termChromeFailures(withTerminal).filter((line) => [...chromeFails].some((p) => line.startsWith(p))));
  if (errors.length) return fail();
  return {
    theme: { name, base: themeBase, tokens, terminal, density, fonts, icons },
    errors: [],
  };
}

/** The tokens that follow from a theme's terminal colours, unless the theme
 *  sets them itself: the viewport background, the selection, and, when the
 *  terminal is light on a dark theme or dark on a light one, the other
 *  base's overlay chrome, so the HUD and the pills still suit the terminal
 *  they are drawn over. */
export function terminalTokens(theme: Pick<ThemeDef, "base" | "terminal">): Record<string, string> {
  if (!theme.terminal) return {};
  const termBase = colorBase(theme.terminal.background);
  const out: Record<string, string> = termBase === theme.base ? {} : termChromeFor(termBase);
  out["term-bg"] = theme.terminal.background;
  if (theme.terminal.selection) out["term-selection"] = theme.terminal.selection;
  return out;
}
