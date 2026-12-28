// The Forgejo / Gitea REST API (v1), read only.
//
// Through the app's credential broker (the documented way): every request
// goes to the app's loopback link with the launch's own secret, and the app
// adds the access token from the keychain and sends it to the service's
// host; this process never holds the token.
//
// From a settings file: the access token goes into one header of requests
// to the configured server and nowhere else: a redirect to any other
// scheme, host or port is refused, plain http connects only to an address
// on a private network, a certificate that does not verify is an error.
//
// Either way no message built here carries an answer's text or a header.
import http from "node:http";
import https from "node:https";
import { lookup as dnsLookup } from "node:dns";
import { isPrivateAddress } from "./config.mjs";
import { createHold, limitOf } from "./limits.mjs";

const MAX_BODY = 16 * 1024 * 1024;
const MAX_REDIRECTS = 3;
const MAX_AT_ONCE = 6;
export const PAGE_SIZE = 50;
const MAX_PAGES = 40;
const CACHE_MAX = 500;

/** A failure with a message fit to show as-is. `fatal`: the token itself
 *  is refused, so nothing shown before can be taken as still visible. */
export class ApiError extends Error {
  constructor(message, { status = 0, fatal = false, byApp = false, limited = false } = {}) {
    super(message);
    this.status = status;
    this.fatal = fatal;
    // The app refused it (its link), not the server.
    this.byApp = byApp;
    // The server refused it for asking too often (or the client held it
    // back until the time the server named).
    this.limited = limited;
  }
}

/**
 * A name lookup for plain http that hands over addresses only when every
 * one is on a private network. The connection goes to the addresses
 * checked here, so a name that later points elsewhere is caught at the
 * next connection.
 */
export function privateLookup(resolve = dnsLookup) {
  return (hostname, options, cb) => {
    resolve(hostname, { ...options, all: true }, (err, found) => {
      if (err) return cb(err);
      if (!found?.length || found.some((a) => !isPrivateAddress(a.address))) {
        return cb(Object.assign(new Error("not a private address"), { code: "ENOTPRIVATE" }));
      }
      return options?.all ? cb(null, found) : cb(null, found[0].address, found[0].family);
    });
  };
}

function networkMessage(e, host, seconds) {
  const code = String(e?.code ?? "");
  if (e?.name === "AbortError" || e?.name === "TimeoutError" || code === "ABORT_ERR") return `${host} did not answer within ${seconds} s`;
  if (code === "ENOTPRIVATE") return `plain http is only for a server on your own network, and ${host} is not on one; use https`;
  if (/CERT|SELF_SIGNED|VERIFY|ISSUER|ERR_TLS/.test(code)) {
    return `the certificate of ${host} is not trusted (${code}); put the certificate of its authority under \`ca\` in the settings file`;
  }
  if (code === "ECONNREFUSED") return `${host} refused the connection; is the server running?`;
  if (code === "ENOTFOUND" || code === "EAI_AGAIN") return `${host} could not be looked up`;
  return `${host} could not be reached${/^[A-Z0-9_]+$/.test(code) ? ` (${code})` : ""}`;
}

function statusError(status, what, link) {
  if (status === 401) {
    return new ApiError(link
      ? `the server refused the access token; make a new one and set it for the service \`${link.service}\` in Settings ▸ Credentials`
      : "the server refused the access token; make a new one and put it in the settings file", { status, fatal: true });
  }
  if (status === 403) return new ApiError(`${what}: not allowed; the access token needs read:issue and read:repository for this repository (and read:user to list across every repository)`, { status });
  if (status === 404) return new ApiError(`${what}: not found, or the access token cannot see it`, { status });
  return new ApiError(`${what}: the server answered ${status}`, { status });
}

/**
 * `{ get, pages, hold }` for the server of `config`. With `link` ({ base,
 * secret, service }: the app's link to the broker service), requests go
 * there with the link's secret instead, and `token` is not used.
 *
 * Once the server refuses a request for asking too often (429, or its
 * `retry-after`), every request is held until the time it names, or an
 * increasing backoff (`hold`, see limits.mjs); `onLimit` is called then.
 * An answer with an `ETag` or `Last-Modified` is asked for again
 * conditionally, and an unchanged one (304) is the last one again.
 */
export function createClient({ server, token, ca, link }, { timeoutMs = 20_000, onLimit = () => {} } = {}) {
  const hold = createHold();
  const known = new Map(); // url -> { etag, modified, text, headers } of its last answer
  // Where requests really go: the server, or the app's link to it.
  const target = link ? { base: link.base, origin: new URL(link.base).origin, plain: true } : server;
  const authorization = link ? `Bearer ${link.secret}` : `token ${token}`;
  // An agent of our own: the default one may be told by the environment to
  // send requests, token included, through a proxy.
  const agent = target.plain
    ? new http.Agent({ keepAlive: true, lookup: privateLookup() })
    : new https.Agent({ keepAlive: true, rejectUnauthorized: true, ...(ca ? { ca } : {}) });
  let running = 0;
  const waiting = [];
  const turn = async (fn) => {
    if (running >= MAX_AT_ONCE) await new Promise((ok) => waiting.push(ok));
    running++;
    try { return await fn(); } finally { running--; waiting.shift()?.(); }
  };

  function once(url, signal) {
    const last = known.get(url.href);
    const conditional = {
      ...(last?.etag ? { "if-none-match": last.etag } : {}),
      ...(last?.modified ? { "if-modified-since": last.modified } : {}),
    };
    return new Promise((ok, no) => {
      const req = (target.plain ? http : https).request(url, {
        agent, signal,
        headers: { authorization, accept: "application/json", "user-agent": "chappa-source", ...conditional },
      }, (res) => {
        const parts = [];
        let size = 0;
        res.on("data", (c) => {
          size += c.length;
          if (size > MAX_BODY) res.destroy(Object.assign(new Error("too large"), { code: "ETOOLARGE" }));
          else parts.push(c);
        });
        res.on("end", () => ok({ status: res.statusCode, headers: res.headers, text: Buffer.concat(parts).toString("utf8") }));
        res.on("error", no);
        res.on("aborted", () => no(Object.assign(new Error("cut short"), { code: "ECONNRESET" })));
      });
      req.on("error", no);
      req.end();
    });
  }

  /** Remember an answer to ask for it conditionally next time. */
  function remember(url, res) {
    const one = (v) => (typeof v === "string" && v.length <= 200 && !/[\r\n]/.test(v) ? v : null);
    const etag = one(res.headers.etag);
    const modified = one(res.headers["last-modified"]);
    known.delete(url.href);
    if (!etag && !modified) return;
    known.set(url.href, { etag, modified, text: res.text, headers: res.headers });
    if (known.size > CACHE_MAX) known.delete(known.keys().next().value);
  }

  const limitedError = (what) => new ApiError(`${what}: the server is limiting requests`, { status: 429, limited: true });

  async function request(path, params, what) {
    const pass = await hold.admit();
    if (!pass) throw limitedError(what);
    try { return await requestNow(path, params, what, pass); } finally { hold.done(pass); }
  }

  async function requestNow(path, params, what, pass) {
    let url = new URL(`${target.base}/api/v1${path}`);
    for (const [k, v] of Object.entries(params ?? {})) url.searchParams.set(k, String(v));
    const signal = AbortSignal.timeout(timeoutMs);
    for (let hop = 0; ; hop++) {
      let res;
      try { res = await once(url, signal); } catch (e) {
        throw new ApiError(networkMessage(e, link ? "the app's link to the service" : server.host, timeoutMs / 1000));
      }
      // The app's own refusal (not trusted yet, a rule, a redirect it did
      // not follow): its message says what to do.
      if (link && res.headers["x-chappa-broker"] === "refused") {
        let message = "";
        try { message = String(JSON.parse(res.text).message ?? ""); } catch { /* the status says it */ }
        throw new ApiError(`${what}: the app did not pass this on${message ? `: ${message.slice(0, 300)}` : ` (${res.status})`}`, { status: res.status, fatal: res.status === 401, byApp: true });
      }
      if (![301, 302, 303, 307, 308].includes(res.status)) {
        const last = known.get(url.href);
        const answered = res.headers;
        if (res.status === 304 && last) res = { status: 200, headers: last.headers, text: last.text };
        else if (res.status !== 200) {
          const limit = limitOf({ status: res.status, headers: res.headers });
          if (limit) { hold.note(limit); onLimit(); throw limitedError(what); }
          throw statusError(res.status, what, link);
        } else remember(url, res);
        if (pass === "probe") hold.cleared(); else hold.passed();
        const quiet = limitOf({ ok: true, headers: answered });
        if (quiet) { hold.note(quiet); onLimit(); }
        try { return { body: JSON.parse(res.text), headers: res.headers }; } catch {
          throw new ApiError(`${what}: the answer is not JSON; is \`url\` the address of a Forgejo or Gitea server?`);
        }
      }
      let next;
      try { next = new URL(String(res.headers.location ?? ""), url); } catch { throw statusError(res.status, what, link); }
      // Same scheme, host and port, or the token would go somewhere it was
      // not given for.
      if (next.origin !== target.origin) {
        throw new ApiError(`${what}: the server redirects to another address (${next.host || "unknown"}); not followed. Put the address it really answers at under \`url\``);
      }
      if (hop >= MAX_REDIRECTS) throw new ApiError(`${what}: too many redirects`);
      url = next;
    }
  }

  const get = (path, params, what) => turn(() => request(path, params, what));

  return {
    hold,
    get: async (path, params, what) => (await get(path, params, what)).body,
    /**
     * A list, page by page, up to `cap` entries: `{ items, total }`, where
     * `total` is how many there are when the server says. A server may cap
     * a page below the size asked for, so a short page is the last one only
     * when no total was given.
     */
    pages: async (path, params, what, cap) => {
      const items = [];
      let total = null;
      for (let page = 1; page <= MAX_PAGES && items.length < cap; page++) {
        const { body, headers } = await get(path, { ...params, limit: PAGE_SIZE, page }, what);
        if (!Array.isArray(body)) throw new ApiError(`${what}: the answer is not a list`);
        items.push(...body);
        const said = Number(headers["x-total-count"]);
        total = headers["x-total-count"] !== undefined && Number.isInteger(said) && said >= 0 ? said : null;
        if (body.length === 0 || (total === null ? body.length < PAGE_SIZE : items.length >= total)) break;
      }
      return { items: items.slice(0, cap), total: Math.max(total ?? items.length, items.length) };
    },
  };
}
