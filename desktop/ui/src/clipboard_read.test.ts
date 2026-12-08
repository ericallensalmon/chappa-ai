// The clipboard is read only when the person asks: "Start work from text…"
// (its button and its hotkey both land in `startWorkFromText`, the one
// caller of `readClipboardText`) and a terminal's Paste menu entry. Nothing
// reads it on a timer, on focus or on its own.
import { describe, expect, it } from "vitest";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";

const SRC = join(process.cwd(), "src");

function sources(dir = SRC): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = join(dir, e.name);
    if (e.isDirectory()) return e.name === "__snapshots__" ? [] : sources(p);
    return e.name.endsWith(".ts") && !e.name.endsWith(".test.ts") ? [p] : [];
  });
}

const rel = (f: string): string => relative(SRC, f).split("\\").join("/");

describe("clipboard reads", () => {
  it("the clipboard is read only by the start work from text action and a terminal's Paste", () => {
    const calls: string[] = [];
    for (const f of sources()) {
      const text = readFileSync(f, "utf8");
      const found = [...text.matchAll(/readClipboardText\(|"read_clipboard_text"|clipboard\.readText\(|clipboard\.read\(/g)].length;
      for (let i = 0; i < found; i++) calls.push(rel(f));
    }
    // ipc.ts defines the call (its name and its command), app.ts calls it
    // once, and the terminal panel's Paste reads once.
    expect(calls.sort()).toEqual(["app.ts", "ipc.ts", "ipc.ts", "term/panel.ts"]);
    const owners: [string, string, string][] = [
      ["app.ts", "readClipboardText(", "private async startWorkFromText("],
      ["term/panel.ts", "clipboard.readText(", "private async pasteFromClipboard("],
    ];
    for (const [file, read, owner] of owners) {
      const text = readFileSync(join(SRC, file), "utf8");
      const at = text.indexOf(read);
      const method = text.lastIndexOf(owner, at);
      expect(method, file).toBeGreaterThan(0);
      // No other method starts between the action and the read.
      expect(text.slice(method + 1, at), file).not.toMatch(/\n {2}(private |async |public )?[a-zA-Z]+\(/);
    }
  });
});
