// Rate limits of a hosted API, for a source that polls one. Dependency-free.
//
// A service that refuses requests for being asked too often says when it
// will take them again: the primary limit by `x-ratelimit-remaining: 0` and
// the reset time (`x-ratelimit-reset`, epoch seconds), a secondary or burst
// limit by `retry-after` (seconds or an HTTP date), or only by its status
// (429) and message. Asking again before then only adds to the limit, which
// every other tool on the same account shares, so a source holds every
// request until that time (or an increasing backoff when none is given) and
// says plainly when it will try again.
//
// The same file is lib/limits.mjs and forgejo/limits.mjs (that folder is
// self-contained); a test keeps the two copies the same.

/** The first wait when the service names no time; doubled each time. */
export const BACKOFF_START_MS = 60_000;
/** The longest wait without a time from the service. */
export const BACKOFF_MAX_MS = 30 * 60_000;
/** The longest wait at all, whatever the service says. */
export const HOLD_MAX_MS = 2 * 60 * 60_000;

const LIMIT_TEXT = /rate limit|secondary rate|abuse detection|too many requests/i;

/**
 * Split an answer printed with its status line and headers in front (as
 * `gh api --include` does) into `{ status, headers, body }`; headers have
 * lowercase names. Text without a status line is all body.
 */
export function splitIncluded(text) {
  const s = String(text ?? "");
  const first = /^HTTP\/[0-9.]+ (\d{3})[^\n]*\n/.exec(s);
  if (!first) return { status: null, headers: {}, body: s };
  const headers = {};
  let at = first[0].length;
  while (at < s.length) {
    const nl = s.indexOf("\n", at);
    const line = s.slice(at, nl < 0 ? s.length : nl).replace(/\r$/, "");
    at = nl < 0 ? s.length : nl + 1;
    if (line === "") break;
    const colon = line.indexOf(":");
    if (colon > 0) {
      const name = line.slice(0, colon).trim().toLowerCase();
      const value = line.slice(colon + 1).trim();
      headers[name] = name in headers ? `${headers[name]}, ${value}` : value;
    }
  }
  return { status: Number(first[1]), headers, body: s.slice(at) };
}

const header = (headers, name) => {
  const v = headers?.[name];
  return Array.isArray(v) ? v[0] : v;
};

/** `retry-after` as an epoch ms, or null. */
function retryAfterAt(value, now) {
  if (value === undefined || value === null) return null;
  const text = String(value).trim();
  if (/^\d{1,9}$/.test(text)) return now + 1000 * Number(text);
  const at = Date.parse(text);
  return Number.isFinite(at) ? at : null;
}

/**
 * Whether an answer is a rate-limit refusal, and until when: `null` when it
 * is not one, else `{ until }` (epoch ms; `null` when the service named no
 * time). `ok` is whether the call succeeded: a successful answer is never a
 * refusal, but one that used up the primary limit (`remaining: 0`) still
 * gives the time the next request may go, as `{ until, quiet: true }`.
 */
export function limitOf({ ok = false, status = null, headers = {}, message = "" }, now = Date.now()) {
  const remaining = header(headers, "x-ratelimit-remaining");
  const resetText = String(header(headers, "x-ratelimit-reset") ?? "").trim();
  const reset = /^\d{1,12}$/.test(resetText) ? 1000 * Number(resetText) : null;
  const exhausted = remaining !== undefined && String(remaining).trim() === "0";
  if (ok) return exhausted && reset !== null && reset > now ? { until: reset, quiet: true } : null;
  const retry = retryAfterAt(header(headers, "retry-after"), now);
  const refused = status === 429 || exhausted || retry !== null && (status === 403 || status === 503) || LIMIT_TEXT.test(String(message));
  if (!refused) return null;
  if (retry !== null) return { until: retry };
  if (exhausted && reset !== null) return { until: reset };
  return { until: null };
}

/**
 * The hold one source keeps for one service: while it stands, no request
 * goes, except the one a manual refresh lets through (`tryOnce`). Requests
 * made while that one runs wait for its answer: they go if it went
 * through, and are held if it was refused.
 */
export function createHold({ now = () => Date.now() } = {}) {
  let until = 0;       // epoch ms the next request may go
  let refused = false; // the service refused (rather than an answer saying "this was the last one")
  let backoff = 0;     // the last wait without a time from the service
  let probe = false;   // a manual refresh's one request may go
  let probing = null;  // { done, resolve } while that request runs
  return {
    /**
     * Whether a request may go: `"open"` (no hold), `"probe"` (the one
     * request a manual refresh lets through; on success call `cleared`) or
     * null (held). Call `done` with the turn once the request is answered.
     */
    async admit() {
      for (;;) {
        if (now() >= until) return "open";
        if (probe) {
          probe = false;
          let resolve;
          probing = { done: new Promise((ok) => { resolve = ok; }), resolve: () => resolve() };
          return "probe";
        }
        if (!probing) return null;
        await probing.done;
      }
    },
    /** The request of `turn` was answered (or failed). */
    done(turn) {
      if (turn !== "probe" || !probing) return;
      const p = probing;
      probing = null;
      p.resolve();
    },
    /** Let one request through the hold (a manual refresh). */
    tryOnce() { if (now() < until) probe = true; },
    /** A refusal (or an exhausted limit, `quiet`) seen: hold until its time. */
    note(limit) {
      const t = now();
      let at = limit.until;
      if (at === null || !(at > t)) {
        backoff = backoff ? Math.min(2 * backoff, BACKOFF_MAX_MS) : BACKOFF_START_MS;
        at = t + backoff;
      }
      // A second past the reset: the service's clock and this one differ.
      at = Math.min(at + 1000, t + HOLD_MAX_MS);
      if (at > until) until = at;
      if (!limit.quiet) refused = true;
      probe = false;
    },
    /** A request went through: the service takes them again. */
    passed() {
      if (now() >= until) { refused = false; backoff = 0; }
    },
    /** A manual refresh's request went through: the hold is over. */
    cleared() { until = 0; refused = false; backoff = 0; probe = false; },
    /** Epoch ms the next request may go (0: now). */
    until: () => (now() < until ? until : 0),
    /** Whether a refusal holds requests back now. */
    refusing: () => refused && now() < until,
  };
}

/** `14:05`, in this computer's time. */
export function clock(ms) {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/**
 * What a view says while `who` (e.g. "GitHub") holds requests back: when the
 * results it shows are from (`asOf`, epoch ms or ISO, or null when there are
 * none) and when it tries again. Never the service's own words, which may
 * carry an account id.
 */
export function limitText(who, asOf, until) {
  const at = typeof asOf === "string" ? Date.parse(asOf) : asOf;
  const shown = Number.isFinite(at) ? `showing results from ${clock(at)}` : "nothing to show yet";
  return `${who} is limiting requests for this account; ${shown}, trying again at ${clock(until)}.`;
}
