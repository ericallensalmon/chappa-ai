// An editable list of command line arguments: one row per argument, so it is
// clear where one ends and the next begins, with "Edit as text" for a box
// that holds one argument per line (to paste everything at once).
//
// What is stored is never reinterpreted: a value that belongs to an option
// is only indented under it, and a stored argument the text box could not
// hold (with a line break in it, or empty) is kept as it is and keeps the
// list from being shown as text.

import { INPUT_CSS, SMALL_BTN_CSS } from "./settings_widgets";

/** One line of text as an argument; "" = no argument. */
export type CleanArg = (line: string) => string;

const SHEET = `
.chappa-args{display:flex;flex-direction:column;gap:6px;flex:1 1 240px;min-width:0;}
.chappa-args-rows{display:flex;flex-direction:column;gap:4px;min-width:0;}
.chappa-args-row{display:flex;align-items:flex-start;gap:4px;min-width:0;}
.chappa-args-row.chappa-args-value{padding-left:18px;}
.chappa-args-cell{flex:1 1 auto;min-width:0;display:grid;grid-template-columns:minmax(0,1fr);}
/* The copy of the text behind the box gives the row the height it needs. */
.chappa-args-cell::after{content:attr(data-value) " ";visibility:hidden;border:1px solid transparent;padding:4px 7px;}
.chappa-args-cell::after,.chappa-args-cell > textarea{grid-area:1 / 1;box-sizing:border-box;width:100%;min-width:0;margin:0;font:var(--ui-size-small) var(--ui-font-mono);line-height:1.45;white-space:pre-wrap;overflow-wrap:anywhere;}
.chappa-args-cell > textarea{resize:none;overflow:hidden;}
.chappa-args-row button:disabled,.chappa-args-foot button:disabled{opacity:.4;cursor:default;}
.chappa-args-foot{display:flex;flex-wrap:wrap;gap:6px;}
.chappa-args-note{font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-warn);overflow-wrap:anywhere;}
.chappa-args-note:empty{display:none;}
`;

let injected = false;

function injectStyles(): void {
  if (injected) return;
  injected = true;
  const el = document.createElement("style");
  el.textContent = SHEET;
  document.head.appendChild(el);
}

/** The lines of a text box or a paste as arguments, blank ones dropped. */
export function argLines(text: string, clean: CleanArg): string[] {
  return text
    .split(/\r\n|\r|\n/)
    .map(clean)
    .filter((a) => a !== "");
}

/** Whether `arg` reads as the value of the option before it (`--settings`
 *  then a path). Only for the indent: both stay arguments of their own. */
export function readsAsValue(previous: string | undefined, arg: string): boolean {
  return previous !== undefined && /^--?[^-=\s][^=\s]*$/.test(previous) && arg !== "" && !arg.startsWith("-");
}

interface Row {
  element: HTMLDivElement;
  cell: HTMLDivElement;
  input: HTMLTextAreaElement;
  up: HTMLButtonElement;
  down: HTMLButtonElement;
  remove: HTMLButtonElement;
  /** The argument as stored, and what the box made of it: a box changes
   *  line endings, so an untouched row gives back the stored one. */
  stored: string | null;
  shown: string;
}

export interface ArgListOptions {
  /** The setting's name: the text box's `data-field`. */
  field: string;
  /** What the list is, for a screen reader. */
  label: string;
  value: readonly string[];
  /** Shown in an empty row and an empty text box. */
  example: string;
  /** How a typed line becomes an argument. */
  clean?: CleanArg;
}

export class ArgList {
  readonly element: HTMLDivElement;
  private readonly text: HTMLTextAreaElement;
  private readonly list: HTMLDivElement;
  private readonly add: HTMLButtonElement;
  private readonly mode: HTMLButtonElement;
  private readonly note: HTMLDivElement;
  private readonly clean: CleanArg;
  private rows: Row[] = [];
  /** The text the rows last put in the text box. A box that differs was
   *  edited itself and is the newer of the two. */
  private mirrored = "";
  private asText = false;
  private disabled = false;

  constructor(private readonly opts: ArgListOptions) {
    injectStyles();
    this.clean = opts.clean ?? ((a) => a);
    this.element = document.createElement("div");
    this.element.className = "chappa-args";
    this.element.setAttribute("role", "group");
    this.element.setAttribute("aria-label", opts.label);

    this.list = document.createElement("div");
    this.list.className = "chappa-args-rows";
    this.list.setAttribute("role", "list");

    this.text = document.createElement("textarea");
    this.text.dataset.field = opts.field;
    this.text.spellcheck = false;
    this.text.placeholder = `one argument per line, e.g. ${opts.example}`;
    this.text.setAttribute("aria-label", `${opts.label}, one per line`);
    this.text.style.cssText = `${INPUT_CSS}width:100%;box-sizing:border-box;resize:vertical;`;

    this.add = this.button("Add argument", "addArg", () => this.insert(this.rows.length, [""]));
    this.mode = this.button("Edit as text", "argsMode", () => this.toggle());
    const foot = document.createElement("div");
    foot.className = "chappa-args-foot";
    foot.append(this.add, this.mode);

    this.note = document.createElement("div");
    this.note.className = "chappa-args-note";
    this.note.setAttribute("role", "status");

    this.element.append(this.list, this.text, foot, this.note);
    this.rows = opts.value.map((a) => this.row(a, a));
    this.sync();
    this.show();
  }

  /** The arguments, from whichever of the list and the text was edited
   *  last. */
  value(): string[] {
    return this.text.value === this.mirrored ? this.fromRows() : argLines(this.text.value, this.clean);
  }

  setDisabled(disabled: boolean): void {
    this.disabled = disabled;
    this.show();
  }

  private button(text: string, action: string, run: () => void): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = text;
    b.style.cssText = SMALL_BTN_CSS;
    b.dataset.action = action;
    b.addEventListener("click", run);
    return b;
  }

  private argOf(row: Row): string {
    if (row.stored !== null && row.input.value === row.shown) return row.stored;
    return this.clean(row.input.value);
  }

  /** The rows' arguments; a row left blank is none, unless an empty one was
   *  stored there. */
  private fromRows(): string[] {
    return this.rows.filter((r) => !this.isBlank(r)).map((r) => this.argOf(r));
  }

  private isBlank(row: Row): boolean {
    return this.argOf(row) === "" && !(row.stored === "" && row.input.value === "");
  }

  private row(value: string, stored: string | null): Row {
    const element = document.createElement("div");
    element.className = "chappa-args-row";
    element.setAttribute("role", "listitem");
    const cell = document.createElement("div");
    cell.className = "chappa-args-cell";
    const input = document.createElement("textarea");
    input.rows = 1;
    input.spellcheck = false;
    input.style.cssText = `${INPUT_CSS}line-height:1.45;`;
    input.placeholder = stored === "" ? "(empty argument)" : `e.g. ${this.opts.example}`;
    input.value = value;
    cell.appendChild(input);
    const row: Row = {
      element,
      cell,
      input,
      up: this.button("↑", "argUp", () => this.move(row, -1, "up")),
      down: this.button("↓", "argDown", () => this.move(row, 1, "down")),
      remove: this.button("×", "removeArg", () => this.drop(row)),
      stored,
      shown: input.value,
    };
    input.addEventListener("input", () => this.sync());
    input.addEventListener("keydown", (e) => this.onKey(e, row));
    input.addEventListener("paste", (e) => this.onPaste(e, row));
    element.append(cell, row.up, row.down, row.remove);
    return row;
  }

  /** Enter goes on to a new argument; Shift+Enter is a line break inside
   *  this one. Alt+Up and Alt+Down move it. */
  private onKey(e: KeyboardEvent, row: Row): void {
    if (e.isComposing) return;
    if (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault();
      e.stopPropagation();
      if (row.input.value !== "") this.insert(this.rows.indexOf(row) + 1, [""]);
    } else if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      e.preventDefault();
      this.move(row, e.key === "ArrowUp" ? -1 : 1, "input");
    }
  }

  /** Several lines become a row each. They take this row's place when it is
   *  empty or all selected, and follow it otherwise. */
  private onPaste(e: ClipboardEvent, row: Row): void {
    const text = e.clipboardData?.getData("text/plain") ?? "";
    if (!/[\r\n]/.test(text)) return;
    e.preventDefault();
    const args = argLines(text, this.clean);
    if (args.length === 0) return;
    const { input } = row;
    if (args.length === 1) {
      // One copied line with its line end: ordinary text at the cursor.
      input.setRangeText(args[0], input.selectionStart, input.selectionEnd, "end");
      this.sync();
      return;
    }
    const at = this.rows.indexOf(row);
    const replaced = input.selectionEnd - input.selectionStart === input.value.length;
    if (replaced) this.take(row);
    this.insert(replaced ? at : at + 1, args);
  }

  /** New rows at `at`, the cursor at the end of the last. */
  private insert(at: number, args: readonly string[]): void {
    const added = args.map((a) => this.row(a, null));
    this.rows.splice(at, 0, ...added);
    this.sync();
    this.show();
    const last = added[added.length - 1].input;
    last.focus();
    last.setSelectionRange(last.value.length, last.value.length);
  }

  private take(row: Row): void {
    this.rows.splice(this.rows.indexOf(row), 1);
  }

  /** Remove a row; the focus goes to the one that took its place, the one
   *  before it, or the Add button. */
  private drop(row: Row): void {
    const at = this.rows.indexOf(row);
    this.take(row);
    this.sync();
    this.show();
    (this.rows[at] ?? this.rows[at - 1])?.input.focus();
    if (this.rows.length === 0) this.add.focus();
  }

  /** Move a row one place, keeping the focus on what moved it (or on its
   *  other arrow once it cannot go further). */
  private move(row: Row, by: 1 | -1, focus: "up" | "down" | "input"): void {
    const from = this.rows.indexOf(row);
    const to = from + by;
    if (to < 0 || to >= this.rows.length) return;
    this.rows.splice(from, 1);
    this.rows.splice(to, 0, row);
    this.sync();
    this.show();
    const target = row[focus];
    if (target instanceof HTMLButtonElement && target.disabled) (focus === "up" ? row.down : row.up).focus();
    else target.focus();
  }

  /** The rows changed: the text box follows, and what is drawn about each
   *  row (its height, its indent). */
  private sync(): void {
    this.text.value = this.fromRows().join("\n");
    this.mirrored = this.text.value;
    this.note.textContent = "";
    this.rows.forEach((r, i) => {
      r.cell.dataset.value = r.input.value;
      r.element.classList.toggle("chappa-args-value", readsAsValue(this.rows[i - 1]?.input.value, r.input.value));
    });
  }

  private toggle(): void {
    if (this.asText) {
      // An untouched text leaves the rows, and what they hold, alone.
      if (this.text.value !== this.mirrored) {
        this.rows = argLines(this.text.value, this.clean).map((a) => this.row(a, null));
      }
    } else if (this.text.value === this.mirrored) {
      const args = this.fromRows();
      const at = args.findIndex((a) => a === "" || /[\r\n]/.test(a));
      if (at >= 0) {
        const why = args[at] === "" ? "is empty" : "contains a line break";
        this.note.textContent =
          `Argument ${at + 1} ${why}, so the list cannot be shown as one argument per line. ` +
          "Change or remove that argument first.";
        return;
      }
      this.rows = this.rows.filter((r) => !this.isBlank(r));
    }
    this.asText = !this.asText;
    if (!this.asText) this.sync();
    this.show();
    if (this.asText) this.text.focus();
    else this.mode.focus();
  }

  /** Put the rows and the view that is on into the page. */
  private show(): void {
    this.list.replaceChildren(...this.rows.map((r) => r.element));
    this.rows.forEach((r, i) => {
      const n = i + 1;
      r.input.setAttribute("aria-label", `${this.opts.label}, argument ${n}`);
      r.up.setAttribute("aria-label", `Move argument ${n} up`);
      r.down.setAttribute("aria-label", `Move argument ${n} down`);
      r.remove.setAttribute("aria-label", `Remove argument ${n}`);
      r.input.disabled = this.disabled;
      r.up.disabled = this.disabled || i === 0;
      r.down.disabled = this.disabled || i === this.rows.length - 1;
      r.remove.disabled = this.disabled;
    });
    this.list.hidden = this.asText;
    this.add.hidden = this.asText;
    this.text.hidden = !this.asText;
    this.text.rows = Math.max(3, Math.min(10, this.rows.length + 1));
    this.mode.textContent = this.asText ? "Edit as list" : "Edit as text";
    this.text.disabled = this.disabled;
    this.add.disabled = this.disabled;
    this.mode.disabled = this.disabled;
  }
}
