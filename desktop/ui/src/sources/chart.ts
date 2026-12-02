// A section's time-series chart as data: the lenient reader (caps,
// downsampling, the log-scale fallback) and the plain arithmetic the
// drawing needs (scales, ticks, number and time labels, clustering, label
// nudging, the spoken summary). Nothing here touches the DOM; `chart_view`
// draws what these functions compute.

import { oneLine } from "./prs_model";
import type { Chart, ChartBand, ChartEvent, ChartRef, ChartSeries, ChartTone, Link } from "./types";

/** One point as read: epoch ms, value or null (a gap). */
export type Point = [number, number | null];

/** A chart as read: every list present, every field checked. */
export interface ReadChart extends Chart {
  y: { min?: number; max?: number; scale: "linear" | "log" };
  series: (ChartSeries & { style: "line" | "step" | "area" })[];
  refs: (ChartRef & { style: "solid" | "dashed" })[];
  bands: ChartBand[];
  events: ChartEvent[];
  notices: string[];
}

// Caps. Over a cap the list is trimmed and a notice says so; a long series
// is thinned so that each bucket keeps its lowest and highest value (a
// spike survives), never by dropping every n-th point.
export const SERIES_MAX = 8;
export const POINTS_MAX = 2000;
export const REFS_MAX = 20;
export const BANDS_MAX = 10;
export const EVENTS_MAX = 200;
/** Points one section may draw in all: two full series' worth. More points
 *  than the chart is wide add nothing but work on every poll. */
export const SECTION_POINTS_MAX = 2 * POINTS_MAX;
export const UNIT_MAX = 12;
export const LABEL_MAX = 80;
export const DETAIL_MAX = 500;

const CHART_TONES: ReadonlySet<string> = new Set(["ok", "warn", "bad", "muted", "accent"]);

const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** One line of text, cut at `max` characters with an ellipsis. */
function text(v: unknown, max = LABEL_MAX): string | null {
  const s = typeof v === "string" ? oneLine(v) : "";
  if (s === "") return null;
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

const tone = (v: unknown): ChartTone | null => (typeof v === "string" && CHART_TONES.has(v) ? (v as ChartTone) : null);

function readLink(v: unknown): Link | null {
  const l = obj(v);
  const url = typeof l?.url === "string" ? l.url : null;
  if (!url) return null;
  return { label: text(l!.label) ?? url, url };
}

/** A series' points: entries that are not `[finite, finite | null]` are
 *  dropped, the rest sorted by time; of two points at the same time the
 *  first sent stands. */
export function readPoints(v: unknown): Point[] {
  const out: Point[] = [];
  for (const p of list(v)) {
    if (!Array.isArray(p) || p.length < 2) continue;
    const t = num(p[0]);
    const val = p[1] === null ? null : num(p[1]);
    if (t === null || (val === null && p[1] !== null)) continue;
    out.push([t, val]);
  }
  // A stable sort keeps the first of equal times first.
  out.sort((a, b) => a[0] - b[0]);
  return out.filter((p, i) => i === 0 || p[0] !== out[i - 1][0]);
}

/**
 * At most `max` points (max >= 3), keeping in each bucket its lowest and
 * highest value and its first gap, in time order: a spike or a dip a
 * plain every-n-th pick would skip is still drawn, and a gap still breaks
 * the line.
 */
export function downsample(points: Point[], max: number): Point[] {
  if (points.length <= max) return points;
  const buckets = Math.max(1, Math.floor(max / 3));
  const size = points.length / buckets;
  const out: Point[] = [];
  for (let b = 0; b < buckets; b++) {
    const lo = Math.floor(b * size);
    const hi = Math.min(points.length, Math.floor((b + 1) * size));
    let min = -1;
    let mx = -1;
    let gap = -1;
    for (let i = lo; i < hi; i++) {
      const v = points[i][1];
      if (v === null) {
        if (gap < 0) gap = i;
        continue;
      }
      if (min < 0 || v < (points[min][1] as number)) min = i;
      if (mx < 0 || v > (points[mx][1] as number)) mx = i;
    }
    for (const i of [...new Set([min, mx, gap])].filter((i) => i >= 0).sort((a, c) => a - c)) out.push(points[i]);
  }
  return out;
}

const valuesOf = (points: Point[]): number[] => points.map((p) => p[1]).filter((v): v is number => v !== null);

/**
 * A chart read leniently. Unknown fields are ignored; a series needs an id
 * and at least one value; a ref a label and a value; a band a label and both
 * ends; an event a label and a time (an `end` before its time is dropped).
 * Caps trim with a notice. A log scale over values at or below zero is drawn
 * linear, with a notice.
 */
export function readChart(v: unknown): ReadChart {
  const c = obj(v) ?? {};
  const notices: string[] = [];

  const unit = text(c.unit, UNIT_MAX);
  const r = obj(c.range);
  const from = num(r?.from);
  const to = num(r?.to);
  const y = obj(c.y);
  let yMin = num(y?.min);
  let yMax = num(y?.max);
  if (yMin !== null && yMax !== null && yMin >= yMax) yMin = yMax = null;
  let scale: "linear" | "log" = y?.scale === "log" ? "log" : "linear";

  const series: ReadChart["series"] = [];
  const seen = new Set<string>();
  let sentSeries = 0;
  for (const raw of list(c.series)) {
    const s = obj(raw);
    const id = typeof s?.id === "string" && s.id !== "" ? s.id : null;
    if (!s || id === null || seen.has(id)) continue;
    let points = readPoints(s.points);
    if (valuesOf(points).length === 0) continue;
    seen.add(id);
    sentSeries++;
    if (series.length >= SERIES_MAX) continue;
    const label = text(s.label) ?? text(id) ?? "series";
    if (points.length > POINTS_MAX) {
      notices.push(`${label}: ${points.length} points, drawn as ${POINTS_MAX} (highs and lows kept).`);
      points = downsample(points, POINTS_MAX);
    }
    const t = tone(s.tone);
    const style = s.style === "step" || s.style === "area" ? s.style : "line";
    series.push({ id, label, points, style, ...(t ? { tone: t } : {}) });
  }
  if (sentSeries > SERIES_MAX) notices.push(`${sentSeries} series sent, the first ${SERIES_MAX} drawn.`);
  const total = series.reduce((n, s) => n + s.points.length, 0);
  if (total > SECTION_POINTS_MAX) {
    const per = Math.max(3, Math.floor(SECTION_POINTS_MAX / series.length));
    for (const s of series) s.points = downsample(s.points, per);
    const drawn = series.reduce((n, s) => n + s.points.length, 0);
    notices.push(`${total} points in all, drawn as ${drawn} (highs and lows kept).`);
  }

  const refs: ReadChart["refs"] = [];
  for (const raw of list(c.refs)) {
    const x = obj(raw);
    const label = text(x?.label);
    const value = num(x?.value);
    if (!x || label === null || value === null) continue;
    const t = tone(x.tone);
    refs.push({ label, value, style: x.style === "solid" ? "solid" : "dashed", ...(t ? { tone: t } : {}) });
  }
  if (refs.length > REFS_MAX) notices.push(`${refs.length} reference lines sent, the first ${REFS_MAX} drawn.`);
  refs.splice(REFS_MAX);

  const bands: ChartBand[] = [];
  for (const raw of list(c.bands)) {
    const x = obj(raw);
    const label = text(x?.label);
    const a = num(x?.from);
    const b = num(x?.to);
    if (!x || label === null || a === null || b === null) continue;
    const t = tone(x.tone);
    bands.push({ label, from: Math.min(a, b), to: Math.max(a, b), ...(t ? { tone: t } : {}) });
  }
  if (bands.length > BANDS_MAX) notices.push(`${bands.length} bands sent, the first ${BANDS_MAX} drawn.`);
  bands.splice(BANDS_MAX);

  const events: ChartEvent[] = [];
  for (const raw of list(c.events)) {
    const x = obj(raw);
    const label = text(x?.label);
    const t = num(x?.t);
    if (!x || label === null || t === null) continue;
    const end = num(x.end);
    const detail = text(x.detail, DETAIL_MAX);
    const link = readLink(x.link);
    const tn = tone(x.tone);
    events.push({
      t,
      label,
      ...(end !== null && end > t ? { end } : {}),
      ...(detail ? { detail } : {}),
      ...(tn ? { tone: tn } : {}),
      ...(link ? { link } : {}),
    });
  }
  events.sort((a, b) => a.t - b.t);
  if (events.length > EVENTS_MAX) notices.push(`${events.length} events sent, the last ${EVENTS_MAX} drawn.`);
  events.splice(0, Math.max(0, events.length - EVENTS_MAX));

  if (scale === "log") {
    const all = [...series.flatMap((s) => valuesOf(s.points)), ...refs.map((x) => x.value), ...(yMin !== null ? [yMin] : [])];
    if (all.some((x) => x <= 0)) {
      scale = "linear";
      notices.push("A log scale needs values above zero; drawn on a linear scale.");
    }
  }

  return {
    ...(unit ? { unit } : {}),
    ...(from !== null && to !== null && from < to ? { range: { from, to } } : {}),
    y: { ...(yMin !== null ? { min: yMin } : {}), ...(yMax !== null ? { max: yMax } : {}), scale },
    series,
    refs,
    bands,
    events,
    notices,
  };
}

// ---- domains and scales ---------------------------------------------------

/** The time span drawn: the chart's `range`, else every point and event.
 *  Null when there is nothing to place in time. A single instant widens to
 *  a minute around it. */
export function timeDomain(c: ReadChart): [number, number] | null {
  if (c.range) return [c.range.from, c.range.to];
  const ts = [...c.series.flatMap((s) => s.points.map((p) => p[0])), ...c.events.flatMap((e) => (e.end !== undefined ? [e.t, e.end] : [e.t]))];
  if (ts.length === 0) return null;
  const lo = Math.min(...ts);
  const hi = Math.max(...ts);
  return lo < hi ? [lo, hi] : [lo - 30_000, hi + 30_000];
}

/** The y axis: its ends and its tick values. */
export interface YAxis {
  min: number;
  max: number;
  ticks: number[];
  scale: "linear" | "log";
}

/** Ticks at 1, 2, 2.5 or 5 × 10^k, about `count` of them, covering
 *  [min, max]; the returned ends are the outer ticks. */
export function niceTicks(min: number, max: number, count: number): { min: number; max: number; ticks: number[] } {
  if (!(max > min)) return { min, max, ticks: [min] };
  const raw = (max - min) / Math.max(1, count);
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= raw * (1 - 1e-9)) ?? 10 * mag;
  const lo = Math.floor(min / step + 1e-9) * step;
  const hi = Math.ceil(max / step - 1e-9) * step;
  const ticks: number[] = [];
  for (let i = 0; lo + i * step <= hi + step * 1e-9; i++) ticks.push(Number((lo + i * step).toPrecision(12)));
  return { min: ticks[0], max: ticks[ticks.length - 1], ticks };
}

/** Powers of ten covering [min, max] (min > 0); within one decade, the 2
 *  and 5 multiples too. */
export function logTicks(min: number, max: number): { min: number; max: number; ticks: number[] } {
  const lo = Math.floor(Math.log10(min) + 1e-9);
  let hi = Math.ceil(Math.log10(max) - 1e-9);
  if (hi <= lo) hi = lo + 1;
  const p = (m: number, e: number): number => Number((m * 10 ** e).toPrecision(12));
  const ticks: number[] = [];
  for (let e = lo; e <= hi; e++) {
    ticks.push(p(1, e));
    if (hi - lo === 1 && e < hi) ticks.push(p(2, e), p(5, e));
  }
  return { min: p(1, lo), max: p(1, hi), ticks };
}

/**
 * The y axis for the series not hidden, the refs, and the chart's own
 * `y.min`/`y.max` (which win). With no values at all, the bands decide;
 * with none of those either, null.
 */
export function yAxis(c: ReadChart, hidden: ReadonlySet<string>, count: number): YAxis | null {
  let values = [...c.series.filter((s) => !hidden.has(s.id)).flatMap((s) => valuesOf(s.points)), ...c.refs.map((r) => r.value)];
  if (values.length === 0) values = c.bands.flatMap((b) => [b.from, b.to]);
  if (c.y.min !== undefined) values.push(c.y.min);
  if (c.y.max !== undefined) values.push(c.y.max);
  if (values.length === 0) return null;
  if (c.y.scale === "log") {
    const pos = values.filter((v) => v > 0);
    const t = logTicks(c.y.min ?? Math.min(...pos), c.y.max ?? Math.max(...pos));
    const min = c.y.min ?? t.min;
    const max = c.y.max ?? t.max;
    return { min, max, ticks: t.ticks.filter((v) => v >= min && v <= max), scale: "log" };
  }
  let lo = c.y.min ?? Math.min(...values);
  let hi = c.y.max ?? Math.max(...values);
  if (lo === hi) {
    const pad = Math.abs(lo) * 0.1 || 1;
    if (c.y.min === undefined) lo -= pad;
    if (c.y.max === undefined) hi += pad;
  }
  const t = niceTicks(lo, hi, count);
  const min = c.y.min ?? t.min;
  const max = c.y.max ?? t.max;
  return { min, max, ticks: t.ticks.filter((v) => v >= min - 1e-9 && v <= max + 1e-9), scale: "linear" };
}

/** A value's pixel row: `top` at the axis's max, `bottom` at its min. */
export function yScale(axis: YAxis, top: number, bottom: number): (v: number) => number {
  if (axis.scale === "log") {
    const a = Math.log10(axis.min);
    const b = Math.log10(axis.max);
    return (v) => bottom - ((Math.log10(Math.max(v, Number.MIN_VALUE)) - a) / (b - a)) * (bottom - top);
  }
  const span = axis.max - axis.min || 1;
  return (v) => bottom - ((v - axis.min) / span) * (bottom - top);
}

/** A time's pixel column. */
export function xScale(domain: [number, number], left: number, right: number): (t: number) => number {
  const span = domain[1] - domain[0] || 1;
  return (t) => left + ((t - domain[0]) / span) * (right - left);
}

// ---- time ticks -----------------------------------------------------------

const SEC = 1000;
const MIN = 60 * SEC;
const HOUR = 60 * MIN;
export const DAY = 24 * HOUR;
const TIME_STEPS = [
  SEC, 2 * SEC, 5 * SEC, 10 * SEC, 15 * SEC, 30 * SEC,
  MIN, 2 * MIN, 5 * MIN, 10 * MIN, 15 * MIN, 30 * MIN,
  HOUR, 2 * HOUR, 3 * HOUR, 6 * HOUR, 12 * HOUR,
  DAY, 2 * DAY, 7 * DAY, 14 * DAY, 30 * DAY,
];

/**
 * Time ticks in local time, at most `maxCount`: the smallest step from one
 * second to 30 days that fits, each tick a round local time (a step of an
 * hour or less counts from local midnight, day steps fall on midnights).
 */
export function timeTicks(from: number, to: number, maxCount: number): { step: number; ticks: number[] } {
  const span = to - from;
  if (!(span > 0) || maxCount < 1) return { step: MIN, ticks: [] };
  const step = TIME_STEPS.find((s) => span / s <= maxCount) ?? Math.ceil(span / maxCount / (30 * DAY)) * 30 * DAY;
  const ticks: number[] = [];
  const midnight = new Date(from);
  midnight.setHours(0, 0, 0, 0);
  if (step < DAY) {
    const start = midnight.getTime();
    for (let t = start + Math.ceil((from - start) / step) * step; t <= to; t += step) ticks.push(t);
  } else {
    const days = Math.round(step / DAY);
    const d = new Date(midnight);
    if (d.getTime() < from) d.setDate(d.getDate() + 1);
    for (; d.getTime() <= to; d.setDate(d.getDate() + days)) ticks.push(d.getTime());
  }
  return { step, ticks };
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const pad2 = (n: number): string => String(n).padStart(2, "0");
const dateText = (d: Date): string => `${MONTHS[d.getMonth()]} ${d.getDate()}`;
const clockText = (d: Date, seconds: boolean): string =>
  `${pad2(d.getHours())}:${pad2(d.getMinutes())}${seconds ? `:${pad2(d.getSeconds())}` : ""}`;

/** A tick's label for its step: "10:30:15", "10:30", or the date ("Jan 15")
 *  for day steps and for a tick at local midnight. */
export function tickLabel(t: number, step: number): string {
  const d = new Date(t);
  if (step >= DAY) return dateText(d);
  if (d.getHours() === 0 && d.getMinutes() === 0 && d.getSeconds() === 0) return dateText(d);
  return clockText(d, step < MIN);
}

/** A moment in full, local time: "Jan 15 10:03" (with seconds when it has
 *  any). */
export function whenText(t: number): string {
  const d = new Date(t);
  return `${dateText(d)} ${clockText(d, d.getSeconds() !== 0)}`;
}

// ---- numbers --------------------------------------------------------------

/** A compact number: three significant digits, k / M / B / T above a
 *  thousand ("1.2k", "182", "0.25"). */
export function compactNumber(n: number): string {
  const a = Math.abs(n);
  const fmt = (x: number): string => String(Number(x.toPrecision(3)));
  if (a >= 1e12) return `${fmt(n / 1e12)}T`;
  if (a >= 1e9) return `${fmt(n / 1e9)}B`;
  if (a >= 1e6) return `${fmt(n / 1e6)}M`;
  if (a >= 1e3) return `${fmt(n / 1e3)}k`;
  return fmt(n);
}

/** A value with its unit: "182 ms", "71%". */
export function valueText(v: number, unit: string | undefined): string {
  if (!unit) return compactNumber(v);
  return /^[\p{L}]/u.test(unit) ? `${compactNumber(v)} ${unit}` : `${compactNumber(v)}${unit}`;
}

// ---- layout helpers -------------------------------------------------------

/** Indices of `xs` (ascending) grouped where each is less than `gap` px
 *  from the one before it. */
export function clusters(xs: readonly number[], gap: number): number[][] {
  const out: number[][] = [];
  xs.forEach((x, i) => {
    const last = out[out.length - 1];
    if (last && x - xs[last[last.length - 1]] < gap) last.push(i);
    else out.push([i]);
  });
  return out;
}

/**
 * Label rows for wanted rows `ys`, at least `gap` apart and within
 * [lo, hi]: each moves as little as it can. A label that cannot fit is
 * null (its line is still drawn, its value in the summary and tooltip).
 */
export function nudge(ys: readonly number[], gap: number, lo: number, hi: number): (number | null)[] {
  const fit = Math.max(0, Math.floor((hi - lo) / gap) + 1);
  const order = ys.map((y, i) => [y, i] as const).sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const kept = order.slice(0, fit);
  const pos = kept.map(([y]) => Math.min(Math.max(y, lo), hi));
  for (let k = 1; k < pos.length; k++) pos[k] = Math.max(pos[k], pos[k - 1] + gap);
  for (let k = pos.length - 1; k >= 0; k--) {
    const limit = k === pos.length - 1 ? hi : pos[k + 1] - gap;
    if (pos[k] > limit) pos[k] = limit;
  }
  const out: (number | null)[] = ys.map(() => null);
  kept.forEach(([, i], k) => (out[i] = pos[k]));
  return out;
}

const r1 = (n: number): number => Math.round(n * 10) / 10;

/**
 * A series as SVG path data. A gap (null) ends a run; a run of one point
 * has no line to draw and comes back as a dot. `step` holds each value
 * until the next point; `area` also gets a fill path down to `base`.
 */
export function seriesPath(
  points: readonly Point[],
  x: (t: number) => number,
  y: (v: number) => number,
  style: "line" | "step" | "area",
  base: number,
): { line: string; area: string; dots: [number, number][] } {
  const runs: [number, number][][] = [[]];
  for (const [t, v] of points) {
    if (v === null) {
      if (runs[runs.length - 1].length) runs.push([]);
      continue;
    }
    runs[runs.length - 1].push([r1(x(t)), r1(y(v))]);
  }
  let line = "";
  let area = "";
  const dots: [number, number][] = [];
  for (const run of runs) {
    if (run.length === 0) continue;
    if (run.length === 1) {
      dots.push(run[0]);
      continue;
    }
    let d = `M${run[0][0]},${run[0][1]}`;
    for (let i = 1; i < run.length; i++) d += style === "step" ? `H${run[i][0]}V${run[i][1]}` : `L${run[i][0]},${run[i][1]}`;
    line += d;
    if (style === "area") area += `${d}L${run[run.length - 1][0]},${r1(base)}L${run[0][0]},${r1(base)}Z`;
  }
  return { line, area, dots };
}

/** The index of the time in `ts` (ascending) nearest to `t`; -1 for none. */
export function nearestIndex(ts: readonly number[], t: number): number {
  if (ts.length === 0) return -1;
  let lo = 0;
  let hi = ts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (ts[mid] < t) lo = mid + 1;
    else hi = mid;
  }
  return lo > 0 && t - ts[lo - 1] <= ts[lo] - t ? lo - 1 : lo;
}

/** Every distinct point time of the series not hidden, ascending: the
 *  stops of the crosshair. */
export function stops(c: ReadChart, hidden: ReadonlySet<string>): number[] {
  const set = new Set<number>();
  for (const s of c.series) if (!hidden.has(s.id)) for (const p of s.points) set.add(p[0]);
  return [...set].sort((a, b) => a - b);
}

/** A series' value at time `t`: the point at or nearest to it (a gap reads
 *  as null); a step series holds its last value up to `t`. */
export function valueAt(s: ReadChart["series"][number], t: number): number | null {
  const ts = s.points.map((p) => p[0]);
  if (s.style === "step") {
    let i = -1;
    for (let k = 0; k < ts.length && ts[k] <= t; k++) i = k;
    return i < 0 ? null : s.points[i][1];
  }
  const i = nearestIndex(ts, t);
  return i < 0 ? null : s.points[i][1];
}

/** The last value of a series (its latest non-gap point). */
export function latest(s: ReadChart["series"][number]): number | null {
  for (let i = s.points.length - 1; i >= 0; i--) if (s.points[i][1] !== null) return s.points[i][1];
  return null;
}

/**
 * The chart in one sentence for a screen reader: which series in what
 * unit over what span, their latest values, the reference lines a series
 * crosses, and how many events.
 */
export function chartSummary(c: ReadChart, hidden: ReadonlySet<string>): string {
  const shown = c.series.filter((s) => !hidden.has(s.id));
  const domain = timeDomain(c);
  const parts: string[] = [];
  const unit = c.unit ? ` in ${c.unit}` : "";
  parts.push(shown.length ? `Chart of ${shown.map((s) => s.label).join(", ")}${unit}` : "Chart with no data");
  if (domain) parts[0] += `, ${whenText(domain[0])} to ${whenText(domain[1])}`;
  const last = shown.flatMap((s) => {
    const v = latest(s);
    return v === null ? [] : [`${s.label} ${valueText(v, c.unit)}`];
  });
  if (last.length) parts.push(`Latest: ${last.join(", ")}`);
  const crossed: string[] = [];
  for (const r of c.refs) {
    for (const s of shown) {
      const vs = valuesOf(s.points);
      if (vs.some((v) => v > r.value) && vs.some((v) => v < r.value)) crossed.push(`${s.label} crosses ${r.label} (${valueText(r.value, c.unit)})`);
    }
  }
  if (crossed.length) parts.push(crossed.join("; "));
  if (c.events.length) parts.push(`${c.events.length} event${c.events.length === 1 ? "" : "s"}`);
  return `${parts.join(". ")}.`;
}
