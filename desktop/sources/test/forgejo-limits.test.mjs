// The Forgejo source when the server limits requests (429 with
// retry-after), and its conditional requests, against the stub server.
// Nothing here reaches the network beyond loopback.
import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { clock } from "../forgejo/limits.mjs";
import { ACCESS_TOKEN, startStub } from "./forgejo-stub/server.mjs";

const script = realpathSync(fileURLToPath(new URL("../forgejo/index.mjs", import.meta.url)));
const TOKEN = "ab".repeat(32);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function freePort() {
  return new Promise((ok) => {
    const s = createServer();
    s.listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => ok(port)); });
  });
}

/** The source against a stub whose answers `limited.on` turns into 429s. */
async function withLimitedStub({ env = {}, retryAfter = "120", etags = false } = {}, fn) {
  const limited = { on: false, retryAfter };
  const stub = await startStub({
    etags,
    answer: (url, req, res) => {
      if (!limited.on) return false;
      res.writeHead(429, { "content-type": "application/json", ...(limited.retryAfter === null ? {} : { "retry-after": limited.retryAfter }) });
      res.end(JSON.stringify({ message: "rate limit for user 1234567" }));
      return true;
    },
  });
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "forgejo-limit-")));
  const file = join(dir, "forgejo.json");
  writeFileSync(file, JSON.stringify({ url: stub.url, token: ACCESS_TOKEN }));
  chmodSync(file, 0o600);
  const addr = `127.0.0.1:${await freePort()}`;
  const child = spawn(process.execPath, [script], {
    env: { ...process.env, CHAPPA_SOURCE_ADDR: addr, CHAPPA_SOURCE_TOKEN: TOKEN, CHAPPA_FORGEJO_CONFIG: file, CHAPPA_FORGEJO_REFRESH_SECONDS: "1", ...env },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let log = "";
  try {
    await new Promise((ok, no) => {
      child.stderr.on("data", (c) => { log += c; if (log.includes("listening")) ok(); });
      child.once("exit", (code) => no(new Error(`source exited ${code}: ${log}`)));
    });
    const call = async (path, { method = "GET", body } = {}) => {
      const res = await fetch(`http://${addr}${path}`, { method, headers: { authorization: `Bearer ${TOKEN}` }, body: body === undefined ? undefined : JSON.stringify(body) });
      return { status: res.status, body: await res.json() };
    };
    // The interval is a second, and so is the least time between two refreshes.
    const refresh = async () => { await sleep(1100); return call("/api/actions", { method: "POST", body: { id: "refresh" } }); };
    return await fn({ call, refresh, stub, limited, host: new URL(stub.url).host });
  } finally {
    child.kill();
    stub.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

async function settled(call, path, ok = () => true) {
  let r;
  for (let i = 0; i < 80; i++) {
    r = await call(path);
    if (!r.body.freshness.refreshing && ok(r.body)) return r;
    await sleep(50);
  }
  return r;
}

const limitErrors = (body) => (body.freshness.errors ?? []).filter((e) => /limiting requests/.test(e.message));

test("forgejo: a 429 with retry-after keeps the results, names the times, and holds every request; a refresh tries once", () =>
  withLimitedStub({}, async ({ call, refresh, stub, limited, host }) => {
    const first = await call("/api/work");
    assert.ok(first.body.items.length > 0);
    await settled(call, "/api/prs");
    limited.on = true;
    const t0 = Date.now();
    const before = stub.requests.length;
    await refresh();
    const work = await settled(call, "/api/work", (b) => limitErrors(b).length > 0);
    const t1 = Date.now();
    assert.equal(stub.requests.length, before + 1, "one request: who the token belongs to, refused");
    assert.equal(work.body.items.length, first.body.items.length, "the previous results stay");
    const next = Date.parse(work.body.freshness.nextUtc);
    assert.ok(next >= t0 + 120_000 && next <= t1 + 121_000, work.body.freshness.nextUtc);
    assert.equal(work.body.freshness.errors.length, 1);
    assert.equal(work.body.freshness.errors[0].message,
      `${host} is limiting requests for this account; showing results from ${clock(Date.parse(first.body.freshness.asOf))}, trying again at ${clock(next)}.`);
    const prs = await call("/api/prs");
    assert.equal(limitErrors(prs.body).length, 1);
    const notices = (await call("/api/notices")).body.notices;
    const notice = notices.find((n) => n.id === "rate-limit");
    assert.equal(notice?.level, "warn");
    assert.equal(notice.title, `${host} is limiting requests for this account`);
    for (const body of [work.body, prs.body, notices]) assert.equal(JSON.stringify(body).includes("1234567"), false);

    // Polled again and again, past the interval: nothing reaches the server.
    const held = stub.requests.length;
    await sleep(1100);
    for (let i = 0; i < 5; i++) { await call("/api/work"); await call("/api/prs"); }
    await sleep(200);
    assert.equal(stub.requests.length, held);
    // A manual refresh tries once more, and only once.
    await refresh();
    await settled(call, "/api/work");
    assert.equal(stub.requests.length, held + 1);

    // The server takes requests again: the next refresh goes through in full.
    limited.on = false;
    await refresh();
    const back = await settled(call, "/api/work", (b) => limitErrors(b).length === 0);
    assert.deepEqual(limitErrors(back.body), []);
    assert.ok(stub.requests.length > held + 2);
    assert.equal((await call("/api/notices")).body.notices.some((n) => n.id === "rate-limit"), false);
  }));

test("forgejo: a 429 without retry-after backs off a minute, and the source fetches again by itself at the time", () =>
  withLimitedStub({ retryAfter: "2" }, async ({ call, refresh, stub, limited }) => {
    await settled(call, "/api/work");
    limited.on = true;
    await refresh();
    await settled(call, "/api/work", (b) => limitErrors(b).length > 0);
    limited.on = false;
    const held = stub.requests.length;
    await sleep(3500);
    // Nobody polled: the retry came from the source.
    assert.ok(stub.requests.length > held, "fetched again once the hold was over");
    const r = await settled(call, "/api/work", (b) => limitErrors(b).length === 0);
    assert.deepEqual(limitErrors(r.body), []);

    limited.retryAfter = null;
    limited.on = true;
    const t0 = Date.now();
    await refresh();
    const b = await settled(call, "/api/work", (x) => limitErrors(x).length > 0);
    const wait = Date.parse(b.body.freshness.nextUtc) - t0;
    // A minute and a second, after the refresh's own second of waiting.
    assert.ok(wait >= 61_000 && wait <= 63_500, String(wait));
  }));

test("forgejo: an unchanged list is asked for with its ETag and the 304 is the last answer again", () =>
  withLimitedStub({ etags: true }, async ({ call, stub }) => {
    const first = await settled(call, "/api/work");
    const before = stub.requests.length;
    assert.ok(stub.requests.every((r) => r.ifNoneMatch === undefined), "nothing known yet: nothing conditional");
    await sleep(1100);
    await call("/api/work"); // past the interval: a fetch starts
    const second = await settled(call, "/api/work");
    const again = stub.requests.slice(before);
    assert.ok(again.length > 0);
    assert.ok(again.every((r) => typeof r.ifNoneMatch === "string" && r.ifNoneMatch.length > 0), JSON.stringify(again));
    assert.deepEqual(second.body.items, first.body.items);
    assert.equal(second.body.freshness.errors, undefined);
  }));
