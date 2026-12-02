import { describe, expect, it } from "vitest";
import { bytesText, deltaOf, durationText, formatValue, meetsTarget, metricParts, metricText, metricTone, readMetric, sparkPoints, TREND_MAX } from "./metric";
import type { Metric } from "./types";

describe("reading a metric", () => {
  it("needs a finite value; keeps only fields that check out and ignores unknown ones", () => {
    for (const bad of [null, 3, "182", [], {}, { value: "182" }, { value: NaN }, { value: Infinity }]) expect(readMetric(bad)).toBeNull();
    expect(
      readMetric({
        value: 182,
        unit: "  req/s\n",
        baseline: 170,
        target: 200,
        better: "lower",
        noise: { pct: 2 },
        trend: [1, "x", 2, NaN, 3],
        format: "duration-ms",
        colour: "#f00",
      }),
    ).toEqual({ value: 182, unit: "req/s", baseline: 170, target: 200, better: "lower", noise: { pct: 2 }, trend: [1, 2, 3], format: "duration-ms" });
    expect(
      readMetric({ value: 1, baseline: Infinity, target: "200", better: "smaller", noise: -1, trend: "sideways", format: "hex" }),
    ).toEqual({ value: 1 });
    expect(readMetric({ value: 1, noise: { pct: -5 } })).toEqual({ value: 1 });
    expect(readMetric({ value: 1, noise: 0 })).toEqual({ value: 1, noise: 0 });
    // A trend needs two values to be a line; a long one keeps the latest.
    expect(readMetric({ value: 1, trend: [5] })).toEqual({ value: 1 });
    const long = Array.from({ length: TREND_MAX + 10 }, (_, i) => i);
    expect(readMetric({ value: 1, trend: long })!.trend).toEqual(long.slice(10));
    expect(readMetric({ value: 1, trend: "up" })!.trend).toBe("up");
    expect(readMetric({ value: 1, unit: "a-very-long-unit-name" })!.unit).toBe("a-very-long-");
  });
});

describe("metric formats", () => {
  it("duration-ms reads as ms, s, min, h", () => {
    expect([182, 0.25, 999, 1400, 12_345, 90_000, 5_400_000].map(durationText)).toEqual(["182 ms", "0.25 ms", "999 ms", "1.4 s", "12.3 s", "1.5 min", "1.5 h"]);
  });

  it("bytes in powers of 1000", () => {
    expect([512, 1500, 12_300_000, 4.2e9, 7e12].map(bytesText)).toEqual(["512 B", "1.5 kB", "12.3 MB", "4.2 GB", "7 TB"]);
  });

  it("percent is a percentage already; number is compact with its unit", () => {
    expect(formatValue(99.95, { format: "percent" })).toBe("99.95%");
    expect(formatValue(71, { format: "percent" })).toBe("71%");
    expect(formatValue(1234, { unit: "req/s" })).toBe("1.23k req/s");
    expect(formatValue(5, { unit: "%" })).toBe("5%");
    expect(formatValue(42, {})).toBe("42");
    expect(formatValue(42, { format: "number", unit: "ms" })).toBe("42 ms");
    // A format sets the unit; a sent unit does not double it.
    expect(formatValue(1400, { format: "duration-ms", unit: "ms" })).toBe("1.4 s");
  });
});

const ms = (m: Partial<Metric> & { value: number }): Metric => ({ format: "duration-ms", ...m });

describe("the change against a baseline", () => {
  it("draws the change absolute and in percent, with an arrow", () => {
    const p = metricParts(ms({ value: 182, baseline: 170, better: "lower" }));
    expect([p.value, p.mark, p.change, p.tone]).toEqual(["182 ms", "↑", "+12 ms (+7%)", "bad"]);
    const q = metricParts(ms({ value: 150, baseline: 170, better: "lower" }));
    expect([q.mark, q.change, q.tone]).toEqual(["↓", "−20 ms (−12%)", "ok"]);
    // A small relative change keeps a decimal; a zero baseline has no percent.
    expect(metricParts({ value: 100.5, baseline: 100 }).change).toBe("+0.5 (+0.5%)");
    expect(metricParts({ value: 3, baseline: 0 }).change).toBe("+3");
  });

  it("better says which way is worse; without it the change is neutral", () => {
    expect(metricTone({ value: 99.9, baseline: 99.95, better: "higher", format: "percent" })).toBe("bad");
    expect(metricTone({ value: 99.99, baseline: 99.95, better: "higher" })).toBe("ok");
    expect(metricTone({ value: 120, baseline: 100 })).toBeNull();
    expect(deltaOf({ value: 120, baseline: 100 })!.verdict).toBeNull();
  });

  it("a change within the noise is muted '≈', by an absolute amount or a percent of the baseline", () => {
    // Absolute: 3 ms of noise.
    const abs = metricParts(ms({ value: 172, baseline: 170, better: "lower", noise: 3 }));
    expect([abs.mark, abs.change, abs.tone]).toEqual(["≈", "+2 ms (+1%)", "muted"]);
    expect(metricTone(ms({ value: 174, baseline: 170, better: "lower", noise: 3 }))).toBe("bad");
    // Percent: 5% of 200 = 10.
    expect(metricTone(ms({ value: 190, baseline: 200, better: "lower", noise: { pct: 5 } }))).toBe("muted");
    expect(metricTone(ms({ value: 189, baseline: 200, better: "lower", noise: { pct: 5 } }))).toBe("ok");
    // No change at all is the same, with or without noise, and without a direction too.
    expect(deltaOf({ value: 5, baseline: 5 })).toMatchObject({ dir: "same", verdict: "same" });
    expect(metricParts({ value: 5, baseline: 5 }).change).toBe("±0 (±0%)");
    expect(metricTone({ value: 6, baseline: 5, noise: 2 })).toBe("muted");
  });

  it("a percentage's change is in points", () => {
    expect(metricParts({ value: 99.9, baseline: 99.95, format: "percent" }).change).toBe("−0.05 pt (−0.1%)");
  });
});

describe("a target without a baseline", () => {
  it("meets → ok, misses → bad, shown as 'target …'; no direction → no tone", () => {
    expect(metricParts(ms({ value: 182, target: 200, better: "lower" }))).toMatchObject({ change: null, mark: null, target: "target 200 ms", tone: "ok" });
    expect(metricParts(ms({ value: 230, target: 200, better: "lower" })).tone).toBe("bad");
    expect(metricTone({ value: 99.9, target: 99.95, better: "higher" })).toBe("bad");
    expect(meetsTarget({ value: 200, target: 200, better: "lower" })).toBe(true);
    expect(metricParts(ms({ value: 182, target: 200 }))).toMatchObject({ target: "target 200 ms", tone: null });
    // With a baseline the baseline decides the tone and no target is drawn.
    expect(metricParts(ms({ value: 230, baseline: 240, target: 200, better: "lower" }))).toMatchObject({ target: null, tone: "ok" });
  });
});

describe("the spoken text", () => {
  it("says the value, the change, the baseline and the verdict", () => {
    expect(metricText("p99", ms({ value: 182, baseline: 170, better: "lower" }))).toBe("p99 182 ms, up 12 ms (7%) from baseline 170 ms, worse");
    expect(metricText("p99", ms({ value: 160, baseline: 170, better: "lower" }))).toBe("p99 160 ms, down 10 ms (6%) from baseline 170 ms, better");
    expect(metricText("p99", ms({ value: 171, baseline: 170, better: "lower", noise: 3 }))).toBe("p99 171 ms, within noise of baseline 170 ms");
    expect(metricText("rate", { value: 120, baseline: 100 })).toBe("rate 120, up 20 (20%) from baseline 100");
    expect(metricText("p99", ms({ value: 230, target: 200, better: "lower", trend: "up" }))).toBe("p99 230 ms, target 200 ms, misses it, trending up");
    expect(metricText("", ms({ value: 5, trend: [1, 2, 3] }))).toBe("5 ms, trend over 3 values");
  });

  it("names a trend word's glyph", () => {
    expect(["up", "down", "flat"].map((t) => metricParts({ value: 1, trend: t as "up" }).trendGlyph)).toEqual(["↗", "↘", "→"]);
    expect(metricParts({ value: 1, trend: [1, 2] }).trendGlyph).toBeNull();
  });
});

describe("sparkline points", () => {
  it("spans the box, highest at the top; a flat line sits in the middle", () => {
    expect(sparkPoints([0, 10, 5], 48, 14)).toEqual([
      [2, 12],
      [24, 2],
      [46, 7],
    ]);
    expect(sparkPoints([3, 3], 48, 14).map((p) => p[1])).toEqual([7, 7]);
    expect(sparkPoints([1], 48, 14)).toEqual([]);
  });
});
