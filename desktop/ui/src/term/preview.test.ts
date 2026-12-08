// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { decodeFrame } from "./protocol";
import { packHex, setTermPalette } from "./look";
import { buildSample, encodeSample, PREVIEW_COLS, TermPreview } from "./preview";
import { DomRenderer } from "./renderer_dom";
import { stubSettings } from "./test-utils";
import { TERMINAL_DARK, TERMINAL_LIGHT } from "../theme";

afterEach(() => {
  setTermPalette(null);
});

function rowText(sample: ReturnType<typeof buildSample>, r: number): string {
  return sample.rows[r].map((c) => String.fromCodePoint(c.ch)).join("");
}

describe("the preview sample", () => {
  it("covers what a face and a palette are judged on, a full grid wide", () => {
    const sample = buildSample(TERMINAL_DARK);
    for (const row of sample.rows) expect(row).toHaveLength(PREVIEW_COLS);
    const text = sample.rows.map((_, r) => rowText(sample, r)).join("\n");
    for (const needle of ["il1I", "0O", "{ }", "[ ]", "=>", "┌", "░░▒▒▓▓██", " ok ", " warn ", " err ", "$ "]) {
      expect(text).toContain(needle);
    }
    // Every ANSI colour appears as text and as a background; the default
    // foreground on the default background is everywhere else.
    const fgs = new Set(sample.rows.flat().map((c) => c.fg));
    const bgs = new Set(sample.rows.flat().map((c) => c.bg));
    for (const hex of TERMINAL_DARK.ansi) {
      expect(fgs.has(packHex(hex))).toBe(true);
      expect(bgs.has(packHex(hex))).toBe(true);
    }
    expect(fgs.has(packHex(TERMINAL_DARK.foreground))).toBe(true);
    expect(bgs.has(packHex(TERMINAL_DARK.background))).toBe(true);
    // The prompt ends in a visible cursor.
    expect(sample.cursor).toMatchObject({ row: sample.rows.length - 1, shape: "block", visible: true });
    expect(rowText(sample, sample.cursor.row).slice(0, sample.cursor.col)).toMatch(/\$ $/);
  });

  it("follows the palette it is given", () => {
    const light = buildSample(TERMINAL_LIGHT);
    expect(light.rows[0][PREVIEW_COLS - 1].bg).toBe(packHex(TERMINAL_LIGHT.background));
  });

  it("goes through the real frame decoder unchanged", () => {
    const sample = buildSample(TERMINAL_DARK);
    const frame = decodeFrame(encodeSample(sample, 7));
    expect(frame.seq).toBe(7);
    expect(frame.kind).toBe("full");
    expect(frame.cells.cols).toBe(PREVIEW_COLS);
    expect(frame.cells.rows).toBe(sample.rows.length);
    expect(frame.cursor).toEqual(sample.cursor);
    expect(frame.rows).toHaveLength(sample.rows.length);
    sample.rows.forEach((row, r) =>
      row.forEach((c, col) => {
        const idx = r * PREVIEW_COLS + col;
        expect([frame.cells.ch[idx], frame.cells.fg[idx], frame.cells.bg[idx], frame.cells.flags[idx]]).toEqual([
          c.ch,
          c.fg,
          c.bg,
          c.flags,
        ]);
      }),
    );
  });
});

describe("TermPreview", () => {
  async function preview(renderer: "dom" | "gl" = "dom") {
    const harness = stubSettings();
    await harness.store.load();
    const p = new TermPreview({ settings: harness.store, renderer });
    document.body.appendChild(p.element);
    return { p, harness };
  }

  function rowsOf(p: TermPreview): string[] {
    return [...p.element.querySelectorAll(".term-row")].map((r) => r.textContent ?? "");
  }

  it("draws the sample through a renderer (the DOM one where WebGL2 is missing)", async () => {
    const { p } = await preview("gl");
    expect(p.kind).toBe("dom");
    const text = rowsOf(p).join("\n");
    expect(text).toContain("il1I");
    expect(text).toContain("could not reach");
    p.dispose();
  });

  it("repaints when a terminal appearance setting or the palette changes", async () => {
    const apply = vi.spyOn(DomRenderer.prototype, "apply");
    const metrics = vi.spyOn(DomRenderer.prototype, "setMetrics");
    const style = vi.spyOn(DomRenderer.prototype, "setTextStyle");
    const { p, harness } = await preview();
    apply.mockClear();
    metrics.mockClear();

    await harness.store.update({ fontSize: 17 });
    expect(metrics).toHaveBeenCalledWith(expect.objectContaining({ fontSize: 17 }));
    expect(apply).toHaveBeenCalled();

    await harness.store.update({ lineHeight: 1.5 });
    expect(metrics).toHaveBeenLastCalledWith(expect.objectContaining({ cellH: 17 * 1.5 }));

    await harness.store.update({ minimumContrast: 7, textContrast: "medium" });
    expect(style).toHaveBeenLastCalledWith({ coverageExponent: 1.3, minimumContrast: 7 });

    apply.mockClear();
    setTermPalette(TERMINAL_LIGHT);
    expect(apply).toHaveBeenCalledTimes(1);
    const frame = apply.mock.calls[0][0];
    expect(frame.cells.bg[0]).toBe(packHex(TERMINAL_LIGHT.background));

    p.dispose();
    apply.mockRestore();
    metrics.mockRestore();
    style.mockRestore();
  });

  it("lets go of everything on dispose", async () => {
    const dispose = vi.spyOn(DomRenderer.prototype, "dispose");
    const apply = vi.spyOn(DomRenderer.prototype, "apply");
    const { p, harness } = await preview();
    p.dispose();
    expect(dispose).toHaveBeenCalledTimes(1);
    expect(p.element.isConnected).toBe(false);
    apply.mockClear();
    setTermPalette(TERMINAL_LIGHT);
    await harness.store.update({ fontSize: 12 });
    expect(apply).not.toHaveBeenCalled();
    dispose.mockRestore();
    apply.mockRestore();
  });
});
