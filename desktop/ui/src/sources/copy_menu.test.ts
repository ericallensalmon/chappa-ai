// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setPlatform } from "../platform";
import {
  CopyMenu,
  cleanText,
  copyFormats,
  copyKey,
  copyRow,
  linkProblem,
  prCopyId,
  prepareCopy,
  writeClip,
  type ClipText,
  type CopyData,
  type CopyRow,
} from "./copy_menu";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

const FULL: CopyData = { id: "ABC-1", title: "Add a health route", url: "https://tracker.example/ABC-1" };

function harness(data: CopyData | null = FULL) {
  const said: [string, string | undefined][] = [];
  const clips: ClipText[] = [];
  const write = vi.fn(async (c: ClipText) => {
    clips.push(c);
    return c.html !== undefined;
  });
  const host = document.createElement("div");
  document.body.appendChild(host);
  const menu = new CopyMenu(host, { say: (t, k) => void said.push([t, k]), write });
  const row = document.createElement("div");
  row.className = "chappa-dt-row";
  const title = document.createElement("button");
  title.textContent = "title";
  row.appendChild(title);
  host.appendChild(row);
  const rowOf = (): CopyRow | null => (data ? { key: "r1", data } : null);
  const button = menu.button(rowOf);
  if (data) CopyMenu.paintButton(button, data);
  row.appendChild(button);
  menu.bindRow(row, rowOf);
  return { said, clips, write, host, menu, row, title, button };
}

const items = (host: HTMLElement): string[] =>
  [...host.querySelectorAll<HTMLElement>(".chappa-copy-item")].map((i) => i.dataset.format!);
const keydown = (el: Element, key: string, over: KeyboardEventInit = {}): KeyboardEvent => {
  const e = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...over });
  el.dispatchEvent(e);
  return e;
};

beforeEach(() => setPlatform("other"));
afterEach(() => {
  setPlatform(null);
  document.body.textContent = "";
  window.getSelection()?.removeAllRanges();
});

describe("what a row copies", () => {
  it("a PR's ID is repo#number; a number that carries its own mark keeps it", () => {
    expect(prCopyId("owner/repo", "12")).toBe("owner/repo#12");
    expect(prCopyId("owner/repo", "#12")).toBe("owner/repo#12");
    expect(prCopyId("group/project", "!7")).toBe("group/project!7");
    expect(prCopyId("", "12")).toBe("#12");
    expect(prCopyId("owner/repo", " ")).toBeNull();
  });

  it("offers only the formats whose data exists", () => {
    expect(copyFormats(FULL)).toEqual(["id-title", "id", "link", "rich"]);
    expect(copyFormats({ ...FULL, url: null })).toEqual(["id-title", "id"]);
    expect(copyFormats({ ...FULL, title: null })).toEqual(["id", "link", "rich"]);
    expect(copyFormats({ id: null, title: "Nightly build failed", url: "https://ci.example/1" })).toEqual(["link", "rich"]);
    expect(copyFormats({ id: "  ", title: null, url: "   " })).toEqual([]);
    expect(copyFormats({ id: null, title: null, url: null })).toEqual([]);
  });

  it("each format copies its own text", () => {
    expect(prepareCopy(FULL, "id")).toMatchObject({ ok: true, clip: { plain: "ABC-1" } });
    expect(prepareCopy(FULL, "id-title")).toMatchObject({ ok: true, clip: { plain: "ABC-1 Add a health route" } });
    expect(prepareCopy(FULL, "link")).toMatchObject({ ok: true, clip: { plain: "https://tracker.example/ABC-1" } });
    expect(prepareCopy(FULL, "rich")).toEqual({
      ok: true,
      clip: {
        plain: "[ABC-1 Add a health route](https://tracker.example/ABC-1)",
        html: '<a href="https://tracker.example/ABC-1">ABC-1 Add a health route</a>',
      },
      what: "a link to ABC-1",
      removed: 0,
    });
  });

  it("a titled link escapes its text for HTML and Markdown, and the URL's parentheses for Markdown", () => {
    const p = prepareCopy({ id: "#3", title: `Fix <b> & "quotes" [x]`, url: "https://wiki.example/a_(b)?q=1&r=2" }, "rich");
    expect(p).toMatchObject({
      ok: true,
      clip: {
        plain: "[#3 Fix <b> & \"quotes\" \\[x\\]](https://wiki.example/a_%28b%29?q=1&r=2)",
        html: '<a href="https://wiki.example/a_(b)?q=1&amp;r=2">#3 Fix &lt;b&gt; &amp; &quot;quotes&quot; [x]</a>',
      },
    });
  });

  it("a row with a title and no ID copies a titled link named by its title", () => {
    const p = prepareCopy({ id: null, title: "Nightly build failed", url: "https://ci.example/1" }, "rich");
    expect(p).toMatchObject({ ok: true, clip: { plain: "[Nightly build failed](https://ci.example/1)" } });
  });

  it("missing data says so instead of copying", () => {
    expect(prepareCopy({ ...FULL, url: null }, "link")).toEqual({ ok: false, reason: "ABC-1 has no link to copy." });
    expect(prepareCopy({ ...FULL, id: null }, "id")).toEqual({ ok: false, reason: "This row has no ID to copy." });
  });

  it("copied text drops hidden characters and says how many; line breaks become spaces", () => {
    expect(cleanText("ABC-1​")).toEqual({ text: "ABC-1", removed: 1 });
    expect(cleanText("a‮b⁦c﻿\u0007")).toEqual({ text: "abc", removed: 4 });
    expect(cleanText(" two\nlines\r\n\tand a tab ")).toEqual({ text: "two lines and a tab", removed: 0 });
    const p = prepareCopy({ id: "ABC‍-1", title: "Pay ‮NOW‬", url: null }, "id-title");
    expect(p).toMatchObject({ ok: true, clip: { plain: "ABC-1 Pay NOW" }, removed: 3 });
    // An ID made only of hidden characters is no ID.
    expect(copyFormats({ id: "​‌", title: "x", url: null })).toEqual([]);
  });

  it("a link with hidden characters, spaces or another scheme is refused, never altered", () => {
    expect(linkProblem("https://tracker.example/ABC-1")).toBeNull();
    expect(linkProblem("http://localhost:8080/x")).toBeNull();
    expect(linkProblem("https://tracker.example/‮exe.txt")).toMatch(/hidden characters/);
    expect(linkProblem("https://tracker.example/a b")).toMatch(/spaces/);
    expect(linkProblem("javascript:alert(1)")).toMatch(/only http and https/);
    expect(linkProblem("not a link")).toMatch(/spaces/);
    expect(linkProblem("nolink")).toMatch(/not a valid link/);
    const bad = { ...FULL, url: "https://tracker.example/​ABC-1" };
    expect(prepareCopy(bad, "link")).toEqual({ ok: false, reason: "The link of ABC-1 was not copied: it has spaces or hidden characters." });
    expect(prepareCopy(bad, "rich").ok).toBe(false);
  });
});

describe("the clipboard", () => {
  const realClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  const realItem = (globalThis as { ClipboardItem?: unknown }).ClipboardItem;
  afterEach(() => {
    if (realClipboard) Object.defineProperty(navigator, "clipboard", realClipboard);
    else delete (navigator as { clipboard?: unknown }).clipboard;
    (globalThis as { ClipboardItem?: unknown }).ClipboardItem = realItem;
  });

  function fakeBoard(write?: (items: unknown[]) => Promise<void>) {
    const board = { writeText: vi.fn(async () => {}), ...(write ? { write: vi.fn(write) } : {}) };
    Object.defineProperty(navigator, "clipboard", { value: board, configurable: true });
    return board;
  }

  class FakeItem {
    constructor(readonly parts: Record<string, Blob>) {}
  }

  it("a titled link goes as HTML with a plain twin where the webview has a rich clipboard", async () => {
    (globalThis as { ClipboardItem?: unknown }).ClipboardItem = FakeItem;
    const board = fakeBoard(async () => {});
    expect(await writeClip({ plain: "[a](https://x.example)", html: '<a href="https://x.example">a</a>' })).toBe(true);
    const item = (board.write!.mock.calls[0][0] as FakeItem[])[0];
    expect(Object.keys(item.parts).sort()).toEqual(["text/html", "text/plain"]);
    expect(await item.parts["text/plain"].text()).toBe("[a](https://x.example)");
    expect(board.writeText).not.toHaveBeenCalled();
  });

  it("falls back to the plain text where the rich write is missing or refused", async () => {
    (globalThis as { ClipboardItem?: unknown }).ClipboardItem = FakeItem;
    let board = fakeBoard(async () => {
      throw new Error("NotAllowedError");
    });
    expect(await writeClip({ plain: "[a](https://x.example)", html: "<a>" })).toBe(false);
    expect(board.writeText).toHaveBeenCalledWith("[a](https://x.example)");
    delete (globalThis as { ClipboardItem?: unknown }).ClipboardItem;
    board = fakeBoard(async () => {});
    expect(await writeClip({ plain: "p", html: "<a>" })).toBe(false);
    expect(board.write).not.toHaveBeenCalled();
    expect(board.writeText).toHaveBeenCalledWith("p");
  });

  it("plain formats only ever write text", async () => {
    (globalThis as { ClipboardItem?: unknown }).ClipboardItem = FakeItem;
    const board = fakeBoard(async () => {});
    expect(await writeClip({ plain: "ABC-1" })).toBe(false);
    expect(board.write).not.toHaveBeenCalled();
    expect(board.writeText).toHaveBeenCalledWith("ABC-1");
  });

  it("says what was copied, when it went as Markdown, how many hidden characters it dropped, and a failure", async () => {
    const said: string[] = [];
    const say = (t: string): void => void said.push(t);
    await copyRow({ say, write: async () => false }, FULL, "id-title");
    await copyRow({ say, write: async () => false }, FULL, "rich");
    await copyRow({ say, write: async () => true }, FULL, "rich");
    await copyRow({ say, write: async () => false }, { ...FULL, title: "a​b" }, "id-title");
    await copyRow({ say, write: async () => Promise.reject(new Error("denied")) }, FULL, "id");
    await copyRow({ say, write: async () => false }, { ...FULL, url: null }, "link");
    expect(said).toEqual([
      "Copied ABC-1 Add a health route",
      "Copied a link to ABC-1 as Markdown",
      "Copied a link to ABC-1",
      "Copied ABC-1 ab (removed 1 hidden character)",
      "Not copied: denied",
      "ABC-1 has no link to copy.",
    ]);
  });
});

describe("CopyMenu", () => {
  it("the copy button opens the menu with the row's formats and their keys; a choice copies and closes it", async () => {
    const h = harness();
    expect(h.button.getAttribute("aria-label")).toBe("Copy");
    expect(h.button.getAttribute("aria-haspopup")).toBe("menu");
    h.button.click();
    expect(h.button.getAttribute("aria-expanded")).toBe("true");
    expect(items(h.host)).toEqual(["id-title", "id", "link", "rich"]);
    expect([...h.host.querySelectorAll(".chappa-copy-item")].map((i) => i.textContent)).toEqual([
      "Copy ID + titleCtrl+C",
      "Copy ID",
      "Copy linkCtrl+Shift+C",
      "Copy as link",
    ]);
    expect(h.host.querySelector(".chappa-copy-menu")?.getAttribute("role")).toBe("menu");
    expect(document.activeElement).toBe(h.host.querySelector(".chappa-copy-item"));
    h.host.querySelector<HTMLButtonElement>('.chappa-copy-item[data-format="rich"]')!.click();
    await FLUSH();
    expect(h.clips).toEqual([{ plain: "[ABC-1 Add a health route](https://tracker.example/ABC-1)", html: '<a href="https://tracker.example/ABC-1">ABC-1 Add a health route</a>' }]);
    expect(h.said).toEqual([["Copied a link to ABC-1", "info"]]);
    expect(h.host.querySelector(".chappa-copy-menu")).toBeNull();
    expect(h.button.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(h.button);
    h.menu.dispose();
  });

  it("a second click on the button closes it; a click outside closes it", () => {
    const h = harness();
    h.button.click();
    h.button.click();
    expect(h.host.querySelector(".chappa-copy-menu")).toBeNull();
    h.button.click();
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(h.host.querySelector(".chappa-copy-menu")).toBeNull();
    h.menu.dispose();
  });

  it("a right-click on the row opens the same menu at the pointer", () => {
    const h = harness();
    const e = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 40, clientY: 30 });
    h.title.dispatchEvent(e);
    expect(e.defaultPrevented).toBe(true);
    const m = h.host.querySelector<HTMLElement>(".chappa-copy-menu")!;
    expect(m.style.left).toBe("40px");
    expect(m.style.top).toBe("30px");
    expect(items(h.host)).toEqual(["id-title", "id", "link", "rich"]);
    h.menu.dispose();
  });

  it("the keyboard: arrows, Home and End move, Escape closes back to the row without leaving the page, Tab closes", () => {
    const h = harness();
    const left = vi.fn();
    h.host.addEventListener("keydown", (e) => {
      if (e.key === "Escape") left();
    });
    h.row.focus();
    keydown(h.row, "F10", { shiftKey: true });
    const all = [...h.host.querySelectorAll<HTMLButtonElement>(".chappa-copy-item")];
    expect(document.activeElement).toBe(all[0]);
    keydown(all[0], "ArrowDown");
    expect(document.activeElement).toBe(all[1]);
    keydown(all[1], "ArrowUp");
    keydown(all[0], "ArrowUp");
    expect(document.activeElement).toBe(all[3]);
    keydown(all[3], "Home");
    expect(document.activeElement).toBe(all[0]);
    keydown(all[0], "End");
    expect(document.activeElement).toBe(all[3]);
    keydown(all[3], "Escape");
    expect(left).not.toHaveBeenCalled();
    expect(h.host.querySelector(".chappa-copy-menu")).toBeNull();
    expect(document.activeElement).toBe(h.row);
    keydown(h.row, "ContextMenu");
    keydown(h.host.querySelector(".chappa-copy-item")!, "Tab");
    expect(h.host.querySelector(".chappa-copy-menu")).toBeNull();
    h.menu.dispose();
  });

  it("with a row focused, Ctrl+C copies its ID and title and Ctrl+Shift+C its link", async () => {
    const h = harness();
    h.title.focus();
    const a = keydown(h.title, "c", { ctrlKey: true });
    const b = keydown(h.row, "C", { ctrlKey: true, shiftKey: true });
    await FLUSH();
    expect(a.defaultPrevented && b.defaultPrevented).toBe(true);
    expect(h.clips).toEqual([{ plain: "ABC-1 Add a health route" }, { plain: "https://tracker.example/ABC-1" }]);
    // Alt, the other modifier, or a plain c are not the copy keys.
    expect(keydown(h.row, "c", { ctrlKey: true, altKey: true }).defaultPrevented).toBe(false);
    expect(keydown(h.row, "c", { metaKey: true }).defaultPrevented).toBe(false);
    expect(keydown(h.row, "c").defaultPrevented).toBe(false);
    h.menu.dispose();
  });

  it("on macOS the copy keys are Cmd+C and Cmd+Shift+C", () => {
    setPlatform("mac");
    expect(copyKey(new KeyboardEvent("keydown", { key: "c", metaKey: true }))).toBe("id-title");
    expect(copyKey(new KeyboardEvent("keydown", { key: "c", metaKey: true, shiftKey: true }))).toBe("link");
    expect(copyKey(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }))).toBeNull();
  });

  it("selected text keeps the usual copy; a text field is never taken over", async () => {
    const h = harness();
    const range = document.createRange();
    range.selectNodeContents(h.title);
    window.getSelection()!.addRange(range);
    expect(keydown(h.row, "c", { ctrlKey: true }).defaultPrevented).toBe(false);
    window.getSelection()!.removeAllRanges();
    const field = document.createElement("input");
    h.row.appendChild(field);
    expect(keydown(field, "c", { ctrlKey: true }).defaultPrevented).toBe(false);
    await FLUSH();
    expect(h.clips).toEqual([]);
    h.menu.dispose();
  });

  it("missing data: a row without a title copies its ID on Ctrl+C, one without a link says so, one with nothing opens no menu", async () => {
    const h = harness({ id: "owner/repo#2", title: null, url: null });
    keydown(h.row, "c", { ctrlKey: true });
    keydown(h.row, "c", { ctrlKey: true, shiftKey: true });
    await FLUSH();
    expect(h.clips).toEqual([{ plain: "owner/repo#2" }]);
    // The refusal is said at once; the copy once the clipboard answered.
    expect(h.said).toEqual([
      ["owner/repo#2 has no link to copy.", "error"],
      ["Copied owner/repo#2", "info"],
    ]);
    h.button.click();
    expect(items(h.host)).toEqual(["id"]);
    h.menu.dispose();

    const none = harness({ id: null, title: null, url: null });
    expect(none.button.dataset.empty).toBe("");
    expect(none.button.tabIndex).toBe(-1);
    none.button.click();
    none.row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    expect(none.host.querySelector(".chappa-copy-menu")).toBeNull();
    none.menu.dispose();
  });

  it("the copy button keeps its place: it is hidden by visibility, never removed from the layout", () => {
    const h = harness();
    expect(h.button.hidden).toBe(false);
    expect(h.button.dataset.empty).toBeUndefined();
    CopyMenu.paintButton(h.button, { id: null, title: null, url: null });
    expect(h.button.hidden).toBe(false);
    expect(h.button.isConnected).toBe(true);
    expect(h.button.dataset.empty).toBe("");
    h.menu.dispose();
  });
});
