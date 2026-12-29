import { describe, expect, it } from "vitest";
import { detailLevel, fitView, FIT_MAX_SCALE, gestureFactor, MAX_SCALE, MIN_SCALE, wheelAction, zoomAt } from "./viewport";

const wheel = (over: Partial<Parameters<typeof wheelAction>[0]>) => ({ deltaX: 0, deltaY: 0, deltaMode: 0, ctrlKey: false, shiftKey: false, ...over });

describe("viewport", () => {
  it("zooms about the pointer: the point under it stays put", () => {
    const v = { scale: 1, tx: 10, ty: 20 };
    const z = zoomAt(v, 2, 110, 70);
    // Content point under (110, 70) before: ((110-10)/1, (70-20)/1) = (100, 50).
    expect((110 - z.tx) / z.scale).toBeCloseTo(100);
    expect((70 - z.ty) / z.scale).toBeCloseTo(50);
  });

  it("keeps the zoom within its limits", () => {
    expect(zoomAt({ scale: 1, tx: 0, ty: 0 }, 100, 0, 0).scale).toBe(MAX_SCALE);
    expect(zoomAt({ scale: 1, tx: 0, ty: 0 }, 0.0001, 0, 0).scale).toBe(MIN_SCALE);
  });

  it("fits the whole drawing, centred, and never enlarges a small one past the cap", () => {
    const big = fitView(2000, 400, 800, 480);
    expect(2000 * big.scale).toBeLessThanOrEqual(800);
    expect(big.tx).toBeCloseTo((800 - 2000 * big.scale) / 2);
    expect(fitView(100, 50, 800, 480).scale).toBe(FIT_MAX_SCALE);
  });

  it("a pinch (ctrl + wheel) zooms; a scroll pans; shift turns it sideways", () => {
    const pinchIn = wheelAction(wheel({ deltaY: -10, ctrlKey: true }), 480);
    expect(pinchIn.kind).toBe("zoom");
    expect(pinchIn.kind === "zoom" && pinchIn.factor).toBeGreaterThan(1);
    const pinchOut = wheelAction(wheel({ deltaY: 10, ctrlKey: true }), 480);
    expect(pinchOut.kind === "zoom" && pinchOut.factor).toBeLessThan(1);
    expect(wheelAction(wheel({ deltaX: 5, deltaY: 7 }), 480)).toEqual({ kind: "pan", dx: -5, dy: -7 });
    expect(wheelAction(wheel({ deltaY: 7, shiftKey: true }), 480)).toEqual({ kind: "pan", dx: -7, dy: 0 });
  });

  it("reads line and page deltas as pixels, and caps one coarse notch to one zoom step", () => {
    expect(wheelAction(wheel({ deltaY: 3, deltaMode: 1 }), 480)).toEqual({ kind: "pan", dx: 0, dy: -48 });
    expect(wheelAction(wheel({ deltaY: 1, deltaMode: 2 }), 480)).toEqual({ kind: "pan", dx: 0, dy: -480 });
    const notch = wheelAction(wheel({ deltaY: -3, deltaMode: 1, ctrlKey: true }), 480);
    expect(notch.kind === "zoom" && notch.factor).toBeCloseTo(1.25);
  });

  it("turns a WebKit gesture's running scale into a per-event factor", () => {
    expect(gestureFactor(1, 1.1)).toBeCloseTo(1.1);
    expect(gestureFactor(1.1, 1.21)).toBeCloseTo(1.1);
    expect(gestureFactor(1, 10)).toBeCloseTo(1.25);
    expect(gestureFactor(0, 1)).toBe(1);
  });

  it("shows more on a step the closer the view is", () => {
    expect(detailLevel(0.4)).toBe("name");
    expect(detailLevel(1)).toBe("normal");
    expect(detailLevel(1.5)).toBe("full");
  });
});
