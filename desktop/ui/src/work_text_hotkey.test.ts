// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { setPlatform } from "./platform";
import { HOTKEY_STORAGE_KEY, hotkeyOf, hotkeyRefusal, matchesHotkey, readHotkey, writeHotkey } from "./work_text_hotkey";

const key = (code: string, mods: { ctrl?: boolean; alt?: boolean; shift?: boolean; meta?: boolean } = {}): KeyboardEvent =>
  new KeyboardEvent("keydown", {
    code,
    key: code.startsWith("Key") ? code.slice(3).toLowerCase() : code.startsWith("Digit") ? code.slice(5) : code,
    ctrlKey: !!mods.ctrl,
    altKey: !!mods.alt,
    shiftKey: !!mods.shift,
    metaKey: !!mods.meta,
  });

beforeEach(() => {
  setPlatform("other");
  window.localStorage.clear();
});
afterEach(() => setPlatform(null));

describe("start work from text: the hotkey", () => {
  it("is unbound until the person sets one", () => {
    expect(readHotkey()).toBeNull();
    expect(matchesHotkey(key("KeyK", { ctrl: true, shift: true }), readHotkey())).toBe(false);
  });

  it("takes the app modifier with Shift or Alt on a letter, digit or function key", () => {
    expect(hotkeyOf(key("KeyK", { ctrl: true, shift: true }))).toBe("Mod+Shift+K");
    expect(hotkeyOf(key("KeyK", { ctrl: true, alt: true }))).toBe("Mod+Alt+K");
    expect(hotkeyOf(key("F8", { ctrl: true, alt: true, shift: true }))).toBe("Mod+Alt+Shift+F8");
    // A key typed on its own, or with one modifier, is text or a terminal key.
    expect(hotkeyOf(key("KeyK"))).toBeNull();
    expect(hotkeyOf(key("KeyK", { ctrl: true }))).toBeNull();
    expect(hotkeyOf(key("KeyK", { shift: true, alt: true }))).toBeNull();
    expect(hotkeyOf(key("Enter", { ctrl: true, shift: true }))).toBeNull();
    expect(hotkeyRefusal(key("KeyK", { ctrl: true }))).toMatch(/Shift or Alt/);
    expect(hotkeyRefusal(key("KeyK", { ctrl: true, shift: true }))).toBeNull();
  });

  it("refuses the app's own chords and the copy and paste keys", () => {
    for (const code of ["KeyT", "KeyW", "KeyS", "KeyA", "KeyP", "KeyD", "Digit1", "KeyC", "KeyV"]) {
      expect(hotkeyRefusal(key(code, { ctrl: true, shift: true })), code).toMatch(/already used/);
    }
  });

  it("is saved, read back and cleared; a stored value it would not set is ignored", () => {
    writeHotkey("Mod+Shift+K");
    expect(readHotkey()).toBe("Mod+Shift+K");
    expect(matchesHotkey(key("KeyK", { ctrl: true, shift: true }), readHotkey())).toBe(true);
    expect(matchesHotkey(key("KeyJ", { ctrl: true, shift: true }), readHotkey())).toBe(false);
    writeHotkey(null);
    expect(readHotkey()).toBeNull();
    for (const bad of ["K", "Mod+K", "Ctrl+Shift+K", "Mod+Shift+K+J", "Mod+Shift+Enter"]) {
      window.localStorage.setItem(HOTKEY_STORAGE_KEY, bad);
      expect(readHotkey(), bad).toBeNull();
    }
  });
});
