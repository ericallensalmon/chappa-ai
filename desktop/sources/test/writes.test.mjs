// Forge writes from the shipped sources: only the person, only confirmed,
// only through the app's link to a broker service (a stand-in here), held
// while the forge limits requests, never a merge or an approval. Nothing
// here reaches beyond loopback.
import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createHold } from "../lib/limits.mjs";
import {
  WRITE_OPS, forgejoCalls, githubCalls, parseWrite, serveWrite, waitForHold, writeEndpoints, writeOpOf,
} from "../lib/writes.mjs";

const SECRET = "ef".repeat(32);
const TOKEN = "ab".repeat(32);
const HUMAN = { "x-chappa-actor": "human:me" };
const SHA = "1".repeat(40);

/**
 * A stand-in for the app's link: it answers only the launch's secret and
 * records every call; `answer(req)` gives `{ status, body, headers }`.
 */
async function startLink(answer = () => ({ status: 201, body: { number: 9 } })) {
  const seen = [];
  const server = createServer((req, res) => {
    const parts = [];
    req.on("data", (c) => parts.push(c));
    req.on("end", () => {
      const text = Buffer.concat(parts).toString("utf8");
      const call = { method: req.method, url: req.url, authorization: req.headers.authorization, body: text ? JSON.parse(text) : null, at: Date.now() };
      seen.push(call);
      const { status, body, headers = {} } = req.headers.authorization === `Bearer ${SECRET}`
        ? answer(call)
        : { status: 401, body: { kind: "refused", message: "only the source the app started" }, headers: { "x-chappa-broker": "refused" } };
      res.writeHead(status, { "content-type": "application/json", ...headers });
      res.end(JSON.stringify(body));
    });
  });
  await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
  return { link: { addr: `127.0.0.1:${server.address().port}`, secret: SECRET }, seen, close: () => { server.closeAllConnections(); server.close(); } };
}

async function withLink(answer, fn) {
  const l = await startLink(answer);
  try { return await fn(l); } finally { l.close(); }
}

const reply = (extra = {}) => ({ op: "reply", write: { repo: "o/r", number: 7, thread: { kind: "conversation" }, body: "Fixed in the last push." }, ...extra });

const serve = (l, { op = "reply", body, headers = HUMAN, forge = "github", hold = createHold() } = {}) =>
  serveWrite({ op, headers, body, forge, label: "GitHub", link: l.link, service: "forge", hold, timeoutMs: 5000 });

test("the forgejo copy of writes.mjs is the same file as lib/writes.mjs", () => {
  const lib = readFileSync(new URL("../lib/writes.mjs", import.meta.url), "utf8");
  const forgejo = readFileSync(new URL("../forgejo/writes.mjs", import.meta.url), "utf8");
  assert.equal(forgejo, lib);
});

test("a forge write without confirmation is refused by the source and with it is made", () => withLink(undefined, async (l) => {
  const refused = await serve(l, { body: reply() });
  assert.equal(refused.status, 409);
  assert.equal(refused.body.kind, "not-confirmed");
  const notTrue = await serve(l, { body: reply({ confirmed: "yes" }) });
  assert.equal(notTrue.status, 409);
  assert.deepEqual(l.seen, [], "nothing reached the link");
  // Negative control: confirmed, the call goes through the link with the
  // launch's secret, to the service the manifest names.
  const done = await serve(l, { body: reply({ confirmed: true }) });
  assert.equal(done.status, 200, JSON.stringify(done.body));
  assert.equal(l.seen.length, 1);
  assert.equal(l.seen[0].method, "POST");
  assert.equal(l.seen[0].url, "/service/forge/repos/o/r/issues/7/comments");
  assert.equal(l.seen[0].authorization, `Bearer ${SECRET}`);
  assert.deepEqual(l.seen[0].body, { body: "Fixed in the last push." });
}));

test("an agent actor is refused a forge write by the source", () => withLink(undefined, async (l) => {
  for (const headers of [{ "x-chappa-actor": "agent:a-1" }, {}, { "x-chappa-actor": "automated:7" }, { "x-chappa-actor": "agent:automation:7" }]) {
    for (const body of [reply({ confirmed: true }), reply({ preview: true })]) {
      const r = await serve(l, { body, headers });
      assert.equal(r.status, 403, JSON.stringify(headers));
      assert.equal(r.body.kind, "people-only");
    }
  }
  assert.deepEqual(l.seen, []);
  // Negative control: the person.
  assert.equal((await serve(l, { body: reply({ confirmed: true }) })).status, 200);
}));

test("an automation run's write is made only confirmed, and is sent as the run", () => withLink(undefined, async (l) => {
  // The app confirms an automation run's write only under the person's
  // key-approved automatic posting; the source still refuses one that is
  // not confirmed, and tells it apart from an agent by its actor.
  const headers = { "x-chappa-actor": "automation:run-7" };
  const refused = await serve(l, { body: reply(), headers });
  assert.equal(refused.status, 409);
  assert.equal(refused.body.kind, "not-confirmed");
  assert.deepEqual(l.seen, []);
  const done = await serve(l, { body: reply({ confirmed: true }), headers });
  assert.equal(done.status, 200, JSON.stringify(done.body));
  assert.equal(l.seen.length, 1);
}));

test("a preview changes nothing and shows the call and the text exactly", () => withLink(undefined, async (l) => {
  const r = await serve(l, { body: reply({ preview: true }) });
  assert.equal(r.status, 200);
  assert.deepEqual(r.body.preview, {
    title: "Reply in the conversation of o/r #7 on GitHub",
    call: "POST /repos/o/r/issues/7/comments",
    text: "Fixed in the last push.",
  });
  assert.deepEqual(l.seen, []);
}));

test("an unknown write or a write naming another op is not served", () => withLink(undefined, async (l) => {
  assert.equal(writeOpOf("/api/writes/merge"), null);
  assert.equal(writeOpOf("/api/writes/reply"), "reply");
  for (const [op, body] of [["merge", { op: "merge", confirmed: true, write: {} }], ["reply", { ...reply({ confirmed: true }), op: "open-pr" }]]) {
    const r = await serve(l, { op, body });
    assert.equal(r.status, 404);
  }
  assert.deepEqual(l.seen, []);
  assert.deepEqual(writeEndpoints("forge").map((e) => [e.op, e.mutates, e.service]), WRITE_OPS.map((op) => [op, true, "forge"]));
}));

test("a forge write during a rate-limit hold waits for it to end", () => withLink(undefined, async (l) => {
  const hold = createHold();
  hold.note({ until: Date.now() + 300 });
  const until = hold.until();
  assert.ok(until > Date.now());
  const r = await serve(l, { body: reply({ confirmed: true }), hold });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(l.seen.length, 1);
  assert.ok(l.seen[0].at >= until, `sent at ${l.seen[0].at}, the hold stood until ${until}`);
  // A hold longer than the app waits for an answer: nothing is sent, and
  // the answer says so and when to try again.
  const long = createHold();
  long.note({ until: Date.now() + 60 * 60_000 });
  const held = await serve(l, { body: reply({ confirmed: true }), hold: long });
  assert.equal(held.status, 429);
  assert.match(held.body.message, /nothing was posted/);
  assert.equal(l.seen.length, 1);
}));

test("waiting for a hold returns at once when it is open and gives up past its limit", async () => {
  const open = createHold();
  assert.equal(await waitForHold(open), "open");
  const long = createHold();
  long.note({ until: Date.now() + 10_000 });
  assert.equal(await waitForHold(long, { maxMs: 50 }), null);
});

test("a forge write the broker refuses says so and nothing more is sent", () =>
  withLink(() => ({ status: 403, body: { kind: "refused", message: "no rule of `forge` allows this call" }, headers: { "x-chappa-broker": "refused" } }), async (l) => {
    const review = { op: "review-comments", confirmed: true, write: { repo: "o/r", number: 3, body: "Notes", comments: [{ path: "a.rs", line: 2, side: "right", body: "Why?" }] } };
    const r = await serve(l, { op: "review-comments", forge: "forgejo", body: review });
    assert.equal(r.status, 403);
    assert.equal(r.body.kind, "broker-refused");
    assert.match(r.body.message, /no rule of `forge` allows this call; nothing was posted/);
    assert.equal(l.seen.length, 1);
  }));

test("a write is never a merge or an approval, on either forge", () => {
  const open = parseWrite("open-pr", { repo: "o/r", head: "task/x", base: "main", title: "Add x", body: "Why", draft: true });
  const review = parseWrite("review-comments", { repo: "o/r", number: 3, body: "Notes", comments: [{ path: "a.rs", line: 2, side: "left", body: "Why?" }] });
  const line = parseWrite("reply", { repo: "o/r", number: 3, thread: { kind: "line", commentId: 11, path: "a.rs", line: 2, side: "right" }, body: "Done" });
  const calls = [
    ...githubCalls("open-pr", open), ...githubCalls("review-comments", review, { headSha: SHA }), ...githubCalls("reply", line),
    ...forgejoCalls("open-pr", open), ...forgejoCalls("review-comments", review), ...forgejoCalls("reply", line),
  ];
  for (const c of calls) {
    assert.equal(c.method, "POST", c.path);
    assert.doesNotMatch(c.path, /merge/, c.path);
    assert.doesNotMatch(c.path, /\/graphql/, c.path);
    if (c.path.endsWith("/reviews")) {
      assert.ok(c.path.startsWith("/api/v1/"), `GitHub never posts a review: ${c.path}`);
      assert.equal(c.body.event, "COMMENT");
    }
  }
  assert.deepEqual(githubCalls("reply", line).map((c) => c.path), ["/repos/o/r/pulls/3/comments/11/replies"]);
  assert.deepEqual(githubCalls("review-comments", review, { headSha: SHA }).map((c) => c.path), ["/repos/o/r/issues/3/comments", "/repos/o/r/pulls/3/comments"]);
  assert.equal(githubCalls("review-comments", review, { headSha: SHA })[1].body.side, "LEFT");
  assert.equal(githubCalls("open-pr", open)[0].body.draft, true);
  assert.equal(forgejoCalls("open-pr", open)[0].body.title, "WIP: Add x");
  assert.deepEqual(forgejoCalls("review-comments", review)[0].body.comments[0], { path: "a.rs", body: "Why?", old_position: 2, new_position: 0 });
});

test("a write is checked again by the source before anything is built", () => {
  const bad = [
    ["open-pr", { repo: "o/r/x", head: "a", base: "b", title: "t", draft: true }],
    ["open-pr", { repo: "o/r", head: "a..b", base: "main", title: "t", draft: true }],
    ["open-pr", { repo: "o/r", head: "x", base: "main", title: "two\nlines", draft: true }],
    ["open-pr", { repo: "o/r", head: "x", base: "main", title: "t" }],
    ["review-comments", { repo: "o/r", number: 0, comments: [] }],
    ["review-comments", { repo: "o/r", number: 1, comments: [{ path: "/etc/x", line: 1, side: "right", body: "b" }] }],
    ["review-comments", { repo: "o/r", number: 1, comments: Array.from({ length: 51 }, () => ({ path: "a", line: 1, side: "right", body: "b" })) }],
    ["reply", { repo: "o/r", number: 1, thread: { kind: "review" }, body: "b" }],
    ["reply", { repo: "o/r", number: 1, thread: { kind: "conversation" }, body: " " }],
  ];
  for (const [op, w] of bad) assert.throws(() => parseWrite(op, w), (e) => e.status === 422, JSON.stringify(w));
  // GitHub finds a line thread by its first comment.
  const noId = parseWrite("reply", { repo: "o/r", number: 1, thread: { kind: "line", path: "a", line: 1, side: "right" }, body: "b" });
  assert.throws(() => githubCalls("reply", noId), /commentId/);
  assert.equal(forgejoCalls("reply", noId)[0].body.comments[0].path, "a");
});

test("each posted comment is sent with the text the app composed, addressee included", () => withLink((call) => (
  call.method === "GET" ? { status: 200, body: { head: { sha: SHA } } } : { status: 201, body: { id: 1 } }
), async (l) => {
  const comments = [
    { path: "a.rs", line: 2, side: "right", body: "[question] @alice Why here?" },
    { path: "b.rs", line: 5, side: "left", body: "[question] @alice Removed on purpose?" },
  ];
  const body = { op: "review-comments", confirmed: true, write: { repo: "o/r", number: 3, body: "[question] @alice Notes", comments } };
  const r = await serve(l, { op: "review-comments", body });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  const posted = l.seen.filter((c) => c.method === "POST");
  assert.equal(posted.length, 3);
  for (const c of posted) assert.match(c.body.body, /^\[question\] @alice /);
  // The line comments are on the head commit the service said.
  assert.ok(posted.slice(1).every((c) => c.body.commit_id === SHA));
  assert.equal(l.seen[0].method, "GET");
  assert.equal(l.seen[0].url, "/service/forge/repos/o/r/pulls/3");
}));

// ---- the sources themselves --------------------------------------------

function freePort() {
  return new Promise((ok) => {
    const s = createServer();
    s.listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => ok(port)); });
  });
}

async function startSource(script, env) {
  const addr = `127.0.0.1:${await freePort()}`;
  const child = spawn(process.execPath, [script], {
    env: { ...process.env, CHAPPA_SOURCE_ADDR: addr, CHAPPA_SOURCE_TOKEN: TOKEN, ...env },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let log = "";
  await new Promise((ok, no) => {
    child.stderr.on("data", (c) => { log += c; if (log.includes("listening")) ok(); });
    child.once("exit", (code) => no(new Error(`source exited ${code}: ${log}`)));
  });
  const call = async (path, { method = "GET", body, headers = {} } = {}) => {
    const res = await fetch(`http://${addr}${path}`, {
      method, headers: { authorization: `Bearer ${TOKEN}`, ...headers }, body: body === undefined ? undefined : JSON.stringify(body),
    });
    return { status: res.status, body: await res.json() };
  };
  return { call, stop: () => child.kill() };
}

const githubScript = fileURLToPath(new URL("../github/index.mjs", import.meta.url));
const ghStub = fileURLToPath(new URL("./github-stub/gh.mjs", import.meta.url));

test("the GitHub source declares writes only through a broker service, and gh never sees the link", () => withLink(undefined, async (l) => {
  const dir = mkdtempSync(join(tmpdir(), "gh-writes-"));
  const envLog = join(dir, "env.log");
  const base = { GH_BIN: ghStub, GH_STUB_ENV_LOG: envLog, CHAPPA_BROKER_ADDR: l.link.addr, CHAPPA_BROKER_SECRET: SECRET };
  try {
    const plain = await startSource(githubScript, base);
    try {
      assert.equal((await plain.call("/chappa/v1/manifest")).body.writes, undefined);
      const r = await plain.call("/api/writes/reply", { method: "POST", body: reply({ confirmed: true }), headers: HUMAN });
      assert.equal(r.status, 404);
    } finally { plain.stop(); }
    const src = await startSource(githubScript, { ...base, CHAPPA_GITHUB_WRITE_SERVICE: "github-writes" });
    try {
      const { writes } = (await src.call("/chappa/v1/manifest")).body;
      assert.deepEqual(writes, writeEndpoints("github-writes"));
      const r = await src.call("/api/writes/reply", { method: "POST", body: reply({ confirmed: true }), headers: HUMAN });
      assert.equal(r.status, 200, JSON.stringify(r.body));
      assert.equal(l.seen.at(-1).url, "/service/github-writes/repos/o/r/issues/7/comments");
      await src.call("/api/prs");
    } finally { src.stop(); }
    const lines = readFileSync(envLog, "utf8").trim().split("\n");
    assert.ok(lines.length > 0);
    for (const line of lines) assert.equal(line, "seen:", "gh is given no link address or secret");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}));

const forgejoScript = realpathSync(fileURLToPath(new URL("../forgejo/index.mjs", import.meta.url)));

test("the Forgejo source declares its writes through its own service only when turned on", () => withLink((call) => (
  call.url === "/chappa/v1/services"
    ? { status: 200, body: { services: [{ name: "forge", base: "https://forge.example.test", tokenSet: true }] } }
    : { status: 201, body: { number: 12 } }
), async (l) => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "forgejo-writes-")));
  const base = { CHAPPA_BROKER_ADDR: l.link.addr, CHAPPA_BROKER_SECRET: SECRET, CHAPPA_FORGEJO_CONFIG: join(dir, "absent.json") };
  try {
    const off = await startSource(forgejoScript, base);
    try { assert.equal((await off.call("/chappa/v1/manifest")).body.writes, undefined); } finally { off.stop(); }
    const on = await startSource(forgejoScript, { ...base, CHAPPA_FORGEJO_WRITES: "1" });
    try {
      assert.deepEqual((await on.call("/chappa/v1/manifest")).body.writes, writeEndpoints("forge"));
      const open = { op: "open-pr", confirmed: true, write: { repo: "o/r", head: "task/x", base: "main", title: "Add x", body: "", draft: false } };
      const r = await on.call("/api/writes/open-pr", { method: "POST", body: open, headers: HUMAN });
      assert.equal(r.status, 200, JSON.stringify(r.body));
      assert.equal(r.body.number, 12);
      assert.equal(l.seen.at(-1).url, "/service/forge/api/v1/repos/o/r/pulls");
      const agent = await on.call("/api/writes/open-pr", { method: "POST", body: open, headers: { "x-chappa-actor": "agent:x" } });
      assert.equal(agent.status, 403);
    } finally { on.stop(); }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}));
