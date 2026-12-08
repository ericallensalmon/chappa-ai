// @vitest-environment jsdom
// GPU resource accounting for the WebGL renderer: a counting WebGL2 stub
// records every object created and deleted, the texture storage behind each
// atlas, and every draw. The tests drive the lifecycles a long session goes
// through (open/close, resize, font and theme changes, atlas overflow,
// context loss, hide/show) and require the books to balance, the atlas to
// stay under its page cap, and hidden panes to draw nothing.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ATLAS_DEFAULT_MAX_PAGES, ATLAS_DEFAULT_PAGE_SIZE } from "./atlas";
import type { CellStore, Frame, RowSpan } from "./protocol";
import { WebGLRenderer } from "./renderer_webgl";
import { HIDDEN_GL_RELEASE_MS, TerminalPanel } from "./panel";
import { stubSettings, mockHostRect } from "./test-utils";

const KINDS = ["Texture", "Buffer", "Program", "Shader", "VertexArray", "Framebuffer"] as const;
type Kind = (typeof KINDS)[number];

/** The books one stub context keeps. */
interface GlBooks {
  created: Record<Kind, number>;
  deleted: Record<Kind, number>;
  /** Live handle → kind. */
  live: Map<object, Kind>;
  /** Texture → layers of storage. */
  layers: Map<object, number>;
  /** Buffer → bytes of storage. */
  bufferBytes: Map<object, number>;
  draws: number;
  texUploads: number;
  lost: number;
}

function zero(): Record<Kind, number> {
  return { Texture: 0, Buffer: 0, Program: 0, Shader: 0, VertexArray: 0, Framebuffer: 0 };
}

/** A WebGL2 context that counts. Unknown methods are no-ops and unknown
 *  constants are numbers, so only the calls that matter are modelled — and
 *  those throw on misuse (deleting a dead object, uploading past storage). */
function countingGl(): { gl: WebGL2RenderingContext; books: GlBooks } {
  const books: GlBooks = {
    created: zero(),
    deleted: zero(),
    live: new Map(),
    layers: new Map(),
    bufferBytes: new Map(),
    draws: 0,
    texUploads: 0,
    lost: 0,
  };
  let boundTex: object | null = null;
  let boundBuf: object | null = null;
  const make = (kind: Kind) => (): object => {
    const h = { kind };
    books.created[kind]++;
    books.live.set(h, kind);
    return h;
  };
  const del = (kind: Kind) => (h: object | null): void => {
    if (!h) return;
    if (books.live.get(h) !== kind) throw new Error(`delete of a ${kind} that is not live`);
    books.live.delete(h);
    books.deleted[kind]++;
    books.layers.delete(h);
    books.bufferBytes.delete(h);
  };
  const layersOf = (tex: object | null): number => {
    if (!tex || books.live.get(tex) !== "Texture") throw new Error("no live texture bound");
    const n = books.layers.get(tex);
    if (n === undefined) throw new Error("texture has no storage");
    return n;
  };
  const impl: Record<string, unknown> = {
    createTexture: make("Texture"),
    deleteTexture: del("Texture"),
    createBuffer: make("Buffer"),
    deleteBuffer: del("Buffer"),
    createProgram: make("Program"),
    deleteProgram: del("Program"),
    createShader: make("Shader"),
    deleteShader: del("Shader"),
    createVertexArray: make("VertexArray"),
    deleteVertexArray: del("VertexArray"),
    createFramebuffer: make("Framebuffer"),
    deleteFramebuffer: del("Framebuffer"),
    getShaderParameter: () => true,
    getProgramParameter: () => true,
    getShaderInfoLog: () => "",
    getProgramInfoLog: () => "",
    getUniformLocation: () => ({}),
    getError: () => 0,
    bindTexture: (_t: number, tex: object | null) => {
      boundTex = tex;
    },
    texStorage3D: (_t: number, _levels: number, _fmt: number, w: number, h: number, depth: number) => {
      if (!boundTex) throw new Error("texStorage3D with no texture bound");
      if (books.layers.has(boundTex)) throw new Error("texStorage3D twice on one texture");
      if (w !== ATLAS_DEFAULT_PAGE_SIZE || h !== ATLAS_DEFAULT_PAGE_SIZE) throw new Error("unexpected page size");
      books.layers.set(boundTex, depth);
    },
    texSubImage3D: (...a: unknown[]) => {
      const [x, y, z, w, h] = [a[2], a[3], a[4], a[5], a[6]] as number[];
      if (z >= layersOf(boundTex)) throw new Error(`upload to layer ${z} past the texture's storage`);
      if (x + w > ATLAS_DEFAULT_PAGE_SIZE || y + h > ATLAS_DEFAULT_PAGE_SIZE) throw new Error("upload outside the page");
      books.texUploads++;
    },
    framebufferTextureLayer: (_t: number, _a: number, tex: object, _lvl: number, layer: number) => {
      if (layer >= layersOf(tex)) throw new Error("read layer past the source texture's storage");
    },
    copyTexSubImage3D: (...a: unknown[]) => {
      const z = a[4] as number;
      if (z >= layersOf(boundTex)) throw new Error("copy into a layer past the texture's storage");
    },
    bindBuffer: (_t: number, b: object | null) => {
      boundBuf = b;
    },
    bufferData: (_t: number, data: Float32Array) => {
      if (!boundBuf || books.live.get(boundBuf) !== "Buffer") throw new Error("bufferData with no live buffer bound");
      books.bufferBytes.set(boundBuf, data.byteLength);
    },
    bufferSubData: (_t: number, dstByteOffset: number, _src: Float32Array, _srcOffset: number, length: number) => {
      if (!boundBuf) throw new Error("bufferSubData with no buffer bound");
      const size = books.bufferBytes.get(boundBuf);
      if (size === undefined) throw new Error("bufferSubData into a buffer with no storage");
      if (dstByteOffset + length * 4 > size) throw new Error("bufferSubData past the buffer's storage");
    },
    drawArraysInstanced: () => {
      books.draws++;
    },
    getExtension: (name: string) =>
      name === "WEBGL_lose_context"
        ? {
            loseContext: () => {
              books.lost++;
            },
          }
        : null,
  };
  const gl = new Proxy(impl, {
    get(target, prop) {
      if (typeof prop !== "string" || prop === "then") return undefined;
      if (prop in target) return target[prop];
      if (/^[A-Z0-9_]+$/.test(prop)) return 0x1000 + prop.length;
      return () => undefined;
    },
  });
  return { gl: gl as unknown as WebGL2RenderingContext, books };
}

/** A Canvas2D context that accepts every call (glyph rasterization). */
function quiet2d(): CanvasRenderingContext2D {
  const impl: Record<string, unknown> = {
    measureText: () => ({ width: 5 }),
    getImageData: (_x: number, _y: number, w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4) }),
  };
  return new Proxy(impl, {
    get(target, prop) {
      if (typeof prop !== "string" || prop === "then") return undefined;
      if (prop in target) return target[prop];
      return () => undefined;
    },
    set(target, prop, value) {
      target[prop as string] = value;
      return true;
    },
  }) as unknown as CanvasRenderingContext2D;
}

let contexts: GlBooks[] = [];

beforeEach(() => {
  contexts = [];
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(((id: string) => {
    if (id === "webgl2") {
      const { gl, books } = countingGl();
      contexts.push(books);
      return gl;
    }
    if (id === "2d") return quiet2d();
    return null;
  }) as unknown as HTMLCanvasElement["getContext"]);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

/** Every object any context created was deleted, and every context was
 *  handed back. */
function expectBalanced(): void {
  expect(contexts.length).toBeGreaterThan(0);
  for (const books of contexts) {
    expect(books.deleted).toEqual(books.created);
    expect(books.live.size).toBe(0);
    expect(books.lost).toBe(1);
  }
}

function liveOf(books: GlBooks, kind: Kind): number {
  let n = 0;
  for (const k of books.live.values()) if (k === kind) n++;
  return n;
}

function store(cols: number, rows: number, firstCodepoint = 0x41): CellStore {
  const n = cols * rows;
  const ch = new Uint32Array(n);
  for (let i = 0; i < n; i++) ch[i] = firstCodepoint + i;
  return {
    cols,
    rows,
    ch,
    fg: new Uint32Array(n).fill(0xd8d8d8ff),
    bg: new Uint32Array(n).fill(0x181818ff),
    flags: new Uint16Array(n),
    link: new Uint16Array(n),
  };
}

function allRows(cells: CellStore): RowSpan[] {
  return Array.from({ length: cells.rows }, (_, row) => ({ row, colStart: 0, cellCount: cells.cols }));
}

function frame(cells: CellStore, kind: "full" | "delta" = "full", rows: RowSpan[] = allRows(cells)): Frame {
  return {
    seq: 1,
    kind,
    cursor: { row: 0, col: 0, shape: "block", visible: true },
    displayOffset: 0,
    historyLen: 0,
    selection: null,
    selectionActive: false,
    mouseCapture: false,
    altScreen: false,
    matches: [],
    rows,
    zerowidth: [],
    cells,
  };
}

function renderer(cellW = 8, cellH = 16): { r: WebGLRenderer; container: HTMLDivElement } {
  const container = document.createElement("div");
  const r = new WebGLRenderer({
    container,
    cellW,
    cellH,
    dpr: 1,
    baseline: cellH * 0.8,
    fontFamily: "JetBrains Mono",
    fontSize: 14,
  });
  return { r, container };
}

describe("WebGL renderer GPU accounting", () => {
  it("open, draw and close leaves no GL object and hands the context back", async () => {
    const { r, container } = renderer();
    await FLUSH();
    const cells = store(10, 3);
    r.apply(frame(cells), cells);
    expect(contexts[0].draws).toBeGreaterThan(0);
    r.dispose();
    expectBalanced();
    expect(container.querySelector("canvas")).toBeNull();
  });

  it("many terminals opened and closed balance one by one", async () => {
    for (let i = 0; i < 12; i++) {
      const { r } = renderer();
      const cells = store(20, 4, 0x41 + i);
      r.apply(frame(cells), cells);
      r.dispose();
    }
    await FLUSH();
    expect(contexts.length).toBe(12);
    expectBalanced();
  });

  it("the atlas texture starts at one page instead of the whole cap", () => {
    const { r } = renderer();
    expect(r.atlasPages).toBe(1);
    const books = contexts[0];
    expect([...books.layers.values()]).toEqual([1]);
    r.dispose();
  });

  it("resizing reuses the same buffers", async () => {
    const { r } = renderer();
    await FLUSH();
    const books = contexts[0];
    const before = { ...books.created };
    for (const [c, rows] of [
      [4, 2],
      [80, 24],
      [200, 60],
      [10, 3],
      [80, 24],
    ]) {
      const cells = store(c, rows);
      r.apply(frame(cells), cells);
    }
    expect(books.created.Buffer).toBe(before.Buffer);
    expect(books.created.VertexArray).toBe(before.VertexArray);
    expect(books.created.Program).toBe(before.Program);
    r.dispose();
    expectBalanced();
  });

  it("font and zoom changes keep exactly one atlas texture alive", async () => {
    const { r } = renderer();
    await FLUSH();
    const books = contexts[0];
    const cells = store(10, 3);
    for (let i = 0; i < 10; i++) {
      r.setMetrics({
        cellW: 8 + (i % 3),
        cellH: 16 + (i % 2),
        dpr: 1,
        baseline: 12,
        fontFamily: i % 2 ? "Geist Mono" : "JetBrains Mono",
        fontSize: 13 + (i % 4),
      });
      r.apply(frame(cells), cells);
      expect(liveOf(books, "Texture")).toBe(1);
      expect([...books.layers.values()]).toEqual([1]);
    }
    r.dispose();
    expectBalanced();
  });

  it("unchanged metrics keep the atlas", async () => {
    const { r } = renderer();
    await FLUSH();
    const books = contexts[0];
    const m = { cellW: 9, cellH: 18, dpr: 1, baseline: 14, fontFamily: "JetBrains Mono", fontSize: 15 };
    r.setMetrics(m);
    const cells = store(10, 3);
    r.apply(frame(cells), cells);
    const textures = books.created.Texture;
    const uploads = books.texUploads;
    r.setMetrics({ ...m });
    r.apply(frame(cells), cells);
    expect(books.created.Texture).toBe(textures);
    expect(books.texUploads).toBe(uploads);
    r.dispose();
    expectBalanced();
  });

  it("theme and text-contrast changes create nothing", async () => {
    const { r } = renderer();
    await FLUSH();
    const books = contexts[0];
    const cells = store(10, 3);
    r.apply(frame(cells), cells);
    const before = { ...books.created };
    for (let i = 0; i < 5; i++) {
      r.setLook({ defaultBg: 0x101010ff + i * 0x100, cursor: 0xffffffff });
      r.setTextStyle({ coverageExponent: 1 + i * 0.1, minimumContrast: 1 + i });
      r.apply(frame(cells), cells);
    }
    expect(books.created).toEqual(before);
    r.dispose();
    expectBalanced();
  });

  it("atlas growth stays under the page cap, and overflowing it starts over at one page", async () => {
    // 250×500 cells: 252×502 slots, 8 per shelf, 4 shelves = 32 per page, so
    // 16 fresh glyphs a frame fill a page every two frames.
    const { r } = renderer(250, 500);
    await FLUSH();
    const books = contexts[0];
    const perPage = 32;
    const perFrame = 16;
    const framesToFill = (ATLAS_DEFAULT_MAX_PAGES * perPage) / perFrame;
    let maxPages = 0;
    for (let i = 0; i < framesToFill; i++) {
      const cells = store(8, 2, 0x4e00 + i * perFrame);
      r.apply(frame(cells), cells);
      maxPages = Math.max(maxPages, r.atlasPages);
      expect(liveOf(books, "Texture")).toBe(1);
      expect(liveOf(books, "Framebuffer")).toBe(0);
    }
    expect(maxPages).toBe(ATLAS_DEFAULT_MAX_PAGES);
    expect(r.atlasResets).toBe(0);

    // One more screen of new glyphs: the cap is full, so the atlas resets
    // and holds only what this screen shows.
    const next = store(8, 2, 0x4e00 + framesToFill * perFrame);
    r.apply(frame(next), next);
    expect(r.atlasResets).toBe(1);
    expect(r.atlasPages).toBe(1);
    expect([...books.layers.values()]).toEqual([1]);

    // And it keeps cycling without ever exceeding the cap.
    for (let i = 0; i < 40; i++) {
      const cells = store(8, 2, 0x5000 + i * perFrame);
      r.apply(frame(cells), cells);
      expect(r.atlasPages).toBeLessThanOrEqual(ATLAS_DEFAULT_MAX_PAGES);
      expect(liveOf(books, "Texture")).toBe(1);
    }
    expect(r.atlasResets).toBeGreaterThan(1);
    r.dispose();
    expectBalanced();
  });

  it("context loss and restore replace the pipeline without leaking or losing buffer storage", async () => {
    const { r, container } = renderer();
    await FLUSH();
    const books = contexts[0];
    const cells = store(10, 3);
    r.apply(frame(cells), cells);
    const live = books.live.size;
    const canvas = container.querySelector("canvas")!;
    canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
    canvas.dispatchEvent(new Event("webglcontextrestored"));
    expect(books.live.size).toBe(live);
    // A delta after the restore must land in buffers that have storage
    // (the stub throws on bufferSubData into an empty buffer).
    cells.ch[0] = 0x5a;
    r.apply(frame(cells, "delta", [{ row: 0, colStart: 0, cellCount: 10 }]), cells);
    r.dispose();
    expectBalanced();
  });

  it("draws nothing while hidden and rebuilds every row when shown", async () => {
    vi.useFakeTimers();
    const { r } = renderer();
    const books = contexts[0];
    const cells = store(10, 3);
    r.apply(frame(cells), cells);
    r.focus(false);
    r.focus(true); // starts the cursor blink
    r.setHidden(true);
    const draws = books.draws;
    const uploads = books.texUploads;
    for (let i = 0; i < 5; i++) {
      const next = store(10, 3, 0x61 + i * 30);
      r.apply(frame(next, "delta", [{ row: 1, colStart: 0, cellCount: 10 }]), next);
    }
    vi.advanceTimersByTime(5000); // blink ticks would repaint
    r.focus(false);
    r.focus(true);
    vi.advanceTimersByTime(5000);
    expect(books.draws).toBe(draws);
    expect(books.texUploads).toBe(uploads);

    r.setHidden(false);
    const shown = store(10, 3, 0x100);
    r.apply(frame(shown, "delta", [{ row: 2, colStart: 0, cellCount: 10 }]), shown);
    expect(books.draws).toBeGreaterThan(draws);
    // The delta named one row; the reveal rebuilt all three, so the new
    // glyphs of rows 0 and 1 were rasterized too.
    expect(books.texUploads - uploads).toBe(30);
    r.dispose();
    expectBalanced();
  });
});

describe("panel hide/show and GPU release", () => {
  beforeEach(() => {
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
  });

  function panel(): { p: TerminalPanel; container: HTMLDivElement } {
    const container = document.createElement("div");
    mockHostRect(container, 800, 400);
    const p = new TerminalPanel({ container, platform: "Linux", renderer: "gl", settings: stubSettings().store });
    return { p, container };
  }

  it("a pane hidden past the release delay gives its context back; showing it builds a new one", () => {
    vi.useFakeTimers();
    const { p } = panel();
    expect(p.glLive).toBe(true);
    expect(contexts.length).toBe(1);

    p.setActive(false);
    vi.advanceTimersByTime(HIDDEN_GL_RELEASE_MS - 1);
    expect(p.glLive).toBe(true);
    expect(contexts[0].lost).toBe(0);
    vi.advanceTimersByTime(1);
    expect(p.glLive).toBe(false);
    expect(contexts[0].live.size).toBe(0);
    expect(contexts[0].lost).toBe(1);

    p.setActive(true);
    expect(p.glLive).toBe(true);
    expect(contexts.length).toBe(2);
    p.dispose();
    expectBalanced();
  });

  it("a quick hide and show keeps the context", () => {
    vi.useFakeTimers();
    const { p } = panel();
    p.setActive(false);
    vi.advanceTimersByTime(HIDDEN_GL_RELEASE_MS / 2);
    p.setActive(true);
    vi.advanceTimersByTime(HIDDEN_GL_RELEASE_MS * 2);
    expect(p.glLive).toBe(true);
    expect(contexts.length).toBe(1);
    expect(contexts[0].lost).toBe(0);
    p.dispose();
    expectBalanced();
  });

  it("many hide/show cycles hold at most one context and balance at the end", () => {
    vi.useFakeTimers();
    const { p } = panel();
    for (let i = 0; i < 10; i++) {
      p.setActive(false);
      vi.advanceTimersByTime(HIDDEN_GL_RELEASE_MS + 1);
      p.setActive(true);
      const alive = contexts.filter((b) => b.lost === 0);
      expect(alive.length).toBe(1);
    }
    expect(contexts.length).toBe(11);
    p.dispose();
    expectBalanced();
  });

  it("disposing a hidden pane cancels the pending release", () => {
    vi.useFakeTimers();
    const { p } = panel();
    p.setActive(false);
    p.dispose();
    vi.advanceTimersByTime(HIDDEN_GL_RELEASE_MS * 2);
    expectBalanced();
  });
});
