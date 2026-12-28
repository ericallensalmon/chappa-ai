// The GitHub source under GitHub's rate limits, over real HTTP, with gh
// replaced by the stub (test/github-stub/gh.mjs) answering like GitHub's
// primary and secondary limits. Nothing here reaches the network beyond
// loopback.
import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { clock } from "../lib/limits.mjs";

const script = fileURLToPath(new URL("../github/index.mjs", import.meta.url));
const stub = fileURLToPath(new URL("./github-stub/gh.mjs", import.meta.url));
const TOKEN = "ab".repeat(32);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const LIMITED = /^GitHub is limiting requests for this account; (showing results from \d\d:\d\d|nothing to show yet), trying again at \d\d:\d\d\.$/;

function freePort() {
  return new Promise((ok, no) => {
    const s = createServer();
    s.once("error", no);
    s.listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => ok(port)); });
  });
}

/** The source with gh stubbed, a call log and a limit file the test sets. */
async function withLimitedSource(env, fn) {
  const dir = mkdtempSync(join(tmpdir(), "gh-limit-"));
  const logFile = join(dir, "calls.log");
  const limitFile = join(dir, "limit.json");
  writeFileSync(limitFile, "{}");
  const addr = `127.0.0.1:${await freePort()}`;
  const child = spawn(process.execPath, [script], {
    env: {
      ...process.env, CHAPPA_SOURCE_ADDR: addr, CHAPPA_SOURCE_TOKEN: TOKEN, GH_BIN: stub,
      GH_STUB_LOG: logFile, GH_STUB_LIMIT: limitFile, ...env,
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let log = "";
  try {
    await new Promise((ok, no) => {
      child.stderr.on("data", (c) => { log += c; if (log.includes("listening")) ok(); });
      child.once("exit", (code) => no(new Error(`source exited ${code}: ${log}`)));
    });
    const call = async (path, { method = "GET", body } = {}) => {
      const res = await fetch(`http://${addr}${path}`, {
        method,
        headers: { authorization: `Bearer ${TOKEN}`, ...(body ? { "content-type": "application/json" } : {}) },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      return { status: res.status, body: await res.json() };
    };
    const calls = () => (existsSync(logFile) ? readFileSync(logFile, "utf8").trim().split("\n").filter(Boolean) : []);
    const limit = (value) => writeFileSync(limitFile, JSON.stringify(value));
    const refresh = (view = "prs") => call("/api/actions", { method: "POST", body: { id: "refresh", target: { view } } });
    return await fn({ call, calls, limit, refresh });
  } finally {
    child.kill();
    await sleep(50);
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Poll `path` until `ok(body)`, at most ~4 s. */
async function until(call, path, ok) {
  let r;
  for (let i = 0; i < 80; i++) {
    r = await call(path);
    if (ok(r.body)) return r;
    await sleep(50);
  }
  return r;
}

const limitErrors = (body) => (body.freshness.errors ?? []).filter((e) => /limiting requests/.test(e.message));

test("a primary limit: the views keep their results, name the times, and GitHub is asked nothing until the reset", () =>
  withLimitedSource({ CHAPPA_GITHUB_REFRESH_SECONDS: "0" }, async ({ call, calls, limit, refresh }) => {
    const first = await call("/api/prs");
    assert.equal(first.body.items.length, 10);
    const reset = Math.floor(Date.now() / 1000) + 40 * 60;
    limit({ kind: "primary", reset });
    await refresh();
    const prs = await until(call, "/api/prs", (b) => limitErrors(b).length > 0 && !b.freshness.refreshing);
    // Refused at the first call of the fetch (who is logged in): nothing after it went.
    assert.deepEqual(calls().filter((c) => c.startsWith("limited")), ["limited viewer"]);
    assert.equal(prs.body.items.length, 10, "the previous results stay");
    assert.equal(prs.body.freshness.asOf, first.body.freshness.asOf);
    const [err] = prs.body.freshness.errors;
    assert.equal(prs.body.freshness.errors.length, 1);
    assert.match(err.message, LIMITED);
    const retryAt = reset * 1000 + 1000;
    assert.equal(err.message, `GitHub is limiting requests for this account; showing results from ${clock(Date.parse(first.body.freshness.asOf))}, trying again at ${clock(retryAt)}.`);
    assert.equal(prs.body.freshness.nextUtc, new Date(retryAt).toISOString());
    const work = await call("/api/work");
    assert.equal(work.body.freshness.errors[0].message, err.message);
    const notices = (await call("/api/notices")).body.notices;
    assert.equal(notices.length, 1);
    assert.equal(notices[0].id, "rate-limit");
    assert.equal(notices[0].level, "warn");
    assert.equal(notices[0].title, "GitHub is limiting requests for this account");
    assert.match(notices[0].detail, new RegExp(`trying again at ${clock(retryAt)}`));
    // GitHub's own words name the account: never shown.
    for (const body of [prs.body, work.body, notices]) assert.equal(JSON.stringify(body).includes("1234567"), false);

    // Polled again and again (the interval is 0): no request in between.
    const before = calls().length;
    for (let i = 0; i < 5; i++) {
      await call("/api/prs");
      await call("/api/work");
    }
    await sleep(200);
    assert.equal(calls().length, before);

    // A manual refresh still tries once: one call, refused again.
    await refresh();
    await until(call, "/api/prs", (b) => !b.freshness.refreshing);
    await sleep(100);
    assert.deepEqual(calls().slice(before), ["viewer", "limited viewer"]);
  }));

test("after the reset the source fetches again by itself, and the limit message goes", () =>
  withLimitedSource({ CHAPPA_GITHUB_REFRESH_SECONDS: "1" }, async ({ call, calls, limit }) => {
    await call("/api/prs");
    const reset = Math.floor(Date.now() / 1000) + 3;
    limit({ kind: "primary", reset });
    await sleep(1100);
    await call("/api/prs"); // the interval is over: this poll's fetch is refused
    await until(call, "/api/prs", (b) => limitErrors(b).length > 0 && !b.freshness.refreshing);
    limit({});
    const refusedAt = calls().length;
    // Past the interval but before the reset: polls ask nothing.
    await sleep(1100);
    await call("/api/prs");
    assert.equal(calls().length, refusedAt);
    await sleep(Math.max(0, reset * 1000 + 1000 - Date.now()) + 500);
    // Nobody polled: the source fetched by itself once the hold was over.
    assert.ok(calls().slice(refusedAt).includes("viewer"), calls().join("\n"));
    const r = await until(call, "/api/prs", (b) => limitErrors(b).length === 0);
    assert.equal(r.body.freshness.errors, undefined);
    assert.deepEqual((await call("/api/notices")).body.notices, []);
  }));

test("a secondary limit with retry-after waits that long", () =>
  withLimitedSource({ CHAPPA_GITHUB_REFRESH_SECONDS: "0" }, async ({ call, calls, limit, refresh }) => {
    await call("/api/prs");
    limit({ kind: "secondary", retryAfter: 600 });
    const t0 = Date.now();
    await refresh();
    const r = await until(call, "/api/prs", (b) => limitErrors(b).length > 0 && !b.freshness.refreshing);
    const t1 = Date.now();
    const next = Date.parse(r.body.freshness.nextUtc);
    assert.ok(next >= t0 + 600_000 && next <= t1 + 601_000, r.body.freshness.nextUtc);
    assert.match(r.body.freshness.errors[0].message, new RegExp(`trying again at ${clock(next)}\\.$`));
    const before = calls().length;
    await call("/api/prs");
    await call("/api/env");
    await sleep(200);
    assert.equal(calls().length, before, "the Environment view waits too");
  }));

test("a secondary limit without a time backs off a minute, then longer", () =>
  withLimitedSource({ CHAPPA_GITHUB_REFRESH_SECONDS: "0" }, async ({ call, limit, refresh }) => {
    await call("/api/prs");
    limit({ kind: "secondary" });
    let t0 = Date.now();
    await refresh();
    let r = await until(call, "/api/prs", (b) => limitErrors(b).length > 0 && !b.freshness.refreshing);
    const first = Date.parse(r.body.freshness.nextUtc) - t0;
    assert.ok(first >= 60_000 && first <= 62_000, String(first));
    t0 = Date.now();
    await refresh();
    r = await until(call, "/api/prs", (b) => Date.parse(b.freshness.nextUtc) - t0 > 100_000 && !b.freshness.refreshing);
    const second = Date.parse(r.body.freshness.nextUtc) - t0;
    assert.ok(second >= 120_000 && second <= 122_000, String(second));
  }));

test("a limit before anything was fetched says there is nothing to show yet", async () => {
  const dir = mkdtempSync(join(tmpdir(), "gh-limit-first-"));
  const limitFile = join(dir, "limit.json");
  writeFileSync(limitFile, JSON.stringify({ kind: "primary", reset: Math.floor(Date.now() / 1000) + 600 }));
  try {
    await withLimitedSource({ GH_STUB_LIMIT: limitFile }, async ({ call }) => {
      const r = await call("/api/prs");
      assert.deepEqual(r.body.items, []);
      assert.match(r.body.freshness.errors[0].message, /; nothing to show yet, trying again at \d\d:\d\d\.$/);
    });
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test("Environment: unchanged runs are asked for with their ETag, and a limit keeps the rows shown", () =>
  withLimitedSource({ CHAPPA_GITHUB_CI_REFRESH_SECONDS: "1" }, async ({ call, calls, limit, refresh }) => {
    const first = await call("/api/env");
    assert.ok(first.body.components.length > 0);
    // The next fetch asks conditionally: GitHub answers 304 for what did not change.
    await sleep(1100);
    await call("/api/env");
    const second = await until(call, "/api/env", (b) => !b.freshness.refreshing);
    const notModified = calls().filter((c) => c.startsWith("rest-304"));
    assert.ok(notModified.length >= 3, calls().join("\n"));
    assert.ok(notModified.every((c) => !c.includes("/jobs")), "a finished attempt's jobs are not asked again");
    assert.deepEqual(second.body.components.map((c) => c.label), first.body.components.map((c) => c.label));

    limit({ kind: "primary", reset: Math.floor(Date.now() / 1000) + 900 });
    await sleep(100);
    await refresh("environment");
    const held = await until(call, "/api/env", (b) => limitErrors(b).length > 0 && !b.freshness.refreshing);
    assert.deepEqual(held.body.components.map((c) => c.label), first.body.components.map((c) => c.label), "the rows stay");
    assert.equal(limitErrors(held.body).length, 1);
    assert.equal(held.body.freshness.errors.length, 1, "one line for every refused call");
  }));
