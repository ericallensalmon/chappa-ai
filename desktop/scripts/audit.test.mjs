import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { judge, npmFindings, parseIgnore, rustFindings } from "./audit.mjs";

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

test("every cargo-audit vulnerability fails the run; warnings are only printed", () => {
  const { failing, warnings } = rustFindings(CARGO);
  assert.equal(failing.length, 1);
  assert.match(failing[0].text, /RUSTSEC-2026-0001 crate-a 1\.0\.0: bad thing \(fixed in >=1\.0\.1\)/);
  assert.equal(warnings.length, 2);
  assert.equal(judge(failing, new Map()).open.length, 1);
});

test("npm advisories fail from high severity up, once each", () => {
  const { failing } = npmFindings(NPM);
  assert.deepEqual(failing.map((f) => f.ids[0]), ["GHSA-1111-2222-3333"]);
});

test("a waiver needs a reason, matches by id or alias, and a stale one is reported", () => {
  const { sections, errors } = parseIgnore(
    "[rust]\nGHSA-aaaa-bbbb-cccc  only reachable through a feature we do not build\nRUSTSEC-2020-0001 gone since\n[npm]\nGHSA-9999-9999-9999\n",
  );
  assert.deepEqual(errors, ["line 5: `GHSA-9999-9999-9999` has no reason; say why it is waived"]);
  const { open, stale } = judge(rustFindings(CARGO).failing, sections.rust);
  assert.deepEqual(open, []);
  assert.deepEqual(stale, ["RUSTSEC-2020-0001"]);
});

test("the checked-in ignore list parses and waives nothing without a reason", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const { errors } = parseIgnore(readFileSync(join(here, "..", "AUDIT_IGNORE"), "utf8"));
  assert.deepEqual(errors, []);
});
