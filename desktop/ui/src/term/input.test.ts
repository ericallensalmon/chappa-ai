// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  MOD_ALT,
  MOD_CTRL,
  MOD_SHIFT,
  MOD_SUPER,
  type KeyEventDto,
  type MouseEventDto,
  type SelectionOpDto,
} from "../ipc";
import {
  COMMIT_ECHO_MS,
  AUTOSCROLL_MAX_LINES,
  AUTOSCROLL_TICK_MS,
  InputController,
  DEFAULT_CLIPBOARD_SHORTCUTS,
  autoScrollLines,
  columnAndSide,
  dtoFromKeyboardEvent,
  isAppChord,
  isCommitEcho,
  isAppShortcut,
  isCopyShortcut,
  isCtrlCCopyOnlyShortcut,
  isCtrlVPasteShortcut,
  isHudShortcut,
  isMarkNavShortcut,
  isNewAgentShortcut,
  isPanelShortcut,
  isProjectShortcut,
  isSearchShortcut,
  macKeyAction,
  modsFromEvent,
  optionMetaChar,
  quotePath,
  quotePaths,
  rawWheelLines,
  scrollKeyAction,
  wheelQuanta,
  type InputControllerOptions,
  type ScrollKeyAction,
  type WheelState,
} from "./input";
import { setPlatform } from "../platform";

// --- pure mapping tables ---------------------------------------------------

describe("dtoFromKeyboardEvent", () => {
  const cases: Array<[Record<string, unknown>, KeyEventDto | null]> = [
    // Plain chars.
    [{ key: "a" }, { key: { kind: "char", ch: "a" }, mods: 0 }],
    [{ key: "A", shiftKey: true }, { key: { kind: "char", ch: "A" }, mods: MOD_SHIFT }],
    [{ key: " " }, { key: { kind: "char", ch: " " }, mods: 0 }],
    [{ key: "+" }, { key: { kind: "char", ch: "+" }, mods: 0 }],
    // Modifier combos.
    [{ key: "a", ctrlKey: true }, { key: { kind: "char", ch: "a" }, mods: MOD_CTRL }],
    [{ key: "a", altKey: true }, { key: { kind: "char", ch: "a" }, mods: MOD_ALT }],
    [{ key: "a", altKey: true, ctrlKey: true }, { key: { kind: "char", ch: "a" }, mods: MOD_ALT | MOD_CTRL }],
    [{ key: "a", metaKey: true }, { key: { kind: "char", ch: "a" }, mods: MOD_SUPER }],
    // Special keys.
    [{ key: "Enter" }, { key: { kind: "enter" }, mods: 0 }],
    [{ key: "Enter", altKey: true }, { key: { kind: "enter" }, mods: MOD_ALT }],
    [{ key: "Tab" }, { key: { kind: "tab" }, mods: 0 }],
    [{ key: "Backspace" }, { key: { kind: "backspace" }, mods: 0 }],
    [{ key: "Backspace", ctrlKey: true }, { key: { kind: "backspace" }, mods: MOD_CTRL }],
    [{ key: "Escape" }, { key: { kind: "escape" }, mods: 0 }],
    [{ key: "ArrowUp" }, { key: { kind: "up" }, mods: 0 }],
    [{ key: "ArrowDown" }, { key: { kind: "down" }, mods: 0 }],
    [{ key: "ArrowLeft" }, { key: { kind: "left" }, mods: 0 }],
    [{ key: "ArrowRight" }, { key: { kind: "right" }, mods: 0 }],
    // Ctrl+Shift+arrows reach the terminal (modifier form, not the allowlist).
    [
      { key: "ArrowLeft", ctrlKey: true, shiftKey: true },
      { key: { kind: "left" }, mods: MOD_CTRL | MOD_SHIFT },
    ],
    [
      { key: "ArrowRight", ctrlKey: true, shiftKey: true, altKey: true },
      { key: { kind: "right" }, mods: MOD_CTRL | MOD_SHIFT | MOD_ALT },
    ],
    [{ key: "Home" }, { key: { kind: "home" }, mods: 0 }],
    [{ key: "End" }, { key: { kind: "end" }, mods: 0 }],
    [{ key: "PageUp" }, { key: { kind: "page_up" }, mods: 0 }],
    [{ key: "PageDown" }, { key: { kind: "page_down" }, mods: 0 }],
    [{ key: "Insert" }, { key: { kind: "insert" }, mods: 0 }],
    [{ key: "Delete" }, { key: { kind: "delete" }, mods: 0 }],
    // Function keys.
    [{ key: "F1" }, { key: { kind: "f", n: 1 }, mods: 0 }],
    [{ key: "F5", shiftKey: true }, { key: { kind: "f", n: 5 }, mods: MOD_SHIFT }],
    [{ key: "F12" }, { key: { kind: "f", n: 12 }, mods: 0 }],
    // Unencodable / not terminal keys.
    [{ key: "F13" }, null],
    [{ key: "F24" }, null],
    [{ key: "Shift" }, null],
    [{ key: "Control" }, null],
    [{ key: "Alt" }, null],
    [{ key: "Meta" }, null],
    [{ key: "CapsLock" }, null],
    [{ key: "PrintScreen" }, null],
    [{ key: "Pause" }, null],
    [{ key: "Dead" }, null],
    [{ key: "Unidentified" }, null],
    [{ key: "ContextMenu" }, null],
    // IME in progress is left to composition.
    [{ key: "a", isComposing: true }, null],
    // A key the input method consumed, whatever isComposing says.
    [{ key: "a", keyCode: 229 }, null],
    [{ key: "Process" }, null],
  ];

  it.each(cases)("maps %o", (init, expected) => {
    const ev = new KeyboardEvent("keydown", init);
    expect(dtoFromKeyboardEvent(ev)).toEqual(expected);
  });
});

describe("modsFromEvent", () => {
  it("packs modifier bits in xterm order", () => {
    expect(
      modsFromEvent({ shiftKey: true, altKey: true, ctrlKey: true, metaKey: true }),
    ).toBe(MOD_SHIFT | MOD_ALT | MOD_CTRL | MOD_SUPER);
    expect(modsFromEvent({ shiftKey: false, altKey: false, ctrlKey: false, metaKey: false })).toBe(0);
  });
});

describe("app shortcut allowlist", () => {
  it("keeps F11/F12 for the browser", () => {
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "F11" }), false)).toBe(true);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "F12" }), true)).toBe(true);
  });

  it("gives every Ctrl-modified arrow, Ctrl+Alt+Shift included, to the terminal", () => {
    setPlatform("other");
    try {
      for (const key of ["ArrowLeft", "ArrowUp", "ArrowDown", "ArrowRight"]) {
        expect(isAppShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true }), false)).toBe(false);
        expect(
          isAppShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true, altKey: true, shiftKey: true }), false),
        ).toBe(false);
      }
      expect(
        isAppShortcut(new KeyboardEvent("keydown", { key: "ArrowLeft", ctrlKey: true, shiftKey: true }), false),
      ).toBe(false);
      // Real chords are unaffected: Ctrl+Alt+↑/↓ still jumps between prompts.
      expect(isAppShortcut(new KeyboardEvent("keydown", { key: "ArrowUp", ctrlKey: true, altKey: true }), false)).toBe(
        true,
      );
    } finally {
      setPlatform(null);
    }
  });

  it("does not treat Ctrl+arrow as an app chord on macOS", () => {
    setPlatform("mac");
    try {
      for (const key of ["ArrowLeft", "ArrowUp", "ArrowDown"]) {
        expect(isAppShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true }), false)).toBe(false);
        expect(
          isAppShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true, altKey: true, shiftKey: true }), false),
        ).toBe(false);
        // Cmd+arrow is no app chord either (the system keeps every Cmd chord).
        expect(isAppChord(new KeyboardEvent("keydown", { key, metaKey: true }))).toBe(false);
      }
    } finally {
      setPlatform(null);
    }
  });

  it("maps Ctrl/Cmd+C with a selection to copy (in both modes)", () => {
    expect(isCopyShortcut(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }), true)).toBe(true);
    expect(isCopyShortcut(new KeyboardEvent("keydown", { key: "c", metaKey: true }), true)).toBe(true);
    expect(isCopyShortcut(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }), false)).toBe(false);
    expect(isCopyShortcut(new KeyboardEvent("keydown", { key: "c" }), true)).toBe(false);
    // With a selection the copy shortcut wins with ctrlCCopyOnly on OR off —
    // the existing rule is unchanged in both modes.
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }), true)).toBe(true);
    expect(
      isAppShortcut(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }), true, {
        ctrlVPastes: false,
        ctrlCCopyOnly: false,
      }),
    ).toBe(true);
    // Default (setting ON, omitted flag): Ctrl+C WITHOUT a selection
    // is now an app-level no-op — the 0x03 passthrough is the OFF mode only.
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }), false)).toBe(true);
  });

  it("lets ordinary keys through", () => {
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "a" }), false)).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "Enter" }), false)).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "Escape", altKey: true }), false)).toBe(false);
  });

  it("reserves Ctrl+Shift+D for the debug HUD (never reaches the terminal)", () => {
    const ev = new KeyboardEvent("keydown", { key: "D", ctrlKey: true, shiftKey: true, cancelable: true, bubbles: true });
    expect(isAppShortcut(ev, false)).toBe(true);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "d", ctrlKey: true, shiftKey: true }), true)).toBe(true);
    // Alt/meta variants and bare 'd' are terminal keys.
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "d", ctrlKey: true, shiftKey: true, altKey: true }), false)).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "d", ctrlKey: true }), false)).toBe(false);
  });

  it("reserves the panel chords (Ctrl+PgUp/PgDn, Ctrl+Shift+T, Ctrl+Shift+W)", () => {
    // Cycle / new shell / close panel never reach the terminal.
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "PageUp", ctrlKey: true }))).toBe(true);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "PageDown", ctrlKey: true }))).toBe(true);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "t", ctrlKey: true, shiftKey: true }))).toBe(true);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "w", ctrlKey: true, shiftKey: true }))).toBe(true);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "PageUp", ctrlKey: true }), false)).toBe(true);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "T", ctrlKey: true, shiftKey: true }), false)).toBe(true);
    // Everything else still goes to the terminal:
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "PageUp" }))).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "PageUp", ctrlKey: true, altKey: true }))).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "PageUp", ctrlKey: true, shiftKey: true }))).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "t", ctrlKey: true }))).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "t", shiftKey: true }))).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "d", ctrlKey: true, shiftKey: true }))).toBe(false);
  });

  it("never forwards Ctrl+Shift+D from the controller", () => {
    const h = makeHarness();
    const ev = new KeyboardEvent("keydown", { key: "D", ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onKey.length).toBe(0);
    expect(ev.defaultPrevented).toBe(true);
  });

  it("reserves the project chords (Ctrl+Shift+S/A/P) for the app", () => {
    // Project-header keys: S start auto-starting,
    // A start all, P stop all. The terminal never sees them.
    for (const key of ["s", "S", "a", "A", "p", "P"]) {
      expect(isProjectShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true, shiftKey: true }))).toBe(true);
      expect(isAppShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true, shiftKey: true }), false)).toBe(true);
    }
    // Alt/meta variants, bare letters, and missing shift/ctrl go to the terminal.
    expect(isProjectShortcut(new KeyboardEvent("keydown", { key: "s", ctrlKey: true, shiftKey: true, altKey: true }))).toBe(false);
    expect(isProjectShortcut(new KeyboardEvent("keydown", { key: "s", ctrlKey: true, shiftKey: true, metaKey: true }))).toBe(false);
    expect(isProjectShortcut(new KeyboardEvent("keydown", { key: "s", ctrlKey: true }))).toBe(false);
    expect(isProjectShortcut(new KeyboardEvent("keydown", { key: "s", shiftKey: true }))).toBe(false);
    expect(isProjectShortcut(new KeyboardEvent("keydown", { key: "s" }))).toBe(false);
    expect(isProjectShortcut(new KeyboardEvent("keydown", { key: "d", ctrlKey: true, shiftKey: true }))).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "s", ctrlKey: true }), false)).toBe(false);
  });

  it("reserves Ctrl+F for the search overlay", () => {
    const ev = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, cancelable: true, bubbles: true });
    expect(isSearchShortcut(ev)).toBe(true);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "F", ctrlKey: true }), false)).toBe(true);
    // Alt/shift/meta variants and bare 'f' are terminal keys.
    expect(isSearchShortcut(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, altKey: true }))).toBe(false);
    expect(isSearchShortcut(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, shiftKey: true }))).toBe(false);
    expect(isSearchShortcut(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, metaKey: true }))).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "f" }), false)).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, altKey: true }), false)).toBe(false);
  });

  it("reserves Ctrl+Alt+↑/↓ for prompt-mark nav", () => {
    for (const key of ["ArrowUp", "ArrowDown"]) {
      expect(isMarkNavShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true, altKey: true }))).toBe(true);
      expect(isAppShortcut(new KeyboardEvent("keydown", { key, ctrlKey: true, altKey: true }), false)).toBe(true);
    }
    // Ctrl+↑ alone is not mark nav: it goes to the terminal.
    expect(isMarkNavShortcut(new KeyboardEvent("keydown", { key: "ArrowUp", ctrlKey: true }))).toBe(false);
    expect(isMarkNavShortcut(new KeyboardEvent("keydown", { key: "ArrowLeft", ctrlKey: true, altKey: true }))).toBe(false);
    expect(isMarkNavShortcut(new KeyboardEvent("keydown", { key: "ArrowUp", ctrlKey: true, altKey: true, shiftKey: true }))).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "ArrowUp" }), false)).toBe(false);
  });

  it("never forwards Ctrl+F from the controller", () => {
    const h = makeHarness();
    const ev = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onKey.length).toBe(0);
    expect(ev.defaultPrevented).toBe(true);
  });
});

describe("the clipboard-key settings (predicate level)", () => {
  const OFF = { ctrlVPastes: false, ctrlCCopyOnly: false };
  const ON = { ctrlVPastes: true, ctrlCCopyOnly: true };

  // All four setting combinations at the boundaries: the (setting ON/OFF) ×
  // (selection yes/no) matrix for Ctrl+C, both modes for Ctrl+V, and the
  // modifier-variant discipline (Ctrl+Shift+V and Alt combos unchanged).

  it("defaults are both ON and match the Rust serde defaults", () => {
    expect(DEFAULT_CLIPBOARD_SHORTCUTS).toEqual({ ctrlVPastes: true, ctrlCCopyOnly: true });
  });

  it("Ctrl+C WITHOUT a selection: no-op while ON, 0x03 passthrough while OFF", () => {
    const ev = new KeyboardEvent("keydown", { key: "c", ctrlKey: true });
    expect(isCtrlCCopyOnlyShortcut(ev)).toBe(true);
    expect(isAppShortcut(ev, false, ON)).toBe(true); // app shortcut → no-op
    expect(isAppShortcut(ev, false, OFF)).toBe(false); // terminal → 0x03
    // A 2-arg call stands for the defaults (ON) — the upgrade path.
    expect(isAppShortcut(ev, false)).toBe(true);
  });

  it("Ctrl+C WITH a selection copies in both modes (existing rule)", () => {
    const ev = new KeyboardEvent("keydown", { key: "c", ctrlKey: true });
    expect(isAppShortcut(ev, true, ON)).toBe(true);
    expect(isAppShortcut(ev, true, OFF)).toBe(true);
    expect(isCopyShortcut(ev, true)).toBe(true);
  });

  it("the copy-only guard keeps Alt combos unchanged (ESC-prefix gestures)", () => {
    // Alt+Ctrl+C carries an ESC prefix — a different gesture, terminal key
    // in BOTH modes (Alt combos are unchanged).
    const alt = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, altKey: true });
    expect(isCtrlCCopyOnlyShortcut(alt)).toBe(false);
    expect(isAppShortcut(alt, false, ON)).toBe(false);
    expect(isAppShortcut(alt, false, OFF)).toBe(false);
    // Cmd-without-Ctrl (mac Cmd+C) never sets the ctrl bit: untouched in
    // both modes, with or without a selection (no selection → terminal key).
    const cmd = new KeyboardEvent("keydown", { key: "c", metaKey: true });
    expect(isCtrlCCopyOnlyShortcut(cmd)).toBe(false);
    expect(isAppShortcut(cmd, false, ON)).toBe(false);
    expect(isAppShortcut(cmd, false, OFF)).toBe(false);
  });

  it("Ctrl+Shift+C / Ctrl+Meta+C share the no-op while ON (same 0x03 byte)", () => {
    // With kitty disambiguation off (a plain shell negotiates none), these
    // encode the SAME raw 0x03 as Ctrl+C — the "0x03 never reaches the pty
    // while ON" contract covers them too.
    const shift = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, shiftKey: true });
    expect(isCtrlCCopyOnlyShortcut(shift)).toBe(true);
    expect(isAppShortcut(shift, false, ON)).toBe(true);
    expect(isAppShortcut(shift, false, OFF)).toBe(false); // OFF = today's rule
    const meta = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, metaKey: true });
    expect(isCtrlCCopyOnlyShortcut(meta)).toBe(true);
    expect(isAppShortcut(meta, false, ON)).toBe(true);
    expect(isAppShortcut(meta, false, OFF)).toBe(false);
    // …but with a selection they still copy (the existing copy rule has no
    // shift exclusion — unchanged in both modes).
    expect(isAppShortcut(shift, true, ON)).toBe(true);
    expect(isCopyShortcut(shift, true)).toBe(true);
  });

  it("Ctrl+V: paste shortcut while ON, 0x16 passthrough while OFF", () => {
    const ev = new KeyboardEvent("keydown", { key: "v", ctrlKey: true });
    expect(isCtrlVPasteShortcut(ev)).toBe(true);
    expect(isAppShortcut(ev, false, ON)).toBe(true); // app shortcut → paste
    expect(isAppShortcut(ev, false, OFF)).toBe(false); // terminal → 0x16
    // Ctrl+V is independent of any selection.
    expect(isAppShortcut(ev, true, ON)).toBe(true);
    expect(isAppShortcut(ev, true, OFF)).toBe(false);
  });

  it("modifier variants of Ctrl+V are unchanged (Ctrl+Shift+V, Alt, Cmd)", () => {
    // The setting is about the bare Ctrl+V reflex: every other variant keeps
    // reaching the terminal in both modes.
    for (const init of [
      { key: "v", ctrlKey: true, shiftKey: true },
      { key: "v", ctrlKey: true, altKey: true },
      { key: "v", ctrlKey: true, metaKey: true },
      { key: "v", ctrlKey: true, shiftKey: true, altKey: true },
      { key: "v", metaKey: true },
      { key: "v" },
    ]) {
      const ev = new KeyboardEvent("keydown", init);
      expect(isCtrlVPasteShortcut(ev), JSON.stringify(init)).toBe(false);
      expect(isAppShortcut(ev, false, ON), JSON.stringify(init)).toBe(false);
      expect(isAppShortcut(ev, false, OFF), JSON.stringify(init)).toBe(false);
    }
    // Uppercase "V" (as some layouts/engines report it) is the same key.
    const upper = new KeyboardEvent("keydown", { key: "V", ctrlKey: true, shiftKey: true });
    expect(isCtrlVPasteShortcut(upper)).toBe(false); // shift held → not the reflex
    const upperBare = new KeyboardEvent("keydown", { key: "V", ctrlKey: true });
    expect(isCtrlVPasteShortcut(upperBare)).toBe(true); // toLowerCase() catches it
  });
});

describe("wheel quantization", () => {
  it("converts pixel deltas to fractional lines (deltaMode-aware, unrounded)", () => {
    expect(rawWheelLines(new WheelEvent("wheel", { deltaY: 100, deltaMode: 0 }), 20, 24)).toBe(5);
    expect(rawWheelLines(new WheelEvent("wheel", { deltaY: -50, deltaMode: 0 }), 20, 24)).toBe(-2.5);
    const lines = new WheelEvent("wheel", { deltaY: 3, deltaMode: 1 });
    expect(rawWheelLines(lines, 20, 24)).toBe(3);
    const pages = new WheelEvent("wheel", { deltaY: 0.5, deltaMode: 2 });
    expect(rawWheelLines(pages, 20, 24)).toBe(12);
  });

  it("accumulates fractional deltas and carries the remainder", () => {
    const state: WheelState = { remainder: 0 };
    // Precision trackpad: 0.3-cell ticks. First three emit nothing; the
    // fourth crosses 1.0 and emits a single whole cell.
    expect(wheelQuanta(state, 0.3)).toBe(0);
    expect(wheelQuanta(state, 0.3)).toBe(0);
    expect(wheelQuanta(state, 0.3)).toBe(0);
    expect(wheelQuanta(state, 0.3)).toBe(1);
    expect(state.remainder).toBeCloseTo(0.2);
  });

  it("truncates toward zero and keeps negative remainders", () => {
    const state: WheelState = { remainder: 0 };
    expect(wheelQuanta(state, -0.5)).toBe(0);
    expect(state.remainder).toBeCloseTo(-0.5);
    expect(wheelQuanta(state, -0.7)).toBe(-1);
    expect(state.remainder).toBeCloseTo(-0.2);
  });
});

describe("drop → paste quoting", () => {
  it("quotes a path with spaces and escapes inner quotes/backslashes", () => {
    // Each `\` in the path is escaped to `\\`, inner `"` to `\"`.
    expect(quotePath("C:\\work\\a b.txt")).toBe('"C:\\\\work\\\\a b.txt"');
    expect(quotePath("/tmp/x\"y")).toBe('"/tmp/x\\"y"');
    // A backslash immediately before a quote: both get escaped.
    expect(quotePath('C:\\"q\\"')).toBe('"C:\\\\\\"q\\\\\\""');
  });

  it("joins multiple paths space-separated", () => {
    expect(quotePaths(["C:\\a.txt", "/tmp/b c.txt"])).toBe('"C:\\\\a.txt" "/tmp/b c.txt"');
  });
});

// --- controller behaviour --------------------------------------------------

function mockRect(el: Element, rect: { left: number; top: number; width: number; height: number }) {
  el.getBoundingClientRect = () =>
    ({
      left: rect.left,
      top: rect.top,
      right: rect.left + rect.width,
      bottom: rect.top + rect.height,
      width: rect.width,
      height: rect.height,
      x: rect.left,
      y: rect.top,
      toJSON: () => ({}),
    }) as DOMRect;
}

interface Harness {
  element: HTMLElement;
  textarea: HTMLTextAreaElement;
  compose: HTMLElement;
  onKey: KeyEventDto[];
  onPaste: string[];
  onMouse: MouseEventDto[];
  onScroll: number[];
  onSelection: SelectionOpDto[];
  onCopy: number;
  /** `ctrl_v_pastes`: how many times the clipboard-paste action fired. */
  onClipboardPaste: number;
  controller: InputController;
}

function makeHarness(opts: Partial<InputControllerOptions> = {}): Harness {
  const element = document.createElement("div");
  const textarea = document.createElement("textarea");
  const compose = document.createElement("div");
  document.body.append(element, textarea, compose);
  mockRect(element, { left: 0, top: 0, width: 400, height: 300 });

  const harness: Harness = {
    element,
    textarea,
    compose,
    onKey: [],
    onPaste: [],
    onMouse: [],
    onScroll: [],
    onSelection: [],
    onCopy: 0,
    onClipboardPaste: 0,
    controller: null as unknown as InputController,
  };

  harness.controller = new InputController({
    element,
    textarea,
    compose,
    cellW: () => 10,
    cellH: () => 20,
    cols: () => 40,
    rows: () => 15,
    cursorCell: () => ({ row: 1, col: 2 }),
    onKey: (ev) => harness.onKey.push(ev),
    onPaste: (t) => harness.onPaste.push(t),
    onMouse: (ev) => harness.onMouse.push(ev),
    onScroll: (d) => harness.onScroll.push(d),
    onSelection: (op) => harness.onSelection.push(op),
    onCopy: () => harness.onCopy++,
    onClipboardPaste: () => harness.onClipboardPaste++,
    hasSelection: () => false,
    hasMouseCapture: () => false,
    ...opts,
  });
  return harness;
}

describe("InputController focus reclaim", () => {
  it("a click on the terminal refocuses the hidden textarea", () => {
    // Regression: onMouseDown preventDefault suppresses native
    // focus-on-click, so a terminal whose textarea lost focus (devtools,
    // another widget) went permanently deaf without this explicit focus().
    const h = makeHarness();
    h.textarea.blur();
    expect(document.activeElement).not.toBe(h.textarea);
    h.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    expect(document.activeElement).toBe(h.textarea);
    h.controller.destroy();
  });
});

describe("InputController key handling", () => {
  it("forwards a plain key to the terminal and prevents the browser default", () => {
    const h = makeHarness();
    const ev = new KeyboardEvent("keydown", { key: "a", bubbles: true, cancelable: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onKey).toEqual([{ key: { kind: "char", ch: "a" }, mods: 0 }]);
    expect(ev.defaultPrevented).toBe(true);
  });

  it("sends Alt+key and Ctrl+Shift+arrow through", () => {
    const h = makeHarness();
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "a", altKey: true, bubbles: true }));
    h.textarea.dispatchEvent(
      new KeyboardEvent("keydown", { key: "ArrowLeft", ctrlKey: true, shiftKey: true, bubbles: true }),
    );
    expect(h.onKey[0]).toEqual({ key: { kind: "char", ch: "a" }, mods: MOD_ALT });
    expect(h.onKey[1]).toEqual({ key: { kind: "left" }, mods: MOD_CTRL | MOD_SHIFT });
  });

  it("keeps F11/F12 local without preventing the default", () => {
    const h = makeHarness();
    const ev = new KeyboardEvent("keydown", { key: "F12", bubbles: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onKey.length).toBe(0);
    expect(ev.defaultPrevented).toBe(false);
  });

  it("sends Ctrl+← to the terminal (word-left in a shell)", () => {
    setPlatform("other");
    try {
      const h = makeHarness();
      const ev = new KeyboardEvent("keydown", { key: "ArrowLeft", ctrlKey: true, bubbles: true, cancelable: true });
      h.textarea.dispatchEvent(ev);
      expect(h.onKey).toEqual([{ key: { kind: "left" }, mods: MOD_CTRL }]);
      expect(ev.defaultPrevented).toBe(true);
    } finally {
      setPlatform(null);
    }
  });

  it("sends Ctrl+Alt+Shift+← to the terminal (no app chord swallows it)", () => {
    setPlatform("other");
    try {
      const h = makeHarness();
      const ev = new KeyboardEvent("keydown", {
        key: "ArrowLeft",
        ctrlKey: true,
        altKey: true,
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      });
      h.textarea.dispatchEvent(ev);
      expect(h.onKey).toEqual([{ key: { kind: "left" }, mods: MOD_CTRL | MOD_ALT | MOD_SHIFT }]);
      expect(ev.defaultPrevented).toBe(true);
    } finally {
      setPlatform(null);
    }
  });

  it("copies when Ctrl+C is pressed over a selection (both modes)", () => {
    const h = makeHarness({ hasSelection: () => true });
    const ev = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onCopy).toBe(1);
    expect(h.onKey.length).toBe(0);
    expect(ev.defaultPrevented).toBe(true);
    h.controller.destroy();

    // Explicit OFF mode: the existing copy rule still wins.
    const hOff = makeHarness({
      hasSelection: () => true,
      clipboardSettings: () => ({ ctrlVPastes: false, ctrlCCopyOnly: false }),
    });
    hOff.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true }));
    expect(hOff.onCopy).toBe(1);
    expect(hOff.onKey.length).toBe(0);
    hOff.controller.destroy();
  });

  it("Ctrl+C with nothing selected: no-op while ON, 0x03 to the terminal while OFF", () => {
    // Default options = both settings ON: the reflex ^C is a deliberate
    // no-op — preventDefault (the browser never tries its own thing) and
    // NOTHING reaches the terminal.
    const h = makeHarness();
    const ev = new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onCopy).toBe(0);
    expect(h.onKey.length).toBe(0);
    expect(ev.defaultPrevented).toBe(true);
    h.controller.destroy();

    // Explicit OFF mode = today's rule: 0x03 passthrough.
    const hOff = makeHarness({
      clipboardSettings: () => ({ ctrlVPastes: false, ctrlCCopyOnly: false }),
    });
    hOff.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true }));
    expect(hOff.onCopy).toBe(0);
    expect(hOff.onKey).toEqual([{ key: { kind: "char", ch: "c" }, mods: MOD_CTRL }]);
    hOff.controller.destroy();

    // Alt combos stay terminal keys even while ON (the ESC-prefix gesture).
    const hAlt = makeHarness();
    hAlt.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "c", ctrlKey: true, altKey: true, bubbles: true }));
    expect(hAlt.onKey).toEqual([{ key: { kind: "char", ch: "c" }, mods: MOD_CTRL | MOD_ALT }]);
    hAlt.controller.destroy();
  });

  it("Ctrl+V: fires the clipboard-paste action while ON, sends 0x16 while OFF", () => {
    // Default options = ON: the action fires and the terminal sees nothing.
    const h = makeHarness();
    const ev = new KeyboardEvent("keydown", { key: "v", ctrlKey: true, bubbles: true, cancelable: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onClipboardPaste).toBe(1);
    expect(h.onKey.length).toBe(0);
    expect(h.onCopy).toBe(0);
    expect(ev.defaultPrevented).toBe(true);
    h.controller.destroy();

    // Explicit OFF = today's passthrough: raw 0x16 (ctrl char "v").
    const hOff = makeHarness({
      clipboardSettings: () => ({ ctrlVPastes: false, ctrlCCopyOnly: false }),
    });
    hOff.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "v", ctrlKey: true, bubbles: true }));
    expect(hOff.onClipboardPaste).toBe(0);
    expect(hOff.onKey).toEqual([{ key: { kind: "char", ch: "v" }, mods: MOD_CTRL }]);
    hOff.controller.destroy();

    // Ctrl+Shift+V is NOT the reflex: passthrough in both modes.
    const hShift = makeHarness();
    hShift.textarea.dispatchEvent(
      new KeyboardEvent("keydown", { key: "V", ctrlKey: true, shiftKey: true, bubbles: true }),
    );
    expect(hShift.onClipboardPaste).toBe(0);
    expect(hShift.onKey).toEqual([{ key: { kind: "char", ch: "V" }, mods: MOD_CTRL | MOD_SHIFT }]);
    hShift.controller.destroy();
  });

  it("ignores modifier-only and dead keys", () => {
    const h = makeHarness();
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Shift", bubbles: true }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Dead", bubbles: true }));
    expect(h.onKey.length).toBe(0);
  });
});

describe("InputController paste + composition", () => {
  it("routes clipboard text to paste and prevents the default", () => {
    const h = makeHarness();
    // jsdom has no ClipboardEvent/DataTransfer; a bare Event with a minimal
    // clipboardData stand-in is all the controller reads.
    const ev = new Event("paste", { bubbles: true, cancelable: true }) as ClipboardEvent;
    Object.defineProperty(ev, "clipboardData", {
      value: { getData: (type: string) => (type === "text" ? "hello\nworld" : "") },
    });
    h.textarea.dispatchEvent(ev);
    expect(h.onPaste).toEqual(["hello\nworld"]);
    expect(ev.defaultPrevented).toBe(true);
  });

  it("shows the IME preview and commits the composed string as paste", () => {
    const h = makeHarness();
    expect(h.compose.style.visibility).toBe("hidden");
    h.textarea.dispatchEvent(new CompositionEvent("compositionstart"));
    expect(h.compose.style.visibility).toBe("visible");
    expect(h.compose.style.left).toBe("20px");
    expect(h.compose.style.top).toBe("20px");
    h.textarea.dispatchEvent(new CompositionEvent("compositionupdate", { data: "héllo" }));
    expect(h.compose.textContent).toBe("héllo");
    h.textarea.dispatchEvent(new CompositionEvent("compositionend", { data: "héllo" }));
    expect(h.compose.style.visibility).toBe("hidden");
    expect(h.onPaste).toEqual(["héllo"]);
  });

  it("types a dead-key letter once when the finishing keydown follows compositionend", () => {
    // WebKit order: the composition commits first, then the key that
    // finished it arrives with isComposing already false.
    for (const echoKey of ["a", "á"]) {
      const h = makeHarness();
      h.textarea.dispatchEvent(new CompositionEvent("compositionstart"));
      h.textarea.dispatchEvent(new CompositionEvent("compositionend", { data: "á" }));
      const ev = new KeyboardEvent("keydown", { key: echoKey, isComposing: false, bubbles: true, cancelable: true });
      h.textarea.dispatchEvent(ev);
      expect(h.onPaste).toEqual(["á"]);
      expect(h.onKey).toEqual([]);
      expect(ev.defaultPrevented).toBe(true);
      // Only that one keydown: the next "a" is the person typing.
      h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
      expect(h.onKey).toEqual([{ key: { kind: "char", ch: "a" }, mods: 0 }]);
      h.controller.destroy();
    }
  });

  it("drops the WebKit commit keydown that carries keyCode 229", () => {
    const h = makeHarness();
    h.textarea.dispatchEvent(new CompositionEvent("compositionstart"));
    h.textarea.dispatchEvent(new CompositionEvent("compositionend", { data: "é" }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "x", keyCode: 229, bubbles: true }));
    expect(h.onPaste).toEqual(["é"]);
    expect(h.onKey).toEqual([]);
  });

  it("sends a key that differs from the committed text, and a late one", () => {
    const h = makeHarness();
    h.textarea.dispatchEvent(new CompositionEvent("compositionend", { data: "á" }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "b", bubbles: true }));
    expect(h.onKey).toEqual([{ key: { kind: "char", ch: "b" }, mods: 0 }]);
    h.controller.destroy();

    vi.useFakeTimers();
    try {
      const late = makeHarness();
      late.textarea.dispatchEvent(new CompositionEvent("compositionend", { data: "á" }));
      vi.advanceTimersByTime(COMMIT_ECHO_MS + 1);
      late.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
      expect(late.onKey).toEqual([{ key: { kind: "char", ch: "a" }, mods: 0 }]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the Windows dead-key order: Dead, then the composed letter as a key", () => {
    // WebView2 does not compose dead keys: the dead keydown is ignored and
    // the next keydown already carries the accented letter.
    const h = makeHarness();
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Dead", bubbles: true }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "á", bubbles: true }));
    expect(h.onKey).toEqual([{ key: { kind: "char", ch: "á" }, mods: 0 }]);
    expect(h.onPaste).toEqual([]);
  });
});

describe("isCommitEcho", () => {
  const k = (key: string, mods: Partial<KeyboardEvent> = {}) =>
    ({ key, ctrlKey: false, altKey: false, metaKey: false, ...mods }) as KeyboardEvent;
  it("matches the committed text or its base letter, only right after", () => {
    expect(isCommitEcho(k("á"), "á", 0)).toBe(true);
    expect(isCommitEcho(k("a"), "á", 0)).toBe(true);
    expect(isCommitEcho(k("A"), "Á", 0)).toBe(true);
    expect(isCommitEcho(k("a"), "á", COMMIT_ECHO_MS + 1)).toBe(false);
    expect(isCommitEcho(k("e"), "á", 0)).toBe(false);
    expect(isCommitEcho(k("a", { ctrlKey: true }), "á", 0)).toBe(false);
    // A composition without marks has no separate base letter.
    expect(isCommitEcho(k("k"), "か", 0)).toBe(false);
  });
});

describe("InputController mouse", () => {
  it("computes cell coords from the element rect at integer metrics", () => {
    const h = makeHarness();
    const ev = new MouseEvent("mousedown", { clientX: 25, clientY: 45, button: 0, bubbles: true });
    h.element.dispatchEvent(ev);
    expect(h.onMouse).toEqual([{ kind: "press", button: 0, col: 2, row: 2, mods: 0 }]);
    expect(h.onSelection[0]).toEqual({ op: "start", point: { row: 2, col: 2 }, side: "right", kind: "simple" });
  });

  it("suppresses local drag-selection while the TUI captures the mouse", () => {
    const h = makeHarness({ hasMouseCapture: () => true });
    h.element.dispatchEvent(new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, bubbles: true }));
    expect(h.onMouse[0]).toEqual({ kind: "press", button: 0, col: 0, row: 0, mods: 0 });
    expect(h.onSelection.length).toBe(0);
    // Motion with a button held forwards a drag DTO but never a selection op.
    h.element.dispatchEvent(new MouseEvent("mousemove", { clientX: 55, clientY: 45, buttons: 1, button: 0, bubbles: true }));
    expect(h.onMouse[1]).toEqual({ kind: "drag", button: 0, col: 5, row: 2, mods: 0 });
    expect(h.onSelection.length).toBe(0);
  });

  it("Shift restores local selection over a mouse-capturing TUI", () => {
    const h = makeHarness({ hasMouseCapture: () => true });
    const ev = new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, shiftKey: true, bubbles: true });
    h.element.dispatchEvent(ev);
    expect(h.onSelection[0]).toEqual({ op: "start", point: { row: 0, col: 0 }, side: "right", kind: "simple" });
  });

  it("computes cell coords at fractional DPR metrics and rect offsets", () => {
    const h = makeHarness({
      cellW: () => 8.4,
      cellH: () => 18.2,
    });
    mockRect(h.element, { left: 2, top: 3, width: 400, height: 300 });
    const ev = new MouseEvent("mousedown", { clientX: 12.8, clientY: 45.4, button: 0, bubbles: true });
    h.element.dispatchEvent(ev);
    // (12.8-2)/8.4 = 1.29 → 1 ; (45.4-3)/18.2 = 2.33 → 2
    expect(h.onMouse[0]).toEqual({ kind: "press", button: 0, col: 1, row: 2, mods: 0 });
  });

  it("clamps coordinates to the grid", () => {
    const h = makeHarness();
    const ev = new MouseEvent("mousedown", { clientX: 9999, clientY: 9999, button: 0, bubbles: true });
    h.element.dispatchEvent(ev);
    expect(h.onMouse[0].col).toBe(39);
    expect(h.onMouse[0].row).toBe(14);
  });

  it("starts word selection on double-click and line selection on triple-click", () => {
    const h = makeHarness();
    h.element.dispatchEvent(new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, detail: 2, bubbles: true }));
    expect(h.onSelection[0]).toEqual({ op: "start", point: { row: 0, col: 0 }, side: "right", kind: "semantic" });
    h.element.dispatchEvent(new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, detail: 3, bubbles: true }));
    expect(h.onSelection[1]).toEqual({ op: "start", point: { row: 0, col: 0 }, side: "right", kind: "lines" });
  });

  it("a ctrl/cmd+click is the link opener — never starts a selection", () => {
    // Ctrl+click (and cmd+click on mac) on a link cell opens it; the
    // press still reaches the terminal, but no selection may start.
    const h = makeHarness();
    h.element.dispatchEvent(
      new MouseEvent("mousedown", { clientX: 25, clientY: 25, button: 0, ctrlKey: true, bubbles: true }),
    );
    expect(h.onSelection.length).toBe(0);
    expect(h.onMouse[0]).toEqual({ kind: "press", button: 0, col: 2, row: 1, mods: MOD_CTRL });

    h.element.dispatchEvent(
      new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, metaKey: true, bubbles: true }),
    );
    expect(h.onSelection.length).toBe(0);

    // A plain left-click still selects.
    h.element.dispatchEvent(new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, bubbles: true }));
    expect(h.onSelection.length).toBe(1);
  });

  it("drives selection drag/update and stops on mouseup", () => {
    const h = makeHarness();
    h.element.dispatchEvent(new MouseEvent("mousedown", { clientX: 5, clientY: 5, button: 0, bubbles: true }));
    h.element.dispatchEvent(new MouseEvent("mousemove", { clientX: 55, clientY: 45, buttons: 1, button: 0, bubbles: true }));
    expect(h.onMouse[1]).toEqual({ kind: "drag", button: 0, col: 5, row: 2, mods: 0 });
    expect(h.onSelection[1]).toEqual({ op: "update", point: { row: 2, col: 5 }, side: "right", kind: "simple" });
    h.element.dispatchEvent(new MouseEvent("mouseup", { clientX: 55, clientY: 45, button: 0, bubbles: true }));
    expect(h.onMouse[2].kind).toBe("release");
    // After mouseup, moves are plain motion again, no selection updates.
    h.element.dispatchEvent(new MouseEvent("mousemove", { clientX: 65, clientY: 45, buttons: 0, bubbles: true }));
    expect(h.onMouse[3]).toEqual({ kind: "move", button: 0, col: 6, row: 2, mods: 0 });
    expect(h.onSelection.length).toBe(2);
  });
});

describe("InputController wheel", () => {
  // (The `WHEEL_TUI_MULTIPLIER` lockstep assertion lived here until the multiplier moved Rust-side.
  // The constant was declaration-only — the ×3 is applied in term-core's
  // keys.rs and is now the `scrollWheelSpeed` setting — so the constant and
  // its test went away together.)

  it("scrolls scrollback and forwards a wheel mouse event", () => {
    const h = makeHarness();
    const ev = new WheelEvent("wheel", { deltaY: 100, deltaMode: 0, bubbles: true, cancelable: true });
    h.element.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(true);
    expect(h.onScroll).toEqual([-5]); // wheel down → scroll down the page
    expect(h.onMouse[0]).toEqual({ kind: "wheel_down", button: 0, col: 0, row: 0, mods: 0 });
  });

  it("scrolls up into history on wheel-up", () => {
    const h = makeHarness();
    h.element.dispatchEvent(new WheelEvent("wheel", { deltaY: -100, deltaMode: 0, bubbles: true }));
    expect(h.onScroll).toEqual([5]);
    expect(h.onMouse[0].kind).toBe("wheel_up");
  });

  it("does nothing for a zero delta", () => {
    const h = makeHarness();
    h.element.dispatchEvent(new WheelEvent("wheel", { deltaY: 0, deltaMode: 0, bubbles: true }));
    expect(h.onScroll.length).toBe(0);
    expect(h.onMouse.length).toBe(0);
  });

  it("accumulates sub-cell trackpad ticks before emitting", () => {
    const h = makeHarness();
    // deltaY 5 / cellH 20 = exactly 0.25 cells/tick (binary-exact).
    const tick = (): void => {
      h.element.dispatchEvent(new WheelEvent("wheel", { deltaY: 5, deltaMode: 0, bubbles: true }));
    };
    for (let i = 0; i < 9; i++) tick();
    // Nine sub-cell ticks cross 1.0 twice → exactly two whole-cell emissions,
    // never nine per-notch events.
    expect(h.onScroll).toEqual([-1, -1]);
    expect(h.onMouse.length).toBe(2);
    // The remainder (0.25) carries: one more tick is still sub-cell…
    tick();
    expect(h.onScroll).toEqual([-1, -1]);
    // …and three more cross 1.0 again.
    tick();
    tick();
    tick();
    expect(h.onScroll).toEqual([-1, -1, -1]);
    expect(h.onMouse.length).toBe(3);
  });

  it("sends only the mouse DTO (no local scroll) when a TUI captures the wheel", () => {
    const h = makeHarness({ hasMouseCapture: () => true });
    h.element.dispatchEvent(new WheelEvent("wheel", { deltaY: 100, deltaMode: 0, bubbles: true }));
    expect(h.onMouse).toEqual([{ kind: "wheel_down", button: 0, col: 0, row: 0, mods: 0 }]);
    expect(h.onScroll.length).toBe(0);
  });

  it("Shift restores local scroll over a mouse-capturing TUI", () => {
    const h = makeHarness({ hasMouseCapture: () => true });
    h.element.dispatchEvent(
      new WheelEvent("wheel", { deltaY: 100, deltaMode: 0, shiftKey: true, bubbles: true }),
    );
    expect(h.onMouse.length).toBe(1);
    expect(h.onScroll).toEqual([-5]);
  });
});

describe("InputController drag-drop", () => {
  it("suppresses the webview's default dragover/drop navigation", () => {
    const h = makeHarness();
    const over = new Event("dragover", { bubbles: true, cancelable: true }) as DragEvent;
    h.element.dispatchEvent(over);
    expect(over.defaultPrevented).toBe(true);
    const drop = new Event("drop", { bubbles: true, cancelable: true }) as DragEvent;
    Object.defineProperty(drop, "dataTransfer", { value: { files: [] } });
    h.element.dispatchEvent(drop);
    expect(drop.defaultPrevented).toBe(true);
  });

  it("pastes quoted dropped file paths through the normal paste route", () => {
    const h = makeHarness();
    const drop = new Event("drop", { bubbles: true, cancelable: true }) as DragEvent;
    Object.defineProperty(drop, "dataTransfer", {
      value: { files: [{ path: "C:\\work\\a b.txt" }, { path: "/tmp/x\"y" }] },
    });
    h.element.dispatchEvent(drop);
    expect(h.onPaste).toEqual([`"C:\\\\work\\\\a b.txt" "/tmp/x\\"y"`]);
  });

  it("ignores a drop with no file paths", () => {
    const h = makeHarness();
    const drop = new Event("drop", { bubbles: true, cancelable: true }) as DragEvent;
    Object.defineProperty(drop, "dataTransfer", { value: { files: [{ path: "" }] } });
    h.element.dispatchEvent(drop);
    expect(h.onPaste.length).toBe(0);
  });
});

// --- macOS: Cmd is the app modifier, Ctrl belongs to the terminal ----------

describe("keyboard on macOS", () => {
  beforeEach(() => setPlatform("mac"));
  afterEach(() => setPlatform(null));

  const key = (init: KeyboardEventInit): KeyboardEvent =>
    new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });

  it("moves every app chord from Ctrl to Cmd", () => {
    const chords: KeyboardEventInit[] = [
      { key: "f" },
      { key: "ArrowUp", altKey: true },
      { key: "d", shiftKey: true },
      { key: "PageUp" },
      { key: "PageDown" },
      { key: "T", shiftKey: true },
      { key: "W", shiftKey: true },
      { key: "w" },
      { key: "S", shiftKey: true },
      { key: "A", shiftKey: true },
      { key: "P", shiftKey: true },
      { key: "1", code: "Digit1" },
      { key: "5", code: "Digit5" },
    ];
    for (const init of chords) {
      const label = JSON.stringify(init);
      expect(isAppChord(key({ ...init, metaKey: true })), label).toBe(true);
      // The same chord with Ctrl is a terminal key on macOS…
      expect(isAppChord(key({ ...init, ctrlKey: true })), label).toBe(false);
      expect(isAppShortcut(key({ ...init, ctrlKey: true }), false), label).toBe(false);
      // …and Cmd+Ctrl together is not an app chord.
      expect(isAppChord(key({ ...init, ctrlKey: true, metaKey: true })), label).toBe(false);
    }
    expect(isNewAgentShortcut(key({ key: "t", metaKey: true }))).toBe(true);
    expect(isNewAgentShortcut(key({ key: "t", ctrlKey: true }))).toBe(false);
    expect(isHudShortcut(key({ key: "d", metaKey: true, shiftKey: true }))).toBe(true);
  });

  it("sends Ctrl+C to the terminal as an interrupt, with or without a selection", () => {
    for (const hasSelection of [false, true]) {
      const h = makeHarness({ hasSelection: () => hasSelection });
      const ev = key({ key: "c", ctrlKey: true });
      h.textarea.dispatchEvent(ev);
      expect(h.onCopy).toBe(0);
      expect(h.onKey).toEqual([{ key: { kind: "char", ch: "c" }, mods: MOD_CTRL }]);
      expect(ev.defaultPrevented).toBe(true);
    }
    // The copy-only setting is about the Ctrl reflex elsewhere; it does not
    // apply here.
    expect(isAppShortcut(key({ key: "c", ctrlKey: true }), false, DEFAULT_CLIPBOARD_SHORTCUTS)).toBe(false);
  });

  it("sends Ctrl+V to the terminal (0x16) whatever the paste setting says", () => {
    const h = makeHarness({ clipboardSettings: () => ({ ctrlVPastes: true, ctrlCCopyOnly: true }) });
    h.textarea.dispatchEvent(key({ key: "v", ctrlKey: true }));
    expect(h.onClipboardPaste).toBe(0);
    expect(h.onKey).toEqual([{ key: { kind: "char", ch: "v" }, mods: MOD_CTRL }]);
  });

  it("copies with Cmd+C when there is a selection and does nothing without one", () => {
    expect(isCopyShortcut(key({ key: "c", metaKey: true }), true)).toBe(true);
    expect(isCopyShortcut(key({ key: "c", ctrlKey: true }), true)).toBe(false);
    const withSel = makeHarness({ hasSelection: () => true });
    const copy = key({ key: "c", metaKey: true });
    withSel.textarea.dispatchEvent(copy);
    expect(withSel.onCopy).toBe(1);
    expect(copy.defaultPrevented).toBe(true);

    const noSel = makeHarness();
    const nothing = key({ key: "c", metaKey: true });
    noSel.textarea.dispatchEvent(nothing);
    expect(noSel.onCopy).toBe(0);
    expect(noSel.onKey.length).toBe(0);
    expect(nothing.defaultPrevented).toBe(true);
  });

  it("leaves Cmd+V to the Edit menu, whose paste event reaches the terminal", () => {
    const h = makeHarness();
    const ev = key({ key: "v", metaKey: true });
    h.textarea.dispatchEvent(ev);
    expect(macKeyAction(ev)).toBe("paste-native");
    expect(ev.defaultPrevented).toBe(false);
    expect(h.onKey.length).toBe(0);
    expect(h.onClipboardPaste).toBe(0);
    // What the menu's Paste then does: a paste event on the textarea.
    const paste = new Event("paste", { cancelable: true }) as ClipboardEvent;
    Object.defineProperty(paste, "clipboardData", { value: { getData: () => "ls -la" } });
    h.textarea.dispatchEvent(paste);
    expect(h.onPaste).toEqual(["ls -la"]);
  });

  it("selects everything with Cmd+A", () => {
    let selectAll = 0;
    const h = makeHarness({ onSelectAll: () => selectAll++ });
    const ev = key({ key: "a", metaKey: true });
    h.textarea.dispatchEvent(ev);
    expect(selectAll).toBe(1);
    expect(ev.defaultPrevented).toBe(true);
    expect(h.onKey.length).toBe(0);
    // Ctrl+A is the terminal's (start of line in a shell).
    h.textarea.dispatchEvent(key({ key: "a", ctrlKey: true }));
    expect(selectAll).toBe(1);
    expect(h.onKey).toEqual([{ key: { kind: "char", ch: "a" }, mods: MOD_CTRL }]);
  });

  it("leaves Cmd chords the app has no use for to the menu and the system", () => {
    for (const init of [
      { key: "q" },
      { key: "h" },
      { key: "m" },
      { key: "," },
      { key: "z", shiftKey: true },
    ]) {
      const label = JSON.stringify(init);
      const h = makeHarness();
      const ev = key({ ...init, metaKey: true });
      h.textarea.dispatchEvent(ev);
      expect(macKeyAction(ev), label).toBe("system");
      expect(ev.defaultPrevented, label).toBe(false);
      expect(h.onKey.length, label).toBe(0);
    }
    // An app chord that is also a Cmd chord is still the app's.
    const h = makeHarness();
    const newShell = key({ key: "T", metaKey: true, shiftKey: true });
    h.textarea.dispatchEvent(newShell);
    expect(newShell.defaultPrevented).toBe(true);
    expect(h.onKey.length).toBe(0);
  });

  it("closes the pane with Cmd+W and leaves Ctrl+W to the terminal", () => {
    const h = makeHarness();
    const close = key({ key: "w", metaKey: true });
    expect(isPanelShortcut(close)).toBe(true);
    h.textarea.dispatchEvent(close);
    // The app performs it (its window listener closes the pane); the page
    // keeps the key, so it is not also the window's Close.
    expect(close.defaultPrevented).toBe(true);
    expect(h.onKey.length).toBe(0);
    // Cmd+Shift+W still closes it too; Cmd+Option+W is not the shortcut.
    expect(isPanelShortcut(key({ key: "W", metaKey: true, shiftKey: true }))).toBe(true);
    expect(isPanelShortcut(key({ key: "w", metaKey: true, altKey: true }))).toBe(false);
    // Ctrl+W deletes a word in a shell.
    const word = key({ key: "w", ctrlKey: true });
    expect(isPanelShortcut(word)).toBe(false);
    h.textarea.dispatchEvent(word);
    expect(h.onKey).toEqual([{ key: { kind: "char", ch: "w" }, mods: MOD_CTRL }]);
  });

  it("sends Meta for Option chords when Option is Meta", () => {
    const meta = { optionAsMeta: true };
    // Option+B makes "∫" on a US layout; as Meta it is ESC b.
    expect(dtoFromKeyboardEvent(key({ key: "∫", code: "KeyB", altKey: true }), meta)).toEqual({
      key: { kind: "char", ch: "b" },
      mods: MOD_ALT,
    });
    // The character Option would have made on a German layout is ignored.
    expect(dtoFromKeyboardEvent(key({ key: "@", code: "KeyL", altKey: true }), meta)).toEqual({
      key: { kind: "char", ch: "l" },
      mods: MOD_ALT,
    });
    // A dead key (Option+E on US) is Meta too, not the start of a composition.
    expect(dtoFromKeyboardEvent(key({ key: "Dead", code: "KeyE", altKey: true }), meta)).toEqual({
      key: { kind: "char", ch: "e" },
      mods: MOD_ALT,
    });
    // Shift gives the upper case and the shifted symbols.
    expect(
      dtoFromKeyboardEvent(key({ key: "Ï", code: "KeyF", altKey: true, shiftKey: true }), meta),
    ).toEqual({ key: { kind: "char", ch: "F" }, mods: MOD_ALT | MOD_SHIFT });
    expect(
      dtoFromKeyboardEvent(key({ key: "˘", code: "Period", altKey: true, shiftKey: true }), meta),
    ).toEqual({ key: { kind: "char", ch: ">" }, mods: MOD_ALT | MOD_SHIFT });
    expect(dtoFromKeyboardEvent(key({ key: "™", code: "Digit2", altKey: true }), meta)).toEqual({
      key: { kind: "char", ch: "2" },
      mods: MOD_ALT,
    });
    // Named keys and Ctrl+Option chords are as they were.
    expect(dtoFromKeyboardEvent(key({ key: "ArrowLeft", altKey: true }), meta)).toEqual({
      key: { kind: "left" },
      mods: MOD_ALT,
    });
    expect(
      dtoFromKeyboardEvent(key({ key: "x", code: "KeyX", altKey: true, ctrlKey: true }), meta),
    ).toEqual({ key: { kind: "char", ch: "x" }, mods: MOD_ALT | MOD_CTRL });
    // Off (the default), Option types the character.
    expect(dtoFromKeyboardEvent(key({ key: "∫", code: "KeyB", altKey: true }))).toEqual({
      key: { kind: "char", ch: "∫" },
      mods: 0,
    });
    expect(
      dtoFromKeyboardEvent(key({ key: "∫", code: "KeyB", altKey: true }), { optionAsMeta: false }),
    ).toEqual({ key: { kind: "char", ch: "∫" }, mods: 0 });
  });

  it("maps a key's position to the character Meta sends", () => {
    expect(optionMetaChar("KeyA", false)).toBe("a");
    expect(optionMetaChar("KeyZ", true)).toBe("Z");
    expect(optionMetaChar("Digit0", false)).toBe("0");
    expect(optionMetaChar("Digit0", true)).toBe(")");
    expect(optionMetaChar("Digit1", true)).toBe("!");
    expect(optionMetaChar("Digit9", true)).toBe("(");
    expect(optionMetaChar("Backslash", false)).toBe("\\");
    expect(optionMetaChar("Backquote", true)).toBe("~");
    expect(optionMetaChar("Space", false)).toBe(" ");
    // Keys without a character of their own.
    expect(optionMetaChar("F5", false)).toBe("");
    expect(optionMetaChar("IntlBackslash", false)).toBe("");
    expect(optionMetaChar(undefined, false)).toBe("");
  });

  it("reads the Option setting live on every key", () => {
    let meta = false;
    const h = makeHarness({ optionAsMeta: () => meta });
    h.textarea.dispatchEvent(key({ key: "ƒ", code: "KeyF", altKey: true }));
    meta = true;
    const ev = key({ key: "ƒ", code: "KeyF", altKey: true });
    h.textarea.dispatchEvent(ev);
    expect(h.onKey).toEqual([
      { key: { kind: "char", ch: "ƒ" }, mods: 0 },
      { key: { kind: "char", ch: "f" }, mods: MOD_ALT },
    ]);
    expect(ev.defaultPrevented).toBe(true);
  });

  it("sends the character Option typed, not an Alt chord", () => {
    // Option+L on a German layout types "@".
    expect(dtoFromKeyboardEvent(key({ key: "@", code: "KeyL", altKey: true }))).toEqual({
      key: { kind: "char", ch: "@" },
      mods: 0,
    });
    // Option+Shift keeps the shift bit and drops only Alt.
    expect(dtoFromKeyboardEvent(key({ key: "Ò", code: "KeyL", altKey: true, shiftKey: true }))).toEqual({
      key: { kind: "char", ch: "Ò" },
      mods: MOD_SHIFT,
    });
    // A layout whose Option leaves the letter as it is: still an Alt chord.
    expect(dtoFromKeyboardEvent(key({ key: "b", code: "KeyB", altKey: true }))).toEqual({
      key: { kind: "char", ch: "b" },
      mods: MOD_ALT,
    });
    // Named keys keep Alt (Option+← is word-left in a shell).
    expect(dtoFromKeyboardEvent(key({ key: "ArrowLeft", altKey: true }))).toEqual({
      key: { kind: "left" },
      mods: MOD_ALT,
    });
    // Ctrl+Option chords keep both bits.
    expect(dtoFromKeyboardEvent(key({ key: "x", code: "KeyX", altKey: true, ctrlKey: true }))).toEqual({
      key: { kind: "char", ch: "x" },
      mods: MOD_ALT | MOD_CTRL,
    });
  });
});

describe("keyboard elsewhere keeps Ctrl as the app modifier", () => {
  beforeEach(() => setPlatform("other"));
  afterEach(() => setPlatform(null));

  it("does not take Cmd/Win chords, Option-style characters or Ctrl+A from the terminal", () => {
    const ev = new KeyboardEvent("keydown", { key: "a", metaKey: true });
    expect(macKeyAction(ev)).toBeNull();
    expect(isAppShortcut(ev, false)).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "a", ctrlKey: true }), false)).toBe(false);
    expect(isAppChord(new KeyboardEvent("keydown", { key: "f", metaKey: true }))).toBe(false);
    expect(isAppChord(new KeyboardEvent("keydown", { key: "f", ctrlKey: true }))).toBe(true);
    expect(
      dtoFromKeyboardEvent(new KeyboardEvent("keydown", { key: "@", code: "KeyL", altKey: true })),
    ).toEqual({ key: { kind: "char", ch: "@" }, mods: MOD_ALT });
  });

  it("leaves Ctrl+W to the terminal and ignores the Option setting", () => {
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "w", ctrlKey: true }))).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "w", metaKey: true }))).toBe(false);
    expect(isAppShortcut(new KeyboardEvent("keydown", { key: "w", ctrlKey: true }), false)).toBe(false);
    expect(isPanelShortcut(new KeyboardEvent("keydown", { key: "W", ctrlKey: true, shiftKey: true }))).toBe(true);
    // Alt is Meta here already; the macOS setting changes nothing.
    const altAt = new KeyboardEvent("keydown", { key: "@", code: "KeyL", altKey: true });
    expect(dtoFromKeyboardEvent(altAt, { optionAsMeta: true })).toEqual({
      key: { kind: "char", ch: "@" },
      mods: MOD_ALT,
    });
  });
});

// --- history-scroll keys ---------------------------------------------------

describe("scrollKeyAction", () => {
  const cases: [string, ScrollKeyAction][] = [
    ["PageUp", "page_up"],
    ["PageDown", "page_down"],
    ["ArrowUp", "line_up"],
    ["ArrowDown", "line_down"],
    ["Home", "top"],
    ["End", "bottom"],
  ];

  for (const platform of ["other", "mac"] as const) {
    describe(`on ${platform}`, () => {
      beforeEach(() => setPlatform(platform));
      afterEach(() => setPlatform(null));

      for (const [key, action] of cases) {
        it(`Shift+${key} scrolls the history on the primary screen`, () => {
          expect(scrollKeyAction({ key, shiftKey: true, ctrlKey: false, altKey: false, metaKey: false }, false)).toBe(
            action,
          );
        });

        it(`Shift+${key} is left to the program on the alternate screen`, () => {
          expect(scrollKeyAction({ key, shiftKey: true, ctrlKey: false, altKey: false, metaKey: false }, true)).toBeNull();
        });
      }
    });
  }

  it("needs Shift alone: bare keys and other modifiers stay the program's", () => {
    const base = { shiftKey: false, ctrlKey: false, altKey: false, metaKey: false };
    expect(scrollKeyAction({ ...base, key: "PageUp" }, false)).toBeNull();
    expect(scrollKeyAction({ ...base, key: "ArrowUp" }, false)).toBeNull();
    expect(scrollKeyAction({ ...base, key: "PageUp", shiftKey: true, ctrlKey: true }, false)).toBeNull();
    expect(scrollKeyAction({ ...base, key: "ArrowUp", shiftKey: true, altKey: true }, false)).toBeNull();
    expect(scrollKeyAction({ ...base, key: "Home", shiftKey: true, metaKey: true }, false)).toBeNull();
  });

  it("ignores keys that are not history-scroll keys", () => {
    const shift = { shiftKey: true, ctrlKey: false, altKey: false, metaKey: false };
    expect(scrollKeyAction({ ...shift, key: "ArrowLeft" }, false)).toBeNull();
    expect(scrollKeyAction({ ...shift, key: "ArrowRight" }, false)).toBeNull();
    expect(scrollKeyAction({ ...shift, key: "A" }, false)).toBeNull();
  });
});

describe("InputController history-scroll keys", () => {
  function scrollHarness(altScreen: { on: boolean }): { h: Harness; actions: ScrollKeyAction[] } {
    const actions: ScrollKeyAction[] = [];
    const h = makeHarness({ isAltScreen: () => altScreen.on, onScrollKey: (a) => actions.push(a) });
    return { h, actions };
  }

  for (const platform of ["other", "mac"] as const) {
    it(`moves the view and keeps Shift+PgUp/↑/Home/End from the program (${platform})`, () => {
      setPlatform(platform);
      try {
        const { h, actions } = scrollHarness({ on: false });
        const keys = ["PageUp", "PageDown", "ArrowUp", "ArrowDown", "Home", "End"];
        const events = keys.map((key) => new KeyboardEvent("keydown", { key, shiftKey: true, bubbles: true, cancelable: true }));
        for (const ev of events) h.textarea.dispatchEvent(ev);
        expect(actions).toEqual(["page_up", "page_down", "line_up", "line_down", "top", "bottom"]);
        expect(h.onKey).toEqual([]);
        for (const ev of events) expect(ev.defaultPrevented).toBe(true);
        h.controller.destroy();
      } finally {
        setPlatform(null);
      }
    });
  }

  it("sends the Shift-encoded keys to the program on the alternate screen", () => {
    const { h, actions } = scrollHarness({ on: true });
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", shiftKey: true, bubbles: true }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", shiftKey: true, bubbles: true }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "End", shiftKey: true, bubbles: true }));
    expect(actions).toEqual([]);
    expect(h.onKey).toEqual([
      { key: { kind: "page_up" }, mods: MOD_SHIFT },
      { key: { kind: "up" }, mods: MOD_SHIFT },
      { key: { kind: "end" }, mods: MOD_SHIFT },
    ]);
    h.controller.destroy();
  });

  it("follows the screen live: leaving the alternate screen gives the keys back to the view", () => {
    const alt = { on: true };
    const { h, actions } = scrollHarness(alt);
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", shiftKey: true, bubbles: true }));
    alt.on = false;
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", shiftKey: true, bubbles: true }));
    expect(h.onKey).toEqual([{ key: { kind: "page_up" }, mods: MOD_SHIFT }]);
    expect(actions).toEqual(["page_up"]);
    h.controller.destroy();
  });

  it("leaves unshifted keys and other chords to the program", () => {
    const { h, actions } = scrollHarness({ on: false });
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", bubbles: true }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", ctrlKey: true, shiftKey: true, bubbles: true }));
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "a", shiftKey: true, bubbles: true }));
    expect(actions).toEqual([]);
    expect(h.onKey).toEqual([
      { key: { kind: "page_up" }, mods: 0 },
      { key: { kind: "up" }, mods: MOD_CTRL | MOD_SHIFT },
      { key: { kind: "char", ch: "a" }, mods: MOD_SHIFT },
    ]);
    h.controller.destroy();
  });

  it("without a scroll handler the keys reach the program as before", () => {
    const h = makeHarness();
    h.textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", shiftKey: true, bubbles: true }));
    expect(h.onKey).toEqual([{ key: { kind: "page_up" }, mods: MOD_SHIFT }]);
    h.controller.destroy();
  });
});

describe("autoScrollLines", () => {
  // Rows from y=0 to y=300, 20px each: the edge band is a quarter row (5px).
  it("is 0 inside the rows and outside the thin edge bands", () => {
    expect(autoScrollLines(150, 0, 300, 20)).toBe(0);
    expect(autoScrollLines(5, 0, 300, 20)).toBe(0);
    expect(autoScrollLines(295, 0, 300, 20)).toBe(0);
  });

  it("scrolls up above the top and down below the bottom, one line at the edge", () => {
    expect(autoScrollLines(4, 0, 300, 20)).toBe(1);
    expect(autoScrollLines(-1, 0, 300, 20)).toBe(1);
    expect(autoScrollLines(296, 0, 300, 20)).toBe(-1);
    expect(autoScrollLines(301, 0, 300, 20)).toBe(-1);
  });

  it("grows a line per row of distance, up to the cap", () => {
    expect(autoScrollLines(-20, 0, 300, 20)).toBe(2);
    expect(autoScrollLines(-60, 0, 300, 20)).toBe(4);
    expect(autoScrollLines(360, 0, 300, 20)).toBe(-4);
    expect(autoScrollLines(-100_000, 0, 300, 20)).toBe(AUTOSCROLL_MAX_LINES);
    expect(autoScrollLines(100_000, 0, 300, 20)).toBe(-AUTOSCROLL_MAX_LINES);
  });

  it("never scrolls without a grid", () => {
    expect(autoScrollLines(-50, 0, 0, 20)).toBe(0);
    expect(autoScrollLines(-50, 0, 300, 0)).toBe(0);
  });
});

describe("columnAndSide", () => {
  // 10px cells, 40 columns.
  it("names the half of the cell under the pointer", () => {
    expect(columnAndSide(52, 10, 40)).toEqual({ col: 5, side: "left" });
    expect(columnAndSide(57, 10, 40)).toEqual({ col: 5, side: "right" });
    expect(columnAndSide(0, 10, 40)).toEqual({ col: 0, side: "left" });
  });

  it("clamps off the sides to the outer edges of the line", () => {
    expect(columnAndSide(-30, 10, 40)).toEqual({ col: 0, side: "left" });
    expect(columnAndSide(401, 10, 40)).toEqual({ col: 39, side: "right" });
    expect(columnAndSide(9999, 10, 40)).toEqual({ col: 39, side: "right" });
  });

  it("falls back to the start without a grid", () => {
    expect(columnAndSide(50, 10, 0)).toEqual({ col: 0, side: "left" });
    expect(columnAndSide(50, 0, 40)).toEqual({ col: 0, side: "left" });
  });
});

describe("InputController selection sides", () => {
  it("sends the half of the cell with start and update", () => {
    const h = makeHarness();
    h.element.dispatchEvent(new MouseEvent("mousedown", { clientX: 57, clientY: 5, button: 0, bubbles: true }));
    h.element.dispatchEvent(new MouseEvent("mousemove", { clientX: 52, clientY: 25, buttons: 1, bubbles: true }));
    // Dragged back off the left of the pane: the left half of column 0.
    h.element.dispatchEvent(new MouseEvent("mousemove", { clientX: -30, clientY: 25, buttons: 1, bubbles: true }));
    expect(h.onSelection).toEqual([
      { op: "start", point: { row: 0, col: 5 }, side: "right", kind: "simple" },
      { op: "update", point: { row: 1, col: 5 }, side: "left", kind: "simple" },
      { op: "update", point: { row: 1, col: 0 }, side: "left", kind: "simple" },
    ]);
    h.controller.destroy();
  });
});

describe("InputController drag-selection auto-scroll", () => {
  // The harness grid: 40x15 cells of 10x20px at the element's origin, so
  // the rows span y=0..300.
  let harnesses: Harness[] = [];
  const harness = (opts: Partial<InputControllerOptions> = {}): Harness => {
    const h = makeHarness(opts);
    harnesses.push(h);
    return h;
  };
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    for (const h of harnesses) h.controller.destroy();
    harnesses = [];
    vi.useRealTimers();
  });

  const press = (h: Harness, init: MouseEventInit = {}) =>
    h.element.dispatchEvent(
      new MouseEvent("mousedown", { clientX: 55, clientY: 105, button: 0, detail: 1, bubbles: true, ...init }),
    );
  const drag = (h: Harness, clientX: number, clientY: number, init: MouseEventInit = {}) =>
    h.element.dispatchEvent(
      new MouseEvent("mousemove", { clientX, clientY, buttons: 1, button: 0, bubbles: true, ...init }),
    );
  /** A pointer event as the browser sends it; built on MouseEvent so it
   *  does not depend on the DOM shim's PointerEvent. */
  const pointer = (h: Harness, type: string, init: MouseEventInit & { pointerId?: number } = {}) => {
    const ev = new MouseEvent(type, { bubbles: true, ...init });
    Object.defineProperty(ev, "pointerId", { value: init.pointerId ?? 1 });
    h.element.dispatchEvent(ev);
  };
  const scrollUpdates = (h: Harness) => h.onSelection.filter((op) => op.op === "scroll_update");

  it("does nothing while the drag stays inside the rows", () => {
    const h = harness();
    press(h);
    drag(h, 155, 205);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS * 5);
    expect(scrollUpdates(h)).toEqual([]);
    expect(h.controller.autoScrolling).toBe(false);
  });

  it("scrolls up past the top and extends the selection to the top row each tick", () => {
    const h = harness();
    press(h);
    drag(h, 55, -30); // 35px past the band: two lines a tick
    expect(scrollUpdates(h)).toEqual([]); // the first step waits a tick
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h)).toEqual([
      { op: "scroll_update", delta: 2, point: { row: 0, col: 5 }, side: "right", kind: "simple" },
    ]);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS * 2);
    expect(scrollUpdates(h).length).toBe(3);
  });

  it("scrolls down past the bottom to the last row, column clamped, keeping the click kind", () => {
    const h = harness();
    press(h, { detail: 3 });
    drag(h, 999, 330);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h)).toEqual([
      { op: "scroll_update", delta: -2, point: { row: 14, col: 39 }, side: "right", kind: "lines" },
    ]);
  });

  it("scrolling up with the pointer left of the text extends to the start of the line", () => {
    const h = harness();
    press(h);
    drag(h, -40, -30);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h)).toEqual([
      { op: "scroll_update", delta: 2, point: { row: 0, col: 0 }, side: "left", kind: "simple" },
    ]);
  });

  it("speeds up as the pointer moves further past the edge", () => {
    const h = harness();
    press(h);
    drag(h, 55, -10);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    drag(h, 55, -100);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    drag(h, 55, -400);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h).map((op) => (op.op === "scroll_update" ? op.delta : 0))).toEqual([1, 6, 20]);
  });

  it("keeps scrolling on pointer moves alone (the pointer outside the window)", () => {
    const h = harness();
    press(h);
    pointer(h, "pointermove", { clientX: 55, clientY: 340, buttons: 1 });
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h).length).toBe(1);
  });

  const stops: [string, (h: Harness) => void][] = [
    ["the pointer comes back inside", (h) => drag(h, 55, 105)],
    [
      "mouseup",
      (h) => h.element.dispatchEvent(new MouseEvent("mouseup", { clientX: 55, clientY: -30, button: 0, bubbles: true })),
    ],
    ["pointerup", (h) => pointer(h, "pointerup")],
    ["pointer cancel", (h) => pointer(h, "pointercancel")],
    ["losing pointer capture", (h) => pointer(h, "lostpointercapture")],
    ["the window losing focus", () => window.dispatchEvent(new Event("blur"))],
    ["the pane being switched away (cancelDrag)", (h) => h.controller.cancelDrag()],
    ["a move with the button already up", (h) => drag(h, 55, -30, { buttons: 0 })],
    ["the controller being destroyed", (h) => h.controller.destroy()],
  ];
  it.each(stops)("stops on %s", (_name, stop) => {
    const h = harness();
    press(h);
    drag(h, 55, -30);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(h.controller.autoScrolling).toBe(true);
    stop(h);
    expect(h.controller.autoScrolling).toBe(false);
    const before = scrollUpdates(h).length;
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS * 5);
    expect(scrollUpdates(h).length).toBe(before);
  });

  it("stops when the program turns mouse reporting on mid-drag", () => {
    let captured = false;
    const h = harness({ hasMouseCapture: () => captured });
    press(h);
    drag(h, 55, -30);
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h).length).toBe(1);
    captured = true;
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS * 5);
    expect(scrollUpdates(h).length).toBe(1);
    expect(h.controller.autoScrolling).toBe(false);
  });

  it("never selects or scrolls locally while the program has mouse reporting on", () => {
    const h = harness({ hasMouseCapture: () => true });
    const capture = vi.fn();
    h.element.setPointerCapture = capture;
    pointer(h, "pointerdown", { pointerId: 3, button: 0 });
    press(h);
    drag(h, 55, -30);
    pointer(h, "pointermove", { clientX: 55, clientY: -30, buttons: 1 });
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS * 5);
    expect(h.onSelection).toEqual([]);
    expect(h.controller.autoScrolling).toBe(false);
    expect(capture).not.toHaveBeenCalled();
    // The drag went to the program as mouse events.
    expect(h.onMouse.some((ev) => ev.kind === "drag")).toBe(true);
  });

  it("Shift takes the drag back from mouse reporting, auto-scroll included", () => {
    const h = harness({ hasMouseCapture: () => true });
    press(h, { shiftKey: true });
    drag(h, 55, -30, { shiftKey: true });
    vi.advanceTimersByTime(AUTOSCROLL_TICK_MS);
    expect(scrollUpdates(h).length).toBe(1);
  });

  it("captures the pointer for a local drag-selection only", () => {
    const h = harness();
    const capture = vi.fn();
    h.element.setPointerCapture = capture;
    pointer(h, "pointerdown", { pointerId: 7, button: 0 });
    press(h);
    expect(capture).toHaveBeenCalledWith(7);

    // A link click starts no selection, so it takes no capture.
    capture.mockClear();
    pointer(h, "pointerdown", { pointerId: 8, button: 0 });
    press(h, { ctrlKey: true });
    expect(capture).not.toHaveBeenCalled();
  });
});
