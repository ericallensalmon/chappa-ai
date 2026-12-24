// What the Forgejo source is told: the server (and, without a credential
// broker service, the access token) from a settings file outside every
// repository, and the project's own choices (which repositories, which
// labels are a status), from the environment. Through a broker service the
// app holds the token and the file is not read at all (see link.mjs).
//
// The settings file is JSON: {"url": "https://forge.example.test",
// "token": "...", "ca": "-----BEGIN CERTIFICATE-----..."} (`ca` optional).
// It holds a credential, so a file other users can read is refused, and no
// message here ever quotes what is in it.
import { closeSync, fstatSync, openSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { isIP } from "node:net";
import { join } from "node:path";

export const DEFAULT_FILE = "~/.config/chappa/forgejo.json";
const MAX_BYTES = 64 * 1024;

/** `~/x` in the home folder; anything else as written. */
export function expandHome(path, home = homedir()) {
  return /^~[/\\]/.test(path) ? join(home, path.slice(2)) : path;
}

/**
 * An address on a private network (10/8, 172.16/12, 192.168/16, fc00::/7)
 * or this machine: the only ones plain http may go to. IPv4 written inside
 * IPv6 is judged as the IPv4 address it is.
 */
export function isPrivateAddress(ip) {
  const mapped = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/i.exec(ip);
  const v4 = mapped ? mapped[1] : ip;
  if (isIP(v4) === 4) {
    const [a, b] = v4.split(".").map(Number);
    return a === 127 || a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);
  }
  if (isIP(ip) !== 6) return false;
  return ip === "::1" || /^f[cd][0-9a-f]{2}:/i.test(ip);
}

const isLoopbackHost = (h) => h === "localhost" || h === "::1" || (isIP(h) === 4 && h.startsWith("127."));

/** The server from its address, or an Error fit to show. */
export function parseServer(text) {
  let u;
  try { u = new URL(String(text)); } catch { throw new Error("`url` is not a web address"); }
  if (u.protocol !== "https:" && u.protocol !== "http:") throw new Error("`url` must start with https:// (or http:// for a server on your own network)");
  if (u.username || u.password) throw new Error("`url` must not hold a user name or password; the access token goes under `token`");
  if (u.search || u.hash) throw new Error("`url` must be the server's plain address, without `?` or `#`");
  const hostname = u.hostname.replace(/^\[|\]$/g, "");
  const plain = u.protocol === "http:";
  if (plain && isIP(hostname) && !isPrivateAddress(hostname)) {
    throw new Error("plain http is only for a server on your own network; use https for this address");
  }
  return {
    origin: u.origin,
    /** Origin and path, without a trailing slash: a server may live under a path. */
    base: u.origin + u.pathname.replace(/\/+$/, ""),
    host: u.host,
    plain,
    /** The token leaves this machine unencrypted. */
    exposed: plain && !isLoopbackHost(hostname),
  };
}

/** Read and check the settings file at `path` (as written). */
export function readConfig(path, platform = process.platform) {
  const fail = (why) => new Error(`${path}: ${why}`);
  let fd;
  try {
    fd = openSync(expandHome(path), "r");
  } catch (e) {
    if (e?.code === "ENOENT") throw fail("this settings file does not exist; make it with the server's `url` and an access `token`");
    if (e?.code === "ERR_ACCESS_DENIED") throw fail(`the source may not read this file; add "fs_read:${path}" to its \`needs\``);
    throw fail(`cannot be read (${e?.code ?? "error"})`);
  }
  let text;
  try {
    // Asked of the open file, so what is checked is what is read.
    const st = fstatSync(fd);
    if (!st.isFile()) throw fail("not a file");
    // Windows has no mode bits: there the app checks the access list
    // before it starts a source that declares `fs_read:`.
    if (platform !== "win32" && (st.mode & 0o077) !== 0) {
      throw fail(`other users can read this file (mode ${(st.mode & 0o777).toString(8)}); make it yours alone (chmod 600) and replace the token`);
    }
    if (st.size > MAX_BYTES) throw fail("too large for a settings file");
    text = readFileSync(fd, "utf8");
  } finally {
    closeSync(fd);
  }
  let body;
  // The parser's own message quotes the text around the mistake, which can
  // be the token.
  try { body = JSON.parse(text.replace(/^\uFEFF/, "")); } catch { throw fail("not valid JSON"); }
  if (body === null || typeof body !== "object" || Array.isArray(body)) throw fail("must be a JSON object with `url` and `token`");
  let server;
  try { server = parseServer(body.url); } catch (e) { throw fail(e.message); }
  if (typeof body.token !== "string" || !/^[\x21\x23-\x5b\x5d-\x7e]{16,512}$/.test(body.token)) throw fail("`token` is missing or is not an access token (or keep the token in the app: declare the forge's credential broker service under the source's `needs`)");
  if (body.ca !== undefined && (typeof body.ca !== "string" || !body.ca.includes("-----BEGIN CERTIFICATE-----"))) {
    throw fail("`ca` must be a certificate in PEM text");
  }
  return { server, token: body.token, ca: body.ca };
}

/** A repository name that can become part of an API path. */
export function validRepo(name) {
  return typeof name === "string" && name.length <= 200 && /^[\w.-]+\/[\w.-]+$/.test(name) &&
    name.split("/").every((p) => p !== "." && p !== "..");
}

/** The repositories a project names (comma or space separated). */
export function parseRepos(text) {
  const repos = [];
  const refused = [];
  for (const word of String(text ?? "").split(/[\s,]+/).filter(Boolean)) {
    if (!validRepo(word)) refused.push(word);
    else if (!repos.some((r) => r.toLowerCase() === word.toLowerCase())) repos.push(word);
  }
  return { repos, refused };
}

/** Labels compare without case, and with `-` and `_` as spaces; a scoped
 *  label (`status/in progress`) also counts by its last part. */
export const labelKey = (name) => String(name).toLowerCase().replace(/[-_\s]+/g, " ").trim();

const CATEGORIES = new Set(["todo", "doing", "done"]);
export const DEFAULT_STATUS_LABELS = "blocked, in review, review, in progress, doing";

/**
 * Which labels are a work status, first match first: `name` or
 * `name=todo|doing|done` (doing when left out), comma separated.
 */
export function parseStatusLabels(text) {
  const out = [];
  const refused = [];
  for (const part of String(text ?? DEFAULT_STATUS_LABELS).split(",").map((p) => p.trim()).filter(Boolean)) {
    const at = part.lastIndexOf("=");
    const name = labelKey(at < 0 ? part : part.slice(0, at));
    const category = at < 0 ? "doing" : part.slice(at + 1).trim().toLowerCase();
    if (!name || !CATEGORIES.has(category)) refused.push(part);
    else out.push({ name, category });
  }
  return { statuses: out, refused };
}
