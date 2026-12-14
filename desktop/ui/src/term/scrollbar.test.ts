// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import {
  MIN_THUMB_PX,
  TermScrollbar,
  offsetAtTrackY,
  scrollbarVisible,
  thumbGeometry,
  type ScrollbarState,
} from "./scrollbar";

const base: ScrollbarState = { rows: 10, cellH: 20, historyLen: 90, displayOffset: 0, altScreen: false };

function mockRect(el: HTMLElement, top: number, height: number): void {
  el.getBoundingClientRect = () =>
    ({ left: 0, top, right: 10, bottom: top + height, width: 10, height, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
}

describe("scrollbar geometry", () => {
  it("is hidden with no history, no rows, or on the alternate screen", () => {
    expect(scrollbarVisible(base)).toBe(true);
    expect(scrollbarVisible({ ...base, historyLen: 0 })).toBe(false);
    expect(scrollbarVisible({ ...base, rows: 0 })).toBe(false);
    expect(scrollbarVisible({ ...base, altScreen: true })).toBe(false);
    expect(thumbGeometry({ ...base, altScreen: true })).toBeNull();
  });

  it("sizes the thumb as the visible share of the buffer", () => {
    // 10 of 100 lines visible on a 200 px track → 20 px, floored at the minimum.
    expect(thumbGeometry(base)!.height).toBe(MIN_THUMB_PX);
    const tall = thumbGeometry({ ...base, historyLen: 10 })!;
    expect(tall.height).toBe(100);
  });

  it("puts the thumb at the bottom when following live output and at the top at the oldest line", () => {
    const live = thumbGeometry(base)!;
    expect(live.top).toBe(200 - live.height);
    const oldest = thumbGeometry({ ...base, displayOffset: 90 })!;
    expect(oldest.top).toBe(0);
    const middle = thumbGeometry({ ...base, displayOffset: 45 })!;
    expect(middle.top).toBeCloseTo((200 - middle.height) / 2);
  });

  it("maps a track position to an offset: top is the oldest history, bottom is live", () => {
    expect(offsetAtTrackY(0, base)).toBe(90);
    expect(offsetAtTrackY(200, base)).toBe(0);
    expect(offsetAtTrackY(100, base)).toBe(45);
    // Outside the track clamps.
    expect(offsetAtTrackY(-50, base)).toBe(90);
    expect(offsetAtTrackY(500, base)).toBe(0);
    expect(offsetAtTrackY(100, { ...base, historyLen: 0 })).toBe(0);
  });
});

describe("TermScrollbar", () => {
  it("shows and places the thumb from the state, and hides on the alternate screen", () => {
    const container = document.createElement("div");
    const bar = new TermScrollbar(container, () => {});
    expect(container.querySelector(".chappa-term-scrollbar")).toBe(bar.element);

    bar.update(base);
    expect(bar.thumb.style.display).toBe("block");
    expect(bar.thumb.style.height).toBe(`${MIN_THUMB_PX}px`);
    expect(bar.thumb.style.top).toBe(`${200 - MIN_THUMB_PX}px`);

    bar.update({ ...base, altScreen: true });
    expect(bar.thumb.style.display).toBe("none");
    bar.update({ ...base, historyLen: 0 });
    expect(bar.thumb.style.display).toBe("none");
  });

  it("follows a new cell height with the last state", () => {
    const container = document.createElement("div");
    const bar = new TermScrollbar(container, () => {});
    bar.update({ ...base, historyLen: 10 });
    bar.setCellH(40);
    expect(bar.thumb.style.height).toBe("200px");
  });

  it("asks for the offset under a track click", () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const offsets: number[] = [];
    const bar = new TermScrollbar(container, (o) => offsets.push(o));
    bar.update(base);
    mockRect(bar.element, 50, 200);
    bar.element.dispatchEvent(new MouseEvent("click", { clientY: 50, bubbles: true }));
    bar.element.dispatchEvent(new MouseEvent("click", { clientY: 150, bubbles: true }));
    expect(offsets).toEqual([90, 45]);
    // Nothing to scroll on the alternate screen: a track click is ignored.
    bar.update({ ...base, altScreen: true });
    bar.element.dispatchEvent(new MouseEvent("click", { clientY: 50, bubbles: true }));
    expect(offsets).toEqual([90, 45]);
    bar.dispose();
    expect(container.querySelector(".chappa-term-scrollbar")).toBeNull();
    container.remove();
  });

  it("drags the thumb through pointer events", () => {
    const container = document.createElement("div");
    const offsets: number[] = [];
    const bar = new TermScrollbar(container, (o) => offsets.push(o));
    bar.update(base);
    mockRect(bar.element, 0, 200);
    // jsdom has no PointerEvent; a plain Event with the fields is enough.
    const pointer = (type: string, clientY: number): Event =>
      Object.assign(new Event(type, { bubbles: true, cancelable: true }), { clientY, pointerId: 1 });
    bar.thumb.dispatchEvent(pointer("pointermove", 0)); // not dragging yet
    bar.thumb.dispatchEvent(pointer("pointerdown", 200));
    bar.thumb.dispatchEvent(pointer("pointermove", 0));
    bar.thumb.dispatchEvent(pointer("pointerup", 0));
    bar.thumb.dispatchEvent(pointer("pointermove", 100)); // released
    expect(offsets).toEqual([0, 90]);
  });

  it("keeps its mouse presses from the terminal underneath", () => {
    // The viewport reads mousedown/move/up for selection and for programs
    // that capture the mouse; a scrollbar drag must not start a selection.
    const container = document.createElement("div");
    const seen: string[] = [];
    for (const type of ["mousedown", "mousemove", "mouseup"]) container.addEventListener(type, () => seen.push(type));
    const bar = new TermScrollbar(container, () => {});
    bar.update(base);
    for (const type of ["mousedown", "mousemove", "mouseup"]) {
      bar.thumb.dispatchEvent(new MouseEvent(type, { bubbles: true }));
      bar.element.dispatchEvent(new MouseEvent(type, { bubbles: true }));
    }
    expect(seen).toEqual([]);
  });
});
