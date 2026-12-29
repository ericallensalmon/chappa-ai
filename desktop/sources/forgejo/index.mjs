#!/usr/bin/env node
// A chappa source for a self-hosted Forgejo or Gitea server: open issues
// (the Work view) and open pull requests (the PRs view), read over the REST
// API. It starts no program, and changes nothing on the server unless its
// writes are turned on (CHAPPA_FORGEJO_WRITES), and then only through the
// broker, for the person, confirmed after a preview.
//
// The access token stays in the app's keychain: the source declares the
// credential broker service of the forge (`service:<name>` under its
// `needs`), learns the server's address from the app, and sends every
// request through the app's link (see link.mjs), which adds the token on
// the app's side. Without such a service it reads the address and the
// token from a settings file outside every repository (see config.mjs), and
// says so in a notice. Either way neither is ever in chappa.yml, on a
// command line or in the environment. chappa sets CHAPPA_SOURCE_ADDR and
// CHAPPA_SOURCE_TOKEN when it launches a source, and CHAPPA_BROKER_ADDR and
// CHAPPA_BROKER_SECRET for one that declares a service.
// Optional, from the command's `env:`:
//   CHAPPA_FORGEJO_SERVICE          the broker service, when the source
//                                   declares more than one
//   CHAPPA_FORGEJO_CONFIG           without a service: the settings file (default
//                                   ~/.config/chappa/forgejo.json); the
//                                   source must also declare it under
//                                   `needs` as `fs_read:<the same path>`
//   CHAPPA_FORGEJO_REPOS            the project's repositories (owner/repo,
//                                   comma or space separated): Work then
//                                   shows every open issue of these instead
//                                   of the ones assigned to me, and PRs
//                                   every open pull request of them; a
//                                   token limited to them with read:issue
//                                   and read:repository is enough (then
//                                   only these are read)
//   CHAPPA_FORGEJO_USER             your user name on the server, for a token
//                                   that cannot say who it belongs to (no
//                                   read:user scope): marks what is yours
//   CHAPPA_FORGEJO_STATUS_LABELS    labels that are a work status, first
//                                   match first: `name` or
//                                   `name=todo|doing|done`, comma separated
//   CHAPPA_FORGEJO_REFRESH_SECONDS  minimum seconds between fetches
//                                   (default 120), however often the app polls
//   CHAPPA_FORGEJO_TIMEOUT_SECONDS  how long one request may take (default 20)
//   CHAPPA_FORGEJO_WRITES           `1`: declare the writes (open a pull
//                                   request, review comments, replies), sent
//                                   through the same broker service; its
//                                   rules must allow them (see writes.mjs).
//                                   Never without a service
// No packages; one line per request on stderr.
import { createServer } from "node:http";
import { createHash, timingSafeEqual } from "node:crypto";
import { isValidChallenge, proof } from "./identity.mjs";
import { DEFAULT_FILE, parseRepos, parseServer, parseStatusLabels, readConfig, validRepo } from "./config.mjs";
import { ApiError, createClient } from "./api.mjs";
import { clock, limitText } from "./limits.mjs";
import { linkFromEnv, listServices, pickService, serviceBase } from "./link.mjs";
import { closesIssues, issueKey, linkOf, toPr, toWorkItem } from "./map.mjs";
import { serveWrite, writeEndpoints, writeOpOf } from "./writes.mjs";

const VERSION = "0.1.0";
const CAP_PER_LIST = 100;
const CAP_ISSUES = 300;
const CAP_REPOS = 20;
const CAP_ERRORS = 10;

const addr = process.env.CHAPPA_SOURCE_ADDR;
const token = process.env.CHAPPA_SOURCE_TOKEN;
let link = null;
let linkError = null;
try { link = linkFromEnv(process.env); } catch (e) { linkError = e.message; }
delete process.env.CHAPPA_SOURCE_ADDR;
delete process.env.CHAPPA_SOURCE_TOKEN;
delete process.env.CHAPPA_BROKER_ADDR;
delete process.env.CHAPPA_BROKER_SECRET;

if (!addr || !/^[0-9a-f]{64}$/.test(token ?? "")) {
  console.error("CHAPPA_SOURCE_ADDR and a 64-hex-char CHAPPA_SOURCE_TOKEN are required");
  process.exit(2);
}
const m = /^(\[[0-9a-fA-F:]+\]|[^:]+):(\d{1,5})$/.exec(addr);
const host = m && m[1].replace(/^\[|\]$/g, "");
if (!m || !["127.0.0.1", "::1", "localhost"].includes(host)) {
  console.error(`refusing to bind ${addr}: a source listens on loopback only`);
  process.exit(2);
}

const seconds = (name, fallback) => {
  const n = Number(process.env[name] ?? fallback);
  return Number.isFinite(n) && n >= 0 ? n : fallback;
};
const refreshMs = 1000 * seconds("CHAPPA_FORGEJO_REFRESH_SECONDS", 120);
const timeoutMs = Math.max(1, 1000 * seconds("CHAPPA_FORGEJO_TIMEOUT_SECONDS", 20));
const { repos: named, refused: refusedRepos } = parseRepos(process.env.CHAPPA_FORGEJO_REPOS);
const { statuses, refused: refusedLabels } = parseStatusLabels(process.env.CHAPPA_FORGEJO_STATUS_LABELS);
const userWritten = (process.env.CHAPPA_FORGEJO_USER ?? "").trim();
const userSetting = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/.test(userWritten) ? userWritten : "";

/**
 * The server and how it is reached: through the broker service the source
 * declares (`{ server, service, tokenSet }`), or from the settings file
 * (`{ server, token, ca }`).
 */
async function setup() {
  if (linkError) throw new Error(linkError);
  if (!link) return readConfig(process.env.CHAPPA_FORGEJO_CONFIG || DEFAULT_FILE);
  const service = pickService(await listServices(link, timeoutMs), process.env.CHAPPA_FORGEJO_SERVICE);
  let server;
  try { server = parseServer(service.base); } catch (e) { throw new Error(`the service \`${service.name}\`: ${e.message}`); }
  return {
    server,
    service: service.name,
    tokenSet: service.tokenSet,
    plainHttp: service.plainHttp ?? null,
    link: { base: serviceBase(link, service.name), secret: link.secret, service: service.name },
  };
}

let config = null;
let configError = null;
try { config = await setup(); } catch (e) { configError = e.message; }
const client = config && createClient(config, { timeoutMs, onLimit: () => retryLater() });
// Writes go only through the forge's broker service, never with a token
// from the settings file.
const writeService = process.env.CHAPPA_FORGEJO_WRITES === "1" && config?.link && client ? config.service : null;

/** Through the broker this process never holds the access token. From the
 *  settings file the token never leaves it but in the one header api.mjs
 *  writes: were an answer to echo it, what is served and logged still
 *  would not hold it. */
const secrets = [config?.token, link?.secret].filter(Boolean);
const withoutToken = (text) => secrets.reduce((t, s) => t.split(s).join("[access token]"), text);
const log = (line) => console.error(withoutToken(line));

const EXPOSED = config?.server.exposed
  ? `${config.server.host} is reached over plain http: anyone on that network can read or change what is shown here, and can read the access token on its way`
  : null;

// Said about every answer, whatever was fetched.
const STANDING = [
  ...(EXPOSED ? [EXPOSED] : []),
  ...(refusedRepos.length ? [`CHAPPA_FORGEJO_REPOS: left out ${refusedRepos.map((r) => JSON.stringify(r)).join(", ")} (not owner/repo)`] : []),
  ...(refusedLabels.length ? [`CHAPPA_FORGEJO_STATUS_LABELS: left out ${refusedLabels.map((r) => JSON.stringify(r)).join(", ")}`] : []),
  ...(userWritten && !userSetting ? [`CHAPPA_FORGEJO_USER: left out ${JSON.stringify(userWritten.slice(0, 80))} (not a user name)`] : []),
];

// Who the token belongs to, as the last fetch learned it: `server` (it
// said, through read:user), `setting` (CHAPPA_FORGEJO_USER) or `none`.
const whoami = { from: "server" };

// A token limited to some repositories cannot carry read:user, so it cannot
// say who it belongs to; the searches across every repository need that.
const NEEDS_REPOS = "the access token cannot say who it belongs to (it has no read:user scope, as a token limited to some repositories cannot), so there is nothing to search across every repository: name the repositories to show in CHAPPA_FORGEJO_REPOS, or give the token read:user";

const MANIFEST = {
  contract: 1,
  // The label is what the trust prompt names the source by.
  source: { id: "forgejo", label: EXPOSED ? "Forgejo (plain http)" : "Forgejo", version: VERSION },
  views: {
    work: { list: "/api/work", pollSeconds: 120 },
    prs: { list: "/api/prs", pollSeconds: 120 },
  },
  actions: "/api/actions",
  notices: "/api/notices",
  linkHosts: config ? [config.server.host] : [],
  roots: [],
  ...(writeService ? { writes: writeEndpoints(writeService) } : {}),
};

const TOKEN_FILE = config?.token
  ? "Any program running as you can read that file, and it travels with backups and folder sync. Keep the token in the app's keychain instead: give the server a credential broker service, set its token in Settings ▸ Credentials, declare `service:<name>` under the source's needs and take the token out of the file."
  : null;

const HTTPS_POSTURE = "The right setup is https on the server, with a certificate this computer trusts; plain http is a stopgap until then.";

function notices() {
  if (configError) return [{ id: "settings", level: "error", title: "The Forgejo source is not set up", detail: configError }];
  const out = [];
  if (EXPOSED) out.push({ id: "plain-http", level: "warn", title: "The server is reached over plain http", detail: `${EXPOSED}. ${HTTPS_POSTURE}` });
  if (config?.plainHttp && !config.plainHttp.allowed) {
    out.push({
      id: "plain-http-off",
      level: "error",
      title: `Plain http to ${config.plainHttp.host} is off for the service ${config.service}`,
      detail: `The app sends nothing there, so nothing is shown. ${HTTPS_POSTURE} As a stopgap, allow plain http for the service in Settings ▸ Credentials, with your security key.`,
      settings: "credentials",
    });
  }
  if (TOKEN_FILE) out.push({ id: "token-file", level: "info", title: "The access token is read from a settings file", detail: TOKEN_FILE });
  if (whoami.from === "server" && userSetting && whoami.user && userSetting.toLowerCase() !== whoami.user.toLowerCase()) {
    out.push({ id: "who-am-i", level: "info", title: "The server's user name is used, not the one you set", detail: `The access token belongs to ${whoami.user}, so that is what marks what is yours; the user name you set, ${userSetting}, is not used.` });
  } else if (whoami.from === "setting") {
    out.push({ id: "who-am-i", level: "info", title: "The access token does not say who you are", detail: `It has no read:user scope, as a token limited to some repositories cannot. What is yours is marked by the user name you set, ${whoami.user}; only the named repositories are read, and pull requests of yours elsewhere are not shown.` });
  } else if (whoami.from === "none") {
    out.push({ id: "who-am-i", level: "info", title: "The access token does not say who you are", detail: "It has no read:user scope, as a token limited to some repositories cannot, so nothing is marked as yours or assigned to you; only the named repositories are read. Set your user name on the server (CHAPPA_FORGEJO_USER) to mark them." });
  }
  if (client?.hold.refusing()) {
    const shown = cache.goodAt ? `Showing results from ${clock(cache.goodAt)}` : "Nothing fetched yet";
    out.push({ id: "rate-limit", level: "warn", title: `${config.server.host} is limiting requests for this account`, detail: `${shown}; trying again at ${clock(client.hold.until())}.` });
  }
  if (config?.link && !config.tokenSet) {
    out.push({ id: "no-token", level: "warn", title: `No access token is set for the service ${config.service}`, detail: `Set it in Settings ▸ Credentials; until then the server is asked without one.`, settings: "credentials" });
  }
  return out;
}

const tokenDigest = createHash("sha256").update(token).digest();
function authorized(req) {
  const given = /^Bearer (.*)$/.exec(req.headers.authorization ?? "")?.[1] ?? "";
  // Compare fixed-length digests so neither length nor content leaks by timing.
  return timingSafeEqual(createHash("sha256").update(given).digest(), tokenDigest);
}

// ---- fetch + cache -------------------------------------------------------

const cache = {
  last: null,         // last bodies served: { prs, work }
  lists: new Map(),   // list name -> its last good answer
  inflight: null,
  lastStart: 0,
  goodAt: null,       // epoch ms the last fetch the server answered in full started
};

// While the server limits requests nothing is asked (the client holds
// them); once the hold is over the lists are fetched again by themselves,
// so the time the views name is when it happens.
let retryTimer = null;
function retryLater() {
  const at = client?.hold.until();
  if (!at) return;
  clearTimeout(retryTimer);
  retryTimer = setTimeout(() => { retryTimer = null; maybeRefresh(); }, Math.max(at, cache.lastStart + refreshMs) - Date.now() + 50);
  retryTimer.unref?.();
}

/** What a view says while the server limits requests. */
const limitLine = () => limitText(config.server.host, cache.goodAt, client.hold.until() || Date.now());

const messageOf = (e) => (e instanceof ApiError ? e.message : `unexpected: ${e?.name ?? "error"}`);
const repoPath = (repo) => `/repos/${repo.split("/").map(encodeURIComponent).join("/")}`;
const repoOf = (issue) => {
  const name = issue?.repository?.full_name;
  return validRepo(name) ? name : null;
};

/** What went wrong, each thing once, and only so many. */
function errorList() {
  const seen = new Map();
  return {
    add: (source, message) => { if (!seen.has(message)) seen.set(message, { source, message }); },
    all: () => {
      const all = [...seen.values()];
      return all.length <= CAP_ERRORS ? all : [...all.slice(0, CAP_ERRORS), { source: "forgejo", message: `and ${all.length - CAP_ERRORS} more problems` }];
    },
  };
}

/**
 * One list of the server, up to `cap`. A list that fails is named in
 * `errors` and its previous answer stands in, so the others still render;
 * one cut by the cap is a quiet notice.
 */
async function fetchList(name, label, path, params, to) {
  const { cap = CAP_PER_LIST, errors, notes } = to;
  try {
    const found = await client.pages(path, params, label, cap);
    cache.lists.set(name, found.items);
    if (found.total > found.items.length) notes.add(`${label}: showing ${found.items.length} of ${found.total}`);
    return found.items;
  } catch (e) {
    if (e.fatal) throw e;
    const kept = cache.lists.get(name);
    // `view`: the view's own record, when `to` is a copy with another cap.
    if (e.limited) (to.view ?? to).limited = true;
    else errors.add(`forgejo:${name}`, `${messageOf(e)}${kept ? " (showing the previous results)" : ""}`);
    return kept ?? [];
  }
}

/** A view's body; one that the server limited says so first, once. */
const body = (started, { errors, notes, limited }, items) => {
  const all = [...(limited ? [{ source: "forgejo", message: limitLine() }] : []), ...errors.all()];
  return {
    freshness: {
      asOf: new Date(started).toISOString(),
      ...(all.length ? { errors: all } : {}),
      ...(notes.size ? { notices: [...notes] } : {}),
    },
    items,
  };
};

async function fetchAll() {
  const started = Date.now();
  let viewer;
  try {
    viewer = (await client.get("/user", {}, "who the access token belongs to"))?.login;
    if (typeof viewer !== "string" || !viewer) throw new ApiError("the server did not say who the access token belongs to");
    whoami.from = "server";
    whoami.user = viewer;
  } catch (e) {
    // Refused by the server (not the app): a token without read:user. With
    // repositories named it still reads them; a token the server refuses
    // outright fails again on the first of them.
    if (e.limited || e.byApp || ![401, 403].includes(e.status)) throw e;
    if (!named.length) {
      if (e.status === 401) throw e;
      throw new ApiError(NEEDS_REPOS);
    }
    viewer = userSetting || null;
    whoami.from = userSetting ? "setting" : "none";
    whoami.user = userSetting;
  }

  const canSearch = whoami.from === "server";
  const work = { errors: errorList(), notes: new Set(STANDING) };
  const prs = { errors: errorList(), notes: new Set(STANDING) };
  const search = (name, label, params, to) => fetchList(name, label, "/repos/issues/search", { state: "open", ...params }, to);
  const [assigned, mine, requested, ...ofNamed] = await Promise.all([
    named.length ? [] : search("issues", "issues assigned to me", { type: "issues", assigned: true }, work),
    // A token that cannot say who it is (one limited to some repositories)
    // cannot search across every repository: then only the named ones are
    // read.
    canSearch ? search("mine", "my open pull requests", { type: "pulls", created: true }, prs) : [],
    canSearch ? search("requested", "pull requests asking for my review", { type: "pulls", review_requested: true }, prs) : [],
    ...named.map((repo) => fetchList(`issues ${repo}`, `issues of ${repo}`, `${repoPath(repo)}/issues`, { state: "open", type: "issues" }, { cap: CAP_ISSUES, ...work, view: work })),
  ]);
  const issues = [
    ...assigned.map((issue) => ({ issue, repo: repoOf(issue) })),
    ...ofNamed.flatMap((found, i) => found.map((issue) => ({ issue, repo: named[i] }))),
  ].filter((x) => x.repo && Number.isInteger(x.issue?.number));

  // The open pull requests of every repository met, whole: the searches
  // answer without branches or reviewers, and an issue's linked pull
  // request may be anyone's.
  const namedKeys = new Set(named.map((r) => r.toLowerCase()));
  const repos = new Map(named.map((r) => [r.toLowerCase(), r]));
  for (const repo of [...mine, ...requested].map(repoOf).concat(issues.map((x) => x.repo))) {
    if (repo && !repos.has(repo.toLowerCase())) repos.set(repo.toLowerCase(), repo);
  }
  const looked = [...repos.values()].slice(0, Math.max(CAP_REPOS, named.length));
  if (looked.length < repos.size) work.notes.add(`linked pull requests: looked in ${looked.length} of ${repos.size} repositories`);
  const pulls = new Map();
  await Promise.all(looked.map(async (repo) => {
    const found = await fetchList(`pulls ${repo}`, `pull requests of ${repo}`, `${repoPath(repo)}/pulls`, { state: "open" }, prs);
    for (const pull of found) if (Number.isInteger(pull?.number)) pulls.set(issueKey(repo, pull.number).toLowerCase(), { pull, repo });
  }));

  // One found by a search but past a cap above is asked for by itself.
  const asking = new Set();
  const wanted = new Map();
  for (const [found, asks] of [[mine, false], [requested, true]]) {
    for (const hit of found) {
      const repo = repoOf(hit);
      if (!repo || !Number.isInteger(hit.number)) continue;
      const key = issueKey(repo, hit.number).toLowerCase();
      wanted.set(key, { repo, number: hit.number });
      if (asks) asking.add(key);
    }
  }
  await Promise.all([...wanted].filter(([key]) => !pulls.has(key)).map(async ([key, { repo, number }]) => {
    try {
      const pull = await client.get(`${repoPath(repo)}/pulls/${number}`, {}, `pull request ${issueKey(repo, number)}`);
      if (pull?.number === number) pulls.set(key, { pull, repo });
    } catch (e) {
      if (e.fatal) throw e;
      if (e.limited) prs.limited = true; else prs.errors.add("forgejo", messageOf(e));
    }
  }));

  // Mine and the ones asking for me first, so a cap cuts the others.
  const shown = [...pulls].filter(([key, p]) => wanted.has(key) || namedKeys.has(p.repo.toLowerCase()))
    .sort(([a], [b]) => Number(wanted.has(b)) - Number(wanted.has(a)));
  const cap = 2 * CAP_PER_LIST;
  if (shown.length > cap) prs.notes.add(`showing ${cap} of ${shown.length} pull requests`);

  const items = new Map();
  for (const { issue, repo } of issues) items.set(issueKey(repo, issue.number).toLowerCase(), { issue, repo, linked: [] });
  const closes = new Map();
  for (const [key, { pull, repo }] of pulls) {
    for (const target of closesIssues(pull, repo, config.server)) {
      const item = items.get(target);
      if (!item) continue;
      item.linked.push(linkOf(pull, repo, config.server));
      closes.set(key, [...(closes.get(key) ?? []), issueKey(item.repo, item.issue.number)]);
    }
  }

  const rows = await Promise.all(shown.slice(0, cap).map(async ([key, { pull, repo }]) => {
    const part = async (path, what) => {
      try { return await client.get(path, { limit: 50 }, what); } catch (e) {
        if (e.fatal) throw e;
        if (e.limited) prs.limited = true; else prs.errors.add("forgejo", messageOf(e));
        return null;
      }
    };
    const sha = /^[0-9a-f]{7,64}$/i.test(pull.head?.sha ?? "") ? pull.head.sha : null;
    const [reviews, status] = await Promise.all([
      part(`${repoPath(repo)}/pulls/${pull.number}/reviews`, `reviews in ${repo}`),
      sha ? part(`${repoPath(repo)}/commits/${sha}/status`, `checks in ${repo}`) : null,
    ]);
    const row = toPr(pull, { repo, viewer, server: config.server, reviews, status, requested: asking.has(key) });
    return row && { ...row, ...(closes.has(key) ? { workKeys: closes.get(key) } : {}) };
  }));
  const now = Date.now();
  if (!prs.limited && !work.limited) cache.goodAt = started;
  return {
    prs: body(started, prs, rows.filter(Boolean)),
    work: body(started, work, [...items.values()]
      .map(({ issue, repo, linked }) => toWorkItem(issue, { repo, viewer, server: config.server, statuses, linked, now })).filter(Boolean)),
  };
}

/** Both bodies when nothing could be fetched: what was shown before with
 *  the reason, or nothing when the token itself was refused. */
function failedBodies(message, empty) {
  const keep = (prev) => ({
    freshness: { asOf: prev?.freshness?.asOf ?? null, errors: [{ source: "forgejo", message }], ...(STANDING.length ? { notices: STANDING } : {}) },
    items: empty ? [] : prev?.items ?? [],
  });
  return { prs: keep(cache.last?.prs), work: keep(cache.last?.work) };
}

/** Start a fetch unless one is running or the last started too recently. */
function maybeRefresh(force = false) {
  if (cache.inflight) return cache.inflight;
  if (!force && cache.last && (Date.now() - cache.lastStart < refreshMs || client?.hold.until())) return null;
  cache.lastStart = Date.now();
  cache.inflight = (client ? fetchAll() : Promise.reject(new ApiError(configError, { fatal: true })))
    .catch((e) => {
      if (e.fatal) cache.lists.clear();
      return failedBodies(e.limited ? limitLine() : messageOf(e), e.fatal === true);
    })
    .then((bodies) => { cache.last = bodies; return bodies; })
    .finally(() => { cache.inflight = null; });
  return cache.inflight;
}

/** A view's body. The very first request waits for the first fetch; after
 *  that the cached body is served at once while a refresh runs behind it. */
async function served(view) {
  const running = maybeRefresh();
  if (!cache.last && running) await running;
  const last = cache.last[view];
  const next = new Date(Math.max(cache.lastStart + refreshMs, client?.hold.until() ?? 0, Date.now())).toISOString();
  return { ...last, freshness: { ...last.freshness, refreshing: Boolean(cache.inflight), nextUtc: next } };
}

// ---- http ----------------------------------------------------------------

function send(res, status, value) {
  const text = withoutToken(JSON.stringify(value));
  res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(text) });
  res.end(text);
}
const fail = (res, status, kind, message) => send(res, status, { kind, message });

function readJson(req) {
  return new Promise((ok, no) => {
    const parts = []; let size = 0;
    req.on("data", (c) => {
      size += c.length;
      if (size > 64 * 1024) { no(new Error("body too large")); req.destroy(); } else parts.push(c);
    });
    req.on("end", () => {
      try { ok(parts.length ? JSON.parse(Buffer.concat(parts).toString("utf8")) : {}); } catch { no(new Error("the body is not JSON")); }
    });
    req.on("error", no);
  });
}

// A forced refresh still waits this long after the previous fetch, so a
// button held down cannot hammer the server.
const FORCED_MIN_MS = 10_000;

async function handleAction(req, res) {
  const { id } = await readJson(req);
  if (id !== "refresh") return fail(res, 404, "unknown-action", `No action ${JSON.stringify(id)}`);
  if (!cache.inflight && Date.now() - cache.lastStart < Math.min(FORCED_MIN_MS, refreshMs)) {
    return send(res, 200, { message: "Refreshed moments ago" });
  }
  // A manual refresh tries once, rate-limit hold or not.
  client?.hold.tryOnce();
  maybeRefresh(true);
  return send(res, 200, { message: "Refreshing" });
}

/**
 * Open a pull request, post review comments or reply in a thread through
 * the forge's broker service (see writes.mjs): only for the person, only
 * confirmed after its preview, waiting out a rate-limit hold as reads do.
 */
async function handleWrite(req, res, op) {
  const body = await readJson(req);
  const { status, body: answer } = await serveWrite({
    op, headers: req.headers, body, forge: "forgejo", label: config.server.host,
    link: { addr: link.addr, secret: link.secret }, service: writeService, hold: client.hold, timeoutMs, onLimit: retryLater,
  });
  if (status === 200 && body.preview !== true) maybeRefresh(true);
  return send(res, status, answer);
}

async function route(req, res, url) {
  const p = url.pathname;
  const get = req.method === "GET";
  if (get && p === "/chappa/v1/identity") {
    const challenge = url.searchParams.get("challenge");
    if (!isValidChallenge(challenge)) return fail(res, 400, "bad-challenge", "challenge must be 64 lowercase hex characters");
    return send(res, 200, { proof: proof(token, challenge, addr) });
  }
  if (!authorized(req)) return fail(res, 401, "unauthorized", "A bearer token is required");
  if (get && p === "/chappa/v1/manifest") return send(res, 200, MANIFEST);
  if (get && p === "/api/prs") return send(res, 200, await served("prs"));
  if (get && p === "/api/work") return send(res, 200, await served("work"));
  if (get && p === "/api/notices") return send(res, 200, { notices: notices() });
  if (req.method === "POST" && p === "/api/actions") return handleAction(req, res);
  const op = req.method === "POST" ? writeOpOf(p) : null;
  if (op && writeService) return handleWrite(req, res, op);
  return fail(res, 404, "not-found", `No route for ${req.method} ${p}`);
}

const server = createServer((req, res) => {
  const url = new URL(req.url, "http://source.invalid");
  res.on("finish", () => log(`${req.method} ${url.pathname} ${res.statusCode}`));
  route(req, res, url).catch((e) => {
    if (!res.headersSent) fail(res, 400, "bad-request", String(e?.message ?? e));
  });
});

server.listen(Number(m[2]), host, () => {
  if (configError) log(configError);
  log(`forgejo source listening on ${addr}`);
  // Warm the cache so the first poll is quick. Not through the app's link:
  // it sends nothing before the person trusts the source, and a refused
  // first fetch would hold the next one back for a whole interval.
  if (!config?.link) maybeRefresh();
});
