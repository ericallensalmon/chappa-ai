// Colour-scheme import: a Windows Terminal scheme (JSON) or an iTerm2
// `.itermcolors` file (a property list) becomes a theme file.
//
// The input is read as data only: JSON.parse, or the XML parser on a plist
// (no script, no stylesheet, no external entity is ever loaded or run). Only
// colour values are taken from it, each checked to be a colour; the result
// is validated like any theme file before it is saved.

import { contrastFailures, contrastRatio, parseColor, builtinTheme, COMFORTABLE, type ThemeBase } from "./theme";
import { THEME_FORMAT_VERSION, THEME_NAME_MAX, hex6, parseThemeFile } from "./theme_file";

/** A scheme read from a file: its name and terminal colours. */
export interface ImportedScheme {
  name: string;
  ansi: string[];
  foreground: string;
  background: string;
  cursor: string;
  selection?: string;
}

/** Windows Terminal's names for the 16 colours, in ANSI order. */
const WT_KEYS = [
  "black", "red", "green", "yellow", "blue", "purple", "cyan", "white",
  "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightPurple", "brightCyan", "brightWhite",
];

function wtScheme(obj: Record<string, unknown>, fallbackName: string): ImportedScheme {
  const ansi = WT_KEYS.map((k) => {
    const c = hex6(obj[k]);
    if (!c) throw new Error(`"${k}" is missing or not #rrggbb`);
    return c;
  });
  const foreground = hex6(obj.foreground);
  const background = hex6(obj.background);
  if (!foreground || !background) throw new Error(`"foreground" and "background" must be #rrggbb`);
  const scheme: ImportedScheme = {
    name: typeof obj.name === "string" && obj.name.trim() ? obj.name.trim() : fallbackName,
    ansi,
    foreground,
    background,
    cursor: hex6(obj.cursorColor) ?? foreground,
  };
  const sel = hex6(obj.selectionBackground);
  if (sel) scheme.selection = translucent(sel);
  return scheme;
}

/** Windows Terminal: one scheme object, or a settings file's `schemes`. */
export function readWindowsTerminal(text: string, fallbackName: string): ImportedScheme[] {
  const raw: unknown = JSON.parse(text);
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) throw new Error("not a scheme object");
  const obj = raw as Record<string, unknown>;
  if (Array.isArray(obj.schemes)) {
    return obj.schemes
      .filter((s): s is Record<string, unknown> => typeof s === "object" && s !== null && !Array.isArray(s))
      .map((s) => wtScheme(s, fallbackName));
  }
  return [wtScheme(obj, fallbackName)];
}

/** iTerm2's colour dictionary → `#rrggbb` (components are 0..1 reals). */
function plistColour(dict: Element | undefined): string | null {
  if (!dict) return null;
  const parts: Record<string, number> = {};
  const kids = [...dict.children];
  for (let i = 0; i + 1 < kids.length; i++) {
    if (kids[i].tagName !== "key") continue;
    const v = kids[i + 1];
    if (v.tagName === "real" || v.tagName === "integer") parts[kids[i].textContent ?? ""] = Number(v.textContent);
  }
  const ch = (k: string): number | null => {
    const n = parts[`${k} Component`];
    return Number.isFinite(n) && n >= 0 && n <= 1 ? Math.round(n * 255) : null;
  };
  const [r, g, b] = [ch("Red"), ch("Green"), ch("Blue")];
  if (r === null || g === null || b === null) return null;
  return `#${[r, g, b].map((n) => n.toString(16).padStart(2, "0")).join("")}`;
}

/** iTerm2 `.itermcolors`. */
export function readItermColors(text: string, name: string): ImportedScheme {
  if (/<!DOCTYPE[^>]*\[/i.test(text) || /<!ENTITY/i.test(text)) throw new Error("the file declares entities");
  const doc = new DOMParser().parseFromString(text, "application/xml");
  if (doc.getElementsByTagName("parsererror").length) throw new Error("not a property list");
  const top = doc.querySelector("plist > dict");
  if (!top) throw new Error("not a property list");
  const entries = new Map<string, Element>();
  const kids = [...top.children];
  for (let i = 0; i + 1 < kids.length; i++) {
    if (kids[i].tagName === "key" && kids[i + 1].tagName === "dict") entries.set(kids[i].textContent ?? "", kids[i + 1]);
  }
  const need = (key: string): string => {
    const c = plistColour(entries.get(key));
    if (!c) throw new Error(`"${key}" is missing or not a colour`);
    return c;
  };
  const ansi = Array.from({ length: 16 }, (_, i) => need(`Ansi ${i} Color`));
  const foreground = need("Foreground Color");
  const scheme: ImportedScheme = {
    name,
    ansi,
    foreground,
    background: need("Background Color"),
    cursor: plistColour(entries.get("Cursor Color")) ?? foreground,
  };
  const sel = plistColour(entries.get("Selection Color"));
  if (sel) scheme.selection = translucent(sel);
  return scheme;
}

/** An opaque selection colour as a translucent overlay (the selection is
 *  drawn over the text). */
function translucent(hex: string): string {
  const [r, g, b] = parseColor(hex)!;
  return `rgba(${r},${g},${b},0.35)`;
}

function mix(a: string, b: string, t: number): string {
  const [ca, cb] = [parseColor(a)!, parseColor(b)!];
  return `#${ca.map((v, i) => Math.round(v + (cb[i] - v) * t).toString(16).padStart(2, "0")).join("")}`;
}

/** Base tokens that follow from a scheme: surfaces from its background,
 *  text from its foreground, the accent from its blue. Kept only if the
 *  whole set passes the contrast floor; otherwise the theme carries the
 *  terminal colours alone over its base. */
export function derivedTokens(s: ImportedScheme, base: ThemeBase): Record<string, string> {
  const accent = [s.ansi[12], s.ansi[4], s.ansi[14], s.ansi[6]].find((c) => (contrastRatio(c, s.background) ?? 0) >= 3);
  const tokens: Record<string, string> = {
    bg: s.background,
    "bg-sunken": mix(s.background, s.foreground, 0.02),
    "bg-rail": mix(s.background, s.foreground, 0.03),
    "bg-nav": mix(s.background, base === "dark" ? "#000000" : "#ffffff", 0.2), // theme-exempt: mixing endpoints, not a drawn colour
    "bg-raised": mix(s.background, s.foreground, 0.05),
    "bg-control": mix(s.background, s.foreground, 0.07),
    "bg-menu": mix(s.background, s.foreground, 0.08),
    "bg-selected": mix(s.background, s.foreground, 0.12),
    text: s.foreground,
    "text-strong": s.foreground,
  };
  if (accent) tokens.accent = accent;
  const merged = { ...builtinTheme(base), ...COMFORTABLE, ...tokens };
  return contrastFailures(merged).length ? {} : tokens;
}

/** The theme file (text) for an imported scheme. */
export function schemeToTheme(s: ImportedScheme): string {
  const [r, g, b] = parseColor(s.background)!;
  const base: ThemeBase = 0.299 * r + 0.587 * g + 0.114 * b < 128 ? "dark" : "light";
  const theme = {
    version: THEME_FORMAT_VERSION,
    name: s.name.slice(0, THEME_NAME_MAX),
    base,
    tokens: derivedTokens(s, base),
    terminal: {
      foreground: s.foreground,
      background: s.background,
      cursor: s.cursor,
      ...(s.selection ? { selection: s.selection } : {}),
      ansi: s.ansi,
    },
  };
  return JSON.stringify(theme, null, 2) + "\n";
}

/** The file name without its extension, as a theme name. */
function stem(fileName: string): string {
  return fileName.replace(/\.[^.]*$/, "").trim() || "Imported";
}

/**
 * Convert a picked scheme file into theme files (text), each validated. A
 * Windows Terminal settings file can hold several schemes.
 */
export function importScheme(fileName: string, text: string): { themes: { name: string; text: string }[]; errors: string[] } {
  const errors: string[] = [];
  let schemes: ImportedScheme[] = [];
  try {
    schemes = /\.itermcolors$/i.test(fileName) ? [readItermColors(text, stem(fileName))] : readWindowsTerminal(text, stem(fileName));
  } catch (e) {
    return { themes: [], errors: [`${fileName}: ${(e as Error).message}`] };
  }
  const themes: { name: string; text: string }[] = [];
  for (const s of schemes) {
    const out = schemeToTheme(s);
    const parsed = parseThemeFile(out);
    if (parsed.theme) themes.push({ name: parsed.theme.name, text: out });
    else errors.push(`${s.name}: ${parsed.errors.join("; ")}`);
  }
  if (!themes.length && !errors.length) errors.push(`${fileName}: no colour scheme in it`);
  return { themes, errors };
}
