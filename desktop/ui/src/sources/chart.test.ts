import { describe, expect, it } from "vitest";
import {
  DAY,
  POINTS_MAX,
  SECTION_POINTS_MAX,
  chartSummary,
  clusters,
  compactNumber,
  downsample,
  logTicks,
  nearestIndex,
  niceTicks,
  nudge,
  readChart,
  readPoints,
  seriesPath,
  stops,
  tickLabel,
  timeDomain,
  timeTicks,
  valueAt,
  valueText,
  whenText,
  yAxis,
  type Point,
} from "./chart";

/** A local time today-ish, so tick tests read the same in every zone. */
const at = (h: number, m = 0, s = 0, day = 15): number => new Date(2026, 0, day, h, m, s).getTime();
const none = new Set<string>();

describe("reading a chart", () => {
  it("points: drops what is not [finite, finite | null], sorts by time, keeps the first of equal times", () => {
    expect(readPoints([[3, 30], [1, 10], [2, null], [2, 99], ["4", 1], [5, "x"], [6], null, [Infinity, 1], [7, 7, "extra"]])).toEqual([
      [1, 10],
      [2, null],
      [3, 30],
      [7, 7],
    ]);
    expect(readPoints("nope")).toEqual([]);
  });

  it("is lenient: unknown fields ignored, series need an id and a value, refs a label and value, bands both ends, events a label and time", () => {
    const c = readChart({
      unit: "milliseconds-and-more",
      whatever: 1,
      range: { from: 10, to: 5 },
      y: { min: 5, max: 1, scale: "cubic" },
      series: [
        { id: "a", label: "A", points: [[1, 1]], tone: "loud", style: "bars", extra: true },
        { id: "a", label: "again", points: [[1, 2]] },
        { label: "no id", points: [[1, 1]] },
        { id: "empty", points: [[1, null]] },
        { id: "b", points: [[2, 2]], tone: "accent", style: "area" },
      ],
      refs: [{ label: "T", value: 3, style: "solid", tone: "bad" }, { label: "no value" }, { value: 1 }],
      bands: [{ label: "B", from: 9, to: 4 }, { label: "half", from: 1 }],
      events: [{ t: 5, label: "late" }, { t: 1, end: 0, label: "backwards window", detail: "d", link: { url: "https://h.example/x" } }, { label: "no time" }, { t: 2 }],
    });
    expect(c.unit).toBe("millisecond…");
    expect(c.range).toBeUndefined();
    expect(c.y).toEqual({ scale: "linear" });
    expect(c.series).toEqual([
      { id: "a", label: "A", points: [[1, 1]], style: "line" },
      { id: "b", label: "b", points: [[2, 2]], style: "area", tone: "accent" },
    ]);
    expect(c.refs).toEqual([{ label: "T", value: 3, style: "solid", tone: "bad" }]);
    expect(c.bands).toEqual([{ label: "B", from: 4, to: 9 }]);
    expect(c.events).toEqual([
      { t: 1, label: "backwards window", detail: "d", link: { label: "https://h.example/x", url: "https://h.example/x" } },
      { t: 5, label: "late" },
    ]);
    expect(c.notices).toEqual([]);
    expect(readChart(null)).toEqual({ y: { scale: "linear" }, series: [], refs: [], bands: [], events: [], notices: [] });
  });

  it("labels are one line of text, markdown links reduced to their text, cut when long", () => {
    const c = readChart({ series: [{ id: "a", label: "line\none [x](https://evil.example)", points: [[1, 1]] }], refs: [{ label: "r".repeat(200), value: 1 }] });
    expect(c.series[0].label).toBe("line one x");
    expect(c.refs[0].label.length).toBe(80);
    expect(c.refs[0].label.endsWith("…")).toBe(true);
  });

  it("caps: 8 series, 20 refs, 10 bands, 200 events (the latest), each with a notice", () => {
    const c = readChart({
      series: Array.from({ length: 10 }, (_, i) => ({ id: `s${i}`, points: [[1, i]] })),
      refs: Array.from({ length: 25 }, (_, i) => ({ label: `r${i}`, value: i })),
      bands: Array.from({ length: 12 }, (_, i) => ({ label: `b${i}`, from: i, to: i + 1 })),
      events: Array.from({ length: 210 }, (_, i) => ({ t: i, label: `e${i}` })),
    });
    expect(c.series.map((s) => s.id)).toEqual(["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7"]);
    expect(c.refs.length).toBe(20);
    expect(c.bands.length).toBe(10);
    expect(c.events.length).toBe(200);
    expect(c.events[0].label).toBe("e10");
    expect(c.notices).toEqual([
      "10 series sent, the first 8 drawn.",
      "25 reference lines sent, the first 20 drawn.",
      "12 bands sent, the first 10 drawn.",
      "210 events sent, the last 200 drawn.",
    ]);
  });

  it("a series over the cap is thinned to it, and the spikes survive", () => {
    const points = Array.from({ length: 5000 }, (_, i) => [i * 1000, 10] as Point);
    points[1234] = [1234 * 1000, 999];
    points[4321] = [4321 * 1000, -50];
    const c = readChart({ series: [{ id: "a", label: "A", points }] });
    const s = c.series[0];
    expect(s.points.length).toBeLessThanOrEqual(POINTS_MAX);
    expect(s.points).toContainEqual([1234 * 1000, 999]);
    expect(s.points).toContainEqual([4321 * 1000, -50]);
    expect(c.notices).toEqual(["A: 5000 points, drawn as 2000 (highs and lows kept)."]);
  });

  it("a section's series share one points budget", () => {
    const series = Array.from({ length: 4 }, (_, k) => ({ id: `s${k}`, points: Array.from({ length: 1500 }, (_, i) => [i, (i * 7 + k) % 13]) }));
    const c = readChart({ series });
    const total = c.series.reduce((n, s) => n + s.points.length, 0);
    expect(total).toBeLessThanOrEqual(SECTION_POINTS_MAX);
    expect(c.notices).toEqual([`6000 points in all, drawn as ${total} (highs and lows kept).`]);
  });

  it("downsampling keeps each bucket's low, high and first gap in time order", () => {
    const pts: Point[] = [[0, 5], [1, 9], [2, null], [3, 1], [4, 5], [5, 5]];
    expect(downsample(pts, 3)).toEqual([[1, 9], [2, null], [3, 1]]);
    expect(downsample(pts, 10)).toBe(pts);
  });

  it("a log scale over a value at or below zero is drawn linear, with a notice", () => {
    const bad = readChart({ y: { scale: "log" }, series: [{ id: "a", points: [[1, 0], [2, 10]] }] });
    expect(bad.y.scale).toBe("linear");
    expect(bad.notices).toEqual(["A log scale needs values above zero; drawn on a linear scale."]);
    const good = readChart({ y: { scale: "log" }, series: [{ id: "a", points: [[1, 1], [2, 1000]] }] });
    expect(good.y.scale).toBe("log");
    expect(good.notices).toEqual([]);
  });
});

describe("scales and ticks", () => {
  it("nice ticks fall on 1/2/2.5/5 steps and cover the values", () => {
    expect(niceTicks(0, 100, 5)).toEqual({ min: 0, max: 100, ticks: [0, 20, 40, 60, 80, 100] });
    expect(niceTicks(176, 268, 4)).toEqual({ min: 175, max: 275, ticks: [175, 200, 225, 250, 275] });
    expect(niceTicks(0.1, 0.35, 5).ticks).toEqual([0.1, 0.15, 0.2, 0.25, 0.3, 0.35]);
  });

  it("log ticks are powers of ten, with 2 and 5 inside a single decade", () => {
    expect(logTicks(3, 4000)).toEqual({ min: 1, max: 10000, ticks: [1, 10, 100, 1000, 10000] });
    expect(logTicks(20, 80)).toEqual({ min: 10, max: 100, ticks: [10, 20, 50, 100] });
  });

  it("the y axis follows the shown series and the refs; the chart's own min/max win; one value gets room", () => {
    const c = readChart({ series: [{ id: "a", points: [[1, 10], [2, 20]] }, { id: "b", points: [[1, 500]] }], refs: [{ label: "T", value: 30 }] });
    expect(yAxis(c, none, 4)!.max).toBeGreaterThanOrEqual(500);
    expect(yAxis(c, new Set(["b"]), 4)).toMatchObject({ min: 10, max: 30 });
    const fixed = readChart({ y: { min: 0, max: 1000 }, series: [{ id: "a", points: [[1, 10]] }] });
    expect(yAxis(fixed, none, 4)).toMatchObject({ min: 0, max: 1000 });
    const one = yAxis(readChart({ series: [{ id: "a", points: [[1, 50]] }] }), none, 4)!;
    expect(one.min).toBeLessThan(50);
    expect(one.max).toBeGreaterThan(50);
    expect(yAxis(readChart({}), none, 4)).toBeNull();
    expect(yAxis(readChart({ bands: [{ label: "B", from: 1, to: 2 }] }), none, 4)).toMatchObject({ min: 1, max: 2 });
  });

  it("the time span is the range, else every point and event (an event window's end too)", () => {
    expect(timeDomain(readChart({ range: { from: 1, to: 9 }, series: [{ id: "a", points: [[100, 1]] }] }))).toEqual([1, 9]);
    expect(timeDomain(readChart({ series: [{ id: "a", points: [[100, 1], [200, 1]] }], events: [{ t: 50, end: 300, label: "e" }] }))).toEqual([50, 300]);
    expect(timeDomain(readChart({ series: [{ id: "a", points: [[100, 1]] }] }))).toEqual([100 - 30_000, 100 + 30_000]);
    expect(timeDomain(readChart({}))).toBeNull();
  });

  it("time ticks: the smallest round step that fits, on round local times", () => {
    const two = timeTicks(at(8, 3), at(10, 1), 5);
    expect(two.step).toBe(30 * 60 * 1000);
    expect(two.ticks).toEqual([at(8, 30), at(9), at(9, 30), at(10)]);
    expect(two.ticks.map((t) => tickLabel(t, two.step))).toEqual(["08:30", "09:00", "09:30", "10:00"]);
    const secs = timeTicks(at(10, 0, 1), at(10, 0, 59), 4);
    expect(secs.step).toBe(15_000);
    expect(secs.ticks.map((t) => tickLabel(t, secs.step))).toEqual(["10:00:15", "10:00:30", "10:00:45"]);
    const week = timeTicks(at(12, 0, 0, 1), at(12, 0, 0, 8), 8);
    expect(week.step).toBe(DAY);
    expect(week.ticks.map((t) => tickLabel(t, week.step))).toEqual(["Jan 2", "Jan 3", "Jan 4", "Jan 5", "Jan 6", "Jan 7", "Jan 8"]);
    // A tick at midnight within an hour step says which day it is.
    const night = timeTicks(at(22), at(2, 0, 0, 16), 5);
    expect(night.ticks.map((t) => tickLabel(t, night.step))).toContain("Jan 16");
    expect(timeTicks(5, 5, 4).ticks).toEqual([]);
  });

  it("numbers are compact, values carry their unit", () => {
    expect([0, 182, 12.345, 0.25, 1200, 1000, 15_300, 2_500_000, 3e9, -1500].map(compactNumber)).toEqual([
      "0", "182", "12.3", "0.25", "1.2k", "1k", "15.3k", "2.5M", "3B", "-1.5k",
    ]);
    expect([valueText(182, "ms"), valueText(71, "%"), valueText(1200, "req/s"), valueText(3, undefined)]).toEqual(["182 ms", "71%", "1.2k req/s", "3"]);
    expect(whenText(at(10, 3))).toBe("Jan 15 10:03");
    expect(whenText(at(10, 3, 7))).toBe("Jan 15 10:03:07");
  });
});

describe("layout helpers", () => {
  it("markers closer than the gap cluster; chains join", () => {
    expect(clusters([0, 4, 9, 30, 100, 105], 6)).toEqual([[0, 1, 2], [3], [4, 5]]);
    expect(clusters([], 6)).toEqual([]);
  });

  it("ref labels nudge apart, stay in bounds, and one that cannot fit is left out", () => {
    expect(nudge([50, 52, 100], 12, 0, 200)).toEqual([50, 62, 100]);
    expect(nudge([195, 198], 12, 0, 200)).toEqual([188, 200]);
    const tight = nudge([10, 10, 10, 10], 12, 0, 24);
    expect(tight.filter((y) => y !== null).length).toBe(3);
    const placed = tight.filter((y): y is number => y !== null).sort((a, b) => a - b);
    for (let i = 1; i < placed.length; i++) expect(placed[i] - placed[i - 1]).toBeGreaterThanOrEqual(12);
  });

  it("nearest time, stops of the shown series, a value at a time (step holds)", () => {
    expect([nearestIndex([10, 20, 30], 14), nearestIndex([10, 20, 30], 16), nearestIndex([10, 20, 30], 99), nearestIndex([], 1)]).toEqual([0, 1, 2, -1]);
    const c = readChart({ series: [{ id: "a", points: [[10, 1], [30, 3]] }, { id: "b", style: "step", points: [[20, 5], [40, null]] }] });
    expect(stops(c, none)).toEqual([10, 20, 30, 40]);
    expect(stops(c, new Set(["b"]))).toEqual([10, 30]);
    expect(valueAt(c.series[0], 12)).toBe(1);
    expect(valueAt(c.series[1], 35)).toBe(5);
    expect(valueAt(c.series[1], 15)).toBeNull();
    expect(valueAt(c.series[1], 40)).toBeNull();
  });

  it("paths: a gap breaks the line, a lone point is a dot, step holds, area closes to the base", () => {
    const id = (n: number): number => n;
    const pts: Point[] = [[0, 0], [10, 10], [20, null], [30, 5], [40, null], [50, 1], [60, 2]];
    expect(seriesPath(pts, id, id, "line", 0)).toEqual({ line: "M0,0L10,10M50,1L60,2", area: "", dots: [[30, 5]] });
    expect(seriesPath([[0, 0], [10, 10]], id, id, "step", 0).line).toBe("M0,0H10V10");
    expect(seriesPath([[0, 4], [10, 6]], id, id, "area", 20).area).toBe("M0,4L10,6L10,20L0,20Z");
  });

  it("the summary names the series, unit, span, latest values, crossed refs and events", () => {
    const c = readChart({
      unit: "ms",
      series: [{ id: "p99", label: "p99", points: [[at(9), 180], [at(10), 260], [at(11), 182]] }, { id: "p50", label: "p50", points: [[at(9), 90], [at(11), 95]] }],
      refs: [{ label: "Target", value: 250 }],
      events: [{ t: at(10), label: "Deploy" }],
    });
    expect(chartSummary(c, none)).toBe(
      "Chart of p99, p50 in ms, Jan 15 09:00 to Jan 15 11:00. Latest: p99 182 ms, p50 95 ms. p99 crosses Target (250 ms). 1 event.",
    );
    expect(chartSummary(c, new Set(["p99"]))).toBe("Chart of p50 in ms, Jan 15 09:00 to Jan 15 11:00. Latest: p50 95 ms. 1 event.");
    expect(chartSummary(readChart({}), none)).toBe("Chart with no data.");
  });
});
