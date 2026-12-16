// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "./ipc";
import { ReviewerSection, endpointNote, outcomeLines, policyNote, type ReviewerApi } from "./reviewer_section";

const DEFAULT = "Flag downloads that run.";

function dto(over: Partial<ipc.ChangeReviewerDto> = {}): ipc.ChangeReviewerDto {
  return {
    enabled: false,
    baseUrl: "",
    model: "",
    approved: false,
    plainHttp: false,
    hasKey: false,
    policy: DEFAULT,
    policyIsDefault: true,
    policyApproved: false,
    defaultPolicy: DEFAULT,
    ...over,
  };
}

function fake(start: ipc.ChangeReviewerDto = dto()) {
  let state = start;
  const calls: Array<[string, unknown[]]> = [];
  const api: ReviewerApi = {
    get: vi.fn(async () => state),
    set: vi.fn(async (enabled: boolean, baseUrl: string, model: string) => {
      calls.push(["set", [enabled, baseUrl, model]]);
      state = { ...state, enabled, baseUrl, model, approved: true, plainHttp: baseUrl.startsWith("http://") };
      return state;
    }),
    setKey: vi.fn(async (key: string) => {
      calls.push(["setKey", [key]]);
      state = { ...state, hasKey: true };
      return state;
    }),
    clearKey: vi.fn(async () => {
      calls.push(["clearKey", []]);
      state = { ...state, hasKey: false };
      return state;
    }),
    setPolicy: vi.fn(async (policy: string | null) => {
      calls.push(["setPolicy", [policy]]);
      state = { ...state, policy: policy ?? DEFAULT, policyIsDefault: policy === null, policyApproved: policy !== null };
      return state;
    }),
    test: vi.fn(
      async (): Promise<ipc.ReviewOutcomeDto> => ({
        status: "not-reviewed",
        reason: "timeout",
        detail: "timed out reading response",
        truncation: null,
      }),
    ),
  };
  return { api, calls };
}

const flush = async (): Promise<void> => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};

function el<T extends HTMLElement>(s: ReviewerSection, sel: string): T {
  return s.element.querySelector<T>(sel)!;
}

describe("outcomeLines", () => {
  it("a missing review always reads as not reviewed, never as clean", () => {
    for (const reason of [
      "off",
      "not-approved",
      "not-configured",
      "timeout",
      "unreachable",
      "http-error",
      "refusal",
      "invalid-output",
    ] as const) {
      const lines = outcomeLines({ status: "not-reviewed", reason, detail: "d", truncation: null });
      expect(lines[0]).toMatch(/^Not reviewed: /);
      expect(lines.join(" ")).not.toMatch(/clean|safe|no concerns/i);
    }
  });

  it("a review lists its concerns, dropped references and the cut", () => {
    const lines = outcomeLines({
      status: "reviewed",
      summary: "Adds a hook.",
      concerns: [
        { file: "package.json", line: 6, severity: "high", why: "curl piped to sh" },
        { file: null, line: null, severity: "info", why: "small" },
      ],
      overall: "serious",
      droppedReferences: 2,
      droppedConcerns: 0,
      truncation: { shownLines: 10, totalLines: 40, omittedBytes: 900, omittedFiles: 1, contextCut: false },
    });
    expect(lines[0]).toBe("Reviewed: serious concerns.");
    expect(lines).toContain("[high] package.json line 6: curl piped to sh");
    expect(lines).toContain("[info]: small");
    expect(lines.join("\n")).toContain("2 file or line references");
    expect(lines.join("\n")).toContain("10 of 40 diff lines");
    // A review with no concerns of its own still says the app's findings stand.
    const quiet = outcomeLines({
      status: "reviewed",
      summary: "s",
      concerns: [],
      overall: "no-concerns",
      droppedReferences: 0,
      droppedConcerns: 0,
      truncation: null,
    });
    expect(quiet[0]).toContain("the app's own findings still stand");
  });
});

describe("policyNote", () => {
  it("an unapproved policy of your own says the default is used", () => {
    expect(policyNote(dto())).toBe("The default policy.");
    expect(policyNote(dto({ policy: "weak", policyIsDefault: false, policyApproved: false }))).toBe(
      "Your own policy is not approved with your key, so reviews use the default policy.",
    );
    expect(policyNote(dto({ policy: "mine", policyIsDefault: false, policyApproved: true }))).toBe(
      "Your own policy, approved with your key.",
    );
  });
});

describe("endpointNote", () => {
  it("says when the endpoint is not approved and when it is plain http", () => {
    expect(endpointNote(dto())).toBe("No endpoint set.");
    const unapproved = endpointNote(dto({ baseUrl: "http://10.0.0.5:8000/v1", model: "m", plainHttp: true }));
    expect(unapproved).toContain("Not approved with your key");
    expect(unapproved).toContain("not encrypted");
    expect(endpointNote(dto({ baseUrl: "https://x/v1", model: "m", approved: true, enabled: true }))).toBe(
      "Approved with your key. On.",
    );
  });
});

describe("ReviewerSection", () => {
  it("is off by default and shows the stored settings", async () => {
    const { api } = fake();
    const s = new ReviewerSection(api);
    await s.refresh();
    expect(el<HTMLSelectElement>(s, '[data-field="reviewerEnabled"]').value).toBe("off");
    expect(el<HTMLTextAreaElement>(s, '[data-field="reviewerPolicy"]').value).toBe(DEFAULT);
    expect(el(s, '[data-role="reviewerPolicyNote"]').textContent).toBe("The default policy.");
    expect(el(s, '[data-role="reviewerKeyNote"]').textContent).toBe("No key kept for this address.");
  });

  it("saves the endpoint and the switch together, and shows a refusal without changing what is stored", async () => {
    const { api, calls } = fake();
    const s = new ReviewerSection(api);
    document.body.appendChild(s.element);
    await s.refresh();
    el<HTMLInputElement>(s, '[data-field="reviewerUrl"]').value = "http://10.0.0.5:8000/v1";
    el<HTMLInputElement>(s, '[data-field="reviewerModel"]').value = "local";
    const sw = el<HTMLSelectElement>(s, '[data-field="reviewerEnabled"]');
    sw.value = "on";
    sw.dispatchEvent(new Event("change"));
    await flush();
    expect(calls.at(-1)).toEqual(["set", [true, "http://10.0.0.5:8000/v1", "local"]]);
    expect(el(s, '[data-role="reviewerEndpointNote"]').textContent).toContain("not encrypted");

    vi.mocked(api.set).mockRejectedValueOnce(new Error("plain http is only for this computer"));
    el<HTMLInputElement>(s, '[data-field="reviewerUrl"]').value = "http://api.example.com/v1";
    el<HTMLButtonElement>(s, '[data-action="saveReviewerEndpoint"]').click();
    await flush();
    expect(el(s, '[data-role="reviewerEndpointNote"]').textContent).toBe(
      "Not saved: plain http is only for this computer",
    );
    expect(el<HTMLInputElement>(s, '[data-field="reviewerUrl"]').value).toBe("http://10.0.0.5:8000/v1");
    s.element.remove();
  });

  it("sends the key once, clears the field, and never shows it again", async () => {
    const { api, calls } = fake(dto({ baseUrl: "https://x/v1", model: "m", approved: true }));
    const s = new ReviewerSection(api);
    await s.refresh();
    const key = el<HTMLInputElement>(s, '[data-field="reviewerKey"]');
    expect(key.type).toBe("password");
    key.value = "sk-123";
    el<HTMLButtonElement>(s, '[data-action="saveReviewerKey"]').click();
    await flush();
    expect(calls.at(-1)).toEqual(["setKey", ["sk-123"]]);
    expect(key.value).toBe("");
    expect(s.element.textContent).not.toContain("sk-123");
    expect(el(s, '[data-role="reviewerKeyNote"]').textContent).toBe("A key is kept for this address.");
    el<HTMLButtonElement>(s, '[data-action="clearReviewerKey"]').click();
    await flush();
    expect(calls.at(-1)).toEqual(["clearKey", []]);
  });

  it("edits the policy and resets it to the default", async () => {
    const { api, calls } = fake();
    const s = new ReviewerSection(api);
    await s.refresh();
    const policy = el<HTMLTextAreaElement>(s, '[data-field="reviewerPolicy"]');
    policy.value = "Flag every new shell script.";
    el<HTMLButtonElement>(s, '[data-action="saveReviewerPolicy"]').click();
    await flush();
    expect(calls.at(-1)).toEqual(["setPolicy", ["Flag every new shell script."]]);
    expect(el(s, '[data-role="reviewerPolicyNote"]').textContent).toBe("Your own policy, approved with your key.");
    el<HTMLButtonElement>(s, '[data-action="resetReviewerPolicy"]').click();
    await flush();
    expect(calls.at(-1)).toEqual(["setPolicy", [null]]);
    expect(policy.value).toBe(DEFAULT);
  });

  it("Test endpoint shows a failure as not reviewed", async () => {
    const { api } = fake(dto({ baseUrl: "https://x/v1", model: "m", approved: true }));
    const s = new ReviewerSection(api);
    await s.refresh();
    el<HTMLButtonElement>(s, '[data-action="testReviewer"]').click();
    await flush();
    const text = el(s, '[data-role="reviewerTestResult"]').textContent!;
    expect(text).toContain("Not reviewed: the endpoint did not answer in time.");
    expect(text).toContain("timed out reading response");
  });

  it("stays quiet outside the app", async () => {
    const s = new ReviewerSection({
      ...fake().api,
      get: async () => {
        throw new Error("no app");
      },
    });
    await expect(s.refresh()).resolves.toBeUndefined();
    expect(s.shown).toBeNull();
  });
});
