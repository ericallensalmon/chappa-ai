// The settings pane's shared building blocks: a titled SECTION whose rows sit
// in one bordered card, and a ROW that carries its title on the left, the
// control on the right and one line of help under both. Every tab (and the
// sections that live in their own modules) composes these, so the pane reads
// as one system instead of three styles of row. The form dialogs have their
// own row here, with the same help and the same dividers.
//
// Help is one short line; anything more goes into the details behind the
// button beside the label (see field_help).
//
// Nothing in a row may be wider than the row: text and controls may shrink
// (`min-width:0`), never exceed it (`max-width:100%`), and wrap.
//
// Styles are inline where a test needs to observe them without a layout
// engine (jsdom resolves inline styles only); the sibling divider between
// rows and the hover/active states come from one injected stylesheet, since
// `:first-child` and `:hover` cannot be expressed inline.

import { FieldHelp, HELP_LINE_CSS, labelWithHelp, type Help } from "./field_help";

export const INPUT_CSS =
  "background:var(--ui-bg);color:var(--ui-text);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:4px 7px;" +
  "font:var(--ui-size-small) var(--ui-font-mono);outline:none;min-width:0;";
export const SELECT_CSS =
  "background:var(--ui-bg-control);color:var(--ui-text);border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);padding:5px 8px;" +
  "font:var(--ui-size-body) var(--ui-font-sans);outline:none;";
export const SMALL_BTN_CSS =
  "flex:none;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);" +
  "font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;padding:3px 8px;";
export const CHECKBOX_CSS = "flex:none;width:16px;height:16px;margin:0;accent-color:var(--ui-accent);";
export const HINT_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);line-height:1.45;padding:2px 0 6px;";

const SECTION_CSS = "padding:26px 0 4px;";
const SECTION_LABEL_CSS =
  "font:600 var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-secondary);letter-spacing:.06em;text-transform:uppercase;padding-bottom:2px;";
const CARD_CSS = "border:1px solid var(--ui-divider);border-radius:var(--ui-radius-lg);background:var(--ui-bg-rail);overflow:hidden;";
// `flex-wrap` + the text block's basis is the label-overlap guard: the text
// owns a stable 240px basis, the control right-aligns via margin-left:auto,
// and a control too wide for the remainder (the 9-option line-height picker)
// wraps to its own line rather than sliding over the words.
const ROW_CSS = "display:flex;align-items:center;flex-wrap:wrap;gap:8px 16px;padding:12px 16px;";
const ROW_TEXT_CSS = "flex:1 1 240px;min-width:0;display:flex;flex-direction:column;gap:3px;";
const ROW_TITLE_CSS = "font:var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";
const ROW_CONTROL_CSS = "flex:0 1 auto;min-width:0;max-width:100%;margin-left:auto;display:flex;align-items:center;";
/** A full-width line of a row, under its title and control. */
const ROW_LINE_CSS = "flex:1 1 100%;min-width:0;";
const BLOCK_CSS = "padding:10px 16px 12px;";

const SHEET = `
.chappa-settings-row + .chappa-settings-row,
.chappa-settings-block + .chappa-settings-row,
.chappa-settings-row + .chappa-settings-block,
.chappa-settings-block + .chappa-settings-block,
.chappa-settings-block + .chappa-settings-group,
.chappa-settings-row + .chappa-settings-group,
.chappa-settings-group + .chappa-settings-block,
.chappa-settings-group + .chappa-settings-row{border-top:1px solid var(--ui-border);}
.chappa-settings-note:empty{display:none;}
/* The form dialogs' rows. The display lives here, not inline, so hiding a
   row and showing it again brings its layout back. */
.chappa-form-row{display:flex;flex-wrap:wrap;align-items:center;gap:4px 10px;padding:9px 0;}
.chappa-form-row > *{min-width:0;max-width:100%;}
.chappa-form-row input,.chappa-form-row textarea,.chappa-form-row select,
.chappa-settings-row input,.chappa-settings-row textarea,.chappa-settings-row select{box-sizing:border-box;max-width:100%;}
.chappa-form-row + .chappa-form-row{border-top:1px solid var(--ui-border);}
.chappa-form-section{margin-top:12px;padding:14px 0 4px;border-top:2px solid var(--ui-border-emphasis);}
.chappa-form-field + .chappa-form-field{border-top:1px solid var(--ui-border);padding-top:12px;}
.chappa-settings-close:hover{color:var(--ui-text);}
/* Colours live here, not inline, so the selected state can win. */
.chappa-settings-tab{background:none;color:var(--ui-text-muted);}
.chappa-settings-tab:hover{color:var(--ui-text);}
.chappa-settings-tab[aria-selected="true"]{background:var(--ui-bg-selected);color:var(--ui-text-strong);box-shadow:inset 0 -2px 0 var(--ui-accent);}
.chappa-settings-tab:focus-visible{outline:1px solid var(--ui-accent);outline-offset:1px;}
`;

let injected = false;

/** Append the settings stylesheet once per document. */
export function injectSettingsStyles(): void {
  if (injected || typeof document === "undefined") return;
  injected = true;
  const el = document.createElement("style");
  el.textContent = SHEET;
  document.head.appendChild(el);
}

/** Unique-id source for the `<label for>` associations (a pane can be built
 *  more than once per document in tests). */
let rowIds = 0;

export interface SettingsSection {
  /** The whole section: label, optional description, card. */
  element: HTMLDivElement;
  /** The card the rows go into. */
  card: HTMLDivElement;
}

/** A titled section: uppercase label, optional one line of help, and the
 *  card that holds its rows. */
export function settingsSection(label: string, help?: Help): SettingsSection {
  injectSettingsStyles();
  const element = document.createElement("div");
  element.className = "chappa-settings-section";
  element.style.cssText = SECTION_CSS;
  const head = document.createElement("div");
  head.className = "chappa-settings-section-label";
  head.style.cssText = SECTION_LABEL_CSS;
  head.textContent = label;
  if (help) {
    const about = new FieldHelp(label, help);
    about.element.style.paddingBottom = "10px";
    element.append(labelWithHelp(head, about), about.element);
  } else {
    element.appendChild(head);
  }
  const card = document.createElement("div");
  card.className = "chappa-settings-card";
  card.style.cssText = CARD_CSS;
  element.appendChild(card);
  return { element, card };
}

/**
 * One setting: title (+ details button) on the left, the control on the
 * right, the help line under both, so its width does not depend on the
 * control's. A row whose help changes passes its own {@link FieldHelp}. The
 * title is a `<label for=…>` (never a wrapping `<label>`: a
 * wrapper forwards its click to the first labelable descendant, which for
 * the segmented pickers and the font-size stepper would silently press their
 * first BUTTON — clicking the words "Scroll wheel speed" would set 1x).
 */
export function settingsRow(label: string, control: HTMLElement, help?: Help | FieldHelp): HTMLDivElement {
  injectSettingsStyles();
  const row = document.createElement("div");
  row.className = "chappa-settings-row";
  row.style.cssText = ROW_CSS;
  const text = document.createElement("div");
  text.className = "chappa-settings-row-text";
  text.style.cssText = ROW_TEXT_CSS;
  const title = document.createElement("label");
  title.style.cssText = ROW_TITLE_CSS;
  title.textContent = label;
  if (!control.id) control.id = `chappa-set-${++rowIds}`;
  title.htmlFor = control.id;
  const about = help === undefined ? null : help instanceof FieldHelp ? help : new FieldHelp(label, help);
  text.appendChild(labelWithHelp(title, about));
  const slot = document.createElement("div");
  slot.style.cssText = ROW_CONTROL_CSS;
  slot.appendChild(control);
  row.append(text, slot);
  if (about) attachHelp(row, about, control);
  return row;
}

/** Put the help line under a row's label and control. */
function attachHelp(row: HTMLElement, about: FieldHelp, control: HTMLElement): void {
  about.element.style.cssText = HELP_LINE_CSS + ROW_LINE_CSS;
  about.describe(control);
  row.appendChild(about.element);
}

/** A status line of a row, under its help: takes no room while empty. */
export function rowNote(): HTMLDivElement {
  const note = document.createElement("div");
  note.className = "chappa-settings-note";
  note.style.cssText = HELP_LINE_CSS + ROW_LINE_CSS;
  return note;
}

/** Rows that show and hide together, divided from what is around them like
 *  a row. */
export function settingsGroup(...rows: HTMLElement[]): HTMLDivElement {
  const group = document.createElement("div");
  group.className = "chappa-settings-group";
  group.append(...rows);
  return group;
}

/** A free-form card member (a list, an add line) with the row padding, so it
 *  sits flush with the rows around it and shares their divider. */
export function settingsBlock(...children: HTMLElement[]): HTMLDivElement {
  const block = document.createElement("div");
  block.className = "chappa-settings-block";
  block.style.cssText = BLOCK_CSS;
  block.append(...children);
  return block;
}

/** A muted explanatory line, for the places a row description cannot go. */
export function hint(text: string): HTMLDivElement {
  const el = document.createElement("div");
  el.style.cssText = HINT_CSS;
  el.textContent = text;
  return el;
}

/** Help that belongs to no single control: its name with the details button,
 *  and the line. */
export function helpNote(label: string, help: Help): HTMLDivElement {
  const el = document.createElement("div");
  const about = new FieldHelp(label, help);
  const title = document.createElement("span");
  title.style.cssText = ROW_TITLE_CSS;
  title.textContent = label;
  about.element.style.paddingTop = "3px";
  el.append(labelWithHelp(title, about), about.element);
  return el;
}

const FORM_LABEL_TEXT_CSS = "color:var(--ui-text-secondary);overflow-wrap:anywhere;";
const FORM_HEAD_CSS = "font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";

/** One field of a form dialog: label (+ details button), the control beside
 *  it, the help line under both. */
export function formRow(label: string, control: HTMLElement, help?: Help | FieldHelp): HTMLDivElement {
  injectSettingsStyles();
  const row = document.createElement("div");
  row.className = "chappa-form-row";
  const text = document.createElement("label");
  text.style.cssText = FORM_LABEL_TEXT_CSS;
  text.textContent = label;
  if (!control.id) control.id = `chappa-form-${++rowIds}`;
  text.htmlFor = control.id;
  const about = help === undefined ? null : help instanceof FieldHelp ? help : new FieldHelp(label, help);
  const head = labelWithHelp(text, about);
  head.style.flex = "0 0 140px";
  row.append(head, control);
  if (about) attachHelp(row, about, control);
  return row;
}

/** The heading that starts a new part of a form dialog, set off by a
 *  heavier line than the one between fields. */
export function formSection(label: string, help?: Help): HTMLDivElement {
  injectSettingsStyles();
  const el = document.createElement("div");
  el.className = "chappa-form-section";
  const title = document.createElement("div");
  title.style.cssText = FORM_HEAD_CSS;
  title.textContent = label;
  const about = help === undefined ? null : new FieldHelp(label, help);
  el.appendChild(labelWithHelp(title, about));
  if (about) el.appendChild(about.element);
  return el;
}

/** One field of a stacked form dialog (label above control), divided from
 *  the next. */
export function formField(...children: HTMLElement[]): HTMLDivElement {
  injectSettingsStyles();
  const el = document.createElement("div");
  el.className = "chappa-form-field";
  el.append(...children);
  return el;
}

/** A checkbox bound to one boolean setting key, committing on change. */
export function checkbox(): HTMLInputElement {
  const input = document.createElement("input");
  input.type = "checkbox";
  input.style.cssText = CHECKBOX_CSS;
  return input;
}
