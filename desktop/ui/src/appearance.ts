// What the app looks like right now: the theme setting, the theme files that
// exist (the build's default and the person's own), the build's branding,
// and the OS light/dark setting, resolved into one look and applied: tokens
// on `:root`, the icon drawing, and the terminal palette (sent to Rust,
// which repaints every terminal, and to the renderers).
//
// Which theme draws: `themeName` empty = the build's default theme if it has
// one, else the built-in `theme` choice; `builtin` = the built-in choice;
// `app` = the build's default; `user:<name>` = that file. A theme that is
// missing or does not validate is not applied: the app shows Dark and the
// Appearance settings say why.

import * as ipc from "./ipc";
import {
  COMFORTABLE,
  TERMINAL_LIGHT,
  applyAppearance,
  builtinTheme,
  clampDensity,
  clampThemeChoice,
  contrastFailures,
  type Density,
  type IconSet,
  type TerminalColors,
  type ThemeBase,
  type ThemeChoice,
} from "./theme";
import { parseThemeFile, terminalTokens, type ThemeDef } from "./theme_file";
import { importScheme } from "./theme_import";
import { DEFAULT_TERM_LOOK, packHex, setTermLook, type TermLook } from "./term/look";

export interface Branding {
  name: string | null;
  accent: string | null;
  /** A `data:` URL embedded at build time. */
  logo: string | null;
}

/** One theme the person can pick (or could, but it does not validate). */
export interface CatalogEntry {
  /** What `themeName` stores: `app` or `user:<name>`. */
  id: string;
  /** The theme's own name, else its file name. */
  label: string;
  file: string | null;
  theme: ThemeDef | null;
  errors: string[];
}

export interface ThemeCatalog {
  branding: Branding;
  app: CatalogEntry | null;
  user: CatalogEntry[];
  themesDir: string;
}

export const EMPTY_CATALOG: ThemeCatalog = Object.freeze({
  branding: Object.freeze({ name: null, accent: null, logo: null }),
  app: null,
  user: Object.freeze([]) as unknown as CatalogEntry[],
  themesDir: "",
});

function entry(id: string, file: string | null, text: string | null, readError: string | null): CatalogEntry {
  if (text === null) return { id, label: file ?? id, file, theme: null, errors: [readError ?? "cannot be read"] };
  const parsed = parseThemeFile(text);
  return {
    id,
    label: parsed.theme?.name ?? file ?? id,
    file,
    theme: parsed.theme,
    errors: parsed.errors,
  };
}

export function buildCatalog(dto: ipc.AppearanceDto): ThemeCatalog {
  return {
    branding: {
      name: dto.branding.name ?? null,
      accent: dto.branding.accent ?? null,
      logo: dto.branding.logo ?? null,
    },
    app: dto.appTheme ? entry("app", null, dto.appTheme, null) : null,
    user: dto.userThemes.map((f) => entry(f.id, f.file, f.text ?? null, f.error ?? null)),
    themesDir: dto.themesDir,
  };
}

/** The resolved look. */
export interface Look {
  base: ThemeBase;
  density: Density;
  /** Overrides over the base's tokens. */
  tokens: Record<string, string>;
  /** The terminal colours; null = the built-in dark palette Rust keeps. */
  terminal: TerminalColors | null;
  icons: IconSet;
  /** `builtin`, `app` or `user:<name>`: what is drawn. */
  source: string;
  /** Why the chosen theme is not drawn, when it is not. */
  error: string | null;
}

export interface LookInput {
  theme: unknown;
  density: unknown;
  themeName?: string;
}

/** The build's accent, when it keeps the core pairs readable on `base`. */
function brandAccent(branding: Branding, base: ThemeBase): Record<string, string> {
  if (!branding.accent) return {};
  const tokens = { accent: branding.accent };
  return contrastFailures({ ...builtinTheme(base), ...COMFORTABLE, ...tokens }).length ? {} : tokens;
}

/** The theme `themeName` points at, as `[id, entry]`; `null` = built-in. */
function chosen(themeName: string, catalog: ThemeCatalog): [string, CatalogEntry | null] | null {
  if (themeName === "builtin") return null;
  if (themeName === "" || themeName === "app") {
    if (catalog.app) return ["app", catalog.app];
    return themeName === "app" ? ["app", null] : null;
  }
  return [themeName, catalog.user.find((e) => e.id === themeName) ?? null];
}

/** The id the Appearance picker shows as selected for `themeName`. */
export function pickedId(themeName: string, catalog: ThemeCatalog): string {
  return chosen(themeName, catalog)?.[0] ?? "builtin";
}

export function resolveLook(input: LookInput, catalog: ThemeCatalog, systemLight: boolean): Look {
  const choice: ThemeChoice = clampThemeChoice(input.theme);
  const density = clampDensity(input.density);
  const builtinBase: ThemeBase = choice === "system" ? (systemLight ? "light" : "dark") : choice;
  const pick = chosen(input.themeName ?? "", catalog);
  const builtin = (base: ThemeBase, source: string, error: string | null): Look => ({
    base,
    density,
    tokens: brandAccent(catalog.branding, base),
    terminal: base === "light" ? TERMINAL_LIGHT : null,
    icons: "default",
    source,
    error,
  });
  if (!pick) return builtin(builtinBase, "builtin", null);
  const [id, found] = pick;
  if (!found?.theme) {
    const why = found ? found.errors.join("; ") : "the theme file is gone";
    return builtin("dark", "builtin", `${found?.label ?? id.replace(/^user:/, "")}: ${why}`);
  }
  const t = found.theme;
  return {
    base: t.base,
    density,
    tokens: { ...(id === "app" ? brandAccent(catalog.branding, t.base) : {}), ...terminalTokens(t), ...t.tokens },
    terminal: t.terminal ?? (t.base === "light" ? TERMINAL_LIGHT : null),
    icons: t.icons,
    source: id,
    error: null,
  };
}

/** What a terminal draws for `look`: packed defaults for the renderers. */
export function termLookFor(look: Look): TermLook {
  if (!look.terminal) return DEFAULT_TERM_LOOK;
  return { defaultBg: packHex(look.terminal.background), cursor: packHex(look.terminal.cursor) };
}

/** The settings a theme brings along when it is picked: its density and
 *  terminal font. They land in the person's settings, which they can change
 *  afterwards like any other. */
export function settingsForPick(theme: ThemeDef | null): Partial<ipc.SettingsDto> {
  const out: Partial<ipc.SettingsDto> = {};
  if (!theme) return out;
  if (theme.density) out.density = theme.density;
  if (theme.fonts?.terminal) out.fontFamily = theme.fonts.terminal;
  if (theme.fonts?.terminalSize) out.fontSize = theme.fonts.terminalSize;
  return out;
}

// --- the catalogue --------------------------------------------------------

export interface AppearanceApi {
  getAppearance(): Promise<ipc.AppearanceDto>;
  saveTheme(name: string, text: string): Promise<string>;
  pickColorScheme(): Promise<ipc.SchemeFileDto | null>;
  openThemesFolder(): Promise<void>;
  onThemesChanged(handler: () => void): Promise<() => void>;
}

export const tauriAppearanceApi: AppearanceApi = {
  getAppearance: () =>
    ipc.inTauri()
      ? ipc.getAppearance()
      : Promise.resolve({ branding: { name: null, accent: null, logo: null }, appTheme: null, userThemes: [], themesDir: "" }),
  saveTheme: (name, text) => ipc.saveTheme(name, text),
  pickColorScheme: () => (ipc.inTauri() ? ipc.pickColorScheme() : Promise.resolve(null)),
  openThemesFolder: () => ipc.openThemesFolder(),
  onThemesChanged: (handler) => (ipc.inTauri() ? ipc.onThemesChanged(handler) : Promise.resolve(() => {})),
};

/** The themes that exist, reloaded when the themes folder changes. */
export class ThemeCatalogStore {
  private current: ThemeCatalog = EMPTY_CATALOG;
  private readonly subs = new Set<(c: ThemeCatalog) => void>();
  private unlisten: (() => void) | null = null;

  constructor(private readonly api: AppearanceApi = tauriAppearanceApi) {}

  get(): ThemeCatalog {
    return this.current;
  }

  /** Read the catalogue now and follow the folder from here on. */
  async start(): Promise<void> {
    if (!this.unlisten) this.unlisten = await this.api.onThemesChanged(() => void this.reload());
    await this.reload();
  }

  async reload(): Promise<ThemeCatalog> {
    try {
      this.current = buildCatalog(await this.api.getAppearance());
    } catch {
      // Keep what was there: a failed read must not drop the active theme.
    }
    for (const fn of [...this.subs]) fn(this.current);
    return this.current;
  }

  subscribe(fn: (c: ThemeCatalog) => void): () => void {
    this.subs.add(fn);
    return () => {
      this.subs.delete(fn);
    };
  }

  /** Pick a Windows Terminal or iTerm2 scheme, turn it into theme files and
   *  save them; the ids saved and anything that went wrong. */
  async importScheme(): Promise<{ saved: string[]; errors: string[] }> {
    const file = await this.api.pickColorScheme();
    if (!file) return { saved: [], errors: [] };
    const { themes, errors } = importScheme(file.name, file.text);
    const saved: string[] = [];
    for (const t of themes) {
      try {
        saved.push(await this.api.saveTheme(t.name, t.text));
      } catch (e) {
        errors.push(`${t.name}: ${e instanceof Error ? e.message : String(e)}`);
      }
    }
    if (saved.length) await this.reload();
    return { saved, errors };
  }

  openFolder(): Promise<void> {
    return this.api.openThemesFolder();
  }

  dispose(): void {
    this.unlisten?.();
    this.unlisten = null;
  }
}

export const themeCatalog = new ThemeCatalogStore();

// --- applying ---------------------------------------------------------------

/** Where the terminal palette goes: Rust repaints every terminal with it. */
export type TerminalSink = (colors: TerminalColors | null, dark: boolean) => void;

export const tauriTerminalSink: TerminalSink = (colors, dark) => {
  if (!ipc.inTauri()) return;
  void ipc.setTerminalTheme(colors, dark).catch((e: unknown) => console.warn("[chappa-ai] terminal theme", e));
};

/**
 * Keeps the applied look in step with the settings, the catalogue and,
 * under "Follow system", the OS: a change of any of them re-applies live.
 */
export class Appearance {
  private input: LookInput = { theme: "dark", density: "comfortable", themeName: "" };
  private catalog: ThemeCatalog = EMPTY_CATALOG;
  private query: MediaQueryList | null = null;
  /** What was last published, so a notification that changed nothing
   *  visible does not rewrite the token sheet (a full restyle) or repaint
   *  every terminal. */
  private appliedSheet = "";
  private appliedTerminal = "";
  private current: Look | null = null;
  private readonly onSystem = (): void => this.apply();
  private readonly win: (Window & typeof globalThis) | undefined;
  private readonly terminal: TerminalSink;

  constructor(
    win: (Window & typeof globalThis) | undefined = typeof window === "undefined" ? undefined : window,
    terminal: TerminalSink = () => {},
  ) {
    this.win = win;
    this.terminal = terminal;
    try {
      this.query = this.win?.matchMedia?.("(prefers-color-scheme: light)") ?? null;
    } catch {
      this.query = null;
    }
    this.query?.addEventListener?.("change", this.onSystem);
  }

  /** The base currently drawn. */
  get base(): ThemeBase {
    return this.look.base;
  }

  /** The look currently drawn. */
  get look(): Look {
    return this.current ?? resolveLook(this.input, this.catalog, this.query?.matches === true);
  }

  set(theme: unknown, density: unknown, themeName = ""): void {
    this.input = { theme, density, themeName };
    this.apply();
  }

  setCatalog(catalog: ThemeCatalog): void {
    this.catalog = catalog;
    this.apply();
  }

  apply(): void {
    const look = resolveLook(this.input, this.catalog, this.query?.matches === true);
    this.current = look;
    const sheet = JSON.stringify([look.base, look.density, look.tokens, look.icons]);
    if (sheet !== this.appliedSheet) {
      this.appliedSheet = sheet;
      applyAppearance(look.base, look.density, look.tokens, this.win?.document, look.icons);
    }
    const term = JSON.stringify([look.terminal, look.base]);
    if (term !== this.appliedTerminal) {
      this.appliedTerminal = term;
      setTermLook(termLookFor(look));
      this.terminal(look.terminal, look.base === "dark");
    }
  }

  dispose(): void {
    this.query?.removeEventListener?.("change", this.onSystem);
  }
}
