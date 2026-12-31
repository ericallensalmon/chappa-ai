// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import {
  APPROVAL_DOMAIN,
  AUTO_POST_DOMAIN,
  AutomationApprovalPage,
  autoPostVerdict,
  documentHash,
  documentLines,
  hashProblem,
  readableDiff,
  verdictFor,
  type AutomationApprovalApi,
} from "./approval";
import { stableJson } from "./definition";
import { sha256Hex } from "./sha256";
import { clone } from "./test-utils";

const SHIP = {
  label: "Ship it",
  entry: [{ at: "plan", on: "manual" }],
  steps: {
    plan: { kind: "agent", role: "planner", prompt: "Plan the change.", next: [{ otherwise: "build" }] },
    build: { kind: "script", run: "builtin:open-pr", next: [{ otherwise: "done" }] },
  },
};

/** The document the app sends for `def`: canonical bytes and their hash. */
function doc(def: unknown): ipc.AutomationShownDto {
  const bytes = stableJson({
    format: APPROVAL_DOMAIN,
    automations: { ship: def },
    roles: { planner: { id: 2, name: "planner", program: "agent" } },
    tools: {},
    commands: [{ step: "build", run: "builtin:open-pr" }],
  });
  return { bytes, hash: documentHash(bytes) };
}

function dto(over: Partial<ipc.AutomationReviewDto> = {}): ipc.AutomationReviewDto {
  return {
    id: "ship",
    label: "Ship it",
    file: "ship.yml",
    shown: doc(SHIP),
    previous: null,
    approved: false,
    problems: [],
    warnings: [],
    roles: [{ role: "planner", tool: 2 }],
    toolChoices: [{ id: 2, name: "planner" }],
    proposal: null,
    ...over,
  };
}

function fakeApi(review: () => ipc.AutomationReviewDto) {
  return {
    review: vi.fn(async () => review()),
    approve: vi.fn(async () => undefined),
    proposal: vi.fn(async () => review()),
    approveProposal: vi.fn(async () => undefined),
    decline: vi.fn(async () => undefined),
    mapRole: vi.fn(async () => undefined),
  };
}

async function openPage(r: ipc.AutomationReviewDto, kind: "stored" | "proposal" = "stored") {
  const api = fakeApi(() => r);
  const fake: AutomationApprovalApi = api;
  const page = new AutomationApprovalPage({ api: fake, onClose: () => undefined });
  document.body.appendChild(page.host);
  await page.open({ kind, id: kind === "proposal" ? "p1" : "ship" }, "Needs you");
  return { api, page };
}

const q = <T extends Element = HTMLElement>(page: AutomationApprovalPage, sel: string): T | null => page.host.querySelector<T>(sel);

afterEach(() => {
  document.body.replaceChildren();
});

describe("the document hash", () => {
  it("is sha256 over the domain, a NUL and the bytes, as the app takes it", () => {
    const enc = new TextEncoder();
    expect(sha256Hex(enc.encode(""))).toBe("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    expect(sha256Hex(enc.encode("abc"))).toBe("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    // The same vector the automation crate's tests hold.
    expect(documentHash('{"a":1}')).toBe("86399d784ccc807e6ca581d22b25eed46ddb1e55c90e9ecdf449be21a5c58f1f");
  });

  it("names bytes that do not match their hash", () => {
    const d = doc(SHIP);
    expect(hashProblem(d)).toBeNull();
    expect(hashProblem({ ...d, bytes: d.bytes.replace("Plan the change.", "Plan the change!") })).toMatch(/does not match/);
  });
});

describe("the readable diff", () => {
  it("puts each key on a line and text with line breaks one line per line", () => {
    const lines = documentLines(stableJson({ b: { c: "one\ntwo" }, a: [1, { d: true }] }));
    expect(lines).toEqual(["a:", "  - 1", "  -", "    d: true", "b:", "  c: |", "    one", "    two"]);
  });

  it("marks only what changed, and everything when there was no version before", () => {
    const before = doc(SHIP).bytes;
    const next = clone(SHIP);
    next.steps.plan.prompt = "Plan the whole change.";
    const diff = readableDiff(before, doc(next).bytes);
    expect(diff.filter((l) => l.mark === "removed").map((l) => l.text.trim())).toEqual(['prompt: "Plan the change."']);
    expect(diff.filter((l) => l.mark === "added").map((l) => l.text.trim())).toEqual(['prompt: "Plan the whole change."']);
    expect(readableDiff(null, before).every((l) => l.mark === "added")).toBe(true);
  });
});

describe("the approval screen", () => {
  it("a screen fed bytes whose hash does not match renders no Approve action", async () => {
    // Negative control: the same screen with matching bytes offers Approve.
    const good = await openPage(dto());
    const approve = q<HTMLButtonElement>(good.page, '[data-role="approve"]');
    expect(approve).not.toBeNull();
    expect(approve!.disabled).toBe(false);
    document.body.replaceChildren();

    const shown = doc(SHIP);
    const tampered = { ...shown, bytes: shown.bytes.replace("builtin:open-pr", "builtin:push-main") };
    const bad = await openPage(dto({ shown: tampered }));
    expect(q(bad.page, '[data-role="approve"]')).toBeNull();
    expect(q(bad.page, '[data-role="diagram"]')).toBeNull();
    expect(q(bad.page, '[data-role="diff"]')).toBeNull();
    expect(q(bad.page, '[data-role="hash-problem"]')?.textContent).toMatch(/does not match/);
    // A previous version that does not match its hash refuses the same way.
    const before = doc(SHIP);
    const worse = await openPage(dto({ previous: { ...before, hash: "0".repeat(64) } }));
    expect(q(worse.page, '[data-role="approve"]')).toBeNull();
  });

  it("draws the diagram, the diff and the approval from the same bytes the hash covers", async () => {
    const r = dto();
    const { api, page } = await openPage(r);
    const diff = q(page, '[data-role="diff"]')!.textContent ?? "";
    expect(diff).toContain('prompt: "Plan the change."');
    expect(diff).toContain("builtin:open-pr");
    expect(verdictFor(r, []).offerApprove).toBe(true);
    q<HTMLButtonElement>(page, '[data-role="approve"]')!.click();
    await vi.waitFor(() => expect(api.approve).toHaveBeenCalledWith("ship", r.shown.hash));
  });

  it("offers no enabled Approve while the diagram or the app reports problems", async () => {
    const broken = clone(SHIP);
    broken.steps.build.next = [{ otherwise: "nowhere" }];
    const a = await openPage(dto({ shown: doc(broken) }));
    expect(q<HTMLButtonElement>(a.page, '[data-role="approve"]')!.disabled).toBe(true);
    expect(q(a.page, '[data-role="problems"]')?.textContent).toMatch(/nowhere/);
    document.body.replaceChildren();
    const b = await openPage(dto({ problems: ["role `planner` is not mapped to an agent tool; choose one below"] }));
    expect(q<HTMLButtonElement>(b.page, '[data-role="approve"]')!.disabled).toBe(true);
    q<HTMLButtonElement>(b.page, '[data-role="approve"]')!.click();
    expect(b.api.approve).not.toHaveBeenCalled();
  });

  it("shows a change against the approved version, and nothing to approve once approved", async () => {
    const next = clone(SHIP);
    next.steps.plan.prompt = "Plan the whole change.";
    const { page } = await openPage(dto({ shown: doc(next), previous: doc(SHIP) }));
    const removed = [...page.host.querySelectorAll('[data-mark="removed"]')].map((e) => e.textContent);
    expect(removed).toHaveLength(1);
    expect(removed.join("\n")).toContain('"Plan the change."');
    expect(q(page, '[data-role="diff"]')!.textContent).toMatch(/What changed/);
    document.body.replaceChildren();
    const done = await openPage(dto({ approved: true }));
    expect(q(done.page, '[data-role="approve"]')).toBeNull();
  });

  it("maps a role from the screen and reads it again", async () => {
    const { api, page } = await openPage(dto());
    const select = q<HTMLSelectElement>(page, 'select[data-role="role"]')!;
    select.value = "";
    select.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(api.mapRole).toHaveBeenCalledWith("planner", null));
    await vi.waitFor(() => expect(api.review).toHaveBeenCalledTimes(2));
  });

  it("shows each mapped role's setup card, and an agent step's in its side panel", async () => {
    const asked: number[] = [];
    const card = (tool: number): ipc.AgentPostureCardDto => ({
      tool,
      toolName: "planner",
      posture: {
        runsAs: { kind: "you" },
        network: { state: "known", value: { kind: "anywhere" } },
        writes: { state: "known", value: { kind: "anywhere" } },
        commands: { state: "unknown", why: "its folder's agent settings have not been read yet" },
        tools: { state: "unknown", why: "its folder's agent settings have not been read yet" },
        accountSettings: { state: "unknown", why: "never read" },
        onItsOwn: { state: "unknown", why: "its folder's agent settings have not been read yet" },
        credentials: { env: [], wholeEnvironment: true, broker: { state: "known", value: [] } },
      },
      unsafeReasons: ["runs-as-you", "network-anywhere", "commands-without-asking"],
      folder: null,
      startedAtMs: null,
    });
    const r = dto();
    const page = new AutomationApprovalPage({
      api: fakeApi(() => r),
      onClose: () => undefined,
      posture: {
        card: async (tool) => {
          asked.push(tool);
          return card(tool);
        },
      },
    });
    document.body.appendChild(page.host);
    await page.open({ kind: "stored", id: "ship" }, "Needs you");
    await vi.waitFor(() => expect(q(page, '[data-role="roles"] [data-role="posture"]')).not.toBeNull());
    expect(q(page, '[data-role="roles"] [data-role="posture"]')!.textContent).toContain("runs as you: can use anything your account can");
    expect(asked).toEqual([2]);
    page.diagramView!.select({ kind: "step", step: "plan" });
    await vi.waitFor(() => expect(page.host.querySelector('.chappa-adiag-panel [data-role="posture"]')).not.toBeNull());
    expect(asked).toEqual([2, 2]);
    // A script step runs no agent tool: no card.
    page.diagramView!.select({ kind: "step", step: "build" });
    expect(page.host.querySelector('.chappa-adiag-panel [data-role="posture-slot"]')).toBeNull();
  });

  it("approves or declines a proposal with the agent's words shown as its own", async () => {
    const r = dto({ proposal: { id: "p1", agent: "agent 7", reason: "for your\u200b queue", replacesUnapproved: true } });
    const { api, page } = await openPage(r, "proposal");
    expect(q(page, '[data-role="reason"]')!.textContent).not.toContain("\u200b");
    expect(q(page, '[data-role="replaces"]')).not.toBeNull();
    const note = q<HTMLTextAreaElement>(page, '[data-role="note"]')!;
    note.value = "not now";
    note.dispatchEvent(new Event("input"));
    q<HTMLButtonElement>(page, '[data-role="decline"]')!.click();
    await vi.waitFor(() => expect(api.decline).toHaveBeenCalledWith("p1", "not now"));
    expect(api.approveProposal).not.toHaveBeenCalled();
  });
});

/** What automatic posting would cover, as the app sends it. */
function autoDoc(over: Record<string, unknown> = {}): ipc.AutomationShownDto {
  const bytes = stableJson({
    format: AUTO_POST_DOMAIN,
    automation: "ship",
    publish: { forge: "github", repos: "acme/*", branch_prefix: "automation/", writes: ["open-pr", "push"] },
    steps: { build: { kind: "script", run: "builtin:publish-pr" } },
    forge: { source: "github", writes: [{ op: "open-pr", path: "/api/writes/open-pr", service: "forge" }] },
    ...over,
  });
  return { bytes, hash: documentHash(bytes, AUTO_POST_DOMAIN) };
}

function autoDto(over: Partial<ipc.AutomationAutoPostDto> = {}): ipc.AutomationAutoPostDto {
  return { id: "ship", on: false, changed: false, shown: autoDoc(), problem: null, ...over };
}

async function openAuto(r: ipc.AutomationReviewDto, a: () => ipc.AutomationAutoPostDto) {
  const api = {
    ...fakeApi(() => r),
    autoPost: vi.fn(async () => a()),
    autoPostOn: vi.fn(async () => undefined),
    autoPostOff: vi.fn(async () => undefined),
  };
  const page = new AutomationApprovalPage({ api, onClose: () => undefined });
  document.body.appendChild(page.host);
  await page.open({ kind: "stored", id: "ship" }, "Automation");
  await vi.waitFor(() => expect(page.host.querySelector('[data-role="auto-post-state"]')).not.toBeNull());
  return { api, page };
}

describe("automatic posting on the approval screen", () => {
  it("automatic posting is off until turned on, and turning it on names exactly the hash of the document shown", async () => {
    const a = autoDto();
    const { api, page } = await openAuto(dto({ approved: true }), () => a);
    expect(q(page, '[data-role="auto-post-state"]')!.textContent).toMatch(/^Off/);
    expect(q(page, '[data-role="auto-post-document"]')!.textContent).toContain("acme/*");
    expect(q(page, '[data-role="auto-post-off"]')).toBeNull();
    q<HTMLButtonElement>(page, '[data-role="auto-post-on"]')!.click();
    await vi.waitFor(() => expect(api.autoPostOn).toHaveBeenCalledWith("ship", a.shown!.hash));
  });

  it("an automatic-posting document whose bytes do not match its hash offers no Turn on", async () => {
    // Negative control: the matching document offers it.
    expect(autoPostVerdict(autoDto(), true).offerOn).toBe(true);
    const shown = autoDoc();
    const tampered = { ...shown, bytes: shown.bytes.replace("acme/*", "*/*") };
    const { page } = await openAuto(dto({ approved: true }), () => autoDto({ shown: tampered }));
    expect(q(page, '[data-role="auto-post-on"]')).toBeNull();
    expect(q(page, '[data-role="auto-post-document"]')).toBeNull();
    expect(q(page, '[data-role="auto-post-problem"]')!.textContent).toMatch(/does not match/);
    // A document hashed under the approval tag is not an automatic-posting one.
    const bytes = autoDoc().bytes;
    expect(autoPostVerdict(autoDto({ shown: { bytes, hash: documentHash(bytes) } }), true).offerOn).toBe(false);
  });

  it("automatic posting cannot be turned on before the automation is approved, or while the app names a problem", async () => {
    const { page } = await openAuto(dto({ approved: false }), () => autoDto());
    expect(q(page, '[data-role="auto-post-on"]')).toBeNull();
    expect(q(page, '[data-role="auto-post-problem"]')!.textContent).toMatch(/approve the automation first/);
    expect(autoPostVerdict(autoDto({ shown: null, problem: "no trusted source is `github`" }), true).offerOn).toBe(false);
  });

  it("once a bound field changed it says so and offers Turn off and Turn on again", async () => {
    const { api, page } = await openAuto(dto({ approved: true }), () => autoDto({ changed: true }));
    expect(q(page, '[data-role="auto-post-changed"]')).not.toBeNull();
    expect(q(page, '[data-role="auto-post-on"]')).not.toBeNull();
    q<HTMLButtonElement>(page, '[data-role="auto-post-off"]')!.click();
    await vi.waitFor(() => expect(api.autoPostOff).toHaveBeenCalledWith("ship"));
  });
});
