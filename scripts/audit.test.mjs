import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { describeWarnings, judge, npmFindings, parseIgnore, parseLock, pulledBy, rustFindings } from "./audit.mjs";

const here = dirname(fileURLToPath(import.meta.url));

const CARGO = {
  vulnerabilities: {
    list: [
      {
        advisory: { id: "RUSTSEC-2026-0001", aliases: ["GHSA-aaaa-bbbb-cccc"], title: "bad thing" },
        package: { name: "crate-a", version: "1.0.0" },
        versions: { patched: [">=1.0.1"] },
      },
    ],
  },
  warnings: {
    unmaintained: [{ advisory: { id: "RUSTSEC-2026-0002", title: "gone" }, package: { name: "old", version: "0.1.0" } }],
    yanked: [{ package: { name: "pulled", version: "2.0.0" } }],
  },
};

const NPM = {
  vulnerabilities: {
    lib: {
      severity: "high",
      via: [
        { source: 1001, name: "lib", title: "prototype pollution", url: "https://github.com/advisories/GHSA-1111-2222-3333", severity: "high" },
        { source: 1002, name: "lib", title: "minor", url: "https://github.com/advisories/GHSA-4444-5555-6666", severity: "moderate" },
      ],
    },
    // A package flagged only through another one adds no advisory of its own.
    app: { severity: "high", via: ["lib"] },
  },
};

test("every cargo-audit vulnerability and yanked release fails the run; other warnings are only printed", () => {
  const { failing, warnings } = rustFindings(CARGO);
  assert.equal(failing.length, 2);
  assert.match(failing[0].text, /RUSTSEC-2026-0001 crate-a 1\.0\.0: bad thing \(fixed in >=1\.0\.1\)/);
  assert.match(failing[1].text, /yanked: pulled 2\.0\.0/);
  assert.deepEqual(warnings.map((w) => `${w.kind} ${w.name}`), ["unmaintained old"]);
  assert.equal(judge(failing, new Map()).open.length, 2);
});

test("npm advisories fail from high severity up, once each", () => {
  const { failing } = npmFindings(NPM);
  assert.deepEqual(failing.map((f) => f.ids[0]), ["GHSA-1111-2222-3333"]);
});

test("a waiver needs a reason, matches by id or alias, and a stale one is reported", () => {
  const { sections, errors } = parseIgnore(
    "[rust]\nGHSA-aaaa-bbbb-cccc@crate-a@1.0.0  only reachable through a feature we do not build (#1)\n" +
      "RUSTSEC-2020-0001@gone@1.0.0 gone since (#2)\n[npm]\nGHSA-9999-9999-9999\n",
  );
  assert.deepEqual(errors, ["line 5: `GHSA-9999-9999-9999` has no reason; say why it is waived"]);
  const { open, stale } = judge(rustFindings({ vulnerabilities: CARGO.vulnerabilities }).failing, sections.rust);
  assert.deepEqual(open, []);
  assert.deepEqual(stale, ["RUSTSEC-2020-0001@gone@1.0.0"]);
});

test("a yanked release fails the audit and no waiver hides it", () => {
  const { sections, errors } = parseIgnore("[rust]\nyanked@pulled@2.0.0 cannot move yet (#3)\n");
  assert.deepEqual(errors, []);
  const { open, stale } = judge(rustFindings(CARGO).failing, sections.rust);
  assert.ok(open.some((o) => /yanked: pulled 2\.0\.0/.test(o)), open.join("\n"));
  assert.deepEqual(stale, ["yanked@pulled@2.0.0"]);
});

test("a waiver whose reason names no issue is refused", () => {
  const { sections, errors } = parseIgnore(
    "[rust]\nRUSTSEC-2026-0003@busy@4.4.0 never compiled\n[npm]\nGHSA-1111-2222-3333 server-only path\n",
  );
  assert.equal(errors.length, 2);
  assert.match(errors[0], /line 2: .*names no issue/);
  assert.match(errors[1], /line 4: .*names no issue/);
  assert.equal(sections.rust.size + sections.npm.size, 0);
  const linked = parseIgnore("[npm]\nGHSA-1111-2222-3333 server-only path, https://example.invalid/o/r/issues/7\n");
  assert.deepEqual(linked.errors, []);
});

const TWO_COPIES = {
  vulnerabilities: {
    list: ["4.4.0", "5.18.0"].map((version) => ({
      advisory: { id: "RUSTSEC-2026-0003", aliases: [], title: "bus cut off" },
      package: { name: "busy", version },
      versions: { patched: ["^5.19.1"] },
    })),
  },
};

test("a version-pinned waiver hides only that package at that version", () => {
  const { sections, errors } = parseIgnore("[rust]\nRUSTSEC-2026-0003@busy@4.4.0 never compiled (#4)\n");
  assert.deepEqual(errors, []);
  const { open, stale } = judge(rustFindings(TWO_COPIES).failing, sections.rust);
  assert.equal(open.length, 1);
  assert.match(open[0], /busy 5\.18\.0/);
  assert.deepEqual(stale, []);
});

test("a pinned waiver for another package or version waives nothing and is reported stale", () => {
  for (const key of ["RUSTSEC-2026-0003@busy@5.19.1", "RUSTSEC-2026-0003@other@4.4.0"]) {
    const { sections } = parseIgnore(`[rust]\n${key} wrong copy (#5)\n`);
    const { open, stale } = judge(rustFindings(TWO_COPIES).failing, sections.rust);
    assert.equal(open.length, 2, key);
    assert.deepEqual(stale, [key]);
  }
});

test("a bare advisory id in the rust section is refused, so a waiver never covers every copy", () => {
  const { sections, errors } = parseIgnore("[rust]\nRUSTSEC-2026-0003 reviewed for all copies (#6)\n");
  assert.equal(errors.length, 1);
  assert.match(errors[0], /line 2: .*pinned as ID@package@version/);
  assert.equal(judge(rustFindings(TWO_COPIES).failing, sections.rust).open.length, 2);
});

test("a malformed pin and a pin in the npm section are refused", () => {
  const { errors } = parseIgnore("[rust]\nRUSTSEC-2026-0003@busy reason (#1)\n[npm]\nGHSA-1111-2222-3333@lib@1.0.0 reason (#1)\n");
  assert.equal(errors.length, 2);
  assert.match(errors[0], /line 2: .*ID@package@version/);
  assert.match(errors[1], /line 4: .*only \[rust\] entries/);
});

test("the checked-in ignore list parses and waives nothing without a reason", () => {
  const { errors } = parseIgnore(readFileSync(join(here, "..", "AUDIT_IGNORE"), "utf8"));
  assert.deepEqual(errors, []);
});

const LOCK = `# generated
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "mid",
 "serde 1.0.0",
]

[[package]]
name = "mid"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "old 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)",
]

[[package]]
name = "old"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = ["old"]
`;

test("the unmaintained list names who pulls each crate in, from one of our crates down", () => {
  const packages = parseLock(LOCK);
  const who = pulledBy(packages, "old", "0.1.0");
  assert.deepEqual(who.direct, ["mid 2.0.0", "serde 1.0.0"]);
  assert.deepEqual(who.chain, ["app 0.1.0", "mid 2.0.0", "old 0.1.0"]);
  const { lines, markdown } = describeWarnings(rustFindings(CARGO).warnings, packages);
  assert.match(lines[0], /unmaintained: RUSTSEC-2026-0002 old 0\.1\.0: gone\n\s+pulled in by app → mid → old/);
  assert.match(markdown, /\| unmaintained \| RUSTSEC-2026-0002 \| old 0\.1\.0 \| gone \| mid 2\.0\.0, serde 1\.0\.0 \| app → mid → old \|/);
});

/** Runs the script on a report and an ignore list; returns its exit code and output. */
function runAudit(report, ignore = "[rust]\n[npm]\n") {
  const dir = mkdtempSync(join(tmpdir(), "audit-"));
  try {
    writeFileSync(join(dir, "report.json"), JSON.stringify(report));
    writeFileSync(join(dir, "ignore"), ignore);
    writeFileSync(join(dir, "Cargo.lock"), LOCK);
    const env = { ...process.env, GITHUB_STEP_SUMMARY: join(dir, "summary.md") };
    const r = spawnSync(process.execPath, [
      join(here, "audit.mjs"), "rust", join(dir, "report.json"),
      "--ignore", join(dir, "ignore"), "--lock", join(dir, "Cargo.lock"),
    ], { encoding: "utf8", env });
    let summary = "";
    try { summary = readFileSync(join(dir, "summary.md"), "utf8"); } catch { /* none written */ }
    return { status: r.status, out: r.stdout + r.stderr, summary };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("the audit run fails on a report with a yanked release", () => {
  const r = runAudit({ warnings: { yanked: [{ package: { name: "pulled", version: "2.0.0" } }] } });
  assert.equal(r.status, 1, r.out);
  assert.match(r.out, /yanked: pulled 2\.0\.0/);
});

test("the audit run passes with no yanked release, and lists the unmaintained crates in the job summary", () => {
  const r = runAudit({ warnings: { unmaintained: CARGO.warnings.unmaintained } });
  assert.equal(r.status, 0, r.out);
  assert.match(r.summary, /old 0\.1\.0 .* app → mid → old/);
});

test("the audit run fails while a waiver matches nothing", () => {
  const r = runAudit({}, "[rust]\nRUSTSEC-2020-0001@gone@1.0.0 left behind (#9)\n");
  assert.equal(r.status, 1, r.out);
  assert.match(r.out, /match nothing any more/);
});
