// What the renderers need to know about the terminal palette: its default
// background (cells on it are left to the viewport's own background, so a
// row of them stays one span / skips the bg pass) and the cursor fill.
//
// The palette itself lives in Rust, which resolves every cell; when the
// theme changes it repaints every terminal with a Full frame. This box only
// tells the renderers which background that palette calls "default" and what
// colour the cursor is, so they agree with the frames that follow.

export interface TermLook {
  /** Packed RGBA (0xRRGGBBAA) of the palette's default background. */
  defaultBg: number;
  /** Packed RGBA of the block cursor (the WebGL renderer's fill). */
  cursor: number;
}

/** The built-in palette: the default background term-core has always used,
 *  and the white cursor the WebGL renderer has always drawn. */
export const DEFAULT_TERM_LOOK: TermLook = Object.freeze({ defaultBg: 0x181818ff, cursor: 0xffffffff });

let current: TermLook = DEFAULT_TERM_LOOK;
const subs = new Set<(look: TermLook) => void>();

export function termLook(): TermLook {
  return current;
}

/** Publish a new look; subscribers hear only an actual change. */
export function setTermLook(look: TermLook): void {
  if (look.defaultBg === current.defaultBg && look.cursor === current.cursor) return;
  current = { defaultBg: look.defaultBg, cursor: look.cursor };
  for (const fn of [...subs]) fn(current);
}

export function onTermLook(fn: (look: TermLook) => void): () => void {
  subs.add(fn);
  return () => {
    subs.delete(fn);
  };
}

/** `#rrggbb` → packed opaque RGBA. */
export function packHex(hex: string): number {
  return ((parseInt(hex.slice(1, 7), 16) << 8) | 0xff) >>> 0;
}

/** The full terminal palette as the active theme sets it: the 16 ANSI
 *  colours (normal eight, then bright eight), foreground, background and
 *  cursor, every value `#rrggbb`. Rust resolves real terminal cells from it;
 *  the settings preview draws its sample in it. */
export interface TermPalette {
  ansi: readonly string[];
  foreground: string;
  background: string;
  cursor: string;
}

let palette: TermPalette | null = null;
const paletteSubs = new Set<(p: TermPalette | null) => void>();

/** The palette last published; null = the built-in one (the caller knows
 *  its values; this module does not duplicate the table). */
export function termPalette(): TermPalette | null {
  return palette;
}

/** Publish the active palette; subscribers hear every publish. */
export function setTermPalette(p: TermPalette | null): void {
  palette = p;
  for (const fn of [...paletteSubs]) fn(palette);
}

export function onTermPalette(fn: (p: TermPalette | null) => void): () => void {
  paletteSubs.add(fn);
  return () => {
    paletteSubs.delete(fn);
  };
}
