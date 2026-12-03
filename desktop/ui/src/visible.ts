// Text made visible for approval prompts.
//
// What a person approves has to read exactly like what will happen. A line
// break inside a value pushes the rest out of view, a carriage return or an
// escape sequence can redraw what came before, and the bidi, zero-width,
// tag, filler and variation characters make text read differently from its
// bytes (a run of tag characters is a whole sentence that draws as nothing).
// Every approval prompt (project and source trust, agent launches, source
// confirms, clipboard writes) shows those characters as glyphs instead of
// rendering them, with one mapping, the same one the Rust side uses: both
// tables are tested against `stack-core/invisible_chars.json`.

/** Inclusive code point ranges shown as `\u{…}`: the C1 controls, and the
 *  format, joiner, bidi, filler, tag and variation characters that render
 *  as nothing or as blank space. C0 controls and DEL are not here; they are
 *  drawn as their Control Pictures glyph. */
export const INVISIBLE_RANGES: readonly (readonly [number, number])[] = [
  [0x0080, 0x009f], // C1 controls
  [0x00ad, 0x00ad], // soft hyphen
  [0x034f, 0x034f], // combining grapheme joiner
  [0x061c, 0x061c], // Arabic letter mark
  [0x115f, 0x1160], // Hangul choseong / jungseong fillers
  [0x17b4, 0x17b5], // Khmer inherent vowels
  [0x180b, 0x180f], // Mongolian variation selectors, vowel separator
  [0x200b, 0x200f], // zero-width space / joiners, LRM, RLM
  [0x2028, 0x202e], // line / paragraph separators, bidi embeddings
  [0x2060, 0x2064], // word joiner, invisible operators
  [0x2066, 0x206f], // bidi isolates, deprecated format characters
  [0x2800, 0x2800], // braille pattern blank
  [0x3164, 0x3164], // Hangul filler
  [0xfe00, 0xfe0f], // variation selectors
  [0xfeff, 0xfeff], // zero-width no-break space (BOM)
  [0xffa0, 0xffa0], // halfwidth Hangul filler
  [0xfff9, 0xfffb], // interlinear annotation
  [0x1bca0, 0x1bca3], // shorthand format controls
  [0x1d173, 0x1d17a], // musical symbol format characters
  [0xe0000, 0xe007f], // tag characters
  [0xe0100, 0xe01ef], // variation selectors supplement
];

/** Whether `cp` is in {@link INVISIBLE_RANGES}. */
export function isInvisible(cp: number): boolean {
  return INVISIBLE_RANGES.some(([lo, hi]) => cp >= lo && cp <= hi);
}

/** One code point made visible: C0 controls (line breaks and tabs
 *  included) and DEL as their Control Pictures glyph, everything in
 *  {@link INVISIBLE_RANGES} as `\u{…}`. Anything else comes back as itself. */
export function visibleChar(cp: number): string {
  if (cp < 0x20) return String.fromCodePoint(0x2400 + cp);
  if (cp === 0x7f) return "␡";
  if (isInvisible(cp)) return `\\u{${cp.toString(16)}}`;
  return String.fromCodePoint(cp);
}

/** The glyph a space is shown as where whitespace has to be visible. */
export const VISIBLE_SPACE = "␣";

/** `text` with every character {@link visibleChar} names made visible;
 *  with `spaces`, a space too (as {@link VISIBLE_SPACE}). Idempotent: the
 *  glyphs it produces are themselves printable. */
export function visibleText(text: string, opts: { spaces?: boolean } = {}): string {
  let out = "";
  for (const ch of text) {
    if (opts.spaces && ch === " ") out += VISIBLE_SPACE;
    else out += visibleChar(ch.codePointAt(0)!);
  }
  return out;
}

/** The script of a letter from the scripts whose letters are drawn alike
 *  (fullwidth Latin counted apart), or null. The same table as the Rust
 *  side's `glyphs::mixed_scripts`. */
function scriptOf(ch: string): string | null {
  if (!/\p{L}/u.test(ch)) return null;
  const cp = ch.codePointAt(0)!;
  const within = (...ranges: [number, number][]): boolean => ranges.some(([lo, hi]) => cp >= lo && cp <= hi);
  if (within([0x41, 0x5a], [0x61, 0x7a], [0xc0, 0x24f], [0x1e00, 0x1eff], [0x2c60, 0x2c7f], [0xa720, 0xa7ff])) return "Latin";
  if (within([0xff21, 0xff3a], [0xff41, 0xff5a])) return "fullwidth Latin";
  if (within([0x370, 0x3ff], [0x1f00, 0x1fff])) return "Greek";
  if (within([0x400, 0x52f], [0x1c80, 0x1c8f], [0x2de0, 0x2dff], [0xa640, 0xa69f])) return "Cyrillic";
  if (within([0x530, 0x58f])) return "Armenian";
  if (within([0x13a0, 0x13ff], [0xab70, 0xabbf])) return "Cherokee";
  return null;
}

/** The look-alike scripts `text` mixes (`Trаcker` with a Cyrillic `а`), in
 *  the order they first appear; empty unless it holds letters of two or
 *  more. A name written wholly in one script is not flagged. */
export function mixedScripts(text: string): string[] {
  const seen: string[] = [];
  for (const ch of text) {
    const s = scriptOf(ch);
    if (s && !seen.includes(s)) seen.push(s);
  }
  return seen.length < 2 ? [] : seen;
}
