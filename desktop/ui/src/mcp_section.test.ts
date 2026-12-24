// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { AgentToolsStore, templateFor, type AgentTool } from "./agent_tools";
import type { McpOutsideDto, McpOutsideRowDto, McpStatusDto } from "./ipc";
import { McpSection, type McpApi } from "./mcp_section";
import { stubSettings } from "./term/test-utils";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

const STATUS: McpStatusDto = {
  server: "/app/chappa-ai-mcp",
  surface: "127.0.0.1:8324",
  groups: [
    { id: "core", label: "Processes and agents", always: true, tools: [{ name: "whoami", say: "Who you are." }] },
    {
      id: "timers",
      label: "Timers",
      always: false,
      tools: [
        { name: "timer_set", say: "Set one." },
        { name: "timer_list", say: "List them." },
      ],
    },
    { id: "todos", label: "Todos", always: false, tools: [{ name: "todo_list", say: "List them." }] },
  ],
};

const COMMAND = '/bin/claude mcp add -s user chappa-ai -- "/my app/chappa-ai-mcp"';

function cli(over: Partial<McpOutsideRowDto> = {}): McpOutsideRowDto {
  return {
    id: "claude",
    label: "Claude Code",
    program: "/bin/claude",
    state: "none",
    say: "Not registered.",
    offers: [{ act: "register", commands: [COMMAND], key: true }],
    snippet: null,
    config: "/home/me/.claude.json",
    ...over,
  };
}

async function page(over: Partial<McpApi> = {}, tools: AgentTool[] = [], outside: McpOutsideRowDto[] = [cli()]) {
  let dto: McpOutsideDto = { rows: outside, snippet: '{"mcpServers":{}}', refusal: null };
  const api = {
    status: vi.fn(async () => STATUS),
    test: vi.fn(async () => ({ ok: true, say: "It starts, reaches the app and offers 4 tools.", tools: ["whoami"] })),
    outside: vi.fn(async () => dto),
    apply: vi.fn(async (_id: string, _act: string, _shown: string[]) => {
      const row = cli({ state: "current", say: "Registered.", offers: [{ act: "remove", commands: ["/bin/claude mcp remove"], key: false }] });
      dto = { ...dto, rows: [row] };
      return row;
    }),
    copy: vi.fn(async () => undefined),
    ...over,
  };
  const settings = stubSettings();
  await settings.store.load();
  const store = new AgentToolsStore({
    listAgentTools: async () => ({ tools, machine_mode_types: [] }),
    upsertAgentTool: async (t) => t,
    deleteAgentTool: async () => undefined,
    parseAgentCommand: async () => {
      throw new Error("not used");
    },
  });
  await store.load();
  const section = new McpSection({ settings: settings.store, tools: store, api });
  document.body.replaceChildren(section.element);
  section.activate();
  await FLUSH();
  await FLUSH();
  const get = <T extends HTMLElement = HTMLElement>(selector: string): T => section.element.querySelector<T>(selector)!;
  return { section, api, settings, get };
}

describe("the MCP page", () => {
  it("says where the server is and whether the app can be reached, and tests it", async () => {
    const { get, api, section } = await page();
    expect(get('[data-role="mcpServer"]').textContent).toBe("/app/chappa-ai-mcp");
    expect(get('[data-role="mcpSurface"]').textContent).toContain("127.0.0.1:8324");
    get<HTMLButtonElement>('[data-action="mcpTest"]').click();
    await FLUSH();
    expect(api.test).toHaveBeenCalledOnce();
    expect(get('[data-role="mcpTest"]').textContent).toContain("reaches the app");
    section.dispose();
  });

  it("a missing server and a surface that is down are said, and there is nothing to test", async () => {
    const { get, section } = await page({ status: async () => ({ ...STATUS, server: null, surface: null }) });
    expect(get('[data-role="mcpServer"]').textContent).toContain("Missing");
    expect(get('[data-role="mcpSurface"]').textContent).toContain("Down");
    expect(get<HTMLButtonElement>('[data-action="mcpTest"]').disabled).toBe(true);
    section.dispose();
  });

  it("a group switch saves the group as off and back on; the first one cannot be off", async () => {
    const { get, settings, section } = await page();
    expect(get<HTMLInputElement>('[data-group="core"]').disabled).toBe(true);
    const timers = get<HTMLInputElement>('[data-group="timers"]');
    expect(timers.checked).toBe(true);
    timers.click();
    await FLUSH();
    expect(settings.saved()!.mcpGroupsOff).toEqual(["timers"]);
    get<HTMLInputElement>('[data-group="todos"]').click();
    await FLUSH();
    expect(settings.saved()!.mcpGroupsOff).toEqual(["timers", "todos"]);
    timers.click();
    await FLUSH();
    expect(settings.saved()!.mcpGroupsOff).toEqual(["todos"]);
    // Each folds out to its tools.
    const fold = [...section.element.querySelectorAll('[data-role="mcpTools"]')][1];
    expect(fold.querySelector("summary")!.textContent).toBe("2 tools");
    expect([...fold.querySelectorAll("code")].map((c) => c.textContent)).toEqual(["timer_set", "timer_list"]);
    section.dispose();
  });

  it("lists how each agent tool gets the server, and follows the switch for all", async () => {
    const tools = [
      { ...templateFor("claude", "other"), id: 1, name: "a" },
      { ...templateFor("gemini", "other"), id: 2, name: "b" },
      { ...templateFor("claude", "other"), id: 3, name: "c", mcp_off: true },
    ];
    const { get, settings, section } = await page({}, tools);
    const routes = (): (string | undefined)[] =>
      [...section.element.querySelectorAll<HTMLElement>('[data-role="mcpAgents"] [data-route]')].map((e) => e.dataset.route);
    expect(routes()).toEqual(["launch", "unsupported", "off"]);
    get<HTMLInputElement>('[data-setting="agentMcp"]').click();
    await FLUSH();
    expect(settings.saved()!.agentMcp).toBe(false);
    expect(routes()).toEqual(["off", "unsupported", "off"]);
    section.dispose();
  });

  it("registering shows the whole command first, says the session acts as the person, and sends back what was shown", async () => {
    const { get, api, section } = await page();
    get<HTMLButtonElement>('[data-action="mcp-register"]').click();
    expect(api.apply).not.toHaveBeenCalled();
    expect(get('[data-role="mcpCommands"]').textContent).toBe(COMMAND);
    expect(get('[data-cli="claude"]').textContent).toContain("acts as you");
    expect(get('[data-action="mcpRun"]').textContent).toContain("key");
    // Cancel runs nothing.
    get<HTMLButtonElement>('[data-action="mcpCancel"]').click();
    expect(get('[data-role="mcpCommands"]')).toBeNull();
    get<HTMLButtonElement>('[data-action="mcp-register"]').click();
    get<HTMLButtonElement>('[data-action="mcpRun"]').click();
    await FLUSH();
    await FLUSH();
    expect(api.apply).toHaveBeenCalledExactlyOnceWith("claude", "register", [COMMAND]);
    expect(get('[data-cli="claude"] [data-state]').dataset.state).toBe("current");
    expect(get('[data-action="mcp-remove"]')).not.toBeNull();
    section.dispose();
  });

  it("a refusal is shown on the row it belongs to", async () => {
    const { get, section } = await page({
      apply: async () => {
        throw new Error("the key was not used");
      },
    });
    get<HTMLButtonElement>('[data-action="mcp-register"]').click();
    get<HTMLButtonElement>('[data-action="mcpRun"]').click();
    await FLUSH();
    expect(get('[data-cli="claude"] [data-role="mcpError"]').textContent).toBe("the key was not used");
    section.dispose();
  });

  it("a CLI without a command of its own gets lines to copy, and a stale registration says what is wrong", async () => {
    const { get, api, section } = await page({}, [], [
      cli({ id: "amp", label: "Amp", offers: [], snippet: "LINES" }),
      cli({
        state: "outdated",
        say: "Registered with a path that is missing: /gone",
        offers: [{ act: "update", commands: ["one", "two"], key: true }],
      }),
    ]);
    get<HTMLButtonElement>('[data-cli="amp"] [data-action="mcpSnippet"]').click();
    expect(get('[data-cli="amp"] pre').textContent).toBe("LINES");
    get<HTMLButtonElement>('[data-cli="amp"] [data-action="mcpCopy"]').click();
    expect(api.copy).toHaveBeenCalledWith("LINES");
    expect(get('[data-cli="claude"]').textContent).toContain("/gone");
    get<HTMLButtonElement>('[data-action="mcp-update"]').click();
    expect(get('[data-role="mcpCommands"]').textContent).toBe("one\ntwo");
    section.dispose();
  });
});
