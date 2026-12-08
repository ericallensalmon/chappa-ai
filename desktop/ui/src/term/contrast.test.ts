import { describe, expect, it, vi } from "vitest";
import { ContrastCache, contrastRatio, ensureContrast, relativeLuminance } from "./contrast";

const WHITE = 0xffffffff;
const BLACK = 0x000000ff;
const DARK_BG = 0x181818ff;
const LIGHT_BG = 0xffffffff;

describe("WCAG contrast", () => {
  it("measures luminance and ratio the way WCAG defines them", () => {
    expect(relativeLuminance(WHITE)).toBeCloseTo(1, 6);
    expect(relativeLuminance(BLACK)).toBe(0);
    expect(contrastRatio(WHITE, BLACK)).toBeCloseTo(21, 6);
    expect(contrastRatio(BLACK, WHITE)).toBeCloseTo(21, 6);
    expect(contrastRatio(DARK_BG, DARK_BG)).toBe(1);
    // A well-known pair: #767676 on white is just over 4.5.
    expect(contrastRatio(0x767676ff, WHITE)).toBeGreaterThan(4.5);
    expect(contrastRatio(0x777777ff, WHITE)).toBeLessThan(4.5);
  });
});

describe("ensureContrast", () => {
  it("leaves colours alone when the ratio is off or already met", () => {
    expect(ensureContrast(0x303030ff, DARK_BG, 1)).toBe(0x303030ff);
    expect(ensureContrast(0xd8d8d8ff, DARK_BG, 4.5)).toBe(0xd8d8d8ff);
  });

  it("lightens text that leans light on a dark background, just enough", () => {
    const fg = 0x6a9fb5ff; // the dark palette's blue: under 7 on its background
    expect(contrastRatio(fg, DARK_BG)).toBeLessThan(7);
    const out = ensureContrast(fg, DARK_BG, 7);
    expect(contrastRatio(out, DARK_BG)).toBeGreaterThanOrEqual(7);
    expect(relativeLuminance(out)).toBeGreaterThan(relativeLuminance(fg));
    // Mixed towards white, not replaced by it: the hue stays.
    expect(out).not.toBe(WHITE);
    expect(out & 0xff).toBe(0xff);
  });

  it("darkens text that leans dark on a light background", () => {
    const fg = 0xf4bf75ff; // yellow on white
    const out = ensureContrast(fg, LIGHT_BG, 4.5);
    expect(contrastRatio(out, LIGHT_BG)).toBeGreaterThanOrEqual(4.5);
    expect(relativeLuminance(out)).toBeLessThan(relativeLuminance(fg));
  });

  it("goes the other way when the end it leans to cannot reach the ratio", () => {
    // A dark grey just darker than its dark background: black is not far
    // enough away for 4.5, so the text is lightened past the background.
    const bg = 0x303030ff;
    const fg = 0x2a2a2aff;
    const out = ensureContrast(fg, bg, 4.5);
    expect(contrastRatio(out, bg)).toBeGreaterThanOrEqual(4.5);
    expect(relativeLuminance(out)).toBeGreaterThan(relativeLuminance(bg));
  });

  it("takes the nearer end when neither can reach the ratio", () => {
    const grey = 0x777777ff;
    const out = ensureContrast(grey, grey, 21);
    expect([WHITE >>> 0, BLACK >>> 0]).toContain(out);
  });

  it("keeps the alpha byte", () => {
    expect(ensureContrast(0x30303080, DARK_BG, 4.5) & 0xff).toBe(0x80);
  });
});

describe("ContrastCache", () => {
  it("computes each colour pair once and starts over when the ratio changes", () => {
    const compute = vi.fn(ensureContrast);
    const cache = new ContrastCache(4.5, compute);
    const a = cache.adjust(0x303030ff, DARK_BG);
    expect(cache.adjust(0x303030ff, DARK_BG)).toBe(a);
    cache.adjust(0x303030ff, DARK_BG);
    expect(compute).toHaveBeenCalledTimes(1);
    expect(contrastRatio(a, DARK_BG)).toBeGreaterThanOrEqual(4.5);
    expect(cache.setRatio(4.5)).toBe(false);
    expect(cache.setRatio(7)).toBe(true);
    expect(contrastRatio(cache.adjust(0x303030ff, DARK_BG), DARK_BG)).toBeGreaterThanOrEqual(7);
    expect(compute).toHaveBeenCalledTimes(2);
  });

  it("is a pass-through when off", () => {
    const cache = new ContrastCache(1);
    expect(cache.adjust(0x181818ff, DARK_BG)).toBe(0x181818ff);
  });
});
