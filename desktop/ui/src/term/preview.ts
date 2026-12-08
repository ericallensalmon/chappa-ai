// A small read-only terminal for Settings ▸ Terminal.
//
// It shows what the terminal appearance settings do before the person leaves
// Settings: the same renderer a real terminal uses (WebGL, else the DOM
// fallback), fed a fixed sample through the same path real output takes. The
// sample is encoded as a wire frame and decoded by the real decoder, so what
// the preview draws went through every step a pane's frames go through
// except the process. Nothing runs: there is no terminal behind it.
//
// The sample exercises what a face and a palette get judged on: mixed case,
// digits and the look-alikes (il1I, 0O), brackets and operators, box drawing
// and shade blocks, bold/italic/dim/underline, coloured log lines, all
// sixteen ANSI colours as text and as backgrounds, and a prompt with a
// cursor. Every colour comes from the active theme's palette.

import { CELL_FLAGS, CURSOR_SHAPES, decodeFrame, FRAME_MAGIC, FRAME_VERSION, CELL_BYTES, FRAME_HEADER_LEN, type CursorShapeName } from "./protocol";
import { DomRenderer } from "./renderer_dom";
import { WebGLRenderer } from "./renderer_webgl";
import { onTermLook, onTermPalette, packHex, termLook, termPalette, type TermPalette } from "./look";
import type { TermRenderer } from "./renderer";
import { probeCellMetrics, rendererFromQuery, TERM_INSET, type RendererKind } from "./panel";
import { terminalFontStack, textStyleOf, type Settings, type SettingsStore } from "../settings";
import { TERMINAL_DARK } from "../theme";

/** One cell of the sample, colours already resolved to packed RGBA. */
export interface SampleCell {
  ch: number;
  fg: number;
  bg: number;
  flags: number;
}

export interface SampleCursor {
  row: number;
  col: number;
  shape: CursorShapeName;
  visible: boolean;
}

/** The sample grid: every row is exactly `cols` cells. */
export interface Sample {
  cols: number;
  rows: SampleCell[][];
  cursor: SampleCursor;
}

export const PREVIEW_COLS = 56;

/** The palette the preview draws in: the theme's, else the built-in one. */
export function previewPalette(): TermPalette {
  return termPalette() ?? TERMINAL_DARK;
}

/** Build the sample in `palette`. Pure: same palette in, same cells out. */
export function buildSample(palette: TermPalette, cols = PREVIEW_COLS): Sample {
  const fg = packHex(palette.foreground);
  const bg = packHex(palette.background);
  const ansi = palette.ansi.map(packHex);
  const rows: SampleCell[][] = [];

  // A row under construction: runs of text appended left to right, padded
  // to the full width with blanks when finished.
  let row: SampleCell[] = [];
  const put = (text: string, color = fg, flags = 0, back = bg): void => {
    for (const ch of text) {
      if (row.length < cols) row.push({ ch: ch.codePointAt(0) ?? 0x20, fg: color, bg: back, flags });
    }
  };
  const end = (): void => {
    while (row.length < cols) row.push({ ch: 0x20, fg, bg, flags: 0 });
    rows.push(row);
    row = [];
  };
  const { bold, italic, dim, underline } = CELL_FLAGS;

  put("~/garden/beds", ansi[4], bold);
  put(" on ");
  put("trellis", ansi[5]);
  put(" $ ");
  put("make check");
  end();
  put("Aa Bb Gg Jj Qq Rr Ww Yy  0123456789  il1I| 0O o8 rn m");
  end();
  put("{ } [ ] ( ) < > => != == <= >= -> :: && || /* */ #!@$%^~");
  end();
  put("bold", fg, bold);
  put("  ");
  put("italic", fg, italic);
  put("  ");
  put("dim", fg, dim);
  put("  ");
  put("underline", fg, underline);
  put("  ");
  put("bold italic", fg, bold | italic);
  end();
  put("┌─────────┬────────┐  ░░▒▒▓▓██  ▁▂▃▄▅▆▇█");
  end();
  put("│ seeds   │    412 │  ▀▄▀▄▀▄  ▌▐▌▐");
  end();
  put("└─────────┴────────┘");
  end();
  put(" ok   ", ansi[2], bold);
  put("watered 18 beds in 2.4s");
  end();
  put(" warn ", ansi[3], bold);
  put("rain gauge reads 0 for the third day");
  end();
  put(" err  ", ansi[1], bold);
  put("could not reach the greenhouse sensor");
  end();
  // All sixteen colours as text on the default background, then as
  // backgrounds behind the default foreground.
  for (let i = 0; i < 16; i++) {
    put(` ${String(i).padStart(2, "0")}Ab `, ansi[i]);
    if (i === 7) end();
  }
  end();
  for (let i = 0; i < 16; i++) put("   ", fg, 0, ansi[i]);
  end();
  put("~/garden/beds", ansi[4], bold);
  put(" $ ");
  const cursorCol = row.length;
  end();

  return { cols, rows, cursor: { row: rows.length - 1, col: cursorCol, shape: "block", visible: true } };
}

/**
 * Encode `sample` as one FULL wire frame (protocol v1, the layout the
 * decoder reads; see protocol.ts). Used only for the preview: real frames
 * come from the terminal's process side.
 */
export function encodeSample(sample: Sample, seq = 1): ArrayBuffer {
  const rowCount = sample.rows.length;
  const cellCount = rowCount * sample.cols;
  const len = FRAME_HEADER_LEN + rowCount * 6 + cellCount * CELL_BYTES + 2 + 2;
  const buf = new ArrayBuffer(len);
  const view = new DataView(buf);
  let p = 0;
  const u8 = (v: number): void => {
    view.setUint8(p, v);
    p += 1;
  };
  const u16 = (v: number): void => {
    view.setUint16(p, v, true);
    p += 2;
  };
  const u32 = (v: number): void => {
    view.setUint32(p, v >>> 0, true);
    p += 4;
  };
  u8(FRAME_MAGIC);
  u8(FRAME_VERSION);
  u32(seq);
  u8(0); // full
  u8(0); // flags: no selection, no mouse capture, main screen
  u16(sample.cursor.row);
  u16(sample.cursor.col);
  u8(CURSOR_SHAPES.indexOf(sample.cursor.shape));
  u8(sample.cursor.visible ? 1 : 0);
  u32(0); // display offset
  u32(0); // history length
  u8(0); // no selection; the 12-byte range slot follows zeroed
  u32(0);
  u16(0);
  u32(0);
  u16(0);
  u16(rowCount);
  sample.rows.forEach((cells, r) => {
    u16(r);
    u16(0);
    u16(cells.length);
    for (const c of cells) {
      u32(c.ch);
      u32(c.fg);
      u32(c.bg);
      u16(c.flags);
      u16(0); // no link
    }
  });
  u16(0); // no zero-width combiners
  u16(0); // no search matches
  return buf;
}

export interface TermPreviewOptions {
  settings: SettingsStore;
  /** Defaults to the app's renderer choice (WebGL unless `?renderer=dom`). */
  renderer?: RendererKind;
}

/** The fonts the face needs before it can be measured and rasterized. */
async function loadFaces(stack: string, size: number): Promise<void> {
  const fonts = typeof document !== "undefined" ? document.fonts : undefined;
  if (!fonts?.load) return;
  await Promise.allSettled([fonts.load(`${size}px ${stack}`, "Mg"), fonts.load(`700 ${size}px ${stack}`, "Mg")]);
}

/**
 * The live preview. Construct it when the Terminal tab shows, `dispose()`
 * when Settings closes or another tab is picked: that releases the renderer
 * (and with it the GL context) and every subscription.
 */
export class TermPreview {
  readonly element: HTMLDivElement;
  private readonly viewport: HTMLDivElement;
  private readonly settings: SettingsStore;
  private renderer: TermRenderer;
  /** Which renderer actually drew (WebGL can fall back to the DOM). */
  readonly kind: RendererKind;
  private readonly unbind: (() => void)[] = [];
  private fontKey = "";
  private seq = 0;
  private disposed = false;

  constructor(opts: TermPreviewOptions) {
    this.settings = opts.settings;
    this.element = document.createElement("div");
    this.element.className = "chappa-term-preview";
    this.element.dataset.role = "termPreview";
    this.element.setAttribute("aria-label", "Terminal preview");
    this.element.style.cssText =
      "position:relative;overflow:hidden;border:1px solid var(--ui-border);border-radius:var(--ui-radius-md);" +
      "background:var(--ui-term-bg);max-width:100%;";
    this.viewport = document.createElement("div");
    this.viewport.style.cssText = `position:absolute;left:${TERM_INSET}px;top:${TERM_INSET}px;`;
    this.element.appendChild(this.viewport);

    const s = this.settings.get();
    const look = termLook();
    const want = opts.renderer ?? rendererFromQuery();
    let renderer: TermRenderer | null = null;
    let kind: RendererKind = "dom";
    if (want === "gl") {
      try {
        renderer = new WebGLRenderer({
          container: this.viewport,
          cellW: 0,
          cellH: 0,
          dpr: devicePixelRatio(),
          baseline: 0,
          fontFamily: terminalFontStack(s.fontFamily),
          fontSize: s.fontSize,
          defaultBg: look.defaultBg,
          cursorColor: look.cursor,
          onRequestFull: () => this.paint(),
        });
        kind = "gl";
      } catch {
        // No WebGL2 here: the DOM renderer draws the preview instead, as it
        // would every terminal.
        renderer = null;
      }
    }
    this.renderer =
      renderer ??
      new DomRenderer({
        container: this.viewport,
        cellW: 0,
        cellH: 0,
        fontFamily: terminalFontStack(s.fontFamily),
        fontSize: s.fontSize,
        defaultBg: look.defaultBg,
      });
    this.kind = kind;
    this.renderer.focus(true);

    this.unbind.push(this.settings.subscribe((next) => this.update(next)));
    this.unbind.push(
      onTermLook((l) => {
        this.renderer.setLook?.(l);
        this.paint();
      }),
    );
    this.unbind.push(onTermPalette(() => this.paint()));
    this.update(s);
  }

  /** Adopt the current settings: font metrics when the face, size or line
   *  height changed, and the text style always (it ignores no-op changes). */
  private update(s: Settings): void {
    if (this.disposed) return;
    this.renderer.setTextStyle?.(textStyleOf(s));
    const stack = terminalFontStack(s.fontFamily);
    const key = `${stack}|${s.fontSize}|${s.lineHeight}`;
    if (key === this.fontKey) return;
    this.fontKey = key;
    this.measure(stack, s.fontSize, s.lineHeight);
    // The face may still be loading: measure again once it is, so the grid
    // is sized in the real face and not its fallback.
    void loadFaces(stack, s.fontSize).then(() => {
      if (!this.disposed && this.fontKey === key) this.measure(stack, s.fontSize, s.lineHeight);
    });
  }

  private measure(stack: string, size: number, lineHeight: number): void {
    const dpr = devicePixelRatio();
    const m = probeCellMetrics(stack, size, dpr, lineHeight);
    const rows = buildSample(previewPalette()).rows.length;
    const w = PREVIEW_COLS * m.cellW;
    const h = rows * m.cellH;
    this.viewport.style.width = `${w}px`;
    this.viewport.style.height = `${h}px`;
    this.element.style.width = `${w + 2 * TERM_INSET}px`;
    this.element.style.height = `${h + 2 * TERM_INSET}px`;
    this.renderer.setMetrics({
      cellW: m.cellW,
      cellH: m.cellH,
      dpr,
      baseline: m.cellH * 0.8,
      fontFamily: stack,
      fontSize: size,
      letterSpacing: m.letterSpacing,
    });
    this.paint();
  }

  /** Feed the sample through the frame path: encode, decode, apply. */
  paint(): void {
    if (this.disposed) return;
    this.seq = (this.seq + 1) >>> 0;
    const frame = decodeFrame(encodeSample(buildSample(previewPalette()), this.seq));
    this.renderer.apply(frame, frame.cells);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const off of this.unbind.splice(0)) off();
    this.renderer.dispose();
    this.element.remove();
  }
}

function devicePixelRatio(): number {
  return typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1;
}
