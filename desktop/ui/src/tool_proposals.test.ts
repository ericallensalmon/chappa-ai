// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { AgentToolsStore, templateFor, type AgentTool, type AgentToolsApi } from "./agent_tools";
import { AgentsSection } from "./agents_section";
import type * as ipc from "./ipc";
import { BACK_ARROW_CLASS } from "./page_header";
import { SECURITY } from "./security_palette";
import { buildNeedsYou, toolProposalSection } from "./sources/needs_you";
import { stubSettings } from "./term/test-utils";
import { contrastRatio } from "./theme";
import { ToolProposalPage, fieldChanged, itemTitle, type ToolProposalsApi } from "./tool_proposals";

const FLUSH = () => new Promise((r) => setTimeout(r, 0));

function tool(over: Partial<AgentTool> = {}): AgentTool {
  return { ...templateFor("claude", "other"), name: "reviewer", instructions: "You review.\nOnly.", ...over };
}

function item(over: Partial<ipc.ToolProposalItemDto> = {}): ipc.ToolProposalItemDto {
  return {
    index: 0,
    base: null,
    tool: tool(),
    included: true,
    edited: false,
    problem: null,
    callouts: [
      { kind: "new-program", text: "Runs `claude`, a program none of your saved tools runs." },
      { kind: "outside", text: "Runs on this computer as you, outside a container." },
    ],
    fields: [
      { key: "name", label: "Name", value: ["reviewer"], before: null },
      { key: "args", label: "Args", value: ["--a", "<img src=x>", "b\u202ec"], before: null },
      { key: "instructions", label: "Instructions", value: ["You review.", "Only."], before: null },
      { key: "run_as", label: "Runs as account", value: [], before: null },
    ],
    leftToDo: ["Set the model servers."],
    ...over,
  };
}

function proposal(over: Partial<ipc.ToolProposalDto> = {}): ipc.ToolProposalDto {
  return { id: "p1", agent: "lead", processId: 7, reason: "<b>needed</b>", items: [item()], hash: "h1", ...over };
}

function fakeApi(over: Partial<ToolProposalsApi> = {}): ToolProposalsApi {
  return {
    open: vi.fn(async () => proposal()),
    edit: vi.fn(async () => proposal({ hash: "h2", items: [item({ edited: true })] })),
    include: vi.fn(async (_id: string, _i: number, included: boolean) =>
      proposal({ hash: included ? "h1" : "h3", items: [item({ included })] }),
    ),
    save: vi.fn(async () => [{ id: 4, name: "reviewer" }]),
    decline: vi.fn(async () => undefined),
    ...over,
  };
}

async function opened(api: ToolProposalsApi, over: Partial<ConstructorParameters<typeof ToolProposalPage>[0]> = {}) {
  const page = new ToolProposalPage({ api, edit: () => undefined, onClose: () => undefined, ...over });
  document.body.appendChild(page.host);
  await page.open("p1", "Needs you");
  return page;
}

const q = (host: ParentNode, role: string) => host.querySelector<HTMLElement>(`[data-role="${role}"]`)!;

afterEach(() => document.body.replaceChildren());

describe("the review page for proposed agent tools", () => {
  it("leads with every callout, in the open and in the fixed security colours", async () => {
    const page = await opened(fakeApi());
    const body = q(page.host, "body");
    const box = body.firstElementChild as HTMLElement;
    expect(box.dataset.role).toBe("callouts");
    expect([...box.querySelectorAll("li")].map((l) => l.dataset.kind)).toEqual(["new-program", "outside"]);
    // Nothing on the page is folded away.
    expect(page.host.querySelector("details, [hidden], [aria-expanded]")).toBeNull();
    // No theme token anywhere on it, and readable callouts.
    for (const e of [page.host, ...page.host.querySelectorAll("*")]) {
      expect(e.getAttribute("style") ?? "").not.toContain("var(");
    }
    expect(contrastRatio(SECURITY.unprotectedFg, SECURITY.unprotectedBg)!).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(SECURITY.title, SECURITY.control)!).toBeGreaterThanOrEqual(4.5);
  });

  it("shows every field whole, hidden characters drawn, and the agent's reason as its own words", async () => {
    const page = await opened(fakeApi());
    expect(page.host.querySelector("b, img")).toBeNull();
    expect(q(page.host, "reason").textContent).toBe("<b>needed</b>");
    expect(page.host.textContent).toContain("its own words, not checked");
    const args = page.host.querySelector('[data-field="args"]')!;
    expect(args.textContent).toContain("<img src=x>");
    expect(args.textContent).toContain("b\\u{202e}c");
    expect(page.host.querySelector('[data-field="instructions"]')!.textContent).toBe("You review.Only.");
    expect(page.host.querySelector('[data-field="run_as"]')!.textContent).toBe("(none)");
    expect(q(page.host, "leftToDo").textContent).toContain("Set the model servers.");
  });

  it("a change shows the stored value and the new one, for the fields that differ", async () => {
    const changed = item({
      base: tool({ id: 3, name: "old" }),
      fields: [
        { key: "args", label: "Args", value: ["--new"], before: ["--old"] },
        { key: "program", label: "Program", value: ["claude"], before: ["claude"] },
      ],
    });
    const page = await opened(fakeApi({ open: vi.fn(async () => proposal({ items: [changed] })) }));
    expect(page.host.querySelector('[data-field="args"]')!.textContent).toBe("now--oldbecomes--new");
    expect(page.host.querySelector('[data-field="program"]')!.textContent).toBe("claude");
    expect(itemTitle(changed)).toBe("Change to old, renamed reviewer");
    expect(fieldChanged({ key: "a", label: "a", value: [], before: ["x"] })).toBe(true);
    expect(fieldChanged({ key: "a", label: "a", value: ["x"], before: null })).toBe(false);
  });

  it("saves exactly the page shown, and offers the new page when it moved on", async () => {
    let stale = true;
    const api = fakeApi({
      save: vi.fn(async () => {
        if (stale) {
          stale = false;
          throw "the proposal changed since this page was shown; read it again before you save";
        }
        return [{ id: 4, name: "reviewer" }];
      }),
    });
    const onDone = vi.fn();
    const onSaved = vi.fn();
    const page = await opened(api, { onDone, onSaved });
    q(page.host, "include").click();
    await FLUSH();
    // Every tool left out: nothing to save.
    expect((q(page.host, "save") as HTMLButtonElement).disabled).toBe(true);
    q(page.host, "include").click();
    await FLUSH();
    q(page.host, "save").click();
    await FLUSH();
    expect(api.save).toHaveBeenLastCalledWith("p1", "h1");
    expect(onSaved).not.toHaveBeenCalled();
    q(page.host, "reload").click();
    await FLUSH();
    expect(api.open).toHaveBeenCalledTimes(2);
    q(page.host, "save").click();
    await FLUSH();
    expect(onSaved).toHaveBeenCalledTimes(1);
    expect(onDone).toHaveBeenCalledWith("Saved reviewer");
    expect(page.isOpen()).toBe(false);
  });

  it("a tool that cannot be saved as it is blocks the save until it is left out", async () => {
    const page = await opened(
      fakeApi({ open: vi.fn(async () => proposal({ items: [item({ problem: "no such agent tool: 3" })] })) }),
    );
    expect(q(page.host, "problem").textContent).toContain("no such agent tool: 3");
    expect((q(page.host, "save") as HTMLButtonElement).disabled).toBe(true);
  });

  it("declines with the note, and leaves by the back arrow with the proposal still waiting", async () => {
    const api = fakeApi();
    const onClose = vi.fn();
    const page = await opened(api, { onClose });
    const arrow = page.host.firstElementChild!.firstElementChild as HTMLButtonElement;
    expect(arrow.classList.contains(BACK_ARROW_CLASS)).toBe(true);
    arrow.click();
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(api.decline).not.toHaveBeenCalled();
    await page.open("p1", "Needs you");
    const note = q(page.host, "note") as HTMLTextAreaElement;
    note.value = "too wide";
    note.dispatchEvent(new Event("input"));
    q(page.host, "decline").click();
    await FLUSH();
    expect(api.decline).toHaveBeenCalledWith("p1", "too wide");
    expect(page.isOpen()).toBe(false);
  });

  it("an edit in the agent tool form goes back to the proposal, never to the saved tools", async () => {
    const upsert = vi.fn(async (t: AgentTool) => t);
    const store = new AgentToolsStore({
      listAgentTools: async () => ({ tools: [], machine_mode_types: ["claude"] }),
      upsertAgentTool: upsert,
      deleteAgentTool: async () => undefined,
      parseAgentCommand: async () => {
        throw new Error("unused");
      },
    } as unknown as AgentToolsApi);
    const settings = stubSettings();
    await settings.store.load();
    const section = new AgentsSection({ store, settings: settings.store, modalContainer: document.body });
    let refuse = true;
    const api = fakeApi({
      edit: vi.fn(async () => {
        if (refuse) {
          refuse = false;
          throw "program is refused";
        }
        return proposal({ hash: "h2", items: [item({ edited: true })] });
      }),
    });
    const page = await opened(api, { edit: (t, save) => section.editProposed(t, save) });
    q(page.host, "edit").click();
    const modal = section.modalElement!;
    expect(modal.getAttribute("aria-label")).toBe("Edit proposed agent tool");
    modal.querySelector<HTMLInputElement>('[data-field="name"]')!.value = "careful";
    const save = modal.querySelector<HTMLButtonElement>('[data-action="saveAgent"]')!;
    save.click();
    await FLUSH();
    expect(modal.querySelector(".chappa-agent-modal-error")!.textContent).toBe("program is refused");
    save.click();
    await FLUSH();
    expect(section.modalElement).toBeNull();
    expect(api.edit).toHaveBeenLastCalledWith("p1", 0, expect.objectContaining({ name: "careful" }));
    expect(upsert).not.toHaveBeenCalled();
    expect(page.host.textContent).toContain("edited by you");
  });
});

describe("Needs you", () => {
  it("lists a proposal of agent tools with the names and the reason as text, and opens its page", () => {
    const open = vi.fn();
    const ask = { id: "p1", agent: "lead", processId: 7, tools: ["a", "b\u200b"], reason: "one\ntwo", ageSecs: 5 };
    const section = toolProposalSection([{ ask, open }])!;
    expect(section.rows[0].title).toBe("lead proposes 2 agent tools");
    expect(section.rows[0].detail).toContain("a, b\\u{200b}");
    expect(section.rows[0].counted).toBe(true);
    section.rows[0].local!.run();
    expect(open).toHaveBeenCalled();
    expect(toolProposalSection([])).toBeNull();
    const model = buildNeedsYou({ terminals: [], work: [], prs: null, attention: [], toolProposals: [{ ask, open }] });
    expect(model.count).toBe(1);
  });
});
