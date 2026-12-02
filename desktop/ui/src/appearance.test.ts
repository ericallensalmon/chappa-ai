// @vitest-environment jsdom
//
// Which look draws: the built-ins, the build's default theme, a person's
// theme file; a file that does not validate is not applied; the terminal
// palette goes to Rust and the renderers; theme files reload live.
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  Appearance,
  EMPTY_CATALOG,
  ThemeCatalogStore,
  buildCatalog,
  pickedId,
  resolveLook,
  settingsForPick,
  termLookFor,
  type AppearanceApi,
  type ThemeCatalog,
} from "./appearance";
import type * as ipc from "./ipc";
import {
  TERMINAL_ANSI_FLOOR,
  TERMINAL_DARK,
  TERMINAL_LIGHT,
  TERMINAL_TEXT_FLOOR,
  contrastRatio,
} from "./theme";
import { DEFAULT_TERM_LOOK, termLook } from "./term/look";

const ANSI = TERMINAL_LIGHT.ansi;

function themeText(over: Record<string, unknown> = {}): string {
  return JSON.stringify({ version: 1, name: "Harbour", base: "dark", tokens: { accent: "#4fa3ff" }, ...over });
}

function dto(over: Partial<ipc.AppearanceDto> = {}): ipc.AppearanceDto {
  return { branding: { name: null, accent: null, logo: null }, appTheme: null, userThemes: [], themesDir: "/cfg/themes", ...over };
}

const user = (name: string, text: string | null, error: string | null = null): ipc.ThemeFileDto => ({
  id: `user:${name}`,
  file: `${name}.json`,
  text,
  error,
});

afterEach(() => {
  document.head.querySelector("style[data-theme-tokens]")?.remove();
  delete document.documentElement.dataset.icons;
});

describe("the light built-in terminal palette", () => {
  it("keeps every ANSI colour, white and bright white included, readable on its background", () => {
    for (const [i, c] of TERMINAL_LIGHT.ansi.entries()) {
      expect(contrastRatio(c, TERMINAL_LIGHT.background)!, `ansi ${i} ${c}`).toBeGreaterThanOrEqual(TERMINAL_ANSI_FLOOR);
    }
    expect(contrastRatio(TERMINAL_LIGHT.ansi[7], "#ffffff")!).toBeGreaterThanOrEqual(TERMINAL_TEXT_FLOOR);
    expect(contrastRatio(TERMINAL_LIGHT.ansi[15], "#ffffff")!).toBeGreaterThanOrEqual(TERMINAL_ANSI_FLOOR);
    expect(contrastRatio(TERMINAL_LIGHT.foreground, TERMINAL_LIGHT.background)!).toBeGreaterThanOrEqual(TERMINAL_TEXT_FLOOR);
    // The dark one is today's table: white on its dark background.
    expect(TERMINAL_DARK.ansi[7]).toBe("#d8d8d8");
    expect(TERMINAL_DARK.background).toBe("#181818");
  });
});

describe("resolving the look", () => {
  it("draws the built-ins: Dark keeps Rust's table, Light sends its own palette", () => {
    const dark = resolveLook({ theme: "dark", density: "comfortable" }, EMPTY_CATALOG, false);
    expect(dark).toMatchObject({ base: "dark", tokens: {}, terminal: null, icons: "default", source: "builtin", error: null });
    expect(termLookFor(dark)).toEqual(DEFAULT_TERM_LOOK);
    const light = resolveLook({ theme: "light", density: "compact" }, EMPTY_CATALOG, false);
    expect(light).toMatchObject({ base: "light", density: "compact", terminal: TERMINAL_LIGHT });
    expect(termLookFor(light)).toEqual({ defaultBg: 0xffffffff, cursor: 0x1f2328ff });
    expect(resolveLook({ theme: "system", density: "x" }, EMPTY_CATALOG, true).base).toBe("light");
  });

  it("applies the build's default theme until another is picked, and its accent", () => {
    const catalog = buildCatalog(
      dto({
        branding: { name: "Acme", accent: "#3d8bfd", logo: null },
        appTheme: themeText({ name: "Acme", base: "light", tokens: { "colhead-case": "uppercase" }, icons: "filled" }),
      }),
    );
    const look = resolveLook({ theme: "dark", density: "comfortable", themeName: "" }, catalog, false);
    expect(look).toMatchObject({ base: "light", source: "app", icons: "filled", terminal: TERMINAL_LIGHT });
    expect(look.tokens).toEqual({ accent: "#3d8bfd", "colhead-case": "uppercase" });
    expect(pickedId("", catalog)).toBe("app");
    // "Built-in" wins over the build's default, and keeps the brand accent
    // when it reads on that base.
    const builtin = resolveLook({ theme: "dark", density: "comfortable", themeName: "builtin" }, catalog, false);
    expect(builtin).toMatchObject({ base: "dark", source: "builtin", tokens: { accent: "#3d8bfd" } });
    expect(pickedId("builtin", catalog)).toBe("builtin");
    // Without a build default, "" is the built-in choice.
    expect(pickedId("", EMPTY_CATALOG)).toBe("builtin");
  });

  it("drops a brand accent that would fail the contrast floor on a base", () => {
    const catalog = buildCatalog(dto({ branding: { name: null, accent: "#101010", logo: null } }));
    expect(resolveLook({ theme: "dark", density: "comfortable" }, catalog, false).tokens).toEqual({});
    expect(resolveLook({ theme: "light", density: "comfortable" }, catalog, false).tokens).toEqual({ accent: "#101010" });
  });

  it("draws a person's theme file with its terminal colours", () => {
    const terminal = { foreground: "#e0e0e0", background: "#101418", ansi: ANSI, selection: "rgba(1,2,3,.3)" };
    const catalog = buildCatalog(dto({ userThemes: [user("Harbour", themeText({ terminal }))] }));
    const look = resolveLook({ theme: "light", density: "comfortable", themeName: "user:Harbour" }, catalog, true);
    expect(look).toMatchObject({ base: "dark", source: "user:Harbour", error: null });
    expect(look.tokens).toEqual({ "term-bg": "#101418", "term-selection": "rgba(1,2,3,.3)", accent: "#4fa3ff" });
    expect(look.terminal).toMatchObject({ background: "#101418", cursor: "#e0e0e0" });
    expect(termLookFor(look)).toEqual({ defaultBg: 0x101418ff, cursor: 0xe0e0e0ff });
  });

  it("does not apply a theme that fails validation, a missing one, or an unreadable one: Dark, with the reason", () => {
    const lowContrast = themeText({ tokens: { text: "#101010" } });
    const catalog = buildCatalog(
      dto({ userThemes: [user("Murky", lowContrast), user("Big", null, "larger than 64 KiB")] }),
    );
    expect(catalog.user[0].theme).toBeNull();
    for (const [name, why] of [
      ["user:Murky", "Murky.json: text on bg: contrast"],
      ["user:Big", "Big.json: larger than 64 KiB"],
      ["user:Gone", "Gone: the theme file is gone"],
    ]) {
      const look = resolveLook({ theme: "light", density: "comfortable", themeName: name }, catalog, false);
      expect(look).toMatchObject({ base: "dark", source: "builtin", terminal: null, tokens: {} });
      expect(look.error).toContain(why);
    }
  });

  it("brings a theme's density and terminal font along when it is picked", () => {
    const catalog = buildCatalog(
      dto({ userThemes: [user("T", themeText({ density: "compact", fonts: { terminal: "JetBrains Mono", terminalSize: 12 } }))] }),
    );
    expect(settingsForPick(catalog.user[0].theme)).toEqual({ density: "compact", fontFamily: "JetBrains Mono", fontSize: 12 });
    expect(settingsForPick(null)).toEqual({});
  });
});

describe("Appearance", () => {
  function fakeWin(light: { value: boolean }): Window & typeof globalThis {
    const listeners: Array<() => void> = [];
    const query = {
      get matches() {
        return light.value;
      },
      addEventListener: (_: string, fn: () => void) => listeners.push(fn),
      removeEventListener: () => {},
      fire: () => listeners.forEach((fn) => fn()),
    };
    return Object.assign(Object.create(window), { matchMedia: () => query, document, query }) as Window & typeof globalThis;
  }

  it("applies tokens and icons, and sends the terminal palette only when it changes", () => {
    const light = { value: false };
    const win = fakeWin(light);
    const sink = vi.fn();
    const look = new Appearance(win, sink);
    look.set("dark", "comfortable", "");
    expect(sink).toHaveBeenCalledTimes(1);
    expect(sink).toHaveBeenLastCalledWith(null, true);
    look.set("dark", "compact", "");
    expect(sink).toHaveBeenCalledTimes(1);

    // Follow system: the OS switching to light repaints the terminals too,
    // and they hear the scheme is light.
    look.set("system", "compact", "");
    expect(sink).toHaveBeenCalledTimes(1);
    light.value = true;
    (win as unknown as { query: { fire(): void } }).query.fire();
    expect(sink).toHaveBeenCalledTimes(2);
    expect(sink).toHaveBeenLastCalledWith(TERMINAL_LIGHT, false);
    expect(termLook()).toEqual({ defaultBg: 0xffffffff, cursor: 0x1f2328ff });
    expect(document.documentElement.dataset.theme).toBe("light");

    const catalog = buildCatalog(dto({ userThemes: [user("Bold", themeText({ icons: "bold" }))] }));
    look.setCatalog(catalog);
    look.set("system", "compact", "user:Bold");
    expect(document.documentElement.dataset.icons).toBe("bold");
    expect(document.head.querySelector("style[data-theme-tokens]")!.textContent).toContain("--ui-accent:#4fa3ff;");
    expect(sink).toHaveBeenLastCalledWith(null, true);
    look.set("dark", "comfortable", "builtin");
    expect(document.documentElement.dataset.icons).toBeUndefined();
    look.dispose();
  });
});

describe("the theme catalogue", () => {
  it("reloads when the themes folder changes, and the active theme follows the saved file", async () => {
    let text = themeText({ tokens: { accent: "#4fa3ff" } });
    let changed: () => void = () => {};
    const api: AppearanceApi = {
      getAppearance: async () => dto({ userThemes: [user("Live", text)] }),
      saveTheme: vi.fn(async () => "user:x"),
      pickColorScheme: async () => null,
      openThemesFolder: async () => {},
      onThemesChanged: async (fn) => {
        changed = fn;
        return () => {};
      },
    };
    const store = new ThemeCatalogStore(api);
    const look = new Appearance(undefined, () => {});
    const seen: ThemeCatalog[] = [];
    store.subscribe((c) => {
      seen.push(c);
      look.setCatalog(c);
    });
    await store.start();
    look.set("dark", "comfortable", "user:Live");
    expect(look.look.tokens.accent).toBe("#4fa3ff");

    text = themeText({ tokens: { accent: "#7cc4ff" } });
    changed();
    await new Promise((r) => setTimeout(r, 0));
    expect(seen).toHaveLength(2);
    expect(look.look.tokens.accent).toBe("#7cc4ff");

    // Saved broken: not applied, Dark with the reason.
    text = "{";
    changed();
    await new Promise((r) => setTimeout(r, 0));
    expect(look.look.source).toBe("builtin");
    expect(look.look.error).toContain("not JSON");
  });

  it("imports a picked scheme into theme files and reloads", async () => {
    const saved: Array<[string, string]> = [];
    const api: AppearanceApi = {
      getAppearance: async () => dto(),
      saveTheme: async (name, text) => {
        saved.push([name, text]);
        return `user:${name}`;
      },
      pickColorScheme: async () => ({
        name: "one.json",
        text: JSON.stringify({
          name: "One",
          background: "#000000",
          foreground: "#ffffff",
          ...Object.fromEntries(
            [
              "black", "red", "green", "yellow", "blue", "purple", "cyan", "white",
              "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightPurple", "brightCyan", "brightWhite",
            ].map((k, i) => [k, ANSI[i]]),
          ),
        }),
      }),
      openThemesFolder: async () => {},
      onThemesChanged: async () => () => {},
    };
    const store = new ThemeCatalogStore(api);
    const result = await store.importScheme();
    expect(result).toEqual({ saved: ["user:One"], errors: [] });
    expect(saved[0][0]).toBe("One");
    expect(JSON.parse(saved[0][1]).terminal.ansi).toEqual(ANSI);
  });
});
