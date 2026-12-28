#!/usr/bin/env node
// Fails on any known advisory in the app's dependencies that AUDIT_IGNORE
// does not waive.
//
//   cargo-audit audit --file Cargo.lock --json > cargo-audit.json
//   node scripts/audit.mjs rust cargo-audit.json
//
//   npm audit --omit=dev --json > npm-audit.json   (in desktop/ui)
//   node scripts/audit.mjs npm npm-audit.json
//
// Rust: every vulnerability cargo-audit reports fails the run; its warnings
// (unmaintained, unsound, yanked) are printed but do not. npm: advisories of
// high or critical severity in the production dependencies fail it, the
// same threshold as `npm audit --audit-level=high`.
//
// The ignore list (`AUDIT_IGNORE`): `[rust]` and `[npm]` sections, one
// advisory id per line followed by the reason it is waived; `#` comments and
// blank lines ignored. An entry without a reason is an error, and an entry
// that matches nothing is reported so a stale waiver gets removed.
//
// A `[rust]` entry may pin the waiver to one package at one exact version:
// `RUSTSEC-2026-0001@crate-a@1.0.0 reason`. It then waives the advisory only
// for that package at that version, so the same advisory on another copy or a
// later downgrade still fails. A bare id waives the advisory everywhere.
// npm reports carry no installed version per advisory, so `[npm]` entries
// take the bare id only.

import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

/** npm severities that fail the run. */
const NPM_FAILING = new Set(["high", "critical"]);

export function parseIgnore(text) {
  const sections = { rust: new Map(), npm: new Map() };
  const errors = [];
  let current = null;
  text.split(/\r?\n/).forEach((raw, i) => {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) return;
    const header = line.match(/^\[(rust|npm)\]$/);
    if (header) {
      current = header[1];
      return;
    }
    if (current === null) {
      errors.push(`line ${i + 1}: an entry before any [section]`);
      return;
    }
    const m = line.match(/^(\S+)\s+(\S.*)$/);
    if (!m) {
      errors.push(`line ${i + 1}: \`${line}\` has no reason; say why it is waived`);
      return;
    }
    const key = m[1];
    const first = key.indexOf("@");
    if (first === -1) {
      sections[current].set(key, { id: key, reason: m[2] });
      return;
    }
    const last = key.lastIndexOf("@");
    const id = key.slice(0, first);
    const name = key.slice(first + 1, last);
    const version = key.slice(last + 1);
    if (current !== "rust") {
      errors.push(`line ${i + 1}: \`${key}\`: only [rust] entries can pin a package version`);
      return;
    }
    if (first === last || id === "" || name === "" || version === "") {
      errors.push(`line ${i + 1}: \`${key}\`: a pinned entry is ID@package@version`);
      return;
    }
    sections[current].set(key, { id, name, version, reason: m[2] });
  });
  return { sections, errors };
}

/** cargo-audit's JSON report → findings that fail, and warnings. */
export function rustFindings(report) {
  const failing = (report?.vulnerabilities?.list ?? []).map((v) => ({
    ids: [v.advisory.id, ...(v.advisory.aliases ?? [])],
    pkg: { name: v.package.name, version: v.package.version },
    text: `${v.advisory.id} ${v.package.name} ${v.package.version}: ${v.advisory.title}` +
      (v.versions?.patched?.length ? ` (fixed in ${v.versions.patched.join(", ")})` : ""),
  }));
  const warnings = [];
  for (const [kind, list] of Object.entries(report?.warnings ?? {})) {
    for (const w of list ?? []) {
      const id = w.advisory?.id ?? "-";
      warnings.push(`${kind}: ${id} ${w.package.name} ${w.package.version}${w.advisory ? `: ${w.advisory.title}` : ""}`);
    }
  }
  return { failing, warnings };
}

/** npm audit's JSON report (v2) → high and critical advisories, once each. */
export function npmFindings(report) {
  const seen = new Map();
  for (const vuln of Object.values(report?.vulnerabilities ?? {})) {
    for (const via of vuln.via ?? []) {
      if (typeof via !== "object" || !NPM_FAILING.has(via.severity)) continue;
      const id = String(via.url ?? via.source).split("/").pop();
      if (!seen.has(id)) {
        seen.set(id, { ids: [id, String(via.source)], text: `${id} ${via.name} (${via.severity}): ${via.title}` });
      }
    }
  }
  return { failing: [...seen.values()], warnings: [] };
}

/** The findings no entry waives, and the entries that waived nothing. */
export function judge(findings, waivers) {
  const used = new Set();
  const open = [];
  for (const f of findings) {
    let hit = null;
    for (const [key, w] of waivers) {
      if (!f.ids.includes(w.id)) continue;
      if (w.name !== undefined && (f.pkg?.name !== w.name || f.pkg?.version !== w.version)) continue;
      hit = key;
      break;
    }
    if (hit !== null) used.add(hit);
    else open.push(f.text);
  }
  const stale = [...waivers.keys()].filter((id) => !used.has(id));
  return { open, stale };
}

function main(argv) {
  const [suite, input, ...rest] = argv;
  let listPath = join(here, "..", "AUDIT_IGNORE");
  if (rest[0] === "--ignore") listPath = rest[1];
  if (!["rust", "npm"].includes(suite) || !input) {
    console.error("usage: audit.mjs rust|npm REPORT.json [--ignore FILE]");
    return 2;
  }
  const { sections, errors } = parseIgnore(readFileSync(listPath, "utf8"));
  if (errors.length > 0) {
    for (const e of errors) console.error(`AUDIT_IGNORE ${e}`);
    return 1;
  }
  const report = JSON.parse(readFileSync(input, "utf8"));
  const { failing, warnings } = suite === "rust" ? rustFindings(report) : npmFindings(report);
  for (const w of warnings) console.log(`note: ${w}`);
  const { open, stale } = judge(failing, sections[suite]);
  for (const id of stale) console.log(`note: AUDIT_IGNORE [${suite}] ${id} matches nothing any more; remove it`);
  if (open.length > 0) {
    console.error(`${open.length} ${suite} advisories need an upgrade (or a reviewed entry in AUDIT_IGNORE):`);
    for (const o of open) console.error(`  ${o}`);
    return 1;
  }
  console.log(`no open ${suite} advisories (${failing.length - open.length} waived)`);
  return 0;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  process.exitCode = main(process.argv.slice(2));
}
