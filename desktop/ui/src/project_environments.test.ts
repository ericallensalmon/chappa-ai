// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type * as ipc from "./ipc";
import { EnvironmentsSection, projectEnvironmentsSection, type EnvironmentsApi } from "./project_environments";
import { buildNeedsYou } from "./sources/needs_you";

function env(over: Partial<ipc.EnvironmentDto> = {}): ipc.EnvironmentDto {
  return {
    name: "local",
    kind: "local",
    origin: "file",
    description: "The dev server on this machine",
    commands: [{ field: "check", line: "npm test" }],
    ports: [5173],
    exclusive: true,
    needs: [{ name: "cloud", problem: null }],
    useGate: "none",
    staleAfter: "1d",
    verify: { line: "./check.sh", when: "stale", agent: false },
    draft: null,
    derivedFrom: ["package.json"],
    status: "fresh",
    reasons: [],
    needsYou: [],
    verifiedUtc: "2026-12-01T10:00:00Z",
    renewedBy: "verify",
    lastVerify: { ok: true, atUtc: "2026-12-01T10:00:00Z", output: "" },
    verifying: false,
    heldBy: [],
    drafts: [],
    ...over,
  };
}

function dto(environments: ipc.EnvironmentDto[], over: Partial<ipc.EnvironmentsDto> = {}): ipc.EnvironmentsDto {
  return {
    projectId: 4,
    project: "app",
    environments,
    problem: null,
    untrusted: null,
    hooksRefusal: null,
    overlay: { path: "/cfg/environment-overlays/4.yml", exists: false, problem: null, trusted: false, hash: null, lines: [], hooksRefusal: null },
    ...over,
  };
}

function api(data: ipc.EnvironmentsDto): EnvironmentsApi & { calls: string[] } {
  const calls: string[] = [];
  return {
    calls,
    load: async () => data,
    verify: async (id, name) => void calls.push(`verify ${id} ${name}`),
    markVerified: async (id, name) => void calls.push(`mark ${id} ${name}`),
    draft: async (d, apply) => void calls.push(`draft ${d} ${apply}`),
    trustOverlay: async (id, hash) => void calls.push(`trust ${id} ${hash}`),
  };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

function click(root: HTMLElement, action: string): void {
  const b = root.querySelector<HTMLButtonElement>(`button[data-action="${action}"]`);
  expect(b, action).not.toBeNull();
  b!.click();
}

describe("the environments section of a project's settings", () => {
  it("shows what an environment is and that it is verified, with no update to confirm", async () => {
    const s = new EnvironmentsSection(api(dto([env()])));
    await s.show(4);
    const card = s.element.querySelector<HTMLElement>('[data-environment="local"]')!;
    expect(card.dataset.status).toBe("fresh");
    expect(card.textContent).toContain("check: npm test");
    expect(card.textContent).toContain("ports: 5173");
    expect(card.textContent).toContain("credential: cloud");
    expect(card.textContent).toContain("one automation run at a time");
    expect(card.querySelector('[data-action="apply"]')).toBeNull();
    expect(card.querySelector('[data-action="mark-verified"]')).toBeNull();
  });

  it("offers Verify now and Still right for a stale one, and says why it is stale", async () => {
    const a = api(dto([env({ status: "stale", reasons: ["`package.json` changed since it was verified"] })]));
    const s = new EnvironmentsSection(a);
    await s.show(4);
    expect(s.element.textContent).toContain("Stale: `package.json` changed");
    click(s.element, "verify");
    click(s.element, "mark-verified");
    await flush();
    expect(a.calls).toEqual(["verify 4 local", "mark 4 local"]);
  });

  it("applies a proposed update only when the person clicks Apply", async () => {
    const draft = { id: 9, title: "Update the environment `local` of app", body: "kind: local\nports: [5174]\n", createdUtc: "2026-12-02T00:00:00Z", current: true };
    const a = api(dto([env({ status: "needs-you", needsYou: ["its verify failed"], drafts: [draft], lastVerify: { ok: false, atUtc: "x", output: "port 5173 is taken" } })]));
    const s = new EnvironmentsSection(a);
    await s.show(4);
    expect(s.element.querySelector('[data-role="verify-output"]')!.textContent).toBe("port 5173 is taken");
    expect(s.element.textContent).toContain("ports: [5174]");
    await flush();
    expect(a.calls).toEqual([]);
    click(s.element, "apply");
    await flush();
    expect(a.calls).toEqual(["draft 9 true"]);
  });

  it("offers no Apply for an update drafted against an older description", async () => {
    const draft = { id: 9, title: "Update", body: "kind: local\n", createdUtc: "t", current: false };
    const s = new EnvironmentsSection(api(dto([env({ drafts: [draft] })])));
    await s.show(4);
    expect(s.element.querySelector('[data-action="apply"]')).toBeNull();
    expect(s.element.querySelector('[data-action="discard"]')).not.toBeNull();
  });

  it("runs nothing from an untrusted file and offers no verify there", async () => {
    const s = new EnvironmentsSection(api(dto([env({ status: "stale" })], { untrusted: "app's chappa.yml is not trusted as it is now" })));
    await s.show(4);
    expect(s.element.textContent).toContain("Nothing here runs");
    expect(s.element.querySelector('[data-action="verify"]')).toBeNull();
  });

  it("does not offer to run an agent-prompt verify", async () => {
    const s = new EnvironmentsSection(api(dto([env({ status: "stale", verify: { line: "agent: Check it", when: "stale", agent: true } })])));
    await s.show(4);
    expect(s.element.querySelector('[data-action="verify"]')).toBeNull();
    expect(s.element.textContent).toContain("shown, not run by the app");
  });

  it("trusts the overlay with the hash that was shown, and never while it has a problem", async () => {
    const overlay = { path: "/cfg/o.yml", exists: true, problem: null, trusted: false, hash: "h1", lines: ["Environment `mine` verify: ./mine.sh"], hooksRefusal: "not trusted" };
    const a = api(dto([], { overlay }));
    const s = new EnvironmentsSection(a);
    await s.show(4);
    expect(s.element.textContent).toContain("Environment `mine` verify: ./mine.sh");
    click(s.element, "trust-overlay");
    await flush();
    expect(a.calls).toEqual(["trust 4 h1"]);
    const broken = new EnvironmentsSection(api(dto([], { overlay: { ...overlay, problem: "the overlay: processes: is not allowed" } })));
    await broken.show(4);
    expect(broken.element.querySelector('[data-action="trust-overlay"]')).toBeNull();
  });

  it("writes text from hooks as text, never as markup", async () => {
    const s = new EnvironmentsSection(api(dto([env({ description: "<img src=x onerror=alert(1)>" })])));
    await s.show(4);
    expect(s.element.querySelector("img")).toBeNull();
  });
});

describe("project environments in Needs you", () => {
  it("lists each environment that waits, opening the project's settings", () => {
    const open = vi.fn();
    const section = projectEnvironmentsSection([
      { waiting: { projectId: 4, project: "app", environment: "local", why: "its verify failed; a proposed update waits for your confirmation", draftId: 9 }, open },
    ])!;
    expect(section.rows).toHaveLength(1);
    expect(section.rows[0]!.title).toBe("app · local");
    expect(section.rows[0]!.counted).toBe(true);
    section.rows[0]!.local!.run();
    expect(open).toHaveBeenCalled();
    const model = buildNeedsYou({
      terminals: [],
      work: [],
      prs: null,
      attention: [],
      projectEnvironments: [{ waiting: { projectId: 4, project: "app", environment: null, why: "its personal environment overlay is not trusted as it is", draftId: null }, open }],
    });
    expect(model.sections.some((s) => s.id === "project-environments")).toBe(true);
    expect(model.count).toBe(1);
  });

  it("has no section when nothing waits", () => {
    expect(projectEnvironmentsSection([])).toBeNull();
  });
});
