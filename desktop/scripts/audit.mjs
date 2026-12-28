#!/usr/bin/env node
// The dependency audit: fails the build on a known vulnerability or a yanked
// release in the app's dependencies, and lists the unmaintained and unsound
// crates with who pulls them in.
//
//   cargo-audit audit --file Cargo.lock --json > cargo-audit.json
//   node scripts/audit.mjs rust cargo-audit.json [--lock Cargo.lock]
//
//   npm audit --omit=dev --json > npm-audit.json   (in desktop/ui)
//   node scripts/audit.mjs npm npm-audit.json
//
// Policy:
//
// 1. A vulnerability our build reaches with no fixed release fails the audit.
//    So does every other vulnerability cargo-audit reports, and every yanked
//    release in Cargo.lock: a yanked release is cheap to leave
//    (`cargo update -p NAME`), so it is never waived. npm: advisories of high
//    or critical severity in the production dependencies fail it, the same
//    threshold as `npm audit --audit-level=high`.
// 2. Fix a vulnerability by updating, or by moving to a maintained crate.
//    Only when the affected code is provably never built or called, waive it
//    in AUDIT_IGNORE: pinned to that exact package version, with the reason
//    and the issue that tracks it, and removed when the package goes.
// 3. Otherwise a patched fork: the smallest change, kept in the repository
//    and wired with `[patch]`, a pull request sent upstream, and an issue to
//    remove the fork once upstream releases the fix.
//
// So the order is: upgrade, then replace, then a patched fork, and a waiver
// only for code that never runs.
//
// Unmaintained and unsound warnings that come only through upstream
// dependencies do not fail the run. They are printed, with the chain from one
// of our crates down to each (read from Cargo.lock), and written to the job
// summary when `GITHUB_STEP_SUMMARY` is set, so they are seen.
//
// The ignore list (`AUDIT_IGNORE`): `[rust]` and `[npm]` sections, `#`
// comments and blank lines ignored. A `[rust]` entry is
// `RUSTSEC-2026-0001@crate-a@1.0.0 reason (#123)`: it waives the advisory
// only for that package at that version, so the same advisory on another copy
// or after a downgrade still fails. npm reports carry no installed version
// per advisory, so an `[npm]` entry is the bare advisory id. Every entry needs
// a reason that names its issue (`#123` or an issue link); an entry without
// one is an error, and so is an entry that matches nothing any more.

import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

/** npm severities that fail the run. */
const NPM_FAILING = new Set(["high", "critical"]);

/** An issue reference in a waiver's reason: `#123` or a link to an issue. */
const ISSUE = /(^|[\s(])#\d+\b|\/issues\/\d+\b/;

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
    const [, key, reason] = m;
    if (!ISSUE.test(reason)) {
      errors.push(`line ${i + 1}: \`${key}\`: the reason names no issue (#123 or an issue link)`);
      return;
    }
    const first = key.indexOf("@");
    if (first === -1) {
      if (current === "rust") {
        errors.push(`line ${i + 1}: \`${key}\`: a [rust] waiver is pinned as ID@package@version`);
        return;
      }
      sections[current].set(key, { id: key, reason });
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
    sections[current].set(key, { id, name, version, reason });
  });
  return { sections, errors };
}

/**
 * cargo-audit's JSON report → findings that fail (vulnerabilities and yanked
 * releases), and the other warnings (unmaintained, unsound, ...).
 */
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
      const pkg = { name: w.package.name, version: w.package.version };
      if (kind === "yanked") {
        // No ids: nothing in AUDIT_IGNORE can waive a yanked release.
        failing.push({
          ids: [],
          pkg,
          text: `yanked: ${pkg.name} ${pkg.version} (move off it: cargo update -p ${pkg.name}@${pkg.version})`,
        });
        continue;
      }
      warnings.push({ kind, id: w.advisory?.id ?? "-", ...pkg, title: w.advisory?.title ?? "" });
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

/** Cargo.lock → its packages, each with the `name version` keys it depends on. */
export function parseLock(text) {
  const packages = [];
  let pkg = null;
  let inDeps = false;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "[[package]]") {
      pkg = { name: "", version: "", source: null, deps: [] };
      packages.push(pkg);
      inDeps = false;
      continue;
    }
    if (pkg === null) continue;
    if (inDeps) {
      if (line === "]") inDeps = false;
      else {
        const d = line.match(/^"([^"]+)"/);
        if (d) pkg.deps.push(d[1]);
      }
      continue;
    }
    const kv = line.match(/^(name|version|source) = "([^"]*)"$/);
    if (kv) pkg[kv[1]] = kv[2];
    else if (line.startsWith("dependencies = [")) {
      // Cargo writes one dependency per line; a one-line list is read too.
      for (const d of line.matchAll(/"([^"]+)"/g)) pkg.deps.push(d[1]);
      inDeps = !line.endsWith("]");
    }
  }
  // A dependency is written `name`, `name version` or `name version (source)`;
  // the bare name is used only when one version is locked.
  const byName = new Map();
  for (const p of packages) byName.set(p.name, [...(byName.get(p.name) ?? []), p]);
  for (const p of packages) {
    p.deps = p.deps
      .map((d) => {
        const [name, version] = d.split(" ");
        const found = (byName.get(name) ?? []).find((c) => version === undefined || c.version === version);
        return found ? `${found.name} ${found.version}` : null;
      })
      .filter((d) => d !== null);
  }
  return packages;
}

/**
 * Who pulls `name version` in: the packages that depend on it directly, and
 * the shortest chain from one of our crates (a package with no source) to it.
 */
export function pulledBy(packages, name, version) {
  const target = `${name} ${version}`;
  const parents = new Map();
  for (const p of packages) {
    for (const d of p.deps) parents.set(d, [...(parents.get(d) ?? []), p]);
  }
  const direct = (parents.get(target) ?? []).map((p) => `${p.name} ${p.version}`).sort();
  const ours = new Set(packages.filter((p) => p.source === null).map((p) => `${p.name} ${p.version}`));
  // Breadth-first up the reverse edges, so the first crate of ours is nearest.
  const next = new Map([[target, null]]);
  const queue = [target];
  let chain = null;
  while (queue.length > 0) {
    const at = queue.shift();
    if (ours.has(at) && at !== target) {
      chain = [];
      for (let k = at; k !== null; k = next.get(k)) chain.push(k);
      break;
    }
    for (const p of [...(parents.get(at) ?? [])].sort((a, b) => a.name.localeCompare(b.name))) {
      const key = `${p.name} ${p.version}`;
      if (!next.has(key)) {
        next.set(key, at);
        queue.push(key);
      }
    }
  }
  return { direct, chain };
}

/** The warnings as lines and as a markdown table for the job summary. */
export function describeWarnings(warnings, packages) {
  const lines = [];
  const rows = [];
  for (const w of warnings) {
    const who = packages ? pulledBy(packages, w.name, w.version) : null;
    const via = who?.chain ? who.chain.map((k) => k.split(" ")[0]).join(" → ") : "";
    lines.push(`note: ${w.kind}: ${w.id} ${w.name} ${w.version}${w.title ? `: ${w.title}` : ""}` +
      (via ? `\n      pulled in by ${via}` : ""));
    rows.push(`| ${w.kind} | ${w.id} | ${w.name} ${w.version} | ${w.title.replaceAll("|", "\\|")} | ${who?.direct.join(", ") ?? ""} | ${via} |`);
  }
  const markdown = warnings.length === 0 ? "" : [
    "### Unmaintained and unsound crates (warnings, not failures)",
    "",
    "| kind | advisory | crate | title | depended on by | chain from our crates |",
    "| --- | --- | --- | --- | --- | --- |",
    ...rows,
    "",
  ].join("\n");
  return { lines, markdown };
}

function main(argv) {
  const [suite, input, ...rest] = argv;
  let listPath = join(here, "..", "AUDIT_IGNORE");
  let lockPath = join(here, "..", "Cargo.lock");
  for (let i = 0; i < rest.length; i += 2) {
    if (rest[i] === "--ignore") listPath = rest[i + 1];
    else if (rest[i] === "--lock") lockPath = rest[i + 1];
    else return usage();
  }
  if (!["rust", "npm"].includes(suite) || !input || !listPath || !lockPath) return usage();
  const { sections, errors } = parseIgnore(readFileSync(listPath, "utf8"));
  if (errors.length > 0) {
    for (const e of errors) console.error(`AUDIT_IGNORE ${e}`);
    return 1;
  }
  const report = JSON.parse(readFileSync(input, "utf8"));
  const { failing, warnings } = suite === "rust" ? rustFindings(report) : npmFindings(report);
  const packages = suite === "rust" && existsSync(lockPath) ? parseLock(readFileSync(lockPath, "utf8")) : null;
  const { lines, markdown } = describeWarnings(warnings, packages);
  for (const l of lines) console.log(l);
  if (markdown && process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, markdown + "\n");
  const { open, stale } = judge(failing, sections[suite]);
  let failed = false;
  if (stale.length > 0) {
    console.error(`AUDIT_IGNORE [${suite}] entries that match nothing any more; remove them:`);
    for (const id of stale) console.error(`  ${id}`);
    failed = true;
  }
  if (open.length > 0) {
    console.error(`${open.length} ${suite} findings need an upgrade (see the policy in scripts/audit.mjs):`);
    for (const o of open) console.error(`  ${o}`);
    failed = true;
  }
  if (failed) return 1;
  console.log(`no open ${suite} findings (${failing.length} waived)`);
  return 0;
}

function usage() {
  console.error("usage: audit.mjs rust|npm REPORT.json [--ignore FILE] [--lock Cargo.lock]");
  return 2;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  process.exitCode = main(process.argv.slice(2));
}
