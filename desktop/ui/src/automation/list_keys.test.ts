// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { bindListKeys, listMove, moveIndex } from "./list_keys";

const press = (target: HTMLElement, init: KeyboardEventInit): KeyboardEvent => {
  const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(e);
  return e;
};

/** A host with `n` rows, each a title button and a menu button. */
function list(n: number): { host: HTMLElement; titles: HTMLButtonElement[]; menus: HTMLButtonElement[] } {
  const host = document.createElement("div");
  host.tabIndex = -1;
  const titles: HTMLButtonElement[] = [];
  const menus: HTMLButtonElement[] = [];
  for (let i = 0; i < n; i++) {
    const row = document.createElement("div");
    row.className = "chappa-dt-row";
    const title = document.createElement("button");
    title.textContent = `row ${i}`;
    const menu = document.createElement("button");
    menu.textContent = "⋯";
    row.append(title, menu);
    host.appendChild(row);
    titles.push(title);
    menus.push(menu);
  }
  document.body.appendChild(host);
  return { host, titles, menus };
}

afterEach(() => document.body.replaceChildren());

describe("listMove and moveIndex", () => {
  it("reads Down / j, Up / k, Home, End and Enter, and nothing with a modifier", () => {
    const k = (key: string, over: Partial<KeyboardEvent> = {}) => listMove({ key, ctrlKey: false, altKey: false, metaKey: false, isComposing: false, ...over });
    expect(["ArrowDown", "j", "ArrowUp", "k", "Home", "End", "Enter", "x"].map((key) => k(key))).toEqual(["next", "next", "prev", "prev", "first", "last", "open", null]);
    expect(k("j", { ctrlKey: true })).toBeNull();
    expect(k("ArrowDown", { altKey: true })).toBeNull();
    expect(k("k", { metaKey: true })).toBeNull();
    expect(k("Enter", { isComposing: true })).toBeNull();
  });

  it("starts at the first or last entry and stops at the ends", () => {
    expect(moveIndex("next", -1, 3)).toBe(0);
    expect(moveIndex("prev", -1, 3)).toBe(2);
    expect(moveIndex("next", 2, 3)).toBeNull();
    expect(moveIndex("prev", 0, 3)).toBeNull();
    expect(moveIndex("first", 2, 3)).toBe(0);
    expect(moveIndex("last", 0, 3)).toBe(2);
    expect(moveIndex("next", -1, 0)).toBeNull();
  });
});

describe("bindListKeys", () => {
  it("walks the entries from one to the next and back, from any control of a row", () => {
    const { host, titles, menus } = list(3);
    bindListKeys(host, { entries: () => titles, fromHost: true });
    host.focus();
    expect(press(host, { key: "j" }).defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(titles[0]);
    press(titles[0], { key: "ArrowDown" });
    expect(document.activeElement).toBe(titles[1]);
    menus[1].focus();
    press(menus[1], { key: "j" });
    expect(document.activeElement).toBe(titles[2]);
    // At the end the press is left alone.
    expect(press(titles[2], { key: "j" }).defaultPrevented).toBe(false);
    press(titles[2], { key: "k" });
    expect(document.activeElement).toBe(titles[1]);
    press(titles[1], { key: "Home" });
    expect(document.activeElement).toBe(titles[0]);
    press(titles[0], { key: "End" });
    expect(document.activeElement).toBe(titles[2]);
  });

  it("Enter on an entry opens it; Enter on another control of the row is that control's", () => {
    const { host, titles, menus } = list(2);
    const open = vi.fn();
    bindListKeys(host, { entries: () => titles, open });
    titles[1].focus();
    expect(press(titles[1], { key: "Enter" }).defaultPrevented).toBe(true);
    expect(open).toHaveBeenCalledWith(titles[1]);
    open.mockClear();
    expect(press(menus[0], { key: "Enter" }).defaultPrevented).toBe(false);
    expect(open).not.toHaveBeenCalled();
  });

  it("leaves typing in a field, presses outside the entries and the page itself alone unless asked", () => {
    const { host, titles } = list(2);
    const field = document.createElement("input");
    host.appendChild(field);
    const unbind = bindListKeys(host, { entries: () => titles });
    expect(press(field, { key: "j" }).defaultPrevented).toBe(false);
    expect(press(host, { key: "j" }).defaultPrevented).toBe(false);
    unbind();
    titles[0].focus();
    expect(press(titles[0], { key: "j" }).defaultPrevented).toBe(false);
    expect(document.activeElement).toBe(titles[0]);
  });
});
