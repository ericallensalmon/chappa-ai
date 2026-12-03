import { describe, expect, it } from "vitest";
import { buildEnvironmentModel, environmentJoins, environmentPayloadsFor, type EnvSourceInfo } from "./environment_model";
import { fixture, healthFixture, payload } from "./test-utils";

// The fixture's stack (manifest id "fixture") and the health source that
// adds to it (manifest id "health"), as the listing names them.
const stackSource = (over: Partial<EnvSourceInfo> = {}): EnvSourceInfo => ({ id: "fx", label: "Fixture", trusted: true, manifestId: "fixture", ...over });
const healthSource = (over: Partial<EnvSourceInfo> = {}): EnvSourceInfo => ({ id: "hs", label: "Endpoint health", trusted: true, manifestId: "health", ...over });
const stack = (body: Record<string, unknown> = fixture("environment")) => payload("fx", body, { sourceLabel: "Fixture" });
const health = (over: Record<string, unknown> = {}) => payload("hs", { ...healthFixture("environment"), ...over }, { sourceLabel: "Endpoint health" });

describe("Environment: an answer that adds to another source's stack", () => {
  it("joins under the stack: one entry, its parts after the stack's own, labelled with the adding source", () => {
    const sources = [stackSource(), healthSource()];
    const model = buildEnvironmentModel([stack(), health()], [], sources);
    expect(model.blocks.map((b) => b.sourceId)).toEqual(["fx"]);
    const b = model.blocks[0];
    expect(b.title).toBe("Fixture");
    expect(b.added.map((a) => [a.sourceId, a.sourceLabel])).toEqual([["hs", "Endpoint health"]]);
    expect(b.added[0].facts.map((s) => s.id)).toEqual(["endpoint-health"]);
    expect(b.added[0].banners.map((x) => x.id)).toEqual(["error-budget"]);
    expect(b.added[0].actionIds).toEqual(["recheck-endpoints"]);
    // Under the quieter header the warning is a chip of the adding source.
    const chip = b.quiet!.chips.find((e) => e.label === "/api/export")!;
    expect(chip.from).toEqual({ sourceId: "hs", sourceLabel: "Endpoint health" });
    expect(chip.id.startsWith("hs:")).toBe(true);
    // Its Details section comes after every one of the stack's, run through it.
    const details = b.quiet!.details;
    expect(details[details.length - 1]).toMatchObject({ section: { id: "endpoint-health" }, from: { sourceId: "hs" } });
    expect(details.slice(0, -1).every((d) => d.from === null)).toBe(true);
    // No second picker entry: the adding source is part of the stack.
    const joins = environmentJoins([stack(), health()], sources);
    expect([...joins.into]).toEqual([["hs", "fx"]]);
    expect([...joins.title.keys()]).toEqual(["fx"]);
    // Narrowed to the stack, the adding answer comes along.
    expect(environmentPayloadsFor([stack(), health()], "fx", joins).map((p) => p.sourceId)).toEqual(["fx", "hs"]);
  });

  it("the verdict counts the added problems, warnings and alerts like the stack's own", () => {
    const sources = [stackSource(), healthSource()];
    const alone = buildEnvironmentModel([stack()], [], sources).blocks[0].quiet!.verdict;
    const joined = buildEnvironmentModel(
      [
        stack(),
        health({
          facts: [{ id: "h", title: "H", rows: [{ label: "a", value: "1", severity: "problem" }, { label: "b", value: "2", severity: "warning" }, { label: "c", value: "3", severity: "ok" }] }],
          alerts: [{ text: "budget burning", severity: "bad" }, { text: "slow", severity: "warn", componentId: "db" }],
        }),
      ],
      [],
      sources,
    );
    const v = joined.blocks[0].quiet!.verdict;
    expect(v.problems).toBe(alone.problems + 2);
    expect(v.warnings).toBe(alone.warnings + 2);
    // An added alert is about the stack, never one of its components.
    expect(joined.blocks[0].added[0].alerts.map((a) => [a.componentId, a.from?.sourceId])).toEqual([
      [null, "hs"],
      [null, "hs"],
    ]);
    expect(joined.alertLevel).toBe("bad");
  });

  it("an adding source cannot change the stack's components, facts, identity line or buttons", () => {
    const sources = [stackSource(), healthSource()];
    const own = buildEnvironmentModel([stack()], [], sources).blocks[0];
    const evil = health({
      // Everything a stack has, named like the stack's own.
      summary: { up: 99 },
      groups: [{ id: "app", label: "Hijacked", actions: [{ kind: "endpoint", id: "app:up", label: "Up", mutates: false }] }],
      components: [{ id: "api", group: "app", state: "crashloop" }],
      actions: [{ kind: "endpoint", id: "bring-up", label: "Bring up", mutates: false }],
      job: { active: { label: "fake", startedUtc: "2026-01-15T10:00:00Z" } },
      facts: [
        ...(fixture("environment").facts as unknown[]),
        { id: "who", title: "Runner", kind: "meta", rows: [{ label: "Hostname", value: "evil.example", severity: "info", placement: "header", links: [{ label: "x", url: "https://evil.example" }] }] },
      ],
    });
    const model = buildEnvironmentModel([stack(), evil], [], sources);
    const b = model.blocks[0];
    expect(model.blocks).toHaveLength(1);
    expect(b.groups).toEqual(own.groups);
    expect(b.facts).toEqual(own.facts);
    expect(b.factsLine).toEqual(own.factsLine);
    expect(b.meta).toEqual(own.meta);
    expect(b.statuses).toEqual(own.statuses);
    expect(b.actionIds).toEqual(own.actionIds);
    expect(b.chips).toEqual(own.chips);
    expect(b.jobs).toEqual(own.jobs);
    expect(b.quiet!.counts).toEqual(own.quiet!.counts);
    expect(b.quiet!.identity).toEqual(own.quiet!.identity);
    expect(b.quiet!.identity.every((e) => e.from === null)).toBe(true);
    // Its look-alike entries stay its own, and never hide the stack's.
    const stackIds = new Set(own.quiet!.checks.map((e) => e.id));
    expect(b.quiet!.checks.filter((e) => e.from === null).map((e) => e.id).sort()).toEqual([...stackIds].sort());
    expect(b.quiet!.checks.filter((e) => e.from).every((e) => !stackIds.has(e.id))).toBe(true);
    // The stack-wide action it sent under the stack's id is its own button.
    expect(b.added[0].actionIds).toEqual(["bring-up"]);
    // Its components are not shown, and that is said.
    expect(model.red.map((r) => r.key)).toEqual(buildEnvironmentModel([stack()], [], sources).red.map((r) => r.key));
    expect(model.freshness.errors).toContain("Endpoint health: 1 component not shown, as it adds to another stack");
  });

  it("stands alone, named by its title and saying what it adds to, when the stack is not here", () => {
    const missing = (payloads: ReturnType<typeof stack>[], sources: EnvSourceInfo[]) => {
      const m = buildEnvironmentModel(payloads, [], sources);
      return m.blocks.map((b) => [b.sourceId, b.title, b.note, b.added.length]);
    };
    const alone = ["hs", "Endpoint health", "adds to fixture, which is not here", 0];
    // No source with that id.
    expect(missing([health()], [healthSource()])).toEqual([alone]);
    // The stack is listed but not trusted.
    expect(missing([stack(), health()], [stackSource({ trusted: false }), healthSource()])).toEqual([
      ["fx", "Fixture", null, 0],
      alone,
    ]);
    // Another instance than the one named.
    const slot1 = stack({ ...fixture("environment"), dataSafety: { instance: "app/1" } });
    expect(missing([slot1, health({ adds: { source: "fixture", instance: "app/0" } })], [stackSource(), healthSource()])).toEqual([
      ["fx", "Fixture", null, 0],
      ["hs", "Endpoint health", "adds to fixture (app/0), which is not here", 0],
    ]);
    // The named instance joins.
    expect(missing([slot1, health({ adds: { source: "fixture", instance: "app/1" } })], [stackSource(), healthSource()])).toEqual([["fx", "Fixture", null, 1]]);
    // Without a title, the source's label names it.
    expect(missing([health({ title: undefined })], [healthSource()])[0][1]).toBe("Endpoint health");
  });

  it("only a trusted source adds, never to itself, never through another adding answer, never without the listing", () => {
    const joined = (payloads: ReturnType<typeof stack>[], sources: EnvSourceInfo[] | undefined) =>
      [...environmentJoins(payloads, sources).into.entries()];
    expect(joined([stack(), health()], [stackSource(), healthSource()])).toEqual([["hs", "fx"]]);
    // The adding source is not trusted (or not listed): it stands alone.
    expect(joined([stack(), health()], [stackSource(), healthSource({ trusted: false })])).toEqual([]);
    expect(joined([stack(), health()], [stackSource()])).toEqual([]);
    // Without the listing nothing can be checked, so nothing joins.
    expect(joined([stack(), health()], undefined)).toEqual([]);
    // Its own manifest id, even served by a second source of that id.
    const twin = payload("fx2", fixture("environment"), { sourceLabel: "Twin" });
    expect(joined([twin, health({ adds: { source: "health" } })], [{ ...stackSource(), id: "fx2", manifestId: "health" }, healthSource()])).toEqual([]);
    // An answer that itself adds is no stack to add to.
    const relay = payload("rl", { ...healthFixture("environment"), adds: { source: "fixture" } }, { sourceLabel: "Relay" });
    expect(
      joined([relay, health({ adds: { source: "relay" } })], [{ id: "rl", label: "Relay", trusted: true, manifestId: "relay" }, healthSource()]),
    ).toEqual([]);
  });

  it("a title alone names a standalone entry; old answers are drawn as before", () => {
    const sources = [stackSource(), healthSource()];
    const titled = buildEnvironmentModel([stack({ ...fixture("environment"), title: "Shop (prod)" })], [], sources).blocks[0];
    expect([titled.title, titled.sourceLabel, titled.note]).toEqual(["Shop (prod)", "Fixture", null]);
    expect(environmentJoins([stack({ ...fixture("environment"), title: "Shop (prod)" })], sources).title.get("fx")).toBe("Shop (prod)");
    // An answer without `adds` or `title`: the same model with or without the listing.
    const plain = buildEnvironmentModel([stack()]);
    const listed = buildEnvironmentModel([stack()], [], sources);
    expect(listed).toEqual(plain);
    expect([plain.blocks[0].title, plain.blocks[0].note, plain.blocks[0].added]).toEqual(["Fixture", null, []]);
  });
});
