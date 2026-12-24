// The app's link to a credential broker service. A source that declares
// `service:<name>` under its `needs` is started with CHAPPA_BROKER_ADDR
// (the link, on loopback) and CHAPPA_BROKER_SECRET (this launch's own
// secret). Every request goes to the link with that secret; the app adds
// the service's access token from the keychain and sends the request to the
// service's host. The token never reaches this process.
import http from "node:http";

export const SERVICES_PATH = "/chappa/v1/services";
const MAX_BYTES = 64 * 1024;

/** The link the app gave this launch, or null when it gave none. */
export function linkFromEnv(env) {
  const addr = env.CHAPPA_BROKER_ADDR;
  const secret = env.CHAPPA_BROKER_SECRET;
  if (!addr && !secret) return null;
  const m = /^(127\.0\.0\.1|\[::1\]|localhost):(\d{1,5})$/.exec(String(addr ?? ""));
  if (!m) throw new Error("CHAPPA_BROKER_ADDR must be a loopback address (127.0.0.1:<port>)");
  if (!/^[0-9a-f]{64}$/.test(String(secret ?? ""))) throw new Error("CHAPPA_BROKER_SECRET must be 64 hex characters");
  return { addr, secret };
}

/** The address requests to `service` go to through the link. */
export const serviceBase = (link, service) => `http://${link.addr}/service/${encodeURIComponent(service)}`;

/**
 * The broker service to use: `wanted` (by name), or the one the source
 * declares when it declares one. `{ name, base, tokenSet }` (and
 * `plainHttp: { host, allowed }` for plain http to the person's network),
 * or an Error fit to show.
 */
export function pickService(list, wanted) {
  const services = Array.isArray(list?.services) ? list.services : [];
  const named = wanted ? services.filter((s) => s?.name === wanted) : services;
  if (wanted && named.length === 0) {
    throw new Error(`CHAPPA_FORGEJO_SERVICE names \`${wanted}\`, which the source does not declare; add "service:${wanted}" to its \`needs\``);
  }
  if (named.length !== 1) {
    throw new Error("the source declares several services; name the forge's under CHAPPA_FORGEJO_SERVICE");
  }
  const [s] = named;
  if (typeof s.problem === "string") throw new Error(s.problem);
  if (typeof s.base !== "string") throw new Error(`the service \`${s.name}\` has no http base; give it \`http: { base: <the server's address> }\``);
  const picked = { name: s.name, base: s.base, tokenSet: s.tokenSet === true };
  // Plain http to a server on the person's network: the app sends nothing
  // there until the person allows it for this service.
  if (typeof s.networkHost === "string") picked.plainHttp = { host: s.networkHost, allowed: s.networkAllowed === true };
  return picked;
}

/** The services the source declares, as the app lists them. */
export function listServices(link, timeoutMs = 20_000) {
  return new Promise((ok, no) => {
    const req = http.request(`http://${link.addr}${SERVICES_PATH}`, {
      // Our own agent: nothing from the environment (a proxy) applies.
      agent: new http.Agent({ keepAlive: false }),
      headers: { authorization: `Bearer ${link.secret}`, accept: "application/json" },
      signal: AbortSignal.timeout(timeoutMs),
    }, (res) => {
      const parts = [];
      let size = 0;
      res.on("data", (c) => {
        size += c.length;
        if (size > MAX_BYTES) res.destroy(new Error("too large"));
        else parts.push(c);
      });
      res.on("end", () => {
        if (res.statusCode !== 200) return no(new Error(`the app's link refused the list of services (${res.statusCode})`));
        try { ok(JSON.parse(Buffer.concat(parts).toString("utf8"))); } catch { no(new Error("the app's link answered something that is not JSON")); }
      });
      res.on("error", no);
    });
    req.on("error", (e) => no(new Error(`the app's link could not be reached (${e?.code ?? "error"})`)));
    req.end();
  });
}
