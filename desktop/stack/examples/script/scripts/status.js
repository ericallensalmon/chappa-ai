// `status`: print the stack's state as the status JSON the stack runner
// reads (one entry per service, plus facts). Nothing but JSON on stdout.
"use strict";

const s = require("./state");

const state = s.load();
// The groups the Environment shows, in this order; each entry names one.
const groups = [
  { id: "backend", label: "Back end" },
  { id: "frontend", label: "Front end" },
];
const groupOf = (name) => (name === "api" ? "backend" : "frontend");
const components = s.SERVICES.map((name) => {
  const svc = state && state.services[name];
  if (!svc) {
    return { name, group: groupOf(name), state: "not-deployed" };
  }
  // A real script would ask its engine and call the service; this one
  // pretends the service answers while it runs.
  const entry = {
    name,
    group: groupOf(name),
    source: { mode: "dev", ref: "main" },
    restarts: 0,
    probe: { url: `http://localhost:${s.port(name)}/`, rule: "any", status: svc.running ? 200 : null },
    state: svc.running ? "up" : "stopped-idle",
    since: svc.since,
    detail: svc.running ? `listening on port ${s.port(name)}` : "stopped",
  };
  if (svc.running) {
    entry.links = [{ label: `Open ${name}`, url: `http://localhost:${s.port(name)}` }];
  }
  return entry;
});
const facts = [{ label: "Instance", value: s.instance() }];
const api = s.worktree("api");
facts.push({ label: "api built from", value: api || "the shared checkout" });
// Facts may say how they read: these are checks (`severity`), shown
// together as one "Ports" badge, as loud as the worst of them. A service
// the instance gave no port is a problem; the alert names the fact it
// restates, so the stack's verdict counts that one cause once.
const alerts = [];
for (const name of s.SERVICES) {
  const port = s.port(name);
  const given = port !== "?";
  facts.push({
    label: `${name} port`,
    value: given ? String(port) : "not given (its port variable is unset)",
    tone: given ? "ok" : "bad",
    severity: given ? "ok" : "problem",
    section: "Ports",
  });
  if (!given) alerts.push({ tone: "bad", text: `${name} has no port to listen on`, fact: `${name} port` });
}
console.log(JSON.stringify({ groups, components, facts, alerts }));
