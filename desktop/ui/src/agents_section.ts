// The Agents section of the settings pane: the tool list
// (name, type, model, runtime summary, enabled toggle), an edit modal with
// every registry field (env as key/value rows, runtime as a Host/Docker
// segmented picker revealing container/user/workdir/tty, the two busy
// limits, the Resume group: how the session id is captured and the argv that
// continues one), the "Add from command…" paste box (Rust's command-string
// parser → prefilled modal), and "Delete" with the live-reference refusal
// shown inline. The agent settings (`agentReadyQuietMs`, `agentReadyMaxWaitMs`,
// `agentStaleAfterS`) live here too — they are agent knobs, not terminal ones.
// The timer knobs have their own tab (timers_section.ts).
//
// Same house rules as the rest of the pane: no Save button for the list
// (toggles persist immediately); the MODAL has Save/Cancel because a
// half-typed tool must not be written on every keystroke. Every commit
// round-trips through the store, which adopts what Rust returns.

import { SECURE_PROTECTION_CSS, secureAccountCheckCss, secureAccountSummaryCss } from "./security_palette";
import { mountPageHeader } from "./page_header";
import { Segmented } from "./segmented";
import {
  AGENT_TOOL_TYPES,
  SESSION_CAPTURE_KINDS,
  PROMPT_SLOT,
  SESSION_ID_SLOT,
  detectHostOs,
  instructionsRoute,
  mcpRoute,
  runtimeSummary,
  templateFor,
  type AgentTool,
  type AgentToolType,
  type AgentToolsStore,
  type SessionCapture,
  type SessionCaptureKind,
} from "./agent_tools";
import {
  AGENT_READY_MAX_WAIT_MAX,
  AGENT_READY_MAX_WAIT_MIN,
  AGENT_READY_QUIET_MAX,
  AGENT_READY_QUIET_MIN,
  AGENT_STALE_AFTER_MAX,
  AGENT_STALE_AFTER_MIN,
  type Settings,
  type SettingsStore,
} from "./settings";
import { ArgList } from "./arg_list";
import { asTable, tableCell, tableRow } from "./settings_table";
import { FieldHelp, type HelpText } from "./field_help";
import { formRow, formSection, helpNote, rowNote, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";
import {
  agentJobsPolicy,
  checkRunAsAccount,
  containedEngineState,
  forgetRunAsPassword,
  jobMounts,
  jobRegistries,
  modelEndpoints,
  setAgentJobsPolicy,
  setJobMounts,
  setJobRegistries,
  setModelEndpoints,
  startPodmanMachine,
  storeRunAsPassword,
  type AccountReportDto,
  type AgentJobsPolicy,
  type AgentJobsPolicyDto,
  type ContainedEngineStateDto,
  type JobMountsDto,
  type JobRegistriesDto,
  type ModelEndpointsDto,
  type ModelServerAsk,
} from "./ipc";

const ROW_CSS = "display:flex;flex-wrap:wrap;align-items:center;gap:8px;padding:5px 0;";
const TAG_CSS =
  "flex:none;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-muted);padding:1px 6px;border:1px solid var(--ui-border-control);border-radius:10px;" +
  "box-sizing:border-box;max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;";
const MUTED_CSS = "min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--ui-text-muted);font:var(--ui-size-small) var(--ui-font-mono);";
const NAME_CSS = "min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;";
const SMALL_BTN_CSS =
  "flex:none;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);" +
  "font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;padding:3px 8px;";
const INPUT_CSS =
  "background:var(--ui-bg);color:var(--ui-text);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:3px 6px;" +
  "font:var(--ui-size-small) var(--ui-font-mono);outline:none;min-width:0;";
const SELECT_CSS =
  "background:var(--ui-bg-control);color:var(--ui-text);border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:3px 6px;" +
  "font:var(--ui-size-small) var(--ui-font-sans);outline:none;";
const HINT_CSS = "font:var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-muted);padding:0 0 6px;line-height:1.45;";
const ERROR_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-warn);padding:4px 0;white-space:pre-wrap;";

// The modal: a backdrop over the pane, a 560px column of label/control rows.
const BACKDROP_CSS =
  "position:fixed;top:0;right:0;bottom:0;left:0;z-index:70;display:flex;align-items:center;" +
  "justify-content:center;background:var(--ui-backdrop);";
const BOX_CSS =
  "width:560px;max-width:calc(100vw - 32px);max-height:calc(100vh - 32px);overflow-y:auto;" +
  "background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-lg);padding:16px 18px;" +
  "color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);box-shadow:0 8px 32px var(--ui-shadow-strong);";
/** The form's header stays at the top while the fields scroll under it. The
 *  negative margins undo BOX_CSS's padding, so nothing shows around it. */
const FORM_HEADER_CSS =
  "position:sticky;top:0;z-index:1;display:flex;align-items:center;gap:8px;margin:-16px -18px 0;padding:12px 18px 8px;" +
  "background:var(--ui-bg-menu);";
/** A settings row's list with its button under it. */
const LIST_CONTROL_CSS = "display:flex;flex-direction:column;align-items:flex-start;gap:6px;width:340px;max-width:100%;";
/** A form control made of several parts (a list with its buttons and notes). */
const STACK_CSS = "display:flex;flex-direction:column;gap:4px;flex:1 1 240px;min-width:0;";
const BUTTON_ROW_CSS = "display:flex;justify-content:flex-end;gap:8px;padding-top:12px;";
const OK_BTN_CSS =
  "border:1px solid var(--ui-primary-border);border-radius:var(--ui-radius-sm);background:var(--ui-primary-bg);color:var(--ui-text-on-accent);font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:4px 12px;";

/** "Arguments from agents": what the list and the toggle do, and how far
 *  that protection reaches. */
export const AGENT_ARGS_HELP: HelpText = {
  line: "Words agents may add to the command line; ticking the box lets them add anything.",
  details:
    "When an agent (not you) starts this tool, it may add only these words to the command line, one per row; " +
    "anything else is refused. Empty = nothing. Never list a permission-bypass flag.\n\n" +
    "\"Agents may pass any arguments\" lifts the limit for this tool.\n\n" +
    "This holds only for agents that cannot read your files (tools in a container): an agent running on this " +
    "computer with a shell, as you, can read the app's own token and act as you.",
};

/** The help per capture kind. */
const CAPTURE_HELP: Record<SessionCaptureKind, HelpText> = {
  json: {
    line: "Takes the id from the tool's JSON events; needs the JSON transport.",
    details:
      "The machine-mode adapter's typed id (JSON transport). A TTY spawn of this tool has no adapter and " +
      "captures nothing by itself; an id the process announces is still recorded.",
  },
  regex: {
    line: "Finds the id in what the program prints, with the pattern below.",
    details:
      "One capture group, run over every plain-text line the process prints; the latest match wins, so an id " +
      "printed at exit is the one kept.\n\nA pattern that never matches is not an error: the row shows " +
      "“Resume unavailable (no session id seen)”.",
  },
  announced: {
    line: "Uses only the id the program announces itself.",
    details:
      "The process prints OSC 777;session;<id>, in a shell:\n" +
      "printf '\\033]777;session;%s\\007' \"$ID\"\nor calls the set_session MCP tool.\n\n" +
      "A Claude tool in a terminal on this computer is started with a session hook that reports the id.",
  },
  none: {
    line: "No automatic capture. The row offers Resume only if the program announces an id.",
    details: "To announce one, the process prints OSC 777;session;<id> or calls the set_session MCP tool.",
  },
};

/** How an argument list is edited and what its rows mean. */
const ARG_LIST_DETAILS =
  "Each row reaches the program as exactly one argument, spaces included. An option and its value are two rows; " +
  "the value is only drawn indented.\n\n" +
  "Enter adds the next row, Shift+Enter a line break inside one, Alt+Up and Alt+Down move one. Several pasted " +
  "lines become a row each. Edit as text shows the list as one argument per line.";

/** Resume, prompt and allowed words: a line of nothing but spaces is none. */
const dropBlank = (line: string): string => (line.trim() === "" ? "" : line);

const HOST_HELP: HelpText = { line: "Runs on this computer as you: it can read your files and act as you." };

const DOCKER_HELP: HelpText = {
  line: "Runs the program inside a container you already have running (docker exec).",
  details:
    "The program runs under a wrapper that records its process id, so closing the agent also stops the process " +
    "in the container.",
};

const CONTAINED_LOGIN =
  "The CLI's own login is kept in a podman volume for this tool, separate from your own CLI config: it holds a " +
  "token for your model account, which the container can use only through the model API.";

/** The Runtime row's help for a contained tool: what it is, and the login
 *  it keeps. */
export const CONTAINED_HELP: HelpText = {
  line: "Each agent gets its own container and sees only its worktree, not your home.",
  details:
    "Each agent runs in a new rootless podman container (Linux hosts). It sees only its own worktree, not your " +
    "home, the app's folders or other projects, and no container engine.\n\n" +
    "It reaches the app and the credential broker through sockets made for it, the stack only through a gateway " +
    "(the instance's running ports), and the outside only at the hosts listed below (the model API, package " +
    `registries). This is the boundary the docs mean.\n\n${CONTAINED_LOGIN}`,
};

/** The same on Windows: podman runs its containers in a machine VM. */
export const CONTAINED_HELP_WINDOWS: HelpText = {
  line: CONTAINED_HELP.line,
  details:
    "Each agent runs in a new rootless container in your podman machine (install Podman Desktop, or the podman " +
    "CLI and `podman machine init`; WSL2 with its default networking). It sees only its own worktree, not your " +
    "home, AppData, the app's folders or other projects, and no container engine.\n\n" +
    "It reaches the app and the credential broker through sockets made for it, the stack only through a gateway " +
    "(the instance's running ports), and the outside only at the hosts listed below (the model API, package " +
    "registries).\n\n" +
    "The gateway reaches the app over one connection per agent with a secret only it holds: other programs in " +
    "the podman machine could try that port, so this is a little weaker than on Linux, where the app's sockets " +
    `are mounted in.\n\n${CONTAINED_LOGIN}`,
};

/** A contained tool's read-only worktree switch. */
export const READ_ONLY_WORKTREE_HELP: HelpText = {
  line: "The agent reads the code and can change none of it.",
  details:
    "The agent's worktree is mounted read-only, for a reviewer. Its own home in the login volume stays " +
    "writable, and it still asks the broker for anything outside.",
};

/** Podman's state and starting its machine (Tauri by default). */
export interface ContainedEngineApi {
  state(): Promise<ContainedEngineStateDto>;
  /** Starts the stopped machine the state names. */
  start(): Promise<ContainedEngineStateDto>;
}

const tauriEngine: ContainedEngineApi = { state: containedEngineState, start: startPodmanMachine };

/** A contained tool's model servers on the person's network (Tauri by
 *  default). */
export interface ModelServersApi {
  get(toolId: number): Promise<ModelEndpointsDto>;
  /** Asks for the security key when the gate is on. */
  set(toolId: number, servers: ModelServerAsk[]): Promise<ModelEndpointsDto>;
}

const tauriModels: ModelServersApi = { get: modelEndpoints, set: setModelEndpoints };

/** The model-servers list: what each line opens, stated plainly. */
export const MODEL_SERVERS_HELP: HelpText = {
  line: "Each line opens a hole into your network: agents can send that server anything.",
  details:
    "Model servers on your network (an OpenAI-compatible model server on another computer), one per line as " +
    "name = address:port.\n\n" +
    "Each is limited to that one address and port: inside the container the server is reachable only as " +
    "name.chappa on that port. No other address or port of your network becomes reachable, and this computer " +
    "itself (localhost) never does. A host name must keep resolving to the kind of address it was approved for " +
    "(your network, or the internet).\n\n" +
    "Changing the list asks for your security key; a new server reaches agents started after, a removed one is " +
    "cut at once.",
};

/** `name = host:port` lines, or what is wrong with one. */
export function parseModelServers(text: string): { servers: ModelServerAsk[] } | { error: string } {
  const servers: ModelServerAsk[] = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line === "") continue;
    const eq = line.indexOf("=");
    const name = eq < 0 ? "" : line.slice(0, eq).trim();
    const target = eq < 0 ? "" : line.slice(eq + 1).trim();
    const colon = target.lastIndexOf(":");
    const host = colon < 0 ? "" : target.slice(0, colon).trim();
    const portText = colon < 0 ? "" : target.slice(colon + 1).trim();
    const port = /^[0-9]{1,5}$/.test(portText) ? Number(portText) : NaN;
    if (name === "" || host === "" || !(port >= 1 && port <= 65535)) {
      return { error: `"${line}" is not name = address:port (for example models = 192.168.1.20:4000)` };
    }
    servers.push({ name, host, port });
  }
  return { servers };
}

const RUN_AS_LINE = "The local account the CLI runs as. Empty = you, with your files and rights.";

/** "Run as" on Linux and macOS. */
export const RUN_AS_HELP_UNIX: HelpText = {
  line: RUN_AS_LINE,
  details:
    "A separate, limited user (not you, not an administrator or in a sudo/wheel group, not in docker or another " +
    "container-engine group, unable to read your home, the app's folders or your token) is a real boundary, " +
    "like a container.\n\n" +
    "The app starts it through sudo without a password prompt, so add the sudoers line Check shows (it lets you " +
    "start only this CLI as that account). Give the account its own CLI login and git identity, and reach the " +
    "project through a group you grant.\n\n" +
    "The app checks the account at every launch and refuses one that fails.",
};

/** "Run as" on Windows. */
export const RUN_AS_HELP_WINDOWS: HelpText = {
  line: RUN_AS_LINE,
  details:
    "A separate, limited standard user (not you, not in Administrators, docker-users or Hyper-V Administrators, " +
    "unable to read your profile, the app's folders or your token) is a real boundary, like a container.\n\n" +
    "Store its password once in the Windows prompt (kept in Credential Manager). The CLI runs at low integrity " +
    "so it cannot type into or control your windows; low integrity can only write where the account allows it, " +
    "so label the account's profile and the project folder for it:\n" +
    "icacls <folder> /setintegritylevel (OI)(CI)low\n\n" +
    "The app must be installed for all users so the account can run it. The app checks the account at every " +
    "launch and refuses one that fails.",
};

/** The account checks and the stored password (Tauri by default). */
export interface RunAsApi {
  check(account: string, program: string): Promise<AccountReportDto>;
  storePassword(account: string): Promise<void>;
  forgetPassword(account: string): Promise<void>;
}

const tauriRunAs: RunAsApi = {
  check: checkRunAsAccount,
  storePassword: storeRunAsPassword,
  forgetPassword: forgetRunAsPassword,
};

/** The stack-jobs setting (Tauri by default). */
export interface AgentJobsApi {
  get(): Promise<AgentJobsPolicyDto>;
  /** Asks for the security key when the gate is on. */
  set(policy: AgentJobsPolicy): Promise<AgentJobsPolicyDto>;
}

const tauriJobs: AgentJobsApi = { get: agentJobsPolicy, set: setAgentJobsPolicy };

/** The stack-jobs setting. */
export const JOBS_HELP: HelpText = {
  line: "Host jobs run agent-written code as you, each one only after your security key.",
  details:
    "Building and deploying are stack jobs an agent asks the app to run.\n\n" +
    "Container jobs run from a snapshot of the agent's worktree, read-only, with no secrets. Host jobs build " +
    "agent-written code as you (build scripts, test runners), so each one asks for your security key over the " +
    "job and its inputs.\n\nChanging this setting asks for your key too.",
};

/** The host folders jobs may read (Tauri by default). */
export interface JobMountsApi {
  get(): Promise<JobMountsDto>;
  /** Asks for the security key when the gate is on. */
  set(folders: string[]): Promise<JobMountsDto>;
}

const tauriMounts: JobMountsApi = { get: jobMounts, set: setJobMounts };

/** The folders list. */
export const MOUNTS_HELP: HelpText = {
  line: "Host folders stack jobs may read, one per line. Changing the list asks for your security key.",
  details:
    "Folders a stack job may mount, read-only (an SDK, a shared toolchain). A job's definition may name only " +
    "folders inside these.\n\nYour home itself, credential folders, the app's folders, projects and engine " +
    "sockets are refused whatever is listed.",
};

/** The hosts jobs on the registries network may reach (Tauri by default). */
export interface JobRegistriesApi {
  get(): Promise<JobRegistriesDto>;
  /** Asks for the security key when the gate is on. */
  set(hosts: string[]): Promise<JobRegistriesDto>;
}

const tauriRegistries: JobRegistriesApi = { get: jobRegistries, set: setJobRegistries };

/** The registries list. */
export const REGISTRIES_HELP: HelpText = {
  line: "Hosts stack jobs may get packages from, one per line. Changing it asks for your security key.",
  details:
    "Package registries a stack job with `network: registries` may reach over HTTPS: a name, or *.domain for " +
    "every name under it. Empty means the public npm, Yarn, NuGet, PyPI, crates and Maven Central registries.\n\n" +
    "Names that resolve to a private address are refused whatever is listed, and container image registries are " +
    "never reached from inside a job. A job's private feeds go through the credential broker instead.",
};

export interface AgentsSectionOptions {
  store: AgentToolsStore;
  settings: SettingsStore;
  /** Where the modal mounts. Defaults to document.body. */
  modalContainer?: HTMLElement;
  /** The account checks; tests pass a fake. */
  accounts?: RunAsApi;
  /** Whether this is Windows (the password buttons, the hint). */
  windows?: boolean;
  /** The stack-jobs setting; tests pass a fake. */
  jobs?: AgentJobsApi;
  /** The folders jobs may read; tests pass a fake. */
  mounts?: JobMountsApi;
  /** The registries jobs may reach; tests pass a fake. */
  registries?: JobRegistriesApi;
  /** Podman's state for contained tools; tests pass a fake. */
  engine?: ContainedEngineApi;
  /** A contained tool's model servers; tests pass a fake. */
  models?: ModelServersApi;
}

const MCP_SWITCH_HELP: HelpText = {
  line: "Agents started from the app reach it through its MCP server, with nothing to register.",
  details:
    "Added to the command line at every launch, so no file of your project and no config of the CLI is changed. " +
    "The server acts as the agent, with the agent's own token, never as you.\n\n" +
    "Each tool has its own switch in its form, which also says whether its CLI can be given a server this way.",
};
const MCP_DETAILS =
  "Lets the agent use the app's processes, agents, timers and notes as tools. The server acts as the agent, with " +
  "the agent's own token, never as you.\n\n" +
  "Claude Code, Codex, Copilot and opencode take it as a launch option; your own servers stay, and one you " +
  "registered as chappa-ai is not loaded twice. Off: Codex and Copilot are told to leave a registered one off " +
  "too, because they would not tell it which agent is asking.\n\n" +
  "Gemini, Kimi and Amp have no such option the app knows. A custom program is started exactly as written.";
const INSTRUCTIONS_DETAILS =
  "The agent's role in your own words, up to 24 KB. The app keeps them with the tool and passes them at every " +
  "launch; nothing is written into your project.\n\n" +
  "Claude Code and any arguments with {instructions_file} read them from a file made for the launch, which only " +
  "you can read. Codex takes them on its command line; on Windows that needs the tool's program to be codex.exe " +
  "itself, not the codex.cmd script. opencode and Copilot are pointed at the file through a variable.\n\n" +
  "Gemini, Kimi, Amp and custom programs get them only where the arguments name {instructions_file} (a path) or " +
  "{instructions} (the text). A tool whose instructions cannot be passed is not saved.";

/** What the modal edits: a tool draft plus what the paste box could not
 *  classify. */
interface Draft {
  tool: AgentTool;
  warnings: string[];
  /** The stored id being edited (0 = insert). */
  originalId: number;
  /** The form edits a tool that is not the registry's: Save hands it here
   *  and shows the refusal it answers, null once it is taken over. */
  save?: (next: AgentTool) => Promise<string | null>;
}

export class AgentsSection {
  readonly element: HTMLDivElement;
  private readonly store: AgentToolsStore;
  private readonly settings: SettingsStore;
  private readonly modalContainer: HTMLElement;
  private readonly list: HTMLDivElement;
  private readonly error: HTMLDivElement;
  private readonly typeSelect: HTMLSelectElement;
  private readonly pasteInput: HTMLInputElement;
  private readonly quietInput: HTMLInputElement;
  private readonly maxWaitInput: HTMLInputElement;
  private readonly staleInput: HTMLInputElement;
  private readonly reapInput: HTMLInputElement;
  private readonly mcpNote: HTMLDivElement;
  private readonly mcpInput: HTMLInputElement;
  private listSig = "\u0000never";
  private unsubscribe: (() => void) | null = null;
  private unsubscribeSettings: (() => void) | null = null;
  private modal: HTMLDivElement | null = null;
  private modalPicker: Segmented<"host" | "docker_exec" | "contained"> | null = null;
  private readonly accounts: RunAsApi;
  private readonly engine: ContainedEngineApi;
  private readonly models: ModelServersApi;
  private readonly windows: boolean;
  /** The last check per "account\0program", for the list rows. */
  private readonly runAsChecks = new Map<string, AccountReportDto | string>();

  constructor(opts: AgentsSectionOptions) {
    this.store = opts.store;
    this.settings = opts.settings;
    this.modalContainer = opts.modalContainer ?? document.body;
    this.accounts = opts.accounts ?? tauriRunAs;
    this.engine = opts.engine ?? tauriEngine;
    this.models = opts.models ?? tauriModels;
    this.windows = opts.windows ?? detectHostOs() === "windows";

    this.element = document.createElement("div");
    this.element.className = "chappa-agents-section";
    // The registry: one card holding the list, the add line and the paste box.
    const registry = settingsSection(
      "AGENTS",
      {
        line: "The agent programs you and the spawn_agent MCP tool can start.",
        details:
          "Name is display only; program and args are what runs, each argument passed exactly as written.\n\n" +
          "Each row says whether its CLI is told at launch to refuse the app's folders and other projects: a guard " +
          "rail for an agent whose permissions are limited, not a boundary. An agent with a shell running as you " +
          "can still reach them.",
      },
    );
    const registryBody = settingsBlock();
    registry.card.appendChild(registryBody);
    this.element.appendChild(registry.element);

    this.list = document.createElement("div");
    this.list.className = "chappa-agent-list";
    asTable(this.list, "agents");
    // The list's width, not the window's, decides how its rows are laid out.
    const listHost = document.createElement("div");
    listHost.className = "chappa-table-host";
    listHost.appendChild(this.list);
    registryBody.appendChild(listHost);

    this.error = document.createElement("div");
    this.error.className = "chappa-agent-error";
    this.error.style.cssText = ERROR_CSS;
    this.error.style.display = "none";
    registryBody.appendChild(this.error);

    // Add from template.
    const addRow = document.createElement("div");
    addRow.style.cssText = ROW_CSS;
    this.typeSelect = document.createElement("select");
    this.typeSelect.style.cssText = SELECT_CSS;
    this.typeSelect.dataset.field = "newAgentType";
    for (const t of AGENT_TOOL_TYPES) {
      const opt = document.createElement("option");
      opt.value = t;
      opt.textContent = t;
      this.typeSelect.appendChild(opt);
    }
    const addBtn = document.createElement("button");
    addBtn.type = "button";
    addBtn.textContent = "Add agent…";
    addBtn.style.cssText = SMALL_BTN_CSS;
    addBtn.dataset.action = "addAgent";
    addBtn.addEventListener("click", () => {
      this.openModal({
        tool: templateFor(this.typeSelect.value as AgentToolType),
        warnings: [],
        originalId: 0,
      });
    });
    addRow.append(this.typeSelect, addBtn);
    registryBody.appendChild(addRow);

    // Add from a command-style string.
    const pasteRow = document.createElement("div");
    pasteRow.style.cssText = ROW_CSS;
    this.pasteInput = document.createElement("input");
    this.pasteInput.type = "text";
    this.pasteInput.placeholder = "docker exec -u dev -it -w /workspace/app dev-worker opencode -m …";
    this.pasteInput.spellcheck = false;
    this.pasteInput.style.cssText = `${INPUT_CSS}flex:1 1 auto;`;
    this.pasteInput.dataset.field = "agentCommand";
    const pasteBtn = document.createElement("button");
    pasteBtn.type = "button";
    pasteBtn.textContent = "Add from command…";
    pasteBtn.style.cssText = SMALL_BTN_CSS;
    pasteBtn.dataset.action = "addFromCommand";
    pasteBtn.addEventListener("click", () => void this.addFromCommand());
    this.pasteInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        void this.addFromCommand();
      }
    });
    pasteRow.append(this.pasteInput, pasteBtn);
    registryBody.appendChild(
      helpNote("Add from a command", {
        line: "Paste the command you start the agent with; the form opens filled in.",
        details: "Detected: docker exec with -u, -w, -it and -e, the container, the program, and -m for the model.",
      }),
    );
    registryBody.appendChild(pasteRow);
    // Where the MCP server is: the full path to register an agent CLI with,
    // or the news that there is none to point at.
    this.mcpNote = hint("");
    this.mcpNote.className = "chappa-agent-mcp";
    this.mcpNote.style.display = "none";
    registryBody.appendChild(this.mcpNote);

    // The agent knobs: the ready gate, bridge staleness, the orphan reaper.
    const knobs = settingsSection("Agent behavior");
    this.element.appendChild(knobs.element);
    this.quietInput = this.numberSetting(
      knobs.card,
      "Prompt ready quiet (ms)",
      "agentReadyQuietMs",
      AGENT_READY_QUIET_MIN,
      AGENT_READY_QUIET_MAX,
      {
        line: "A waiting prompt is typed once the agent has been silent this long.",
        details: "Counted after the agent's first output. It works for any program: nothing guesses at its prompt.",
      },
    );
    this.maxWaitInput = this.numberSetting(
      knobs.card,
      "Prompt ready max wait (ms)",
      "agentReadyMaxWaitMs",
      AGENT_READY_MAX_WAIT_MIN,
      AGENT_READY_MAX_WAIT_MAX,
      {
        line: "After this long the prompt is typed even if the agent never goes quiet.",
        details:
          "Counted from the agent's first output, for programs that repaint all the time. The delivery receipt " +
          "then gives the reason ready-by-timeout.",
      },
    );
    this.staleInput = this.numberSetting(
      knobs.card,
      "Bridge stale after (s)",
      "agentStaleAfterS",
      AGENT_STALE_AFTER_MIN,
      AGENT_STALE_AFTER_MAX,
      {
        line: "A Docker agent silent this long is tested, and marked stale if it does not react.",
        details: "The test is a change of its terminal size: a program that is still connected redraws.",
      },
    );
    this.mcpInput = this.boolSetting(knobs.card, "Give agents the app's MCP server", "agentMcp", MCP_SWITCH_HELP);
    // The orphan reaper (startup + probe sweeps). A boolean, not a
    // number — commit on toggle, adopt what Rust returns.
    this.reapInput = this.boolSetting(
      knobs.card,
      "Reap orphaned docker agents",
      "agentReapOrphans",
      {
        line: "Stops agent processes left behind in containers that no row in the app owns.",
        details:
          "They are left by a hard restart of the app, or by docker failing during a close. Checked when the app " +
          "starts and with the stale test above. Only processes the app started, marked with " +
          "CHAPPA_AI_SPAWN_UUID, are ever stopped.",
      },
    );

    this.element.appendChild(
      this.jobsSetting(opts.jobs ?? tauriJobs, opts.mounts ?? tauriMounts, opts.registries ?? tauriRegistries),
    );

    this.sync(this.store.get());
    this.syncSettings(this.settings.get());
  }

  /** "Stack jobs agents may ask for": container jobs only, or host jobs
   *  each approved with the key. What counts is what the app reports back
   *  (a wider setting without the person's grant reads as the default). */
  private jobsSetting(api: AgentJobsApi, mounts: JobMountsApi, registries: JobRegistriesApi): HTMLElement {
    const section = settingsSection("Stack jobs");
    const select = document.createElement("select");
    select.style.cssText = SELECT_CSS;
    select.dataset.field = "agentJobs";
    for (const [value, label] of [
      ["container-only", "Container jobs only"],
      ["host-with-approval", "Host jobs, each with your key"],
    ] as const) {
      const opt = document.createElement("option");
      opt.value = value;
      opt.textContent = label;
      select.appendChild(opt);
    }
    select.disabled = true;
    const note = rowNote();
    note.classList.add("chappa-agent-jobs-note");
    let shown: AgentJobsPolicy = "container-only";
    const apply = (dto: AgentJobsPolicyDto | undefined): void => {
      if (!dto) return;
      shown = dto.effective;
      select.value = dto.effective;
      select.disabled = false;
      note.textContent =
        dto.policy !== dto.effective ? "The stored setting is not approved with your key, so container jobs only." : "";
    };
    select.addEventListener("change", () => {
      const want = select.value as AgentJobsPolicy;
      select.disabled = true;
      api
        .set(want)
        .then(apply)
        .catch((err: unknown) => {
          select.value = shown;
          select.disabled = false;
          note.textContent = String(err);
        });
    });
    api.get().then(apply, () => {
      note.textContent = "The setting could not be read.";
    });
    const row = settingsRow("Agents may ask for", select, JOBS_HELP);
    row.appendChild(note);
    section.card.appendChild(row);
    section.card.appendChild(this.mountsSetting(mounts));
    section.card.appendChild(this.registriesSetting(registries));
    return section.element;
  }

  /** "Registries jobs may reach": the person's list, saved with the key;
   *  empty means the public registries. What is shown is what the app
   *  reports back. */
  private registriesSetting(api: JobRegistriesApi): HTMLElement {
    const area = document.createElement("textarea");
    area.dataset.field = "jobRegistries";
    area.rows = 3;
    area.spellcheck = false;
    area.style.cssText = `${INPUT_CSS}width:100%;box-sizing:border-box;resize:vertical;`;
    area.disabled = true;
    const save = document.createElement("button");
    save.type = "button";
    save.textContent = "Use these registries";
    save.style.cssText = SMALL_BTN_CSS;
    save.dataset.action = "saveJobRegistries";
    save.disabled = true;
    const note = rowNote();
    note.classList.add("chappa-job-registries-note");
    let shown: string[] = [];
    const apply = (dto: JobRegistriesDto | undefined): void => {
      if (!dto) return;
      shown = dto.hosts;
      area.value = dto.hosts.join("\n");
      area.placeholder = dto.defaults.join("\n");
      area.disabled = false;
      save.disabled = false;
      note.textContent = dto.approved
        ? dto.hosts.length === 0
          ? `Jobs reach the public registries: ${dto.defaults.join(", ")}.`
          : ""
        : "The stored list is not approved with your key, so jobs reach the public registries only.";
    };
    save.addEventListener("click", () => {
      const want = area.value
        .split("\n")
        .map((l) => l.trim())
        .filter((l) => l !== "");
      save.disabled = true;
      api
        .set(want)
        .then(apply)
        .catch((err: unknown) => {
          area.value = shown.join("\n");
          save.disabled = false;
          note.textContent = String(err);
        });
    });
    api.get().then(apply, () => {
      note.textContent = "The list could not be read.";
    });
    const box = document.createElement("div");
    box.style.cssText = LIST_CONTROL_CSS;
    box.append(area, save);
    const row = settingsRow("Registries jobs may reach", box, REGISTRIES_HELP);
    row.appendChild(note);
    return row;
  }

  /** "Folders jobs may read": the person's list, saved with the key. What
   *  is shown is what the app reports back. */
  private mountsSetting(api: JobMountsApi): HTMLElement {
    const area = document.createElement("textarea");
    area.dataset.field = "jobMounts";
    area.rows = 3;
    area.spellcheck = false;
    area.style.cssText = `${INPUT_CSS}width:100%;box-sizing:border-box;resize:vertical;`;
    area.disabled = true;
    const save = document.createElement("button");
    save.type = "button";
    save.textContent = "Use these folders";
    save.style.cssText = SMALL_BTN_CSS;
    save.dataset.action = "saveJobMounts";
    save.disabled = true;
    const note = rowNote();
    note.classList.add("chappa-job-mounts-note");
    let shown: string[] = [];
    const apply = (dto: JobMountsDto | undefined): void => {
      if (!dto) return;
      shown = dto.folders;
      area.value = dto.folders.join("\n");
      area.disabled = false;
      save.disabled = false;
      note.textContent = dto.approved ? "" : "The stored list is not approved with your key, so jobs may read no host folder.";
    };
    save.addEventListener("click", () => {
      const want = area.value
        .split("\n")
        .map((l) => l.trim())
        .filter((l) => l !== "");
      save.disabled = true;
      api
        .set(want)
        .then(apply)
        .catch((err: unknown) => {
          area.value = shown.join("\n");
          save.disabled = false;
          note.textContent = String(err);
        });
    });
    api.get().then(apply, () => {
      note.textContent = "The list could not be read.";
    });
    const box = document.createElement("div");
    box.style.cssText = LIST_CONTROL_CSS;
    box.append(area, save);
    const row = settingsRow("Folders jobs may read", box, MOUNTS_HELP);
    row.appendChild(note);
    return row;
  }

  /** Called by the pane on open: re-load the registry and subscribe. */
  activate(): void {
    void this.store.load();
    this.unsubscribe?.();
    this.unsubscribe = this.store.subscribe((tools) => this.sync(tools));
    this.unsubscribeSettings?.();
    this.unsubscribeSettings = this.settings.subscribe((s) => this.syncSettings(s));
  }

  deactivate(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
    this.unsubscribeSettings?.();
    this.unsubscribeSettings = null;
    this.closeModal();
  }

  dispose(): void {
    this.deactivate();
    this.element.remove();
  }

  private syncMcpNote(): void {
    const text = mcpServerNote(this.store.mcpServer());
    this.mcpNote.textContent = text ?? "";
    this.mcpNote.style.display = text === null ? "none" : "";
  }

  /** The open edit modal, for tests. */
  get modalElement(): HTMLDivElement | null {
    return this.modal;
  }

  // --- list ------------------------------------------------------------------

  sync(tools: AgentTool[]): void {
    this.syncMcpNote();
    // EVERY field signs, not just the rendered ones: the row is only rebuilt
    // on a signature change, and an edit of program/args/env/max_busy that
    // left the old (rendered-fields-only) signature alone kept a row whose
    // handlers still held the OLD tool. JSON per tool, "\u001e" (record
    // separator, the escape sequence — never a literal control byte in
    // source) between tools: no field can run into its neighbour.
    const sig = tools
      .map((t) => JSON.stringify([t, this.store.protection(t.id) ?? null]))
      .join("\u001e");
    if (sig === this.listSig) return;
    this.listSig = sig;
    this.list.textContent = "";
    if (tools.length === 0) {
      const empty = document.createElement("div");
      empty.className = "chappa-agent-empty";
      empty.style.cssText = HINT_CSS;
      empty.textContent = "No agent tools yet.";
      this.list.appendChild(empty);
      return;
    }
    for (const tool of tools) this.list.appendChild(this.buildRow(tool));
  }

  private buildRow(tool: AgentTool): HTMLDivElement {
    const toggle = document.createElement("input");
    toggle.type = "checkbox";
    toggle.checked = tool.enabled;
    toggle.title = "Offer this tool in the New agent menu";
    toggle.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    toggle.dataset.field = "enabled";
    // Handlers resolve the tool BY ID at click time, never from the closure:
    // the store is the truth and a row can outlive an edit (see `sync`).
    toggle.addEventListener("change", () => {
      const current = this.store.byId(tool.id);
      if (!current) return;
      current.enabled = toggle.checked;
      void this.commit(current);
    });

    const name = document.createElement("span");
    name.className = "chappa-agent-name";
    name.style.cssText = NAME_CSS;
    name.textContent = tool.name || tool.program;
    name.title = name.textContent;

    const type = document.createElement("span");
    type.className = "chappa-agent-type";
    type.style.cssText = TAG_CSS;
    type.textContent = tool.tool_type;
    type.title = tool.tool_type;

    const model = document.createElement("span");
    model.className = "chappa-agent-model";
    model.style.cssText = TAG_CSS;
    model.textContent = tool.model ?? "";
    model.title = model.textContent;
    model.style.display = tool.model ? "" : "none";

    const runtime = document.createElement("span");
    runtime.className = "chappa-agent-runtime";
    runtime.style.cssText = MUTED_CSS;
    runtime.textContent = runtimeSummary(tool.runtime);
    runtime.title = runtime.textContent;

    // A small "json" tag for machine-mode tools (tty is the
    // default and says nothing).
    const transport = document.createElement("span");
    transport.className = "chappa-agent-transport";
    transport.style.cssText = TAG_CSS;
    transport.textContent = tool.transport === "json" ? "json" : "";
    transport.title = "structured transport: machine-mode JSON events, transcript view";
    transport.style.display = tool.transport === "json" ? "" : "none";

    const edit = document.createElement("button");
    edit.type = "button";
    edit.textContent = "Edit";
    edit.style.cssText = SMALL_BTN_CSS;
    edit.dataset.action = "editAgent";
    edit.addEventListener("click", () => {
      const current = this.store.byId(tool.id);
      if (!current) return;
      this.openModal({ tool: current, warnings: [], originalId: tool.id });
    });

    // The new-tool dialog, filled in from this tool: nothing is stored until
    // it is saved. Model servers stay behind: each saved tool's list is
    // approved with the person's key on its own.
    const duplicate = document.createElement("button");
    duplicate.type = "button";
    duplicate.textContent = "Duplicate";
    duplicate.style.cssText = SMALL_BTN_CSS;
    duplicate.dataset.action = "duplicateAgent";
    duplicate.addEventListener("click", () => {
      const current = this.store.byId(tool.id);
      if (!current) return;
      this.openModal({ tool: { ...current, id: 0, name: `${current.name} copy` }, warnings: [], originalId: 0 });
    });

    const del = document.createElement("button");
    del.type = "button";
    del.textContent = "Delete";
    del.style.cssText = SMALL_BTN_CSS;
    del.dataset.action = "deleteAgent";
    del.addEventListener("click", () => void this.remove(tool.id));

    // Whether the CLI is told to refuse the app's folders and other
    // projects at launch; the full wording (what it does not cover) is the
    // tooltip.
    const protection = this.store.protection(tool.id);
    const guard = document.createElement("span");
    guard.className = "chappa-agent-protection";
    // How far the launch protection reaches is an agent-boundary line:
    // fixed palette, whatever the theme.
    guard.style.cssText = SECURE_PROTECTION_CSS;
    guard.dataset.protection = protection?.kind ?? "";
    guard.textContent = protection?.label ?? "";
    guard.title = protection?.detail ?? "";
    guard.style.display = protection ? "" : "none";

    // A tool that runs as another account: whether that account passes the
    // separate-user check (only then is it a boundary).
    const account = tool.run_as ?? null;
    const checked = document.createElement("span");
    checked.className = "chappa-agent-runas-check";
    // The verdict is an agent-boundary status line: fixed palette.
    checked.style.cssText = secureAccountCheckCss(null);
    checked.style.display = account ? "" : "none";
    if (account) {
      const key = `${account}\u0000${tool.program}`;
      const show = (r: AccountReportDto | string): void => {
        const passed = typeof r !== "string" && r.passed;
        checked.dataset.passed = String(passed);
        checked.style.cssText = secureAccountCheckCss(passed);
        checked.textContent = typeof r === "string" ? `check failed: ${r}` : passed ? r.summary : "not a separate user";
        checked.title = typeof r === "string" ? r : r.summary;
      };
      const known = this.runAsChecks.get(key);
      if (known !== undefined) show(known);
      else {
        checked.textContent = "checking…";
        this.accounts.check(account, tool.program).then(
          (r) => {
            this.runAsChecks.set(key, r);
            show(r);
          },
          (err) => show(String(err instanceof Error ? err.message : err)),
        );
      }
    }

    const el = tableRow(
      tableCell("toggle", toggle),
      tableCell("name", name),
      tableCell("type", type),
      tableCell("model", model),
      tableCell("runtime", runtime),
      tableCell("tags", transport, checked),
      tableCell("protection", guard),
      tableCell("actions", edit, duplicate, del),
    );
    el.classList.add("chappa-agent-row");
    el.dataset.agentTool = String(tool.id);
    return el;
  }

  private showError(message: string | null): void {
    this.error.textContent = message ?? "";
    this.error.style.display = message ? "" : "none";
  }

  private async commit(tool: AgentTool): Promise<boolean> {
    try {
      await this.store.upsert(tool);
      // The account, its program or its groups may differ now: check again.
      this.runAsChecks.clear();
      this.showError(null);
      return true;
    } catch (err) {
      this.showError(String(err instanceof Error ? err.message : err));
      return false;
    }
  }

  /** Delete, or show Rust's refusal (it names the live processes). */
  private async remove(id: number): Promise<void> {
    try {
      await this.store.delete(id);
      this.showError(null);
    } catch (err) {
      this.showError(String(err instanceof Error ? err.message : err));
    }
  }

  private async addFromCommand(): Promise<void> {
    const line = this.pasteInput.value.trim();
    if (line === "") return;
    try {
      const parsed = await this.store.parse(line);
      this.pasteInput.value = "";
      this.showError(null);
      this.openModal({ tool: parsed.tool, warnings: parsed.warnings, originalId: 0 });
    } catch (err) {
      this.showError(String(err instanceof Error ? err.message : err));
    }
  }

  // --- agent settings ---------------------------------------------------------

  private numberSetting(
    card: HTMLElement,
    label: string,
    setting: "agentReadyQuietMs" | "agentReadyMaxWaitMs" | "agentStaleAfterS",
    min: number,
    max: number,
    help: HelpText,
  ): HTMLInputElement {
    const input = document.createElement("input");
    input.type = "number";
    input.min = String(min);
    input.max = String(max);
    input.style.cssText = `${INPUT_CSS}width:90px;`;
    input.dataset.setting = setting;
    // Commit on change (blur/Enter), never per keystroke: every write is a
    // full-struct set_settings.
    input.addEventListener("change", () => {
      const n = Number(input.value);
      if (!Number.isFinite(n)) {
        input.value = String(this.settings.get()[setting]);
        return;
      }
      void this.settings.update({ [setting]: n } as Partial<Settings>);
    });
    card.appendChild(settingsRow(label, input, help));
    return input;
  }

  private boolSetting(card: HTMLElement, label: string, setting: keyof Settings, help: HelpText): HTMLInputElement {
    const input = document.createElement("input");
    input.type = "checkbox";
    input.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    input.dataset.setting = setting;
    input.addEventListener("change", () => {
      void this.settings.update({ [setting]: input.checked } as Partial<Settings>);
    });
    card.appendChild(settingsRow(label, input, help));
    return input;
  }

  private syncSettings(s: Settings): void {
    if (document.activeElement !== this.quietInput) this.quietInput.value = String(s.agentReadyQuietMs);
    if (document.activeElement !== this.maxWaitInput) this.maxWaitInput.value = String(s.agentReadyMaxWaitMs);
    if (document.activeElement !== this.staleInput) this.staleInput.value = String(s.agentStaleAfterS);
    this.reapInput.checked = s.agentReapOrphans;
    this.mcpInput.checked = s.agentMcp;
  }

  // --- the edit modal --------------------------------------------------------

  private closeModal(): void {
    this.modalPicker?.dispose();
    this.modalPicker = null;
    this.modal?.remove();
    this.modal = null;
    document.removeEventListener("keydown", this.escape, true);
  }

  private readonly escape = (e: KeyboardEvent): void => {
    if (e.key !== "Escape") return;
    e.preventDefault();
    e.stopPropagation();
    this.closeModal();
  };

  /** The form on a tool an agent proposed. Save hands the edited tool to
   *  `save`; nothing reaches the registry from here. */
  editProposed(tool: AgentTool, save: (next: AgentTool) => Promise<string | null>): void {
    this.openModal({ tool, warnings: [], originalId: tool.id, save });
  }

  private openModal(draft: Draft): void {
    this.closeModal();
    const tool = draft.tool;
    const wrap = document.createElement("div");
    wrap.className = "chappa-agent-modal";
    wrap.style.cssText = BACKDROP_CSS;
    wrap.setAttribute("role", "dialog");
    const heading = draft.save ? "Edit proposed agent tool" : draft.originalId ? "Edit agent tool" : "New agent tool";
    wrap.setAttribute("aria-label", heading);
    const box = document.createElement("div");
    box.style.cssText = BOX_CSS;
    wrap.appendChild(box);
    const header = document.createElement("div");
    header.className = "chappa-agent-modal-header";
    header.style.cssText = FORM_HEADER_CSS;
    mountPageHeader(header, {
      title: heading,
      backTo: draft.save ? "the proposal" : "the agent list",
      onBack: () => this.closeModal(),
    });
    box.appendChild(header);

    if (draft.warnings.length > 0) {
      const warn = document.createElement("div");
      warn.className = "chappa-agent-modal-warning";
      warn.style.cssText = ERROR_CSS;
      warn.textContent = draft.warnings.join("\n");
      box.appendChild(warn);
    }

    const field = (label: string, control: HTMLElement, help?: HelpText | FieldHelp): HTMLDivElement => {
      const row = formRow(label, control, help);
      box.appendChild(row);
      return row;
    };
    const textInput = (name: string, value: string, placeholder = ""): HTMLInputElement => {
      const input = document.createElement("input");
      input.type = "text";
      input.value = value;
      input.placeholder = placeholder;
      input.spellcheck = false;
      input.style.cssText = `${INPUT_CSS}flex:1 1 auto;`;
      input.dataset.field = name;
      return input;
    };

    const nameInput = textInput("name", tool.name, "display name");
    field("Name", nameInput, { line: "How the app shows this tool. It has no effect on what runs." });

    const typeSelect = document.createElement("select");
    typeSelect.style.cssText = SELECT_CSS;
    typeSelect.dataset.field = "tool_type";
    for (const t of AGENT_TOOL_TYPES) {
      const opt = document.createElement("option");
      opt.value = t;
      opt.textContent = t;
      typeSelect.appendChild(opt);
    }
    typeSelect.value = tool.tool_type;
    field("Type", typeSelect);

    const programInput = textInput("program", tool.program, "the agent CLI, e.g. claude");
    field("Program", programInput, { line: "The CLI to start: a name on PATH, or a full path." });

    // argv: one entry per LINE — each line reaches the child as exactly one
    // argument, spaces included (the never-re-split rule made visible).
    const argsInput = new ArgList({ field: "args", label: "Args", value: tool.args, example: "--verbose" });
    field("Args", argsInput.element, {
      line: "Arguments the program always gets, in this order.",
      details: ARG_LIST_DETAILS,
    });

    const modelInput = textInput("model", tool.model ?? "");
    field("Model", modelInput, { line: "Attribution only: to choose the model, put it in the arguments." });

    // The tool's own standing instructions: plain text of any length, kept
    // with the tool. The help line says whether this CLI gets them at all.
    const instructionsInput = document.createElement("textarea");
    instructionsInput.value = tool.instructions ?? "";
    instructionsInput.rows = 6;
    instructionsInput.spellcheck = false;
    instructionsInput.placeholder = "e.g. You review changes. Report problems; do not edit files.";
    instructionsInput.style.cssText = `${INPUT_CSS}flex:1 1 auto;resize:vertical;`;
    instructionsInput.dataset.field = "instructions";
    const instructionsHelp = new FieldHelp("Instructions", "", "chappa-agent-instructions-hint");
    field("Instructions", instructionsInput, instructionsHelp);

    // The app's MCP server: on unless switched off here, with what this
    // CLI really gets in the help line.
    const mcpToggle = document.createElement("input");
    mcpToggle.type = "checkbox";
    mcpToggle.checked = !(tool.mcp_off ?? false);
    mcpToggle.dataset.field = "mcp";
    mcpToggle.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    const mcpHelp = new FieldHelp("App's MCP server", "", "chappa-agent-mcp-hint");
    field("App's MCP server", mcpToggle, mcpHelp);

    box.appendChild(formSection("Where it runs"));
    // Runtime picker + the docker-only fields it reveals.
    let runtimeKind: "host" | "docker_exec" | "contained" = tool.runtime.kind;
    const docker = tool.runtime.kind === "docker_exec" ? tool.runtime : null;
    const containerInput = textInput("container", docker?.container ?? "", "container name");
    const userInput = textInput("user", docker?.user ?? "", "-u (optional)");
    const workdirInput = textInput("workdir", docker?.workdir ?? "", "-w (optional)");
    const ttyToggle = document.createElement("input");
    ttyToggle.type = "checkbox";
    ttyToggle.checked = docker ? docker.tty !== false : true;
    ttyToggle.dataset.field = "tty";
    ttyToggle.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    const busyContainerInput = document.createElement("input");
    busyContainerInput.type = "number";
    busyContainerInput.min = "0";
    busyContainerInput.value = docker?.max_busy_in_container != null ? String(docker.max_busy_in_container) : "";
    busyContainerInput.placeholder = "unlimited";
    busyContainerInput.style.cssText = `${INPUT_CSS}width:90px;`;
    busyContainerInput.dataset.field = "max_busy_in_container";
    const dockerRows: HTMLDivElement[] = [];
    const contained = tool.runtime.kind === "contained" ? tool.runtime : null;
    const imageInput = textInput("image", contained?.image ?? "", "image with the agent CLI");
    const egressInput = document.createElement("textarea");
    egressInput.value = (contained?.egress ?? []).join("\n");
    egressInput.rows = 3;
    egressInput.spellcheck = false;
    egressInput.placeholder = "one host per line (api.example.com, *.registry.example)";
    egressInput.style.cssText = `${INPUT_CSS}flex:1 1 auto;resize:vertical;`;
    egressInput.dataset.field = "egress";
    const stackHostInput = textInput("stack_host", contained?.stack_host ?? "", "stack hostname (optional)");
    const tlsRootInput = textInput("tls_root", contained?.tls_root ?? "", "the stack's root certificate file (optional)");
    // Read-only only takes away (the agent can no longer change its
    // worktree), so it is saved with the tool like any field, no key.
    const readOnlyToggle = document.createElement("input");
    readOnlyToggle.type = "checkbox";
    readOnlyToggle.checked = contained?.worktree === "read-only";
    readOnlyToggle.dataset.field = "worktree_read_only";
    readOnlyToggle.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    const runtimeHelp = new FieldHelp("Runtime", HOST_HELP, "chappa-agent-runtime-hint");
    const runtimeText = {
      host: HOST_HELP,
      docker_exec: DOCKER_HELP,
      contained: this.windows ? CONTAINED_HELP_WINDOWS : CONTAINED_HELP,
    };
    // Podman's state, read when the contained rows first show (it runs
    // podman), with a Start button for a stopped machine.
    const engineLine = document.createElement("div");
    engineLine.className = "chappa-agent-contained-state";
    engineLine.style.cssText = "display:flex;align-items:center;gap:8px;flex-wrap:wrap;white-space:normal;";
    const engineText = document.createElement("span");
    engineText.style.cssText = "color:var(--ui-text-muted);font-size:var(--ui-size-small);";
    engineText.textContent = "Checking podman…";
    const engineStart = document.createElement("button");
    engineStart.type = "button";
    engineStart.className = "chappa-agent-contained-start";
    engineStart.textContent = "Start";
    engineStart.style.cssText = SMALL_BTN_CSS;
    engineStart.style.display = "none";
    engineLine.append(engineText, engineStart);
    const showEngine = (s: ContainedEngineStateDto): void => {
      engineLine.dataset.state = s.state;
      engineText.textContent = s.say;
      engineStart.style.display = s.can_start ? "" : "none";
      engineStart.textContent = s.machine ? `Start ${s.machine}` : "Start";
      engineStart.disabled = false;
    };
    const engineFailed = (e: unknown): void => {
      engineLine.dataset.state = "error";
      engineText.textContent = `Podman's state could not be read: ${e instanceof Error ? e.message : String(e)}`;
      engineStart.style.display = "none";
    };
    let engineAsked = false;
    const askEngine = (): void => {
      if (engineAsked) return;
      engineAsked = true;
      this.engine.state().then(showEngine).catch(engineFailed);
    };
    engineStart.addEventListener("click", () => {
      engineStart.disabled = true;
      engineText.textContent = "Starting the podman machine…";
      this.engine.start().then(showEngine).catch(engineFailed);
    });
    // The model servers on the person's network: approved per saved tool
    // with the key, apart from the tool's own Save.
    const modelsBox = document.createElement("div");
    modelsBox.style.cssText = STACK_CSS;
    const modelsInput = document.createElement("textarea");
    modelsInput.rows = 2;
    modelsInput.spellcheck = false;
    modelsInput.placeholder = "models = 192.168.1.20:4000";
    modelsInput.style.cssText = `${INPUT_CSS}resize:vertical;`;
    modelsInput.dataset.field = "modelServers";
    modelsInput.disabled = true;
    const modelsSave = document.createElement("button");
    modelsSave.type = "button";
    modelsSave.textContent = "Allow with your key";
    modelsSave.style.cssText = `${SMALL_BTN_CSS}align-self:flex-start;`;
    modelsSave.dataset.action = "saveModelServers";
    modelsSave.disabled = true;
    const modelsNote = document.createElement("div");
    modelsNote.className = "chappa-agent-models-note";
    modelsNote.style.cssText = "color:var(--ui-text-muted);font-size:var(--ui-size-small);white-space:normal;";
    modelsBox.append(modelsInput, modelsSave, modelsNote);
    let modelsShown: ModelEndpointsDto = { endpoints: [], approved: true };
    const showModels = (dto: ModelEndpointsDto): void => {
      modelsShown = dto;
      modelsInput.value = dto.endpoints.map((e) => `${e.name} = ${e.host}:${e.port}`).join("\n");
      modelsInput.disabled = false;
      modelsSave.disabled = false;
      modelsNote.textContent = !dto.approved
        ? "The stored list is not approved with your key, so this tool's agents reach no model server."
        : dto.endpoints.length === 0
          ? ""
          : `Inside the container: ${dto.endpoints.map((e) => `${e.name}.chappa:${e.port}`).join(", ")}.`;
    };
    let modelsAsked = false;
    const askModels = (): void => {
      if (modelsAsked) return;
      modelsAsked = true;
      if (draft.save || !draft.originalId) {
        modelsNote.textContent = "Save the tool first; model servers are approved for a saved tool.";
        return;
      }
      this.models.get(draft.originalId).then(showModels, () => {
        modelsNote.textContent = "The list could not be read.";
      });
    };
    modelsSave.addEventListener("click", () => {
      const parsed = parseModelServers(modelsInput.value);
      if ("error" in parsed) {
        modelsNote.textContent = parsed.error;
        return;
      }
      modelsSave.disabled = true;
      this.models
        .set(draft.originalId, parsed.servers)
        .then(showModels)
        .catch((err: unknown) => {
          showModels(modelsShown);
          modelsNote.textContent = err instanceof Error ? err.message : String(err);
        });
    });
    const containedRows: HTMLDivElement[] = [];
    const showRuntimeRows = (kind: typeof runtimeKind): void => {
      runtimeHelp.set(runtimeText[kind]);
      for (const row of dockerRows) row.style.display = kind === "docker_exec" ? "" : "none";
      for (const row of containedRows) row.style.display = kind === "contained" ? "" : "none";
      if (kind === "contained") {
        askEngine();
        askModels();
      }
    };
    this.modalPicker = new Segmented<"host" | "docker_exec" | "contained">({
      label: "Runtime",
      options: [
        { value: "host", label: "Host" },
        { value: "docker_exec", label: "Docker" },
        { value: "contained", label: "Contained" },
      ],
      value: runtimeKind,
      onChange: (kind) => {
        runtimeKind = kind;
        showRuntimeRows(kind);
        syncMcp();
      },
    });
    this.modalPicker.element.dataset.field = "runtime";
    field("Runtime", this.modalPicker.element, runtimeHelp);
    dockerRows.push(
      field("Container", containerInput),
      field("User", userInput),
      field("Workdir", workdirInput),
      field("TTY (-it)", ttyToggle),
      field("Max busy in container", busyContainerInput, {
        line: "A new agent is refused while this many are busy in the container. Empty = no limit.",
      }),
    );
    containedRows.push(
      field("Image", imageInput),
      field("Egress hosts", egressInput, { line: "The outside hosts its agents may reach, one per line." }),
      field("Model servers", modelsBox, new FieldHelp("Model servers", MODEL_SERVERS_HELP, "chappa-agent-models-hint")),
      field("Stack host", stackHostInput),
      field("Stack TLS root", tlsRootInput),
      field("Read-only worktree (reviewers)", readOnlyToggle, READ_ONLY_WORKTREE_HELP),
      field("Podman", engineLine),
    );
    showRuntimeRows(runtimeKind);

    // Transport picker. `json` is OFFERED only for types with a
    // machine mode (claude, opencode); switching the type to anything else
    // snaps it back to tty (Rust refuses json without a machine mode).
    let transport: AgentTool["transport"] = tool.transport ?? "tty";
    const transportPicker = new Segmented<AgentTool["transport"]>({
      label: "Transport",
      options: [
        { value: "tty", label: "TTY" },
        { value: "json", label: "JSON" },
      ],
      value: transport,
      onChange: (value) => {
        transport = value;
      },
    });
    transportPicker.element.dataset.field = "transport";
    const transportHelp = new FieldHelp("Transport", "", "chappa-agent-transport-hint");
    const syncTransport = (): void => {
      const offered = this.store.hasMachineMode(typeSelect.value as AgentToolType);
      if (!offered && transport !== "tty") {
        transport = "tty";
        transportPicker.setValue("tty");
      }
      // `hidden`, not the inline display: emptying that on the way back
      // would drop the picker's own row layout and stack its options.
      transportPicker.element.hidden = !offered;
      transportHelp.set(
        offered
          ? {
              line: "TTY is a terminal; JSON shows a transcript of the agent's work instead.",
              details: "JSON runs the program's machine mode over pipes: the app reads typed events and draws the transcript view.",
            }
          : `tty only: ${typeSelect.value} has no machine mode.`,
      );
    };
    typeSelect.addEventListener("change", syncTransport);
    syncTransport();
    field("Transport", transportPicker.element, transportHelp);

    // The Resume group: how the session id is learned, and the argv that
    // continues one. Both are per tool so a CLI the templates do not know
    // (or a wrapper script) can still be resumed.
    box.appendChild(
      formSection("Resume", {
        line: "Restarts an agent with everything it said and did.",
        details:
          "Resume means the provider continues its own conversation; nothing is replayed. Only the session id is " +
          "stored, never a transcript.",
      }),
    );
    const capture: SessionCapture = tool.session_capture ?? { kind: "none" };
    let captureKind: SessionCaptureKind = capture.kind;
    const captureSelect = document.createElement("select");
    captureSelect.style.cssText = SELECT_CSS;
    captureSelect.dataset.field = "session_capture";
    for (const k of SESSION_CAPTURE_KINDS) {
      const opt = document.createElement("option");
      opt.value = k;
      opt.textContent = k;
      captureSelect.appendChild(opt);
    }
    captureSelect.value = captureKind;
    const captureHelp = new FieldHelp("Session capture", CAPTURE_HELP[captureKind], "chappa-agent-capture-hint");
    field("Session capture", captureSelect, captureHelp);
    const patternInput = textInput(
      "session_pattern",
      capture.kind === "regex" ? capture.pattern : "",
      String.raw`one capture group, e.g. Session ID: (\S+)`,
    );
    const patternRow = field("Pattern", patternInput, { line: "A regular expression with one group around the session id." });
    const syncCapture = (): void => {
      // `json` needs a machine mode (Rust refuses it otherwise): the option
      // is hidden for other types and a selected json snaps to none.
      const offered = this.store.hasMachineMode(typeSelect.value as AgentToolType);
      const jsonOption = captureSelect.querySelector<HTMLOptionElement>('option[value="json"]');
      if (jsonOption) jsonOption.hidden = !offered;
      if (!offered && captureKind === "json") {
        captureKind = "none";
        captureSelect.value = "none";
      }
      patternRow.style.display = captureKind === "regex" ? "" : "none";
      captureHelp.set(CAPTURE_HELP[captureKind]);
    };
    captureSelect.addEventListener("change", () => {
      captureKind = captureSelect.value as SessionCaptureKind;
      syncCapture();
    });
    typeSelect.addEventListener("change", syncCapture);
    syncCapture();

    // The resume argv: one word per row (the args rule), `{session_id}`
    // substituted at resume time.
    const resumeInput = new ArgList({
      field: "resume_argv",
      label: "Resume argv",
      value: tool.resume_argv ?? [],
      example: `--resume=${SESSION_ID_SLOT}`,
      clean: dropBlank,
    });
    field(
      "Resume argv",
      resumeInput.element,
      new FieldHelp(
        "Resume argv",
        {
          line: "Arguments that continue a session. Empty = no resume offered.",
          details:
            `${SESSION_ID_SLOT} is substituted with the saved id. These words go before the tool's own args (after ` +
            "the machine-mode flags for a JSON tool). A CLI whose JSON mode starts once per turn continues through " +
            "its adapter instead.",
        },
        "chappa-agent-resume-hint",
      ),
    );

    box.appendChild(formSection("How it starts"));
    // The first-prompt argv: one word per row, `{prompt}` substituted at
    // spawn time. Empty = the prompt is typed once the TUI is ready.
    const promptInput = new ArgList({
      field: "prompt_argv",
      label: "First prompt argv",
      value: tool.prompt_argv ?? [],
      example: PROMPT_SLOT,
      clean: dropBlank,
    });
    field(
      "First prompt argv",
      promptInput.element,
      new FieldHelp(
        "First prompt argv",
        {
          line: "Puts the first prompt on the command line. Empty = it is typed in when ready.",
          details:
            `${PROMPT_SLOT} is substituted with the first prompt and these words go last on the ` +
            "command line, so nothing is typed into the terminal: a prompt on the command line cannot answer a " +
            "startup question (folder trust, a new MCP server) by accident.\n\n" +
            "Empty: the prompt is typed once the program is ready, and held back while such a question is on screen.",
        },
        "chappa-agent-prompt-hint",
      ),
    );

    // What an agent may add to this tool's command line when IT spawns the
    // tool (the person's own launches are not limited): one allowed word
    // per row, or every word when the box is ticked.
    const allowedInput = new ArgList({
      field: "agent_args_allowed",
      label: "Arguments from agents",
      value: tool.agent_args_allowed ?? [],
      example: "--verbose",
      clean: dropBlank,
    });
    const anyArgsToggle = document.createElement("input");
    anyArgsToggle.type = "checkbox";
    anyArgsToggle.checked = tool.agent_args_any ?? false;
    anyArgsToggle.dataset.field = "agent_args_any";
    anyArgsToggle.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    const anyArgsLabel = document.createElement("label");
    anyArgsLabel.style.cssText = "display:flex;gap:6px;align-items:center;";
    anyArgsLabel.append(anyArgsToggle, document.createTextNode("Agents may pass any arguments"));
    const syncAllowed = (): void => {
      allowedInput.setDisabled(anyArgsToggle.checked);
    };
    anyArgsToggle.addEventListener("change", syncAllowed);
    syncAllowed();
    const argsWrap = document.createElement("div");
    argsWrap.style.cssText = STACK_CSS;
    argsWrap.append(allowedInput.element, anyArgsLabel);
    field(
      "Arguments from agents",
      argsWrap,
      new FieldHelp("Arguments from agents", AGENT_ARGS_HELP, "chappa-agent-args-hint"),
    );

    // Run as: the local account the CLI starts as (empty = you), checked
    // on demand here and by the app at every launch.
    const runAsInput = textInput("run_as", tool.run_as ?? "", "empty = you");
    runAsInput.style.flex = "0 1 220px";
    const runAsCheck = document.createElement("button");
    runAsCheck.type = "button";
    runAsCheck.textContent = "Check";
    runAsCheck.style.cssText = SMALL_BTN_CSS;
    runAsCheck.dataset.action = "checkRunAs";
    const runAsLine = document.createElement("div");
    runAsLine.style.cssText = "display:flex;gap:6px;align-items:center;flex-wrap:wrap;";
    runAsLine.append(runAsInput, runAsCheck);
    const runAsReport = document.createElement("div");
    runAsReport.className = "chappa-agent-runas-report";
    runAsReport.style.cssText = HINT_CSS;
    const showRunAs = (report: AccountReportDto | null, error?: string): void => {
      runAsReport.replaceChildren();
      if (error) {
        runAsReport.textContent = error;
        return;
      }
      if (!report) return;
      const head = document.createElement("div");
      head.className = "chappa-agent-runas-summary";
      head.dataset.passed = String(report.passed);
      head.style.cssText = secureAccountSummaryCss(report.passed);
      head.textContent = report.passed ? report.summary : `not a separate user: ${report.summary}`;
      runAsReport.append(head);
      if (report.sudoers_rule) {
        const rule = document.createElement("code");
        rule.className = "chappa-agent-sudoers";
        rule.style.cssText = "display:block;user-select:text;white-space:pre-wrap;overflow-wrap:anywhere;color:var(--ui-text);padding-top:4px;";
        rule.textContent = report.sudoers_rule;
        runAsReport.append(rule);
      }
    };
    const runCheck = async (): Promise<void> => {
      const account = runAsInput.value.trim();
      if (!account) {
        showRunAs(null);
        return;
      }
      try {
        const program = programInput.value.trim();
        const report = await this.accounts.check(account, program);
        this.runAsChecks.set(`${account}\u0000${program}`, report);
        showRunAs(report);
      } catch (err) {
        showRunAs(null, String(err instanceof Error ? err.message : err));
      }
    };
    runAsCheck.addEventListener("click", () => void runCheck());
    if (this.windows) {
      const withAccount = (f: (account: string) => Promise<void>) => async (): Promise<void> => {
        const account = runAsInput.value.trim();
        if (!account) return;
        try {
          await f(account);
          await runCheck();
        } catch (err) {
          const why = String(err instanceof Error ? err.message : err);
          if (why !== "cancelled") showRunAs(null, why);
        }
      };
      const store = document.createElement("button");
      store.type = "button";
      store.textContent = "Store password…";
      store.title = "Opens the Windows credential prompt; the password is kept in Credential Manager";
      store.style.cssText = SMALL_BTN_CSS;
      store.dataset.action = "storeRunAsPassword";
      store.addEventListener("click", () => void withAccount((a) => this.accounts.storePassword(a))());
      const forget = document.createElement("button");
      forget.type = "button";
      forget.textContent = "Forget password";
      forget.style.cssText = SMALL_BTN_CSS;
      forget.dataset.action = "forgetRunAsPassword";
      forget.addEventListener("click", () => void withAccount((a) => this.accounts.forgetPassword(a))());
      runAsLine.append(store, forget);
    }
    const runAsWrap = document.createElement("div");
    runAsWrap.style.cssText = STACK_CSS;
    runAsWrap.append(runAsLine, runAsReport);
    field(
      "Run as",
      runAsWrap,
      new FieldHelp("Run as", this.windows ? RUN_AS_HELP_WINDOWS : RUN_AS_HELP_UNIX, "chappa-agent-runas-hint"),
    );

    // Env rows: key/value pairs, each deletable — the claude template's
    // CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1 is one of these, visibly.
    const envWrap = document.createElement("div");
    envWrap.className = "chappa-agent-env";
    envWrap.style.cssText = STACK_CSS;
    const envRows: Array<{ el: HTMLDivElement; key: HTMLInputElement; value: HTMLInputElement }> = [];
    const addEnvRow = (k: string, v: string): void => {
      const row = document.createElement("div");
      row.className = "chappa-agent-env-row";
      row.style.cssText = "display:flex;gap:6px;align-items:center;";
      const key = textInput("envKey", k, "KEY");
      key.style.flex = "0 1 220px";
      const value = textInput("envValue", v, "value");
      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = "×";
      remove.title = "Remove this env row";
      remove.style.cssText = SMALL_BTN_CSS;
      remove.dataset.action = "removeEnv";
      remove.addEventListener("click", () => {
        row.remove();
        const i = envRows.findIndex((r) => r.el === row);
        if (i >= 0) envRows.splice(i, 1);
      });
      row.append(key, value, remove);
      envWrap.appendChild(row);
      envRows.push({ el: row, key, value });
    };
    for (const [k, v] of Object.entries(tool.env)) addEnvRow(k, v);
    const addEnv = document.createElement("button");
    addEnv.type = "button";
    addEnv.textContent = "+ env";
    addEnv.style.cssText = `${SMALL_BTN_CSS}align-self:flex-start;`;
    addEnv.dataset.action = "addEnv";
    addEnv.addEventListener("click", () => addEnvRow("", ""));
    envWrap.appendChild(addEnv);
    field("Env", envWrap, { line: "Environment variables the program starts with." });

    const busyInput = document.createElement("input");
    busyInput.type = "number";
    busyInput.min = "0";
    busyInput.value = tool.max_busy != null ? String(tool.max_busy) : "";
    busyInput.placeholder = "unlimited";
    busyInput.style.cssText = `${INPUT_CSS}width:90px;`;
    busyInput.dataset.field = "max_busy";
    field("Max busy (this tool)", busyInput, { line: "A new agent is refused while this many are busy. Empty = no limit." });

    const enabledToggle = document.createElement("input");
    enabledToggle.type = "checkbox";
    enabledToggle.checked = tool.enabled;
    enabledToggle.dataset.field = "enabled";
    enabledToggle.style.cssText = "flex:none;accent-color:var(--ui-accent);";
    const syncInstructions = (): void => {
      const { passed, say } = instructionsRoute(
        typeSelect.value as AgentToolType,
        argsInput.value(),
        runAsInput.value.trim() !== "",
      );
      instructionsInput.dataset.passed = String(passed);
      instructionsHelp.set({ line: say, details: INSTRUCTIONS_DETAILS });
    };
    const syncMcp = (): void => {
      const { kind, say } = mcpRoute(
        {
          tool_type: typeSelect.value as AgentToolType,
          args: argsInput.value(),
          run_as: runAsInput.value,
          mcp_off: !mcpToggle.checked,
          runtime: { kind: runtimeKind },
        },
        this.settings.get().agentMcp,
      );
      mcpToggle.dataset.route = kind;
      mcpHelp.set({ line: say, details: MCP_DETAILS });
    };
    // The type, the arguments and the account all decide it.
    // Removing an argument or choosing a runtime is a click.
    for (const event of ["input", "change", "click"]) {
      box.addEventListener(event, syncInstructions);
      box.addEventListener(event, syncMcp);
    }
    syncInstructions();
    syncMcp();

    field("Enabled", enabledToggle, { line: "Off: the tool leaves the New agent menu and cannot be started." });

    const error = document.createElement("div");
    error.className = "chappa-agent-modal-error";
    error.style.cssText = ERROR_CSS;
    error.style.display = "none";
    box.appendChild(error);

    const buttons = document.createElement("div");
    buttons.style.cssText = BUTTON_ROW_CSS;
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancel";
    cancel.style.cssText = SMALL_BTN_CSS;
    cancel.dataset.action = "cancelAgent";
    cancel.addEventListener("click", () => this.closeModal());
    const save = document.createElement("button");
    save.type = "button";
    save.textContent = "Save";
    save.style.cssText = OK_BTN_CSS;
    save.dataset.action = "saveAgent";
    save.addEventListener("click", () => {
      const program = programInput.value.trim();
      if (program === "") {
        error.textContent = "Program is required.";
        error.style.display = "";
        return;
      }
      const env: Record<string, string> = {};
      for (const r of envRows) {
        const k = r.key.value.trim();
        if (k !== "") env[k] = r.value.value;
      }
      const limit = (input: HTMLInputElement): number | null => {
        const n = Number(input.value);
        return input.value.trim() === "" || !Number.isFinite(n) || n <= 0 ? null : Math.floor(n);
      };
      let sessionCapture: SessionCapture;
      if (captureKind === "regex") {
        const pattern = patternInput.value.trim();
        if (pattern === "") {
          error.textContent = "Pattern is required for regex session capture.";
          error.style.display = "";
          return;
        }
        sessionCapture = { kind: "regex", pattern };
      } else {
        sessionCapture = { kind: captureKind };
      }
      let runtime: AgentTool["runtime"];
      if (runtimeKind === "docker_exec") {
        const container = containerInput.value.trim();
        if (container === "") {
          error.textContent = "Container is required for a Docker runtime.";
          error.style.display = "";
          return;
        }
        runtime = {
          kind: "docker_exec",
          container,
          user: userInput.value.trim() || null,
          workdir: workdirInput.value.trim() || null,
          tty: ttyToggle.checked,
          max_busy_in_container: limit(busyContainerInput),
        };
      } else if (runtimeKind === "contained") {
        const image = imageInput.value.trim();
        if (image === "") {
          error.textContent = "An image is required for a contained runtime.";
          error.style.display = "";
          return;
        }
        runtime = {
          kind: "contained",
          image,
          egress: egressInput.value
            .split("\n")
            .map((h) => h.trim())
            .filter((h) => h !== ""),
          stack_host: stackHostInput.value.trim() || null,
          tls_root: tlsRootInput.value.trim() || null,
          tty: true,
          worktree: readOnlyToggle.checked ? "read-only" : "writable",
        };
      } else {
        runtime = { kind: "host" };
      }
      const next: AgentTool = {
        id: draft.originalId,
        name: nameInput.value.trim() || program,
        tool_type: typeSelect.value as AgentToolType,
        program,
        args: argsInput.value(),
        model: modelInput.value.trim() || null,
        runtime,
        env,
        enabled: enabledToggle.checked,
        max_busy: limit(busyInput),
        transport: this.store.hasMachineMode(typeSelect.value as AgentToolType) ? transport : "tty",
        resume_argv: resumeInput.value(),
        prompt_argv: promptInput.value(),
        session_capture: sessionCapture,
        agent_args_allowed: allowedInput.value(),
        agent_args_any: anyArgsToggle.checked,
        run_as: runAsInput.value.trim() || null,
        instructions: instructionsInput.value,
        mcp_off: !mcpToggle.checked,
      };
      const saved = draft.save
        ? draft.save(next)
        : this.commit(next).then((ok) => (ok ? null : (this.error.textContent ?? "")));
      void saved.then((refusal) => {
        if (refusal === null) this.closeModal();
        else {
          error.textContent = refusal;
          error.style.display = "";
        }
      });
    });
    buttons.append(cancel, save);
    box.appendChild(buttons);

    wrap.addEventListener("mousedown", (e) => {
      if (e.target === wrap) this.closeModal();
    });
    document.addEventListener("keydown", this.escape, true);
    this.modalContainer.appendChild(wrap);
    this.modal = wrap;
    nameInput.focus();
  }
}

/** The MCP server note's text: the registration line with the full path
 *  (quoted, so a folder with spaces stays one argument), or why there is
 *  none. `undefined` (not known yet) shows nothing. */
export function mcpServerNote(path: string | null | undefined): string | null {
  if (path === undefined) return null;
  if (path === null) {
    return (
      "MCP server: chappa-ai-mcp was not found beside the app or on PATH, so agents cannot reach the app " +
      "through it, and Claude tools get no session hook. " +
      "Install it beside the app or on PATH and restart."
    );
  }
  return (
    `MCP server: ${path}. Agents started here get it by themselves. For a CLI you start elsewhere, register ` +
    `it by this full path, e.g. claude mcp add chappa-ai -- "${path}"`
  );
}

function hint(text: string): HTMLDivElement {
  const el = document.createElement("div");
  el.style.cssText = HINT_CSS;
  el.textContent = text;
  return el;
}

