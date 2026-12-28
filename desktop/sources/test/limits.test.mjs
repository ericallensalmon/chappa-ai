// Rate-limit handling shared by the sources: reading a refusal, the hold
// that keeps every request back until the service's time, and the words
// the views show.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  BACKOFF_MAX_MS, BACKOFF_START_MS, HOLD_MAX_MS, clock, createHold, limitOf, limitText, splitIncluded,
} from "../lib/limits.mjs";

const NOW = Date.parse("2026-03-04T14:12:30Z");

test("the forgejo folder carries the same limits file", () => {
  const lib = readFileSync(new URL("../lib/limits.mjs", import.meta.url), "utf8");
  const forgejo = readFileSync(new URL("../forgejo/limits.mjs", import.meta.url), "utf8");
  assert.equal(forgejo, lib);
});

test("an answer printed with its status line and headers splits into the three", () => {
  const text = "HTTP/2.0 403 Forbidden\nX-Ratelimit-Remaining: 0\r\nRetry-After: 30\r\nSet-Cookie: a\r\nset-cookie: b\r\n\r\n{\"message\":\"x\"}";
  assert.deepEqual(splitIncluded(text), {
    status: 403,
    headers: { "x-ratelimit-remaining": "0", "retry-after": "30", "set-cookie": "a, b" },
    body: "{\"message\":\"x\"}",
  });
  assert.deepEqual(splitIncluded("HTTP/1.1 304 Not Modified\nEtag: W/\"1\"\r\n\r\n"), { status: 304, headers: { etag: "W/\"1\"" }, body: "" });
  assert.deepEqual(splitIncluded("HTTP/2.0 200 OK\n\r\n{}"), { status: 200, headers: {}, body: "{}" });
  // No status line: all of it is the body.
  assert.deepEqual(splitIncluded("{\"a\":1}"), { status: null, headers: {}, body: "{\"a\":1}" });
  assert.deepEqual(splitIncluded(undefined), { status: null, headers: {}, body: "" });
});

test("a primary limit holds until the reset time, a secondary one for retry-after", () => {
  const reset = Math.floor(NOW / 1000) + 2580;
  assert.deepEqual(limitOf({ status: 403, headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(reset) } }, NOW), { until: reset * 1000 });
  // GraphQL answers a primary limit with 200 and an error; gh fails the call.
  assert.deepEqual(limitOf({ status: 200, headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(reset) } }, NOW), { until: reset * 1000 });
  assert.deepEqual(limitOf({ status: 403, headers: { "retry-after": "60" } }, NOW), { until: NOW + 60_000 });
  assert.deepEqual(limitOf({ status: 429, headers: { "retry-after": "Wed, 04 Mar 2026 14:20:00 GMT" } }, NOW), { until: Date.parse("2026-03-04T14:20:00Z") });
  // retry-after wins over a reset, as GitHub documents.
  assert.deepEqual(limitOf({ status: 403, headers: { "retry-after": "5", "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(reset) } }, NOW), { until: NOW + 5000 });
});

test("a refusal without a time is still one, and other failures are not", () => {
  assert.deepEqual(limitOf({ status: 429 }, NOW), { until: null });
  assert.deepEqual(limitOf({ status: 403, message: "gh: You have exceeded a secondary rate limit. Please wait a few minutes before you try again. (HTTP 403)" }, NOW), { until: null });
  assert.deepEqual(limitOf({ status: null, message: "API rate limit exceeded for user ID 1." }, NOW), { until: null });
  assert.deepEqual(limitOf({ status: 403, message: "You have triggered an abuse detection mechanism." }, NOW), { until: null });
  assert.equal(limitOf({ status: 403, message: "Resource not accessible by integration (HTTP 403)" }, NOW), null);
  assert.equal(limitOf({ status: 404, headers: { "x-ratelimit-remaining": "12" } }, NOW), null);
  assert.equal(limitOf({ status: 502, headers: { "retry-after": "abc" } }, NOW), null);
  assert.equal(limitOf({ status: 500, headers: { "retry-after": "10" } }, NOW), null);
});

test("a successful answer is never a refusal, but one that used the last request names the reset", () => {
  const reset = Math.floor(NOW / 1000) + 60;
  assert.equal(limitOf({ ok: true, headers: { "x-ratelimit-remaining": "3", "x-ratelimit-reset": String(reset) } }, NOW), null);
  assert.equal(limitOf({ ok: true, headers: { "retry-after": "10" } }, NOW), null);
  assert.deepEqual(limitOf({ ok: true, headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(reset) } }, NOW), { until: reset * 1000, quiet: true });
  assert.equal(limitOf({ ok: true, headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(Math.floor(NOW / 1000) - 5) } }, NOW), null);
});

function clockAt(start) {
  let t = start;
  return { now: () => t, set: (v) => { t = v; }, add: (ms) => { t += ms; } };
}

test("the hold keeps every request back until the time, a second past it", async () => {
  const c = clockAt(NOW);
  const hold = createHold({ now: c.now });
  assert.equal(await hold.admit(), "open");
  assert.equal(hold.until(), 0);
  hold.note({ until: NOW + 60_000 });
  assert.equal(hold.until(), NOW + 61_000);
  assert.equal(hold.refusing(), true);
  assert.equal(await hold.admit(), null);
  c.set(NOW + 60_999);
  assert.equal(await hold.admit(), null);
  c.set(NOW + 61_000);
  assert.equal(await hold.admit(), "open");
  assert.equal(hold.refusing(), false);
  assert.equal(hold.until(), 0);
});

test("without a time the wait doubles from a minute up to its cap, and a passed request resets it", () => {
  const c = clockAt(NOW);
  const hold = createHold({ now: c.now });
  const waits = [];
  for (let i = 0; i < 8; i++) {
    hold.note({ until: null });
    waits.push(hold.until() - c.now() - 1000);
    c.set(hold.until());
  }
  assert.deepEqual(waits.slice(0, 5), [1, 2, 4, 8, 16].map((n) => n * BACKOFF_START_MS));
  assert.equal(waits[7], BACKOFF_MAX_MS);
  hold.passed();
  hold.note({ until: null });
  assert.equal(hold.until() - c.now() - 1000, BACKOFF_START_MS);
  // A time in the past is no time at all.
  const other = createHold({ now: c.now });
  other.note({ until: c.now() - 5000 });
  assert.equal(other.until() - c.now() - 1000, BACKOFF_START_MS);
});

test("no hold is longer than the cap, whatever the service names", () => {
  const hold = createHold({ now: () => NOW });
  hold.note({ until: NOW + 24 * 60 * 60_000 });
  assert.equal(hold.until(), NOW + HOLD_MAX_MS);
});

test("an exhausted limit holds quietly: no refusal is shown", async () => {
  const hold = createHold({ now: () => NOW });
  hold.note({ until: NOW + 30_000, quiet: true });
  assert.equal(await hold.admit(), null);
  assert.equal(hold.refusing(), false);
});

test("a manual refresh lets one request through; the others wait for its answer", async () => {
  const c = clockAt(NOW);
  const hold = createHold({ now: c.now });
  hold.note({ until: NOW + 600_000 });
  hold.tryOnce();
  const first = await hold.admit();
  assert.equal(first, "probe");
  let second = "pending";
  const waiting = hold.admit().then((t) => { second = t; });
  await new Promise((r) => setImmediate(r));
  assert.equal(second, "pending", "a request made meanwhile waits");
  // Refused again: the hold is renewed and the one that waited stays back.
  hold.note({ until: NOW + 900_000 });
  hold.done(first);
  await waiting;
  assert.equal(second, null);
  assert.equal(await hold.admit(), null, "the turn was used up");

  hold.tryOnce();
  const again = await hold.admit();
  assert.equal(again, "probe");
  const after = hold.admit();
  hold.cleared();
  hold.done(again);
  assert.equal(await after, "open", "it went through: so do the ones that waited");
  assert.equal(hold.refusing(), false);
});

test("a manual refresh outside a hold changes nothing", async () => {
  const hold = createHold({ now: () => NOW });
  hold.tryOnce();
  assert.equal(await hold.admit(), "open");
  hold.note({ until: NOW + 60_000 });
  assert.equal(await hold.admit(), null, "no turn was saved up from before the hold");
});

test("the views say when the results are from and when the source tries again, in plain words", () => {
  const asOf = new Date(2026, 2, 4, 14, 12, 40).getTime();
  const until = new Date(2026, 2, 4, 14, 55, 1).getTime();
  assert.equal(clock(asOf), "14:12");
  assert.equal(clock(new Date(2026, 2, 4, 9, 5).getTime()), "09:05");
  assert.equal(limitText("GitHub", asOf, until), "GitHub is limiting requests for this account; showing results from 14:12, trying again at 14:55.");
  assert.equal(limitText("GitHub", new Date(asOf).toISOString(), until), "GitHub is limiting requests for this account; showing results from 14:12, trying again at 14:55.");
  assert.equal(limitText("forge.example.test", null, until), "forge.example.test is limiting requests for this account; nothing to show yet, trying again at 14:55.");
});
