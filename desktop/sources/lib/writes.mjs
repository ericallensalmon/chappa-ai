// Writes to a forge: open a pull request (draft or ready), post review
// comments, reply to a thread. Dependency-free.
//
// The app knows exactly these three operations and calls one only for the
// person at the app, after it showed them the preview and they confirmed
// it. Each is a fixed endpoint in the source's manifest (`writes`), marked
// as mutating, naming the credential broker service its call goes through.
// The forge call goes over the app's link to that service, never with a
// login or token of the source's own: the service's rules decide the call
// (allow exactly these, deny any merge), the broker's audit log records it,
// and the token stays in the app. A write waits while the forge's
// rate-limit hold stands, as reads do (up to WRITE_WAIT_MAX_MS: the app
// does not wait longer for an answer).
//
// No merge operation exists here, and no review that approves or asks for
// changes: a review is always a comment.
//
// The same file is lib/writes.mjs and forgejo/writes.mjs (that folder is
// self-contained); a test keeps the two copies the same.
import http from "node:http";
import { clock, limitOf } from "./limits.mjs";

export const WRITE_OPS = ["open-pr", "review-comments", "reply"];
/** The longest a write waits for a rate-limit hold to end. */
export const WRITE_WAIT_MAX_MS = 15_000;
export const MAX_TEXT = 60_000;
export const MAX_TITLE = 256;
export const MAX_COMMENTS = 50;
const MAX_REPLY_BYTES = 1024 * 1024;

/** The manifest's `writes`: each operation at its own path, through `service`. */
export function writeEndpoints(service) {
  return WRITE_OPS.map((op) => ({ op, path: `/api/writes/${op}`, mutates: true, service }));
}

/** The op of a write path (`/api/writes/<op>`), or null. */
export function writeOpOf(pathname) {
  const m = /^\/api\/writes\/([a-z-]+)$/.exec(pathname);
  return m && WRITE_OPS.includes(m[1]) ? m[1] : null;
}

/** The app's link to its broker (CHAPPA_BROKER_ADDR / CHAPPA_BROKER_SECRET), or null. */
export function writeLinkFromEnv(env) {
  const addr = env.CHAPPA_BROKER_ADDR;
  const secret = env.CHAPPA_BROKER_SECRET;
  if (!addr && !secret) return null;
  if (!/^(127\.0\.0\.1|\[::1\]|localhost):(\d{1,5})$/.test(String(addr ?? ""))) throw new Error("CHAPPA_BROKER_ADDR must be a loopback address (127.0.0.1:<port>)");
  if (!/^[0-9a-f]{64}$/.test(String(secret ?? ""))) throw new Error("CHAPPA_BROKER_SECRET must be 64 hex characters");
  return { addr, secret };
}

/** A refusal fit to answer the app with. */
export class WriteError extends Error {
  constructor(status, kind, message) { super(message); this.status = status; this.kind = kind; }
}
const bad = (message) => new WriteError(422, "bad-write", message);

const REPO = /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/;
export const validRepo = (r) => typeof r === "string" && REPO.test(r) && !r.split("/").some((p) => p === "." || p === "..");
export const validBranch = (b) => typeof b === "string" && b.length > 0 && b.length <= 200
  && /^[A-Za-z0-9._/+=@-]+$/.test(b) && !/^[-/]/.test(b) && !/[/.]$/.test(b) && !b.includes("..") && !b.includes("//");
const positive = (n) => Number.isSafeInteger(n) && n > 0 && n <= 1e12;

function text(what, t, cap) {
  if (typeof t !== "string" || t.trim() === "") throw bad(`${what} is empty`);
  if (Buffer.byteLength(t) > cap) throw bad(`${what} is longer than ${cap} bytes`);
  if (t.includes("\0")) throw bad(`${what} holds a NUL character`);
  return t;
}

function filePath(p) {
  if (typeof p !== "string" || p === "" || p.length > 1000 || p.startsWith("/") || /[\x00-\x1f\x7f]/.test(p)) {
    throw bad("a comment's path is not a file path in the repository");
  }
  return p;
}

function side(s) {
  if (s !== "left" && s !== "right") throw bad("a comment's side is left or right");
  return s;
}

/**
 * The write the app asked for, checked again here (the app checked it
 * before sending): `{ repo, ... }` per op, nothing else kept.
 */
export function parseWrite(op, w) {
  if (!w || typeof w !== "object" || Array.isArray(w)) throw bad("no write");
  if (!validRepo(w.repo)) throw bad("the repository must be owner/repo");
  if (op === "open-pr") {
    if (!validBranch(w.head) || !validBranch(w.base)) throw bad("the head and base must be branch names");
    if (w.head === w.base) throw bad("the head and base are the same branch");
    const title = text("the title", w.title, MAX_TITLE);
    if (/[\r\n]/.test(title)) throw bad("the title is one line");
    const body = w.body ?? "";
    if (typeof body !== "string" || Buffer.byteLength(body) > MAX_TEXT) throw bad("the body is not text of at most 60000 bytes");
    if (typeof w.draft !== "boolean") throw bad("say whether the pull request is a draft");
    return { repo: w.repo, head: w.head, base: w.base, title, body, draft: w.draft };
  }
  if (!positive(w.number)) throw bad("the pull request number must be positive");
  if (op === "review-comments") {
    const comments = Array.isArray(w.comments) ? w.comments : null;
    if (!comments) throw bad("`comments` must be a list");
    if (comments.length > MAX_COMMENTS) throw bad(`at most ${MAX_COMMENTS} comments go in one review`);
    const body = w.body === null || w.body === undefined ? null : text("the review summary", w.body, MAX_TEXT);
    if (!body && comments.length === 0) throw bad("a review needs a summary or at least one comment");
    return {
      repo: w.repo, number: w.number, body,
      comments: comments.map((c) => {
        if (!positive(c?.line)) throw bad("a line number must be positive");
        return { path: filePath(c.path), line: c.line, side: side(c.side), body: text("a comment", c.body, MAX_TEXT) };
      }),
    };
  }
  if (op === "reply") {
    const t = w.thread;
    let thread;
    if (t?.kind === "conversation") thread = { kind: "conversation" };
    else if (t?.kind === "line") {
      if (!positive(t.line)) throw bad("a line number must be positive");
      if (t.commentId !== null && t.commentId !== undefined && !positive(t.commentId)) throw bad("a thread's comment id must be positive");
      thread = { kind: "line", commentId: t.commentId ?? null, path: filePath(t.path), line: t.line, side: side(t.side) };
    } else throw bad("a reply's thread is a line thread or the conversation");
    return { repo: w.repo, number: w.number, thread, body: text("the reply", w.body, MAX_TEXT) };
  }
  throw new WriteError(404, "unknown-write", "not a write this source knows");
}

const repoPath = (repo) => repo.split("/").map(encodeURIComponent).join("/");

/**
 * The GitHub REST calls of a write, in order: `[{ method, path, body }]`
 * under the API base. A line comment needs the commit it is on, so
 * `headSha` (read through the same service first) is passed in. A review
 * is posted as separate comments, never as a review, which could approve.
 */
export function githubCalls(op, w, { headSha = null } = {}) {
  const base = `/repos/${repoPath(w.repo)}`;
  if (op === "open-pr") {
    return [{ method: "POST", path: `${base}/pulls`, body: { title: w.title, head: w.head, base: w.base, body: w.body, draft: w.draft } }];
  }
  const conversation = (body) => ({ method: "POST", path: `${base}/issues/${w.number}/comments`, body: { body } });
  if (op === "review-comments") {
    return [
      ...(w.body ? [conversation(w.body)] : []),
      ...w.comments.map((c) => ({
        method: "POST", path: `${base}/pulls/${w.number}/comments`,
        body: { body: c.body, commit_id: headSha, path: c.path, line: c.line, side: c.side === "left" ? "LEFT" : "RIGHT" },
      })),
    ];
  }
  if (w.thread.kind === "conversation") return [conversation(w.body)];
  if (!w.thread.commentId) throw bad("on GitHub a reply in a line thread names the thread's first comment (commentId)");
  return [{ method: "POST", path: `${base}/pulls/${w.number}/comments/${w.thread.commentId}/replies`, body: { body: w.body } }];
}

/**
 * The Forgejo / Gitea calls of a write (under the server's address, the
 * API at `/api/v1`). A draft is opened with the `WIP:` title prefix those
 * servers read as one. Line comments go in one comment review (event
 * `COMMENT`, never an approval); a reply in a line thread is a comment
 * review on the thread's line, which the server shows in that thread.
 */
export function forgejoCalls(op, w) {
  const base = `/api/v1/repos/${repoPath(w.repo)}`;
  const position = (c) => (c.side === "left" ? { old_position: c.line, new_position: 0 } : { new_position: c.line, old_position: 0 });
  if (op === "open-pr") {
    const title = w.draft && !/^(WIP:|\[WIP\])/i.test(w.title) ? `WIP: ${w.title}` : w.title;
    return [{ method: "POST", path: `${base}/pulls`, body: { title, head: w.head, base: w.base, body: w.body } }];
  }
  if (op === "review-comments") {
    return [{
      method: "POST", path: `${base}/pulls/${w.number}/reviews`,
      body: { event: "COMMENT", body: w.body ?? "", comments: w.comments.map((c) => ({ path: c.path, body: c.body, ...position(c) })) },
    }];
  }
  if (w.thread.kind === "conversation") return [{ method: "POST", path: `${base}/issues/${w.number}/comments`, body: { body: w.body } }];
  return [{
    method: "POST", path: `${base}/pulls/${w.number}/reviews`,
    body: { event: "COMMENT", body: "", comments: [{ path: w.thread.path, body: w.body, ...position(w.thread) }] },
  }];
}

/** What the person is shown before a write goes: a title, the forge call, the text posted. */
export function previewOf(op, w, calls, forge) {
  const where = `${w.repo}${w.number ? ` #${w.number}` : ""}`;
  const title = {
    "open-pr": `Open ${w.draft ? "a draft" : "a ready"} pull request ${w.head} → ${w.base} in ${w.repo} on ${forge}`,
    "review-comments": `Post ${w.comments?.length ?? 0} line comment${w.comments?.length === 1 ? "" : "s"}${w.body ? " and a summary" : ""} on ${where} on ${forge}`,
    reply: `Reply in ${w.thread?.kind === "line" ? `the thread on ${w.thread.path}:${w.thread.line}` : "the conversation"} of ${where} on ${forge}`,
  }[op];
  const call = calls.map((c) => `${c.method} ${c.path}`).join(", then ").slice(0, 500);
  let shown;
  if (op === "open-pr") shown = `${calls[0].body.title}\n\n${w.body}`;
  else if (op === "review-comments") shown = [...(w.body ? [w.body] : []), ...w.comments.map((c) => `${c.path}:${c.line} (${c.side})\n${c.body}`)].join("\n\n");
  else shown = w.body;
  return { title: title.replace(/[\r\n]/g, " ").slice(0, 300), call, text: shown };
}

/**
 * Who may write, and whether it was confirmed: the person at the app
 * (`X-Chappa-Actor: human:...`), or an automation run the app lets post on
 * its own under the person's key-approved grant (`automation:...`; the app
 * checks the grant, this only tells the two apart from an agent), and,
 * unless it is the preview, only with `confirmed: true`. An agent never
 * writes. Throws a WriteError otherwise.
 */
export function checkAsk(headers, body) {
  const actor = String(headers?.["x-chappa-actor"] ?? "");
  if (!actor.startsWith("human:") && !actor.startsWith("automation:")) throw new WriteError(403, "people-only", "Only a person posts to the forge from here");
  if (body?.preview === true) return "preview";
  if (body?.confirmed !== true) throw new WriteError(409, "not-confirmed", "Posting changes something on the forge: preview it and confirm it first");
  return "post";
}

const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));

/**
 * A turn through the rate-limit `hold` for a write: at once when it is
 * open, else after it ends when that is within `maxMs`; null when it
 * stands longer (nothing is sent then).
 */
export async function waitForHold(hold, { maxMs = WRITE_WAIT_MAX_MS, now = () => Date.now() } = {}) {
  const deadline = now() + maxMs;
  for (;;) {
    const turn = await hold.admit();
    if (turn) return turn;
    const until = hold.until();
    if (!until || until > deadline) return null;
    await sleep(Math.max(10, until - now()));
  }
}

/** One request over the app's link: `{ status, headers, text }`. */
function viaLink(link, service, call, timeoutMs) {
  const body = call.body === undefined ? null : JSON.stringify(call.body);
  return new Promise((ok, no) => {
    const req = http.request(`http://${link.addr}/service/${encodeURIComponent(service)}${call.path}`, {
      method: call.method,
      // Our own agent: nothing from the environment (a proxy) applies.
      agent: new http.Agent({ keepAlive: false }),
      headers: {
        authorization: `Bearer ${link.secret}`,
        accept: "application/json",
        ...(body === null ? {} : { "content-type": "application/json", "content-length": Buffer.byteLength(body) }),
      },
      signal: AbortSignal.timeout(timeoutMs),
    }, (res) => {
      const parts = [];
      let size = 0;
      res.on("data", (c) => {
        size += c.length;
        if (size > MAX_REPLY_BYTES) res.destroy(new Error("too large"));
        else parts.push(c);
      });
      res.on("end", () => ok({ status: res.statusCode, headers: res.headers, text: Buffer.concat(parts).toString("utf8") }));
      res.on("error", no);
    });
    req.on("error", no);
    if (body !== null) req.write(body);
    req.end();
  });
}

const parsed = (text) => { try { return JSON.parse(text); } catch { return null; } };

/**
 * Send `calls` in order through the broker `service` over `link`, each
 * through `hold` (waiting for it as above). The answer for the app:
 * `{ status, body }`, 200 `{ message, number? }` when every call went.
 * Nothing is retried. Before the first call goes a refusal says nothing
 * was posted; after one went, a failure says what was.
 */
export async function sendWrites({ link, service, hold, calls, timeoutMs = 20_000, onLimit = () => {}, what }) {
  let sent = 0;
  let number = null;
  const done = (n) => (n === 0 ? "nothing was posted" : `${n} of ${calls.length} posted before it`);
  for (const call of calls) {
    const turn = await waitForHold(hold);
    if (!turn) {
      return { status: 429, body: { kind: "rate-limited", message: `The forge is limiting requests for this account; ${done(sent)}. Try again after ${clock(hold.until() || Date.now())}`, retryUtc: new Date(hold.until() || Date.now()).toISOString() } };
    }
    let res;
    try { res = await viaLink(link, service, call, timeoutMs); } catch (e) {
      hold.done(turn);
      const sentMaybe = e?.code !== "ECONNREFUSED";
      return sentMaybe
        ? { status: 503, body: { kind: "uncertain", message: `No answer from the forge; ${sent === 0 ? "it" : "the last call"} may or may not have been posted` } }
        : { status: 502, body: { kind: "not-sent", message: `The app's link could not be reached; ${done(sent)}` } };
    }
    hold.done(turn);
    if (res.headers["x-chappa-broker"] === "refused") {
      const why = String(parsed(res.text)?.message ?? "").slice(0, 300);
      return { status: 403, body: { kind: "broker-refused", message: `The broker did not pass this on${why ? `: ${why}` : ""}; ${done(sent)}` } };
    }
    const limit = limitOf({ status: res.status, headers: res.headers });
    if (res.status < 200 || res.status > 299) {
      if (limit) { hold.note(limit); onLimit(); }
      const hint = res.status === 422 ? " (it did not accept it: a pull request for this branch may exist already, or a line is outside the diff)" : "";
      // Never the forge's own words, which may name the account.
      return { status: 502, body: { kind: "forge-refused", message: `The forge answered ${res.status}${hint}; ${done(sent)}` } };
    }
    if (turn === "probe") hold.cleared(); else hold.passed();
    const quiet = limitOf({ ok: true, headers: res.headers });
    if (quiet) hold.note(quiet);
    const answer = parsed(res.text);
    if (number === null && Number.isSafeInteger(answer?.number)) number = answer.number;
    sent++;
  }
  return { status: 200, body: { message: `Posted: ${what}`, ...(number === null ? {} : { number }) } };
}

/** Read the head commit of pull request `number` of `repo` through the service, for GitHub line comments. */
export async function githubHeadSha({ link, service, hold, repo, number, timeoutMs = 20_000 }) {
  const turn = await waitForHold(hold);
  if (!turn) throw new WriteError(429, "rate-limited", "The forge is limiting requests for this account; nothing was posted");
  let res;
  try { res = await viaLink(link, service, { method: "GET", path: `/repos/${repoPath(repo)}/pulls/${number}` }, timeoutMs); } finally { hold.done(turn); }
  const sha = parsed(res.text)?.head?.sha;
  if (res.status !== 200 || !/^[0-9a-f]{40}$/.test(String(sha ?? ""))) {
    throw new WriteError(502, "forge-refused", `The pull request could not be read (${res.status}); nothing was posted`);
  }
  return sha;
}

/**
 * Serve one write: `POST /api/writes/<op>` with `{ op, write, preview |
 * confirmed }`. `forge` is "github" or "forgejo"; `link` and `service`
 * are the app's link and the broker service the manifest names (null when
 * there is none: then nothing is posted).
 */
export async function serveWrite({ op, headers, body, forge, label, link, service, hold, timeoutMs, onLimit }) {
  try {
    if (!WRITE_OPS.includes(op) || body?.op !== op) throw new WriteError(404, "unknown-write", "not a write this source knows");
    const mode = checkAsk(headers, body);
    const w = parseWrite(op, body.write);
    const calls = forge === "github" ? githubCalls(op, w, { headSha: "<the pull request's head commit>" }) : forgejoCalls(op, w);
    if (mode === "preview") return { status: 200, body: { preview: previewOf(op, w, calls, label) } };
    if (!link || !service) throw new WriteError(409, "no-service", "Writes go through a credential broker service: declare one for this source");
    let real = calls;
    if (forge === "github" && op === "review-comments" && w.comments.length > 0) {
      const headSha = await githubHeadSha({ link, service, hold, repo: w.repo, number: w.number, timeoutMs });
      real = githubCalls(op, w, { headSha });
    }
    return await sendWrites({ link, service, hold, calls: real, timeoutMs, onLimit, what: previewOf(op, w, calls, label).title });
  } catch (e) {
    if (e instanceof WriteError) return { status: e.status, body: { kind: e.kind, message: e.message } };
    throw e;
  }
}
