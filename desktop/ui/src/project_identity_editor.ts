// How a project is shown: its display name, badge initials and badge colour,
// with a live preview of the badge. One editor, built by both the
// Edit-project page and the Settings ▸ Projects rows, so the two places offer
// the same fields with the same rules and can never drift apart. Each host
// lays the pieces out its own way (a settings row there, a dense line here);
// the editor owns the controls, the commits and the preview.
//
// The editor holds no project state. It reads the current values through
// `read()` and writes through the host's callbacks, which run the app's own
// rename and identity flows (validation, repaint). After a write it re-reads,
// so a refused change visibly snaps back.

import { MAX_INITIALS, PROJECT_COLORS, deriveInitials, projectBadge, type ProjectColor } from "./project_badge";
import { INPUT_CSS } from "./settings_widgets";

/** What the editor shows: the name plus the stored badge overrides (null
 *  when that half is derived from the name). */
export interface ProjectIdentityInfo {
  name: string;
  initials: string | null;
  color: string | null;
}

export interface ProjectIdentityEditorOptions {
  /** The project's current values, or null once it is gone. */
  read: () => ProjectIdentityInfo | null;
  /** Apply a rename; rejects on a refused one. */
  rename: (name: string) => Promise<void>;
  /** Persist the badge identity; a null half clears that override. */
  setIdentity: (initials: string | null, color: string | null) => void | Promise<void>;
  /** An extra class on every colour swatch, for the host's own styling. */
  swatchClass?: string;
  /** Swatch diameter in px. */
  swatchSize?: number;
  /** Names the colour group for assistive tech ("Badge colour for …"). */
  colorLabel?: string;
}

const swatchCss = (size: number): string =>
  `flex:none;width:${size}px;height:${size}px;border-radius:50%;border:2px solid transparent;cursor:pointer;padding:0;` +
  "display:inline-flex;align-items:center;justify-content:center;font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);";

export class ProjectIdentityEditor {
  /** The display-name field (commits on Enter/blur). */
  readonly nameInput: HTMLInputElement;
  /** The initials field (commits on Enter/blur; blank derives them). */
  readonly initialsInput: HTMLInputElement;
  /** The colour swatches: "from the name" (∅) first, then the palette. */
  readonly colorField: HTMLDivElement;
  /** The live badge preview: follows what is typed before it is saved. */
  readonly preview: HTMLSpanElement;

  private readonly opts: ProjectIdentityEditorOptions;
  private readonly swatches = new Map<ProjectColor | "auto", HTMLButtonElement>();

  constructor(opts: ProjectIdentityEditorOptions) {
    this.opts = opts;

    this.nameInput = document.createElement("input");
    this.nameInput.type = "text";
    this.nameInput.spellcheck = false;
    this.nameInput.style.cssText = `${INPUT_CSS}width:220px;max-width:100%;box-sizing:border-box;`;
    this.nameInput.dataset.field = "name";
    this.nameInput.setAttribute("aria-label", "Display name");
    this.nameInput.addEventListener("input", () => this.paintPreview());
    this.nameInput.addEventListener("change", () => this.commitName());

    this.initialsInput = document.createElement("input");
    this.initialsInput.type = "text";
    this.initialsInput.maxLength = MAX_INITIALS;
    this.initialsInput.spellcheck = false;
    this.initialsInput.style.cssText = `${INPUT_CSS}width:68px;text-align:center;text-transform:uppercase;`;
    this.initialsInput.dataset.field = "initials";
    this.initialsInput.setAttribute("aria-label", "Badge initials");
    this.initialsInput.addEventListener("input", () => this.paintPreview());
    this.initialsInput.addEventListener("change", () => void this.commitIdentity());

    this.colorField = document.createElement("div");
    this.colorField.style.cssText = "display:flex;flex-wrap:wrap;align-items:center;gap:4px;";
    this.colorField.setAttribute("role", "radiogroup");
    this.colorField.setAttribute("aria-label", opts.colorLabel ?? "Badge colour");
    this.colorField.dataset.field = "color";
    const css = swatchCss(opts.swatchSize ?? 22);
    const swatch = (key: ProjectColor | "auto", title: string, bg: string, glyph = ""): void => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = `chappa-identity-color${opts.swatchClass ? ` ${opts.swatchClass}` : ""}`;
      b.dataset.color = key;
      b.title = title;
      b.setAttribute("role", "radio");
      b.setAttribute("aria-label", title);
      b.textContent = glyph;
      b.style.cssText = `${css}background:${bg};`;
      b.addEventListener("click", () => void this.commitIdentity(key));
      this.colorField.appendChild(b);
      this.swatches.set(key, b);
    };
    swatch("auto", "Colour from the name", "var(--ui-bg-control)", "∅");
    for (const c of PROJECT_COLORS) swatch(c.key, c.label, c.bg);

    this.preview = document.createElement("span");
    this.preview.dataset.role = "badge-preview";
    this.preview.style.cssText = "display:inline-flex;";

    this.sync();
  }

  /** Push the current values into every control. A field being typed in
   *  keeps its text. Returns false when the project is gone. */
  sync(): boolean {
    const info = this.opts.read();
    if (!info) return false;
    if (document.activeElement !== this.nameInput) this.nameInput.value = info.name;
    if (document.activeElement !== this.initialsInput) this.initialsInput.value = info.initials ?? "";
    this.paintPreview(info);
    return true;
  }

  /** Repaint the swatch selection, the initials placeholder and the badge
   *  from the stored values overlaid with whatever is typed right now. */
  private paintPreview(info: ProjectIdentityInfo | null = this.opts.read()): void {
    if (!info) return;
    const typedName = this.nameInput.value.trim();
    const name = typedName === "" ? info.name : typedName;
    const typedInitials = this.initialsInput.value.trim().toUpperCase();
    this.initialsInput.placeholder = deriveInitials(name);
    const chosen = info.color ?? "auto";
    for (const [key, b] of this.swatches) {
      const on = key === chosen;
      b.setAttribute("aria-checked", String(on));
      b.style.borderColor = on ? "var(--ui-text-strong)" : "transparent";
    }
    const badge = projectBadge({ name, initials: typedInitials === "" ? null : typedInitials, color: info.color });
    badge.dataset.role = "badge";
    this.preview.replaceChildren(badge);
  }

  private commitName(): void {
    const info = this.opts.read();
    if (!info) return;
    const typed = this.nameInput.value.trim();
    if (typed === "" || typed === info.name) {
      // Blank is a refusal (the store refuses it too); unchanged is a no-op.
      this.nameInput.value = info.name;
      this.paintPreview(info);
      return;
    }
    this.opts.rename(typed).then(
      () => this.sync(),
      () => {
        const cur = this.opts.read();
        if (cur) this.nameInput.value = cur.name;
        this.paintPreview(cur);
      },
    );
  }

  /** Write the badge identity: the typed initials (blank → derived) and
   *  either the swatch just clicked or the colour already stored. */
  private async commitIdentity(color?: ProjectColor | "auto"): Promise<void> {
    const info = this.opts.read();
    if (!info) return;
    const typed = this.initialsInput.value.trim().toUpperCase();
    const initials = typed === "" ? null : typed;
    const nextColor = color === undefined ? info.color : color === "auto" ? null : color;
    if (initials === info.initials && nextColor === info.color) return;
    let refused = false;
    await Promise.resolve(this.opts.setIdentity(initials, nextColor)).catch(() => {
      refused = true;
    });
    // A refused write puts the stored initials back in the field.
    if (refused) {
      const cur = this.opts.read();
      if (cur) this.initialsInput.value = cur.initials ?? "";
    }
    this.sync();
  }
}
