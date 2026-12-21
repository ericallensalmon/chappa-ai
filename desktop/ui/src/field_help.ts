// The help of one form field or section: a short line that is always on
// screen, and the details (syntax, edge cases, what an empty value means)
// behind a small round button beside the label. Every settings page and form
// dialog uses this one control, so help looks, opens and closes the same
// everywhere.
//
// The button opens the details on hover, on keyboard focus and on click. A
// click keeps them open (a second one closes); otherwise they close when the
// pointer or the focus leaves. The details can be entered with the pointer
// and their text selected. Escape closes them and nothing else: the key is
// taken on the window, before the dialog or page around them sees it.
//
// All text is drawn as text, never as markup.

import { registerDismiss } from "./dismiss";

/** A field's help: the visible line, and optionally the details. */
export interface HelpText {
  line: string;
  details?: string;
}
export type Help = string | HelpText;

export const HELP_LINE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);line-height:1.45;overflow-wrap:anywhere;";

const SHEET = `
.chappa-help{flex:none;display:inline-flex;align-items:center;justify-content:center;box-sizing:border-box;width:16px;height:16px;margin:0;padding:0;border:1px solid var(--ui-border-strong);border-radius:50%;background:none;color:var(--ui-text-muted);font:600 var(--ui-size-micro) var(--ui-font-sans);line-height:1;cursor:help;}
.chappa-help::before{content:"i";}
.chappa-help:hover,.chappa-help[aria-expanded="true"]{border-color:var(--ui-accent);color:var(--ui-accent);}
.chappa-help:focus-visible{outline:1px solid var(--ui-accent);outline-offset:1px;}
.chappa-help-popup{position:fixed;z-index:10;box-sizing:border-box;width:max-content;max-width:min(420px,calc(100vw - 16px));max-height:calc(100vh - 16px);overflow-y:auto;padding:10px 12px;border:1px solid var(--ui-border-strong);border-radius:var(--ui-radius-md);background:var(--ui-bg-menu);box-shadow:0 8px 32px var(--ui-shadow-strong);color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-sans);line-height:1.5;white-space:pre-wrap;overflow-wrap:anywhere;user-select:text;-webkit-user-select:text;cursor:text;outline:none;}
`;

let injected = false;

function injectStyles(): void {
  if (injected) return;
  injected = true;
  const el = document.createElement("style");
  el.textContent = SHEET;
  document.head.appendChild(el);
}

/** Space kept to the window's edges, and between the button and the details. */
const EDGE = 8;
const GAP = 6;
/** How long the pointer may be on its way from the button to the details. */
const LEAVE_MS = 200;

/** Where details of `size` go for a button at `anchor`: under it, above it
 *  when there is no room below, and always inside the window. Pure. */
export function placeDetails(
  anchor: { left: number; top: number; bottom: number },
  size: { width: number; height: number },
  view: { width: number; height: number },
): { left: number; top: number } {
  const left = Math.max(EDGE, Math.min(anchor.left, view.width - size.width - EDGE));
  const below = anchor.bottom + GAP;
  const above = anchor.top - GAP - size.height;
  if (below + size.height + EDGE <= view.height) return { left, top: below };
  if (above >= EDGE) return { left, top: above };
  return { left, top: Math.max(EDGE, view.height - size.height - EDGE) };
}

let ids = 0;
/** The details on screen: opening one closes the other. */
let shown: FieldHelp | null = null;

export class FieldHelp {
  /** The visible line. It also holds the (hidden) details. */
  readonly element: HTMLDivElement;
  /** The details button, for beside the label; hidden without details. */
  readonly button: HTMLButtonElement;
  private readonly line: HTMLSpanElement;
  private readonly popup: HTMLDivElement;
  /** Opened by a click: stays until closed on purpose. */
  private pinned = false;
  private leaveTimer: ReturnType<typeof setTimeout> | null = null;
  private unbind: (() => void) | null = null;
  /** The button is getting the focus back after Escape: stay closed. */
  private quiet = false;

  constructor(label: string, help: Help, className = "") {
    injectStyles();
    const id = `chappa-help-${++ids}`;
    this.element = document.createElement("div");
    this.element.className = `chappa-help-line ${className}`.trim();
    this.element.style.cssText = HELP_LINE_CSS;
    this.line = document.createElement("span");
    this.line.id = `${id}-line`;
    this.line.dataset.role = "helpLine";
    this.popup = document.createElement("div");
    this.popup.id = id;
    this.popup.className = "chappa-help-popup";
    this.popup.setAttribute("role", "tooltip");
    // Focusable by a press only, so selecting its text does not count as
    // leaving the button.
    this.popup.tabIndex = -1;
    this.popup.hidden = true;
    this.element.append(this.line, this.popup);

    this.button = document.createElement("button");
    this.button.type = "button";
    this.button.className = "chappa-help";
    this.button.setAttribute("aria-label", `Details: ${label}`);
    this.button.setAttribute("aria-describedby", id);
    this.button.setAttribute("aria-expanded", "false");
    // In a dialog Enter presses this button instead of submitting the form.
    this.button.dataset.enterClicks = "true";

    this.button.addEventListener("click", () => {
      if (this.pinned) this.close();
      else this.open(true);
    });
    this.button.addEventListener("focus", () => {
      if (!this.quiet) this.open(false);
    });
    for (const el of [this.button, this.popup]) {
      el.addEventListener("mouseenter", () => {
        this.stopLeaving();
        if (el === this.button) this.open(false);
      });
      el.addEventListener("mouseleave", () => this.leave());
      el.addEventListener("focusout", (e) => {
        const to = (e as FocusEvent).relatedTarget;
        if (to instanceof Node && (this.popup.contains(to) || to === this.button)) return;
        this.close();
      });
    }
    this.set(help);
  }

  get isOpen(): boolean {
    return !this.popup.hidden;
  }

  /** Change the text (a field whose help follows another choice). */
  set(help: Help): void {
    const { line, details = "" } = typeof help === "string" ? { line: help } : help;
    this.line.textContent = line;
    this.popup.textContent = details;
    this.button.hidden = details === "";
    if (details === "") this.close();
    else if (this.isOpen) this.place();
  }

  /** Tie the visible line to the control it explains. */
  describe(control: HTMLElement): void {
    const target = control.matches("input,select,textarea,button,[role]")
      ? control
      : control.querySelector<HTMLElement>("input,select,textarea,[role]");
    target?.setAttribute("aria-describedby", this.line.id);
  }

  close(): void {
    this.stopLeaving();
    this.pinned = false;
    this.popup.hidden = true;
    this.button.setAttribute("aria-expanded", "false");
    this.unbind?.();
    this.unbind = null;
    if (shown === this) shown = null;
  }

  private open(pin: boolean): void {
    if (this.button.hidden) return;
    this.pinned ||= pin;
    if (this.isOpen) return;
    shown?.close();
    shown = this;
    this.popup.hidden = false;
    this.button.setAttribute("aria-expanded", "true");
    this.place();
    this.bind();
  }

  private bind(): void {
    const undismiss = registerDismiss({
      isOpen: () => this.isOpen,
      dismiss: () => this.close(),
      inside: [this.button, this.popup],
    });
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape" || e.isComposing) return;
      // The form was taken away with its details open: the key is not ours.
      const ours = this.button.isConnected;
      const inside = this.popup.contains(document.activeElement);
      this.close();
      if (!ours) return;
      if (inside) {
        this.quiet = true;
        this.button.focus();
        this.quiet = false;
      }
      e.preventDefault();
      e.stopImmediatePropagation();
    };
    const onMove = (e: Event): void => {
      if (!this.button.isConnected) this.close();
      else if (e.target !== this.popup) this.place();
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("scroll", onMove, true);
    window.addEventListener("resize", onMove);
    this.unbind = () => {
      undismiss();
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("scroll", onMove, true);
      window.removeEventListener("resize", onMove);
    };
  }

  private leave(): void {
    if (this.pinned || document.activeElement === this.button || this.popup.contains(document.activeElement)) return;
    this.stopLeaving();
    this.leaveTimer = setTimeout(() => this.close(), LEAVE_MS);
  }

  private stopLeaving(): void {
    if (this.leaveTimer !== null) clearTimeout(this.leaveTimer);
    this.leaveTimer = null;
  }

  private place(): void {
    const at = placeDetails(this.button.getBoundingClientRect(), this.popup.getBoundingClientRect(), {
      width: window.innerWidth,
      height: window.innerHeight,
    });
    this.popup.style.left = `${at.left}px`;
    this.popup.style.top = `${at.top}px`;
  }
}

/** A label with its details button beside it. */
export function labelWithHelp(label: HTMLElement, help: FieldHelp | null): HTMLDivElement {
  const head = document.createElement("div");
  head.className = "chappa-help-label";
  head.style.cssText = "display:flex;align-items:center;gap:6px;min-width:0;";
  label.style.minWidth = "0";
  head.appendChild(label);
  if (help) head.appendChild(help.button);
  return head;
}
