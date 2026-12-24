// Pure mapping from the Forgejo / Gitea API's issues and pull requests to
// the app's WorkItem and Pr shapes. No I/O and no clock. Links are built
// from the configured server, a checked repository name and a number, never
// copied from an answer (a server behind another address reports links to
// an address the person did not trust).
import { labelKey } from "./config.mjs";

export const FORGE = "forgejo";
const DAY_MS = 24 * 60 * 60 * 1000;
/** Only the start of a long description is searched for issue references. */
const BODY_CAP = 64 * 1024;

const lower = (s) => (typeof s === "string" ? s.toLowerCase() : "");
const list = (v) => (Array.isArray(v) ? v.filter(Boolean) : []);
const text = (v) => (typeof v === "string" && v.trim() !== "" ? v.trim() : null);
const plural = (n, one) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** `https://<server>/owner/repo/<rest>`. */
export function webUrl(server, repo, ...rest) {
  return [server.base, ...repo.split("/").map(encodeURIComponent), ...rest.map((r) => encodeURIComponent(String(r)))].join("/");
}

/** A date the API sends, as ISO UTC; its "never" values are null. */
export function utc(value) {
  const ms = Date.parse(value ?? "");
  return Number.isFinite(ms) && ms > 0 ? new Date(ms).toISOString() : null;
}

function person(user, viewer) {
  const login = text(user?.login) ?? text(user?.username) ?? "ghost";
  return { id: login, name: text(user?.full_name) ?? login, ...(lower(login) === lower(viewer) ? { isMe: true } : {}) };
}

export const issueKey = (repo, number) => `${repo}#${number}`;

/** A draft: the flag, or the title prefix the server treats the same. */
export const isDraft = (pull) => pull.draft === true || /^\s*(\[wip\]|wip:)/i.test(pull.title ?? "");

/**
 * The issues a pull request is for, as lowercase keys: named after a
 * closing word ("fixes #12", "closes owner/repo#12", or an issue's address
 * on this server), or by its branch ("12-fix-login", "fix/12-login",
 * "issue-12"). An issue only mentioned is not one of them.
 */
export function closesIssues(pull, repo, server) {
  const keys = new Set();
  const add = (r, n) => { if (Number(n) > 0) keys.add(lower(issueKey(r, Number(n)))); };
  const words = `${pull.title ?? ""}\n${String(pull.body ?? "").slice(0, BODY_CAP)}`;
  for (const m of words.matchAll(/\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?):?[ \t]+(\S{1,400})/gi)) {
    const ref = m[1];
    const short = /^([\w.-]+\/[\w.-]+)?#(\d{1,9})\b/.exec(ref);
    if (short) { add(short[1] ?? repo, short[2]); continue; }
    if (!lower(ref).startsWith(`${lower(server.base)}/`)) continue;
    const long = /^([\w.-]+\/[\w.-]+)\/issues\/(\d{1,9})\b/.exec(ref.slice(server.base.length + 1));
    if (long) add(long[1], long[2]);
  }
  const branch = String(pull.head?.ref ?? "");
  for (const m of branch.matchAll(/(?:^|\/)(\d{1,9})(?=-|_|$)/g)) add(repo, m[1]);
  for (const m of branch.matchAll(/(?:^|[/_-])issues?[-_/]?(\d{1,9})\b/gi)) add(repo, m[1]);
  return [...keys];
}

/** An open pull request as a work item's linked one. */
export function linkOf(pull, repo, server) {
  return { forge: FORGE, repo, number: `#${pull.number}`, url: webUrl(server, repo, "pulls", pull.number), status: isDraft(pull) ? "draft" : "open" };
}

/**
 * The status of an open issue: the first configured status label it
 * carries, else "In progress" while a linked pull request is open, else
 * "Open".
 */
export function issueStatus(labels, statuses, linked) {
  for (const s of statuses) {
    const label = labels.find((l) => labelKey(l) === s.name || labelKey(l.slice(l.lastIndexOf("/") + 1)) === s.name);
    if (label) return { label: label.slice(label.lastIndexOf("/") + 1).trim(), category: s.category };
  }
  return linked.length ? { label: "In progress", category: "doing" } : { label: "Open", category: "todo" };
}

/** The due date as a chip: late, within two days, or later. */
export function dueBadge(due, now) {
  const iso = utc(due);
  if (!iso) return null;
  const left = Date.parse(iso) - now;
  const tone = left < 0 ? "bad" : left < 2 * DAY_MS ? "warn" : "muted";
  return { text: `${left < 0 ? "overdue" : "due"} ${iso.slice(0, 10)}`, tone, title: "Due date" };
}

/** One open issue as a Work item, or null for an entry that is not one. */
export function toWorkItem(issue, { repo, viewer, server, statuses, linked = [], now }) {
  if (!repo || !Number.isInteger(issue?.number) || issue.pull_request) return null;
  const labels = list(issue.labels).map((l) => text(l.name)).filter(Boolean);
  const people = [...list(issue.assignees), ...(issue.assignee ? [issue.assignee] : [])];
  const url = webUrl(server, repo, "issues", issue.number);
  const milestone = text(issue.milestone?.title);
  const badges = [dueBadge(issue.due_date, now), milestone && { text: milestone, tone: "info", title: "Milestone" }].filter(Boolean);
  return {
    key: issueKey(repo, issue.number),
    title: text(issue.title),
    type: "issue",
    status: issueStatus(labels, statuses, linked),
    url,
    assignedToMe: people.some((p) => lower(p.login) === lower(viewer)),
    labels,
    created: utc(issue.created_at),
    reporter: issue.user ? person(issue.user, viewer) : null,
    lastTouchedUtc: utc(issue.updated_at),
    prs: linked,
    ...(badges.length ? { badges } : {}),
    actions: [{ kind: "link", id: "open", label: "Open in the browser", url }],
  };
}

const STATUS_FAILED = new Set(["failure", "error"]);
const STATUS_PASSED = new Set(["success", "warning", "skipped"]);

/** The head commit's combined status as `checks`. */
export function mapChecks(combined) {
  const seen = new Map();
  // The newest entry of a check comes first; `status` in both products,
  // `state` in answers shaped like other forges'.
  for (const s of list(combined?.statuses)) {
    const name = text(s.context) ?? "status";
    if (!seen.has(name)) seen.set(name, lower(s.status ?? s.state));
  }
  const names = (test) => [...seen].filter(([, v]) => test(v)).map(([n]) => n);
  const failing = names((v) => STATUS_FAILED.has(v));
  const pending = names((v) => !STATUS_FAILED.has(v) && !STATUS_PASSED.has(v));
  const state = seen.size === 0 ? "none" : failing.length ? "failing" : pending.length ? "pending" : "passing";
  return { state, failing, pending };
}

/**
 * The reviewers and what they said. Each person's vote is their latest
 * approval or change request that was not dismissed; a comment is not a
 * vote. Someone asked for a review and not done yet is `required`: these
 * servers ask people by name.
 */
export function readReviews(pull, reviews, viewer) {
  const people = new Map();
  const teams = new Map();
  const waiting = new Set();
  let commented = false;
  const entry = (user) => {
    const p = person(user, viewer);
    const id = lower(p.id);
    if (!people.has(id)) people.set(id, { ...p, vote: "none" });
    return people.get(id);
  };
  const team = (t) => { const name = text(t?.name); if (name) teams.set(lower(name), { id: name, name, isGroup: true, vote: "none" }); };
  const inOrder = [...list(reviews)].sort((a, b) => (Date.parse(a.submitted_at ?? "") || 0) - (Date.parse(b.submitted_at ?? "") || 0) || (a.id ?? 0) - (b.id ?? 0));
  for (const r of inOrder) {
    if (r.state === "REQUEST_REVIEW" && !r.dismissed) {
      if (r.team) team(r.team);
      else if (r.user) waiting.add(lower(entry(r.user).id));
      continue;
    }
    if (!r.user || r.state === "PENDING") continue;
    const mine = lower(r.user.login) === lower(viewer);
    if (r.state === "COMMENT") { commented ||= mine; if (!mine) entry(r.user); continue; }
    if (r.dismissed) continue;
    if (r.state === "APPROVED") entry(r.user).vote = "approved";
    else if (r.state === "REQUEST_CHANGES") entry(r.user).vote = "rejected";
  }
  for (const u of list(pull.requested_reviewers)) waiting.add(lower(entry(u).id));
  for (const t of list(pull.requested_reviewers_teams)) team(t);
  for (const id of waiting) people.get(id).required = true;
  const me = people.get(lower(viewer));
  const others = [...people.values()].filter((p) => !p.isMe);
  return {
    reviewers: [...others, ...teams.values()],
    teams: [...teams.values()].map((t) => t.name),
    asked: me?.required === true,
    vote: me?.vote ?? "none",
    commented,
    approvedBy: others.filter((p) => p.vote === "approved").map((p) => p.name),
    rejectedBy: others.filter((p) => p.vote === "rejected").map((p) => p.name),
    waitingOn: [...others.filter((p) => p.required).map((p) => p.name), ...[...teams.values()].map((t) => t.name)],
  };
}

/** The bucket and the reasons of one open pull request. */
export function bucketFor({ mine, draft, checks, conflicts, target, viaTeam, r }) {
  const failing = checks?.failing ?? [];
  const pending = checks?.pending ?? [];
  if (mine) {
    const blockers = [];
    if (failing.length) blockers.push(`${plural(failing.length, "failing check")}: ${failing.join(", ")}`);
    if (r.rejectedBy.length) blockers.push(`changes requested by ${r.rejectedBy.join(", ")}`);
    if (conflicts) blockers.push(`conflicts with ${target}`);
    if (draft) return { bucket: "draft", reasons: ["still a draft", ...blockers] };
    if (blockers.length) return { bucket: "action", reasons: blockers };
    // `checks` is null when they could not be read: not known to be green.
    if (r.approvedBy.length && checks && !pending.length) {
      return { bucket: "ready", reasons: [`approved by ${r.approvedBy.join(", ")}, ${checks.state === "none" ? "no checks" : "checks passing"}`] };
    }
    const waits = [];
    if (r.waitingOn.length) waits.push(`waiting on ${r.waitingOn.join(", ")}`);
    if (pending.length) waits.push(`${plural(pending.length, "pending check")}: ${pending.join(", ")}`);
    if (!checks) waits.push("its checks could not be read");
    if (!waits.length) waits.push("no approving review yet");
    return { bucket: "waiting", reasons: waits };
  }
  const voted = r.vote !== "none";
  if (r.asked) return { bucket: "vote", reasons: [voted ? "your review is requested again" : "your review is requested", ...(draft ? ["still a draft"] : [])] };
  if (voted) return { bucket: "voted", reasons: [r.vote === "approved" ? "you approved" : "you requested changes"] };
  if (r.commented) return { bucket: "mythreads", reasons: ["you commented"] };
  if (viaTeam && r.teams.length) return { bucket: "group", reasons: [`review requested from ${r.teams.join(", ")}`] };
  return { bucket: "listed", reasons: [] };
}

/**
 * One open pull request as a Pr. `reviews` and `status` are the API's
 * answers (null: could not be read); `requested`: the server lists it
 * under "review requested" of the viewer.
 */
export function toPr(pull, { repo, viewer, server, reviews, status, requested = false }) {
  if (!repo || !Number.isInteger(pull?.number)) return null;
  const mine = lower(pull.user?.login) === lower(viewer);
  const draft = isDraft(pull);
  const target = text(pull.base?.ref) ?? "the base branch";
  const checks = status === null ? null : mapChecks(status);
  // A draft is never "mergeable" to these servers, so for one the flag says
  // nothing about conflicts.
  const mergeable = pull.mergeable === true ? "yes" : pull.mergeable === false && !draft ? "conflicts" : "unknown";
  const r = readReviews(pull, reviews, viewer);
  const { bucket, reasons } = bucketFor({ mine, draft, checks, conflicts: mergeable === "conflicts", target, viaTeam: requested, r });
  const url = webUrl(server, repo, "pulls", pull.number);
  return {
    forge: FORGE,
    repo,
    project: null,
    number: `#${pull.number}`,
    url,
    title: text(pull.title) ?? `#${pull.number}`,
    author: person(pull.user, viewer),
    ...(text(pull.head?.ref) ? { sourceBranch: pull.head.ref } : {}),
    ...(text(pull.base?.ref) ? { targetBranch: pull.base.ref } : {}),
    state: draft ? "draft" : "open",
    closedUtc: null,
    created: utc(pull.created_at),
    lastTouchedUtc: utc(pull.updated_at),
    role: mine ? "mine" : "reviewing",
    bucket,
    reasons,
    me: mine ? null : { required: r.asked, vote: r.vote },
    reviewers: r.reviewers,
    checks,
    threads: null,
    mergeable,
    actions: [
      { kind: "link", id: "open", label: "Open in the browser", url },
      { kind: "link", id: "files", label: "Files changed", url: `${url}/files` },
      { kind: "endpoint", id: "refresh", label: "Refresh now", mutates: false },
    ],
  };
}
