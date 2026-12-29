#!/usr/bin/env node
// A chappa source for GitHub: pull requests (the PRs view), the open
// issues assigned to me (the Work view) and the GitHub Actions runs of the
// repositories those live in (the Environment view). It asks the `gh` CLI
// for the data (`gh api`), so neither the app nor this process ever holds
// a GitHub token: `gh` keeps its own login.
//
//   CHAPPA_SOURCE_ADDR=127.0.0.1:5055 CHAPPA_SOURCE_TOKEN=<64 hex> \
//     node desktop/sources/github/index.mjs
//
// chappa sets both variables when it launches a source. Optional:
//   GH_BIN                          the gh executable, an absolute path
//                                   (default: gh from PATH); a .js/.mjs/.cjs
//                                   path runs under this Node
//   CHAPPA_GITHUB_REFRESH_SECONDS   minimum seconds between GitHub fetches
//                                   (default 60), however often the app polls
//   CHAPPA_GITHUB_CI_REFRESH_SECONDS  the same for the Environment view's
//                                   workflow runs (default: the above)
//   CHAPPA_GITHUB_CI_REPOS          more repositories whose workflow runs the
//                                   Environment view shows (owner/repo, comma
//                                   or space separated), before the ones of
//                                   my open PRs and assigned issues
//   CHAPPA_GITHUB_WRITE_SERVICE     the credential broker service (declared
//                                   as `service:<name>` under the source's
//                                   needs) that opening pull requests,
//                                   review comments and replies go through;
//                                   without it the source declares no writes.
//                                   Writes never use gh's login: the token
//                                   for them is the broker's (see
//                                   ../lib/writes.mjs)
// When GitHub refuses requests for its rate limits, nothing more is asked
// until the time it names (see ../lib/limits.mjs), and the views say so.
// No packages; one line per request on stderr.
import { createServer } from "node:http";
import { createHash, timingSafeEqual } from "node:crypto";
import { execFile } from "node:child_process";
import { accessSync, constants, statSync } from "node:fs";
import { delimiter, dirname, isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";
import { isValidChallenge, proof } from "../lib/identity.mjs";
import { clock, createHold, limitOf, limitText, splitIncluded } from "../lib/limits.mjs";
import { serveWrite, writeEndpoints, writeLinkFromEnv, writeOpOf } from "../lib/writes.mjs";
import { ISSUES_SEARCH, SEARCH_ISSUES, SEARCH_PRS, VIEWER, searches } from "./queries.mjs";
import { RECENT_DAYS, toPr } from "./buckets.mjs";
import { toWorkItem } from "./issues.mjs";
import {
  MAX_BRANCHES_PER_REPO, MAX_JOB_LOOKUPS, ciRepos, environmentBody, failingJobs, jobsEndpoint, latestPerWorkflow,
  prBranches, rerunEndpoint, runFailed, runId, runsEndpoint, validRepo, wire,
} from "./ci.mjs";

const VERSION = "0.1.0";
const CAP_PER_ROLE = 100;
const GH_TIMEOUT_MS = 60_000;

const addr = process.env.CHAPPA_SOURCE_ADDR;
const token = process.env.CHAPPA_SOURCE_TOKEN;
// Read once, then gone from the environment every child process inherits
// (`gh` and anything else this source starts never sees the token).
let writeLink = null;
let writeLinkError = null;
try { writeLink = writeLinkFromEnv(process.env); } catch (e) { writeLinkError = e.message; }
delete process.env.CHAPPA_SOURCE_ADDR;
delete process.env.CHAPPA_SOURCE_TOKEN;
// The link's secret is this process's alone: gh never sees it.
delete process.env.CHAPPA_BROKER_ADDR;
delete process.env.CHAPPA_BROKER_SECRET;
const writeServiceName = (process.env.CHAPPA_GITHUB_WRITE_SERVICE ?? "").trim();
// Writes are declared only with a service to send them through and the
// app's link to it; the app refuses any other write.
const writeService = writeLink && /^[a-z0-9][a-z0-9_-]{0,39}$/.test(writeServiceName) ? writeServiceName : null;
// gh runs from this source's own folder and is found by an absolute path,
// never by its bare name: the app starts a source in the project folder,
// and on Windows a bare name is looked up in the working directory before
// PATH, so a `gh.exe` a cloned repository carries would run with the
// person's GitHub login.
const HERE = dirname(fileURLToPath(import.meta.url));
const minRefreshMs = 1000 * Number(process.env.CHAPPA_GITHUB_REFRESH_SECONDS ?? 60);
const ciRefreshMs = 1000 * Number(process.env.CHAPPA_GITHUB_CI_REFRESH_SECONDS ?? minRefreshMs / 1000);
const ciRepoList = process.env.CHAPPA_GITHUB_CI_REPOS ?? "";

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

const tokenDigest = createHash("sha256").update(token).digest();
function authorized(req) {
  const given = /^Bearer (.*)$/.exec(req.headers.authorization ?? "")?.[1] ?? "";
  // Compare fixed-length digests so neither length nor content leaks by timing.
  return timingSafeEqual(createHash("sha256").update(given).digest(), tokenDigest);
}

const MANIFEST = {
  contract: 1,
  source: { id: "github", label: "GitHub", version: VERSION },
  views: {
    work: { list: "/api/work", pollSeconds: 300 },
    prs: { list: "/api/prs", pollSeconds: 300 },
    environment: { list: "/api/env", pollSeconds: 60 },
  },
  actions: "/api/actions",
  notices: "/api/notices",
  linkHosts: ["github.com"],
  roots: [],
  ...(writeService ? { writes: writeEndpoints(writeService) } : {}),
};

// ---- gh ----------------------------------------------------------------

function runnable(file) {
  try {
    if (!statSync(file).isFile()) return false;
    if (process.platform !== "win32") accessSync(file, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * `name` on PATH, as an absolute path, or null. Only absolute PATH entries
 * are searched: an empty or relative entry means "the working directory",
 * which is exactly where a planted program would sit. On Windows the
 * PATHEXT extensions a program can be started with directly (.COM, .EXE)
 * are tried, in PATHEXT's order.
 */
function findOnPath(name, env = process.env, platform = process.platform) {
  let exts = [""];
  if (platform === "win32") {
    exts = (env.PATHEXT || ".COM;.EXE").split(";").filter((e) => /^\.(com|exe)$/i.test(e));
    if (exts.length === 0) exts = [".EXE"];
  }
  for (const dir of String(env.PATH ?? "").split(delimiter)) {
    if (!dir || !isAbsolute(dir)) continue;
    for (const ext of exts) {
      const file = join(dir, name + ext);
      if (runnable(file)) return file;
    }
  }
  return null;
}

/** The gh to run: `{ file }`, or `{ error }` fit to show the user. */
function ghProgram() {
  const named = process.env.GH_BIN;
  if (named) {
    return isAbsolute(named)
      ? { file: named }
      : { error: `gh CLI not found (GH_BIN must be an absolute path, not ${named})` };
  }
  const file = findOnPath("gh");
  return file ? { file } : { error: "gh CLI not found on PATH; install it and run gh auth login" };
}

/** A gh failure with a message fit to show the user as-is. `limited`:
 *  GitHub refused it for its rate limits (or the source held it back for
 *  them), and the message is not GitHub's own, which names the account. */
class GhError extends Error {
  constructor(message, fatal = false, limited = false) { super(message); this.fatal = fatal; this.limited = limited; }
}

// GitHub's rate limits are per account and shared by every tool on it (the
// gh CLI, scripts, CI watchers): once GitHub refuses, nothing more is asked
// until the time it names, for every list this source fetches.
const hold = createHold();
const LIMITED = "GitHub is limiting requests for this account";

/**
 * Run `gh <args>` (argv, never a shell) with the status line and headers
 * in front (`--include`), and parse the body as JSON (an empty one is
 * `{}`): `{ status, headers, body }`, where a 304 (an unchanged answer to a
 * conditional request) has `body: null`. "gh not installed" and "gh not
 * logged in" are fatal for the whole fetch; a rate-limit refusal holds
 * every call after it; anything else fails only this call.
 */
async function ghCall(args) {
  const gh = ghProgram();
  if (gh.error) throw new GhError(gh.error, true);
  const turn = await hold.admit();
  if (!turn) throw new GhError(LIMITED, false, true);
  try { return await ghRun(gh, args, turn); } finally { hold.done(turn); }
}

function ghRun(gh, args, turn) {
  const full = ["api", "--include", ...args.slice(1)];
  const [file, argv] = /\.[cm]?js$/i.test(gh.file) ? [process.execPath, [gh.file, ...full]] : [gh.file, full];
  return new Promise((ok, no) => {
    execFile(file, argv, { cwd: HERE, maxBuffer: 64 * 1024 * 1024, timeout: GH_TIMEOUT_MS, windowsHide: true }, (err, stdout, stderr) => {
      const errText = String(stderr ?? "").trim();
      const { status, headers, body } = splitIncluded(stdout);
      if (err) {
        if (err.code === "ENOENT") return no(new GhError(`gh CLI not found (${gh.file}); install it and run gh auth login`, true));
        if (err.code === 4 || /gh auth login/.test(errText)) return no(new GhError("gh is not logged in; run gh auth login", true));
        if (err.killed) return no(new GhError(`gh timed out after ${GH_TIMEOUT_MS / 1000} s`));
        // gh exits non-zero on a 304, which is the cheap answer asked for.
        if (status === 304) { hold.passed(); if (turn === "probe") hold.cleared(); return ok({ status, headers, body: null }); }
        const limit = limitOf({ status, headers, message: errText });
        if (limit) { hold.note(limit); retryLater(); return no(new GhError(LIMITED, false, true)); }
        const line = errText.split(/\r?\n/).find(Boolean) ?? `gh exited ${err.code}`;
        return no(new GhError(line.replace(/^gh:\s*/, "")));
      }
      if (turn === "probe") hold.cleared(); else hold.passed();
      const quiet = limitOf({ ok: true, headers });
      if (quiet) hold.note(quiet);
      if (body.trim() === "") return ok({ status, headers, body: {} });
      try { ok({ status, headers, body: JSON.parse(body) }); } catch { no(new GhError("gh returned something that is not JSON")); }
    });
  });
}

/** ghCall's parsed body. */
const ghJson = async (args) => (await ghCall(args)).body ?? {};

/** Run `gh api graphql` and return `data`. */
async function ghOnce(query, vars = {}) {
  const args = ["api", "graphql", "-f", `query=${query}`];
  for (const [k, v] of Object.entries(vars)) args.push("-f", `${k}=${v}`);
  const parsed = await ghJson(args);
  if (parsed?.errors?.length && !parsed.data) throw new GhError(parsed.errors[0]?.message ?? "GraphQL error");
  return parsed.data ?? {};
}

// The last answer and its ETag per REST endpoint: asked again with
// If-None-Match, an unchanged one comes back as a 304, which does not count
// against the rate limit.
const restCache = new Map();
const REST_CACHE_MAX = 500;
// An ETag goes back to gh as a header argument: printable, one line.
const ETAG = /^(W\/)?"[\x21\x23-\x7e]{1,200}"$/;

/**
 * `gh api <endpoint>` for the REST API. The endpoint is built by
 * `ci.mjs` from checked names and encoded branches only. A GET is
 * conditional once an answer with an ETag is known. A refused call
 * (`limited`) carries the last answer as `previous`, when there is one.
 */
async function ghRest(endpoint, method = "GET") {
  if (method !== "GET") return ghJson(["api", "-X", method, endpoint]);
  const known = restCache.get(endpoint);
  const args = known ? ["api", "-H", `If-None-Match: ${known.etag}`, endpoint] : ["api", endpoint];
  let answer;
  try { answer = await ghCall(args); } catch (e) {
    if (e instanceof GhError && e.limited && known) e.previous = known.body;
    throw e;
  }
  if (answer.status === 304 && known) return known.body;
  const etag = String(answer.headers?.etag ?? "");
  restCache.delete(endpoint);
  if (ETAG.test(etag)) {
    restCache.set(endpoint, { etag, body: answer.body });
    if (restCache.size > REST_CACHE_MAX) restCache.delete(restCache.keys().next().value);
  }
  return answer.body ?? {};
}

/**
 * ghOnce with one retry: a large search now and then comes back cut
 * short or times out on GitHub's side, and a second try usually works.
 * Fatal errors (no gh, no login) and rate-limit refusals are not retried.
 */
async function gh(query, vars = {}) {
  try { return await ghOnce(query, vars); } catch (e) {
    if (e instanceof GhError && (e.fatal || e.limited)) throw e;
    return ghOnce(query, vars);
  }
}

const limitedError = (e) => e instanceof GhError && e.limited;

/** What a view says while GitHub limits requests: when what it shows is
 *  from (`asOf`, null when nothing was fetched) and when it tries again. */
const limitLine = (asOf) => limitText("GitHub", asOf, hold.until() || Date.now());

// Once the hold is over, each list is fetched again by itself, so it is
// fresh when next polled and the time the views name is when it happens.
const retryTimers = { views: null, ci: null };
function retryLater() {
  const at = hold.until();
  if (!at) return;
  const arm = (name, from, every, refresh) => {
    clearTimeout(retryTimers[name]);
    retryTimers[name] = setTimeout(() => { retryTimers[name] = null; refresh(); }, Math.max(at, from + every) - Date.now() + 50);
    retryTimers[name].unref?.();
  };
  arm("views", cache.lastStart, minRefreshMs, () => maybeRefresh());
  // The workflow runs only once the Environment view has been asked for.
  if (ci.last || ci.inflight) arm("ci", ci.lastStart, ciRefreshMs, () => maybeRefreshCi());
}

// ---- fetch + cache -------------------------------------------------------

const cache = {
  last: null,          // last bodies served: { prs, work }
  perSearch: new Map(),// search name -> nodes from its last good call
  viewer: null,
  inflight: null,      // promise of the running fetch
  lastStart: 0,        // epoch ms the last fetch started
  goodAt: null,        // epoch ms the last fetch GitHub answered in full started
};

const isoDay = (ms) => new Date(ms).toISOString().slice(0, 10);

/** Both views' bodies after a failure that leaves nothing fresh: the
 *  previous items (or none, when `empty`) with one error line. */
function failedBodies(message, empty) {
  const keep = (body) => ({
    freshness: { asOf: body?.freshness?.asOf ?? null, errors: [{ source: "github", message }] },
    items: empty ? [] : body?.items ?? [],
  });
  return { prs: keep(cache.last?.prs), work: keep(cache.last?.work) };
}

/** The Work view's body: open issues assigned to the viewer. Its own call,
 *  so a failing issue search leaves the PRs alone and the reverse. */
async function fetchWork(viewer, started) {
  const errors = [];
  const notices = [];
  let found;
  try {
    const data = await gh(SEARCH_ISSUES, { q: ISSUES_SEARCH.q });
    found = (data.search?.nodes ?? []).filter((n) => n && typeof n.number === "number");
    cache.perSearch.set("issues", found);
    if ((data.search?.issueCount ?? 0) > found.length) {
      notices.push(`${ISSUES_SEARCH.label}: showing ${found.length} of ${data.search.issueCount} issues`);
    }
  } catch (e) {
    const kept = cache.perSearch.get("issues");
    if (limitedError(e)) errors.push({ source: "github", message: limitLine(cache.goodAt) });
    else errors.push({ source: "github:issues", message: `${e.message}${kept ? " (showing the previous results)" : ""}` });
    found = kept ?? [];
  }
  const items = [];
  const keys = new Set();
  for (const node of found) {
    try {
      const item = toWorkItem(node, { viewer });
      if (item && !keys.has(item.key)) { keys.add(item.key); items.push(item); }
    } catch (e) {
      errors.push({ source: "github", message: `could not read ${node.repository?.nameWithOwner ?? "?"}#${node.number}: ${e.message}` });
    }
  }
  return {
    freshness: {
      asOf: new Date(started).toISOString(),
      ...(errors.length ? { errors } : {}),
      ...(notices.length ? { notices } : {}),
    },
    items,
  };
}

async function fetchAll() {
  const started = Date.now();
  let viewer;
  try {
    viewer = (await gh(VIEWER)).viewer?.login;
    if (!viewer) throw new GhError("gh did not report who is logged in");
    cache.viewer = viewer;
  } catch (e) {
    const message = e instanceof GhError ? e.message : String(e?.message ?? e);
    // gh missing or logged out: nothing it showed before can be trusted
    // to still be visible, so the lists empty. Any other failure keeps
    // what was shown before and says why it is not fresh.
    return failedBodies(limitedError(e) ? limitLine(cache.goodAt) : message, e instanceof GhError && e.fatal);
  }
  const [prs, work] = await Promise.all([fetchPrs(viewer, started), fetchWork(viewer, started)]);
  const limited = [prs, work].some((b) => b.freshness.errors?.some((x) => x.message.startsWith(LIMITED)));
  if (!limited) cache.goodAt = started;
  return { prs, work };
}

/** The PRs view's body from the five pull request searches. */
async function fetchPrs(viewer, started) {
  const errors = [];
  const notices = [];
  let limited = false;
  const plan = searches(isoDay(started - RECENT_DAYS * 24 * 60 * 60 * 1000));
  const results = await Promise.all(Object.entries(plan).map(async ([name, s]) => {
    try {
      const data = await gh(SEARCH_PRS, { q: s.q });
      const found = (data.search?.nodes ?? []).filter((n) => n && n.id);
      cache.perSearch.set(name, found);
      if ((data.search?.issueCount ?? 0) > found.length) {
        // A capped search is not a failure: what came back is complete as far
        // as it goes, so it is a notice, not an error.
        notices.push(`${s.label}: showing ${found.length} of ${data.search.issueCount} pull requests`);
      }
      return [name, s, found];
    } catch (e) {
      const kept = cache.perSearch.get(name);
      if (limitedError(e)) limited = true;
      else errors.push({ source: `github:${name}`, message: `${e.message}${kept ? " (showing the previous results)" : ""}` });
      return [name, s, kept ?? []];
    }
  }));
  // One line for every search GitHub refused, first: it is why the list is old.
  if (limited) errors.unshift({ source: "github", message: limitLine(cache.goodAt) });

  // Dedupe by node id within each role, remembering which searches found
  // each PR (a PR found by the "commented" search means I commented).
  const byRole = { mine: new Map(), reviewing: new Map() };
  for (const [name, s, found] of results) {
    for (const n of found) {
      const seen = byRole[s.role].get(n.id) ?? { node: n, via: new Set() };
      seen.via.add(name);
      byRole[s.role].set(n.id, seen);
    }
  }
  const items = [];
  for (const role of ["mine", "reviewing"]) {
    let count = 0;
    for (const { node, via } of byRole[role].values()) {
      if (count >= CAP_PER_ROLE) break;
      // A PR I wrote never shows as one I review.
      if (role === "reviewing" && node.author?.login?.toLowerCase() === viewer.toLowerCase()) continue;
      try {
        const pr = toPr(node, { viewer, role, via, now: started });
        if (pr) { items.push(pr); count++; }
      } catch (e) {
        errors.push({ source: "github", message: `could not read ${node.repository?.nameWithOwner ?? "?"}#${node.number}: ${e.message}` });
      }
    }
  }
  return {
    freshness: {
      asOf: new Date(started).toISOString(),
      ...(errors.length ? { errors } : {}),
      ...(notices.length ? { notices } : {}),
    },
    items,
  };
}

// ---- CI (the Environment view) ---------------------------------------------

const ci = {
  last: null,              // the last answer, components still carrying `run`
  inflight: null,
  lastStart: 0,
  goodAt: null,            // epoch ms the last fetch GitHub answered in full started
  defaultBranch: new Map(),// repo -> { name, at }
  failing: new Map(),      // "<repo>:<run id>:<attempt>" -> failing jobs (a finished attempt never changes)
};
const DEFAULT_BRANCH_MS = 60 * 60 * 1000;

async function defaultBranchOf(repo) {
  const known = ci.defaultBranch.get(repo);
  if (known && Date.now() - known.at < DEFAULT_BRANCH_MS) return known.name;
  if (!validRepo(repo)) throw new GhError(`not a repository name: ${repo}`);
  let body;
  try { body = await ghRest(`repos/${repo}`); } catch (e) {
    // Refused for the rate limit: the branch known before still stands.
    if (limitedError(e) && known) { e.previous = { default_branch: known.name }; }
    throw e;
  }
  const name = typeof body?.default_branch === "string" && body.default_branch ? body.default_branch : null;
  if (!name) throw new GhError(`${repo}: GitHub did not name a default branch`);
  ci.defaultBranch.set(repo, { name, at: Date.now() });
  return name;
}

/** One repository's branches and their recent runs. A call GitHub refused
 *  for its rate limit uses its previous answer and sets `round.limited`. */
async function fetchRepoRuns(repo, prNodes, errors, round) {
  let defaultBranch = null;
  const branches = [];
  try {
    defaultBranch = await defaultBranchOf(repo);
  } catch (e) {
    if (limitedError(e)) { round.limited = true; defaultBranch = e.previous?.default_branch ?? null; }
    else errors.push({ source: `github:ci:${repo}`, message: e.message });
  }
  if (defaultBranch) branches.push({ branch: defaultBranch, pr: null });
  for (const b of prBranches(prNodes, repo, MAX_BRANCHES_PER_REPO)) {
    if (b.branch !== defaultBranch) branches.push({ branch: b.branch, pr: { number: b.number } });
  }
  await Promise.all(branches.map(async (b) => {
    let body;
    try {
      body = await ghRest(runsEndpoint(repo, b.branch, b.pr ? 20 : 30));
    } catch (e) {
      if (limitedError(e)) { round.limited = true; body = e.previous; }
      else errors.push({ source: `github:ci:${repo}`, message: `${b.branch}: ${e.message}` });
    }
    // A run on another branch (GitHub matched loosely) is not this row's;
    // only each workflow's newest run is shown (and looked into).
    b.runs = latestPerWorkflow((Array.isArray(body?.workflow_runs) ? body.workflow_runs : []).filter((r) => r?.head_branch === b.branch));
  }));
  return { repo, defaultBranch, branches, failing: new Map() };
}

async function fetchCi() {
  const started = Date.now();
  const errors = [];
  const notices = [];
  // The repositories come from the PR and issue searches; the first
  // Environment poll waits for them.
  if (!cache.last) await maybeRefresh();
  if (!cache.viewer) {
    const why = cache.last?.prs?.freshness?.errors?.[0]?.message ?? "gh did not report who is logged in";
    return environmentBody({ perRepo: [], errors: [{ source: "github", message: why }], asOf: new Date(started).toISOString(), now: started });
  }
  const prNodes = cache.perSearch.get("mineOpen") ?? [];
  const { repos, refused } = ciRepos({ configured: ciRepoList, prNodes, issueNodes: cache.perSearch.get("issues") ?? [] });
  if (refused.length) notices.push(`CHAPPA_GITHUB_CI_REPOS: left out ${refused.map((r) => JSON.stringify(r)).join(", ")} (not owner/repo)`);
  const round = { limited: false };
  const perRepo = await Promise.all(repos.map((r) => fetchRepoRuns(r, prNodes, errors, round)));
  // The failing jobs of failed runs, looked up once per finished attempt.
  let lookups = 0;
  for (const r of perRepo) {
    for (const b of r.branches) {
      for (const run of b.runs) {
        if (!runFailed(run)) continue;
        const key = `${r.repo}:${runId(run.id)}:${run.run_attempt ?? 1}`;
        if (!ci.failing.has(key)) {
          if (lookups >= MAX_JOB_LOOKUPS) continue;
          lookups++;
          try {
            ci.failing.set(key, failingJobs(await ghRest(jobsEndpoint(r.repo, run.id))));
          } catch (e) {
            if (limitedError(e)) round.limited = true;
            else errors.push({ source: `github:ci:${r.repo}`, message: `jobs of run ${runId(run.id)}: ${e.message}` });
            continue;
          }
        }
        r.failing.set(runId(run.id), ci.failing.get(key));
      }
    }
  }
  if (round.limited) errors.unshift({ source: "github", message: limitLine(ci.goodAt) });
  else ci.goodAt = started;
  return environmentBody({ perRepo, errors, notices, asOf: new Date(started).toISOString(), now: Date.now() });
}

function maybeRefreshCi(force = false) {
  if (ci.inflight) return ci.inflight;
  if (!force && ci.last && (Date.now() - ci.lastStart < ciRefreshMs || hold.until())) return null;
  ci.lastStart = Date.now();
  ci.inflight = fetchCi()
    .catch((e) => environmentBody({
      perRepo: [], errors: [{ source: "github", message: String(e?.message ?? e) }],
      asOf: ci.last?.freshness?.asOf ?? null, now: Date.now(),
    }))
    .then((body) => { ci.last = body; return body; })
    .finally(() => { ci.inflight = null; });
  return ci.inflight;
}

/** The Environment view's body. Fetched only once it is asked for, on its own clock. */
async function servedCi() {
  const running = maybeRefreshCi();
  if (!ci.last && running) await running;
  const next = new Date(Math.max(ci.lastStart + ciRefreshMs, hold.until(), Date.now())).toISOString();
  const body = wire(ci.last);
  return { ...body, freshness: { ...body.freshness, refreshing: Boolean(ci.inflight), nextUtc: next } };
}

/** Start a fetch unless one is running or the last started too recently. */
function maybeRefresh(force = false) {
  if (cache.inflight) return cache.inflight;
  // While GitHub holds requests back nothing is asked; the retry timer
  // (retryLater) fetches again once the hold is over.
  if (!force && cache.last && (Date.now() - cache.lastStart < minRefreshMs || hold.until())) return null;
  cache.lastStart = Date.now();
  cache.inflight = fetchAll()
    .catch((e) => failedBodies(String(e?.message ?? e), false))
    .then((bodies) => { cache.last = bodies; return bodies; })
    .finally(() => { cache.inflight = null; });
  return cache.inflight;
}

function current(view) {
  const body = cache.last[view];
  const next = new Date(Math.max(cache.lastStart + minRefreshMs, hold.until(), Date.now())).toISOString();
  return { ...body, freshness: { ...body.freshness, refreshing: Boolean(cache.inflight), nextUtc: next } };
}

/** A view's body (`prs` or `work`). */
async function served(view) {
  const running = maybeRefresh();
  // The very first request waits for the first fetch; after that the
  // cached body is served at once while a refresh runs behind it.
  if (!cache.last && running) await running;
  return current(view);
}

/** What holds for the whole source: GitHub limiting its requests. */
function notices() {
  if (!hold.refusing()) return [];
  const shown = cache.goodAt ? `Showing results from ${clock(cache.goodAt)}` : "Nothing fetched yet";
  return [{
    id: "rate-limit",
    level: "warn",
    title: LIMITED,
    detail: `${shown}; trying again at ${clock(hold.until())}. The gh CLI, scripts and CI watchers on the same account share these limits.`,
  }];
}

// ---- http ----------------------------------------------------------------

function send(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(text) });
  res.end(text);
}
const fail = (res, status, kind, message, detail) =>
  send(res, status, { kind, message, ...(detail === undefined ? {} : { detail }) });

function readJson(req) {
  return new Promise((ok, no) => {
    const parts = []; let size = 0;
    req.on("data", (c) => {
      size += c.length;
      if (size > 64 * 1024) { no(new Error("body too large")); req.destroy(); } else parts.push(c);
    });
    req.on("end", () => {
      try { ok(parts.length ? JSON.parse(Buffer.concat(parts).toString("utf8")) : {}); } catch (e) { no(e); }
    });
    req.on("error", no);
  });
}

// A forced refresh still waits this long after the previous fetch, so a
// button held down cannot hammer the API.
const FORCED_MIN_MS = 10_000;

/**
 * "Re-run failed jobs" on a failed run the Environment view shows. It
 * changes something on GitHub, so it runs only for the person (the app's
 * actor header says `human:`), only once they confirmed the question, and
 * only on a row this source itself listed as failed: the row id is looked
 * up in the last answer and the run id comes from there, never from the
 * request.
 */
async function rerunFailed(req, res, body) {
  if (body.confirmed !== true) return fail(res, 409, "not-confirmed", "Re-running jobs changes something on GitHub: confirm it first");
  const actor = String(req.headers["x-chappa-actor"] ?? "");
  if (!actor.startsWith("human:")) return fail(res, 403, "people-only", "Only a person re-runs jobs from here");
  if (body.target?.view !== "environment" || typeof body.target?.key !== "string") {
    return fail(res, 404, "unknown-target", "Re-run takes a workflow row of the Environment view");
  }
  const row = ci.last?.components?.find((c) => c.id === body.target.key);
  if (!row) return fail(res, 404, "unknown-target", "That workflow run is not listed any more");
  if (!row.actions?.some((a) => a.id === "rerun-failed")) {
    return fail(res, 409, "not-failed", "Only a failed run's jobs can be re-run");
  }
  // The person asked: it goes through a rate-limit hold, once.
  hold.tryOnce();
  try {
    await ghRest(rerunEndpoint(row.run.repo, row.run.id), "POST");
  } catch (e) {
    if (limitedError(e)) return fail(res, 503, "rate-limited", `${LIMITED}; nothing was re-run. Try again after ${clock(hold.until() || Date.now())}`);
    if (e instanceof GhError && /timed out/.test(e.message)) return fail(res, 503, "uncertain", `${e.message}; the jobs may or may not run again`);
    return fail(res, 502, "gh-failed", e.message);
  }
  maybeRefreshCi(true);
  return send(res, 200, { message: `Re-running the failed jobs of ${row.label}` });
}

async function handleAction(req, res) {
  const body = await readJson(req);
  if (body.id === "rerun-failed") return rerunFailed(req, res, body);
  if (body.id !== "refresh") return fail(res, 404, "unknown-action", `No action ${JSON.stringify(body.id)}`);
  if (body.target?.view === "environment") {
    if (!ci.inflight && Date.now() - ci.lastStart < Math.min(FORCED_MIN_MS, ciRefreshMs)) {
      return send(res, 200, { message: "Refreshed moments ago" });
    }
    // A manual refresh tries once, rate-limit hold or not.
    hold.tryOnce();
    maybeRefreshCi(true);
    return send(res, 200, { message: "Refreshing" });
  }
  if (!cache.inflight && Date.now() - cache.lastStart < Math.min(FORCED_MIN_MS, minRefreshMs)) {
    return send(res, 200, { message: "Refreshed moments ago" });
  }
  hold.tryOnce();
  maybeRefresh(true);
  return send(res, 200, { message: "Refreshing" });
}

/**
 * Open a pull request, post review comments or reply in a thread, through
 * the broker service named in the manifest (see ../lib/writes.mjs): only
 * for the person, only confirmed after its preview, waiting out a
 * rate-limit hold as reads do.
 */
async function handleWrite(req, res, op) {
  const body = await readJson(req);
  const { status, body: answer } = await serveWrite({
    op, headers: req.headers, body, forge: "github", label: "GitHub",
    link: writeLink, service: writeService, hold, onLimit: retryLater,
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
  if (get && p === "/api/env") return send(res, 200, await servedCi());
  if (get && p === "/api/notices") return send(res, 200, { notices: notices() });
  if (req.method === "POST" && p === "/api/actions") return handleAction(req, res);
  const op = req.method === "POST" ? writeOpOf(p) : null;
  if (op && writeService) return handleWrite(req, res, op);
  return fail(res, 404, "not-found", `No route for ${req.method} ${p}`);
}

const server = createServer((req, res) => {
  const url = new URL(req.url, "http://source.invalid");
  res.on("finish", () => console.error(`${req.method} ${url.pathname} ${res.statusCode}`));
  route(req, res, url).catch((e) => {
    if (!res.headersSent) fail(res, 400, "bad-request", String(e?.message ?? e));
  });
});

server.listen(Number(m[2]), host, () => {
  if (writeLinkError) console.error(writeLinkError);
  console.error(`github source listening on ${addr}`);
  maybeRefresh(); // warm the cache so the first poll is quick
});
