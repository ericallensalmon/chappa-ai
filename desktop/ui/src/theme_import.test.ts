// @vitest-environment jsdom
//
// Colour-scheme import: a known Windows Terminal scheme and a known iTerm2
// scheme come out as theme files whose terminal colours are exactly the
// scheme's, valid like any theme; anything that is not a scheme is refused.
import { describe, expect, it } from "vitest";
import { importScheme, readItermColors, readWindowsTerminal, schemeToTheme } from "./theme_import";
import { parseThemeFile } from "./theme_file";

/** Windows Terminal's built-in "Campbell" scheme, as its settings list it. */
const CAMPBELL = {
  name: "Campbell",
  cursorColor: "#FFFFFF",
  selectionBackground: "#FFFFFF",
  background: "#0C0C0C",
  foreground: "#CCCCCC",
  black: "#0C0C0C",
  blue: "#0037DA",
  cyan: "#3A96DD",
  green: "#13A10E",
  purple: "#881798",
  red: "#C50F1F",
  white: "#CCCCCC",
  yellow: "#C19C00",
  brightBlack: "#767676",
  brightBlue: "#3B78FF",
  brightCyan: "#61D6D6",
  brightGreen: "#16C60C",
  brightPurple: "#B4009E",
  brightRed: "#E74856",
  brightWhite: "#F2F2F2",
  brightYellow: "#F9F1A5",
};
const CAMPBELL_ANSI = [
  "#0c0c0c", "#c50f1f", "#13a10e", "#c19c00", "#0037da", "#881798", "#3a96dd", "#cccccc",
  "#767676", "#e74856", "#16c60c", "#f9f1a5", "#3b78ff", "#b4009e", "#61d6d6", "#f2f2f2",
];

/** An iTerm2 scheme with the 16 colours, background, foreground, cursor
 *  and selection (components as iTerm2 writes them, 0..1 reals). */
function itermcolors(colours: string[], bg: string, fg: string): string {
  const dict = (hex: string): string => {
    const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
    return (
      "<dict><key>Alpha Component</key><real>1</real>" +
      `<key>Blue Component</key><real>${b}</real><key>Color Space</key><string>sRGB</string>` +
      `<key>Green Component</key><real>${g}</real><key>Red Component</key><real>${r}</real></dict>`
    );
  };
  const entries = colours.map((c, i) => `<key>Ansi ${i} Color</key>${dict(c)}`).join("\n");
  return (
    '<?xml version="1.0" encoding="UTF-8"?>\n' +
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n' +
    '<plist version="1.0"><dict>\n' +
    entries +
    `<key>Background Color</key>${dict(bg)}<key>Foreground Color</key>${dict(fg)}` +
    `<key>Cursor Color</key>${dict(fg)}<key>Selection Color</key>${dict("#3a3a6a")}` +
    "</dict></plist>\n"
  );
}

/** Solarized Dark's terminal colours. */
const SOLARIZED = [
  "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
  "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
];

describe("colour-scheme import", () => {
  it("round-trips Windows Terminal's Campbell scheme", () => {
    const { themes, errors } = importScheme("campbell.json", JSON.stringify(CAMPBELL));
    expect(errors).toEqual([]);
    expect(themes).toHaveLength(1);
    const { theme } = parseThemeFile(themes[0].text);
    expect(theme!.name).toBe("Campbell");
    expect(theme!.base).toBe("dark");
    expect(theme!.terminal).toEqual({
      ansi: CAMPBELL_ANSI,
      foreground: "#cccccc",
      background: "#0c0c0c",
      cursor: "#ffffff",
      selection: "rgba(255,255,255,0.35)",
    });
    // Surfaces and text follow the scheme when they keep the contrast floor.
    expect(theme!.tokens.bg).toBe("#0c0c0c");
    expect(theme!.tokens.text).toBe("#cccccc");
    // Converting the result again gives the same file.
    const again = schemeToTheme({ name: "Campbell", ...theme!.terminal!, selection: "rgba(255,255,255,0.35)" });
    expect(again).toBe(themes[0].text);
  });

  it("round-trips an iTerm2 scheme", () => {
    const text = itermcolors(SOLARIZED, "#002b36", "#839496");
    const scheme = readItermColors(text, "Solarized Dark");
    expect(scheme.ansi).toEqual(SOLARIZED);
    expect(scheme).toMatchObject({ background: "#002b36", foreground: "#839496", cursor: "#839496" });
    const { themes, errors } = importScheme("Solarized Dark.itermcolors", text);
    expect(errors).toEqual([]);
    const { theme } = parseThemeFile(themes[0].text);
    expect(theme!.name).toBe("Solarized Dark");
    expect(theme!.terminal!.ansi).toEqual(SOLARIZED);
    expect(theme!.terminal!.selection).toBe("rgba(58,58,106,0.35)");
  });

  it("takes every scheme from a Windows Terminal settings file", () => {
    const settings = { profiles: {}, schemes: [CAMPBELL, { ...CAMPBELL, name: "Campbell Light", background: "#F2F2F2", foreground: "#0C0C0C" }] };
    const { themes, errors } = importScheme("settings.json", JSON.stringify(settings));
    expect(errors).toEqual([]);
    expect(themes.map((t) => t.name)).toEqual(["Campbell", "Campbell Light"]);
    expect(parseThemeFile(themes[1].text).theme!.base).toBe("light");
  });

  it("refuses files that are not schemes, entity tricks and bad colours", () => {
    expect(importScheme("x.json", "not json").errors[0]).toMatch(/^x\.json: /);
    expect(importScheme("x.json", JSON.stringify({ ...CAMPBELL, red: "url(x)" })).errors[0]).toContain('"red"');
    expect(() => readWindowsTerminal("[1]", "x")).toThrow();
    const entity = '<?xml version="1.0"?><!DOCTYPE plist [<!ENTITY x SYSTEM "file:///etc/passwd">]><plist><dict/></plist>';
    expect(importScheme("x.itermcolors", entity).errors[0]).toContain("declares entities");
    expect(importScheme("x.itermcolors", "<plist><dict></dict></plist>").errors[0]).toContain("Ansi 0 Color");
    const out = { ...CAMPBELL, red: "#C50F1F" };
    expect(importScheme("x.json", JSON.stringify(out)).errors).toEqual([]);
  });

  it("keeps only the terminal colours when derived surfaces would fail the contrast floor", () => {
    // A dim foreground on its background: fine for a terminal, too faint for
    // the app's body text.
    const dim = { ...CAMPBELL, name: "Dim", foreground: "#6a6a6a", background: "#0c0c0c" };
    const { themes, errors } = importScheme("dim.json", JSON.stringify(dim));
    expect(errors).toEqual([]);
    const { theme } = parseThemeFile(themes[0].text);
    expect(theme!.tokens).toEqual({});
    expect(theme!.terminal!.foreground).toBe("#6a6a6a");
  });
});
