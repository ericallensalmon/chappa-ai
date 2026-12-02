// A metric as data: the lenient reader and the plain arithmetic its drawing
// needs (value formats, the change against a baseline with its noise rule,
// target checks, the tone, the spoken text, sparkline points). Nothing
// here touches the DOM; `table_view` draws what these functions compute.

import { compactNumber, valueText } from "./chart";
import { oneLine } from "./prs_model";
import type { Metric, SectionTone } from "./types";

/** At most this many trend values are drawn (the latest). */
export const TREND_MAX = 60;
export const UNIT_MAX = 12;

const FORMATS: ReadonlySet<string> = new Set(["number", "percent", "duration-ms", "bytes"]);
const TREND_WORDS: ReadonlySet<string> = new Set(["up", "down", "flat"]);

const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/**
 * A metric read leniently: a finite `value` is required; every other field
 * is kept only when it is what it should be (finite numbers, a known word,
 * a noise that is not negative, a unit of at most 12 characters), and a
 * numeric trend keeps its finite values, the latest {@link TREND_MAX}, when
 * at least two are left.
 */
export function readMetric(v: unknown): Metric | null {
  const m = obj(v);
  const value = num(m?.value);
  if (!m || value === null) return null;
  const out: Metric = { value };
  const unit = typeof m.unit === "string" ? oneLine(m.unit) : "";
  if (unit !== "") out.unit = unit.length > UNIT_MAX ? unit.slice(0, UNIT_MAX) : unit;
  const baseline = num(m.baseline);
  if (baseline !== null) out.baseline = baseline;
  const target = num(m.target);
  if (target !== null) out.target = target;
  if (m.better === "lower" || m.better === "higher") out.better = m.better;
  const noise = num(m.noise);
  const pct = num(obj(m.noise)?.pct);
  if (noise !== null && noise >= 0) out.noise = noise;
  else if (pct !== null && pct >= 0) out.noise = { pct };
  if (Array.isArray(m.trend)) {
    const values = m.trend.map(num).filter((n): n is number => n !== null).slice(-TREND_MAX);
    if (values.length >= 2) out.trend = values;
  } else if (typeof m.trend === "string" && TREND_WORDS.has(m.trend)) {
    out.trend = m.trend as "up" | "down" | "flat";
  }
  if (typeof m.format === "string" && FORMATS.has(m.format)) out.format = m.format as Metric["format"];
  return out;
}

// ---- formatting -------------------------------------------------------------

/** Three significant digits, trailing zeros dropped: 182, 1.4, 0.25. */
const sig = (n: number): string => String(Number(n.toPrecision(3)));

/** A duration in milliseconds: "182 ms", "1.4 s", "2.5 min", "1.2 h". */
export function durationText(ms: number): string {
  const a = Math.abs(ms);
  if (a < 1000) return `${sig(ms)} ms`;
  if (a < 60_000) return `${sig(ms / 1000)} s`;
  if (a < 3_600_000) return `${sig(ms / 60_000)} min`;
  return `${sig(ms / 3_600_000)} h`;
}

/** A size in bytes, in powers of 1000: "512 B", "12.3 MB". */
export function bytesText(n: number): string {
  const units = ["B", "kB", "MB", "GB", "TB", "PB"];
  let v = n;
  let i = 0;
  while (Math.abs(v) >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  return `${sig(v)} ${units[i]}`;
}

/** A percentage given as one: 99.95 → "99.95%". */
export function percentText(n: number): string {
  return `${Number(n.toFixed(2))}%`;
}

/** A metric's number in its format (and unit, for plain numbers). */
export function formatValue(n: number, m: Pick<Metric, "format" | "unit">): string {
  switch (m.format) {
    case "duration-ms":
      return durationText(n);
    case "bytes":
      return bytesText(n);
    case "percent":
      return percentText(n);
    default:
      return valueText(n, m.unit);
  }
}

/** The size of a change in the metric's format; a change of a percentage
 *  is in percentage points ("0.05 pt"). */
function changeText(abs: number, m: Metric): string {
  if (m.format === "percent") return `${Number(abs.toFixed(2))} pt`;
  if (m.format === undefined || m.format === "number") return valueText(abs, m.unit);
  return formatValue(abs, m);
}

/** A relative change, as a number of percent without the sign: 7, 0.5. */
function pctText(pct: number): string {
  const a = Math.abs(pct);
  return a < 1 ? String(Number(a.toFixed(1))) : compactNumber(Math.round(a));
}

// ---- the judgement ----------------------------------------------------------

/** How a metric stands against its baseline. `verdict` is null without a
 *  `better` direction (the change is neither good nor bad). */
export interface Delta {
  /** value - baseline. */
  diff: number;
  /** The change as a percent of the baseline; null at a zero baseline. */
  pct: number | null;
  /** "same": within the noise (or no change at all). */
  dir: "up" | "down" | "same";
  verdict: "worse" | "better" | "same" | null;
}

/** The noise threshold of a metric, absolute; 0 without one. */
export function noiseOf(m: Metric): number {
  if (typeof m.noise === "number") return m.noise;
  if (m.noise && m.baseline !== undefined) return (m.noise.pct / 100) * Math.abs(m.baseline);
  return 0;
}

/** The change against the baseline; null without one. */
export function deltaOf(m: Metric): Delta | null {
  if (m.baseline === undefined) return null;
  const diff = m.value - m.baseline;
  const pct = m.baseline === 0 ? null : (diff / Math.abs(m.baseline)) * 100;
  const dir = diff === 0 || Math.abs(diff) <= noiseOf(m) ? "same" : diff > 0 ? "up" : "down";
  let verdict: Delta["verdict"] = null;
  if (dir === "same") verdict = "same";
  else if (m.better) verdict = (dir === "up") === (m.better === "higher") ? "better" : "worse";
  return { diff, pct, dir, verdict };
}

/** Whether the value meets its target (`better` says which side does);
 *  null without a target or without a direction. */
export function meetsTarget(m: Metric): boolean | null {
  if (m.target === undefined || !m.better) return null;
  return m.better === "lower" ? m.value <= m.target : m.value >= m.target;
}

/**
 * The tone the numbers give: against a baseline, worse → bad, better → ok,
 * within the noise → muted, no direction → none; with only a target, meets
 * → ok, misses → bad. A source's own tone overrides this (the caller's).
 */
export function metricTone(m: Metric): SectionTone | null {
  const d = deltaOf(m);
  if (d) return d.verdict === "worse" ? "bad" : d.verdict === "better" ? "ok" : d.verdict === "same" ? "muted" : null;
  const meets = meetsTarget(m);
  return meets === null ? null : meets ? "ok" : "bad";
}

/** What a metric draws, as text. */
export interface MetricParts {
  value: string;
  /** "+12 ms (+7%)"; "≈ +1 ms (+1%)" within the noise. */
  change: string | null;
  /** "↑" / "↓" for a change, "≈" within the noise. */
  mark: string | null;
  /** "target 200 ms", when there is a target and no baseline. */
  target: string | null;
  tone: SectionTone | null;
  /** A direction word's glyph: ↗ ↘ →. */
  trendGlyph: string | null;
}

const TREND_GLYPH = { up: "↗", down: "↘", flat: "→" } as const;

export function metricParts(m: Metric): MetricParts {
  const d = deltaOf(m);
  let change: string | null = null;
  let mark: string | null = null;
  if (d) {
    const sign = d.diff > 0 ? "+" : d.diff < 0 ? "−" : "±";
    const pct = d.pct === null ? "" : ` (${sign}${pctText(d.pct)}%)`;
    change = `${sign}${changeText(Math.abs(d.diff), m)}${pct}`;
    mark = d.dir === "same" ? "≈" : d.dir === "up" ? "↑" : "↓";
  }
  return {
    value: formatValue(m.value, m),
    change,
    mark,
    target: !d && m.target !== undefined ? `target ${formatValue(m.target, m)}` : null,
    tone: metricTone(m),
    trendGlyph: typeof m.trend === "string" ? TREND_GLYPH[m.trend] : null,
  };
}

/**
 * The metric as one sentence, for `aria-label` and the tooltip:
 * "p99 182 ms, up 12 ms (7%) from baseline 170 ms, worse".
 */
export function metricText(name: string, m: Metric): string {
  const parts = [`${name ? `${name} ` : ""}${formatValue(m.value, m)}`];
  const d = deltaOf(m);
  if (d) {
    const base = `baseline ${formatValue(m.baseline!, m)}`;
    if (d.dir === "same") {
      parts.push(d.diff === 0 ? `same as ${base}` : `within noise of ${base}`);
    } else {
      const pct = d.pct === null ? "" : ` (${pctText(d.pct)}%)`;
      parts.push(`${d.dir} ${changeText(Math.abs(d.diff), m)}${pct} from ${base}`);
      if (d.verdict) parts.push(d.verdict);
    }
  }
  if (m.target !== undefined) {
    const meets = meetsTarget(m);
    parts.push(`target ${formatValue(m.target, m)}${meets === null ? "" : meets ? ", meets it" : ", misses it"}`);
  }
  if (typeof m.trend === "string") parts.push(m.trend === "flat" ? "trend flat" : `trending ${m.trend}`);
  else if (m.trend) parts.push(`trend over ${m.trend.length} values`);
  return parts.join(", ");
}

/** A sparkline's points in a `w` × `h` box (a flat series sits in the
 *  middle); `pad` keeps the stroke and the last-point mark inside. */
export function sparkPoints(values: readonly number[], w: number, h: number, pad = 2): [number, number][] {
  if (values.length < 2) return [];
  const lo = Math.min(...values);
  const hi = Math.max(...values);
  const step = (w - 2 * pad) / (values.length - 1);
  const y = (v: number): number => (hi === lo ? h / 2 : pad + ((hi - v) / (hi - lo)) * (h - 2 * pad));
  return values.map((v, i) => [Math.round((pad + i * step) * 10) / 10, Math.round(y(v) * 10) / 10]);
}
