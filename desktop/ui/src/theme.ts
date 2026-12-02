// The look of the app as data: named tokens, published as CSS custom
// properties on `:root`, that every stylesheet and inline style reads through
// `var(--ui-…)` instead of a literal colour or size.
//
// One module owns the token names, the two built-in themes (Dark, Light), the
// two densities (comfortable, compact), the built-in terminal palettes and
// applying them; a theme file (`theme_file.ts`) is validated into a token
// object that `applyAppearance` lays over its base. Names say what a value is FOR (text, muted text, a row's
// hover, the active-row bar), never what it looks like, so a theme can
// change the look without the names lying.
//
// Built-in Dark carries exactly the values the UI used before it read tokens:
// the snapshot test resolves every `var(--ui-…)` with Dark and compares the
// result to a recording of the literal-colour UI.
//
// What a theme can never reach: the security surfaces (the security-key
// prompt and waiting list, trust prompts, destructive confirmations, the
// Unprotected banner, the agent-boundary status lines). They draw from
// `security_palette.ts` with literal values, so no token set can hide,
// recolour or imitate them.

/** The appearance choices the Settings pane offers. */
export const THEME_CHOICES = ["dark", "light", "system"] as const;
export type ThemeChoice = (typeof THEME_CHOICES)[number];
export const DENSITIES = ["comfortable", "compact"] as const;
export type Density = (typeof DENSITIES)[number];
/** A resolved theme base: what "system" turns into. */
export type ThemeBase = "dark" | "light";

/** Anything but a known word is the default (Dark): a hand-edited or newer
 *  value must not leave the app without a theme. */
export function clampThemeChoice(v: unknown): ThemeChoice {
  return (THEME_CHOICES as readonly unknown[]).includes(v) ? (v as ThemeChoice) : "dark";
}

export function clampDensity(v: unknown): Density {
  return (DENSITIES as readonly unknown[]).includes(v) ? (v as Density) : "comfortable";
}

/**
 * Colour and type tokens: `[name, dark, light]`. A value may be another
 * token (`var(--ui-…)`) so a role that is "the same as X unless a theme says
 * otherwise" follows X.
 */
const COLOR_TOKENS: ReadonlyArray<readonly [string, string, string]> = [
  // Surfaces.
  ["bg", "#0d0e10", "#ffffff"],
  ["bg-sunken", "#0f1114", "#f6f8fa"],
  ["bg-rail", "#101216", "#f6f8fa"],
  ["bg-nav", "#0b0c0e", "#eef1f4"],
  ["bg-raised", "#121417", "#f6f8fa"],
  ["bg-control", "#16181d", "#ffffff"],
  ["bg-control-hover", "#1d2127", "#eef1f4"],
  ["bg-hover", "#171a1f", "#eef1f4"],
  ["bg-row-hover", "#14171c", "#f3f5f7"],
  ["bg-menu", "#1b1d21", "#ffffff"],
  ["bg-menu-hover", "#24272e", "#eef1f4"],
  ["bg-selected", "#1d232b", "#ddf4ff"],
  ["bg-row-selected", "#161a20", "#eaf2fc"],
  ["bg-pick-selected", "#1d2a3a", "#ddf4ff"],
  ["bg-inset", "#1c1f24", "#eef1f4"],
  ["bg-code", "#1a1d22", "#eef1f4"],
  ["bg-keycap", "#14161a", "#f6f8fa"],
  ["bg-head", "#151820", "#eef1f4"],
  ["backdrop", "rgba(0,0,0,.55)", "rgba(31,35,40,.35)"],
  ["shadow", "rgba(0,0,0,.5)", "rgba(31,35,40,.18)"],
  ["shadow-strong", "rgba(0,0,0,.6)", "rgba(31,35,40,.25)"],
  ["shadow-soft", "rgba(0,0,0,.45)", "rgba(31,35,40,.15)"],
  ["shadow-menu", "rgba(0,0,0,.35)", "rgba(31,35,40,.15)"],
  // Text.
  ["text", "#d6d8dc", "#1f2328"],
  ["text-strong", "#e6e8ec", "#1f2328"],
  ["text-heading", "#e6e8eb", "#0b0d10"],
  ["text-secondary", "#adb3bd", "#3d444d"],
  ["text-muted", "#8b949e", "#59636e"],
  ["text-muted-hover", "#9aa3ad", "#3d444d"],
  ["text-pick", "#aab1ba", "#59636e"],
  ["text-faint", "#6b7280", "#818b98"],
  ["text-nav-idle", "#5c636c", "#818b98"],
  ["text-disabled", "#565b64", "#8c959f"],
  ["text-code", "#c9d1d9", "#24292f"],
  ["text-on-accent", "#e6edf3", "#ffffff"],
  ["text-on-fill", "#0d0e10", "#ffffff"],
  ["text-tooltip-link", "#9ecbff", "#0969da"],
  ["idle", "#565b64", "#8c959f"],
  // Borders and dividers.
  ["border", "#2a2c31", "#d1d9e0"],
  ["border-control", "#262a31", "#d1d9e0"],
  ["border-subtle", "#1c1f24", "#e5e9ee"],
  ["divider", "#22252a", "#d1d9e0"],
  ["border-row", "#1a1d22", "#eef1f4"],
  ["border-chip", "#2a2e35", "#d1d9e0"],
  ["border-strong", "#353a43", "#afb8c1"],
  ["border-emphasis", "#3a3f47", "#afb8c1"],
  ["border-code", "#23272e", "#d1d9e0"],
  ["border-note", "#23262c", "#d1d9e0"],
  // Accent, focus, selection.
  ["accent", "#5ea6ff", "#0969da"],
  ["accent-border", "#2f5c8f", "#54aeff"],
  ["accent-soft-border", "#274a6b", "#b6d7f7"],
  ["primary-bg", "#244a7a", "#0969da"],
  ["primary-border", "#3b6fb0", "#0757ba"],
  ["focus-ring", "var(--ui-accent)", "var(--ui-accent)"],
  ["activity", "var(--ui-accent)", "var(--ui-accent)"],
  ["active-bar", "var(--ui-accent)", "var(--ui-accent)"],
  // Status.
  ["ok", "#3fb950", "#1a7f37"],
  ["ok-strong", "#5fd38d", "#1a7f37"],
  ["ok-border", "#1f4d2a", "#aceebb"],
  ["ok-border-alt", "#1f4a2f", "#aceebb"],
  ["ok-border-chip", "#1f5a36", "#aceebb"],
  ["ok-bg", "#12261a", "#dafbe1"],
  ["warn", "#f0b429", "#9a6700"],
  ["warn-fg", "#f0d68a", "#7d4e00"],
  ["warn-bg", "#1d1708", "#fff8c5"],
  ["warn-border", "#5c4813", "#eac54f"],
  ["warn-border-alt", "#5a4a1a", "#eac54f"],
  ["warn-hint-border", "#3a3320", "#eac54f"],
  ["warn-hint-bg", "#1f1b10", "#fff8c5"],
  ["warn-hint-bg-hover", "#2a2414", "#fff1a8"],
  ["warn-note", "#c9a35a", "#7d4e00"],
  ["starting", "#d29922", "#9a6700"],
  ["starting-border", "#5a4a17", "#eac54f"],
  ["attention", "#f0b429", "#9a6700"],
  ["notice", "#f0883e", "#bc4c00"],
  ["danger", "#f85149", "#cf222e"],
  ["danger-strong", "#ff7b72", "#a40e26"],
  ["danger-alt", "#ff6b6b", "#cf222e"],
  ["danger-fg", "#f0a0a0", "#82071e"],
  ["danger-bg", "#2a1717", "#ffebe9"],
  ["danger-bg-alt", "#2d1a1a", "#ffebe9"],
  ["danger-border", "#5c2f2f", "#ffcecb"],
  ["danger-border-alt", "#5a1f1f", "#ffcecb"],
  ["bad-fg", "#f5b3ae", "#82071e"],
  ["bad-fg-alt", "#ffb3ad", "#82071e"],
  ["bad-bg", "#1f0d0c", "#ffebe9"],
  ["bad-bg-strong", "#2a1110", "#ffebe9"],
  ["bad-border", "#5c1f1c", "#ffcecb"],
  ["info-fg", "#b8d4f5", "#0a3069"],
  ["info-bg", "#0e1724", "#ddf4ff"],
  ["info-border", "#1f3a5c", "#b6d7f7"],
  // Chips, per tone. Background is transparent today; a theme can fill it.
  ["chip-fg", "#adb3bd", "#3d444d"],
  ["chip-bg", "transparent", "transparent"],
  ["chip-border", "var(--ui-border-chip)", "var(--ui-border-chip)"],
  ["chip-ok-fg", "var(--ui-ok)", "var(--ui-ok)"],
  ["chip-ok-bg", "transparent", "transparent"],
  ["chip-ok-border", "var(--ui-ok-border)", "var(--ui-ok-border)"],
  ["chip-warn-fg", "var(--ui-warn)", "var(--ui-warn)"],
  ["chip-warn-bg", "transparent", "transparent"],
  ["chip-warn-border", "var(--ui-warn-border)", "var(--ui-warn-border)"],
  ["chip-bad-fg", "var(--ui-danger)", "var(--ui-danger)"],
  ["chip-bad-bg", "transparent", "transparent"],
  ["chip-bad-border", "var(--ui-bad-border)", "var(--ui-bad-border)"],
  ["chip-info-fg", "var(--ui-accent)", "var(--ui-accent)"],
  ["chip-info-bg", "transparent", "transparent"],
  ["chip-info-border", "var(--ui-info-border)", "var(--ui-info-border)"],
  ["chip-muted-fg", "var(--ui-text-faint)", "var(--ui-text-faint)"],
  ["chip-muted-bg", "transparent", "transparent"],
  // Table column headers.
  ["colhead-fg", "var(--ui-text-muted)", "var(--ui-text-muted)"],
  ["colhead-bg", "var(--ui-bg)", "var(--ui-bg)"],
  ["colhead-weight", "600", "600"],
  ["colhead-case", "none", "none"],
  ["colhead-size", "var(--ui-size-micro)", "var(--ui-size-micro)"],
  ["table-active-bar", "var(--ui-ok)", "var(--ui-ok)"],
  // Project badge fills: identity colours, readable on either base.
  ["badge-gray-bg", "#3a3f47", "#3a3f47"],
  ["badge-gray-fg", "#e2e5ea", "#e2e5ea"],
  ["badge-blue-bg", "#274a7a", "#274a7a"],
  ["badge-blue-fg", "#d6e7ff", "#d6e7ff"],
  ["badge-green-bg", "#22553a", "#22553a"],
  ["badge-green-fg", "#d0f2dd", "#d0f2dd"],
  ["badge-red-bg", "#6b2a2a", "#6b2a2a"],
  ["badge-red-fg", "#ffd6d6", "#ffd6d6"],
  ["badge-purple-bg", "#4a3573", "#4a3573"],
  ["badge-purple-fg", "#e4d8ff", "#e4d8ff"],
  ["badge-teal-bg", "#1f5252", "#1f5252"],
  ["badge-teal-fg", "#cdf2ef", "#cdf2ef"],
  ["badge-orange-bg", "#6b4a1f", "#6b4a1f"],
  ["badge-orange-fg", "#ffe4bd", "#ffe4bd"],
  ["badge-pink-bg", "#6b2a52", "#6b2a52"],
  ["badge-pink-fg", "#ffd6ee", "#ffd6ee"],
  // Charts. The series palette, in order, for series without a tone: each
  // tells apart from its neighbours and reads at least 3:1 against raised
  // surfaces. Then the frame: grid lines, axis text, the crosshair, and how
  // strongly bands, windows and areas are shaded.
  ["chart-1", "#5ea6ff", "#0969da"],
  ["chart-2", "#f0883e", "#bc4c00"],
  ["chart-3", "#2fbfa8", "#0f7b6c"],
  ["chart-4", "#e86fb4", "#bf3989"],
  ["chart-5", "#a78bfa", "#8250df"],
  ["chart-6", "#d6b54a", "#7d6300"],
  ["chart-7", "#7cc4e8", "#1b6f99"],
  ["chart-8", "#d98a6c", "#9a4f2b"],
  ["chart-grid", "#22262c", "#e5e9ee"],
  ["chart-axis", "var(--ui-text-muted)", "var(--ui-text-muted)"],
  ["chart-crosshair", "var(--ui-text-faint)", "var(--ui-text-faint)"],
  ["chart-band-opacity", "0.16", "0.12"],
  // Chrome drawn over the terminal grid. `term-bg` is the terminal palette's
  // background (the viewport shows it where no cell paints). The overlays
  // (debug HUD, scroll pill, link bar, hint bar, refused-link flash) have
  // their own tokens so they can match the terminal they sit on rather than
  // the UI around it: a theme whose terminal is light on a dark UI (or the
  // other way round) gets the other base's overlay set (`terminalTokens`).
  ["term-bg", "#181818", "#ffffff"],
  ["term-hud-bg", "rgba(20,21,24,.85)", "rgba(246,248,250,.92)"],
  ["term-hud-fg", "#9aa0aa", "#57606a"],
  ["term-pill-fg", "var(--ui-term-hud-fg)", "var(--ui-term-hud-fg)"],
  ["term-tip-bg", "var(--ui-bg-menu)", "var(--ui-bg-menu)"],
  ["term-tip-border", "var(--ui-border)", "var(--ui-border)"],
  ["term-tip-fg", "var(--ui-text-tooltip-link)", "var(--ui-text-tooltip-link)"],
  ["term-hint-bg", "var(--ui-bg-control)", "var(--ui-bg-control)"],
  ["term-hint-border", "var(--ui-border-note)", "var(--ui-border-note)"],
  ["term-hint-fg", "var(--ui-text-muted)", "var(--ui-text-muted)"],
  ["term-flash-bg", "var(--ui-danger-bg-alt)", "var(--ui-danger-bg-alt)"],
  ["term-flash-border", "var(--ui-danger)", "var(--ui-danger)"],
  ["term-flash-fg", "var(--ui-danger)", "var(--ui-danger)"],
  ["term-link-underline", "var(--ui-accent)", "var(--ui-accent)"],
  ["term-selection", "rgba(94,166,255,.3)", "rgba(9,105,218,.22)"],
  ["term-match", "rgba(255,191,0,.28)", "rgba(191,135,0,.3)"],
  ["term-scrollbar-hover", "rgba(255,255,255,.04)", "rgba(0,0,0,.04)"],
  ["term-thumb", "rgba(255,255,255,.22)", "rgba(0,0,0,.22)"],
  ["term-thumb-hover", "rgba(255,255,255,.35)", "rgba(0,0,0,.35)"],
  ["term-compose-bg", "#fff", "#fff"],
  ["term-cursor", "#fff", "#fff"],
  ["term-pill-bg", "#2a2c31", "#eaeef2"],
  ["term-compose-fg", "#000", "#000"],
  // Type families. Only faces the app ships or the platform's own UI and
  // monospace stacks; no font is ever enumerated from the system.
  ["font-sans", "system-ui,sans-serif", "system-ui,sans-serif"],
  ["font-mono", "ui-monospace,monospace", "ui-monospace,monospace"],
  ["header-font", "var(--ui-font-mono)", "var(--ui-font-mono)"],
];

/** Size tokens: `[name, comfortable, compact]`. Comfortable is the size the
 *  UI has always had; compact tightens rows and type within readable bounds
 *  (no text below 10px). */
const DENSITY_TOKENS: ReadonlyArray<readonly [string, string, string]> = [
  ["size-micro", "10px", "10px"],
  ["size-caption", "11px", "10px"],
  ["size-small", "12px", "11px"],
  ["size-body", "13px", "12px"],
  ["size-title", "14px", "13px"],
  ["header-size", "var(--ui-size-caption)", "var(--ui-size-caption)"],
  ["radius-sm", "4px", "3px"],
  ["radius-md", "6px", "5px"],
  ["radius-lg", "8px", "6px"],
  ["space-1", "2px", "2px"],
  ["space-2", "4px", "3px"],
  ["space-3", "8px", "6px"],
  ["space-4", "12px", "8px"],
  ["row-gap", "8px", "6px"],
  ["row-pad-y", "6px", "3px"],
  ["rail-item-pad-y", "7px", "4px"],
  ["table-row-pad-y", "7px", "4px"],
  ["table-row-pad-x", "8px", "6px"],
  ["table-head-pad-y", "6px", "4px"],
  ["table-col-gap", "12px", "8px"],
  ["list-gap", "6px", "3px"],
  ["env-row-pad-y", "5px", "3px"],
  ["row-min-height", "34px", "26px"],
  ["card-pad", "9px 11px", "6px 8px"],
  ["active-bar-width", "3px", "3px"],
  ["chart-height", "160px", "128px"],
];

export type ThemeTokens = Readonly<Record<string, string>>;

function table(rows: ReadonlyArray<readonly [string, string, string]>, col: 1 | 2): ThemeTokens {
  return Object.freeze(Object.fromEntries(rows.map((r) => [r[0], r[col]])));
}

/** The built-in themes and densities, keyed by bare token name (no `--ui-`). */
export const DARK: ThemeTokens = table(COLOR_TOKENS, 1);
export const LIGHT: ThemeTokens = table(COLOR_TOKENS, 2);
export const COMFORTABLE: ThemeTokens = table(DENSITY_TOKENS, 1);
export const COMPACT: ThemeTokens = table(DENSITY_TOKENS, 2);

/** Every token name a theme may set: colours/type, then sizes. */
export const TOKEN_NAMES: readonly string[] = Object.freeze([
  ...COLOR_TOKENS.map((r) => r[0]),
  ...DENSITY_TOKENS.map((r) => r[0]),
]);

export const builtinTheme = (base: ThemeBase): ThemeTokens => (base === "light" ? LIGHT : DARK);

// --- terminal palettes ----------------------------------------------------

/** A theme's terminal colours, every value `#rrggbb`: the 16 ANSI colours
 *  (black, red, green, yellow, blue, magenta, cyan, white, then the bright
 *  eight), foreground, background and cursor. */
export interface TerminalColors {
  ansi: string[];
  foreground: string;
  background: string;
  cursor: string;
}

/** The palette terminals have always had (term-core's default table). Dark
 *  sends no colours at all: Rust keeps that table as it is. */
export const TERMINAL_DARK: TerminalColors = Object.freeze({
  ansi: Object.freeze([
    "#181818", "#ac4242", "#90a959", "#f4bf75", "#6a9fb5", "#aa759f", "#75b5aa", "#d8d8d8",
    "#6b6b6b", "#c55555", "#aac474", "#feca88", "#82b8c8", "#c28cb8", "#93d3c3", "#f8f8f8",
  ]) as string[],
  foreground: "#d8d8d8",
  background: "#181818",
  cursor: "#d8d8d8",
});

/** Light's terminal: dark text on white. White and bright white are greys
 *  dark enough to read on the white background (they are text colours too:
 *  `ls` and prompts print in them). */
export const TERMINAL_LIGHT: TerminalColors = Object.freeze({
  ansi: Object.freeze([
    "#24292f", "#cf222e", "#116329", "#4d2d00", "#0969da", "#8250df", "#1b7c83", "#6e7781",
    "#57606a", "#a40e26", "#1a7f37", "#633c01", "#218bff", "#a475f9", "#3192aa", "#8c959f",
  ]) as string[],
  foreground: "#1f2328",
  background: "#ffffff",
  cursor: "#1f2328",
});

/** The minimum contrast every ANSI colour of a built-in palette keeps on its
 *  background (white and bright white are text colours too), and the
 *  built-in foreground's. A theme file's terminal foreground must reach the
 *  first: schemes people import are often softer than the built-ins. */
export const TERMINAL_ANSI_FLOOR = 3;
export const TERMINAL_TEXT_FLOOR = 4.5;

// --- icons ----------------------------------------------------------------

/** How the app's line icons are drawn: as they are, with heavier or lighter
 *  strokes, or with their shapes filled in. */
export const ICON_SETS = ["default", "bold", "light", "filled"] as const;
export type IconSet = (typeof ICON_SETS)[number];
export const builtinDensity = (d: Density): ThemeTokens => (d === "compact" ? COMPACT : COMFORTABLE);

/**
 * Substitute every `var(--ui-…)` in `css` with its value under `tokens`
 * (default: Dark, comfortable), following references between tokens. Used
 * by the tests that prove Dark draws what the literal colours drew; an
 * unknown token is left as written so a typo shows up as a mismatch.
 */
export function resolveTokens(css: string, tokens: ThemeTokens = { ...DARK, ...COMFORTABLE }): string {
  let out = css;
  for (let depth = 0; depth < 8; depth++) {
    const next = out.replace(/var\(--ui-([a-z0-9-]+)\)/g, (m, name: string) => tokens[name] ?? m);
    if (next === out) break;
    out = next;
  }
  return out;
}

// --- contrast -------------------------------------------------------------

/** [r, g, b] in 0..255 for `#rgb`, `#rrggbb`, `rgb()` and opaque `rgba()`;
 *  null for anything else (a transparent or token value has no contrast of
 *  its own). */
export function parseColor(value: string): [number, number, number] | null {
  const v = value.trim().toLowerCase();
  let m = /^#([0-9a-f]{3})$/.exec(v);
  if (m) return [0, 1, 2].map((i) => parseInt(m![1][i] + m![1][i], 16)) as [number, number, number];
  m = /^#([0-9a-f]{6})$/.exec(v);
  if (m) return [0, 2, 4].map((i) => parseInt(m![1].slice(i, i + 2), 16)) as [number, number, number];
  m = /^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*(?:,\s*([\d.]+)\s*)?\)$/.exec(v);
  if (m && (m[4] === undefined || Number(m[4]) >= 1)) return [Number(m[1]), Number(m[2]), Number(m[3])];
  return null;
}

function luminance([r, g, b]: [number, number, number]): number {
  const lin = (c: number): number => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

/** The WCAG contrast ratio of two opaque colours (1..21), or null when
 *  either is not a plain opaque colour. */
export function contrastRatio(a: string, b: string): number | null {
  const ca = parseColor(a);
  const cb = parseColor(b);
  if (!ca || !cb) return null;
  const [hi, lo] = [luminance(ca), luminance(cb)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/** The core text/background pairs a theme must keep readable, with the
 *  minimum ratio each needs: body text at the usual 4.5, secondary and status
 *  colours (short labels, dots) at 3. */
export const CONTRAST_PAIRS: ReadonlyArray<readonly [fg: string, bg: string, min: number]> = [
  ["text", "bg", 4.5],
  ["text", "bg-rail", 4.5],
  ["text", "bg-menu", 4.5],
  ["text", "bg-control", 4.5],
  ["text", "bg-selected", 4.5],
  ["text-strong", "bg", 4.5],
  ["text-muted", "bg", 4.5],
  ["text-muted", "bg-rail", 4.5],
  ["text-secondary", "bg", 4.5],
  ["text-faint", "bg", 3],
  ["accent", "bg", 3],
  ["ok", "bg", 3],
  ["warn", "bg", 3],
  ["danger", "bg", 3],
  ["text-on-accent", "primary-bg", 4.5],
];

/**
 * The pairs of `tokens` (resolved through references) that fall below their
 * floor, as readable lines; empty means the theme passes. A pair whose value
 * is not a plain opaque colour fails too: a core text or surface colour a
 * person cannot be shown to read is not accepted.
 */
export function contrastFailures(tokens: ThemeTokens): string[] {
  const value = (name: string): string => resolveTokens(`var(--ui-${name})`, tokens);
  const out: string[] = [];
  for (const [fg, bg, min] of CONTRAST_PAIRS) {
    const ratio = contrastRatio(value(fg), value(bg));
    if (ratio === null) out.push(`${fg} on ${bg}: not a plain colour`);
    else if (ratio < min) out.push(`${fg} on ${bg}: contrast ${ratio.toFixed(2)} is below ${min}`);
  }
  return out;
}

// --- terminal overlay chrome ------------------------------------------------

/** The tokens of the chrome drawn over the terminal grid. */
export const TERM_CHROME_TOKENS: readonly string[] = Object.freeze([
  "term-hud-bg",
  "term-hud-fg",
  "term-pill-bg",
  "term-pill-fg",
  "term-tip-bg",
  "term-tip-border",
  "term-tip-fg",
  "term-hint-bg",
  "term-hint-border",
  "term-hint-fg",
  "term-flash-bg",
  "term-flash-border",
  "term-flash-fg",
  "term-link-underline",
]);

/** The overlay text/background pairs that must stay readable over the
 *  terminal they sit on. Their text is small, so every pair needs 4.5. */
export const TERM_CHROME_PAIRS: ReadonlyArray<readonly [fg: string, bg: string, min: number]> = [
  ["term-hud-fg", "term-hud-bg", 4.5],
  ["term-pill-fg", "term-pill-bg", 4.5],
  ["term-tip-fg", "term-tip-bg", 4.5],
  ["term-hint-fg", "term-hint-bg", 4.5],
  ["term-flash-fg", "term-flash-bg", 4.5],
];

/** [r, g, b, a] for the colour forms a token may hold, else null. */
function parseRgba(value: string): [number, number, number, number] | null {
  const v = value.trim().toLowerCase();
  const m = /^#([0-9a-f]{6})([0-9a-f]{2})$/.exec(v);
  if (m) {
    const n = (s: string): number => parseInt(s, 16);
    return [n(m[1].slice(0, 2)), n(m[1].slice(2, 4)), n(m[1].slice(4, 6)), n(m[2]) / 255];
  }
  const a = /^rgba\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*([\d.]+)\s*\)$/.exec(v);
  if (a) return [Number(a[1]), Number(a[2]), Number(a[3]), Number(a[4])];
  const opaque = parseColor(v);
  return opaque ? [...opaque, 1] : null;
}

/** `top` painted over the opaque `under`, as `#rrggbb`; null when either is
 *  not a colour. A translucent overlay is read against what shows through. */
export function compositeOver(top: string, under: string): string | null {
  const t = parseRgba(top);
  const u = parseColor(under);
  if (!t || !u) return null;
  const hex = (i: number): string =>
    Math.round(t[i] * t[3] + u[i] * (1 - t[3]))
      .toString(16)
      .padStart(2, "0");
  return `#${hex(0)}${hex(1)}${hex(2)}`;
}

/** The overlay pairs of `tokens` below their floor, each background laid
 *  over the terminal background first; empty means every overlay reads. */
export function termChromeFailures(tokens: ThemeTokens): string[] {
  const value = (name: string): string => resolveTokens(`var(--ui-${name})`, tokens);
  const out: string[] = [];
  const under = value("term-bg");
  for (const [fg, bg, min] of TERM_CHROME_PAIRS) {
    const back = compositeOver(value(bg), under);
    const ratio = back === null ? null : contrastRatio(value(fg), back);
    if (ratio === null) out.push(`${fg} on ${bg}: not a plain colour`);
    else if (ratio < min) out.push(`${fg} on ${bg}: contrast ${ratio.toFixed(2)} is below ${min}`);
  }
  return out;
}

/** Whether a `#rrggbb` background reads as dark or light. */
export function colorBase(background: string): ThemeBase {
  const c = parseColor(background);
  if (!c) return "dark";
  return 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2] < 128 ? "dark" : "light";
}

/** The overlay chrome of a built-in base as plain values (references
 *  resolved), for laying over a theme whose terminal is the other base. */
export function termChromeFor(base: ThemeBase): Record<string, string> {
  const all = { ...builtinTheme(base), ...COMFORTABLE };
  return Object.fromEntries(TERM_CHROME_TOKENS.map((k) => [k, resolveTokens(`var(--ui-${k})`, all)]));
}

// --- applying -------------------------------------------------------------

/**
 * Rules that apply tokens to properties the UI never set before (a chip's
 * fill, a column header's case). Under the built-ins they resolve to what the
 * element already had (transparent, `none`), so Dark draws as before; a theme
 * gets a handle on them without editing any module's stylesheet.
 */
const THEME_HOOKS_CSS = `
.chappa-sv-chip{background:var(--ui-chip-bg);}
.chappa-sv-chip[data-tone="ok"]{background:var(--ui-chip-ok-bg);}
.chappa-sv-chip[data-tone="warn"]{background:var(--ui-chip-warn-bg);}
.chappa-sv-chip[data-tone="bad"]{background:var(--ui-chip-bad-bg);}
.chappa-sv-chip[data-tone="info"]{background:var(--ui-chip-info-bg);}
.chappa-sv-chip[data-tone="muted"]{background:var(--ui-chip-muted-bg);}
.chappa-dt-cols,.chappa-env-cols{text-transform:var(--ui-colhead-case);}
:root[data-icons="bold"] svg[aria-hidden="true"] :is(path,rect,circle){stroke-width:2.25px;}
:root[data-icons="light"] svg[aria-hidden="true"] :is(path,rect,circle){stroke-width:1px;}
:root[data-icons="filled"] svg[aria-hidden="true"] :is(path,rect,circle){fill:currentColor;fill-opacity:.35;}
`;

/** The `:root` block for a token set (each name becomes `--ui-<name>`). */
export function tokenCss(tokens: ThemeTokens): string {
  return `:root{${Object.entries(tokens)
    .map(([k, v]) => `--ui-${k}:${v};`)
    .join("")}}`;
}

/** What "Follow system" resolves to right now. */
export function systemBase(win: Pick<Window, "matchMedia"> | undefined = typeof window === "undefined" ? undefined : window): ThemeBase {
  try {
    return win?.matchMedia?.("(prefers-color-scheme: light)").matches ? "light" : "dark";
  } catch {
    return "dark";
  }
}

export function resolveBase(choice: ThemeChoice, win?: Pick<Window, "matchMedia">): ThemeBase {
  return choice === "system" ? systemBase(win) : choice;
}

/**
 * Publish a token set on `:root`: one `<style data-theme-tokens>` holding the
 * tokens and the hook rules, plus `data-theme` / `data-density` on the root
 * element and the matching `color-scheme` (native scrollbars and form
 * controls follow it). `tokens` overrides the base theme's values, which is
 * how a theme that names only some tokens inherits the rest. `icons` picks
 * the icon drawing (`data-icons` on the root; the hook rules apply it).
 */
export function applyAppearance(
  base: ThemeBase,
  density: Density,
  tokens: Partial<Record<string, string>> = {},
  doc: Document | undefined = typeof document === "undefined" ? undefined : document,
  icons: IconSet = "default",
): void {
  if (!doc) return;
  const merged: Record<string, string> = { ...builtinTheme(base), ...builtinDensity(density) };
  for (const [k, v] of Object.entries(tokens)) if (v !== undefined && k in merged) merged[k] = v;
  let el = doc.head.querySelector<HTMLStyleElement>("style[data-theme-tokens]");
  if (!el) {
    el = doc.createElement("style");
    el.setAttribute("data-theme-tokens", "");
    // First in <head>: every module's stylesheet comes after and reads it.
    doc.head.prepend(el);
  }
  el.textContent = tokenCss(merged) + THEME_HOOKS_CSS;
  const root = doc.documentElement;
  root.dataset.theme = base;
  root.dataset.density = density;
  if (icons === "default") delete root.dataset.icons;
  else root.dataset.icons = icons;
  root.style.colorScheme = base;
}
