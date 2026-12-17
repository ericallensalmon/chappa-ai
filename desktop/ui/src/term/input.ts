// KeyboardEvent -> semantic KeyEventDto capture.
//
// A hidden focused `<textarea>` overlay owns focus so the browser hands us
// keydown/paste/composition events; every keydown becomes a semantic
// `KeyEventDto` (the terminal-mode-aware encoding happens Rust-side in
// term-core keys.rs), pastes and IME commits arrive as `paste(text)`, and
// mouse/wheel events on the terminal element become `MouseEventDto` +
// scrollback `scroll(delta)` calls.
//
// Shortcut policy: a small allowlist is kept local — F11/F12 stay with the
// browser and copy-with-a-selection are
// app-level — everything else goes to the terminal. Mod is the platform's
// app modifier (../platform.ts): Cmd on macOS, where every Cmd chord stays
// with the app or the system and every Ctrl chord reaches the terminal;
// Ctrl elsewhere. Off macOS there are two SETTINGS-GATED app shortcuts (both
// default ON, read LIVE from the settings store by the controller — the
// pane's toggle changes an open panel's behavior without a rebuild): Ctrl+V
// pastes the clipboard (OFF = today's 0x16 passthrough) and Ctrl+C becomes
// copy-only — a no-op without a selection, so 0x03 never reaches the pty
// (OFF = today's rule). Both are deliberate departures from terminal
// convention; the predicates below document the consequences.
//
// Mouse protocol: the frame header now carries the terminal's
// mouse/alt-screen modes (flags bits 1/2), so a mouse-capturing TUI (vim,
// htop) suppresses the local drag-selection and the wheel→scroll duplicate —
// only the mouse DTO goes to the app. Shift is the standard override that
// restores local selection/scroll.

import {
  MOD_ALT,
  MOD_CTRL,
  MOD_SHIFT,
  MOD_SUPER,
  type KeyDto,
  type KeyEventDto,
  type MouseEventDto,
  type SelectionKindDto,
  type SelectionOpDto,
  type SelectionSideDto,
} from "../ipc";
import { hasAppMod, isMac } from "../platform";

// Scroll wheel speed (1x…6x, default 3x) lives ENTIRELY outside
// this file: the multiplier is applied Rust-side in
// `term-core/src/keys.rs::alt_screen_wheel` (the encode paths), fed by
// `ActorConfig.wheel_speed` at spawn plus a live control on every open actor,
// and the user-facing knob is `Settings.scrollWheelSpeed` (src/settings.ts →
// `set_settings`). There is deliberately no TS constant to keep in lockstep —
// the declaration-only `WHEEL_TUI_MULTIPLIER` was removed, since no code
// path ever read it.

export interface InputControllerOptions {
  /** The terminal element mouse/wheel events are read from. */
  element: HTMLElement;
  /** The hidden textarea holding keyboard/paste/composition focus. */
  textarea: HTMLTextAreaElement;
  /** IME preview div; shown during composition and cleared on commit. */
  compose: HTMLElement;
  /** CSS px cell width/height. */
  cellW: () => number;
  cellH: () => number;
  /** Current grid size (for clamping mouse coordinates). */
  cols: () => number;
  rows: () => number;
  /** Cursor cell in viewport coords, for anchoring the IME preview. */
  cursorCell: () => { row: number; col: number } | null;
  onKey: (ev: KeyEventDto) => void;
  onPaste: (text: string) => void;
  onMouse: (ev: MouseEventDto) => void;
  /** Positive scrolls up into history (TermHandle::scroll semantics). */
  onScroll: (deltaLines: number) => void;
  onSelection: (op: SelectionOpDto) => void;
  onCopy: () => void;
  /** Cmd+A on macOS: select the whole buffer, scrollback included. */
  onSelectAll?: () => void;
  /** A left-button drag-selection just ended (mouseup). The panel's
   *  copy-on-select hook — it fires for a bare click too, since a
   *  click also starts and ends a selection; the copy path's
   *  skip-whitespace-only flag is what makes that harmless. */
  onSelectionEnd?: () => void;
  /** Whether a terminal selection is currently active (gates Ctrl/Cmd+C). */
  hasSelection: () => boolean;
  /** Whether the frame header says the TUI has captured the mouse (wire
   *  flags bit 1). Suppresses local drag-selection and the wheel→scroll
   *  duplicate unless Shift is held. */
  hasMouseCapture: () => boolean;
  /** Whether the frame header says the program has the alternate screen
   *  (wire flags bit 2). The history-scroll keys reach the program then.
   *  Omitted = never. */
  isAltScreen?: () => boolean;
  /** A history-scroll key ({@link scrollKeyAction}). Omitted = the keys go
   *  to the program as any other key. */
  onScrollKey?: (action: ScrollKeyAction) => void;
  /** The clipboard-key settings, read LIVE on every keydown so a
   *  pane toggle changes this panel's behavior without a rebuild (the same
   *  pattern as the copy-on-select UI half, which reads the store in
   *  `TerminalPanel.copyOnSelect`). Omitted = both ON (the defaults). */
  clipboardSettings?: () => { ctrlVPastes: boolean; ctrlCCopyOnly: boolean };
  /** `ctrl_v_pastes`: fetch the OS clipboard and push it through
   *  the EXISTING paste path (the same `paste(text)` route a textarea
   *  paste event uses — bracketed-paste handling stays Rust-side). */
  onClipboardPaste?: () => void;
  /** `option_as_meta` (macOS only), read LIVE on every keydown: Option+key
   *  sends Meta (ESC + the key) instead of the character Option types.
   *  Omitted = off, the default. */
  optionAsMeta?: () => boolean;
  /** Override the app-shortcut predicate (default: {@link isAppShortcut}). */
  shortcuts?: (e: KeyboardEvent, hasSelection: boolean) => boolean;
}

/** Modifier bits from a DOM event. */
export function modsFromEvent(
  e: Pick<KeyboardEvent, "shiftKey" | "altKey" | "ctrlKey" | "metaKey">,
): number {
  return (
    (e.shiftKey ? MOD_SHIFT : 0) |
    (e.altKey ? MOD_ALT : 0) |
    (e.ctrlKey ? MOD_CTRL : 0) |
    (e.metaKey ? MOD_SUPER : 0)
  );
}

const FUNCTION_KEY_RE = /^F(\d{1,2})$/;

/** How a key event is read. */
export interface KeyReadOptions {
  /** macOS: Option acts as Meta (see {@link optionMetaChar}). Ignored
   *  elsewhere, where Alt always is. */
  optionAsMeta?: boolean;
}

/**
 * Map a DOM KeyboardEvent to a semantic KeyEventDto. Returns null for events
 * the terminal must not see: bare modifier presses, unencodable keys
 * (F13+, PrintScreen…), IME-in-progress, and dead keys (left to composition).
 */
export function dtoFromKeyboardEvent(e: KeyboardEvent, opts: KeyReadOptions = {}): KeyEventDto | null {
  // keyCode 229 / "Process" mark a key the input method consumed, even when
  // the engine (WebKit) has already cleared `isComposing` for it.
  if (e.isComposing || e.keyCode === 229 || e.key === "Process") return null;
  const mods = modsFromEvent(e);
  const { key } = e;

  const named: Record<string, KeyDto> = {
    Enter: { kind: "enter" },
    Tab: { kind: "tab" },
    Backspace: { kind: "backspace" },
    Escape: { kind: "escape" },
    ArrowUp: { kind: "up" },
    ArrowDown: { kind: "down" },
    ArrowLeft: { kind: "left" },
    ArrowRight: { kind: "right" },
    Home: { kind: "home" },
    End: { kind: "end" },
    PageUp: { kind: "page_up" },
    PageDown: { kind: "page_down" },
    Insert: { kind: "insert" },
    Delete: { kind: "delete" },
  };
  if (key in named) return { key: named[key], mods };

  if (opts.optionAsMeta && isMac() && e.altKey && !e.metaKey) {
    // Option as Meta: the key itself with the Alt bit (ESC prefix), not the
    // character or dead key Option makes on the layout.
    const ch = optionMetaChar(e.code, e.shiftKey);
    if (ch) return { key: { kind: "char", ch }, mods };
  }

  const fn = FUNCTION_KEY_RE.exec(key);
  if (fn) {
    const n = Number(fn[1]);
    if (n >= 1 && n <= 12) return { key: { kind: "f", n }, mods };
    return null; // F13+: no mapping (Rust f_key returns None for them)
  }

  switch (key) {
    case "Shift":
    case "Control":
    case "Alt":
    case "Meta":
    case "AltGraph":
    case "CapsLock":
    case "NumLock":
    case "ScrollLock":
    case "PrintScreen":
    case "Pause":
    case "Dead":
    case "Unidentified":
    case "ContextMenu":
      return null;
  }

  if (key.length === 1) {
    if (isMac() && e.altKey && !e.ctrlKey && !e.metaKey && key.toLowerCase() !== baseChar(e.code)) {
      // macOS Option types characters (unless it is Meta, above) (Option+L is `@` on a German layout,
      // Option+2 is `€` on a British one): send what it typed, not an
      // Alt chord with an ESC in front of it.
      return { key: { kind: "char", ch: key }, mods: mods & ~MOD_ALT };
    }
    return { key: { kind: "char", ch: key }, mods };
  }
  return null;
}

/** Shifted and unshifted characters of the punctuation keys, by `code`. */
const PUNCTUATION_CODES: Record<string, [string, string]> = {
  Minus: ["-", "_"],
  Equal: ["=", "+"],
  BracketLeft: ["[", "{"],
  BracketRight: ["]", "}"],
  Backslash: ["\\", "|"],
  Semicolon: [";", ":"],
  Quote: ["'", '"'],
  Comma: [",", "<"],
  Period: [".", ">"],
  Slash: ["/", "?"],
  Backquote: ["`", "~"],
  Space: [" ", " "],
};
const SHIFTED_DIGITS = ")!@#$%^&*(";

/**
 * The character an Option chord sends when Option is Meta: the key's own
 * character by its position (`code`), as on a US keyboard, since the event
 * carries only what Option made of it. Shift gives the upper case or the
 * shifted symbol. "" for keys without one.
 */
export function optionMetaChar(code: string | undefined, shift: boolean): string {
  const base = baseChar(code);
  if (/^[a-z]$/.test(base)) return shift ? base.toUpperCase() : base;
  if (/^[0-9]$/.test(base)) return shift ? SHIFTED_DIGITS[Number(base)] : base;
  const punct = PUNCTUATION_CODES[code ?? ""];
  return punct ? punct[shift ? 1 : 0] : "";
}

/** The unshifted character a letter or digit key's `code` names ("KeyL" →
 *  "l", "Digit2" → "2"); "" for other keys. */
function baseChar(code: string | undefined): string {
  const m = /^(?:Key([A-Z])|Digit([0-9]))$/.exec(code ?? "");
  if (!m) return "";
  return (m[1] ?? m[2]).toLowerCase();
}

/**
 * Browser-reserved / app-level shortcuts that must NOT reach the terminal.
 * True → the controller keeps the event local (and the caller decides
 * whether to preventDefault). "Mod" is the app modifier (`hasAppMod`): Cmd
 * on macOS, Ctrl elsewhere. The split:
 * - F11/F12 stay with the browser (fullscreen/devtools) — no preventDefault.
 * - Copy while a selection exists → copy_selection: Ctrl/Cmd+C elsewhere,
 *   Cmd+C on macOS (where Ctrl+C is always the interrupt).
 * - Mod+Shift+D → debug HUD toggle (hud.ts).
 * - Mod+PgUp/PgDn → panel cycle, Mod+Shift+T → new shell, Mod+Shift+W
 *   (and Cmd+W on macOS) → close panel — the terminal never sees them.
 * - Mod+F → per-terminal search overlay, Mod+Alt+↑/↓ → prompt-mark nav
 * — the panel performs them.
 * The history-scroll keys (Shift+PgUp/PgDn/↑/↓/Home/End) are not listed
 * here: whether they are the app's depends on the screen, so the controller
 * checks {@link scrollKeyAction} first, with the frame's alt-screen bit.
 * Ctrl+arrows and Ctrl+Shift+arrows deliberately fall through to the
 * terminal (word movement in shells and editors, word-select in TUIs).
 *
 * macOS only ({@link macKeyAction}): Cmd+A selects everything, Cmd+V
 * pastes through the Edit menu, Cmd+C without a selection does nothing, and
 * every other Cmd chord (Cmd+Q, Cmd+H, Cmd+M, …) is left to the app menu and
 * the system. No Cmd chord reaches the terminal there, and no Ctrl chord is
 * taken from it.
 *
 * Clipboard keys elsewhere (settings, both default ON — see
 * {@link ClipboardShortcutSettings}); they do not apply on macOS:
 * - `ctrl_c_copy_only` on: the Ctrl+C reflex WITHOUT a selection is an
 *   app-level no-op — 0x03 never reaches the pty; stopping a process is a
 *   deliberate act on its rail row. With a selection the existing copy
 *   shortcut above still wins. OFF = today's rule (copy iff selection, else
 *   interrupt).
 * - `ctrl_v_pastes` on: Ctrl+V (no alt/shift/meta) is an app shortcut that
 *   pastes the clipboard through the existing paste path. OFF = today's
 *   passthrough (0x16 — vim's literal-next, etc.).
 *
 * Deliberate consequences (documented, not behavior): while `ctrl_v_pastes`
 * is on, ^V no longer reaches TUIs (vim literal-insert); while
 * `ctrl_c_copy_only` is on, ^C no longer reaches TUIs/agent CLIs — INCLUDING
 * their own cancel/exit gestures. Escape and the rail stop are the remaining
 * cancel paths.
 */
export interface ClipboardShortcutSettings {
  /** `ctrl_v_pastes`: Ctrl+V (no alt/shift/meta) pastes the clipboard. */
  ctrlVPastes: boolean;
  /** `ctrl_c_copy_only`: Ctrl+C without a selection is a no-op (0x03 never
   *  reaches the pty). */
  ctrlCCopyOnly: boolean;
}

/** The defaults: both ON. Deliberate — existing settings.json files
 *  must gain the behavior on upgrade, not keep the legacy passthrough. */
export const DEFAULT_CLIPBOARD_SHORTCUTS: ClipboardShortcutSettings = {
  ctrlVPastes: true,
  ctrlCCopyOnly: true,
};

export function isAppShortcut(
  e: KeyboardEvent,
  hasSelection: boolean,
  clipboard: ClipboardShortcutSettings = DEFAULT_CLIPBOARD_SHORTCUTS,
): boolean {
  if (e.key === "F11" || e.key === "F12") return true;
  if (isCopyShortcut(e, hasSelection)) return true;
  if (isMac()) {
    if (macKeyAction(e) !== null) return true;
  } else {
    if (clipboard.ctrlCCopyOnly && !hasSelection && isCtrlCCopyOnlyShortcut(e)) return true;
    if (clipboard.ctrlVPastes && isCtrlVPasteShortcut(e)) return true;
  }
  return isAppChord(e);
}

/** One of the app's own chords (search, mark nav, HUD, panel and
 *  project chords), which the app performs and the terminal never sees. */
export function isAppChord(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): boolean {
  return (
    isSearchShortcut(e) ||
    isMarkNavShortcut(e) ||
    isHudShortcut(e) ||
    isPanelShortcut(e) ||
    isProjectShortcut(e) ||
    navTabShortcut(e) !== null
  );
}

/**
 * The activity bar's tabs, in bar order: Cmd+1 … Cmd+5 on macOS, and
 * Ctrl+Shift+1 … Ctrl+Shift+5 elsewhere, so plain Ctrl+digit stays the
 * terminal's. The position (1-based), or null for any other key. Read from
 * the physical key when the event carries one: with Shift held (or on a
 * layout whose digit row types other characters) `key` is not the digit.
 */
export function navTabShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey"> & { code?: string },
): number | null {
  if (!hasAppMod(e) || e.altKey || e.shiftKey !== !isMac()) return null;
  const m = /^Digit([1-5])$/.exec(e.code ?? "") ?? /^([1-5])$/.exec(e.key);
  return m ? Number(m[1]) : null;
}

/**
 * What a Cmd chord does on macOS, or null when the key is not a Cmd chord
 * (or this is not macOS):
 * - `select-all`: Cmd+A selects the whole buffer, scrollback included.
 * - `paste-native`: Cmd+V is left to the Edit menu's Paste, which fires a
 *   paste event on the focused textarea; the controller's paste handler
 *   sends it. Reading the clipboard from script instead would make the
 *   webview ask for permission on every paste.
 * - `swallow`: Cmd+C without a selection — nothing to copy, nothing sent.
 * - `system`: any other Cmd chord (Cmd+Q, Cmd+H, Cmd+M, …), left to the app
 *   menu and the system untouched unless it is one of the app's own chords
 *   ({@link isAppChord}, Cmd+W among them), which the app performs.
 * Cmd+C with a selection is {@link isCopyShortcut}, checked first.
 */
export type MacKeyAction = "select-all" | "paste-native" | "swallow" | "system";

export function macKeyAction(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): MacKeyAction | null {
  if (!isMac() || !e.metaKey) return null;
  if (hasAppMod(e) && !e.altKey && !e.shiftKey) {
    const k = e.key.toLowerCase();
    if (k === "a") return "select-all";
    if (k === "v") return "paste-native";
    if (k === "c") return "swallow";
  }
  return "system";
}

/**
 * Mod+F — the search overlay. Recognized so the terminal never sees
 * it; the panel's document-level listener performs the open/refocus.
 */
export function isSearchShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): boolean {
  return hasAppMod(e) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "f";
}

/**
 * Mod+Alt+↑/↓ — prompt-mark navigation. Same reserved-for-the-panel
 * pattern as the search shortcut.
 */
export function isMarkNavShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): boolean {
  return (
    hasAppMod(e) &&
    e.altKey &&
    !e.shiftKey &&
    (e.key === "ArrowUp" || e.key === "ArrowDown")
  );
}

/**
 * The panel chords: Mod+PgUp/PgDn (cycle), Mod+Shift+T (new shell),
 * Mod+Shift+W (close active panel), and on macOS Cmd+W too, which there
 * closes the pane rather than the window (the menu bar's Close Pane carries
 * the same key). Ctrl+W elsewhere stays the terminal's (delete a word).
 * Recognized here so the terminal never sees them; the App listens on
 * window for the same combos to perform the action (same pattern as the HUD
 * and its Mod+Shift+D).
 */
export function isPanelShortcut(e: Pick<KeyboardEvent, "key" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey">): boolean {
  if (!hasAppMod(e) || e.altKey) return false;
  const k = e.key.toLowerCase();
  if (e.shiftKey) return k === "t" || k === "w";
  if (isMac() && k === "w") return true;
  return e.key === "PageUp" || e.key === "PageDown";
}

/**
 * The project chords:
 * Mod+Shift+S (start auto-starting), Mod+Shift+A (start all), Mod+Shift+P
 * (stop all).
 * Same shape as {@link isPanelShortcut} so the terminal never sees them; the
 * App listens on window for the same combos to perform the action.
 */
export function isProjectShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey">,
): boolean {
  if (!hasAppMod(e) || !e.shiftKey || e.altKey) return false;
  const k = e.key.toLowerCase();
  return k === "s" || k === "a" || k === "p";
}

/**
 * True for the HUD toggle specifically: Mod+Shift+D (no alt). Kept in
 * `isAppShortcut` so the terminal never sees it; the HUD listens for the same
 * combo on window (hud.ts) to flip its overlay.
 */
export function isHudShortcut(e: Pick<KeyboardEvent, "key" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey">): boolean {
  return hasAppMod(e) && e.shiftKey && !e.altKey && e.key.toLowerCase() === "d";
}

/**
 * The new-agent chord on a record pane: Mod+T (no shift/alt).
 */
export function isNewAgentShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey">,
): boolean {
  return hasAppMod(e) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "t";
}

/**
 * True for the copy shortcut specifically, with a selection: Cmd+C on
 * macOS (Ctrl+C stays the interrupt there), Ctrl/Cmd+C elsewhere.
 */
export function isCopyShortcut(e: KeyboardEvent, hasSelection: boolean): boolean {
  if (!hasSelection || e.altKey || e.key.toLowerCase() !== "c") return false;
  return isMac() ? hasAppMod(e) : e.ctrlKey || e.metaKey;
}

/**
 * The Ctrl+C reflex itself — Ctrl held, no Alt — that can encode a
 * raw 0x03. Shift/Meta variants are INCLUDED on purpose: with kitty
 * disambiguation off (a plain shell negotiates none), Ctrl+Shift+C and
 * Ctrl+Meta+C encode the SAME 0x03 byte, so a bare-Ctrl+C-only guard would
 * leave a keyboard-interrupt path and break the "0x03 never reaches the pty
 * while ON" contract. Alt is EXCLUDED: Alt+Ctrl+C carries an ESC prefix
 * (a different gesture) and Alt combos stay unchanged. Cmd-without-
 * Ctrl never sets the ctrl bit and so is untouched in both modes. The
 * controller turns this into a no-op only while `ctrlCCopyOnly` is on AND
 * no selection is active (with a selection, the copy shortcut wins), and
 * never on macOS.
 */
export function isCtrlCCopyOnlyShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): boolean {
  return e.ctrlKey && !e.altKey && e.key.toLowerCase() === "c";
}

/**
 * Ctrl+V with no alt/shift/meta — the paste-the-clipboard shortcut.
 * The setting is checked by the caller (it reads the live settings store,
 * exactly the way the copy-on-select UI half does); this predicate is the
 * pure modifier discipline. Cmd+V is NOT covered (on macOS it is the Edit
 * menu's paste) — this is about the Windows/Linux reflex — and Ctrl+Shift+V
 * / Alt variants reach the terminal untouched, as today.
 */
export function isCtrlVPasteShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): boolean {
  return (
    e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey && e.key.toLowerCase() === "v"
  );
}

/** What a history-scroll key does to the local scrollback view. */
export type ScrollKeyAction = "line_up" | "line_down" | "page_up" | "page_down" | "top" | "bottom";

const SCROLL_KEYS: Record<string, ScrollKeyAction> = {
  ArrowUp: "line_up",
  ArrowDown: "line_down",
  PageUp: "page_up",
  PageDown: "page_down",
  Home: "top",
  End: "bottom",
};

/**
 * Which history-scroll key an event is, if any. Shift with PgUp/PgDn
 * moves a page, with ↑/↓ a line, with Home/End to the top or bottom of
 * the scrollback. Shift alone, on every platform (macOS too, where Cmd
 * stays the app modifier). Null on the
 * alternate screen: a full-screen program (vim, htop, less) has no
 * scrollback to move and may bind these keys itself, so they reach it
 * encoded as today. Any other modifier keeps the key the program's
 * (Ctrl+Shift+arrows select words in editors).
 */
export function scrollKeyAction(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
  altScreen: boolean,
): ScrollKeyAction | null {
  if (altScreen || !e.shiftKey || e.ctrlKey || e.altKey || e.metaKey) return null;
  return SCROLL_KEYS[e.key] ?? null;
}

/**
 * Fractional wheel lines for one event, deltaMode-aware (0 pixels, 1 lines,
 * 2 pages). NOT rounded: precision trackpads deliver sub-cell deltas that
 * must accumulate (a lesson learned the hard way) — see `wheelQuanta`.
 */
export function rawWheelLines(e: WheelEvent, cellH: number, rows: number): number {
  switch (e.deltaMode) {
    case 1:
      return e.deltaY;
    case 2:
      return e.deltaY * rows;
    default:
      return e.deltaY / cellH;
  }
}

/** Accumulated wheel state: fractional lines carry their remainder forward. */
export interface WheelState {
  remainder: number;
}

/**
 * Push one event's fractional lines and return the whole-cell quanta to emit
 * (truncated toward zero), keeping the remainder in `state`. Sub-cell ticks
 * accumulate until they cross a whole cell — a trackpad must not fire one
 * scroll/mouse event per notch.
 */
export function wheelQuanta(state: WheelState, raw: number): number {
  state.remainder += raw;
  const q = Math.trunc(state.remainder);
  state.remainder -= q;
  // Math.trunc(-0.5) is -0; normalize so "no whole cell crossed" is always 0.
  return q === 0 ? 0 : q;
}

/**
 * The column under `x` (px from the left of the rows) and which half of
 * that cell the pointer is on. Left of the rows is the left half of column
 * 0 and right of them the right half of the last column, so a drag that
 * runs off either side takes the whole line.
 */
export function columnAndSide(
  x: number,
  cellW: number,
  cols: number,
): { col: number; side: SelectionSideDto } {
  if (!(cellW > 0) || cols <= 0 || x < 0) return { col: 0, side: "left" };
  const at = x / cellW;
  const col = Math.floor(at);
  if (col > cols - 1) return { col: cols - 1, side: "right" };
  return { col, side: at - col < 0.5 ? "left" : "right" };
}

/** How often a drag held past the pane's edge scrolls, in ms. */
export const AUTOSCROLL_TICK_MS = 50;
/** The most lines one auto-scroll tick moves, however far the pointer goes. */
export const AUTOSCROLL_MAX_LINES = 20;

/**
 * Lines one auto-scroll tick moves for a drag-selection whose pointer is at
 * `y` (client px), given the top and bottom of the terminal rows. Positive
 * scrolls up into history (the pointer is above the rows), negative down,
 * 0 while the pointer is inside. A thin band just inside each edge counts
 * as past it, so a pane flush against the screen edge (where the pointer
 * cannot go any further) still scrolls. The step grows by one line for
 * every row's height past the edge, up to {@link AUTOSCROLL_MAX_LINES}.
 */
export function autoScrollLines(y: number, top: number, bottom: number, cellH: number): number {
  if (!(cellH > 0) || bottom <= top) return 0;
  const band = cellH / 4;
  const step = (past: number): number =>
    Math.min(AUTOSCROLL_MAX_LINES, 1 + Math.floor(past / cellH));
  if (y < top + band) return step(top + band - y);
  if (y > bottom - band) return -step(y - (bottom - band));
  return 0;
}

/**
 * Quote one OS file path for pasting into a shell: double-quoted with inner
 * backslashes and double quotes escaped. Multiple paths are space-separated.
 */
export function quotePath(path: string): string {
  return `"${path.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
}

/** The paste payload for an OS file drop: every path quoted, space-separated. */
export function quotePaths(paths: string[]): string {
  return paths.map(quotePath).join(" ");
}

/** How long after a composition commits its echo keydown may still arrive. */
export const COMMIT_ECHO_MS = 50;

/**
 * Whether a keydown is the engine repeating a composition that just
 * committed. WebKit ends a dead-key composition (´ then a) with
 * `compositionend("á")` and only then fires the key that finished it, with
 * `isComposing` already false and `key` "a" or "á". The composition text is
 * sent at `compositionend`, so that keydown must not type the letter again.
 * Only an unmodified key naming the committed text or its base letter, right
 * after the commit, counts; a later key is the person typing.
 */
export function isCommitEcho(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "metaKey">,
  committed: string,
  elapsedMs: number,
): boolean {
  if (elapsedMs > COMMIT_ECHO_MS || e.ctrlKey || e.metaKey) return false;
  if (e.key === committed) return true;
  const base = committed.normalize("NFD").replace(/\p{M}+/gu, "");
  return base !== committed && e.key === base;
}

export class InputController {
  private readonly opts: InputControllerOptions;
  private readonly keydown: (e: KeyboardEvent) => void;
  private readonly paste: (e: ClipboardEvent) => void;
  private readonly compStart: () => void;
  private readonly compUpdate: (e: CompositionEvent) => void;
  private readonly compEnd: (e: CompositionEvent) => void;
  private readonly mouseDown: (e: MouseEvent) => void;
  private readonly mouseMove: (e: MouseEvent) => void;
  private readonly mouseUp: (e: MouseEvent) => void;
  private readonly wheel: (e: WheelEvent) => void;
  private readonly context: (e: MouseEvent) => void;
  private readonly dragover: (e: DragEvent) => void;
  private readonly drop: (e: DragEvent) => void;
  private readonly pointerDown: (e: PointerEvent) => void;
  private readonly pointerMove: (e: PointerEvent) => void;
  private readonly pointerEnd: () => void;
  private readonly windowBlur: () => void;

  private selecting = false;
  /** The pointer behind the press being handled, for pointer capture. */
  private pointerId: number | null = null;
  /** The drag's last pointer position (client px) and Shift state, read by
   *  the auto-scroll tick. */
  private dragPointer: { x: number; y: number; shift: boolean } | null = null;
  private autoScrollTimer: ReturnType<typeof setInterval> | null = null;
  private selKind: SelectionKindDto = "simple";
  /** The text the last composition committed and when (ms), until the next
   *  keydown reads it: see {@link isCommitEcho}. */
  private committed: { text: string; at: number } | null = null;
  private readonly wheelState: WheelState = { remainder: 0 };

  constructor(opts: InputControllerOptions) {
    this.opts = opts;

    this.keydown = (e) => this.onKeydown(e);
    this.paste = (e) => this.onPaste(e);
    this.compStart = () => this.onCompositionStart();
    this.compUpdate = (e) => this.onCompositionUpdate(e);
    this.compEnd = (e) => this.onCompositionEnd(e);
    this.mouseDown = (e) => this.onMouseDown(e);
    this.mouseMove = (e) => this.onMouseMove(e);
    this.mouseUp = (e) => this.onMouseUp(e);
    this.wheel = (e) => this.onWheel(e);
    this.context = (e) => e.preventDefault();
    this.dragover = (e) => e.preventDefault();
    this.drop = (e) => this.onDrop(e);
    this.pointerDown = (e) => {
      this.pointerId = typeof e.pointerId === "number" ? e.pointerId : null;
    };
    this.pointerMove = (e) => {
      if (this.selecting && (e.buttons & 1) !== 0) this.trackDrag(e);
    };
    this.pointerEnd = () => this.stopAutoScroll();
    this.windowBlur = () => this.stopAutoScroll();

    opts.textarea.addEventListener("keydown", this.keydown);
    opts.textarea.addEventListener("paste", this.paste);
    opts.textarea.addEventListener("compositionstart", this.compStart);
    opts.textarea.addEventListener("compositionupdate", this.compUpdate);
    opts.textarea.addEventListener("compositionend", this.compEnd);
    opts.element.addEventListener("mousedown", this.mouseDown);
    opts.element.addEventListener("mousemove", this.mouseMove);
    opts.element.addEventListener("mouseup", this.mouseUp);
    opts.element.addEventListener("wheel", this.wheel, { passive: false });
    opts.element.addEventListener("contextmenu", this.context);
    // OS file drops paste the dropped paths; both preventDefault so the
    // webview never navigates to the file: an easy regression to reintroduce,
    // so the guard is explicit.
    opts.element.addEventListener("dragover", this.dragover);
    opts.element.addEventListener("drop", this.drop);
    // Pointer events carry the drag while the pointer is outside the pane
    // (pointer capture routes them here); they only steer auto-scroll.
    opts.element.addEventListener("pointerdown", this.pointerDown);
    opts.element.addEventListener("pointermove", this.pointerMove);
    opts.element.addEventListener("pointerup", this.pointerEnd);
    opts.element.addEventListener("pointercancel", this.pointerEnd);
    opts.element.addEventListener("lostpointercapture", this.pointerEnd);
    window.addEventListener("blur", this.windowBlur);

    opts.compose.style.position = "absolute";
    opts.compose.style.visibility = "hidden";
    opts.compose.className = "chappa-compose";
  }

  destroy(): void {
    const { textarea, element } = this.opts;
    textarea.removeEventListener("keydown", this.keydown);
    textarea.removeEventListener("paste", this.paste);
    textarea.removeEventListener("compositionstart", this.compStart);
    textarea.removeEventListener("compositionupdate", this.compUpdate);
    textarea.removeEventListener("compositionend", this.compEnd);
    element.removeEventListener("mousedown", this.mouseDown);
    element.removeEventListener("mousemove", this.mouseMove);
    element.removeEventListener("mouseup", this.mouseUp);
    element.removeEventListener("wheel", this.wheel);
    element.removeEventListener("contextmenu", this.context);
    element.removeEventListener("dragover", this.dragover);
    element.removeEventListener("drop", this.drop);
    element.removeEventListener("pointerdown", this.pointerDown);
    element.removeEventListener("pointermove", this.pointerMove);
    element.removeEventListener("pointerup", this.pointerEnd);
    element.removeEventListener("pointercancel", this.pointerEnd);
    element.removeEventListener("lostpointercapture", this.pointerEnd);
    window.removeEventListener("blur", this.windowBlur);
    this.stopAutoScroll();
  }

  /** End a drag-selection in progress without finishing it (the pane is
   *  being hidden or switched away from): auto-scroll stops and later moves
   *  extend nothing. The selection made so far stays. */
  cancelDrag(): void {
    this.selecting = false;
    this.stopAutoScroll();
  }

  /** Whether a drag held past the pane's edge is scrolling it right now. */
  get autoScrolling(): boolean {
    return this.autoScrollTimer !== null;
  }

  /** Focus the hidden textarea (e.g. when the panel regains focus). */
  focus(): void {
    this.opts.textarea.focus();
  }

  private onKeydown(e: KeyboardEvent): void {
    const committed = this.committed;
    this.committed = null;
    if (committed && isCommitEcho(e, committed.text, Date.now() - committed.at)) {
      // Already sent by onCompositionEnd; typing it again would double it.
      e.preventDefault();
      return;
    }
    if (this.opts.onScrollKey && !e.isComposing) {
      const action = scrollKeyAction(e, this.opts.isAltScreen?.() ?? false);
      if (action) {
        // The local view moves; the program never sees the key.
        e.preventDefault();
        this.opts.onScrollKey(action);
        return;
      }
    }
    const hasSelection = this.opts.hasSelection();
    // The clipboard-key settings are read LIVE here (the pane's
    // toggle must change an open panel without a rebuild). Omitted options
    // stand for the defaults — both ON.
    const clipboard =
      this.opts.clipboardSettings?.() ?? DEFAULT_CLIPBOARD_SHORTCUTS;
    const isShortcut =
      this.opts.shortcuts?.(e, hasSelection) ??
      isAppShortcut(e, hasSelection, clipboard);
    if (isShortcut) {
      const mac = macKeyAction(e);
      if (isCopyShortcut(e, hasSelection)) {
        e.preventDefault();
        this.opts.onCopy();
      } else if (mac === "select-all") {
        e.preventDefault();
        this.opts.onSelectAll?.();
      } else if (mac === "paste-native") {
        // The Edit menu's Paste fires a paste event on this textarea;
        // `onPaste` sends it. Preventing the key would cancel that.
      } else if (mac === "swallow") {
        e.preventDefault();
      } else if (mac === "system" && !isAppChord(e)) {
        // Cmd+Q, Cmd+H, Cmd+M…: the app menu and the system act on these.
      } else if (!isMac() && clipboard.ctrlVPastes && isCtrlVPasteShortcut(e)) {
        // `ctrl_v_pastes`: pull the clipboard and push it through the
        // EXISTING paste path (the panel reads navigator.clipboard and calls
        // its `paste(text)` — bracketed-paste handling stays Rust-side).
        e.preventDefault();
        this.opts.onClipboardPaste?.();
      } else if (!isMac() && clipboard.ctrlCCopyOnly && !hasSelection && isCtrlCCopyOnlyShortcut(e)) {
        // `ctrl_c_copy_only`: the reflex ^C is a deliberate no-op —
        // 0x03 never reaches the pty; stopping a process is a deliberate act
        // on its rail row.
        e.preventDefault();
      } else if (e.key === "F11" || e.key === "F12") {
        // Browser keeps these; no preventDefault, no terminal.
      } else {
        e.preventDefault(); // an app chord: keep the caret put
      }
      return;
    }
    const dto = dtoFromKeyboardEvent(e, { optionAsMeta: this.opts.optionAsMeta?.() ?? false });
    if (!dto) return; // dead key / modifier / unknown: leave to the browser
    e.preventDefault();
    this.opts.onKey(dto);
  }

  private onPaste(e: ClipboardEvent): void {
    const text = e.clipboardData?.getData("text") ?? "";
    e.preventDefault();
    if (text) this.opts.onPaste(text);
  }

  private onCompositionStart(): void {
    this.committed = null;
    const { compose } = this.opts;
    compose.textContent = "";
    const cursor = this.opts.cursorCell();
    if (cursor) {
      compose.style.left = `${cursor.col * this.opts.cellW()}px`;
      compose.style.top = `${cursor.row * this.opts.cellH()}px`;
    } else {
      compose.style.left = "0px";
      compose.style.top = "0px";
    }
    compose.style.visibility = "visible";
  }

  private onCompositionUpdate(e: CompositionEvent): void {
    this.opts.compose.textContent = e.data ?? "";
  }

  private onCompositionEnd(e: CompositionEvent): void {
    this.opts.compose.style.visibility = "hidden";
    const text = e.data ?? "";
    this.committed = text ? { text, at: Date.now() } : null;
    if (text) this.opts.onPaste(text); // commit as paste: simpler + mode-correct
  }

  private cellFromEvent(e: MouseEvent): { row: number; col: number; side: SelectionSideDto } {
    const rect = this.opts.element.getBoundingClientRect();
    const { col, side } = columnAndSide(e.clientX - rect.left, this.opts.cellW(), this.opts.cols());
    const row = Math.floor((e.clientY - rect.top) / this.opts.cellH());
    return { col, side, row: clamp(row, 0, Math.max(0, this.opts.rows() - 1)) };
  }

  private onMouseDown(e: MouseEvent): void {
    // Reclaim keyboard focus for the hidden textarea: preventDefault below
    // suppresses the browser's native focus-on-click, so without this a
    // terminal that lost focus (devtools, another widget) is permanently
    // deaf to the keyboard — clicks LOOK like they focus it but don't.
    this.opts.textarea.focus();
    const { col, row, side } = this.cellFromEvent(e);
    // A mouse-capturing TUI (vim) owns the press; Shift is the standard
    // override that restores local selection.
    const captured = this.opts.hasMouseCapture() && !e.shiftKey;
    this.opts.onMouse({ kind: "press", button: e.button, col, row, mods: modsFromEvent(e) });
    if (e.button === 0 && !captured) {
      // Ctrl/Cmd+click is the link opener — never also a selection.
      const linkClick = (modsFromEvent(e) & (MOD_CTRL | MOD_SUPER)) !== 0;
      // e.detail is the click count (1/2/3) → simple/word/line selection.
      if (!linkClick) {
        this.selecting = true;
        this.selKind = e.detail >= 3 ? "lines" : e.detail === 2 ? "semantic" : "simple";
        this.opts.onSelection({ op: "start", point: { row, col }, side, kind: this.selKind });
        this.capturePointer();
      }
    }
    e.preventDefault();
  }

  private onMouseMove(e: MouseEvent): void {
    const { col, row, side } = this.cellFromEvent(e);
    if (this.opts.hasMouseCapture() && !e.shiftKey) {
      // TUI owns the drag: forward motion only, never a local selection op
      // (and never a local scroll, even if a drag began before it took the
      // mouse).
      this.stopAutoScroll();
      this.opts.onMouse({
        kind: (e.buttons & 1) !== 0 ? "drag" : "move",
        button: 0,
        col,
        row,
        mods: modsFromEvent(e),
      });
      return;
    }
    if ((e.buttons & 1) !== 0 && this.selecting) {
      this.opts.onMouse({ kind: "drag", button: 0, col, row, mods: modsFromEvent(e) });
      this.opts.onSelection({ op: "update", point: { row, col }, side, kind: this.selKind });
      this.trackDrag(e);
    } else {
      // The button came up somewhere we never heard about.
      this.stopAutoScroll();
      this.opts.onMouse({ kind: "move", button: 0, col, row, mods: modsFromEvent(e) });
    }
  }

  private onMouseUp(e: MouseEvent): void {
    const { col, row } = this.cellFromEvent(e);
    this.opts.onMouse({ kind: "release", button: e.button, col, row, mods: modsFromEvent(e) });
    if (e.button === 0) {
      const wasSelecting = this.selecting;
      this.selecting = false;
      this.stopAutoScroll();
      // Selection finished: the copy-on-select hook. Only when a local
      // selection was actually in progress — a mouse-capturing TUI owns the
      // drag and never started one.
      if (wasSelecting) this.opts.onSelectionEnd?.();
    }
  }

  /** Hold the pointer for the rest of a local drag-selection, so the drag
   *  keeps arriving here when it leaves the pane or the window. Released
   *  by the browser when the button comes up. */
  private capturePointer(): void {
    if (this.pointerId === null) return;
    try {
      this.opts.element.setPointerCapture?.(this.pointerId);
    } catch {
      // The pointer is already gone (released before the press reached us).
    }
  }

  /** The drag moved: remember where, and start or stop auto-scroll by
   *  whether the pointer is past the top or bottom of the rows. */
  private trackDrag(e: MouseEvent): void {
    this.dragPointer = { x: e.clientX, y: e.clientY, shift: e.shiftKey };
    if (this.autoScrollStep() === 0) {
      this.stopAutoScroll();
    } else if (this.autoScrollTimer === null) {
      this.autoScrollTimer = setInterval(() => this.autoScrollTick(), AUTOSCROLL_TICK_MS);
    }
  }

  /** Lines the next tick scrolls: 0 when there is no local drag to scroll
   *  for, including when the program has mouse reporting on (the drag is
   *  the program's then, and only Shift takes it back). */
  private autoScrollStep(): number {
    const p = this.dragPointer;
    if (!p || !this.selecting) return 0;
    if (this.opts.hasMouseCapture() && !p.shift) return 0;
    const rows = this.opts.rows();
    if (rows <= 0) return 0;
    const top = this.opts.element.getBoundingClientRect().top;
    return autoScrollLines(p.y, top, top + rows * this.opts.cellH(), this.opts.cellH());
  }

  /** One tick: scroll toward the pointer and extend the selection to the
   *  edge row it scrolled into, at the pointer's column. */
  private autoScrollTick(): void {
    const lines = this.autoScrollStep();
    const p = this.dragPointer;
    if (lines === 0 || !p) {
      this.stopAutoScroll();
      return;
    }
    const rect = this.opts.element.getBoundingClientRect();
    const { col, side } = columnAndSide(p.x - rect.left, this.opts.cellW(), this.opts.cols());
    const row = lines > 0 ? 0 : Math.max(0, this.opts.rows() - 1);
    this.opts.onSelection({
      op: "scroll_update",
      delta: lines,
      point: { row, col },
      side,
      kind: this.selKind,
    });
  }

  private stopAutoScroll(): void {
    if (this.autoScrollTimer !== null) {
      clearInterval(this.autoScrollTimer);
      this.autoScrollTimer = null;
    }
  }

  private onWheel(e: WheelEvent): void {
    e.preventDefault();
    // Accumulate fractional/high-res deltas into whole-cell quanta BEFORE any
    // emit (scroll command or mouse DTO); sub-cell ticks carry their remainder.
    const raw = rawWheelLines(e, this.opts.cellH(), this.opts.rows());
    const quanta = wheelQuanta(this.wheelState, raw);
    if (quanta === 0) return;
    const captured = this.opts.hasMouseCapture() && !e.shiftKey;
    this.opts.onMouse({
      kind: quanta > 0 ? "wheel_down" : "wheel_up",
      button: 0,
      col: 0,
      row: 0,
      mods: modsFromEvent(e),
    });
    // Mouse-captured TUI (vim/htop): the wheel belongs to the app only —
    // ALSO scrolling scrollback locally is the known double-handling. Shift
    // is the override that restores local scroll.
    if (!captured) this.opts.onScroll(-quanta);
  }

  private onDrop(e: DragEvent): void {
    // One code path: dropped paths become a quoted paste payload through the
    // normal paste route (so the bracketed-paste guard applies). Never a
    // browser fallback — an easy regression to reintroduce, so it is
    // guarded explicitly.
    // NOTE: under Tauri's default drag-drop interception this handler never
    // fires (and HTML5 File objects carry no OS path in WebView2 anyway) —
    // the production route is App.handleFileDrop over `tauri://drag-drop`,
    // which uses the same quotePaths→paste path. This stays as the
    // suppress-navigation guard + fallback for interception-off configs.
    e.preventDefault();
    const files = e.dataTransfer?.files;
    if (!files || files.length === 0) return;
    const paths: string[] = [];
    for (const file of Array.from(files)) {
      const path = (file as File & { path?: string }).path;
      if (typeof path === "string" && path.length > 0) paths.push(path);
    }
    if (paths.length > 0) this.opts.onPaste(quotePaths(paths));
  }
}

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}
