// The terminal scrollbar: a DOM overlay both renderers share.
//
// A thin track on the viewport's right edge with a draggable thumb. The
// thumb's size is the visible share of (viewport + history); its position
// mirrors the display offset. Dragging the thumb or clicking the track asks
// for an absolute scrollback offset; the panel turns that into
// `set_display_offset`, and the next frame moves the thumb.
//
// Hidden on the alternate screen and when there is no history: there is
// nothing to scroll then, and a full-screen program owns the whole grid.

/** What the scrollbar draws from: the frame header plus the cell height. */
export interface ScrollbarState {
  /** Viewport rows. */
  rows: number;
  /** CSS px per cell row. */
  cellH: number;
  /** Lines of scrollback above the viewport. */
  historyLen: number;
  /** Lines scrolled up from the bottom (0 = following live output). */
  displayOffset: number;
  /** The running program has the alternate screen. */
  altScreen: boolean;
}

/** Thumb placement in CSS px, relative to the track top. */
export interface ThumbGeometry {
  height: number;
  top: number;
}

/** The smallest thumb, so it stays grabbable with a very long history. */
export const MIN_THUMB_PX = 24;

/** Whether the scrollbar shows at all for this state. */
export function scrollbarVisible(s: ScrollbarState): boolean {
  return !s.altScreen && s.rows > 0 && s.historyLen > 0;
}

/** Where the thumb sits, or null when the scrollbar is hidden. */
export function thumbGeometry(s: ScrollbarState): ThumbGeometry | null {
  if (!scrollbarVisible(s)) return null;
  const trackH = s.rows * s.cellH;
  const total = s.rows + s.historyLen;
  const height = Math.max(MIN_THUMB_PX, (s.rows / total) * trackH);
  const travel = Math.max(1, trackH - height);
  // displayOffset counts up from the bottom (0 = live/newest); the thumb's
  // top counts down from the top (0 = oldest history). Invert.
  const pos = ((s.historyLen - s.displayOffset) / s.historyLen) * travel;
  return { height, top: Math.max(0, Math.min(trackH - height, pos)) };
}

/** The scrollback offset a point `y` px below the track top asks for: the
 *  track top is the oldest history (the largest offset), the bottom is live
 *  output (offset 0). */
export function offsetAtTrackY(y: number, s: Pick<ScrollbarState, "rows" | "cellH" | "historyLen">): number {
  if (s.rows === 0 || s.historyLen === 0) return 0;
  const trackH = s.rows * s.cellH;
  const frac = Math.min(1, Math.max(0, y / trackH));
  return Math.round((1 - frac) * s.historyLen);
}

const SCROLLBAR_CSS = `
.chappa-term-scrollbar{position:absolute;top:0;right:0;width:10px;bottom:0;background:transparent;}
.chappa-term-scrollbar:hover{background:var(--ui-term-scrollbar-hover);}
.chappa-term-scrollbar .thumb{position:absolute;left:2px;right:2px;border-radius:var(--ui-radius-sm);background:var(--ui-term-thumb);cursor:pointer;}
.chappa-term-scrollbar .thumb:hover{background:var(--ui-term-thumb-hover);}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = SCROLLBAR_CSS;
  document.head.appendChild(el);
}

export class TermScrollbar {
  readonly element: HTMLDivElement;
  readonly thumb: HTMLDivElement;
  private state: ScrollbarState = { rows: 0, cellH: 0, historyLen: 0, displayOffset: 0, altScreen: false };
  private dragging = false;

  /** `onScroll` gets an absolute scrollback offset in lines. */
  constructor(
    container: HTMLElement,
    private readonly onScroll: (offset: number) => void,
  ) {
    injectStyles();
    this.element = document.createElement("div");
    this.element.className = "chappa-term-scrollbar";
    this.thumb = document.createElement("div");
    this.thumb.className = "thumb";
    this.element.appendChild(this.thumb);
    container.appendChild(this.element);
    this.bind();
  }

  /** Move or hide the thumb for a new frame (or new cell metrics). */
  update(state: ScrollbarState): void {
    this.state = state;
    const g = thumbGeometry(state);
    // Only the thumb hides: the track is transparent until hovered, and a
    // click on it does nothing while there is nothing to scroll.
    if (!g) {
      this.thumb.style.display = "none";
      return;
    }
    this.thumb.style.display = "block";
    this.thumb.style.height = `${g.height}px`;
    this.thumb.style.top = `${g.top}px`;
  }

  /** The cell height changed; redraw with the last frame's state (nothing
   *  to redraw before the first frame). */
  setCellH(cellH: number): void {
    if (this.thumb.style.display === "") {
      this.state = { ...this.state, cellH };
      return;
    }
    this.update({ ...this.state, cellH });
  }

  dispose(): void {
    this.element.remove();
  }

  private offsetAt(clientY: number): number {
    const rect = this.element.getBoundingClientRect();
    return offsetAtTrackY(clientY - rect.top, this.state);
  }

  private bind(): void {
    // The terminal under the scrollbar reads mouse events for selection and
    // for programs that capture the mouse; a drag on the scrollbar must not
    // also start a selection or reach the program.
    for (const type of ["mousedown", "mousemove", "mouseup"]) {
      this.element.addEventListener(type, (e) => e.stopPropagation());
    }
    this.thumb.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      this.dragging = true;
      this.thumb.setPointerCapture?.(e.pointerId);
      this.onScroll(this.offsetAt(e.clientY));
    });
    this.thumb.addEventListener("pointermove", (e) => {
      if (!this.dragging) return;
      this.onScroll(this.offsetAt(e.clientY));
    });
    this.thumb.addEventListener("pointerup", (e) => {
      this.dragging = false;
      try {
        this.thumb.releasePointerCapture?.(e.pointerId);
      } catch {
        /* pointer already released */
      }
    });
    this.element.addEventListener("click", (e) => {
      if (e.target === this.thumb || !scrollbarVisible(this.state)) return;
      this.onScroll(this.offsetAt(e.clientY));
    });
  }
}
