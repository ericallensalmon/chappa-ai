// The Forgejo source over real HTTP, against a stub server answering like
// either product. Nothing here reaches the network beyond loopback.
import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import http, { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { proof } from "../forgejo/identity.mjs";
import { ACCESS_TOKEN, startStub } from "./forgejo-stub/server.mjs";

const script = realpathSync(fileURLToPath(new URL("../forgejo/index.mjs", import.meta.url)));
// Any 64-hex value will do; built here so no line looks like a real key.
const TOKEN = "ab".repeat(32);
const CHALLENGE = "cd".repeat(32);

function freePort() {
  return new Promise((ok) => {
    const s = createServer();
    s.listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => ok(port)); });
  });
}

/** Run the source with `settings` (an object, or the file's text) and hand
 *  `fn` a caller and everything it printed. */
async function withSource(settings, fn, { env = {}, mode = 0o600, nodeArgs = () => [] } = {}) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "forgejo-")));
  const file = join(dir, "forgejo.json");
  if (settings !== null) {
    writeFileSync(file, typeof settings === "string" ? settings : JSON.stringify(settings));
    chmodSync(file, mode);
  }
  const addr = `127.0.0.1:${await freePort()}`;
  const child = spawn(process.execPath, [...nodeArgs(file), script], {
    env: { ...process.env, CHAPPA_SOURCE_ADDR: addr, CHAPPA_SOURCE_TOKEN: TOKEN, CHAPPA_FORGEJO_CONFIG: file, ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  child.stdout.on("data", (c) => { log += c; });
  try {
    await new Promise((ok, no) => {
      child.stderr.on("data", (c) => { log += c; if (log.includes("listening")) ok(); });
      child.once("exit", (code) => no(new Error(`source exited ${code}: ${log}`)));
    });
    const served = [];
    const call = async (path, { method = "GET", body, auth = true } = {}) => {
      const res = await fetch(`http://${addr}${path}`, {
        method, headers: auth ? { authorization: `Bearer ${TOKEN}` } : {}, body: body === undefined ? undefined : JSON.stringify(body),
      });
      const text = await res.text();
      served.push(text);
      return { status: res.status, body: JSON.parse(text) };
    };
    return await fn({ addr, call, file, output: () => log + served.join("\n") });
  } finally {
    child.kill();
    rmSync(dir, { recursive: true, force: true });
  }
}

async function withStub(options, fn, sourceOptions) {
  const stub = await startStub(options);
  try {
    return await withSource({ url: stub.url, token: ACCESS_TOKEN }, (src) => fn(src, stub), sourceOptions);
  } finally {
    stub.close();
  }
}

const by = (items, field, value) => items.find((x) => x[field] === value);

test("forgejo: identity first, then the token; the manifest names exactly the configured host", () => withStub({}, async (src, stub) => {
  const id = await src.call(`/chappa/v1/identity?challenge=${CHALLENGE}`, { auth: false });
  assert.equal(id.body.proof, proof(TOKEN, CHALLENGE, src.addr));
  for (const path of ["/chappa/v1/manifest", "/api/prs", "/api/work", "/api/notices"]) assert.equal((await src.call(path, { auth: false })).status, 401, path);
  const { body } = await src.call("/chappa/v1/manifest");
  assert.deepEqual(Object.keys(body.views), ["work", "prs"]);
  assert.deepEqual(body.linkHosts, [new URL(stub.url).host]);
  assert.equal(body.source.label, "Forgejo", "plain http to this machine is no warning");
  // A token in the settings file still works, with a notice pointing at the keychain.
  const { notices } = (await src.call("/api/notices")).body;
  assert.deepEqual(notices.map((n) => [n.id, n.level]), [["token-file", "info"]]);
  assert.match(notices[0].detail, /keychain/);
}));

for (const flavor of ["forgejo", "gitea"]) {
  test(`${flavor}: issues assigned to me, with status, milestone, due date and linked pull requests`, () => withStub({ flavor }, async (src, stub) => {
    const { body } = await src.call("/api/work");
    assert.equal(body.freshness.errors, undefined);
    assert.deepEqual(body.items.map((i) => i.key).sort(), ["owner/app#1", "owner/app#2", "owner/lib#7"]);
    const one = by(body.items, "key", "owner/app#1");
    assert.deepEqual(one.status, { label: "In-Progress", category: "doing" });
    assert.deepEqual(one.badges.map((b) => b.text), ["overdue 2020-01-05", "v2"]);
    assert.equal(one.created, "2026-01-02T07:00:00.000Z");
    assert.equal(one.assignedToMe, true);
    const two = by(body.items, "key", "owner/app#2");
    assert.deepEqual(two.status, { label: "In progress", category: "doing" });
    assert.deepEqual(two.prs, [{ forge: "forgejo", repo: "owner/app", number: "#10", url: `${stub.url}/owner/app/pulls/10`, status: "open" }]);
    // Linked from another repository, by the issue's address.
    assert.equal(by(body.items, "key", "owner/lib#7").prs[0].number, "#13");
    assert.ok(!JSON.stringify(body).includes("elsewhere"));
  }));

  test(`${flavor}: my pull requests and the ones asking for my review, bucketed`, () => withStub({ flavor }, async (src) => {
    const { body } = await src.call("/api/prs");
    assert.equal(body.freshness.errors, undefined);
    assert.deepEqual(Object.fromEntries(body.items.map((p) => [`${p.role} ${p.number}`, p.bucket])), {
      "mine #10": "action", "mine #11": "draft", "mine #14": "ready", "reviewing #12": "vote",
    });
    const ten = by(body.items, "number", "#10");
    assert.equal(ten.forge, "forgejo");
    assert.equal(ten.mergeable, "conflicts");
    assert.deepEqual(ten.checks, { state: "failing", failing: ["ci / build"], pending: ["ci / lint"] });
    assert.deepEqual(ten.reasons, ["1 failing check: ci / build", "changes requested by Sam", "conflicts with main"]);
    assert.deepEqual(ten.workKeys, ["owner/app#2"]);
    assert.equal(by(body.items, "number", "#12").me.required, true);
  }));

  test(`${flavor}: with repositories named, every open issue and pull request of them, across pages`, () => withStub({ flavor }, async (src) => {
    const work = (await src.call("/api/work")).body;
    assert.deepEqual(work.items.map((i) => i.key), ["owner/app#1", "owner/app#2", "owner/app#3"]);
    assert.deepEqual(by(work.items, "key", "owner/app#3").status, { label: "blocked", category: "doing" });
    assert.equal(by(work.items, "key", "owner/app#3").assignedToMe, false);
    const prs = (await src.call("/api/prs")).body;
    assert.equal(prs.items.length, 5);
    assert.equal(by(prs.items, "number", "#13").bucket, "listed");
    assert.match(work.freshness.notices.join(), /left out "\.\.\/x"/);
  }, { env: { CHAPPA_FORGEJO_REPOS: "owner/app ../x" } }));
}

test("a list is capped, and says how much of it is shown", () => withStub({
  change: (db) => {
    const [first] = db.issues["owner/app"];
    db.issues["owner/app"] = Array.from({ length: 130 }, (_, i) => ({ ...first, number: i + 1 }));
  },
}, async (src) => {
  const { body } = await src.call("/api/work");
  assert.equal(body.items.length, 100);
  assert.deepEqual(body.freshness.notices, ["issues assigned to me: showing 100 of 131"]);
}));

test("one failing list is reported and the rest still renders", () => withStub({
  answer: (url, _req, res) => {
    if (url.searchParams.get("type") !== "issues") return false;
    res.writeHead(403).end("{}");
    return true;
  },
}, async (src) => {
  const work = (await src.call("/api/work")).body;
  assert.match(work.freshness.errors[0].message, /issues assigned to me: not allowed; .*read:issue and read:repository/);
  assert.equal((await src.call("/api/prs")).body.items.length, 4);
}));

test("a refresh interval keeps polls from reaching the server", () => withStub({}, async (src, stub) => {
  await src.call("/api/work");
  const before = stub.requests.length;
  await src.call("/api/prs");
  await src.call("/api/work");
  assert.equal(stub.requests.length, before);
  assert.equal((await src.call("/api/actions", { method: "POST", body: { id: "refresh" } })).body.message, "Refreshed moments ago");
  assert.equal((await src.call("/api/actions", { method: "POST", body: { id: "merge" } })).status, 404);
}));

test("a server that does not answer is a message, not a hang", () => withStub({ answer: () => true }, async (src) => {
  const { body } = await src.call("/api/work");
  assert.match(body.freshness.errors[0].message, /did not answer within 0\.3 s/);
}, { env: { CHAPPA_FORGEJO_TIMEOUT_SECONDS: "0.3" } }));

test("the access token goes only to the configured server: a redirect to another address is refused", async () => {
  const seen = [];
  const other = http.createServer((req, res) => { seen.push(req.headers); res.end("{}"); });
  await new Promise((ok) => other.listen(0, "127.0.0.1", ok));
  try {
    // The same host on another port is another server.
    const away = `http://127.0.0.1:${other.address().port}/api/v1/user`;
    await withStub({
      answer: (url, _req, res) => { if (url.pathname !== "/api/v1/user") return false; res.writeHead(302, { location: away }).end(); return true; },
    }, async (src) => {
      const { body } = await src.call("/api/work");
      assert.deepEqual(body.items, []);
      assert.match(body.freshness.errors[0].message, /redirects to another address \(127\.0\.0\.1:\d+\); not followed/);
    });
    assert.deepEqual(seen, []);
  } finally {
    other.close();
  }
});

test("a redirect on the same server is followed", () => withStub({
  answer: (url, _req, res) => {
    if (url.pathname !== "/api/v1/repos/owner/lib/pulls" || url.searchParams.has("moved")) return false;
    res.writeHead(301, { location: `${url.pathname}${url.search}&moved=1` }).end();
    return true;
  },
}, async (src) => assert.equal((await src.call("/api/prs")).body.freshness.errors, undefined)));

test("the access token is never served or logged, whatever the server answers", async () => {
  await withStub({
    // A server that echoes the token in a title and in an error.
    change: (db) => { db.issues["owner/app"][0].title = `leak ${ACCESS_TOKEN}`; },
    answer: (url, req, res) => { if (!url.pathname.endsWith("/reviews")) return false; res.writeHead(500).end(JSON.stringify({ message: req.headers.authorization })); return true; },
  }, async (src, stub) => {
    for (const p of ["/api/work", "/api/prs", "/api/notices", "/chappa/v1/manifest"]) await src.call(p);
    assert.ok(stub.requests.every((r) => r.authorization === `token ${ACCESS_TOKEN}` && !r.path.includes(ACCESS_TOKEN)));
    assert.match(src.output(), /leak \[access token\]/);
    assert.ok(!src.output().includes(ACCESS_TOKEN));
  });
  // A mistake in the file next to the token is not quoted either.
  await withSource(`{"url": "https://forge.example.test", "token": ${ACCESS_TOKEN}}`, async (src) => {
    const { body } = await src.call("/api/work");
    assert.match(body.freshness.errors[0].message, /not valid JSON$/, "the parser's own message quotes the file");
    assert.ok(!src.output().includes(ACCESS_TOKEN.slice(0, 12)));
  });
});

test("a refused access token empties the lists and says what to do", async () => {
  const stub = await startStub();
  try {
    await withSource({ url: stub.url, token: "another-access-token" }, async (src) => {
      const { body } = await src.call("/api/prs");
      assert.deepEqual(body.items, []);
      assert.match(body.freshness.errors[0].message, /refused the access token/);
      assert.ok(!src.output().includes("another-access-token"));
    });
  } finally {
    stub.close();
  }
});

test("a settings file other users can read is refused, and nothing is asked of the server", { skip: process.platform === "win32" && "no mode bits" }, () =>
  withStub({}, async (src, stub) => {
    const { body } = await src.call("/api/work");
    assert.deepEqual(body.items, []);
    assert.match(body.freshness.errors[0].message, /other users can read this file \(mode 640\)/);
    assert.equal((await src.call("/api/notices")).body.notices[0].level, "error");
    assert.deepEqual((await src.call("/chappa/v1/manifest")).body.linkHosts, []);
    assert.deepEqual(stub.requests, []);
  }, { mode: 0o640 }));

test("a certificate that does not verify is an error unless its authority is in the settings", async () => {
  const dir = mkdtempSync(join(tmpdir(), "forgejo-tls-"));
  try {
    execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=localhost", "-addext", "subjectAltName=IP:127.0.0.1",
      "-keyout", join(dir, "k.pem"), "-out", join(dir, "c.pem")], { stdio: "ignore", env: { ...process.env, MSYS_NO_PATHCONV: "1" } });
    const cert = readFileSync(join(dir, "c.pem"), "utf8");
    const stub = await startStub({ tls: { key: readFileSync(join(dir, "k.pem")), cert } });
    try {
      // Even when the environment says to accept anything.
      const env = { NODE_TLS_REJECT_UNAUTHORIZED: "0" };
      await withSource({ url: stub.url, token: ACCESS_TOKEN }, async (src) => {
        assert.match((await src.call("/api/work")).body.freshness.errors[0].message, /certificate of .* is not trusted/);
      }, { env });
      assert.deepEqual(stub.requests, []);
      await withSource({ url: stub.url, token: ACCESS_TOKEN, ca: cert }, async (src) => {
        assert.equal((await src.call("/api/work")).body.items.length, 3);
      });
    } finally {
      stub.close();
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a server reached over plain http on the network is said so in the label, a notice and each view", () =>
  withSource({ url: "http://forge.example.test:3000", token: ACCESS_TOKEN }, async (src) => {
    assert.equal((await src.call("/chappa/v1/manifest")).body.source.label, "Forgejo (plain http)");
    const [notice] = (await src.call("/api/notices")).body.notices;
    assert.equal(notice.level, "warn");
    assert.match(notice.detail, /can read the access token/);
    assert.match(notice.detail, /right setup is https on the server/);
    assert.match((await src.call("/api/work")).body.freshness.notices[0], /anyone on that network can read or change/);
  }, { env: { CHAPPA_FORGEJO_TIMEOUT_SECONDS: "0.2" } }));

test("held by Node, the source runs with its folder and its settings file and nothing else", () => {
  const allow = (file) => ["--permission", `--allow-fs-read=${dirname(script)}`, ...(file ? [`--allow-fs-read=${file}`] : [])];
  return withStub({}, async (src) => {
    assert.equal((await src.call("/api/work")).body.items.length, 3);
  }, { nodeArgs: allow }).then(() => withStub({}, async (src, stub) => {
    assert.match((await src.call("/api/work")).body.freshness.errors[0].message, /add "fs_read:/);
    assert.deepEqual(stub.requests, []);
  }, { nodeArgs: () => allow(null) }));
});

// A token limited to some repositories carries read:issue and
// read:repository at most, never read:user: the server refuses /user.
const noUserScope = (url, _req, res) => {
  if (!url.pathname.endsWith("/api/v1/user")) return false;
  res.writeHead(403, { "content-type": "application/json" }).end(JSON.stringify({ message: "token does not have at least one of required scope(s): [read:user]" }));
  return true;
};
const searched = (stub) => stub.requests.filter((r) => r.path.includes("/repos/issues/search"));

test("a token limited to the named repositories reads only those, marks nothing as mine, and says why", () => withStub({ answer: noUserScope }, async (src, stub) => {
  const work = (await src.call("/api/work")).body;
  assert.equal(work.freshness.errors, undefined);
  assert.deepEqual(work.items.map((i) => i.key), ["owner/app#1", "owner/app#2", "owner/app#3"]);
  assert.ok(work.items.every((i) => i.assignedToMe === false));
  const prs = (await src.call("/api/prs")).body;
  assert.equal(prs.freshness.errors, undefined);
  assert.equal(prs.items.length, 5);
  assert.ok(prs.items.every((p) => p.role === "reviewing"));
  assert.deepEqual(searched(stub), [], "no search across every repository");
  assert.ok(stub.requests.every((r) => !r.path.includes("owner/lib")));
  const who = (await src.call("/api/notices")).body.notices.find((n) => n.id === "who-am-i");
  assert.equal(who.level, "info");
  assert.match(who.detail, /read:user/);
  assert.match(who.detail, /CHAPPA_FORGEJO_USER/);
}, { env: { CHAPPA_FORGEJO_REPOS: "owner/app" } }));

test("a token without read:user marks what is yours by the user name you set", () => withStub({ answer: noUserScope }, async (src, stub) => {
  const work = (await src.call("/api/work")).body;
  assert.equal(by(work.items, "key", "owner/app#1").assignedToMe, true);
  assert.equal(by(work.items, "key", "owner/app#3").assignedToMe, false);
  const prs = (await src.call("/api/prs")).body;
  assert.equal(by(prs.items, "number", "#10").role, "mine");
  assert.equal(by(prs.items, "number", "#12").me.required, true);
  assert.deepEqual(searched(stub), []);
  const who = (await src.call("/api/notices")).body.notices.find((n) => n.id === "who-am-i");
  assert.match(who.detail, /user name you set, me/);
}, { env: { CHAPPA_FORGEJO_REPOS: "owner/app", CHAPPA_FORGEJO_USER: "me" } }));

test("a token without read:user and no repositories named is an error saying to name them", () => withStub({ answer: noUserScope }, async (src, stub) => {
  const work = (await src.call("/api/work")).body;
  assert.deepEqual(work.items, []);
  assert.match(work.freshness.errors[0].message, /read:user/);
  assert.match(work.freshness.errors[0].message, /name the repositories to show in CHAPPA_FORGEJO_REPOS/);
  assert.match((await src.call("/api/prs")).body.freshness.errors[0].message, /CHAPPA_FORGEJO_REPOS/);
  assert.deepEqual(searched(stub), []);
}));

test("with repositories named, a token that can say who it is still finds my pull requests and review requests everywhere", () => withStub({}, async (src, stub) => {
  const prs = (await src.call("/api/prs")).body;
  const kinds = searched(stub).map((r) => new URL(r.path, "http://x").searchParams);
  assert.ok(kinds.some((q) => q.get("created") === "true"), "my pull requests");
  assert.ok(kinds.some((q) => q.get("review_requested") === "true"), "review requested");
  assert.ok(!kinds.some((q) => q.get("type") === "issues"), "issues come from the named repositories");
  assert.equal(by(prs.items, "number", "#10").role, "mine");
  const notices = (await src.call("/api/notices")).body.notices;
  assert.ok(!notices.some((n) => n.id === "who-am-i"));
}, { env: { CHAPPA_FORGEJO_REPOS: "owner/app" } }));

test("when the server says who the token belongs to, that wins over the user name you set, with a note", () => withStub({}, async (src) => {
  const work = (await src.call("/api/work")).body;
  assert.equal(by(work.items, "key", "owner/app#1").assignedToMe, true);
  const who = (await src.call("/api/notices")).body.notices.find((n) => n.id === "who-am-i");
  assert.match(who.detail, /belongs to me/);
  assert.match(who.detail, /someone-else, is not used/);
}, { env: { CHAPPA_FORGEJO_REPOS: "owner/app", CHAPPA_FORGEJO_USER: "someone-else" } }));

test("a full token with other repositories named still shows my pull requests where they are", () => withStub({}, async (src) => {
  const prs = (await src.call("/api/prs")).body;
  assert.deepEqual(prs.freshness.errors, undefined);
  assert.equal(by(prs.items, "number", "#10").role, "mine");
  assert.equal(by(prs.items, "number", "#12").bucket, "vote");
  const work = (await src.call("/api/work")).body;
  assert.deepEqual(work.items.map((i) => i.key), ["owner/lib#7"]);
}, { env: { CHAPPA_FORGEJO_REPOS: "owner/lib" } }));

test("a limited token with other repositories named shows none of my pull requests elsewhere", () => withStub({ answer: noUserScope }, async (src, stub) => {
  const prs = (await src.call("/api/prs")).body;
  assert.deepEqual(prs.items, []);
  assert.deepEqual(searched(stub), []);
}, { env: { CHAPPA_FORGEJO_REPOS: "owner/lib", CHAPPA_FORGEJO_USER: "me" } }));
