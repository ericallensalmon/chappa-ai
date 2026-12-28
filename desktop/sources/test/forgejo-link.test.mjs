// The Forgejo source through the app's link to a credential broker service:
// a stand-in for the app's link adds the access token on its own side, so
// the source never holds it. Nothing here reaches beyond loopback.
import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, realpathSync, rmSync } from "node:fs";
import http, { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { ACCESS_TOKEN, startStub } from "./forgejo-stub/server.mjs";
import { linkFromEnv, pickService } from "../forgejo/link.mjs";

const script = realpathSync(fileURLToPath(new URL("../forgejo/index.mjs", import.meta.url)));
// Any 64-hex values will do; built here so no line looks like a real key.
const TOKEN = "ab".repeat(32);
const SECRET = "ef".repeat(32);

function freePort() {
  return new Promise((ok) => {
    const s = createServer();
    s.listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => ok(port)); });
  });
}

/**
 * A stand-in for the app's link: it answers only the launch's secret, lists
 * `services`, refuses calls with `refuse` (as the app does before the
 * source is trusted), and otherwise sends each call to the stub with the
 * access token added.
 */
async function startLink(stub, { services, refuse } = {}) {
  const seen = [];
  const server = createServer((req, res) => {
    seen.push({ path: req.url, authorization: req.headers.authorization });
    const send = (status, body, headers = {}) => {
      res.writeHead(status, { "content-type": "application/json", ...headers });
      res.end(JSON.stringify(body));
    };
    const refused = (status, message) => send(status, { kind: "refused", message }, { "x-chappa-broker": "refused" });
    if (req.headers.authorization !== `Bearer ${SECRET}`) return refused(401, "only the source the app started");
    if (req.url === "/chappa/v1/services") return send(200, services ?? { services: [{ name: "forge", base: stub.url, tokenSet: true }] });
    if (refuse) return refused(403, refuse);
    const m = /^\/service\/forge(\/.*)$/.exec(req.url);
    if (!m) return refused(404, "no such service");
    const up = http.request(stub.url + m[1], { headers: { authorization: `token ${ACCESS_TOKEN}`, accept: "application/json" } }, (r) => {
      const headers = { "content-type": r.headers["content-type"] ?? "application/json" };
      if (r.headers["x-total-count"]) headers["x-total-count"] = r.headers["x-total-count"];
      res.writeHead(r.statusCode, headers);
      r.pipe(res);
    });
    up.on("error", () => refused(502, "the service could not be reached"));
    up.end();
  });
  await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
  return { addr: `127.0.0.1:${server.address().port}`, seen, close: () => { server.closeAllConnections(); server.close(); } };
}

/** Run the source with the link (no settings file anywhere) and hand `fn`
 *  a caller and everything it printed and served. */
async function withLinkSource(linkOptions, fn) {
  const stub = await startStub();
  const link = await startLink(stub, linkOptions);
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "forgejo-link-")));
  const addr = `127.0.0.1:${await freePort()}`;
  const env = { ...process.env, CHAPPA_SOURCE_ADDR: addr, CHAPPA_SOURCE_TOKEN: TOKEN, CHAPPA_BROKER_ADDR: link.addr, CHAPPA_BROKER_SECRET: SECRET, CHAPPA_FORGEJO_CONFIG: join(dir, "absent.json") };
  const child = spawn(process.execPath, [script], { env, stdio: ["ignore", "pipe", "pipe"] });
  let log = "";
  child.stdout.on("data", (c) => { log += c; });
  try {
    await new Promise((ok, no) => {
      child.stderr.on("data", (c) => { log += c; if (log.includes("listening")) ok(); });
      child.once("exit", (code) => no(new Error(`source exited ${code}: ${log}`)));
    });
    const served = [];
    const call = async (path) => {
      const res = await fetch(`http://${addr}${path}`, { headers: { authorization: `Bearer ${TOKEN}` } });
      const text = await res.text();
      served.push(text);
      return { status: res.status, body: JSON.parse(text) };
    };
    return await fn({ call, output: () => log + served.join("\n"), env }, stub, link);
  } finally {
    child.kill();
    link.close();
    stub.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

test("forgejo through the app's link: the token stays with the app and the address comes from the service", () =>
  withLinkSource({}, async (src, stub, link) => {
    // Nothing the source was started with holds the access token.
    assert.ok(!Object.values(src.env).some((v) => String(v).includes(ACCESS_TOKEN)));
    const manifest = (await src.call("/chappa/v1/manifest")).body;
    assert.deepEqual(manifest.linkHosts, [new URL(stub.url).host]);
    const work = (await src.call("/api/work")).body;
    assert.equal(work.freshness.errors, undefined);
    assert.deepEqual(work.items.map((i) => i.key).sort(), ["owner/app#1", "owner/app#2", "owner/lib#7"]);
    // Links point at the server itself, not at the app's link.
    assert.ok(work.items[0].url.startsWith(stub.url), work.items[0].url);
    assert.ok((await src.call("/api/prs")).body.items.length > 0);
    // Every call went to the link with the launch's secret; the server saw
    // the token the link added, and never the secret.
    assert.ok(link.seen.length > 1 && link.seen.every((r) => r.authorization === `Bearer ${SECRET}`));
    assert.ok(stub.requests.length > 0 && stub.requests.every((r) => r.authorization === `token ${ACCESS_TOKEN}`));
    assert.ok(!stub.requests.some((r) => String(r.authorization).includes(SECRET)));
    // No settings file is read, so no notice about one.
    assert.deepEqual((await src.call("/api/notices")).body, { notices: [] });
    assert.ok(!src.output().includes(ACCESS_TOKEN));
    assert.ok(!src.output().includes(SECRET));
  }));

test("forgejo through the app's link: a call the app refuses is shown with its reason", () =>
  withLinkSource({ refuse: "the source is not trusted as it runs now: review it in the app first" }, async (src, stub) => {
    const { body } = await src.call("/api/work");
    assert.deepEqual(body.items, []);
    assert.match(body.freshness.errors[0].message, /the app did not pass this on: the source is not trusted/);
    assert.deepEqual(stub.requests, []);
  }));

test("forgejo through the app's link: a service without a token set says so", () =>
  withLinkSource({ services: { services: [{ name: "forge", base: "https://forge.example.test", tokenSet: false }] } }, async (src) => {
    const { notices } = (await src.call("/api/notices")).body;
    assert.deepEqual(notices.map((n) => n.id), ["no-token"]);
    assert.match(notices[0].detail, /Settings ▸ Credentials/);
    assert.equal(notices[0].settings, "credentials");
  }));

test("forgejo through the app's link: plain http to the network that is not allowed says so, and how to set it up right", () =>
  withLinkSource({ services: { services: [{ name: "forge", base: "http://192.168.1.20:3000", tokenSet: true, networkHost: "192.168.1.20:3000", networkAllowed: false }] } }, async (src) => {
    const { notices } = (await src.call("/api/notices")).body;
    assert.deepEqual(notices.map((n) => n.id), ["plain-http", "plain-http-off"]);
    assert.match(notices[0].detail, /right setup is https on the server/);
    assert.match(notices[1].title, /192\.168\.1\.20:3000 is off for the service forge/);
    assert.match(notices[1].detail, /https on the server/);
    assert.match(notices[1].detail, /Settings ▸ Credentials/);
    // It points to the page where it is fixed; the warning above has nothing to do there.
    assert.equal(notices[1].settings, "credentials");
    assert.equal(notices[0].settings, undefined);
  }));

test("the link the app gives is loopback with a 64-hex secret, and the service is the declared one", () => {
  assert.equal(linkFromEnv({}), null);
  assert.deepEqual(linkFromEnv({ CHAPPA_BROKER_ADDR: "127.0.0.1:5", CHAPPA_BROKER_SECRET: SECRET }), { addr: "127.0.0.1:5", secret: SECRET });
  assert.throws(() => linkFromEnv({ CHAPPA_BROKER_ADDR: "10.0.0.1:5", CHAPPA_BROKER_SECRET: SECRET }), /loopback/);
  assert.throws(() => linkFromEnv({ CHAPPA_BROKER_ADDR: "127.0.0.1:5", CHAPPA_BROKER_SECRET: "short" }), /64 hex/);
  const list = { services: [{ name: "a", base: "https://a.test", tokenSet: true }, { name: "b", problem: "no service `b` is declared" }] };
  assert.deepEqual(pickService(list, "a"), { name: "a", base: "https://a.test", tokenSet: true });
  const lan = { services: [{ name: "a", base: "http://192.168.1.20", tokenSet: true, networkHost: "192.168.1.20:80", networkAllowed: true }] };
  assert.deepEqual(pickService(lan).plainHttp, { host: "192.168.1.20:80", allowed: true });
  assert.throws(() => pickService(list, "b"), /no service `b`/);
  assert.throws(() => pickService(list, "c"), /does not declare/);
  assert.throws(() => pickService(list), /several services/);
});
