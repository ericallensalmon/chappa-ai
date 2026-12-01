// No colour literal outside the theme module and the fixed security palette.
//
// A hex or rgb()/rgba() value written straight into a module's styles is a
// colour no theme can change (and, under Light, usually a dark-on-dark
// mistake). The theme's tokens are the only way in; the security surfaces
// keep literal values on purpose and live in their own module. A line that
// genuinely needs a literal (a glyph mask, a debug page) says so with a
// `theme-exempt:` comment naming why.
import { describe, expect, it } from "vitest";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";

const UI = process.cwd();
const SRC = join(UI, "src");

/** Modules allowed to hold colour literals. */
const PALETTE_MODULES = new Set(["src/theme.ts", "src/security_palette.ts"]);

/** `#rgb` … `#rrggbbaa` and numeric `rgb(`/`rgba(` (an interpolated
 *  `rgba(${r},…)` built from terminal data is not a literal). */
const LITERAL = /#[0-9a-fA-F]{3,8}\b|rgba?\(\s*[0-9.]/g;

/** The colour literals of one file's text, as `line: text` entries. */
function colourLiterals(text: string): string[] {
  const out: string[] = [];
  text.split(/\r?\n/).forEach((line, i) => {
    if (line.includes("theme-exempt:")) return;
    for (const m of line.matchAll(LITERAL)) out.push(`${i + 1}: ${m[0]}`);
  });
  return out;
}

function uiFiles(dir = SRC): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = join(dir, e.name);
    if (e.isDirectory()) return e.name === "__snapshots__" ? [] : uiFiles(p);
    if (!e.name.endsWith(".ts") || e.name.endsWith(".test.ts") || /^test-(utils|setup)\.ts$/.test(e.name)) return [];
    return [p];
  });
}

describe("colour literals", () => {
  it("the scanner finds hex and numeric rgb/rgba values and honours a stated exemption", () => {
    const sample = [
      'const A = "color:#d6d8dc;background:var(--ui-bg);";',
      "const B = `box-shadow:0 4px 16px rgba(0,0,0,.5);`;",
      'const C = "border:1px solid #fff";',
      "const D = `rgba(${r},${g},${b},${a})`;",
      'const E = "#fff"; // theme-exempt: a glyph mask',
      'const F = "issue #app and #12g";',
    ].join("\n");
    expect(colourLiterals(sample)).toEqual(["1: #d6d8dc", "2: rgba(0", "3: #fff"]);
  });

  it("no UI module outside the theme and the security palette writes a colour literal", () => {
    const files = [...uiFiles(), join(UI, "index.html")];
    expect(files.length).toBeGreaterThan(50);
    const found: string[] = [];
    for (const f of files) {
      const rel = relative(UI, f).split("\\").join("/");
      if (PALETTE_MODULES.has(rel)) continue;
      for (const hit of colourLiterals(readFileSync(f, "utf8"))) found.push(`${rel}:${hit}`);
    }
    expect(found).toEqual([]);
  });
});
