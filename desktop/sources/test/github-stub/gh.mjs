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
//   GH_STUB_ENV_LOG=<file>    append which CHAPPA_SOURCE_* variables it was given
//
// In fixture files the string "__DAYS_AGO_<n>__" becomes the ISO time n
// days before now, so "recently merged" stays recent whenever tests run.
import { appendFileSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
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
  if (fail.some((f) => name.startsWith(f))) {
    process.stderr.write("gh: HTTP 502: Server Error\n");
    process.exit(1);
  }
  if (!file) process.exit(0); // a POST GitHub answers with no body
  let text = null;
  try {
    text = readFileSync(join(here, "fixtures", "rest", file), "utf8");
  } catch {
    if (name.startsWith("runs:")) text = '{"total_count":0,"workflow_runs":[]}';
  }
  if (text === null) {
    process.stderr.write("gh: Not Found (HTTP 404)\n");
    process.exit(1);
  }
  process.stdout.write(text.replace(/"__MINUTES_AGO_(\d+)__"/g, (_, n) => JSON.stringify(new Date(Date.now() - Number(n) * 60_000).toISOString())));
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
  const seen = Object.keys(process.env).filter((k) => k.toUpperCase().startsWith("CHAPPA_SOURCE_"));
  appendFileSync(process.env.GH_STUB_ENV_LOG, `seen:${seen.join(",")}\n`);
}

const answer = () => {
  if ((process.env.GH_STUB_FAIL ?? "").split(",").includes(name)) {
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
    process.stdout.write(JSON.stringify(body));
    return;
  }
  process.stdout.write(text);
};
const delay = Number(process.env.GH_STUB_DELAY_MS ?? 0);
if (delay > 0) setTimeout(answer, delay); else answer();
