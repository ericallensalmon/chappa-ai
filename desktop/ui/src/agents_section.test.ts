// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { SettingsPane } from "./settings_pane";
import { AgentsSection, mcpServerNote } from "./agents_section";
import {
  AgentToolsStore,
  CLAUDE_ALT_SCREEN_ENV,
  instructionsRoute,
  mcpRoute,
  runtimeSummary,
  templateFor,
  type AgentTool,
  type AgentToolsApi,
  type AgentToolsListing,
} from "./agent_tools";
import { stubSettings } from "./term/test-utils";
import type { AccountReportDto } from "./ipc";

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

function docker(id: number, over: Partial<AgentTool> = {}): AgentTool {
  return {
    id,
    name: "worker",
    tool_type: "opencode",
    program: "opencode",
    args: ["-m", "gateway/model-fast"],
    model: "model-fast",
    runtime: { kind: "docker_exec", container: "dev-worker", user: "dev", workdir: "/workspace/app", tty: true, max_busy_in_container: 1 },
    env: {},
    enabled: true,
    max_busy: null,
    transport: "tty",
    resume_argv: ["-s", "{session_id}"],
    prompt_argv: [],
    session_capture: { kind: "json" },
    ...over,
  };
}

function fakeApi(initial: AgentTool[]) {
  let tools = initial.map((t) => ({ ...t }));
  let nextId = 100;
  const api: AgentToolsApi & { tools: () => AgentTool[] } = {
    tools: () => tools,
    listAgentTools: vi.fn(async () => ({ tools: tools.map((t) => ({ ...t })), machine_mode_types: ["claude", "opencode"] as const })),
    upsertAgentTool: vi.fn(async (t: AgentTool) => {
      if (t.program.trim() === "") throw new Error("program is required");
      const stored = { ...t, id: t.id || nextId++ };
      const i = tools.findIndex((x) => x.id === stored.id);
      if (i >= 0) tools[i] = stored;
      else tools.push(stored);
      return stored;
    }),
    deleteAgentTool: vi.fn(async (id: number) => {
      tools = tools.filter((t) => t.id !== id);
    }),
    parseAgentCommand: vi.fn(async (line: string) => ({
      tool: docker(0, { name: "opencode · model-fast" }),
      docker_detected: line.startsWith("docker exec"),
      warnings: line.startsWith("docker exec") ? [] : ["could not detect container"],
    })),
  };
  return api;
}

async function section(initial: AgentTool[] = []) {
  const api = fakeApi(initial);
  const store = new AgentToolsStore(api);
  const settings = stubSettings();
  await settings.store.load();
  const host = document.createElement("div");
  document.body.appendChild(host);
  const el = new AgentsSection({ store, settings: settings.store, modalContainer: host });
  host.appendChild(el.element);
  el.activate();
  await FLUSH();
  return { api, store, settings, host, section: el };
}

const field = <T extends HTMLElement>(root: ParentNode, name: string): T =>
  root.querySelector<T>(`[data-field="${name}"]`)!;
const action = (root: ParentNode, name: string): HTMLButtonElement =>
  root.querySelector<HTMLButtonElement>(`[data-action="${name}"]`)!;

describe("Agents settings section", () => {
  it("renders every tool with name, type, model, runtime summary and enabled toggle; the toggle persists", async () => {
    const { api, host, section: s } = await section([docker(3), docker(4, { name: "Writer", tool_type: "claude", program: "claude", model: null, runtime: { kind: "host" }, enabled: false })]);
    const rows = host.querySelectorAll<HTMLElement>(".chappa-agent-row");
    expect(rows.length).toBe(2);
    expect(rows[0].querySelector(".chappa-agent-name")?.textContent).toBe("worker");
    expect(rows[0].querySelector(".chappa-agent-type")?.textContent).toBe("opencode");
    expect(rows[0].querySelector(".chappa-agent-model")?.textContent).toBe("model-fast");
    expect(rows[0].querySelector(".chappa-agent-runtime")?.textContent).toBe("docker: dev-worker (-u dev, -w /workspace/app)");
    expect(rows[1].querySelector(".chappa-agent-runtime")?.textContent).toBe("host");
    expect(field<HTMLInputElement>(rows[1], "enabled").checked).toBe(false);
    // Enabling persists immediately (no Save for the list).
    const toggle = field<HTMLInputElement>(rows[1], "enabled");
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.upsertAgentTool).toHaveBeenCalledTimes(1);
    expect(api.tools()[1].enabled).toBe(true);
    expect(runtimeSummary({ kind: "docker_exec", container: "c", tty: false })).toBe("docker: c (no tty)");
    s.dispose();
  });

  it("the claude template shows the alt-screen env row, and it survives an edit", async () => {
    const { api, host, section: s } = await section([]);
    expect(templateFor("claude").env[CLAUDE_ALT_SCREEN_ENV]).toBe("1");
    // On Windows the npm-installed CLIs default to their .cmd shim (the bare
    // name resolves to the POSIX script beside it); .exe tools stay bare.
    expect(templateFor("claude", "windows").program).toBe("claude.cmd");
    expect(templateFor("gemini", "windows").program).toBe("gemini.cmd");
    expect(templateFor("opencode", "windows").program).toBe("opencode");
    expect(templateFor("claude", "other").program).toBe("claude");
    expect(templateFor("custom", "windows").program).toBe("");
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    expect(modal).not.toBeNull();
    expect(field<HTMLInputElement>(modal, "program").value).toBe("claude");
    const envRows = modal.querySelectorAll<HTMLElement>(".chappa-agent-env-row");
    expect(envRows.length).toBe(1);
    expect(field<HTMLInputElement>(envRows[0], "envKey").value).toBe(CLAUDE_ALT_SCREEN_ENV);
    expect(field<HTMLInputElement>(envRows[0], "envValue").value).toBe("1");
    // Edit something else, save: the env row is still there in what Rust gets.
    field<HTMLInputElement>(modal, "name").value = "claude · opus";
    field<HTMLInputElement>(modal, "model").value = "opus";
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.upsertAgentTool).toHaveBeenCalledTimes(1);
    const saved = api.tools()[0];
    expect(saved.name).toBe("claude · opus");
    expect(saved.model).toBe("opus");
    expect(saved.env).toEqual({ [CLAUDE_ALT_SCREEN_ENV]: "1" });
    expect(saved.runtime).toEqual({ kind: "host" });
    expect(s.modalElement).toBeNull();

    // …and the row can be DELETED (the default is user-controlled): reopen,
    // remove it, save → no env at all.
    action(host, "editAgent").click();
    action(s.modalElement!, "removeEnv").click();
    action(s.modalElement!, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[0].env).toEqual({});
    s.dispose();
  });

  it("validates: program required, container required for Docker, args one per line verbatim", async () => {
    const { api, host, section: s } = await section([]);
    field<HTMLSelectElement>(host, "newAgentType").value = "custom";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(modal.querySelector<HTMLElement>(".chappa-agent-modal-error")?.textContent).toMatch(/Program is required/);
    expect(api.upsertAgentTool).not.toHaveBeenCalled();
    field<HTMLInputElement>(modal, "program").value = "mytool";
    // Docker without a container is refused too.
    modal.querySelectorAll<HTMLButtonElement>('[data-field="runtime"] button')[1].click();
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(modal.querySelector<HTMLElement>(".chappa-agent-modal-error")?.textContent).toMatch(/Container is required/);
    expect(api.upsertAgentTool).not.toHaveBeenCalled();
    field<HTMLInputElement>(modal, "container").value = "box";
    field<HTMLInputElement>(modal, "user").value = "me";
    field<HTMLInputElement>(modal, "max_busy_in_container").value = "2";
    field<HTMLTextAreaElement>(modal, "args").value = "--prompt\ntwo words here\n";
    field<HTMLInputElement>(modal, "max_busy").value = "1";
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.upsertAgentTool).toHaveBeenCalledTimes(1);
    const saved = api.tools()[0];
    expect(saved.program).toBe("mytool");
    expect(saved.name).toBe("mytool");
    expect(saved.args).toEqual(["--prompt", "two words here"]);
    expect(saved.runtime).toEqual({ kind: "docker_exec", container: "box", user: "me", workdir: null, tty: true, max_busy_in_container: 2 });
    expect(saved.max_busy).toBe(1);
    expect(saved.tool_type).toBe("custom");
    s.dispose();
  });

  it("the paste box prefills the modal from the parser, warnings included", async () => {
    const { api, host, section: s } = await section([]);
    const input = field<HTMLInputElement>(host, "agentCommand");
    input.value = "docker exec -u dev -it -w /workspace/app dev-worker opencode -m gateway/model-fast";
    action(host, "addFromCommand").click();
    await FLUSH();
    expect(api.parseAgentCommand).toHaveBeenCalledWith(input.value || expect.any(String));
    const modal = s.modalElement!;
    expect(field<HTMLInputElement>(modal, "program").value).toBe("opencode");
    expect(field<HTMLInputElement>(modal, "name").value).toBe("opencode · model-fast");
    expect(field<HTMLInputElement>(modal, "model").value).toBe("model-fast");
    expect(field<HTMLTextAreaElement>(modal, "args").value).toBe("-m\ngateway/model-fast");
    expect(field<HTMLInputElement>(modal, "container").value).toBe("dev-worker");
    expect(field<HTMLInputElement>(modal, "user").value).toBe("dev");
    expect(field<HTMLInputElement>(modal, "workdir").value).toBe("/workspace/app");
    // The docker rows are revealed (Docker is the active runtime).
    expect(field<HTMLInputElement>(modal, "container").closest<HTMLElement>("div")!.style.display).not.toBe("none");
    expect(modal.querySelector(".chappa-agent-modal-warning")).toBeNull();
    action(modal, "cancelAgent").click();
    expect(s.modalElement).toBeNull();

    // An unclassifiable string still opens the modal, flagged.
    input.value = "something odd";
    action(host, "addFromCommand").click();
    await FLUSH();
    expect(s.modalElement!.querySelector(".chappa-agent-modal-warning")?.textContent).toMatch(/could not detect container/);
    s.dispose();
  });

  it("delete shows Rust's refusal naming the live processes and keeps the row", async () => {
    const { api, host, section: s } = await section([docker(3)]);
    (api.deleteAgentTool as ReturnType<typeof vi.fn>).mockImplementationOnce(async () => {
      throw new Error("agent tool 3 is in use by a live agent: worker · build (process 7) — close it first");
    });
    action(host, "deleteAgent").click();
    await FLUSH();
    const error = host.querySelector<HTMLElement>(".chappa-agent-error")!;
    expect(error.style.display).not.toBe("none");
    expect(error.textContent).toMatch(/worker · build \(process 7\)/);
    expect(host.querySelectorAll(".chappa-agent-row").length).toBe(1);
    // Once nothing references it, the delete goes through and the error clears.
    action(host, "deleteAgent").click();
    await FLUSH();
    expect(host.querySelectorAll(".chappa-agent-row").length).toBe(0);
    expect(error.style.display).toBe("none");
    s.dispose();
  });

  it("review: an edit of args survives a later Enabled toggle (handlers read the store, rows re-sign on every field)", async () => {
    const { api, host, section: s } = await section([docker(3)]);
    // Edit ONLY the args (name/type/model/runtime/enabled — the old
    // signature fields — all unchanged).
    action(host, "editAgent").click();
    const modal = s.modalElement!;
    field<HTMLTextAreaElement>(modal, "args").value = "-m\ngateway/model-large\n--verbose";
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[0].args).toEqual(["-m", "gateway/model-large", "--verbose"]);
    // Now toggle Enabled from the row: the upsert must carry the NEW args,
    // not the closure's stale copy (which used to silently revert the edit).
    const toggle = field<HTMLInputElement>(host.querySelector(".chappa-agent-row")!, "enabled");
    toggle.checked = false;
    toggle.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.upsertAgentTool).toHaveBeenCalledTimes(2);
    const sent = (api.upsertAgentTool as ReturnType<typeof vi.fn>).mock.calls[1][0] as AgentTool;
    expect(sent.enabled).toBe(false);
    expect(sent.args).toEqual(["-m", "gateway/model-large", "--verbose"]);
    expect(api.tools()[0]).toMatchObject({ enabled: false, args: ["-m", "gateway/model-large", "--verbose"] });
    // Edit again → the reopened modal shows the stored args (row re-signed).
    action(host, "editAgent").click();
    expect(field<HTMLTextAreaElement>(s.modalElement!, "args").value).toBe("-m\ngateway/model-large\n--verbose");
    action(s.modalElement!, "cancelAgent").click();
    s.dispose();
  });

  it("lists agents by name, ignoring case and with numbers in order, whatever order they were added in", async () => {
    const names = ["worker 10", "Reviewer", "worker 2", "planner"];
    const { api, host, store, section: s } = await section(names.map((name, i) => docker(i + 1, { name, enabled: name !== "planner" })));
    const shown = (): (string | null)[] => [...host.querySelectorAll(".chappa-agent-name")].map((n) => n.textContent);
    expect(shown()).toEqual(["planner", "Reviewer", "worker 2", "worker 10"]);
    expect(store.enabled().map((t) => t.name)).toEqual(["Reviewer", "worker 2", "worker 10"]);
    // A renamed agent moves to its new place.
    await store.upsert({ ...api.tools()[0], name: "a worker" });
    expect(shown()).toEqual(["a worker", "planner", "Reviewer", "worker 2"]);
    s.dispose();
  });

  it("the form's back arrow stays at the top and closes it without saving", async () => {
    const { api, host, section: s } = await section([docker(3)]);
    action(host, "editAgent").click();
    const modal = s.modalElement!;
    const header = modal.querySelector<HTMLElement>(".chappa-agent-modal-header")!;
    expect(header.style.position).toBe("sticky");
    expect(header.textContent).toContain("Edit agent tool");
    field<HTMLInputElement>(modal, "name").value = "changed";
    const arrow = header.querySelector<HTMLButtonElement>("[data-back]")!;
    expect(arrow.getAttribute("aria-label")).toBe("Back to the agent list");
    arrow.click();
    await FLUSH();
    expect(s.modalElement).toBeNull();
    expect(api.upsertAgentTool).not.toHaveBeenCalled();
    s.dispose();
  });

  it("Duplicate opens the new-tool dialog with the source's settings and saves a second tool", async () => {
    const source = docker(3, {
      env: { FOO: "bar" },
      prompt_argv: ["--", "{prompt}"],
      agent_args_allowed: ["--verbose"],
      max_busy: 2,
    });
    const { api, host, section: s } = await section([source]);
    action(host, "duplicateAgent").click();
    const modal = s.modalElement!;
    expect(modal.getAttribute("aria-label")).toBe("New agent tool");
    expect(field<HTMLInputElement>(modal, "name").value).toBe("worker copy");
    // Cancelling stores nothing.
    action(modal, "cancelAgent").click();
    await FLUSH();
    expect(api.upsertAgentTool).not.toHaveBeenCalled();
    action(host, "duplicateAgent").click();
    action(s.modalElement!, "saveAgent").click();
    await FLUSH();
    expect(api.tools().length).toBe(2);
    const [original, copy] = api.tools();
    expect(original).toEqual(source);
    expect(copy.id).not.toBe(source.id);
    expect(copy).toMatchObject({ ...source, id: copy.id, name: "worker copy" });
    s.dispose();
  });

  it("instructions are saved as typed, copied by Duplicate, and the form says when a program gets none", async () => {
    const text = "You review.\nSay \"no\" to 100%.\n";
    const source = docker(3, { tool_type: "claude", instructions: text });
    const { api, host, section: s } = await section([source]);
    action(host, "duplicateAgent").click();
    let modal = s.modalElement!;
    const box = field<HTMLTextAreaElement>(modal, "instructions");
    expect(box.value).toBe(text);
    expect(box.dataset.passed).toBe("true");
    box.value = `${text}More.`;
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[1].instructions).toBe(`${text}More.`);
    expect(api.tools()[0].instructions).toBe(text);

    action(host, "editAgent").click();
    modal = s.modalElement!;
    const type = field<HTMLSelectElement>(modal, "tool_type");
    type.value = "custom";
    type.dispatchEvent(new Event("change", { bubbles: true }));
    expect(field<HTMLTextAreaElement>(modal, "instructions").dataset.passed).toBe("false");
    expect(modal.querySelector(".chappa-agent-instructions-hint")!.textContent).toContain("Not passed");
    s.dispose();
  });

  it("the MCP server is on unless switched off, and the form says what this program really gets", async () => {
    const source = docker(3, { tool_type: "claude", args: [], runtime: { kind: "host" } });
    const { host, api, section: s } = await section([source]);
    host.querySelector<HTMLButtonElement>('[data-action="editAgent"]')!.click();
    let modal = s.modalElement!;
    const say = (): string => modal.querySelector(".chappa-agent-mcp-hint")!.textContent ?? "";
    expect(field<HTMLInputElement>(modal, "mcp").checked).toBe(true);
    expect(say()).toContain("Passed at every start");
    const type = field<HTMLSelectElement>(modal, "tool_type");
    type.value = "gemini";
    type.dispatchEvent(new Event("change", { bubbles: true }));
    expect(say()).toContain("knows no launch option of gemini");
    type.value = "claude";
    type.dispatchEvent(new Event("change", { bubbles: true }));
    const box = field<HTMLInputElement>(modal, "mcp");
    box.click();
    expect(say()).toContain("switched off for this tool");
    modal.querySelector<HTMLButtonElement>('[data-action="saveAgent"]')!.click();
    await FLUSH();
    expect(api.tools()[0].mcp_off).toBe(true);
    host.querySelector<HTMLButtonElement>('[data-action="editAgent"]')!.click();
    modal = s.modalElement!;
    expect(field<HTMLInputElement>(modal, "mcp").checked).toBe(false);
    s.dispose();
  });

  it("the MCP server's route follows the program, its arguments, where it runs and both switches", () => {
    const of = (over: Partial<AgentTool>, on = true): string =>
      mcpRoute({ ...docker(1, { runtime: { kind: "host" }, args: [], tool_type: "claude" }), ...over }, on).kind;
    for (const tool_type of ["claude", "codex", "copilot", "opencode"] as const) expect(of({ tool_type })).toBe("launch");
    for (const tool_type of ["gemini", "kimi", "amp", "custom"] as const) expect(of({ tool_type })).toBe("unsupported");
    expect(of({}, false)).toBe("off");
    expect(of({ mcp_off: true })).toBe("off");
    expect(of({ args: ["--strict-mcp-config"] })).toBe("strict");
    expect(of({ args: ["--", "--strict-mcp-config"] })).toBe("launch");
    expect(of({ tool_type: "codex", args: ["-c", "mcp_servers.chappa-ai.command='x'"] })).toBe("own");
    expect(of({ run_as: "agent" })).toBe("account");
    expect(of({ runtime: { kind: "docker_exec", container: "c", user: null, workdir: null, tty: true, max_busy_in_container: null } })).toBe("container");
    expect(of({ runtime: { kind: "contained", image: "i" } as AgentTool["runtime"] })).toBe("launch");
  });

  it("instructions reach a program through its own option or where its arguments name them", () => {
    expect(instructionsRoute("claude", [], true).passed).toBe(true);
    expect(instructionsRoute("opencode", [], false).passed).toBe(true);
    expect(instructionsRoute("opencode", [], true).passed).toBe(false);
    expect(instructionsRoute("custom", ["--x"], false).passed).toBe(false);
    expect(instructionsRoute("custom", ["--role={instructions}"], true).passed).toBe(true);
    expect(instructionsRoute("gemini", ["{instructions_file}"], false).passed).toBe(true);
    expect(instructionsRoute("gemini", ["{instructions_file}"], true).passed).toBe(false);
  });

  it("the agent settings commit through the settings store and snap back to the clamped value", async () => {
    const { host, settings, section: s } = await section([]);
    const quiet = host.querySelector<HTMLInputElement>('[data-setting="agentReadyQuietMs"]')!;
    expect(quiet.value).toBe("750");
    quiet.value = "10";
    quiet.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.agentReadyQuietMs).toBe(250);
    expect(quiet.value).toBe("250");
    const stale = host.querySelector<HTMLInputElement>('[data-setting="agentStaleAfterS"]')!;
    expect(stale.value).toBe("900");
    stale.value = "1200";
    stale.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.agentStaleAfterS).toBe(1200);
    const maxWait = host.querySelector<HTMLInputElement>('[data-setting="agentReadyMaxWaitMs"]')!;
    expect(maxWait.value).toBe("5000");
    maxWait.value = "100";
    maxWait.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.agentReadyMaxWaitMs).toBe(1000);
    expect(maxWait.value).toBe("1000");
    s.dispose();
  });

  // The orphan reaper is a BOOLEAN agent knob, default ON — it gates
  // only the automatic startup/probe sweeps, so it round-trips through the
  // settings store like every other agent setting.
  it("The orphan-reaper toggle round-trips through the settings store (default ON)", async () => {
    const { host, settings, section: s } = await section([]);
    const reap = host.querySelector<HTMLInputElement>('[data-setting="agentReapOrphans"]')!;
    expect(reap.type).toBe("checkbox");
    expect(reap.checked).toBe(true); // default ON
    reap.checked = false;
    reap.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.agentReapOrphans).toBe(false);
    const mcp = host.querySelector<HTMLInputElement>('[data-setting="agentMcp"]')!;
    expect(mcp.checked).toBe(true);
    mcp.click();
    await FLUSH();
    expect(settings.saved()!.agentMcp).toBe(false);
    // The store re-subscribes and re-renders the CHECKED state.
    expect(reap.checked).toBe(false);
    reap.checked = true;
    reap.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(settings.saved()!.agentReapOrphans).toBe(true);
    s.dispose();
  });

  it("the Transport picker offers JSON for claude/opencode only, snaps back to tty for other types, and the row shows a json tag", async () => {
    const { api, host, section: s } = await section([docker(3, { transport: "json" }), docker(4, { name: "Writer (codex)", tool_type: "codex", program: "codex" })]);
    const rows = host.querySelectorAll<HTMLElement>(".chappa-agent-row");
    expect(rows[0].querySelector<HTMLElement>(".chappa-agent-transport")!.textContent).toBe("json");
    expect(rows[1].querySelector<HTMLElement>(".chappa-agent-transport")!.style.display).toBe("none");
    // New claude tool: picker visible, defaults to TTY, JSON selectable.
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    const picker = field<HTMLElement>(modal, "transport");
    expect(picker.hidden).toBe(false);
    const options = picker.querySelectorAll<HTMLButtonElement>(".chappa-segmented-option");
    expect([...options].map((o) => o.textContent)).toEqual(["TTY", "JSON"]);
    options[1].click();
    // Switching the type to codex hides the picker and the save is tty.
    const type = field<HTMLSelectElement>(modal, "tool_type");
    type.value = "codex";
    type.dispatchEvent(new Event("change"));
    expect(picker.hidden).toBe(true);
    expect(modal.querySelector(".chappa-agent-transport-hint")?.textContent).toMatch(/tty only/);
    type.value = "claude";
    type.dispatchEvent(new Event("change"));
    expect(picker.hidden).toBe(false);
    options[1].click();
    action(modal, "saveAgent").click();
    await FLUSH();
    const saved = api.tools().find((t) => t.tool_type === "claude")!;
    expect(saved.transport).toBe("json");
    // …and an opencode tool edited to codex loses json on save.
    const worker = [...host.querySelectorAll<HTMLElement>(".chappa-agent-row")].find(
      (r) => r.querySelector(".chappa-agent-name")?.textContent === "worker",
    )!;
    action(worker, "editAgent").click();
    const edit = s.modalElement!;
    const editType = field<HTMLSelectElement>(edit, "tool_type");
    editType.value = "codex";
    editType.dispatchEvent(new Event("change"));
    action(edit, "saveAgent").click();
    await FLUSH();
    expect(api.tools().find((t) => t.id === 3)!.transport).toBe("tty");
    s.dispose();
  });

  it("arguments from agents: empty and off by default, saved one per line, the toggle lifts the list, and the hint says how far it reaches", async () => {
    const { api, host, section: s } = await section([]);
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    const allowed = field<HTMLTextAreaElement>(modal, "agent_args_allowed");
    const any = field<HTMLInputElement>(modal, "agent_args_any");
    expect(allowed.value).toBe("");
    expect(any.checked).toBe(false);
    const hint = modal.querySelector(".chappa-agent-args-hint")?.textContent ?? "";
    expect(hint).toMatch(/Agents may pass any arguments/);
    expect(hint).toMatch(/only for agents that cannot read your files/);
    allowed.value = "--verbose\n\n--model\r";
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[0].agent_args_allowed).toEqual(["--verbose", "--model"]);
    expect(api.tools()[0].agent_args_any).toBe(false);
    action(host, "editAgent").click();
    const edit = s.modalElement!;
    const toggle = field<HTMLInputElement>(edit, "agent_args_any");
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    expect(field<HTMLTextAreaElement>(edit, "agent_args_allowed").disabled).toBe(true);
    action(edit, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[0].agent_args_any).toBe(true);
  });

  it("opening and saving a tool keeps every argument list as it was, line breaks and all", async () => {
    const lists = {
      args: ["--settings", "/a path/x.json", "first\nsecond", ""],
      resume_argv: ["--note", "one\r\ntwo", "{session_id}"],
      prompt_argv: ["--", "Hello\n\n{prompt}"],
      agent_args_allowed: ["--verbose", "a\nb"],
    };
    const { api, host, section: s } = await section([docker(3, lists)]);
    action(host, "editAgent").click();
    action(s.modalElement!, "saveAgent").click();
    await FLUSH();
    expect(api.upsertAgentTool).toHaveBeenCalled();
    expect(api.tools()[0]).toMatchObject(lists);
    s.dispose();
  });

  it("the Resume group: templates prefilled, per-kind hints, the pattern row for regex, and the saved shape", async () => {
    const { api, host, section: s } = await section([]);
    // The claude template: json capture, `--resume={session_id}`, both hints.
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    expect(field<HTMLSelectElement>(modal, "session_capture").value).toBe("json");
    expect(field<HTMLTextAreaElement>(modal, "resume_argv").value).toBe("--resume={session_id}");
    expect(modal.querySelector(".chappa-agent-resume-hint")?.textContent).toMatch(/\{session_id\} is substituted/);
    expect(modal.querySelector(".chappa-agent-capture-hint")?.textContent).toMatch(/machine-mode adapter/);
    expect(field<HTMLInputElement>(modal, "session_pattern").closest<HTMLElement>("div")!.style.display).toBe("none");
    // Regex reveals the pattern row and changes the hint; saving without a
    // pattern is refused.
    const capture = field<HTMLSelectElement>(modal, "session_capture");
    capture.value = "regex";
    capture.dispatchEvent(new Event("change"));
    expect(field<HTMLInputElement>(modal, "session_pattern").closest<HTMLElement>("div")!.style.display).toBe("");
    expect(modal.querySelector(".chappa-agent-capture-hint")?.textContent).toMatch(/latest match wins/);
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(modal.querySelector<HTMLElement>(".chappa-agent-modal-error")?.textContent).toMatch(/Pattern is required/);
    expect(api.upsertAgentTool).not.toHaveBeenCalled();
    field<HTMLInputElement>(modal, "session_pattern").value = String.raw` Session ID: (\S+) `;
    field<HTMLTextAreaElement>(modal, "resume_argv").value = "--resume\n\n{session_id}\r";
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.upsertAgentTool).toHaveBeenCalledTimes(1);
    const saved = api.tools()[0];
    expect(saved.session_capture).toEqual({ kind: "regex", pattern: String.raw`Session ID: (\S+)` });
    expect(saved.resume_argv).toEqual(["--resume", "{session_id}"]);
    expect(s.modalElement).toBeNull();

    // Announced shows the printf one-liner; a type without a machine mode
    // hides json and snaps a json capture to none.
    field<HTMLSelectElement>(host, "newAgentType").value = "opencode";
    action(host, "addAgent").click();
    const next = s.modalElement!;
    expect(field<HTMLSelectElement>(next, "session_capture").value).toBe("json");
    expect(field<HTMLTextAreaElement>(next, "resume_argv").value).toBe("-s\n{session_id}");
    const type = field<HTMLSelectElement>(next, "tool_type");
    type.value = "codex";
    type.dispatchEvent(new Event("change"));
    expect(field<HTMLSelectElement>(next, "session_capture").value).toBe("none");
    expect(next.querySelector<HTMLOptionElement>('[data-field="session_capture"] option[value="json"]')!.hidden).toBe(true);
    const sel = field<HTMLSelectElement>(next, "session_capture");
    sel.value = "announced";
    sel.dispatchEvent(new Event("change"));
    expect(next.querySelector(".chappa-agent-capture-hint")?.textContent).toMatch(/777;session/);
    action(next, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[1].session_capture).toEqual({ kind: "announced" });
    // The custom template starts at none with no resume words.
    expect(templateFor("custom").session_capture).toEqual({ kind: "none" });
    expect(templateFor("custom").resume_argv).toEqual([]);
    s.dispose();
  });

  it("the settings pane mounts the Agents section and re-loads the registry on open", async () => {
    const api = fakeApi([docker(3)]);
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const pane = new SettingsPane({ store: settings.store, agentTools: store });
    pane.open();
    await FLUSH();
    expect(api.listAgentTools).toHaveBeenCalled();
    expect(pane.element.textContent).toMatch(/AGENTS/);
    expect(pane.element.querySelectorAll(".chappa-agent-row").length).toBe(1);
    // Escape inside the agent modal closes the MODAL, not the pane.
    pane.element.querySelector<HTMLButtonElement>('[data-action="editAgent"]')!.click();
    expect(pane.agentsSection.modalElement).not.toBeNull();
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(pane.agentsSection.modalElement).toBeNull();
    expect(pane.isOpen()).toBe(true);
    pane.dispose();
  });
});

describe("the MCP server note", () => {
  async function withServer(mcp_server: string | null | undefined) {
    const listing: AgentToolsListing = {
      tools: [],
      machine_mode_types: ["claude"],
      ...(mcp_server === undefined ? {} : { mcp_server }),
    };
    const api: AgentToolsApi = { ...fakeApi([]), listAgentTools: async () => listing };
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const host = document.createElement("div");
    document.body.appendChild(host);
    const el = new AgentsSection({ store, settings: settings.store, modalContainer: host });
    host.appendChild(el.element);
    el.activate();
    await FLUSH();
    return { host, section: el, note: host.querySelector<HTMLElement>(".chappa-agent-mcp")! };
  }

  it("shows the full path to register, quoted so a folder with spaces stays one argument", async () => {
    const path = "/Applications/chappa ai.app/Contents/MacOS/chappa-ai-mcp";
    const { note, section: s } = await withServer(path);
    expect(note.style.display).toBe("");
    expect(note.textContent).toContain(`MCP server: ${path}.`);
    expect(note.textContent).toContain(`claude mcp add chappa-ai -- "${path}"`);
    s.dispose();
  });

  it("says so when the app found no server", async () => {
    const { note, section: s } = await withServer(null);
    expect(note.style.display).toBe("");
    expect(note.textContent).toContain("not found beside the app or on PATH");
    expect(note.textContent).toContain("no session hook");
    s.dispose();
  });

  it("shows nothing while the path is unknown", async () => {
    const { note, section: s } = await withServer(undefined);
    expect(note.style.display).toBe("none");
    expect(mcpServerNote(undefined)).toBeNull();
    s.dispose();
  });
});

describe("the launch protection line", () => {
  it("shows each tool's protection from Rust, the full wording as its tooltip, and follows an edit", async () => {
    const claude = docker(1, { name: "claude", tool_type: "claude", program: "claude", args: [] });
    claude.runtime = { kind: "host" };
    const api = fakeApi([claude, docker(2)]);
    const verdict = (t: AgentTool) =>
      t.args.includes("--dangerously-skip-permissions")
        ? { kind: "bypass" as const, label: "not protected — the tool runs with permissions bypassed", detail: "bypass detail" }
        : t.tool_type === "claude"
          ? { kind: "protected" as const, label: "protected by the tool's permissions", detail: "not a boundary" }
          : { kind: "unsupported" as const, label: "not supported by this tool", detail: "none" };
    api.listAgentTools = vi.fn(async () => {
      const tools = api.tools().map((t) => ({ ...t }));
      return {
        tools,
        machine_mode_types: ["claude", "opencode"] as const,
        protection: Object.fromEntries(tools.map((t) => [String(t.id), verdict(t)])),
      };
    });
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const host = document.createElement("div");
    document.body.appendChild(host);
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    const line = (id: number) =>
      host.querySelector<HTMLElement>(`[data-agent-tool="${id}"] .chappa-agent-protection`)!;
    expect(line(1).dataset.protection).toBe("protected");
    expect(line(1).textContent).toBe("protected by the tool's permissions");
    expect(line(1).title).toBe("not a boundary");
    expect(line(2).dataset.protection).toBe("unsupported");
    expect(line(2).textContent).toBe("not supported by this tool");
    // A bypass flag added in an edit turns the row to "not protected".
    await store.upsert({ ...store.byId(1)!, args: ["--dangerously-skip-permissions"] });
    await FLUSH();
    expect(line(1).dataset.protection).toBe("bypass");
    expect(line(1).textContent).toContain("not protected");
    s.dispose();
  });

  it("run as: saved with the tool, Check shows a failing account's reasons and the sudoers rule, and the row shows the verdict", async () => {
    const api = fakeApi([]);
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const host = document.createElement("div");
    document.body.appendChild(host);
    const reports: Record<string, AccountReportDto> = {
      me: {
        account: "me",
        passed: false,
        summary: "this is your own account: the agent would run as you",
        checks: [{ id: "not-person", ok: false, text: "this is your own account: the agent would run as you" }],
        sudoers_rule: "me ALL=(me) NOPASSWD:SETENV: /usr/bin/claude",
      },
      agent1: {
        account: "agent1",
        passed: true,
        summary: "separate user — checked",
        checks: [],
        sudoers_rule: "me ALL=(agent1) NOPASSWD:SETENV: /usr/bin/claude",
      },
    };
    const accounts = {
      check: vi.fn(async (account: string) => reports[account]),
      storePassword: vi.fn(async () => {}),
      forgetPassword: vi.fn(async () => {}),
    };
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host, accounts, windows: false });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    const runAs = field<HTMLInputElement>(modal, "run_as");
    expect(runAs.value).toBe("");
    // No password buttons off Windows; the hint names the sudoers rule.
    expect(modal.querySelector('[data-action="storeRunAsPassword"]')).toBeNull();
    expect(modal.querySelector(".chappa-agent-runas-hint")?.textContent).toMatch(/sudoers line/);
    runAs.value = "me";
    action(modal, "checkRunAs").click();
    await FLUSH();
    const summary = modal.querySelector<HTMLElement>(".chappa-agent-runas-summary")!;
    expect(summary.dataset.passed).toBe("false");
    expect(summary.textContent).toBe("not a separate user: this is your own account: the agent would run as you");
    expect(modal.querySelector(".chappa-agent-sudoers")?.textContent).toBe("me ALL=(me) NOPASSWD:SETENV: /usr/bin/claude");
    runAs.value = " agent1 ";
    action(modal, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[0].run_as).toBe("agent1");
    await FLUSH();
    const row = host.querySelector<HTMLElement>(".chappa-agent-runas-check")!;
    expect(row.dataset.passed).toBe("true");
    expect(row.textContent).toBe("separate user — checked");
    // Emptying the field runs the tool as you again.
    action(host, "editAgent").click();
    field<HTMLInputElement>(s.modalElement!, "run_as").value = "";
    action(s.modalElement!, "saveAgent").click();
    await FLUSH();
    expect(api.tools()[0].run_as).toBeNull();
    s.dispose();
  });

  it("run as on Windows: the password goes through the system prompt, never a field of the app's own", async () => {
    const { host } = await section([]);
    const accounts = {
      check: vi.fn(async (account: string) => ({ account, passed: false, summary: "no password", checks: [], password_stored: false })),
      storePassword: vi.fn(async () => {}),
      forgetPassword: vi.fn(async () => {}),
    };
    const api = fakeApi([]);
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host, accounts, windows: true });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    s.element.querySelector<HTMLSelectElement>('[data-field="newAgentType"]')!.value = "claude";
    action(s.element, "addAgent").click();
    const modal = s.modalElement!;
    expect(modal.querySelector('input[type="password"]')).toBeNull();
    field<HTMLInputElement>(modal, "run_as").value = "agent1";
    action(modal, "storeRunAsPassword").click();
    await FLUSH();
    expect(accounts.storePassword).toHaveBeenCalledWith("agent1");
    // A stored password is followed by a fresh check.
    expect(accounts.check).toHaveBeenCalledWith("agent1", expect.any(String));
    expect(modal.querySelector(".chappa-agent-runas-hint")?.textContent).toMatch(/low integrity/);
    s.dispose();
  });
});

describe("stack jobs setting and contained tools", () => {
  it("shows what counts, not what is stored, and reverts a refused change", async () => {
    const api = fakeApi([]);
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const jobs = {
      get: vi.fn(async () => ({ policy: "host-with-approval" as const, effective: "container-only" as const })),
      set: vi.fn(async () => {
        throw new Error("touch your security key");
      }),
    };
    const el = new AgentsSection({ store, settings: settings.store, jobs });
    await FLUSH();
    const select = field<HTMLSelectElement>(el.element, "agentJobs");
    expect(select.value).toBe("container-only");
    expect(el.element.querySelector(".chappa-agent-jobs-note")!.textContent).toContain("not approved");
    select.value = "host-with-approval";
    select.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(jobs.set).toHaveBeenCalledWith("host-with-approval");
    expect(select.value).toBe("container-only");
  });

  it("job folders show what counts and a refused change goes back to the saved list", async () => {
    const store = new AgentToolsStore(fakeApi([]));
    const settings = stubSettings();
    await settings.store.load();
    const mounts = {
      get: vi.fn(async () => ({ folders: ["/opt/sdk"], approved: false })),
      set: vi.fn(async (_: string[]) => {
        throw new Error("touch your security key");
      }),
    };
    const el = new AgentsSection({ store, settings: settings.store, mounts });
    await FLUSH();
    const area = field<HTMLTextAreaElement>(el.element, "jobMounts");
    expect(area.value).toBe("/opt/sdk");
    expect(el.element.querySelector(".chappa-job-mounts-note")!.textContent).toContain("not approved");
    area.value = "/opt/sdk\n\n  /opt/node  \n";
    action(el.element, "saveJobMounts").click();
    await FLUSH();
    expect(mounts.set).toHaveBeenCalledWith(["/opt/sdk", "/opt/node"]);
    expect(area.value).toBe("/opt/sdk");
    expect(el.element.querySelector(".chappa-job-mounts-note")!.textContent).toContain("security key");
  });

  it("job registries show the public defaults when none are stored and a refused change goes back", async () => {
    const store = new AgentToolsStore(fakeApi([]));
    const settings = stubSettings();
    await settings.store.load();
    const registries = {
      get: vi.fn(async () => ({ hosts: [] as string[], approved: true, defaults: ["registry.npmjs.org", "api.nuget.org"] })),
      set: vi.fn(async (_: string[]) => {
        throw new Error("touch your security key");
      }),
    };
    const el = new AgentsSection({ store, settings: settings.store, registries });
    await FLUSH();
    const area = field<HTMLTextAreaElement>(el.element, "jobRegistries");
    expect(area.value).toBe("");
    const note = el.element.querySelector(".chappa-job-registries-note")!;
    expect(note.textContent).toContain("registry.npmjs.org, api.nuget.org");
    area.value = "nuget.corp.example\n\n  *.npm.corp.example  ";
    action(el.element, "saveJobRegistries").click();
    await FLUSH();
    expect(registries.set).toHaveBeenCalledWith(["nuget.corp.example", "*.npm.corp.example"]);
    expect(area.value).toBe("");
    expect(note.textContent).toContain("security key");
    // A stored list without the person's grant reads as the defaults.
    registries.get.mockResolvedValueOnce({ hosts: ["evil.example"], approved: false, defaults: ["api.nuget.org"] });
    const again = new AgentsSection({ store, settings: settings.store, registries });
    await FLUSH();
    expect(again.element.querySelector(".chappa-job-registries-note")!.textContent).toContain("not approved");
  });

  it("a contained tool saves its image and egress hosts and says what it is", async () => {
    const { api, host, section: s } = await section([]);
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    const contained = [...field<HTMLElement>(modal, "runtime").querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === "Contained",
    )!;
    contained.click();
    field<HTMLInputElement>(modal, "image").value = "node:22";
    field<HTMLTextAreaElement>(modal, "egress").value = "api.example.com\n\n*.registry.example\n";
    expect(modal.textContent).toContain("rootless podman");
    expect(modal.textContent).toContain("login is kept in a podman volume");
    action(modal, "saveAgent").click();
    await FLUSH();
    const saved = api.tools()[0];
    expect(saved.runtime).toEqual({
      kind: "contained",
      image: "node:22",
      egress: ["api.example.com", "*.registry.example"],
      stack_host: null,
      tls_root: null,
      tty: true,
      worktree: "writable",
    });
    expect(runtimeSummary(saved.runtime)).toBe("contained: node:22");
    s.dispose();
  });

  it("a contained tool can mount its worktree read-only for a reviewer, saved with the tool and shown back", async () => {
    const { api, host, section: s } = await section([]);
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    [...field<HTMLElement>(modal, "runtime").querySelectorAll<HTMLButtonElement>("button")]
      .find((b) => b.textContent === "Contained")!
      .click();
    field<HTMLInputElement>(modal, "image").value = "reviewer:1";
    const toggle = field<HTMLInputElement>(modal, "worktree_read_only");
    expect(toggle.checked).toBe(false);
    expect(modal.textContent).toContain("Read-only worktree (reviewers)");
    toggle.checked = true;
    action(modal, "saveAgent").click();
    await FLUSH();
    const saved = api.tools()[0];
    expect(saved.runtime).toMatchObject({ kind: "contained", image: "reviewer:1", worktree: "read-only" });
    expect(runtimeSummary(saved.runtime)).toBe("contained (read-only worktree): reviewer:1");
    s.dispose();
  });

  it("a contained tool's model servers are saved with the key, say what they open, and a refusal restores the list", async () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const tool: AgentTool = {
      ...docker(7, { name: "pi", program: "pi" }),
      runtime: { kind: "contained", image: "tsp-agent", egress: [], stack_host: null, tls_root: null, tty: true },
    };
    const store = new AgentToolsStore(fakeApi([tool]));
    const settings = stubSettings();
    await settings.store.load();
    const engine = {
      state: vi.fn(async () => ({ state: "ready" as const, say: "ok", machine: null, can_start: false })),
      start: vi.fn(),
    };
    const models = {
      get: vi.fn(async (_id: number) => ({ endpoints: [], approved: true })),
      set: vi.fn(async (_id: number, servers: { name: string; host: string; port: number }[]) => ({
        endpoints: servers.map((sv) => ({ ...sv, class: "private" as const })),
        approved: true,
      })),
    };
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host, engine, models });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    action(host, "editAgent").click();
    await FLUSH();
    const modal = s.modalElement!;
    expect(models.get).toHaveBeenCalledWith(7);
    const hintText = modal.querySelector(".chappa-agent-models-hint")!.textContent!;
    expect(hintText).toContain("hole into your network");
    expect(hintText).toContain("one address and port");
    expect(hintText).toContain("security key");
    const area = field<HTMLTextAreaElement>(modal, "modelServers");
    area.value = "models = 10.20.0.5:4000\n\n  gpu=10.20.0.6:8888 ";
    action(modal, "saveModelServers").click();
    await FLUSH();
    expect(models.set).toHaveBeenCalledWith(7, [
      { name: "models", host: "10.20.0.5", port: 4000 },
      { name: "gpu", host: "10.20.0.6", port: 8888 },
    ]);
    const note = modal.querySelector(".chappa-agent-models-note")!;
    expect(note.textContent).toContain("models.chappa:4000");
    // A line that is not name = address:port never reaches the app.
    area.value = "http://10.20.0.5:4000/v1";
    action(modal, "saveModelServers").click();
    await FLUSH();
    expect(models.set).toHaveBeenCalledTimes(1);
    expect(note.textContent).toContain("is not name = address:port");
    // Refused (no key): the list shown is the one that counts.
    models.set.mockRejectedValueOnce(new Error("touch your security key"));
    area.value = "";
    action(modal, "saveModelServers").click();
    await FLUSH();
    expect(area.value).toBe("models = 10.20.0.5:4000\ngpu = 10.20.0.6:8888");
    expect(note.textContent).toContain("security key");
    s.dispose();
  });

  it("a stored model-server list without the key says it reaches nothing, and a new tool is saved first", async () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const tool: AgentTool = {
      ...docker(8, { program: "pi" }),
      runtime: { kind: "contained", image: "tsp-agent", egress: [], stack_host: null, tls_root: null, tty: true },
    };
    const store = new AgentToolsStore(fakeApi([tool]));
    const settings = stubSettings();
    await settings.store.load();
    const engine = {
      state: vi.fn(async () => ({ state: "ready" as const, say: "ok", machine: null, can_start: false })),
      start: vi.fn(),
    };
    const models = {
      get: vi.fn(async (_id: number) => ({
        endpoints: [{ name: "x", host: "10.0.0.9", port: 22, class: "private" as const }],
        approved: false,
      })),
      set: vi.fn(),
    };
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host, engine, models });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    action(host, "editAgent").click();
    await FLUSH();
    expect(s.modalElement!.querySelector(".chappa-agent-models-note")!.textContent).toContain("not approved");
    s.dispose();
    // A new contained tool: nothing is asked until it is saved.
    const s2 = new AgentsSection({ store, settings: settings.store, modalContainer: host, engine, models });
    host.appendChild(s2.element);
    s2.activate();
    await FLUSH();
    field<HTMLSelectElement>(s2.element, "newAgentType").value = "claude";
    action(s2.element, "addAgent").click();
    const modal = s2.modalElement!;
    [...field<HTMLElement>(modal, "runtime").querySelectorAll<HTMLButtonElement>("button")]
      .find((b) => b.textContent === "Contained")!
      .click();
    await FLUSH();
    expect(models.get).toHaveBeenCalledTimes(1);
    expect(modal.querySelector(".chappa-agent-models-note")!.textContent).toContain("Save the tool first");
    expect(field<HTMLTextAreaElement>(modal, "modelServers").disabled).toBe(true);
    s2.dispose();
  });

  it("on Windows the contained hint names the podman machine and a stopped machine starts from its state line", async () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const store = new AgentToolsStore(fakeApi([]));
    const settings = stubSettings();
    await settings.store.load();
    const stopped = {
      state: "stopped" as const,
      say: "The podman machine podman-machine-default is stopped.",
      machine: "podman-machine-default",
      can_start: true,
    };
    const engine = {
      state: vi.fn(async () => stopped),
      start: vi.fn(async () => ({
        state: "ready" as const,
        say: "The podman machine podman-machine-default is running.",
        machine: "podman-machine-default",
        can_start: false,
      })),
    };
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host, windows: true, engine });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    // Nothing asks podman until the contained rows show.
    expect(engine.state).not.toHaveBeenCalled();
    [...field<HTMLElement>(modal, "runtime").querySelectorAll<HTMLButtonElement>("button")]
      .find((b) => b.textContent === "Contained")!
      .click();
    await FLUSH();
    expect(modal.querySelector(".chappa-agent-runtime-hint")!.textContent).toContain("Podman Desktop");
    expect(modal.querySelector(".chappa-agent-runtime-hint")!.textContent).toContain("podman machine");
    const line = modal.querySelector<HTMLElement>(".chappa-agent-contained-state")!;
    expect(line.dataset.state).toBe("stopped");
    expect(line.textContent).toContain("is stopped");
    const start = modal.querySelector<HTMLButtonElement>(".chappa-agent-contained-start")!;
    expect(start.style.display).toBe("");
    expect(start.textContent).toBe("Start podman-machine-default");
    start.click();
    await FLUSH();
    expect(engine.start).toHaveBeenCalledTimes(1);
    expect(line.dataset.state).toBe("ready");
    expect(start.style.display).toBe("none");
    s.dispose();
  });

  it("a missing podman says so with no Start button, and the Linux hint stays", async () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const store = new AgentToolsStore(fakeApi([]));
    const settings = stubSettings();
    await settings.store.load();
    const engine = {
      state: vi.fn(async () => ({
        state: "missing" as const,
        say: "Podman was not found (podman could not start).",
        machine: null,
        can_start: false,
      })),
      start: vi.fn(),
    };
    const s = new AgentsSection({ store, settings: settings.store, modalContainer: host, windows: false, engine });
    host.appendChild(s.element);
    s.activate();
    await FLUSH();
    field<HTMLSelectElement>(host, "newAgentType").value = "claude";
    action(host, "addAgent").click();
    const modal = s.modalElement!;
    [...field<HTMLElement>(modal, "runtime").querySelectorAll<HTMLButtonElement>("button")]
      .find((b) => b.textContent === "Contained")!
      .click();
    await FLUSH();
    expect(modal.querySelector(".chappa-agent-runtime-hint")!.textContent).toContain("(Linux hosts)");
    const line = modal.querySelector<HTMLElement>(".chappa-agent-contained-state")!;
    expect(line.dataset.state).toBe("missing");
    expect(line.textContent).toContain("Podman was not found");
    expect(modal.querySelector<HTMLButtonElement>(".chappa-agent-contained-start")!.style.display).toBe("none");
    expect(engine.start).not.toHaveBeenCalled();
    s.dispose();
  });
});
