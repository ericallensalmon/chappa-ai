// A project's badge: two or three letters on a coloured square, the mark
// that says "this project" wherever a row is not already under its own
// heading (the workspace AGENTS list, the ACTIVE list, the collapsed
// summaries, the switcher, the project header). Both halves are derived from
// the name unless the project stores an override, so every project has a
// badge from the moment it is added and the user only edits the ones that
// came out wrong.

/** The palette a project colour is chosen from. Keys are what the store
 *  persists (the Rust side validates against the same list); the fills are
 *  muted so a badge sits in the rail without shouting. The values are theme
 *  tokens, so a theme can retune a fill without changing what is stored. */
export const PROJECT_COLORS = [
  { key: "gray", label: "Gray", bg: "var(--ui-badge-gray-bg)", fg: "var(--ui-badge-gray-fg)" },
  { key: "blue", label: "Blue", bg: "var(--ui-badge-blue-bg)", fg: "var(--ui-badge-blue-fg)" },
  { key: "green", label: "Green", bg: "var(--ui-badge-green-bg)", fg: "var(--ui-badge-green-fg)" },
  { key: "red", label: "Red", bg: "var(--ui-badge-red-bg)", fg: "var(--ui-badge-red-fg)" },
  { key: "purple", label: "Purple", bg: "var(--ui-badge-purple-bg)", fg: "var(--ui-badge-purple-fg)" },
  { key: "teal", label: "Teal", bg: "var(--ui-badge-teal-bg)", fg: "var(--ui-badge-teal-fg)" },
  { key: "orange", label: "Orange", bg: "var(--ui-badge-orange-bg)", fg: "var(--ui-badge-orange-fg)" },
  { key: "pink", label: "Pink", bg: "var(--ui-badge-pink-bg)", fg: "var(--ui-badge-pink-fg)" },
] as const;

export type ProjectColor = (typeof PROJECT_COLORS)[number]["key"];
export type PaletteEntry = (typeof PROJECT_COLORS)[number];

/** What a badge is built from: the name, plus the stored overrides when the
 *  project has them. */
export interface ProjectIdentitySource {
  name: string;
  initials?: string | null;
  color?: string | null;
}

export function isProjectColor(value: unknown): value is ProjectColor {
  return PROJECT_COLORS.some((c) => c.key === value);
}

export function paletteEntry(color: ProjectColor): PaletteEntry {
  return PROJECT_COLORS.find((c) => c.key === color) ?? PROJECT_COLORS[0];
}

/** The most characters typed initials may hold (the store refuses more). */
export const MAX_INITIALS = 5;

/** Initials from a name: the first letter of each of the first three words
 *  ("lab cluster" → LC, "chappa-ai" → CA, "Demo Project 2" → DP2), or the
 *  first two characters of a one-word name ("twofivesix" → TW). Uppercased.
 *  A name that starts with a work-item key badges the key instead
 *  ({@link keyInitials}). */
export function deriveInitials(name: string): string {
  const key = keyInitials(name);
  if (key !== null) return key;
  const words = name.split(/[^\p{L}\p{N}]+/u).filter((w) => w.length > 0);
  if (words.length >= 2) return words.slice(0, 3).map((w) => w[0]).join("").toUpperCase();
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return "?";
}

/** A name that starts with a work-item style key — letters, an optional
 *  `-` or `_`, digits, then the end or a non-letter ("vtc-12345",
 *  "ca123 checkout") — badges as much of the key as fits in
 *  {@link MAX_INITIALS}: the whole key (CA123), else its first letter and
 *  number (V1234), else the number (12345), else the number's last digits.
 *  `null` for any other name. */
export function keyInitials(name: string): string | null {
  const m = /^\s*(\p{L}+)[-_]?(\p{N}+)(?!\p{L})/u.exec(name);
  if (!m) return null;
  const letters = m[1].toUpperCase();
  const digits = m[2];
  const fits = (s: string): boolean => [...s].length <= MAX_INITIALS;
  if (fits(letters + digits)) return letters + digits;
  const first = [...letters][0];
  if (fits(first + digits)) return first + digits;
  if (fits(digits)) return digits;
  return digits.slice(-MAX_INITIALS);
}

/** A stable colour for a name: a small string hash into the palette, so the
 *  same project gets the same colour on every machine and every launch. */
export function deriveColor(name: string): ProjectColor {
  let hash = 5381;
  for (let i = 0; i < name.length; i++) hash = ((hash << 5) + hash + name.charCodeAt(i)) | 0;
  // Skip gray for derived colours: it is the "no colour" look, reserved for
  // an explicit pick.
  const colored = PROJECT_COLORS.slice(1);
  return colored[Math.abs(hash) % colored.length].key;
}

/** The badge as it should paint: overrides first, derived otherwise. */
export function resolveIdentity(src: ProjectIdentitySource): { initials: string; color: PaletteEntry } {
  const initials = src.initials?.trim() ? src.initials.trim() : deriveInitials(src.name);
  const color = isProjectColor(src.color) ? src.color : deriveColor(src.name);
  return { initials, color: paletteEntry(color) };
}

const BADGE_CSS =
  "display:inline-flex;align-items:center;justify-content:center;flex:none;min-width:22px;height:18px;" +
  "padding:0 4px;box-sizing:border-box;border-radius:var(--ui-radius-sm);font:600 var(--ui-size-micro) var(--ui-font-sans);" +
  "letter-spacing:.04em;line-height:1;white-space:nowrap;";

/** The badge bar's larger cut of the same badge. */
const BAR_BADGE_CSS = "min-width:32px;height:32px;padding:0 6px;border-radius:var(--ui-radius-lg);font-size:var(--ui-size-small);";

/** Build a badge element. The colours are inline so the badge paints the
 *  same wherever it lands (and is observable without a layout engine).
 *  `size` is "row" (inline with a rail row) or "bar" (the badge bar). */
export function projectBadge(src: ProjectIdentitySource, size: "row" | "bar" = "row"): HTMLSpanElement {
  const { initials, color } = resolveIdentity(src);
  const el = document.createElement("span");
  el.className = "chappa-project-badge";
  // Four or five characters set a little tighter, so the badge stays a
  // glance wide instead of growing into a label.
  const long = [...initials].length > 3 ? (size === "bar" ? "font-size:var(--ui-size-micro);letter-spacing:0;" : "font-size:9px;letter-spacing:0;") : "";
  el.style.cssText = `${BADGE_CSS}${size === "bar" ? BAR_BADGE_CSS : ""}${long}background:${color.bg};color:${color.fg};`;
  el.textContent = initials;
  el.title = src.name;
  el.dataset.color = color.key;
  return el;
}
