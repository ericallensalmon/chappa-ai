// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { AutomationSetupSection, type AutomationSetupApi } from "./setup_section";

function setup(over: Partial<ipc.AutomationSetupDto> = {}): ipc.AutomationSetupDto {
  return {
    roles: [
      { role: "reviewer", about: "reviews a change and reports findings", tool: null, problem: null, usedBy: [] },
      { role: "worker", about: "makes the change", tool: 2, problem: null, usedBy: ["tiny"] },
    ],
    toolChoices: [{ id: 2, name: "agent" }],
    templates: [
      {
        from: "shipped",
        fromLabel: "Shipped with the app",
        id: "review-requests",
        version: 1,
        label: "Review pull requests that ask for me",
        description: "A reviewer reads each pull request.",
        roles: ["reviewer"],
        unmapped: ["reviewer"],
        problems: [],
        copies: [],
        suggestedId: "review-requests",
      },
    ],
    held: [],
    copies: [],
    ...over,
  };
}

function fakeApi(dto: ipc.AutomationSetupDto) {
  return {
    setup: vi.fn(async () => dto),
    mapRole: vi.fn(async () => undefined),
    use: vi.fn(async () => undefined),
    update: vi.fn(async () => "p1"),
    keep: vi.fn(async () => undefined),
  };
}

async function mounted(dto: ipc.AutomationSetupDto, openApproval = vi.fn()) {
  const api = fakeApi(dto);
  const fake: AutomationSetupApi = api;
  const s = new AutomationSetupSection({ api: fake, openApproval });
  document.body.appendChild(s.element);
  await s.load();
  return { s, api, openApproval };
}

function click(root: HTMLElement, action: string): void {
  const b = root.querySelector<HTMLButtonElement>(`[data-action="${action}"]`);
  if (!b) throw new Error(`no ${action}`);
  b.click();
}

const settle = () => new Promise((r) => setTimeout(r, 0));

describe("automation setup", () => {
  it("maps each role to an agent tool once", async () => {
    const { s, api } = await mounted(setup());
    const select = s.element.querySelector<HTMLSelectElement>('[data-role="role-tool"][data-name="reviewer"]')!;
    expect(select.value).toBe("");
    expect(s.element.querySelector<HTMLSelectElement>('[data-name="worker"]')!.value).toBe("2");
    select.value = "2";
    select.dispatchEvent(new Event("change"));
    await settle();
    expect(api.mapRole).toHaveBeenCalledWith("reviewer", 2);
    expect(api.setup).toHaveBeenCalledTimes(2);
  });

  it("copies a template under the typed id and opens its approval page", async () => {
    const { s, api, openApproval } = await mounted(setup());
    expect(s.element.querySelector('[data-role="template-roles"]')!.textContent).toContain("reviewer (not mapped)");
    const id = s.element.querySelector<HTMLInputElement>('[data-role="copy-id"]')!;
    expect(id.value).toBe("review-requests");
    id.value = "my-reviews";
    id.dispatchEvent(new Event("input"));
    click(s.element, "use-template");
    await settle();
    expect(api.use).toHaveBeenCalledWith("shipped", "review-requests", "my-reviews");
    expect(openApproval).toHaveBeenCalledWith({ kind: "stored", id: "my-reviews" });
  });

  it("refuses an id that is not one before asking the app", async () => {
    const { s, api } = await mounted(setup());
    const id = s.element.querySelector<HTMLInputElement>('[data-role="copy-id"]')!;
    id.value = "no spaces";
    click(s.element, "use-template");
    await settle();
    expect(api.use).not.toHaveBeenCalled();
    expect(s.element.querySelector('[data-role="status"]')!.textContent).toContain("letters, digits");
  });

  it("offers no Use for a template that does not pass its checks", async () => {
    const dto = setup();
    dto.templates[0].problems = ['example "x" ends at park, not done'];
    const { s } = await mounted(dto);
    expect(s.element.querySelector('[data-action="use-template"]')).toBeNull();
    expect(s.element.querySelector('[data-role="template-problems"]')!.textContent).toContain("ends at park");
  });

  it("reviews a template's new version on the approval page, or keeps the copy", async () => {
    const dto = setup({
      copies: [{ id: "tiny", label: "Tiny", fromLabel: "Project demo", template: "tiny", version: 1, latest: 2, update: true }],
    });
    const { s, api, openApproval } = await mounted(dto);
    expect(s.element.querySelector('[data-copy="tiny"]')!.textContent).toContain("version 2 is available");
    click(s.element, "review-update");
    await settle();
    expect(api.update).toHaveBeenCalledWith("tiny");
    expect(openApproval).toHaveBeenCalledWith({ kind: "proposal", id: "p1" });
    click(s.element, "keep-mine");
    await settle();
    expect(api.keep).toHaveBeenCalledWith("tiny");
  });

  it("shows a project's template text with its invisible characters made visible", async () => {
    const dto = setup();
    dto.templates[0].label = "Safe\u202eexe.yml";
    dto.held = [{ project: "demo\u200b", reason: "is not trusted as it is now" }];
    const { s } = await mounted(dto);
    const text = s.element.textContent ?? "";
    expect(text).not.toContain("\u202e");
    expect(text).not.toContain("\u200b");
    expect(s.element.querySelector('[data-role="held"]')!.textContent).toContain("not trusted");
  });

  it("asks nothing outside the app", async () => {
    const s = new AutomationSetupSection({});
    await s.load();
    expect(s.shown).toBeNull();
  });
});
