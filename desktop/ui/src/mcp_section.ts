// The MCP tab of the settings pane: the app's own MCP server, who gets it
// and which of its tools.
//
// - What the server and the control surface behind it are doing, with a Test
//   button that starts the server and asks for its tools.
// - Agents started from the app: the switch for all of them, and for each
//   agent tool how its agents get the server or why they do not.
// - The tool groups. A group that is off is refused in the app itself; the
//   list here only names what that is.
// - Sessions started elsewhere: each agent CLI found and whether it has the
//   server registered. What a button runs is shown in full first; the app
//   runs exactly that, with the person's key where it lets sessions act as
//   them.
//
// Everything the app sends back is drawn as text.

import { mcpRoute, type AgentTool, type AgentToolsStore } from "./agent_tools";
import type { Help } from "./field_help";
import * as ipc from "./ipc";
import type { McpAct, McpGroupDto, McpOutsideDto, McpOutsideRowDto, McpStatusDto, McpTestDto } from "./ipc";
import type { Settings, SettingsStore } from "./settings";
import { asTable, tableCell, tableRow } from "./settings_table";
import { SMALL_BTN_CSS, checkbox, rowNote, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";
import { visibleText } from "./visible";

export interface McpApi {
  status(): Promise<McpStatusDto | null>;
  test(): Promise<McpTestDto>;
  outside(): Promise<McpOutsideDto | null>;
  apply(id: string, act: McpAct, shown: string[]): Promise<McpOutsideRowDto>;
  copy(text: string): Promise<void>;
}

export const realMcpApi: McpApi = {
  // Outside the app (tests, a plain browser) there is nothing to ask.
  status: () => (ipc.inTauri() ? ipc.mcpStatus() : Promise.resolve(null)),
  test: ipc.mcpTest,
  outside: () => (ipc.inTauri() ? ipc.mcpOutside() : Promise.resolve(null)),
  apply: ipc.mcpOutsideApply,
  copy: (text) => (navigator.clipboard ? navigator.clipboard.writeText(text) : ipc.writeClipboardText(text)),
};

const NAME_CSS = "font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);overflow-wrap:anywhere;";
const TEXT_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);overflow-wrap:anywhere;";
const CODE_CSS =
  "margin:0;padding:6px 8px;border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);background:var(--ui-bg);" +
  "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text);white-space:pre-wrap;overflow-wrap:anywhere;user-select:text;-webkit-user-select:text;";
const BUTTONS_CSS = "display:flex;flex-wrap:wrap;gap:6px;padding:6px 0;";

/** What each optional group is, in the page's words. */
const GROUP_HELP: Record<string, Help> = {
  core: "Start, read and message processes and agents. Always on: it is what the server is for.",
  scratchpads: "Notes the agents of a project share.",
  todos: "The project's shared to-do list, with locks and comments.",
  timers: {
    line: "Wake an agent later, or once another has gone quiet.",
    details: "Timers already set still fire when this is off; agents can no longer set, list or cancel any.",
  },
  broker: {
    line: "Calls to outside services through the app's credential broker.",
    details: "Off also stops the commands contained agents use for the same services (an HTTP service, a CLI, git's credential helper).",
  },
  jobs: "Build and test jobs of a stack, run in containers.",
};

const ACT_LABEL: Record<McpAct, string> = { register: "Register", update: "Update", remove: "Remove" };
const STATE_LABEL: Record<McpOutsideRowDto["state"], string> = {
  none: "Not registered",
  current: "Registered",
  outdated: "Registered, needs an update",
  unknown: "Not known",
};

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function smallButton(label: string, action: string, onClick: () => void): HTMLButtonElement {
  const b = el("button", SMALL_BTN_CSS, label);
  b.type = "button";
  b.dataset.action = action;
  b.addEventListener("click", onClick);
  return b;
}

const message = (err: unknown): string => (err instanceof Error ? err.message : String(err));

export interface McpSectionOptions {
  settings: SettingsStore;
  tools: AgentToolsStore;
  api?: McpApi;
}

export class McpSection {
  readonly element: HTMLDivElement;
  private readonly api: McpApi;
  private readonly settings: SettingsStore;
  private readonly tools: AgentToolsStore;
  private readonly server = el("span", TEXT_CSS);
  private readonly surface = el("span", TEXT_CSS);
  private readonly testNote = rowNote();
  private readonly testButton: HTMLButtonElement;
  private readonly agentsSwitch: HTMLInputElement;
  private readonly toolList = el("div", "");
  private readonly groupsCard: HTMLDivElement;
  private readonly groupBoxes = new Map<string, HTMLInputElement>();
  private readonly outsideList = el("div", "");
  private readonly outsideNote = rowNote();
  private readonly other = el("div", "");
  private unsubscribe: (() => void)[] = [];

  constructor(opts: McpSectionOptions) {
    this.api = opts.api ?? realMcpApi;
    this.settings = opts.settings;
    this.tools = opts.tools;
    this.element = document.createElement("div");
    this.element.className = "chappa-mcp-section";

    // --- the server -------------------------------------------------------------
    const server = settingsSection("MCP SERVER", {
      line: "chappa-ai-mcp lets agents use the app: its processes, agents, notes and timers.",
      details: "It comes with the app. An agent CLI starts it and talks to it; it passes each call on to the app.",
    });
    this.server.dataset.role = "mcpServer";
    this.surface.dataset.role = "mcpSurface";
    this.testNote.dataset.role = "mcpTest";
    this.testButton = smallButton("Test", "mcpTest", () => void this.test());
    this.testButton.disabled = true;
    server.card.append(
      settingsRow("Program", this.server, "Found beside the app, else on PATH."),
      settingsRow("Control surface", this.surface, "The app's own local address the server calls."),
    );
    const test = settingsRow("Test", this.testButton, "Starts the server, lists its tools and checks that it reaches the app.");
    test.appendChild(this.testNote);
    server.card.appendChild(test);
    this.element.appendChild(server.element);

    // --- agents started here ----------------------------------------------------
    const agents = settingsSection("AGENTS STARTED FROM THE APP", "They act as themselves, never as you.");
    this.agentsSwitch = checkbox();
    this.agentsSwitch.dataset.setting = "agentMcp";
    this.agentsSwitch.addEventListener("change", () => void this.settings.update({ agentMcp: this.agentsSwitch.checked }));
    agents.card.appendChild(
      settingsRow("Give them the server", this.agentsSwitch, {
        line: "Every agent gets it when it starts, with nothing to register.",
        details:
          "Added to the command line at every launch, resumes too, so no file of your project and no config of the " +
          "CLI is changed. The server uses the agent's own token.\n\n" +
          "Each agent tool has its own switch in its form (Settings ▸ Agents).",
      }),
    );
    asTable(this.toolList, "mcp-agents");
    this.toolList.dataset.role = "mcpAgents";
    agents.card.appendChild(settingsBlock(this.toolList));
    this.element.appendChild(agents.element);

    // --- the tool groups --------------------------------------------------------
    const groups = settingsSection("TOOLS AGENTS GET", {
      line: "A group that is off is not offered to agents, and the app refuses its calls.",
      details:
        "The refusal counts at once, for running agents too, and for sessions outside the app that use the server. " +
        "An agent's list of tools changes when it next asks for it, usually when it is started again.",
    });
    this.groupsCard = groups.card;
    this.element.appendChild(groups.element);

    // --- sessions started elsewhere ---------------------------------------------
    const outside = settingsSection("SESSIONS YOU START ELSEWHERE", {
      line: "A CLI you start in a terminal or an editor outside the app acts as you in it.",
      details:
        "It uses your own token, so it may do everything you can do in the app except what needs your security key. " +
        "Registering runs the CLI's own command, which is shown first and waits for your key; the app never edits a " +
        "CLI's config itself.",
    });
    asTable(this.outsideList, "mcp-outside");
    this.outsideList.dataset.role = "mcpOutside";
    this.outsideNote.dataset.role = "mcpOutsideNote";
    outside.card.appendChild(settingsBlock(this.outsideNote, this.outsideList, this.other));
    this.element.appendChild(outside.element);

    this.sync(this.settings.get());
    this.syncTools(this.tools.get());
  }

  /** Called by the pane on open. */
  activate(): void {
    this.stop();
    this.unsubscribe = [
      this.settings.subscribe((s) => this.sync(s)),
      this.tools.subscribe((tools) => this.syncTools(tools)),
    ];
    this.sync(this.settings.get());
    void this.refresh();
  }

  deactivate(): void {
    this.stop();
  }

  dispose(): void {
    this.stop();
    this.element.remove();
  }

  private stop(): void {
    for (const off of this.unsubscribe) off();
    this.unsubscribe = [];
  }

  private async refresh(): Promise<void> {
    try {
      const status = await this.api.status();
      if (status) this.showStatus(status);
    } catch (err) {
      this.server.textContent = message(err);
    }
    await this.refreshOutside();
  }

  private showStatus(s: McpStatusDto): void {
    this.server.textContent = s.server === null ? "Missing: chappa-ai-mcp is neither beside the app nor on PATH. Put it there and restart the app." : visibleText(s.server);
    this.server.dataset.state = s.server === null ? "missing" : "found";
    this.surface.textContent = s.surface === null ? "Down: agents cannot reach the app. Restart it." : `Up at ${visibleText(s.surface)}`;
    this.surface.dataset.state = s.surface === null ? "down" : "up";
    this.testButton.disabled = s.server === null || s.surface === null;
    this.showGroups(s.groups);
  }

  private async test(): Promise<void> {
    this.testButton.disabled = true;
    this.testNote.textContent = "Starting…";
    try {
      const r = await this.api.test();
      this.testNote.dataset.ok = String(r.ok);
      this.testNote.textContent = visibleText(r.say);
    } catch (err) {
      this.testNote.dataset.ok = "false";
      this.testNote.textContent = message(err);
    }
    this.testButton.disabled = false;
  }

  // --- agents and groups -----------------------------------------------------

  private sync(s: Settings): void {
    this.agentsSwitch.checked = s.agentMcp;
    for (const [id, box] of this.groupBoxes) box.checked = box.disabled || !s.mcpGroupsOff.includes(id);
    this.syncTools(this.tools.get());
  }

  private syncTools(tools: AgentTool[]): void {
    this.toolList.replaceChildren();
    if (tools.length === 0) {
      this.toolList.appendChild(el("div", TEXT_CSS, "No agent tools yet."));
      return;
    }
    for (const tool of tools) {
      const { kind, say } = mcpRoute(tool, this.settings.get().agentMcp);
      const how = el("span", TEXT_CSS, say);
      how.dataset.route = kind;
      const row = tableRow(
        tableCell("name", el("span", NAME_CSS, tool.name || tool.program)),
        tableCell("type", el("span", TEXT_CSS, tool.tool_type)),
        tableCell("state", how),
      );
      row.dataset.agentTool = String(tool.id);
      this.toolList.appendChild(row);
    }
  }

  private showGroups(groups: McpGroupDto[]): void {
    this.groupBoxes.clear();
    this.groupsCard.replaceChildren();
    for (const g of groups) {
      const box = checkbox();
      box.dataset.group = g.id;
      box.disabled = g.always;
      box.addEventListener("change", () => {
        const off = this.settings.get().mcpGroupsOff.filter((id) => id !== g.id);
        void this.settings.update({ mcpGroupsOff: box.checked ? off : [...off, g.id] });
      });
      this.groupBoxes.set(g.id, box);
      const row = settingsRow(g.label, box, GROUP_HELP[g.id]);
      const fold = document.createElement("details");
      fold.dataset.role = "mcpTools";
      const summary = document.createElement("summary");
      summary.textContent = `${g.tools.length} tools`;
      const list = el("ul", "margin:4px 0 0;padding-left:18px;");
      for (const t of g.tools) {
        const item = document.createElement("li");
        const name = el("code", "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text);overflow-wrap:anywhere;", t.name);
        item.append(name, document.createTextNode(` ${t.say}`));
        list.appendChild(item);
      }
      fold.append(summary, list);
      const line = rowNote();
      line.appendChild(fold);
      row.appendChild(line);
      this.groupsCard.appendChild(row);
    }
    this.sync(this.settings.get());
  }

  // --- sessions started elsewhere ---------------------------------------------

  private async refreshOutside(): Promise<void> {
    try {
      const dto = await this.api.outside();
      if (dto) this.showOutside(dto);
    } catch (err) {
      this.outsideNote.textContent = message(err);
    }
  }

  private showOutside(dto: McpOutsideDto): void {
    this.outsideNote.textContent = dto.refusal ?? (dto.rows.length === 0 ? "No agent CLI was found on PATH." : "");
    this.outsideList.replaceChildren(...dto.rows.map((r) => this.outsideRow(r)));
    this.other.replaceChildren();
    if (dto.snippet !== null) {
      const more = el("div", "padding-top:6px;");
      const open = smallButton("Another client or an editor…", "mcpOther", () => {
        more.replaceChildren(open, this.snippet("Most clients read these lines in their MCP settings:", dto.snippet!));
      });
      more.appendChild(open);
      this.other.appendChild(more);
    }
  }

  /** Lines to paste, with a Copy button. */
  private snippet(say: string, text: string): HTMLDivElement {
    const box = el("div", "padding-top:6px;");
    const copy = smallButton("Copy", "mcpCopy", () => {
      this.api.copy(text).then(
        () => (copy.textContent = "Copied"),
        () => (copy.textContent = "Not copied"),
      );
    });
    const buttons = el("div", BUTTONS_CSS);
    buttons.appendChild(copy);
    box.append(el("div", `${TEXT_CSS}padding-bottom:4px;`, visibleText(say)), el("pre", CODE_CSS, text), buttons);
    return box;
  }

  private outsideRow(r: McpOutsideRowDto): HTMLDivElement {
    // What a button would run, or what came of it: a line of its own under
    // the row.
    const more = el("div", "");
    const state = el("span", TEXT_CSS, STATE_LABEL[r.state]);
    state.dataset.state = r.state;
    const actions = r.offers.map((o) =>
      smallButton(`${ACT_LABEL[o.act]}…`, `mcp-${o.act}`, () => {
        const say = el("div", `${TEXT_CSS}padding-bottom:4px;`);
        say.textContent =
          `This runs${o.key ? ", once you approve it with your key" : ""}:` +
          (o.act === "remove" ? "" : ` (every ${r.label} session you start outside the app then acts as you)`);
        const code = el("pre", CODE_CSS, o.commands.map((c) => visibleText(c)).join("\n"));
        code.dataset.role = "mcpCommands";
        const run = smallButton(o.key ? "Run with your key" : "Run", "mcpRun", () => {
          run.disabled = true;
          this.api.apply(r.id, o.act, o.commands).then(
            () => this.refreshOutside(),
            (err: unknown) => {
              const note = el("div", TEXT_CSS, visibleText(message(err)));
              note.dataset.role = "mcpError";
              more.replaceChildren(note);
            },
          );
        });
        const buttons = el("div", BUTTONS_CSS);
        buttons.append(run, smallButton("Cancel", "mcpCancel", () => more.replaceChildren()));
        more.replaceChildren(say, code, buttons);
      }),
    );
    if (r.snippet !== null) {
      const text = r.snippet;
      actions.push(
        smallButton("Show the lines…", "mcpSnippet", () => {
          more.replaceChildren(this.snippet(`Add these lines to ${r.config} yourself:`, text));
        }),
      );
    }
    const name = el("span", NAME_CSS, r.label);
    name.title = r.program;
    const row = tableRow(tableCell("name", name), tableCell("state", state), tableCell("actions", ...actions));
    // The state's label says it all when nothing is wrong.
    if (r.state === "outdated" || r.state === "unknown" || r.say !== `${STATE_LABEL[r.state]}.`) {
      row.appendChild(el("div", TEXT_CSS, visibleText(r.say)));
    }
    row.appendChild(more);
    row.dataset.cli = r.id;
    return row;
  }
}
