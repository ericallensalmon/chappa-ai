// Zoom and pan as arithmetic, and the one adapter that turns each
// platform's wheel and gesture events into the same two actions.
//
// Trackpads differ by web engine: a pinch arrives as a wheel event with
// ctrlKey set (Chromium-based engines), or as gesturestart/gesturechange
// with a running scale (WebKit on macOS); the adapter accepts both, so an
// engine sending either one zooms the same way. A
// two-finger scroll and a mouse wheel arrive as plain wheel events, in
// pixels, lines or pages. The rule is the same everywhere: a pinch (or
// Ctrl + wheel) zooms about the pointer, a plain scroll pans, Shift turns a
// vertical scroll sideways. Dragging always pans; nothing in the diagram
// can be dragged.

export interface Viewport {
  scale: number;
  tx: number;
  ty: number;
}

export const MIN_SCALE = 0.2;
export const MAX_SCALE = 3;
/** Fit-all never enlarges past this: a two-step automation stays a size
 *  that reads as a diagram. */
export const FIT_MAX_SCALE = 1.25;
const LINE_PX = 16;
/** How strongly one pixel of pinch delta zooms. */
const PINCH_RATE = 0.01;
/** The most one event may zoom, so a coarse wheel notch is one step. */
const STEP_MAX = 1.25;

export const clampScale = (s: number): number => Math.min(MAX_SCALE, Math.max(MIN_SCALE, s));

/** `v` zoomed by `factor` keeping the content point under (`px`, `py`)
 *  (view coordinates) where it is. */
export function zoomAt(v: Viewport, factor: number, px: number, py: number): Viewport {
  const scale = clampScale(v.scale * factor);
  const k = scale / v.scale;
  return { scale, tx: px - (px - v.tx) * k, ty: py - (py - v.ty) * k };
}

export function panBy(v: Viewport, dx: number, dy: number): Viewport {
  return { ...v, tx: v.tx + dx, ty: v.ty + dy };
}

/** The viewport that shows all of a `cw` × `ch` drawing in a `vw` × `vh`
 *  view, centred. */
export function fitView(cw: number, ch: number, vw: number, vh: number, pad = 16): Viewport {
  const sx = (vw - 2 * pad) / Math.max(1, cw);
  const sy = (vh - 2 * pad) / Math.max(1, ch);
  const scale = clampScale(Math.min(FIT_MAX_SCALE, sx, sy));
  return { scale, tx: (vw - cw * scale) / 2, ty: (vh - ch * scale) / 2 };
}

export interface WheelLike {
  deltaX: number;
  deltaY: number;
  /** 0 pixels, 1 lines, 2 pages (WheelEvent.DOM_DELTA_*). */
  deltaMode: number;
  ctrlKey: boolean;
  shiftKey: boolean;
}

export type WheelAction = { kind: "zoom"; factor: number } | { kind: "pan"; dx: number; dy: number };

/** What one wheel event does, `pageH` being the view's height (for a page
 *  scroll). */
export function wheelAction(e: WheelLike, pageH: number): WheelAction {
  const unit = e.deltaMode === 1 ? LINE_PX : e.deltaMode === 2 ? Math.max(1, pageH) : 1;
  let dx = e.deltaX * unit;
  let dy = e.deltaY * unit;
  if (e.ctrlKey) {
    const f = Math.exp(-dy * PINCH_RATE);
    return { kind: "zoom", factor: Math.min(STEP_MAX, Math.max(1 / STEP_MAX, f)) };
  }
  if (e.shiftKey && dx === 0) {
    dx = dy;
    dy = 0;
  }
  // Content moves against the scroll, as a scrolled page does.
  return { kind: "pan", dx: dx === 0 ? 0 : -dx, dy: dy === 0 ? 0 : -dy };
}

/** The zoom factor of one WebKit gesturechange, given the scale the previous
 *  event reported (gestures report a running total from 1). */
export function gestureFactor(prevScale: number, scale: number): number {
  if (!(prevScale > 0) || !(scale > 0)) return 1;
  return Math.min(STEP_MAX, Math.max(1 / STEP_MAX, scale / prevScale));
}

/** How much a node shows: its name only when zoomed out, its kind and role
 *  at a normal size, and what it runs, its skill and executor close up. */
export type Detail = "name" | "normal" | "full";

export function detailLevel(scale: number): Detail {
  if (scale < 0.6) return "name";
  if (scale < 1.15) return "normal";
  return "full";
}

/** A pointer that moved less than this between down and up clicked. */
export const CLICK_SLOP_PX = 4;
