// A stand-in for a Forgejo or Gitea server: the API paths the source reads,
// with answers in the shape of either product. The two differ in what an
// answer carries: `gitea` here has no `draft` flag (only the title prefix),
// no `requested_reviewers` (only review entries), a page size below the one
// asked for, and lives under a path.
import { createHash } from "node:crypto";
import http from "node:http";
import https from "node:https";

export const ACCESS_TOKEN = "stub-access-".padEnd(40, "0");

const user = (login, full_name = "") => ({ id: login.length, login, full_name });
const ME = user("me", "Me Myself");
const SAM = user("sam", "Sam");
const KIM = user("kim");
const SHA = (n) => String(n).padStart(40, "a");
const repository = (full_name) => ({ id: 1, name: full_name.split("/")[1], full_name });

function data(flavor, own) {
  const gitea = flavor === "gitea";
  const issue = (repo, number, extra = {}) => ({
    number, title: `Issue ${number}`, state: "open", labels: [], assignees: [], user: SAM, milestone: null, due_date: null,
    created_at: "2026-01-02T08:00:00+01:00", updated_at: "2026-01-10T08:00:00Z", repository: repository(repo),
    // What a server behind another address reports: never used as a link.
    html_url: `http://elsewhere.example.test/${repo}/issues/${number}`, ...extra,
  });
  const pull = (number, extra = {}) => ({
    number, title: `Pull ${number}`, body: "", state: "open", user: SAM, mergeable: true, ...(gitea ? {} : { draft: false, requested_reviewers: [] }),
    head: { ref: `branch-${number}`, sha: SHA(number) }, base: { ref: "main" },
    created_at: "2026-01-03T08:00:00Z", updated_at: "2026-01-09T08:00:00Z", html_url: `http://elsewhere.example.test/x/${number}`, ...extra,
  });
  const issues = {
    "owner/app": [
      issue("owner/app", 1, { assignees: [ME], labels: [{ name: "bug" }, { name: "status/In-Progress" }], milestone: { title: "v2" }, due_date: "2020-01-05T00:00:00Z" }),
      issue("owner/app", 2, { assignees: [ME] }),
      issue("owner/app", 3, { assignees: [SAM], labels: [{ name: "blocked" }] }),
    ],
    "owner/lib": [issue("owner/lib", 7, { assignees: [ME] })],
  };
  const pulls = {
    "owner/app": [
      pull(10, { user: ME, body: "Fixes #2", mergeable: false }),
      pull(11, { user: ME, title: "WIP: later", mergeable: false, ...(gitea ? {} : { draft: true }) }),
      pull(12, { ...(gitea ? {} : { requested_reviewers: [ME] }) }),
      pull(13, { user: KIM, body: `closes ${own}/owner/lib/issues/7, see #3` }),
      pull(14, { user: ME }),
    ],
    "owner/lib": [],
  };
  const review = (u, state, extra = {}) => ({ id: 1, user: u, state, dismissed: false, submitted_at: "2026-01-05T00:00:00Z", ...extra });
  const reviews = {
    "owner/app#10": [review(SAM, "REQUEST_CHANGES")],
    "owner/app#12": gitea ? [review(ME, "REQUEST_REVIEW")] : [],
    "owner/app#14": [review(SAM, "REQUEST_CHANGES"), review(SAM, "APPROVED", { id: 2, submitted_at: "2026-01-06T00:00:00Z" })],
  };
  const statuses = {
    [SHA(10)]: [{ context: "ci / build", status: "failure" }, { context: "ci / build", status: "success" }, { context: "ci / lint", status: "pending" }],
    [SHA(14)]: [{ context: "ci / build", status: "success" }],
  };
  return { issues, pulls, reviews, statuses };
}

/**
 * Start a stub. `change(data)` edits the answers; `answer(url, req, res)`
 * may take a request over (return true); with `etags`, every answer has an
 * ETag and one asked for with it again is a 304. Answers `{ url, requests,
 * close }`, `requests` holding each `{ path, authorization, ifNoneMatch }`.
 */
export async function startStub({ flavor = "forgejo", change, answer, tls, etags = false } = {}) {
  const base = flavor === "gitea" ? "/git" : "";
  const pageCap = flavor === "gitea" ? 2 : 50;
  const requests = [];
  let origin = "";
  let db;
  const handler = (req, res) => {
    const url = new URL(req.url, "http://stub.invalid");
    requests.push({ path: url.pathname + url.search, authorization: req.headers.authorization, ifNoneMatch: req.headers["if-none-match"] });
    if (answer?.(url, req, res)) return;
    const send = (value, status = 200, headers = {}) => {
      const text = JSON.stringify(value);
      if (etags && status === 200) {
        const etag = `"${createHash("sha256").update(text).digest("hex").slice(0, 16)}"`;
        if (req.headers["if-none-match"] === etag) { res.writeHead(304, { etag }); return res.end(); }
        headers = { ...headers, etag };
      }
      res.writeHead(status, { "content-type": "application/json", ...headers });
      res.end(text);
    };
    if (req.headers.authorization !== `token ${ACCESS_TOKEN}`) return send({ message: `bad token ${req.headers.authorization}` }, 401);
    const page = (all) => {
      const size = Math.min(pageCap, Number(url.searchParams.get("limit") ?? 30));
      const n = Number(url.searchParams.get("page") ?? 1);
      send(all.slice((n - 1) * size, n * size), 200, { "x-total-count": String(all.length) });
    };
    const p = url.pathname.slice(base.length);
    const has = (k) => url.searchParams.get(k) === "true";
    if (p === "/api/v1/user") return send(ME);
    if (p === "/api/v1/repos/issues/search") {
      if (url.searchParams.get("type") === "issues") return page(Object.values(db.issues).flat().filter((i) => !has("assigned") || i.assignees.some((a) => a.login === "me")));
      const hits = Object.entries(db.pulls).flatMap(([repo, list]) => list.map((x) => ({ repo, x })));
      return page(hits.filter(({ repo, x }) => (has("created") ? x.user.login === "me"
        : (x.requested_reviewers ?? []).some((u) => u.login === "me") || (db.reviews[`${repo}#${x.number}`] ?? []).some((r) => r.state === "REQUEST_REVIEW" && r.user?.login === "me")))
        .map(({ repo, x }) => ({ number: x.number, title: x.title, pull_request: { merged: false }, repository: repository(repo) })));
    }
    const m = /^\/api\/v1\/repos\/([^/]+\/[^/]+)\/(.+)$/.exec(p);
    if (m && db.issues[m[1]]) {
      const [, repo, rest] = m;
      if (rest === "issues") return page(db.issues[repo]);
      if (rest === "pulls") return page(db.pulls[repo]);
      let x = /^pulls\/(\d+)\/reviews$/.exec(rest);
      if (x) return send(db.reviews[`${repo}#${x[1]}`] ?? []);
      x = /^pulls\/(\d+)$/.exec(rest);
      const one = x && db.pulls[repo].find((q) => q.number === Number(x[1]));
      if (one) return send(one);
      x = /^commits\/([0-9a-f]+)\/status$/.exec(rest);
      if (x) return send({ state: "", statuses: db.statuses[x[1]] ?? null });
    }
    return send({ message: "not found" }, 404);
  };
  const server = tls ? https.createServer(tls, handler) : http.createServer(handler);
  await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
  origin = `${tls ? "https" : "http"}://127.0.0.1:${server.address().port}`;
  db = data(flavor, origin + base);
  change?.(db);
  return { url: origin + base, origin, requests, close: () => { server.closeAllConnections(); server.close(); } };
}
