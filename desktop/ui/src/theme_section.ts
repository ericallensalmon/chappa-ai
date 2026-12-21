// Settings ▸ Appearance: the theme files. Pick a theme (the built-in ones,
// the build's default, the person's own files), see it in a preview, see
// why a file is not offered, import a Windows Terminal or iTerm2 colour
// scheme, open the themes folder. Picking applies at once; a saved edit to
// a theme file shows at once too (the folder is watched).
//
// Also the build's branding card for the About tab.

import {
  activeTheme,
  changedSincePick,
  describeChanges,
  freeThemeName,
  pickLoses,
  pickedId,
  resolveLook,
  settingsForPick,
  themeCatalog as defaultCatalog,
  themeWithChanges,
  type Branding,
  type ThemeCatalogStore,
} from "./appearance";
import { choiceDialog, promptDialog } from "./dialog";
import { defaultSettings, type Settings, type SettingsStore } from "./settings";
import { COMFORTABLE, TERMINAL_DARK, builtinTheme, resolveTokens, systemBase } from "./theme";
import { parseThemeFile } from "./theme_file";
import { HINT_CSS, SELECT_CSS, SMALL_BTN_CSS, settingsRow, settingsSection } from "./settings_widgets";

export interface ThemeSectionOptions {
  settings: SettingsStore;
  catalog?: ThemeCatalogStore;
  /** Whether the OS is set to light (for "Follow system" in the preview). */
  systemLight?: () => boolean;
}

const SWATCH_CSS =
  "display:inline-block;width:18px;height:18px;border-radius:var(--ui-radius-sm);" +
  "border:1px solid var(--ui-border-subtle);box-sizing:border-box;";
const ERROR_CSS = "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-danger);white-space:pre-wrap;padding:2px 0;";

/** The surface and status tokens the preview shows. */
const PREVIEW_TOKENS = ["bg", "bg-rail", "text", "text-muted", "accent", "ok", "warn", "danger"];

export class ThemeSection {
  readonly element: HTMLDivElement;
  private readonly settings: SettingsStore;
  private readonly catalog: ThemeCatalogStore;
  private readonly systemLight: () => boolean;
  private readonly select: HTMLSelectElement;
  private readonly preview: HTMLDivElement;
  private readonly errors: HTMLDivElement;
  private readonly note: HTMLSpanElement;
  private readonly folder: HTMLDivElement;
  private last: Settings | null = null;
  private unsubscribe: (() => void) | null = null;

  constructor(opts: ThemeSectionOptions) {
    this.settings = opts.settings;
    this.catalog = opts.catalog ?? defaultCatalog;
    this.systemLight = opts.systemLight ?? (() => systemBase() === "light");
    const section = settingsSection(
      "Theme file",
      {
        line: "A theme file sets the app's colours, the terminal palette, fonts and icons.",
        details: "Security prompts and banners keep their own fixed colours under every theme.",
      },
    );
    this.element = section.element;

    this.select = document.createElement("select");
    this.select.style.cssText = SELECT_CSS;
    this.select.dataset.setting = "themeName";
    this.select.addEventListener("change", () => void this.pick(this.select.value));
    section.card.appendChild(
      settingsRow("Theme", this.select, "Built-in uses Dark, Light or Follow system as chosen above."),
    );

    this.preview = document.createElement("div");
    this.preview.dataset.role = "themePreview";
    this.preview.style.cssText = "display:flex;flex-direction:column;gap:6px;";
    section.card.appendChild(settingsRow("Preview", this.preview));

    this.errors = document.createElement("div");
    this.errors.dataset.role = "themeErrors";
    section.card.appendChild(this.errors);

    const importBtn = document.createElement("button");
    importBtn.type = "button";
    importBtn.textContent = "Import colour scheme…";
    importBtn.style.cssText = SMALL_BTN_CSS;
    importBtn.dataset.action = "importScheme";
    importBtn.addEventListener("click", () => void this.importScheme());
    const openBtn = document.createElement("button");
    openBtn.type = "button";
    openBtn.textContent = "Open themes folder";
    openBtn.style.cssText = `${SMALL_BTN_CSS}margin-left:6px;`;
    openBtn.dataset.action = "openThemesFolder";
    openBtn.addEventListener("click", () => {
      this.note.textContent = "";
      void this.catalog.openFolder().catch((e: unknown) => {
        this.note.textContent = e instanceof Error ? e.message : String(e);
      });
    });
    this.note = document.createElement("span");
    this.note.dataset.role = "themeNote";
    this.note.style.cssText = "margin-left:8px;color:var(--ui-text-muted);font-size:var(--ui-size-small);";
    const buttons = document.createElement("div");
    buttons.append(importBtn, openBtn, this.note);
    section.card.appendChild(
      settingsRow(
        "Theme files",
        buttons,
        {
          line: "Import makes a theme file from a Windows Terminal or iTerm2 colour scheme.",
          details:
            "A Windows Terminal scheme is a .json file, an iTerm2 one an .itermcolors file. Edits to a theme file " +
            "show as soon as it is saved.",
        },
      ),
    );
    this.folder = document.createElement("div");
    this.folder.style.cssText = HINT_CSS;
    this.folder.dataset.role = "themesDir";
    section.card.appendChild(this.folder);
  }

  activate(): void {
    if (!this.unsubscribe) this.unsubscribe = this.catalog.subscribe(() => this.render());
    void this.catalog.reload();
  }

  deactivate(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
  }

  sync(s: Settings): void {
    this.last = s;
    this.render();
  }

  dispose(): void {
    this.deactivate();
  }

  /**
   * Switch to theme `id`. A pick copies the theme's density and terminal
   * font into the settings; when that would overwrite values the person
   * changed since picking the active theme, they choose first: save them as
   * a new theme file, discard them, or cancel (nothing changes). Nothing is
   * lost without a choice.
   */
  private async pick(id: string): Promise<void> {
    const catalog = this.catalog.get();
    const entry = id === "builtin" ? null : id === "app" ? catalog.app : catalog.user.find((e) => e.id === id);
    const patch = { themeName: id, ...settingsForPick(entry?.theme ?? null) };
    const s = this.settings.get();
    const active = activeTheme(s.themeName, catalog);
    const changed = changedSincePick(s, active.entry?.theme ?? null, defaultSettings());
    if (pickLoses(changed, patch)) {
      const answer = await choiceDialog(
        `You've changed ${describeChanges(changed)} since picking ${active.label}.`,
        { label: "Cancel", value: "cancel" as const },
        [
          { label: "Discard", value: "discard" as const },
          { label: "Save as theme file…", value: "save" as const },
        ],
      );
      if (answer === "cancel" || (answer === "save" && !(await this.saveChanges(active, changed)))) {
        this.render();
        return;
      }
    }
    await this.settings.update(patch);
  }

  /** Save the active theme plus `changed` as a new theme file under a name
   *  the person gives; false (and why, in the note) when nothing was saved. */
  private async saveChanges(
    active: ReturnType<typeof activeTheme>,
    changed: ReturnType<typeof changedSincePick>,
  ): Promise<boolean> {
    this.note.textContent = "";
    const typed = await promptDialog("Name the new theme file", {
      value: `${active.label} (mine)`,
      okLabel: "Save",
    });
    const wanted = typed?.trim() ?? "";
    if (!wanted) return false;
    const catalog = this.catalog.get();
    const name = freeThemeName(wanted, catalog);
    const base = resolveLook(this.settings.get(), catalog, this.systemLight()).base;
    const text = themeWithChanges(active.entry, base, name, changed);
    const parsed = parseThemeFile(text);
    if (!parsed.theme) {
      this.note.textContent = `Not saved: ${parsed.errors.join("; ")}`;
      return false;
    }
    try {
      const saved = await this.catalog.saveTheme(name, text);
      this.note.textContent = `Saved as ${saved.replace(/^user:/, "")}.`;
      return true;
    } catch (e) {
      this.note.textContent = `Not saved: ${e instanceof Error ? e.message : String(e)}`;
      return false;
    }
  }

  private async importScheme(): Promise<void> {
    this.note.textContent = "";
    try {
      const { saved, errors } = await this.catalog.importScheme();
      if (errors.length) this.note.textContent = errors.join("; ");
      else if (saved.length) this.note.textContent = `Imported ${saved.length === 1 ? "1 theme" : `${saved.length} themes`}.`;
      if (saved.length) await this.pick(saved[0]);
    } catch (e) {
      this.note.textContent = e instanceof Error ? e.message : String(e);
    }
  }

  private render(): void {
    const s = this.last ?? this.settings.get();
    const catalog = this.catalog.get();
    const options: Array<[string, string, boolean]> = [["builtin", "Built-in", true]];
    if (catalog.app) options.push(["app", `${catalog.app.label} (default)`, catalog.app.theme !== null]);
    for (const e of catalog.user) options.push([e.id, e.theme ? e.label : `${e.file ?? e.label} (not valid)`, e.theme !== null]);
    this.select.replaceChildren(
      ...options.map(([value, label, ok]) => {
        const opt = document.createElement("option");
        opt.value = value;
        opt.textContent = label;
        opt.disabled = !ok;
        return opt;
      }),
    );
    const picked = pickedId(s.themeName, catalog);
    // A stored name whose file is gone still shows, so the person sees what
    // is set (and the error below says why it is not drawn).
    if (!options.some(([v]) => v === picked)) {
      const opt = document.createElement("option");
      opt.value = picked;
      opt.textContent = `${picked.replace(/^user:/, "")} (missing)`;
      opt.disabled = true;
      this.select.appendChild(opt);
    }
    this.select.value = picked;

    const look = resolveLook(s, catalog, this.systemLight());
    this.renderPreview(look.base, look.tokens, look.terminal ?? TERMINAL_DARK);

    const lines: string[] = [];
    if (look.error) lines.push(`Not applied, showing Dark: ${look.error}`);
    for (const e of [catalog.app, ...catalog.user]) {
      if (e && !e.theme && e.id !== look.source) lines.push(`${e.file ?? e.label}: ${e.errors.join("; ")}`);
    }
    this.errors.replaceChildren(
      ...lines.map((text) => {
        const line = document.createElement("div");
        line.style.cssText = ERROR_CSS;
        line.textContent = text;
        return line;
      }),
    );
    this.folder.textContent = catalog.themesDir ? `Theme files live in ${catalog.themesDir}` : "";
  }

  private renderPreview(base: "dark" | "light", overrides: Record<string, string>, terminal: typeof TERMINAL_DARK): void {
    const merged = { ...builtinTheme(base), ...COMFORTABLE, ...overrides };
    const ui = document.createElement("div");
    ui.style.cssText = "display:flex;flex-wrap:wrap;gap:4px;align-items:center;";
    for (const name of PREVIEW_TOKENS) {
      const sw = document.createElement("span");
      sw.style.cssText = SWATCH_CSS;
      sw.style.background = resolveTokens(`var(--ui-${name})`, merged);
      sw.title = name;
      sw.dataset.token = name;
      ui.appendChild(sw);
    }
    const term = document.createElement("div");
    term.dataset.role = "terminalPreview";
    term.style.cssText =
      "display:flex;gap:2px;align-items:center;padding:4px 6px;border-radius:var(--ui-radius-sm);" +
      "font:var(--ui-size-small) var(--ui-font-mono);";
    term.style.background = terminal.background;
    term.style.color = terminal.foreground;
    const sample = document.createElement("span");
    sample.textContent = "Aa";
    sample.style.marginRight = "6px";
    term.appendChild(sample);
    terminal.ansi.forEach((c, i) => {
      const sw = document.createElement("span");
      sw.style.cssText = "display:inline-block;width:10px;height:14px;";
      sw.style.background = c;
      sw.dataset.ansi = String(i);
      term.appendChild(sw);
    });
    this.preview.replaceChildren(ui, term);
  }
}

/** The build's name and logo for the About tab; hidden for the app's own
 *  identity. The logo is the build-time embedded `data:` image. */
export class BrandingCard {
  readonly element: HTMLDivElement;
  private readonly body: HTMLDivElement;
  private unsubscribe: (() => void) | null;

  constructor(catalog: ThemeCatalogStore = defaultCatalog) {
    const section = settingsSection("About this build");
    this.element = section.element;
    this.element.dataset.role = "branding";
    this.body = document.createElement("div");
    this.body.style.cssText = "display:flex;align-items:center;gap:10px;padding:6px 0;";
    section.card.appendChild(this.body);
    this.unsubscribe = catalog.subscribe((c) => this.render(c.branding));
    this.render(catalog.get().branding);
  }

  render(b: Branding): void {
    const shown = b.name !== null || b.logo !== null;
    this.element.style.display = shown ? "" : "none";
    this.body.replaceChildren();
    if (!shown) return;
    if (b.logo && b.logo.startsWith("data:image/")) {
      const img = document.createElement("img");
      img.dataset.role = "brandLogo";
      img.alt = "";
      img.src = b.logo;
      img.style.cssText = "width:40px;height:40px;object-fit:contain;";
      this.body.appendChild(img);
    }
    const name = document.createElement("div");
    name.dataset.role = "brandName";
    name.style.cssText = "font:600 var(--ui-size-title) var(--ui-font-sans);color:var(--ui-text-strong);";
    name.textContent = b.name ?? "";
    this.body.appendChild(name);
  }

  dispose(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
  }
}

