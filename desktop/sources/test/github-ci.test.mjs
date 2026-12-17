// The GitHub source's CI mapping (the Environment view), from hand-written
// REST-shaped workflow runs.
import test from "node:test";
import assert from "node:assert/strict";
import {
  ciRepos, environmentBody, failingJobs, formatDuration, jobsEndpoint, latestPerWorkflow, prBranches,
  rerunEndpoint, runDuration, runState, runsEndpoint, toComponent, validRepo, wire,
} from "../github/ci.mjs";

const NOW = Date.parse("2026-03-01T10:00:00Z");
const run = (o = {}) => ({
  id: 7, name: "CI", workflow_id: 11, head_branch: "main", head_sha: "abcdef0123456789",
  event: "push", status: "completed", conclusion: "success", run_attempt: 1,
  run_started_at: "2026-03-01T09:50:00Z", created_at: "2026-03-01T09:49:00Z", updated_at: "2026-03-01T09:54:30Z",
  ...o,
});

test("only a plain owner/repo is a repository name", () => {
  for (const ok of ["owner/repo", "a-b/c.d_e", "o/repo.js", "x/.github"]) assert.equal(validRepo(ok), true, ok);
  for (const bad of ["", "owner", "owner/repo/x", "{owner}/{repo}", "o/..", "o/.", "../x", "-o/x", "o/r?x=1", "o/r#1", "o /r", "o/r\n", 42, null]) {
    assert.equal(validRepo(bad), false, String(bad));
  }
});

test("a branch reaches gh encoded, so it can never change the endpoint", () => {
  assert.equal(runsEndpoint("o/r", "feat/{owner}?x=1&y#z ..", 20), "repos/o/r/actions/runs?branch=feat%2F%7Bowner%7D%3Fx%3D1%26y%23z%20..&per_page=20");
  assert.throws(() => runsEndpoint("o/r/../x", "main", 20));
  assert.equal(jobsEndpoint("o/r", 9010), "repos/o/r/actions/runs/9010/jobs?filter=latest&per_page=100");
  assert.equal(rerunEndpoint("o/r", "9010"), "repos/o/r/actions/runs/9010/rerun-failed-jobs");
  for (const id of ["9010/../1", "-1", "0", "1e3", 1.5, null]) assert.throws(() => rerunEndpoint("o/r", id), String(id));
});

test("the repositories: named ones first, then my PRs', then my issues', each once and capped", () => {
  const n = (name) => ({ repository: { nameWithOwner: name } });
  const { repos, refused } = ciRepos({
    configured: "tools/x, bad name {o}/{r} owner/repo",
    prNodes: [n("owner/repo"), n("Owner/Repo"), n("other/lib")],
    issueNodes: [n("third/one"), n("bad/../x")],
    cap: 4,
  });
  assert.deepEqual(repos, ["tools/x", "owner/repo", "other/lib", "third/one"]);
  assert.deepEqual(refused, ["bad", "name", "{o}/{r}"]);
  assert.deepEqual(ciRepos({ prNodes: [n("a/b"), n("c/d")], cap: 1 }).repos, ["a/b"]);
});

test("my PR branches in a repository, each once", () => {
  const pr = (number, branch, repo = "o/r") => ({ number, headRefName: branch, repository: { nameWithOwner: repo } });
  assert.deepEqual(prBranches([pr(1, "a"), pr(2, "a"), pr(3, "b", "x/y"), pr(4, ""), pr(5, "c")], "O/R"), [
    { branch: "a", number: 1 }, { branch: "c", number: 5 },
  ]);
  assert.equal(prBranches(Array.from({ length: 30 }, (_, i) => pr(i, `b${i}`)), "o/r").length, 10);
});

test("a run's status as a component state", () => {
  assert.equal(runState(run()), "oneshot-ok");
  for (const c of ["failure", "timed_out", "startup_failure"]) assert.equal(runState(run({ conclusion: c })), "oneshot-failed", c);
  for (const c of ["cancelled", "skipped", "neutral", "stale", "action_required"]) assert.equal(runState(run({ conclusion: c })), "stopped-idle", c);
  for (const s of ["queued", "in_progress", "waiting", "requested", "pending"]) assert.equal(runState(run({ status: s, conclusion: null })), "starting", s);
});

test("the newest run of each workflow wins, whatever order they come in", () => {
  const got = latestPerWorkflow([
    run({ id: 1, run_started_at: "2026-03-01T08:00:00Z" }),
    run({ id: 2, run_started_at: "2026-03-01T09:00:00Z" }),
    run({ id: 3, workflow_id: 12, name: "Release" }),
    run({ id: "x" }),
    null,
  ]);
  assert.deepEqual(got.map((r) => r.id), [2, 3]);
});

test("durations", () => {
  assert.equal(formatDuration(35_000), "35s");
  assert.equal(formatDuration(252_000), "4m 12s");
  assert.equal(formatDuration(3_780_000), "1h 03m");
  assert.equal(formatDuration(-1), null);
  assert.equal(runDuration(run(), NOW), "4m 30s");
  assert.equal(runDuration(run({ status: "in_progress", conclusion: null }), NOW), "10m 00s");
  assert.equal(runDuration(run({ run_started_at: null, created_at: null }), NOW), null);
});

test("links are built from the checked repository and ids, never taken from the answer", () => {
  const c = toComponent(run({ id: 9, conclusion: "failure", html_url: "https://evil.example/x" }), {
    repo: "o/r", branch: "fix", pr: { number: 4 }, now: NOW,
    failing: failingJobs({ jobs: [{ id: 5, name: "build", conclusion: "failure", html_url: "https://evil.example/j" }, { id: 6, name: "ok", conclusion: "success" }] }),
  });
  assert.deepEqual(c.links, [
    { label: "Run", url: "https://github.com/o/r/actions/runs/9" },
    { label: "Failing job: build", url: "https://github.com/o/r/actions/runs/9/job/5" },
  ]);
  assert.equal(c.id, "o/r:11:fix");
  assert.equal(c.label, "CI · PR #4");
  assert.equal(c.state, "oneshot-failed");
  assert.equal(c.hint, "fix · push · started 2026-03-01 09:50 UTC · failed in build");
  assert.equal(c.actions[0].id, "rerun-failed");
  assert.deepEqual(c.run, { repo: "o/r", id: "9" });
  // Control characters in names GitHub sends are flattened to spaces.
  assert.equal(toComponent(run({ name: "CI\u001b[31m\nx" }), { repo: "o/r", branch: "main", now: NOW }).label, "CI [31m x · main");
  // Passed or still running: nothing to re-run.
  assert.deepEqual(toComponent(run(), { repo: "o/r", branch: "main", now: NOW }).actions, []);
  assert.deepEqual(toComponent(run({ status: "in_progress", conclusion: null }), { repo: "o/r", branch: "main", now: NOW }).actions, []);
});

test("the Environment answer: a group per repository, a meta fact naming what is watched, rows capped", () => {
  const body = environmentBody({
    perRepo: [{
      repo: "o/r", defaultBranch: "main", failing: new Map(),
      branches: [
        { branch: "main", pr: null, runs: [run({ id: 1 }), run({ id: 2, workflow_id: 12, name: "Release" })] },
        { branch: "fix", pr: { number: 4 }, runs: Array.from({ length: 130 }, (_, i) => run({ id: 100 + i, workflow_id: 1000 + i })) },
      ],
    }],
    asOf: "2026-03-01T10:00:00Z", now: NOW,
  });
  assert.equal(body.title, "GitHub CI");
  assert.deepEqual(body.groups, [{ id: "o/r", label: "o/r" }]);
  assert.equal(body.components.length, 120);
  assert.deepEqual(body.freshness.notices, ["showing 120 of 132 workflow runs"]);
  assert.deepEqual(body.facts[0].rows, [{ label: "Workflow runs", value: "o/r (main, PR #4)" }]);
  assert.equal(body.facts[0].kind, "meta");
  assert.equal(wire(body).components.some((c) => "run" in c), false);
});
