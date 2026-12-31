import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  FIELDS_MAX,
  LIST_ITEM_MAX,
  LIST_MAX,
  NAME_MAX,
  SPEND_MAX_USD,
  TEXT_MAX,
  checkDeclarations,
  checkFields,
  field,
  isFieldName,
} from "../lib/fields.mjs";

const data = (name) => JSON.parse(readFileSync(fileURLToPath(new URL(`../fixture/data/${name}.json`, import.meta.url)), "utf8"));
const declared = {
  stage: { type: "text" },
  retries: { type: "number" },
  blocked: { type: "flag" },
  owners: { type: "list" },
  spent: { type: "spend" },
};

test("the caps are the ones the app holds fields to", () => {
  const rust = readFileSync(fileURLToPath(new URL("../../../crates/automation/src/source_fields.rs", import.meta.url)), "utf8");
  const constant = (name) => {
    const m = new RegExp(`pub const ${name}: \\w+ = ([0-9_.]+);`).exec(rust);
    assert.ok(m, name);
    return Number(m[1].replaceAll("_", ""));
  };
  assert.equal(constant("NAME_MAX"), NAME_MAX);
  assert.equal(constant("FIELDS_MAX"), FIELDS_MAX);
  assert.equal(constant("TEXT_MAX"), TEXT_MAX);
  assert.equal(constant("LIST_MAX"), LIST_MAX);
  assert.equal(constant("LIST_ITEM_MAX"), LIST_ITEM_MAX);
  assert.equal(constant("SPEND_MAX_USD"), SPEND_MAX_USD);
});

test("field names are lowercase words of at most 32 characters", () => {
  for (const ok of ["a", "stage", "owner_checks", "s2", "a".repeat(NAME_MAX)]) assert.ok(isFieldName(ok), ok);
  for (const bad of ["", "Stage", "2nd", "_x", "a-b", "a.b", "a".repeat(NAME_MAX + 1), 7]) assert.ok(!isFieldName(bad), String(bad));
});

test("the fixture declares valid fields, and its rows' values all fit them", () => {
  const manifest = data("manifest");
  assert.deepEqual(checkDeclarations(manifest.fields), []);
  const rows = data("work").items.filter((i) => i.fields);
  assert.ok(rows.length >= 2, "rows carry fields");
  for (const row of rows) {
    const r = checkFields(manifest.fields, row.fields);
    assert.deepEqual(r.dropped, [], row.key);
    assert.deepEqual(r.ignored, [], row.key);
  }
  const abc1 = checkFields(manifest.fields, data("work").items[0].fields);
  assert.deepEqual(abc1.kept, { stage: "review", owner_checks: ["lint", "tests"], rounds: 2, blocked: false, spent: 0.42 });
});

test("a declaration the app cannot read is named", () => {
  assert.deepEqual(checkDeclarations(undefined), []);
  for (const bad of [
    [],
    { Stage: { type: "text" } },
    { stage: { type: "date" } },
    { stage: "text" },
    { a: { type: "spend" }, b: { type: "spend" } },
    Object.fromEntries(Array.from({ length: FIELDS_MAX + 1 }, (_, i) => [`f${i}`, { type: "text" }])),
  ]) {
    assert.ok(checkDeclarations(bad).length > 0, JSON.stringify(bad).slice(0, 80));
  }
});

test("a wrongly typed or oversize value is dropped, and at its cap it is kept", () => {
  const cases = [
    ["stage", 7],
    ["stage", "x".repeat(TEXT_MAX + 1)],
    ["stage", "é".repeat(TEXT_MAX / 2 + 1)],
    ["retries", "2"],
    ["retries", -1],
    ["retries", 1.5],
    ["blocked", "yes"],
    ["owners", "ana"],
    ["owners", ["ana", 3]],
    ["owners", Array(LIST_MAX + 1).fill("a")],
    ["owners", ["y".repeat(LIST_ITEM_MAX + 1)]],
    ["spent", -0.01],
    ["spent", SPEND_MAX_USD * 2],
    ["spent", "1"],
  ];
  for (const [name, value] of cases) {
    const r = checkFields(declared, { [name]: field(value) });
    assert.deepEqual(r.kept, {}, `${name} = ${JSON.stringify(value).slice(0, 40)}`);
    assert.equal(r.dropped.length, 1, name);
    assert.equal(r.dropped[0].name, name);
  }
  const atCaps = checkFields(declared, {
    stage: field("x".repeat(TEXT_MAX)),
    owners: field(Array(LIST_MAX).fill("y".repeat(LIST_ITEM_MAX))),
    spent: field(SPEND_MAX_USD),
  });
  assert.deepEqual(atCaps.dropped, []);
  assert.equal(Object.keys(atCaps.kept).length, 3);
  // Not a record: dropped. No value: simply not set.
  assert.deepEqual(checkFields(declared, { stage: "review" }).dropped.map((d) => d.name), ["stage"]);
  assert.deepEqual(checkFields(declared, { stage: field(null), retries: null }), { kept: {}, dropped: [], ignored: [] });
});

test("an undeclared field is ignored", () => {
  const r = checkFields(declared, { holder: field("ana"), Stage: field("x"), stage: field("build") });
  assert.deepEqual(r.kept, { stage: "build" });
  assert.deepEqual(r.ignored.sort(), ["Stage", "holder"]);
  assert.deepEqual(r.dropped, []);
});
