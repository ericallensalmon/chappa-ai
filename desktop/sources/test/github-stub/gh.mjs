#!/usr/bin/env node
// Stand-in for the gh CLI in the GitHub source's tests (GH_BIN points
// here). It answers `gh api graphql -f query=... [-f q=<search>]` with
// canned JSON from ./fixtures, picked by the search string, and the REST
// calls of the CI view (`gh api [-X POST] repos/...`) from ./fixtures/rest
// (a branch without a file has no runs; "__MINUTES_AGO_<n>__" becomes the
// ISO time n minutes ago). It never talks to the network. GH_STUB_LOG also
// gets `rest <METHOD> <endpoint>` per REST call, exactly as asked, and
// GH_STUB_FAIL takes REST names too (`runs:owner/repo`, `jobs:<id>`,
// `rerun:<id>`, `repo:owner/repo`; a prefix matches).
//
//   GH_STUB_MODE=logged-out   behave like gh with no login (exit 4)
//   GH_STUB_FAIL=a,b          fail the named fixtures (exit 1), e.g. requested
//   GH_STUB_DELAY_MS=n        wait before answering
//   GH_STUB_LOG=<file>        append the fixture name of every call
//   GH_STUB_TOTAL=name:n      report n matches for that search (a capped search)
//   GH_STUB_ENV_LOG=<file>    append which CHAPPA_SOURCE_* / CHAPPA_BROKER_* variables it was given
//   GH_STUB_LIMIT=<file>      a JSON file read at every call: while it holds
//                             {"kind":"primary","reset":<epoch s>} every call
//                             is refused like GitHub's primary rate limit
//                             (GraphQL: 200 with a RATE_LIMITED error; REST:
//                             403 with x-ratelimit-remaining: 0), with
//                             {"kind":"secondary","retryAfter":<s>} (or no
//                             retryAfter) like a secondary limit (403); {} or
//                             no file: answered normally
//
// With --include (the source always sends it) the status line and headers
// come first, as gh prints them. REST answers carry an ETag of their fixture;
// asked again with that ETag in If-None-Match, gh's answer is a 304 (exit 1,
// "gh: HTTP 304"), logged as `rest-304 <endpoint>` after the usual line.
// Every call logs `limited <name>` instead of answering while refused.
//
// In fixture files the string "__DAYS_AGO_<n>__" becomes the ISO time n
// days before now, so "recently merged" stays recent whenever tests run.
import { createHash } from "node:crypto";
import { appendFileSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
// --include and -H are options of every call; the rest is positional.
const raw = process.argv.slice(2);
const argv = [];
let include = false;
const sent = {};
for (let i = 0; i < raw.length; i++) {
  if (raw[i] === "--include" || raw[i] === "-i") { include = true; continue; }
  if (raw[i] === "-H") {
    const [k, ...v] = String(raw[++i]).split(":");
    sent[k.trim().toLowerCase()] = v.join(":").trim();
    continue;
  }
  argv.push(raw[i]);
}
const head = (status, headers = {}) => {
  if (!include) return;
  process.stdout.write(`HTTP/2.0 ${status}\n`);
  for (const [k, v] of Object.entries({ "Content-Type": "application/json; charset=utf-8", ...headers })) process.stdout.write(`${k}: ${v}\r\n`);
  process.stdout.write("\r\n");
};
let limit = {};
if (process.env.GH_STUB_LIMIT) {
  try { limit = JSON.parse(readFileSync(process.env.GH_STUB_LIMIT, "utf8")); } catch { limit = {}; }
}
/** Refuse this call like GitHub's rate limits do, when the limit file says so. */
function refuseIfLimited(name, graphql) {
  if (!limit.kind) return;
  if (process.env.GH_STUB_LOG) appendFileSync(process.env.GH_STUB_LOG, `limited ${name}\n`);
  if (limit.kind === "primary") {
    const headers = { "X-Ratelimit-Limit": "5000", "X-Ratelimit-Remaining": "0", "X-Ratelimit-Reset": String(limit.reset), "X-Ratelimit-Resource": graphql ? "graphql" : "core" };
    if (graphql) {
      head("200 OK", headers);
      process.stdout.write(JSON.stringify({ errors: [{ type: "RATE_LIMITED", message: "API rate limit exceeded for user ID 1234567." }] }));
      process.stderr.write("gh: API rate limit exceeded for user ID 1234567.\n");
    } else {
      head("403 Forbidden", headers);
      process.stdout.write(JSON.stringify({ message: "API rate limit exceeded for user ID 1234567. If you reach out to GitHub Support for help, please include the request ID." }));
      process.stderr.write("gh: API rate limit exceeded for user ID 1234567. If you reach out to GitHub Support for help, please include the request ID. (HTTP 403)\n");
    }
  } else {
    head("403 Forbidden", limit.retryAfter === undefined ? {} : { "Retry-After": String(limit.retryAfter) });
    process.stdout.write(JSON.stringify({ message: "You have exceeded a secondary rate limit. Please wait a few minutes before you try again." }));
    process.stderr.write("gh: You have exceeded a secondary rate limit. Please wait a few minutes before you try again. (HTTP 403)\n");
  }
  process.exit(1);
}
const vars = {};
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === "-f" || argv[i] === "-F") {
    const [k, ...v] = argv[++i].split("=");
    vars[k] = v.join("=");
  }
}

if (process.env.GH_STUB_MODE === "logged-out") {
  process.stderr.write("To get started with GitHub CLI, please run:  gh auth login\n");
  process.exit(4);
}
// REST: `gh api [-X METHOD] <endpoint>`, answered from fixtures/rest.
if (argv[0] === "api" && argv[1] !== "graphql") {
  const method = argv[1] === "-X" ? argv[2] : "GET";
  const endpoint = argv[1] === "-X" ? argv[3] : argv[1];
  if (process.env.GH_STUB_LOG) appendFileSync(process.env.GH_STUB_LOG, `rest ${method} ${endpoint}\n`);
  const fail = (process.env.GH_STUB_FAIL ?? "").split(",").filter(Boolean);
  const url = new URL(endpoint, "https://api.invalid/");
  const parts = url.pathname.split("/").filter(Boolean); // repos, owner, repo, ...
  const slug = (v) => String(v).replace(/[^A-Za-z0-9]/g, "_");
  let file = null;
  let name;
  if (parts[0] === "repos" && parts.length === 3 && method === "GET") {
    name = `repo:${parts[1]}/${parts[2]}`;
    file = `repo_${slug(parts[1])}_${slug(parts[2])}.json`;
  } else if (parts[3] === "actions" && parts[4] === "runs" && parts.length === 5 && method === "GET") {
    const branch = url.searchParams.get("branch") ?? "";
    name = `runs:${parts[1]}/${parts[2]}:${branch}`;
    file = `runs_${slug(parts[1])}_${slug(parts[2])}_${slug(branch)}.json`;
  } else if (parts[4] === "runs" && parts[6] === "jobs" && method === "GET") {
    name = `jobs:${parts[5]}`;
    file = `jobs_${slug(parts[5])}.json`;
  } else if (parts[4] === "runs" && parts[6] === "rerun-failed-jobs" && method === "POST") {
    name = `rerun:${parts[5]}`;
  } else {
    process.stderr.write(`stub gh: unexpected endpoint ${method} ${endpoint}\n`);
    process.exit(2);
  }
  refuseIfLimited(name, false);
  if (fail.some((f) => name.startsWith(f))) {
    head("502 Bad Gateway");
    process.stderr.write("gh: HTTP 502: Server Error\n");
    process.exit(1);
  }
  if (!file) { head("204 No Content"); process.exit(0); } // a POST GitHub answers with no body
  let text = null;
  try {
    text = readFileSync(join(here, "fixtures", "rest", file), "utf8");
  } catch {
    if (name.startsWith("runs:")) text = '{"total_count":0,"workflow_runs":[]}';
  }
  if (text === null) {
    head("404 Not Found");
    process.stderr.write("gh: Not Found (HTTP 404)\n");
    process.exit(1);
  }
  const out = text.replace(/"__MINUTES_AGO_(\d+)__"/g, (_, n) => JSON.stringify(new Date(Date.now() - Number(n) * 60_000).toISOString()));
  // The fixture as written: the times filled in above do not make it a change.
  const etag = `W/"${createHash("sha256").update(text).digest("hex").slice(0, 32)}"`;
  if (sent["if-none-match"] === etag) {
    if (process.env.GH_STUB_LOG) appendFileSync(process.env.GH_STUB_LOG, `rest-304 ${endpoint}\n`);
    head("304 Not Modified", { Etag: etag });
    process.stderr.write("gh: HTTP 304\n");
    process.exit(1);
  }
  head("200 OK", { Etag: etag });
  process.stdout.write(out);
  process.exit(0);
}
if (argv[0] !== "api" || argv[1] !== "graphql" || !vars.query) {
  process.stderr.write(`stub gh: unexpected arguments ${JSON.stringify(argv)}\n`);
  process.exit(2);
}

const q = vars.q ?? "";
const name =
  !q ? "viewer" :
  q.includes("is:issue") ? "issues" :
  q.includes("review-requested:@me") ? "requested" :
  q.includes("reviewed-by:@me") ? "reviewed" :
  q.includes("commenter:@me") ? "commented" :
  q.includes("is:closed") ? "mine-closed" :
  q.includes("author:@me") ? "mine-open" : "unknown";

if (process.env.GH_STUB_LOG) appendFileSync(process.env.GH_STUB_LOG, `${name}\n`);
if (process.env.GH_STUB_ENV_LOG) {
  const seen = Object.keys(process.env).filter((k) => /^CHAPPA_(SOURCE|BROKER)_/i.test(k));
  appendFileSync(process.env.GH_STUB_ENV_LOG, `seen:${seen.join(",")}\n`);
}

const answer = () => {
  refuseIfLimited(name, true);
  if ((process.env.GH_STUB_FAIL ?? "").split(",").includes(name)) {
    head("200 OK");
    process.stderr.write("gh: Something went wrong while executing your query.\n");
    process.exit(1);
  }
  const text = readFileSync(join(here, "fixtures", `${name}.json`), "utf8").replace(
    /"__DAYS_AGO_(\d+)__"/g,
    (_, n) => JSON.stringify(new Date(Date.now() - Number(n) * 86_400_000).toISOString()),
  );
  const [totalOf, total] = (process.env.GH_STUB_TOTAL ?? "").split(":");
  if (totalOf === name) {
    const body = JSON.parse(text);
    body.data.search.issueCount = Number(total);
    head("200 OK");
    process.stdout.write(JSON.stringify(body));
    return;
  }
  head("200 OK");
  process.stdout.write(text);
};
const delay = Number(process.env.GH_STUB_DELAY_MS ?? 0);
if (delay > 0) setTimeout(answer, delay); else answer();
