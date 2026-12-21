// Agent-tool registry store. The settings.ts shape: one
// observable box over the Rust commands (`list_agent_tools` /
// `upsert_agent_tool` / `delete_agent_tool` / `parse_agent_command`), an
// injectable api seam for tests, and the pure helpers the Agents section
// and the rail's "New agent ▸" menu share.
//
// The ONE piece of agent-CLI knowledge in the frontend is the template
// table below, a mirror of `AgentTool::template` Rust-side: the claude
// template ships `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` as a VISIBLE,
// deletable env row (forensics: Claude Code v2.x flips to the alt
// screen after boot, killing scrollback, synthetic marks and search). Spawn
// code — here and Rust-side — knows nothing about claude.

import * as ipc from "./ipc";

export type AgentTool = ipc.AgentToolDto;
export type AgentToolType = ipc.AgentToolType;
export type AgentRuntime = ipc.AgentRuntimeDto;
export type ParsedAgentCommand = ipc.ParsedAgentCommandDto;
export type SessionCapture = ipc.SessionCaptureDto;
export type SessionCaptureKind = ipc.SessionCaptureKind;

/** The capture kinds, in the modal's order. */
export const SESSION_CAPTURE_KINDS: readonly SessionCaptureKind[] = ["json", "regex", "announced", "none"];

/** The placeholder in `resume_argv` that the saved id replaces. */
export const SESSION_ID_SLOT = "{session_id}";
/** The placeholder in `prompt_argv` that the first prompt replaces. */
export const PROMPT_SLOT = "{prompt}";

/** Mirror of Rust's `prompt_argv_template`: claude and codex take the first
 *  prompt as a positional argument, after `--` so a prompt that starts with
 *  `-` stays the prompt; the rest have it typed. */
export function promptArgvFor(toolType: AgentToolType): string[] {
  switch (toolType) {
    case "claude":
    case "codex":
      return ["--", PROMPT_SLOT];
    default:
      return [];
  }
}

/** The per-type resume template (the Rust template, mirrored): the two
 *  machine-mode CLIs continue a session from their command line; nothing
 *  is assumed for the rest. */
export function resumeArgvFor(toolType: AgentToolType): string[] {
  switch (toolType) {
    case "claude":
      return [`--resume=${SESSION_ID_SLOT}`];
    case "opencode":
      return ["-s", SESSION_ID_SLOT];
    default:
      return [];
  }
}

/** The per-type capture template: claude / opencode name their session in
 *  their event stream; everything else starts at `none`. */
export function sessionCaptureFor(toolType: AgentToolType): SessionCapture {
  return toolType === "claude" || toolType === "opencode" ? { kind: "json" } : { kind: "none" };
}

/** The tool-type set plus `custom`, in display order. */
export const AGENT_TOOL_TYPES: readonly AgentToolType[] = [
  "claude",
  "opencode",
  "codex",
  "gemini",
  "copilot",
  "kimi",
  "amp",
  "custom",
];

export const CLAUDE_ALT_SCREEN_ENV = "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN";

/** The OS the app runs on, as far as a program default cares. */
export type HostOs = "windows" | "other";

/** Read the host OS off the user agent (the Windows webview reports
 *  "Windows NT"; jsdom does not, so tests pass the OS explicitly). */
export function detectHostOs(
  userAgent: string = typeof navigator === "undefined" ? "" : navigator.userAgent,
): HostOs {
  return /Windows NT/i.test(userAgent) ? "windows" : "other";
}

/** Types whose Windows install is an npm shim: `<name>.cmd` beside a POSIX
 *  sh script of the bare name. The bare name cannot be the default there —
 *  the process spawner resolves it to the script and fails with error 193.
 *  The others ship a real `.exe`, which a bare name resolves to. */
const NPM_SHIPPED: ReadonlySet<AgentToolType> = new Set(["claude", "codex", "gemini", "copilot", "amp"]);

/** The program a new tool of `toolType` runs, on `os`. Mirrors the Rust
 *  template, which decides with the real target OS. */
export function defaultProgram(toolType: AgentToolType, os: HostOs = detectHostOs()): string {
  if (toolType === "custom") return "";
  return os === "windows" && NPM_SHIPPED.has(toolType) ? `${toolType}.cmd` : toolType;
}

/** A new tool's defaults (the Rust template, mirrored). */
export function templateFor(toolType: AgentToolType, os: HostOs = detectHostOs()): AgentTool {
  return {
    id: 0,
    name: toolType === "custom" ? "" : toolType,
    tool_type: toolType,
    program: defaultProgram(toolType, os),
    args: [],
    model: null,
    runtime: { kind: "host" },
    env: toolType === "claude" ? { [CLAUDE_ALT_SCREEN_ENV]: "1" } : {},
    enabled: true,
    max_busy: null,
    // Always tty by default; the modal OFFERS json where a machine mode exists.
    transport: "tty",
    resume_argv: resumeArgvFor(toolType),
    prompt_argv: promptArgvFor(toolType),
    session_capture: sessionCaptureFor(toolType),
    agent_args_allowed: [],
    agent_args_any: false,
    run_as: null,
    instructions: "",
    mcp_off: false,
  };
}

/** In a tool's arguments: replaced by the instructions themselves. */
export const INSTRUCTIONS_SLOT = "{instructions}";
/** In a tool's arguments: replaced by the path of a file holding them. */
export const INSTRUCTIONS_FILE_SLOT = "{instructions_file}";

/** Whether and how a tool's instructions reach its CLI, for the form. The
 *  save itself is checked in Rust, which decides. */
export function instructionsRoute(
  toolType: AgentToolType,
  args: readonly string[],
  asAccount: boolean,
): { passed: boolean; say: string } {
  const named = (slot: string): boolean => args.some((a) => a.includes(slot));
  const unreadable = {
    passed: false,
    say: "Not passed: they go in a file of the app's own, which the account the tool runs as cannot read.",
  };
  if (named(INSTRUCTIONS_FILE_SLOT)) {
    return asAccount
      ? unreadable
      : { passed: true, say: `Passed as a file, where the arguments say ${INSTRUCTIONS_FILE_SLOT}.` };
  }
  if (named(INSTRUCTIONS_SLOT)) {
    return { passed: true, say: `Passed as text, where the arguments say ${INSTRUCTIONS_SLOT}.` };
  }
  switch (toolType) {
    case "claude":
      return { passed: true, say: "Added to Claude's own system prompt at every start, resumes too." };
    case "codex":
      return { passed: true, say: "Added to Codex's own instructions at every start, resumes too." };
    case "opencode":
    case "copilot":
      return asAccount
        ? unreadable
        : { passed: true, say: "Added to the CLI's own instructions at every start, resumes too." };
    default:
      return {
        passed: false,
        say:
          `Not passed: the app knows no option of ${toolType === "custom" ? "a custom program" : toolType} for them. ` +
          `Put ${INSTRUCTIONS_FILE_SLOT} or ${INSTRUCTIONS_SLOT} in the arguments.`,
      };
  }
}

/** How a tool's agents get the app's MCP server. */
export type McpRouteKind = "launch" | "off" | "strict" | "own" | "account" | "container" | "unsupported";

/** What of a tool decides it. */
export type McpRouteInput = Pick<AgentTool, "tool_type" | "args" | "run_as" | "mcp_off"> & {
  runtime: { kind: AgentRuntime["kind"] };
};

/** How a tool's agents get the app's MCP server, for the form and the MCP
 *  page. The launch itself is decided in Rust. `appOn`: the app-wide
 *  switch. */
export function mcpRoute(tool: McpRouteInput, appOn: boolean): { kind: McpRouteKind; say: string } {
  const type = tool.tool_type;
  if ((tool.run_as ?? "").trim() !== "") {
    return { kind: "account", say: "Not passed: the account the tool runs as cannot read the app's files." };
  }
  if (tool.runtime.kind === "docker_exec") {
    return { kind: "container", say: "Not passed: the app cannot put its server into this container." };
  }
  if (type === "gemini" || type === "kimi" || type === "amp" || type === "custom") {
    return {
      kind: "unsupported",
      say: `Not passed: the app knows no launch option of ${type === "custom" ? "a custom program" : type} for it.`,
    };
  }
  if (!appOn) return { kind: "off", say: "Not passed: switched off for every agent." };
  if (tool.mcp_off) return { kind: "off", say: "Not passed: switched off for this tool." };
  // After `--` every word is the prompt.
  const end = tool.args.indexOf("--");
  const options = end < 0 ? tool.args : tool.args.slice(0, end);
  if (type === "claude" && options.includes("--strict-mcp-config")) {
    return { kind: "strict", say: "Not passed: --strict-mcp-config asks for only the tool's own servers." };
  }
  if (type === "codex" && options.some((a) => a.includes("mcp_servers.chappa-ai"))) {
    return { kind: "own", say: "Not passed: the arguments already define chappa-ai." };
  }
  return {
    kind: "launch",
    say:
      tool.runtime.kind === "contained"
        ? "Passed at every start, resumes too, when the app has its server for the container."
        : "Passed at every start, resumes too.",
  };
}

/** Deep copy so a form can edit without touching the store's object. */
export function cloneTool(t: AgentTool): AgentTool {
  return {
    ...t,
    args: [...t.args],
    env: { ...t.env },
    runtime: { ...t.runtime },
    resume_argv: [...(t.resume_argv ?? [])],
    prompt_argv: [...(t.prompt_argv ?? [])],
    session_capture: { ...(t.session_capture ?? { kind: "none" }) },
    agent_args_allowed: [...(t.agent_args_allowed ?? [])],
    agent_args_any: t.agent_args_any ?? false,
    run_as: t.run_as ?? null,
    instructions: t.instructions ?? "",
    mcp_off: t.mcp_off ?? false,
  };
}

/** One line for the list row: `host` or `docker: C (-u U, -w W)`. */
export function runtimeSummary(runtime: AgentRuntime): string {
  if (runtime.kind === "host") return "host";
  if (runtime.kind === "contained") {
    return `contained${runtime.worktree === "read-only" ? " (read-only worktree)" : ""}: ${runtime.image}`;
  }
  const parts: string[] = [];
  if (runtime.user) parts.push(`-u ${runtime.user}`);
  if (runtime.workdir) parts.push(`-w ${runtime.workdir}`);
  if (runtime.tty === false) parts.push("no tty");
  return `docker: ${runtime.container}${parts.length ? ` (${parts.join(", ")})` : ""}`;
}

/** The container a tool names, or null for Host. */
export function toolContainer(tool: AgentTool): string | null {
  return tool.runtime.kind === "docker_exec" ? tool.runtime.container : null;
}

/** The IPC seam. Tests inject a fake. */
export type AgentToolsListing = ipc.AgentToolsListingDto;

export interface AgentToolsApi {
  listAgentTools(): Promise<AgentToolsListing>;
  upsertAgentTool(tool: AgentTool): Promise<AgentTool>;
  deleteAgentTool(id: number): Promise<void>;
  parseAgentCommand(line: string): Promise<ParsedAgentCommand>;
}

/** The real adapter. Outside Tauri (plain browser, vitest) the registry is
 *  empty and edits stay in memory. */
export const tauriAgentToolsApi: AgentToolsApi = {
  listAgentTools: () =>
    ipc.inTauri() ? ipc.listAgentTools() : Promise.resolve({ tools: [], machine_mode_types: [] }),
  upsertAgentTool: (tool) =>
    ipc.inTauri() ? ipc.upsertAgentTool(tool) : Promise.resolve({ ...tool, id: tool.id || Date.now() }),
  deleteAgentTool: (id) => (ipc.inTauri() ? ipc.deleteAgentTool(id) : Promise.resolve()),
  parseAgentCommand: (line) =>
    ipc.inTauri()
      ? ipc.parseAgentCommand(line)
      : Promise.resolve({
          tool: { ...templateFor("custom"), program: line.trim(), transport: "tty" },
          docker_detected: false,
          warnings: ["parser unavailable outside Tauri"],
        }),
};

/** Names in reading order: case does not matter, and "agent 2" comes before
 *  "agent 10". */
const byName = new Intl.Collator(undefined, { sensitivity: "base", numeric: true });

/** The observable box. `load()` at boot / on pane open; every mutation
 *  round-trips through Rust and adopts what it returns. */
export class AgentToolsStore {
  private tools: AgentTool[] = [];
  /** The tool types with a machine mode, as Rust reports them
   *  (`list_agent_tools.machine_mode_types`) — no frontend copy. */
  private machineModeTypes: AgentToolType[] = [];
  /** `list_agent_tools.mcp_server`: the MCP server's absolute path, `null`
   *  when the app found none, `undefined` while unknown (not loaded yet, or
   *  outside Tauri). */
  private mcpServerPath: string | null | undefined = undefined;
  /** `list_agent_tools.protection`: per tool id, whether its CLI is told to
   *  refuse the app's folders and other projects at launch. */
  private protectionById: Record<string, ipc.ToolProtectionDto> = {};
  private loaded = false;
  private readonly subs = new Set<(tools: AgentTool[]) => void>();

  constructor(private readonly api: AgentToolsApi = tauriAgentToolsApi) {}

  /** A copy of the current list, by name: every list and menu shows agents
   *  in this order, so a shared name prefix groups them. */
  get(): AgentTool[] {
    return this.tools.map(cloneTool).sort((a, b) => byName.compare(a.name, b.name) || a.id - b.id);
  }

  /** The tools the "New agent ▸" menu offers: enabled only. */
  enabled(): AgentTool[] {
    return this.get().filter((t) => t.enabled);
  }

  byId(id: number): AgentTool | undefined {
    const t = this.tools.find((t) => t.id === id);
    return t ? cloneTool(t) : undefined;
  }

  /** Whether the Transport picker may offer `json` for `toolType`
   *  (Rust's `agent_json::machine_mode`, shipped with the listing). */
  hasMachineMode(toolType: AgentToolType): boolean {
    return this.machineModeTypes.includes(toolType);
  }

  /** The MCP server binary's absolute path as the app resolved it; `null`
   *  when nothing resolved, `undefined` while unknown. */
  mcpServer(): string | null | undefined {
    return this.mcpServerPath;
  }

  /** What Rust says about tool `id`'s launch protection; `undefined` while
   *  unknown (not loaded yet, outside Tauri). */
  protection(id: number): ipc.ToolProtectionDto | undefined {
    return this.protectionById[String(id)];
  }

  async load(): Promise<AgentTool[]> {
    try {
      const listing = await this.api.listAgentTools();
      this.tools = listing.tools;
      this.machineModeTypes = [...listing.machine_mode_types];
      this.mcpServerPath = listing.mcp_server;
      this.protectionById = { ...(listing.protection ?? {}) };
      this.loaded = true;
    } catch {
      this.tools = [];
    }
    this.notify();
    return this.get();
  }

  /** Insert (`id === 0`) or replace. Rejects with Rust's message. */
  async upsert(tool: AgentTool): Promise<AgentTool> {
    if (!this.loaded) await this.load();
    const stored = await this.api.upsertAgentTool(tool);
    const idx = this.tools.findIndex((t) => t.id === stored.id);
    if (idx >= 0) this.tools[idx] = stored;
    else this.tools.push(stored);
    this.notify();
    await this.refreshProtection();
    return cloneTool(stored);
  }

  /** Re-read the protection verdicts after an edit (they follow the args);
   *  a failed read keeps the ones already shown. */
  private async refreshProtection(): Promise<void> {
    try {
      const listing = await this.api.listAgentTools();
      this.protectionById = { ...(listing.protection ?? {}) };
    } catch {
      return;
    }
    this.notify();
  }

  /** Rejects — with the message NAMING the live processes — when a live
   *  agent references the tool (the Rust refusal). */
  async delete(id: number): Promise<void> {
    await this.api.deleteAgentTool(id);
    this.tools = this.tools.filter((t) => t.id !== id);
    this.notify();
  }

  parse(line: string): Promise<ParsedAgentCommand> {
    return this.api.parseAgentCommand(line);
  }

  subscribe(fn: (tools: AgentTool[]) => void): () => void {
    this.subs.add(fn);
    return () => {
      this.subs.delete(fn);
    };
  }

  private notify(): void {
    const snapshot = this.get();
    for (const fn of [...this.subs]) fn(snapshot);
  }
}

/** The app-wide instance. */
export const agentToolsStore = new AgentToolsStore();
