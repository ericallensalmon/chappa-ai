// Pure mapping from GitHub Actions workflow runs (the REST shape `gh api
// repos/{owner}/{repo}/actions/runs` returns) to the Environment answer:
// one row per workflow and branch, its latest run. No I/O and no clock: the
// caller passes `now`, so every rule is testable with hand-written inputs.
//
// Everything that later becomes part of a `gh api` path (a repository
// name, a branch, a run id) is checked or encoded here, so a name that
// arrives from the environment or from GitHub can never change which
// endpoint is asked: `gh api` fills `{owner}`-style placeholders and reads
// `?`, `#` and `..` like any URL would.

/** At most this many repositories are watched, however many qualify. */
export const MAX_REPOS = 8;
/** At most this many of my open pull request branches per repository. */
export const MAX_BRANCHES_PER_REPO = 10;
/** Failing runs whose jobs are looked up per refresh (the rest wait). */
export const MAX_JOB_LOOKUPS = 10;
/** Rows in one answer. */
export const MAX_ROWS = 120;

const REPO_RE = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})\/[A-Za-z0-9._-]{1,100}$/;

/** Whether `name` is a plain `owner/repo` (no path tricks, no placeholders). */
export function validRepo(name) {
  if (typeof name !== "string" || !REPO_RE.test(name)) return false;
  const repo = name.split("/")[1];
  return repo !== "." && repo !== "..";
}

/** A positive integer id as GitHub sends it (number or digit string), else null. */
export function runId(value) {
  const s = typeof value === "number" && Number.isSafeInteger(value) ? String(value) : value;
  return typeof s === "string" && /^[1-9][0-9]{0,18}$/.test(s) ? s : null;
}

/** The `gh api` endpoint of a branch's recent runs, the branch encoded. */
export function runsEndpoint(repo, branch, perPage) {
  if (!validRepo(repo)) throw new Error(`not a repository name: ${JSON.stringify(repo)}`);
  return `repos/${repo}/actions/runs?branch=${encodeURIComponent(branch)}&per_page=${perPage}`;
}

/** The `gh api` endpoint of a run's latest jobs. */
export function jobsEndpoint(repo, id) {
  if (!validRepo(repo) || !runId(id)) throw new Error("not a run");
  return `repos/${repo}/actions/runs/${runId(id)}/jobs?filter=latest&per_page=100`;
}

/** The `gh api` endpoint that re-runs a run's failed jobs. */
export function rerunEndpoint(repo, id) {
  if (!validRepo(repo) || !runId(id)) throw new Error("not a run");
  return `repos/${repo}/actions/runs/${runId(id)}/rerun-failed-jobs`;
}

/**
 * Which repositories to watch: the ones named in `configured` first (a
 * comma or space separated list; a malformed entry is left out and named),
 * then the repositories of my open pull requests, then those of the issues
 * assigned to me, at most `cap`.
 */
export function ciRepos({ configured = "", prNodes = [], issueNodes = [], cap = MAX_REPOS } = {}) {
  const repos = [];
  const refused = [];
  const add = (name) => {
    if (repos.length < cap && !repos.some((r) => r.toLowerCase() === name.toLowerCase())) repos.push(name);
  };
  for (const entry of String(configured).split(/[\s,]+/).filter(Boolean)) {
    if (validRepo(entry)) add(entry); else refused.push(entry);
  }
  for (const n of [...prNodes, ...issueNodes]) {
    const name = n?.repository?.nameWithOwner;
    if (validRepo(name)) add(name);
  }
  return { repos, refused };
}

/** My open pull requests' branches in `repo`: `[{branch, number}]`, newest first as given. */
export function prBranches(prNodes, repo, cap = MAX_BRANCHES_PER_REPO) {
  const out = [];
  for (const n of prNodes) {
    if (n?.repository?.nameWithOwner?.toLowerCase() !== repo.toLowerCase()) continue;
    if (typeof n.headRefName !== "string" || n.headRefName === "" || typeof n.number !== "number") continue;
    if (out.some((b) => b.branch === n.headRefName)) continue;
    out.push({ branch: n.headRefName, number: n.number });
    if (out.length >= cap) break;
  }
  return out;
}

/** The newest run of each workflow among `runs` (GitHub lists newest first). */
export function latestPerWorkflow(runs) {
  const seen = new Map();
  for (const r of Array.isArray(runs) ? runs : []) {
    if (!r || !runId(r.id)) continue;
    const wf = runId(r.workflow_id) ?? String(r.name ?? r.path ?? "");
    if (!wf) continue;
    const prev = seen.get(wf);
    const at = Date.parse(r.run_started_at ?? r.created_at ?? "") || 0;
    const prevAt = prev ? Date.parse(prev.run_started_at ?? prev.created_at ?? "") || 0 : -1;
    if (!prev || at > prevAt) seen.set(wf, r);
  }
  return [...seen.values()];
}

const FAILED = new Set(["failure", "timed_out", "startup_failure"]);
const PASSED = new Set(["success"]);

/** Whether a completed run failed (its failed jobs can be run again). */
export const runFailed = (run) => run?.status === "completed" && FAILED.has(run.conclusion);

/** A run's status as an Environment component state. */
export function runState(run) {
  if (run?.status !== "completed") return "starting";
  if (PASSED.has(run.conclusion)) return "oneshot-ok";
  if (FAILED.has(run.conclusion)) return "oneshot-failed";
  // cancelled, skipped, neutral, stale, action_required: nothing failed,
  // nothing passed either.
  return "stopped-idle";
}

/** "4m 12s", "1h 03m", "35s". */
export function formatDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return null;
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, "0")}m`;
}

/** How long a run took (or has been running, at `now`). */
export function runDuration(run, now) {
  const start = Date.parse(run?.run_started_at ?? run?.created_at ?? "");
  if (!Number.isFinite(start)) return null;
  const end = run.status === "completed" ? Date.parse(run.updated_at ?? "") : now;
  return formatDuration((Number.isFinite(end) ? end : now) - start);
}

/** "2026-03-01 09:00 UTC", or null. */
export function utcText(iso) {
  const t = Date.parse(iso ?? "");
  if (!Number.isFinite(t)) return null;
  return `${new Date(t).toISOString().slice(0, 16).replace("T", " ")} UTC`;
}

const text = (v, max = 200) => (typeof v === "string" ? v.replace(/[\u0000-\u001f\u007f]/g, " ").trim().slice(0, max) : "");

/** The row id of a workflow on a branch: stable from one run to the next. */
export function componentId(repo, run, branch) {
  const wf = runId(run.workflow_id) ?? text(run.name, 80);
  return `${repo}:${wf}:${branch}`;
}

/** The names of a run's failing jobs, from the jobs endpoint's answer. */
export function failingJobs(jobsBody) {
  const jobs = Array.isArray(jobsBody?.jobs) ? jobsBody.jobs : [];
  return jobs
    .filter((j) => j && FAILED.has(j.conclusion) && runId(j.id))
    .map((j) => ({ id: runId(j.id), name: text(j.name, 120) || "a job" }));
}

/**
 * One run as an Environment component. `pr` is my open pull request on
 * this branch (`{number}`) or null for the default branch; `failing` the
 * run's failing jobs when known. Links are built from the checked
 * repository and ids, never taken from the answer, so they always open on
 * github.com.
 */
export function toComponent(run, { repo, branch, pr = null, failing = [], rerun = true, now }) {
  const id = runId(run.id);
  const name = text(run.name, 120) || text(run.path, 120) || "workflow";
  const state = runState(run);
  const runUrl = `https://github.com/${repo}/actions/runs/${id}`;
  const where = pr ? `PR #${pr.number}` : branch;
  const started = utcText(run.run_started_at ?? run.created_at);
  const sha = typeof run.head_sha === "string" && /^[0-9a-f]{7,40}$/.test(run.head_sha) ? run.head_sha.slice(0, 7) : null;
  const attempt = Number.isSafeInteger(run.run_attempt) && run.run_attempt > 1 ? run.run_attempt : null;
  const duration = runDuration(run, now);
  const conclusion = run.status === "completed" ? text(run.conclusion, 40) || "done" : text(run.status, 40) || "running";
  const failed = runFailed(run);
  const hint = [
    branch,
    text(run.event, 40),
    started && `started ${started}`,
    failing.length ? `failed in ${failing.map((j) => j.name).join(", ")}` : null,
  ].filter(Boolean).join(" · ");
  const links = [{ label: "Run", url: runUrl }];
  for (const j of failing.slice(0, 3)) links.push({ label: `Failing job: ${j.name}`, url: `${runUrl}/job/${j.id}` });
  const badges = [];
  if (pr) badges.push({ text: `PR #${pr.number}`, tone: "info" });
  if (state === "stopped-idle") badges.push({ text: conclusion, tone: "muted" });
  if (attempt) badges.push({ text: `attempt ${attempt}`, tone: "muted" });
  const rows = [
    { label: "Workflow", value: name },
    { label: "Branch", value: branch },
    ...(pr ? [{ label: "Pull request", value: `#${pr.number}`, links: [{ label: `PR #${pr.number}`, url: `https://github.com/${repo}/pull/${pr.number}` }] }] : []),
    { label: "Status", value: conclusion, tone: state === "oneshot-ok" ? "ok" : state === "oneshot-failed" ? "bad" : state === "starting" ? "warn" : "muted" },
    ...(started ? [{ label: "Started", value: started }] : []),
    ...(duration ? [{ label: "Duration", value: duration }] : []),
    ...(sha ? [{ label: "Commit", value: sha }] : []),
    ...(text(run.event) ? [{ label: "Event", value: text(run.event, 40) }] : []),
    ...(failing.length ? [{ label: "Failing jobs", value: failing.map((j) => j.name).join(", "), tone: "bad" }] : []),
  ];
  const actions = failed && rerun
    ? [{
      kind: "endpoint", id: "rerun-failed", label: "Re-run failed jobs", mutates: true,
      confirm: `Re-run the failed jobs of ${name} on ${where} in ${repo}?`,
    }]
    : [];
  return {
    id: componentId(repo, run, branch),
    group: repo,
    label: `${name} · ${where}`,
    kind: "oneshot",
    state,
    uptime: duration,
    exitCode: null,
    hint,
    links,
    badges,
    sections: [{ id: "run", title: "Run", rows }],
    actions,
    // Kept for the source's own use (the re-run action looks the run up by
    // the row's id); not part of the wire shape the app reads.
    run: { repo, id },
  };
}

/**
 * The Environment answer from the fetched runs: `perRepo` is
 * `[{repo, defaultBranch, branches: [{branch, pr, runs}], failing: Map(runId -> jobs)}]`.
 */
export function environmentBody({ perRepo, errors = [], notices = [], asOf, now, rerun = true }) {
  const groups = [];
  const components = [];
  let cut = 0;
  for (const r of perRepo) {
    groups.push({ id: r.repo, label: r.repo });
    for (const b of r.branches) {
      for (const run of latestPerWorkflow(b.runs)) {
        const c = toComponent(run, {
          repo: r.repo, branch: b.branch, pr: b.pr, now, rerun,
          failing: r.failing?.get(runId(run.id)) ?? [],
        });
        if (components.length >= MAX_ROWS) { cut++; continue; }
        components.push(c);
      }
    }
  }
  if (cut) notices = [...notices, `showing ${MAX_ROWS} of ${MAX_ROWS + cut} workflow runs`];
  const watched = perRepo.map((r) => `${r.repo} (${[r.defaultBranch, ...r.branches.filter((b) => b.pr).map((b) => `PR #${b.pr.number}`)].filter(Boolean).join(", ")})`);
  return {
    freshness: {
      asOf,
      ...(errors.length ? { errors } : {}),
      ...(notices.length ? { notices } : {}),
    },
    title: "GitHub CI",
    actions: [{ kind: "endpoint", id: "refresh", label: "Refresh", mutates: false }],
    groups,
    components,
    facts: [{
      id: "watching",
      title: "Watching",
      kind: "meta",
      rows: watched.length
        ? [{ label: "Workflow runs", value: watched.join("; ") }]
        : [{ label: "Workflow runs", value: "no repository: no open pull request or assigned issue, and none named in CHAPPA_GITHUB_CI_REPOS" }],
    }],
  };
}

/** The wire shape: the source's private `run` field dropped. */
export function wire(body) {
  return { ...body, components: body.components.map(({ run: _run, ...c }) => c) };
}
