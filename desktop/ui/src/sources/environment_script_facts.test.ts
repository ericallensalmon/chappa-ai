import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { buildEnvironmentModel, statusBadges, type EnvBlock } from "./environment_model";
import { payload } from "./test-utils";

/** The stack runner's answer for a status script that marks its facts: a
 *  Network section with one failing check, a meta section, a passing
 *  Storage section, an alert restating the failing fact and one that does
 *  not (the runner's snapshot test keeps it current). */
function answer(): Record<string, unknown> {
  const path = join(dirname(fileURLToPath(import.meta.url)), "../../../chappa-stack/tests/snapshots/script_facts.json");
  const a = JSON.parse(readFileSync(path, "utf8")) as Record<string, unknown>;
  return { freshness: { asOf: "2026-11-15T12:00:00Z" }, groups: [], ...a };
}

const block = (body: Record<string, unknown>): EnvBlock => buildEnvironmentModel([payload("stack", body, { sourceLabel: "Stack" })]).blocks[0];

describe("a status script's marked facts in the quieter header", () => {
  it("a section of checks is one entry by its worst row, the identity fact is on the identity line, and a restating alert counts once", () => {
    const b = block(answer());
    const q = b.quiet!;
    expect(q).not.toBeNull();
    // Network (its Bridge row fails) is the one problem; the bridge alert
    // restates it and is not counted again; the disk warning is its own.
    expect(q.verdict).toMatchObject({ text: "1 problem", tone: "bad", problems: 1, warnings: 1 });
    expect(q.chips.map((e) => `${e.severity}:${e.label}:${e.value}`)).toEqual(["problem:Network:1 problem"]);
    expect(q.checks.map((e) => `${e.severity}:${e.label}`)).toEqual(["problem:Network", "ok:Storage"]);
    expect(q.identity.map((e) => `${e.label}=${e.value}`)).toEqual(["Built from=main @ 1a2b3c4d"]);
    expect(q.details.map((d) => [d.section.title, d.entries.map((e) => e.label)])).toEqual([
      ["core", ["Note"]],
      ["Runner", ["Wrapper"]],
    ]);
    // Both alert lines still show.
    expect(b.alerts.map((a) => [a.text, a.fact])).toEqual([
      ["The bridge is not running", true],
      ["Disk 91% full", false],
    ]);
    // The badge opens the section's rows, each with its own tone.
    const network = statusBadges(answer().facts as never).find((s) => s.title === "Network")!;
    expect(network.text).toMatch(/^Network: 1 problem/);
    expect(network.section.rows.map((r) => `${r.label}:${r.tone}`)).toEqual(["Hosts entry:ok", "Bridge:bad", "VPN:ok"]);
  });

  it("without the restating mark the alert is a cause of its own", () => {
    const a = answer();
    const alerts = (a.alerts as Record<string, unknown>[]).map(({ kind: _kind, ...rest }) => rest);
    expect(block({ ...a, alerts }).quiet!.verdict).toMatchObject({ text: "2 problems", problems: 2 });
  });
});
