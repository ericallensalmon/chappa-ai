// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { applySectionOrder, moveSectionBefore } from "./layout";
import { DRAG_THRESHOLD_PX, SectionSorter, dropSlot, inDocumentOrder, isRealMove, type SortableSection } from "./sortable";

function rect(top: number, bottom: number): DOMRect {
  return { top, bottom, left: 0, right: 200, width: 200, height: bottom - top, x: 0, y: top, toJSON: () => ({}) } as DOMRect;
}

/**
 * Three sections (a, b, c) in a column, 100px each, with a header holding a
 * label and a button. Moves are applied the way the app applies them: the
 * order is updated and the elements re-drawn from it.
 */
function build() {
  const host = document.createElement("div");
  const column = document.createElement("div");
  host.appendChild(column);
  document.body.appendChild(host);
  const sections: SortableSection[] = [];
  for (const id of ["g.a", "g.b", "g.c"]) {
    const block = document.createElement("div");
    block.dataset.id = id;
    const header = document.createElement("div");
    header.className = "chappa-subsection-header";
    const label = document.createElement("span");
    label.textContent = id.toUpperCase();
    const button = document.createElement("button");
    button.textContent = "+";
    header.append(label, button);
    block.appendChild(header);
    column.appendChild(block);
    sections.push({ id, header, els: [block] });
  }
  const layoutRects = (): void => {
    [...column.children].forEach((el, i) => {
      (el as HTMLElement).getBoundingClientRect = () => rect(i * 100, i * 100 + 100);
    });
  };
  layoutRects();
  let order = ["g.a", "g.b", "g.c"];
  const onMove = vi.fn((id: string, beforeId: string | null) => {
    order = moveSectionBefore(order, id, beforeId);
    applySectionOrder(sections, order);
    layoutRects();
  });
  const sorter = new SectionSorter({ sections: () => sections, onMove, menuHost: host });
  const header = (id: string): HTMLElement => sections.find((s) => s.id === id)!.header;
  const ids = (): string[] => [...column.children].map((el) => (el as HTMLElement).dataset.id!);
  const done = (): void => {
    sorter.dispose();
    host.remove();
  };
  return { host, column, sections, sorter, onMove, header, ids, done };
}

function pointer(target: EventTarget, type: string, clientY: number): void {
  target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientY }));
}

function key(target: HTMLElement, init: KeyboardEventInit): KeyboardEvent {
  const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(e);
  return e;
}

afterEach(() => {
  document.body.textContent = "";
});

describe("drop slots", () => {
  it("drops before the first section whose middle is below the pointer", () => {
    const mids = [50, 150, 250];
    expect(dropSlot(mids, 10)).toBe(0);
    expect(dropSlot(mids, 120)).toBe(1);
    expect(dropSlot(mids, 249)).toBe(2);
    expect(dropSlot(mids, 280)).toBe(3);
    expect(dropSlot([], 50)).toBe(0);
  });

  it("calls a drop right above or right below a section no move", () => {
    expect(isRealMove(1, 1)).toBe(false);
    expect(isRealMove(1, 2)).toBe(false);
    expect(isRealMove(1, 0)).toBe(true);
    expect(isRealMove(1, 3)).toBe(true);
  });

  it("reads the sections' order from the document", () => {
    const { sections, column, done } = build();
    column.prepend(sections[2].els[0]);
    expect(inDocumentOrder([...sections]).map((s) => s.id)).toEqual(["g.c", "g.a", "g.b"]);
    done();
  });
});

describe("SectionSorter dragging", () => {
  it("moves a section dragged by its header, showing where it will land, and the click that ends it does not fold", () => {
    const { header, ids, onMove, sections, done } = build();
    const folds = vi.fn();
    header("g.b").addEventListener("click", folds);
    pointer(header("g.b"), "pointerdown", 150);
    pointer(window, "pointermove", 280);
    // Past the last section's middle: the line is under the last section.
    expect(sections[2].els[0].classList.contains("chappa-drop-after")).toBe(true);
    expect(sections[1].els[0].classList.contains("chappa-section-dragging")).toBe(true);
    pointer(window, "pointerup", 280);
    header("g.b").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    expect(onMove).toHaveBeenCalledWith("g.b", null);
    expect(ids()).toEqual(["g.a", "g.c", "g.b"]);
    expect(folds).not.toHaveBeenCalled();
    // The line and the dimming are gone.
    for (const s of sections) {
      expect(s.els[0].classList.contains("chappa-drop-after")).toBe(false);
      expect(s.els[0].classList.contains("chappa-section-dragging")).toBe(false);
      expect(s.header.classList.contains("chappa-drop-before")).toBe(false);
    }
    done();
  });

  it("draws the line on the header it will land in front of", () => {
    const { header, ids, onMove, done } = build();
    pointer(header("g.c"), "pointerdown", 250);
    pointer(window, "pointermove", 40);
    expect(header("g.a").classList.contains("chappa-drop-before")).toBe(true);
    pointer(window, "pointerup", 40);
    expect(onMove).toHaveBeenCalledWith("g.c", "g.a");
    expect(ids()).toEqual(["g.c", "g.a", "g.b"]);
    done();
  });

  it("a press that hardly moves stays a click, and a drop back in place moves nothing", () => {
    const { header, onMove, done } = build();
    const folds = vi.fn();
    header("g.a").addEventListener("click", folds);
    pointer(header("g.a"), "pointerdown", 50);
    pointer(window, "pointermove", 50 + DRAG_THRESHOLD_PX - 1);
    pointer(window, "pointerup", 50 + DRAG_THRESHOLD_PX - 1);
    header("g.a").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    expect(folds).toHaveBeenCalledTimes(1);
    pointer(header("g.a"), "pointerdown", 50);
    pointer(window, "pointermove", 120);
    expect(document.querySelector(".chappa-drop-before, .chappa-drop-after")).toBeNull();
    pointer(window, "pointerup", 120);
    expect(onMove).not.toHaveBeenCalled();
    done();
  });

  it("a press on a header's button never starts a drag", () => {
    const { header, onMove, done } = build();
    pointer(header("g.a").querySelector("button")!, "pointerdown", 50);
    pointer(window, "pointermove", 280);
    pointer(window, "pointerup", 280);
    expect(onMove).not.toHaveBeenCalled();
    done();
  });

  it("a cancelled drag moves nothing", () => {
    const { header, onMove, done } = build();
    pointer(header("g.a"), "pointerdown", 50);
    pointer(window, "pointermove", 280);
    pointer(window, "pointercancel", 280);
    pointer(window, "pointerup", 280);
    expect(onMove).not.toHaveBeenCalled();
    done();
  });
});

describe("SectionSorter without a pointer", () => {
  it("makes the headers focusable and moves a focused one with Alt+Up / Alt+Down, keeping its focus", () => {
    const { header, ids, done } = build();
    expect(header("g.a").tabIndex).toBe(0);
    header("g.a").focus();
    expect(key(header("g.a"), { key: "ArrowDown", altKey: true }).defaultPrevented).toBe(true);
    expect(ids()).toEqual(["g.b", "g.a", "g.c"]);
    expect(document.activeElement).toBe(header("g.a"));
    key(header("g.a"), { key: "ArrowDown", altKey: true });
    expect(ids()).toEqual(["g.b", "g.c", "g.a"]);
    // At the end: nothing moves.
    key(header("g.a"), { key: "ArrowDown", altKey: true });
    expect(ids()).toEqual(["g.b", "g.c", "g.a"]);
    key(header("g.a"), { key: "ArrowUp", altKey: true });
    expect(ids()).toEqual(["g.b", "g.a", "g.c"]);
    // A plain arrow is not a move.
    key(header("g.a"), { key: "ArrowUp" });
    expect(ids()).toEqual(["g.b", "g.a", "g.c"]);
    done();
  });

  it("offers Move up / Move down on the header's menu, disabled at the ends", () => {
    const { header, ids, sorter, host, done } = build();
    const e = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 30, clientY: 40 });
    header("g.a").dispatchEvent(e);
    expect(e.defaultPrevented).toBe(true);
    const menu = sorter.openMenu!;
    expect(menu).not.toBeNull();
    expect(menu.parentElement).toBe(host);
    const up = menu.querySelector<HTMLButtonElement>('[data-action="move-up"]')!;
    const down = menu.querySelector<HTMLButtonElement>('[data-action="move-down"]')!;
    expect([up.textContent, down.textContent]).toEqual(["Move up", "Move down"]);
    expect(up.disabled).toBe(true);
    expect(down.disabled).toBe(false);
    expect(document.activeElement).toBe(down);
    down.click();
    expect(sorter.openMenu).toBeNull();
    expect(ids()).toEqual(["g.b", "g.a", "g.c"]);

    header("g.c").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 30, clientY: 240 }));
    expect(up.disabled).toBe(false);
    expect(down.disabled).toBe(true);
    up.click();
    expect(ids()).toEqual(["g.b", "g.c", "g.a"]);
    done();
  });

  it("opens the menu from the keyboard and closes it on Escape, back on the header", () => {
    const { header, sorter, done } = build();
    header("g.b").focus();
    key(header("g.b"), { key: "F10", shiftKey: true });
    const menu = sorter.openMenu!;
    expect(menu).not.toBeNull();
    expect(document.activeElement?.getAttribute("data-action")).toBe("move-up");
    key(document.activeElement as HTMLElement, { key: "ArrowDown" });
    expect(document.activeElement?.getAttribute("data-action")).toBe("move-down");
    key(document.activeElement as HTMLElement, { key: "Escape" });
    expect(sorter.openMenu).toBeNull();
    expect(document.activeElement).toBe(header("g.b"));
    done();
  });

  it("skips a section that is not showing", () => {
    const { header, ids, sections, done } = build();
    sections[1].els[0].style.display = "none";
    header("g.a").focus();
    key(header("g.a"), { key: "ArrowDown", altKey: true });
    // b is hidden: a moves past c, the next section that shows.
    expect(ids()).toEqual(["g.b", "g.c", "g.a"]);
    done();
  });

  it("forgets its listeners and its menu when disposed", () => {
    const { header, sorter, onMove, host, done } = build();
    header("g.a").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    expect(host.querySelector(".chappa-section-menu")).not.toBeNull();
    sorter.dispose();
    expect(host.querySelector(".chappa-section-menu")).toBeNull();
    header("g.a").focus();
    key(header("g.a"), { key: "ArrowDown", altKey: true });
    pointer(header("g.a"), "pointerdown", 50);
    pointer(window, "pointermove", 280);
    pointer(window, "pointerup", 280);
    expect(onMove).not.toHaveBeenCalled();
    done();
  });
});
