// The Forgejo source's pure parts: the settings, the address rules and the
// mapping of issues and pull requests.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { isPrivateAddress, parseRepos, parseServer, parseStatusLabels } from "../forgejo/config.mjs";
import { privateLookup } from "../forgejo/api.mjs";
import { bucketFor, closesIssues, dueBadge, issueStatus, mapChecks, readReviews, toPr, toWorkItem } from "../forgejo/map.mjs";

const server = parseServer("https://forge.example.test/git/");
const NOW = Date.parse("2026-01-10T00:00:00Z");

test("the forgejo source's identity helper is the shared one, byte for byte", () => {
  const read = (p) => readFileSync(new URL(p, import.meta.url), "utf8");
  assert.equal(read("../forgejo/identity.mjs"), read("../lib/identity.mjs"));
});

test("a server address keeps its path and port, and never holds credentials", () => {
  assert.deepEqual(server, { origin: "https://forge.example.test", base: "https://forge.example.test/git", host: "forge.example.test", plain: false, exposed: false });
  assert.deepEqual(parseServer("http://192.168.1.20:3000"), { origin: "http://192.168.1.20:3000", base: "http://192.168.1.20:3000", host: "192.168.1.20:3000", plain: true, exposed: true });
  assert.equal(parseServer("http://localhost:3000").exposed, false);
  assert.equal(parseServer("http://[::1]:3000").exposed, false);
  for (const bad of ["", undefined, "forge.example.test", "ftp://forge.example.test", "https://me:hunter2@forge.example.test", "https://forge.example.test/?x=1"]) {
    assert.throws(() => parseServer(bad), (e) => !e.message.includes("hunter2"), String(bad));
  }
});

test("plain http is accepted only for a private address", async () => {
  for (const ip of ["10.0.0.1", "172.16.0.1", "172.31.255.254", "192.168.1.20", "127.0.0.1", "::1", "fd00::1", "::ffff:192.168.1.20"]) assert.ok(isPrivateAddress(ip), ip);
  for (const ip of ["192.0.2.7", "172.15.0.1", "172.32.0.1", "192.169.0.1", "169.254.169.254", "0.0.0.0", "100.64.0.1", "2001:db8::1", "fe80::1", "::ffff:192.0.2.7", "", "x"]) assert.ok(!isPrivateAddress(ip), ip);
  assert.throws(() => parseServer("http://192.0.2.7:3000"), /use https/);
  // A name is judged by every address it resolves to, at each connection.
  const ask = (addresses) => new Promise((ok) => privateLookup((_h, _o, cb) => cb(null, addresses.map((address) => ({ address, family: 4 }))))("forge.example.test", { all: true }, (e, found) => ok(e?.code ?? found.length)));
  assert.equal(await ask(["192.168.1.20", "10.0.0.2"]), 2);
  assert.equal(await ask(["192.168.1.20", "192.0.2.7"]), "ENOTPRIVATE");
  assert.equal(await ask([]), "ENOTPRIVATE");
});

test("repositories and status labels are read strictly, and what is left out is named", () => {
  assert.deepEqual(parseRepos("owner/app, owner/lib Owner/App ../x a/b/c owner/..").repos, ["owner/app", "owner/lib"]);
  assert.deepEqual(parseRepos("../x owner/..").refused, ["../x", "owner/.."]);
  assert.deepEqual(parseStatusLabels("Ready for QA=done, waiting=todo, wip, x=soon"), {
    statuses: [{ name: "ready for qa", category: "done" }, { name: "waiting", category: "todo" }, { name: "wip", category: "doing" }],
    refused: ["x=soon"],
  });
});

test("an issue's status is its first status label, else its open pull request, else open", () => {
  const { statuses } = parseStatusLabels(undefined);
  assert.deepEqual(issueStatus(["bug", "in progress", "Blocked"], statuses, []), { label: "Blocked", category: "doing" });
  assert.deepEqual(issueStatus(["status/In-Review"], statuses, []), { label: "In-Review", category: "doing" });
  assert.deepEqual(issueStatus(["bug"], statuses, [{}]), { label: "In progress", category: "doing" });
  assert.deepEqual(issueStatus([], statuses, []), { label: "Open", category: "todo" });
});

test("a due date says when it is late or near", () => {
  assert.equal(dueBadge("2026-01-09T23:59:59Z", NOW).text, "overdue 2026-01-09");
  assert.equal(dueBadge("2026-01-11T00:00:00Z", NOW).tone, "warn");
  assert.equal(dueBadge("2026-01-12T00:00:00Z", NOW).tone, "muted");
  assert.equal(dueBadge(null, NOW), null);
  assert.equal(dueBadge("0001-01-01T00:00:00Z", NOW), null);
});

test("a pull request is for the issues it closes or is named after, not the ones it mentions", () => {
  const of = (title, body, ref) => closesIssues({ title, body, head: { ref } }, "owner/app", server);
  assert.deepEqual(of("Fix login (fixes #12)", "see #13, resolves: other/lib#4", "topic"), ["owner/app#12", "other/lib#4"]);
  assert.deepEqual(of("x", "closes https://forge.example.test/git/owner/lib/issues/7", "topic"), ["owner/lib#7"]);
  assert.deepEqual(of("x", "closes https://elsewhere.example.test/git/owner/lib/issues/7", "topic"), []);
  assert.deepEqual(of("x", "", "fix/15-login"), ["owner/app#15"]);
  assert.deepEqual(of("x", "", "issue-16"), ["owner/app#16"]);
  assert.deepEqual(of("prefixes #9", "", "v2"), []);
});

test("checks take the newest entry of each name", () => {
  assert.deepEqual(mapChecks(null), { state: "none", failing: [], pending: [] });
  assert.deepEqual(mapChecks({ statuses: [{ context: "a", status: "success" }, { context: "a", status: "failure" }] }), { state: "passing", failing: [], pending: [] });
  assert.deepEqual(mapChecks({ statuses: [{ context: "a", status: "error" }, { context: "b", status: "pending" }] }), { state: "failing", failing: ["a"], pending: ["b"] });
});

test("a vote is the latest one not dismissed; a comment is none", () => {
  const u = (login) => ({ login });
  const r = readReviews({ requested_reviewers: [u("kim")] }, [
    { id: 3, user: u("sam"), state: "COMMENT", submitted_at: "2026-01-03T00:00:00Z" },
    { id: 2, user: u("sam"), state: "APPROVED", submitted_at: "2026-01-02T00:00:00Z" },
    { id: 1, user: u("sam"), state: "REQUEST_CHANGES", submitted_at: "2026-01-01T00:00:00Z" },
    { id: 4, user: u("lee"), state: "APPROVED", dismissed: true, submitted_at: "2026-01-04T00:00:00Z" },
    { id: 5, user: u("me"), state: "COMMENT", submitted_at: "2026-01-04T00:00:00Z" },
  ], "Me");
  assert.deepEqual(r.approvedBy, ["sam"]);
  assert.deepEqual(r.rejectedBy, []);
  assert.deepEqual(r.waitingOn, ["kim"]);
  assert.equal(r.commented, true);
  assert.equal(r.vote, "none");
});

test("checks that could not be read never make a pull request ready", () => {
  const r = { approvedBy: ["sam"], rejectedBy: [], waitingOn: [], teams: [], vote: "none" };
  assert.equal(bucketFor({ mine: true, checks: null, r }).bucket, "waiting");
  assert.equal(bucketFor({ mine: true, checks: { state: "none", failing: [], pending: [] }, r }).bucket, "ready");
});

test("links are built from the configured server, never taken from the answer", () => {
  const ctx = { repo: "owner/app", viewer: "me", server, statuses: [], now: NOW };
  const issue = toWorkItem({ number: 5, title: "x", html_url: "https://elsewhere.example.test/evil", url: "https://elsewhere.example.test/evil" }, ctx);
  const pr = toPr({ number: 6, title: "y", html_url: "https://elsewhere.example.test/evil", user: { login: "me" } }, { ...ctx, reviews: [], status: {} });
  assert.equal(issue.url, "https://forge.example.test/git/owner/app/issues/5");
  assert.equal(pr.url, "https://forge.example.test/git/owner/app/pulls/6");
  assert.ok(!JSON.stringify([issue, pr]).includes("elsewhere"));
  assert.equal(toWorkItem({ number: 5, pull_request: {} }, ctx), null, "a pull request is no issue");
});
