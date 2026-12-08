// Minimum contrast for terminal text.
//
// Programs pick colours without knowing the background they land on: a
// palette's blue on a dark theme, yellow on a light one, or a dim grey a
// prompt uses for "unimportant" can all fall under what reads comfortably.
// With a minimum ratio set, a cell whose foreground is too close to its
// background is drawn lighter or darker (whichever way it already leans, the
// other way when that end cannot reach the ratio) until the WCAG contrast
// ratio between the two meets it. The hue is kept as far as it can be: the
// colour is mixed towards white or black, never replaced outright unless even
// pure white or black cannot reach the ratio.
//
// Both renderers draw with it. The adjustment is computed once per
// (foreground, background) pair and cached: a terminal draws a handful of
// colour pairs over and over, so the cost per cell is a map lookup.

/** The packed alpha byte (0xRRGGBBAA). */
const ALPHA = 0xff;
const WHITE = 0xffffff00;
const BLACK = 0x00000000;

/** sRGB channel (0..255) to linear light, per WCAG 2.x. */
function linear(c: number): number {
  const s = c / 255;
  return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
}

/** WCAG relative luminance of a packed RGBA colour (alpha ignored). */
export function relativeLuminance(packed: number): number {
  const r = linear((packed >>> 24) & 0xff);
  const g = linear((packed >>> 16) & 0xff);
  const b = linear((packed >>> 8) & 0xff);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG contrast ratio of two packed colours, 1..=21. */
export function contrastRatio(a: number, b: number): number {
  const la = relativeLuminance(a);
  const lb = relativeLuminance(b);
  const hi = Math.max(la, lb);
  const lo = Math.min(la, lb);
  return (hi + 0.05) / (lo + 0.05);
}

/** `from` moved `k`/255 of the way to `to`, per channel; alpha from `from`. */
function mix(from: number, to: number, k: number): number {
  const ch = (shift: number): number => {
    const a = (from >>> shift) & 0xff;
    const b = (to >>> shift) & 0xff;
    return Math.round(a + ((b - a) * k) / 255);
  };
  return ((ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | (from & ALPHA)) >>> 0;
}

/** The least mix of `fg` towards `end` that reaches `ratio` against `bg`,
 *  or null when even `end` itself cannot. Searching integer steps with the
 *  rounding included means the answer really meets the ratio once it is
 *  8-bit again. The predicate is monotone: towards the end the fg leans to,
 *  contrast only grows; towards the other end it first falls to 1 (while
 *  still under the ratio) and only then grows. */
function towards(fg: number, bg: number, ratio: number, end: number): number | null {
  if (contrastRatio(mix(fg, end, 255), bg) < ratio) return null;
  let lo = 0;
  let hi = 255;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (contrastRatio(mix(fg, end, mid), bg) >= ratio) hi = mid;
    else lo = mid;
  }
  return mix(fg, end, hi);
}

/**
 * `fg` adjusted so it keeps at least `ratio` contrast against `bg`. Returns
 * `fg` itself when it already does or when `ratio` is off (<= 1). The alpha
 * byte is kept.
 */
export function ensureContrast(fg: number, bg: number, ratio: number): number {
  if (!(ratio > 1) || contrastRatio(fg, bg) >= ratio) return fg >>> 0;
  const lighter = relativeLuminance(fg) >= relativeLuminance(bg);
  const first = towards(fg, bg, ratio, lighter ? WHITE : BLACK);
  if (first !== null) return first;
  const second = towards(fg, bg, ratio, lighter ? BLACK : WHITE);
  if (second !== null) return second;
  // Neither end reaches it (a mid-grey background at a high ratio): take the
  // end that comes closest.
  const end = contrastRatio(WHITE | ALPHA, bg) >= contrastRatio(BLACK | ALPHA, bg) ? WHITE : BLACK;
  return mix(fg, end, 255);
}

/** Entries kept before the cache starts over (a program cycling through
 *  true colours must not grow it without bound). */
const CACHE_LIMIT = 4096;

/** The per-pair memo the renderers draw through. */
export class ContrastCache {
  private ratioValue: number;
  private readonly byBg = new Map<number, Map<number, number>>();
  private size = 0;
  private readonly compute: (fg: number, bg: number, ratio: number) => number;

  constructor(ratio = 1, compute: (fg: number, bg: number, ratio: number) => number = ensureContrast) {
    this.ratioValue = ratio;
    this.compute = compute;
  }

  get ratio(): number {
    return this.ratioValue;
  }

  /** Change the ratio; returns whether anything drawn may change. */
  setRatio(ratio: number): boolean {
    if (ratio === this.ratioValue) return false;
    this.ratioValue = ratio;
    this.byBg.clear();
    this.size = 0;
    return true;
  }

  /** The foreground to draw for this pair. */
  adjust(fg: number, bg: number): number {
    if (!(this.ratioValue > 1)) return fg;
    let row = this.byBg.get(bg);
    if (row === undefined) {
      row = new Map();
      this.byBg.set(bg, row);
    }
    const hit = row.get(fg);
    if (hit !== undefined) return hit;
    if (this.size >= CACHE_LIMIT) {
      this.byBg.clear();
      this.size = 0;
      row = new Map();
      this.byBg.set(bg, row);
    }
    const out = this.compute(fg, bg, this.ratioValue);
    row.set(fg, out);
    this.size++;
    return out;
  }
}
