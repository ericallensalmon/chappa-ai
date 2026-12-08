// The hotkey for "Start work from text…": none until the person sets one
// (in that dialog). Pressing it reads the clipboard, so it must be a chord
// nobody types by accident and that nothing else in the app already means:
// the app modifier plus Shift or Alt, on a letter, a digit or a function
// key, and not one of the app's own chords or the copy and paste keys.
// Kept per machine in local storage, like the other remembered choices.

import { navTabFor } from "./nav_bar";
import { hasAppMod, isMac, shortcutLabel } from "./platform";
import { isAppChord } from "./term/input";

export const HOTKEY_STORAGE_KEY = "chappa-ai.work-text.hotkey";

type KeyInfo = Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">;

/** The key part of a chord, from the physical key: `K`, `7`, `F5`; null
 *  for anything else. */
function keyName(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  return null;
}

/** The chord `e` would set, as `Mod[+Alt][+Shift]+<key>`. */
export function hotkeyOf(e: KeyInfo): string | null {
  const key = keyName(e.code);
  // hasAppMod: the app modifier without the other of Ctrl / Cmd.
  if (key === null || !hasAppMod(e)) return null;
  if (!e.shiftKey && !e.altKey) return null;
  return ["Mod", ...(e.altKey ? ["Alt"] : []), ...(e.shiftKey ? ["Shift"] : []), key].join("+");
}

/** Chords a terminal keeps for copy and paste. */
const RESERVED = new Set(["Mod+Shift+C", "Mod+Shift+V", "Mod+Shift+X"]);

/** Why `e` cannot be the hotkey, or null when it can. */
export function hotkeyRefusal(e: KeyInfo): string | null {
  if (keyName(e.code) === null) return "use a letter, a digit or a function key";
  if (hotkeyOf(e) === null) return `hold ${isMac() ? "Cmd" : "Ctrl"} and Shift or Alt with the key`;
  const spec = hotkeyOf(e)!;
  if (isAppChord(e) || navTabFor(e as KeyboardEvent) !== null || RESERVED.has(spec)) return `${shortcutLabel(spec)} is already used by the app`;
  return null;
}

/** Whether `e` is the chord `spec`. */
export function matchesHotkey(e: KeyInfo, spec: string | null): boolean {
  return spec !== null && spec !== "" && hotkeyOf(e) === spec;
}

/** The saved chord, or null (none, or not one this build would set). */
export function readHotkey(storage: Pick<Storage, "getItem"> | undefined = globalThis.localStorage): string | null {
  let v: string | null = null;
  try {
    v = storage?.getItem(HOTKEY_STORAGE_KEY) ?? null;
  } catch {
    return null;
  }
  return v !== null && /^Mod(\+Alt)?(\+Shift)?\+([A-Z0-9]|F[0-9]{1,2})$/.test(v) && /\+(Alt|Shift)\+/.test(v) ? v : null;
}

/** Save the chord (null clears it). */
export function writeHotkey(spec: string | null, storage: Pick<Storage, "setItem" | "removeItem"> | undefined = globalThis.localStorage): void {
  try {
    if (spec === null) storage?.removeItem(HOTKEY_STORAGE_KEY);
    else storage?.setItem(HOTKEY_STORAGE_KEY, spec);
  } catch {
    // Storage refused: the chord lasts for this session only.
  }
}
