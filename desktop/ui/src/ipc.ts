// Thin wrapper over Tauri IPC so tests can stub this module and no other
// file imports @tauri-apps/api directly. Also the single source of truth for
// the frontend→Rust DTO shapes: the src-tauri serde
// derives must decode exactly these JSON shapes. All commands are
// snake_case on the wire to match Rust command names; args are the plain
// objects shown.
import { invoke, Channel } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { Freshness } from "./sources/types";

export { Channel };
export type { UnlistenFn };

export function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return invoke<T>(cmd, args);
}

export function inTauri(): boolean {
  return "__TAURI_INTERNALS__" in window;
}

// --- DTOs (owns these until the serde derives land) ----------

/** Modifier bits — the wire value of term-core `Mods`: shift=1 alt=2 ctrl=4 super=8. */
export const MOD_SHIFT = 1;
export const MOD_ALT = 2;
export const MOD_CTRL = 4;
export const MOD_SUPER = 8;

/** A semantic key, mirroring term-core `keys::Key`. Internally tagged so the
 *  Rust side derives cleanly with `#[serde(tag = "kind", rename_all = "snake_case")]`. */
export type KeyDto =
  | { kind: "char"; ch: string }
  | { kind: "enter" }
  | { kind: "tab" }
  | { kind: "backspace" }
  | { kind: "escape" }
  | { kind: "up" }
  | { kind: "down" }
  | { kind: "left" }
  | { kind: "right" }
  | { kind: "home" }
  | { kind: "end" }
  | { kind: "page_up" }
  | { kind: "page_down" }
  | { kind: "insert" }
  | { kind: "delete" }
  | { kind: "f"; n: number };

export interface KeyEventDto {
  key: KeyDto;
  mods: number;
}

/** Mouse kinds mirroring term-core `keys::MouseKind`. */
export type MouseKindDto = "press" | "release" | "drag" | "move" | "wheel_up" | "wheel_down";

export interface MouseEventDto {
  kind: MouseKindDto;
  /** 0 left, 1 middle, 2 right; meaningful on press/drag. */
  button: number;
  /** 0-based viewport cell. */
  col: number;
  row: number;
  mods: number;
}

/** Spawn spec for create_terminal; mirrors term-core `pty::PtySpec`. When
 *  `command` is empty the Rust side resolves the platform default shell
 *  (pwsh/powershell on win32, $SHELL otherwise) — the webview can read
 *  neither $SHELL nor PATH. */
export interface PtySpecDto {
  command: string;
  args?: string[];
  cwd?: string;
  env?: Record<string, string>;
  cols?: number;
  rows?: number;
  /** A shell-profile NAME from `Settings.shellProfiles`. Only
   *  meaningful when `command` is empty: the Rust side resolves the profile's
   *  command line instead of the platform default shell. An unknown or
   *  disabled name falls back to the default shell (Rust decides). */
  profile?: string;
}

export type SelectionKindDto = "simple" | "block" | "lines" | "semantic";

/** Viewport point, row 0 = top of screen. */
export interface PointDto {
  row: number;
  col: number;
}

/** Which half of the cell under the pointer a selection point is on: a drag
 *  ending on the left half of a cell leaves it out going rightward and takes
 *  it in going leftward. */
export type SelectionSideDto = "left" | "right";

export type SelectionOpDto =
  | { op: "start"; point: PointDto; side: SelectionSideDto; kind: SelectionKindDto }
  | { op: "update"; point: PointDto; side: SelectionSideDto; kind: SelectionKindDto }
  /** Scroll by `delta` lines (positive = up into history, as `scroll`), then
   *  extend the selection to `point` in the scrolled view. One message, so
   *  the point is never read against a different scroll position. */
  | {
      op: "scroll_update";
      delta: number;
      point: PointDto;
      side: SelectionSideDto;
      kind: SelectionKindDto;
    }
  /** The whole buffer, scrollback included. */
  | { op: "all" }
  | { op: "clear" };

// --- command wrappers -------------------------------------------------------

export interface CreateTerminalOptions {
  spec: PtySpecDto;
  scrollback?: number;
  /** The project a shell is opened under. Its record then lives with that
   *  project (and comes back under it after a restart) instead of in the
   *  workspace bucket. */
  projectId?: number;
  /** Fired for every binary frame arriving on the channel. */
  onFrame: (buf: ArrayBuffer) => void;
}

export function createTerminal(opts: CreateTerminalOptions): Promise<number> {
  // Raw channel payloads usually arrive as ArrayBuffer, but some webview
  // serialization paths deliver number[] instead (both have been
  // observed) — normalize so decodeFrame always sees an ArrayBuffer.
  const frames = new Channel<ArrayBuffer | number[]>();
  frames.onmessage = (data) => {
    opts.onFrame(data instanceof ArrayBuffer ? data : Uint8Array.from(data).buffer);
  };
  return call<number>("create_terminal", {
    spec: opts.spec,
    scrollback: opts.scrollback,
    projectId: opts.projectId,
    frames,
  });
}

export function writeKey(id: number, ev: KeyEventDto): Promise<void> {
  return call("write_key", { id, ev });
}

export function paste(id: number, text: string): Promise<void> {
  return call("paste", { id, text });
}

export function mouse(id: number, ev: MouseEventDto): Promise<void> {
  return call("mouse", { id, ev });
}

export function resize(id: number, cols: number, rows: number): Promise<void> {
  return call("resize", { id, cols, rows });
}

export function scroll(id: number, delta: number): Promise<void> {
  return call("scroll", { id, delta });
}

export function setDisplayOffset(id: number, offset: number): Promise<void> {
  return call("set_display_offset", { id, offset });
}

export function ack(id: number, seq: number): Promise<void> {
  return call("ack", { id, seq });
}

/** Actor-side frame stats for the debug HUD. */
export interface DebugStatsDto {
  framesSent: number;
  bytesSent: number;
  damageRowsLast: number;
  coalescedTicks: number;
  outstanding: boolean;
}

export function debugStats(id: number): Promise<DebugStatsDto | null> {
  return call("debug_stats", { id });
}

export function requestFull(id: number): Promise<void> {
  return call("request_full", { id });
}

/** Adopt an EXISTING live terminal by handing IT this webview's
 *  frames channel (the reverse of createTerminal — the terminal was spawned
 *  by the backend, not by the frontend). Rust swaps the channel in as the
 *  terminal's sink, forces a FULL frame, and answers the rich row facts. */
export function attachTerminal(
  id: number,
  frames: Channel<ArrayBuffer | number[]>,
): Promise<TerminalInfoDto> {
  return call("attach_terminal", { id, frames });
}

export function selection(id: number, op: SelectionOpDto): Promise<void> {
  return call("selection", { id, op });
}

/**
 * Serialize the current selection onto the OS clipboard. Resolves to the
 * copied text, or null when nothing was copied.
 *
 * `skipWhitespaceOnly` (copy-on-select): a selection whose text is
 * blank after trimming must NOT replace the clipboard — an accidental
 * micro-drag would otherwise wipe it. Rust does the trimming and answers null.
 *
 * The key is camelCase: Tauri v2 binds camelCase args for a bare
 * `#[tauri::command]` (verified on host 2026-08-15 — copy-on-select works).
 */
export function copySelection(id: number, skipWhitespaceOnly?: boolean): Promise<string | null> {
  return call<string | null>("copy_selection", { id, skipWhitespaceOnly });
}

/** Put `text` on the OS clipboard. Used only to apply an OSC 52 store the
 *  clipboard gate allowed; works without a user gesture or window focus,
 *  which `navigator.clipboard` needs. Rust rejects text over the cap. */
export function writeClipboardText(text: string): Promise<void> {
  return call("write_clipboard_text", { text });
}

/** The clipboard's text, for "Start work from text…" only: called from that
 *  action (its button or hotkey), never on its own. Rust cuts long text. */
export function readClipboardText(): Promise<string> {
  return call("read_clipboard_text");
}

/** What `draft_reply` answers: the agent row whose events carry the draft. */
export interface DraftStartedDto {
  process_id: number;
  name: string;
}

/** Start a one-shot agent drafting a reply to `text`. Rust quotes the text
 *  as untrusted input and hands it to the CLI over standard input. */
export function draftReply(agentToolId: number, text: string): Promise<DraftStartedDto> {
  return call("draft_reply", { agentToolId, text });
}

/** Open the app's log folder in the system file manager. */
export function openLogFolder(): Promise<void> {
  return call("open_log_folder");
}

/** Which build this is: the app's version and the commit it was built from
 *  (a short hash, `-dirty` when the checkout had changes, or `unknown`). */
export interface BuildInfo {
  version: string;
  commit: string;
}

export function buildInfo(): Promise<BuildInfo> {
  return call<BuildInfo>("build_info");
}

/** The detail behind an internal error's reference, or null when the app
 *  no longer remembers it (it is still in the log file). */
export function errorDetail(reference: string): Promise<string | null> {
  return call<string | null>("error_detail", { reference });
}

export function search(id: number, regex: string | null): Promise<void> {
  return call("search", { id, regex });
}

/** Move the viewport to the next/previous regex match. Wraps
 *  around; no-op when no matches. `dir` is snake_case on the wire to match
 *  the Rust `SearchNavDirDto`. */
export function searchNav(id: number, dir: "next" | "prev"): Promise<void> {
  return call("search_nav", { id, dir });
}

/**
 * Close a terminal. For a docker-exec agent Rust kills and verifies
 * the CONTAINER-side process first and answers the verification
 * (`gone | still-present | container-down | unresolved`); anything else
 * answers null. The app toasts a non-`gone` answer.
 */
export function closeTerminal(id: number): Promise<string | null> {
  return call<string | null>("close_terminal", { id });
}

/** How `stop_terminal` answered: `stopping` = a clean stop is under way
 *  (the row reads "Stopping…" until its `term://closed`); `closed` = closed
 *  at once; `unknown` = no such terminal. */
export type StopTerminalAnswer = "stopping" | "closed" | "unknown";

/**
 * Stop a terminal the way its kind is stopped: a source job's pane gets a
 * clean stop (Ctrl+C, then the kill at the end of its grace period) and
 * closes once that is over; anything else closes now. `force` (Force stop)
 * cuts a stop under way short.
 */
export function stopTerminal(id: number, force = false): Promise<StopTerminalAnswer> {
  return call<StopTerminalAnswer>("stop_terminal", { id, force });
}

/** A `term://stopping` broadcast payload: a clean stop of this terminal's
 *  run began; its `term://closed` follows once it is over, or its
 *  `term://stopped` (same payload) when the pane stays. */
export interface TerminalStoppingEvent {
  term_id: number;
}

// --- agents --------------------------------------------------------

/** The tool-type set plus `custom`. */
export type AgentToolType =
  | "claude"
  | "opencode"
  | "codex"
  | "gemini"
  | "copilot"
  | "kimi"
  | "amp"
  | "custom";

/** Where the agent CLI runs — the Rust `Runtime` enum, internally tagged. */
export type AgentRuntimeDto =
  | { kind: "host" }
  | {
      kind: "docker_exec";
      container: string;
      user?: string | null;
      workdir?: string | null;
      /** `-it` (default true); false = `-i` only. */
      tty?: boolean;
      /** Shared across every tool naming this container. */
      max_busy_in_container?: number | null;
    }
  | {
      /** A new rootless podman container per spawn: only the worktree
       *  mounted, an internal network behind the app's gateway. */
      kind: "contained";
      image: string;
      /** Hosts the gateway's proxy reaches (model API, package registries). */
      egress?: string[];
      /** The stack's hostname, resolved to the gateway inside. */
      stack_host?: string | null;
      /** The stack's TLS root certificate (never its key). */
      tls_root?: string | null;
      tty?: boolean;
      /** How the agent's worktree is mounted (default `writable`);
       *  `read-only` for a reviewer that only reads the code. */
      worktree?: "writable" | "read-only";
    };

/**
 * One registered agent tool (`agent_tools.json`). snake_case on the wire —
 * the same row is the MCP `list_agent_tools` shape. `name`
 * is display only and NEVER parsed; the command line is DERIVED Rust-side.
 */
export interface AgentToolDto {
  /** 0 on an insert; stable and never reused once stored. */
  id: number;
  name: string;
  tool_type: AgentToolType;
  program: string;
  /** Verbatim argv, never re-split. */
  args: string[];
  model: string | null;
  runtime: AgentRuntimeDto;
  /** Merged into the spawn env (document order). */
  env: Record<string, string>;
  enabled: boolean;
  /** Per-tool concurrency; null = unlimited. */
  max_busy: number | null;
  /** `tty` (terminal panel, default) or `json` (the CLI's machine
   *  mode over pipes → typed events → the transcript view). Only types
   *  with a machine mode (claude, opencode) may be `json`. */
  transport: AgentTransport;
  /** The argv that continues a saved session; `{session_id}` is
   *  substituted (claude `["--resume={session_id}"]`, opencode
   *  `["-s", "{session_id}"]`). Goes before the tool's own args. Empty =
   *  no resume offered for this tool. */
  resume_argv: string[];
  /** The argv that passes the first prompt on the command line, with
   *  `{prompt}` where the text goes (claude / codex `["--", "{prompt}"]`; a
   *  prompt starting with `-` is refused unless the word before it is `--`).
   *  Appended last. Empty = the prompt is typed once the TUI is ready,
   *  held while a startup question is on screen. */
  prompt_argv: string[];
  /** How the id of the conversation a run is having is learned. */
  session_capture: SessionCaptureDto;
  /** Words an agent may put in `extra_args` when it spawns this tool
   *  (exact matches). Empty by default. */
  agent_args_allowed?: string[];
  /** Agents may pass any `extra_args` to this tool (off by default). */
  agent_args_any?: boolean;
  /** The local account the CLI runs as; absent / null = you. */
  run_as?: string | null;
  /** The tool's standing instructions (its role prompt), passed to the CLI
   *  at every launch the way it supports; absent / empty = none. */
  instructions?: string;
  /** The person switched the app's own MCP server off for this tool; absent
   *  = its agents get it, when the app's switch is on. */
  mcp_off?: boolean;
}

export type AgentTransport = "tty" | "json";

/** `session_capture` on a tool: `json` = the machine-mode adapter's typed
 *  id (json transport of claude / opencode; a tty spawn captures nothing
 *  automatically); `regex` = one capture group run over every printed line,
 *  the latest match wins; `announced` = only what the process says itself
 *  (`OSC 777;session;<id>` or the `set_session` MCP tool); `none` = no
 *  capture, no resume. The announce paths work whatever the kind. */
export type SessionCaptureDto =
  | { kind: "json" }
  | { kind: "regex"; pattern: string }
  | { kind: "announced" }
  | { kind: "none" };

export type SessionCaptureKind = SessionCaptureDto["kind"];

/** The paste box's answer: a prefilled tool plus what could not be classified. */
export interface ParsedAgentCommandDto {
  tool: AgentToolDto;
  docker_detected: boolean;
  warnings: string[];
}

export interface ContainerStateDto {
  status: "running" | "exited" | "missing" | "unknown";
  started_at: string | null;
  uptime_s: number | null;
  mem_bytes?: number;
  mem_limit_bytes?: number;
  /** The container's mounts as the probe last read them, for mapping the
   *  paths an agent prints back to the host. A mount with an empty `source`
   *  has no host side (a named volume, a tmpfs). Absent = never read. */
  mounts?: MountDto[];
}

/** One container mount: `destination` inside, `source` on the host. */
export interface MountDto {
  source: string;
  destination: string;
}

export type AgentBridge = "ok" | "container-down" | "stale";

/** The `agent` block on a process record. */
export interface AgentMetaDto {
  tool_id: number;
  tool_type: AgentToolType;
  model: string | null;
  runtime: AgentRuntimeDto;
  /** The project the agent was spawned into (attribution + close-project). */
  project_id: number | null;
  /** The registry id of the process that SPAWNED this agent — the
   *  rail nests this row under it; null for a root. */
  parent_process_id: number | null;
  spawned_at_ms: number;
  spawn_uuid: string;
  nspid: "pid-file" | "unresolved";
  container: ContainerStateDto | null;
  bridge: AgentBridge;
  transport: AgentTransport;
  /** The json transport's typed "waiting for input" fact. */
  awaiting_input: boolean;
  /** The local account the CLI runs as; null / absent = you. */
  run_as?: string | null;
}

/** One typed event from a json-transport agent (`agent://event`
 *  payload and the `get_agent_events` rows). */
export type AgentEventKind =
  | "turn_started"
  | "turn_ended"
  | "tool_call"
  | "text"
  | "usage"
  | "awaiting_input"
  | "compaction"
  | "error"
  | "raw";

export interface AgentEventDto {
  id: number;
  /** Per-agent, 1-based, monotonic — the `since` cursor. */
  seq: number;
  /** Unix ms. */
  ts: number;
  kind: AgentEventKind;
  payload: Record<string, unknown>;
}

/** The `agent://event` wire object (the event fields plus the routing keys). */
export interface AgentEventEvent extends AgentEventDto {
  event: string;
  term_id: number;
}

/** What `send_agent_input` answers — the NEXT `turn_started`. */
export interface TurnReceiptDto {
  delivered: boolean;
  reason?: string;
  waited_ms: number;
  /** The effective wait (default + cap applied). */
  wait_ms?: number;
  seq_before: number;
  turn_started_seq?: number;
}

export function sendAgentInput(id: number, text: string, waitMs?: number): Promise<TurnReceiptDto> {
  return call("send_agent_input", { id, text, waitMs });
}

export function getAgentEvents(id: number, since = 0): Promise<AgentEventDto[]> {
  return call("get_agent_events", { id, since });
}

export interface SpawnAgentRequestDto {
  agent_tool_id: number;
  project_id?: number;
  name?: string;
  /** Appended to the tool's args VERBATIM. */
  extra_args?: string[];
  prompt?: string;
  force?: boolean;
  cols?: number;
  rows?: number;
  /** Control/MCP-only (no UI toggle). Explicit parent for rail
   *  nesting; null/absent = nest under the spawning actor. */
  parent_process_id?: number | null;
  /** Control/MCP-only. Close the row automatically when the child
   *  exits (an orchestrator firing short-lived workers). Implies
   *  `ephemeral`. */
  close_on_exit?: boolean;
  /** Spawn WITHOUT a durable record: the row vanishes on close and
   *  keeps no run history. Default false — an agent normally outlives its
   *  terminal as a stopped row that can be started again. */
  ephemeral?: boolean;
  /** Start in this folder instead of the project root. Must resolve inside
   *  a cwd root (the project's directory or one of its git worktrees, or a
   *  trusted source's root); a workspace agent (no project) may name any
   *  existing folder outside the app's own. Rust refuses anything else, and
   *  the home folder or a root unless confirmed, with the reason. */
  working_dir?: string;
  /** Extra environment over the tool's env (names `[A-Z_][A-Z0-9_]*`). */
  env?: Record<string, string>;
}

export interface PromptReceiptDto {
  delivered: boolean;
  reason?: string;
  waited_ms?: number;
  had_output_within_ms?: boolean;
}

export interface SpawnAgentResponseDto {
  process_id: number;
  term_id: number;
  /** The agent's durable record; null for an ephemeral spawn. Always
   *  sent by Rust; optional only so older fixtures still type. */
  record_id?: string | null;
  name: string;
  agent_instructions: string;
  prompt_receipt?: PromptReceiptDto;
  container?: ContainerStateDto;
  agent: AgentMetaDto;
  forced?: string;
}

/** An `agent://bridge` payload: once per bridge transition. */
export interface AgentBridgeEvent {
  event: string;
  term_id: number;
  id: number;
  bridge: AgentBridge;
  container: ContainerStateDto;
}

/** An `agent://reap` payload — ONE notification-center entry per
 *  container a sweep reaped anything in. */
export interface AgentReapEvent {
  container: string;
  count: number;
}

/** `list_agent_tools`: the rows plus the tool types with a machine mode —
 *  the ONE source (Rust's `MACHINE_MODE_TYPES`) for what the Transport
 *  picker may offer `json` for. */
export interface AgentToolsListingDto {
  tools: AgentToolDto[];
  machine_mode_types: readonly AgentToolType[];
  /** The absolute path of the `chappa-ai-mcp` binary the app found beside
   *  itself or on PATH; `null` when none resolved. Absent outside Tauri. */
  mcp_server?: string | null;
  /** Per tool id: whether its CLI is told, at launch, to refuse the app's
   *  folders and other projects. Absent outside Tauri. */
  protection?: Record<string, ToolProtectionDto>;
}

/** One tool's launch protection, as Rust words it. */
export interface ToolProtectionDto {
  kind: "protected" | "bypass" | "auto" | "unsupported" | "container" | "separate_user";
  label: string;
  detail: string;
}

export function listAgentTools(): Promise<AgentToolsListingDto> {
  return call("list_agent_tools");
}

export function upsertAgentTool(tool: AgentToolDto): Promise<AgentToolDto> {
  return gatedCall("upsert_agent_tool", { tool });
}

/** One line of the separate-user check. */
export interface AccountCheckDto {
  id: string;
  ok: boolean;
  text: string;
}

/** Whether an account is a separate limited user an agent may run as. */
export interface AccountReportDto {
  account: string;
  passed: boolean;
  /** "separate user — checked", or what failed. */
  summary: string;
  checks: AccountCheckDto[];
  /** Linux / macOS: the sudoers line that lets you start the tool as it. */
  sudoers_rule?: string | null;
  /** Windows: whether its password is kept in Credential Manager. */
  password_stored?: boolean | null;
}

export function checkRunAsAccount(account: string, program: string): Promise<AccountReportDto> {
  return call("check_run_as_account", { account, program });
}

/** Windows: the system credential prompt for the account's password. */
export function storeRunAsPassword(account: string): Promise<void> {
  return call("store_run_as_password", { account });
}

export function forgetRunAsPassword(account: string): Promise<void> {
  return call("forget_run_as_password", { account });
}

/** Rejects with a message NAMING the live processes when one references the
 *  tool. */
export function deleteAgentTool(id: number): Promise<void> {
  return call("delete_agent_tool", { id });
}

export function parseAgentCommand(line: string): Promise<ParsedAgentCommandDto> {
  return call("parse_agent_command", { line });
}

/** Spawn an agent into this webview: `frames` is the per-terminal channel
 *  (the project-process precedent). */
/** `launchAnyway` is the person's note from the launch dialog's "Launch
 *  anyway": it lets this one launch past a secret scan that did not finish
 *  (Rust records it in the agent's journal; it is never an acknowledgement). */
/** `startInHome` is the person's "Start anyway" from the home-folder
 *  warning: it lets this one launch start in the home folder or at a root,
 *  which Rust otherwise refuses. */
export function spawnAgent(
  req: SpawnAgentRequestDto,
  frames: Channel<ArrayBuffer | number[]>,
  launchAnyway?: string | null,
  startInHome?: boolean,
): Promise<SpawnAgentResponseDto> {
  return call("spawn_agent", { req, frames, launchAnyway: launchAnyway ?? null, startInHome: startInHome ?? null });
}

/** The folder a workspace agent starts in when none is chosen (the app's
 *  scratch folder for agents), or null when the app has none. */
export function agentStartFolder(): Promise<string | null> {
  return call("agent_start_folder");
}

// --- durable records ------------------------------------------------

/** The record kinds: a project or workspace command, an agent, a shell, or
 *  the pane a source opened for one of its jobs (history only: a job is run
 *  again through the source's own action, never started from its record). */
export type RecordKind = "command" | "agent" | "terminal" | "job";

/** A job record's facts: the source and action that ran it and the
 *  source's own job id (`sourceJob(source_id, job_id)` reads the source's
 *  log entry for it). */
export interface JobFactsDto {
  source_id: string;
  source_label: string;
  action_id: string;
  action_label: string;
  view: string;
  key: string | null;
  job_id: string;
  argv: string[];
  cwd: string | null;
}

/** What a run's automatic tail holds: screen text lines, or the typed
 *  events of a json-transport agent. */
export type TailKind = "text" | "events";

/** How a run's session id was learned. `resume` = the run was STARTED as
 *  a resume of that id and the provider has not (yet) named the session
 *  itself. */
export type SessionSource = "json" | "regex" | "announced" | "mcp" | "resume";

/** The provider's own id for the conversation a run is (or was) having —
 *  what a resume continues. Only the id is stored, never a transcript:
 *  whether the conversation can be picked up again depends on the
 *  provider's own history. */
export interface SessionDto {
  /** The tool type that owns the id (`claude`, `opencode`, `custom`, …). */
  provider: string;
  session_id: string;
  captured_at_ms: number;
  source: SessionSource;
  /** When the run was started as a resume: the id it was asked to
   *  continue (kept after the provider names the session again). */
  resumed_from?: string;
}

/** The session a resume of a record would continue, and the run it is
 *  from: the newest one an agent of the record really had, which is not
 *  the last run's when that run failed before its agent was up. */
export interface SavedSessionDto {
  run_uuid: string;
  started_at_ms: number;
  ended_at_ms: number | null;
  session: SessionDto;
}

/** The last four characters of a session id — the row label. */
export function shortSessionId(id: string): string {
  return id.length <= 4 ? id : id.slice(-4);
}

/** One run's head: `last_run` minus the tail itself (the tail is fetched
 *  through `getRecordRuns`, never pushed with a row). `status` is the run's
 *  resting status: running while live; exited / failed once the exit was
 *  observed; stopped when the row was closed first. `summary` is the
 *  markdown the process posted about its run (absent until one was posted)
 *  and `summary_source` how it arrived; `session` is present once the run
 *  learned the provider's session id. */
export interface RunHeadDto {
  run_uuid: string;
  status: string;
  started_at_ms: number;
  ended_at_ms: number | null;
  exit_code: number | null;
  success: boolean | null;
  tail_kind: TailKind;
  tail_len: number;
  summary?: string | null;
  summary_source?: SummarySource | null;
  session?: SessionDto | null;
  /** The title the row's program last gave it (status symbols off). */
  title?: string | null;
  /** The run ended because the app quit or crashed, not because the
   *  program exited or someone stopped it. */
  interrupted?: boolean;
  /** The run failed at once because its program (or the file its launcher
   *  script names) did not exist. */
  program_missing?: boolean;
}

/** How a run summary arrived: the process printed `OSC 777;summary`, or
 *  someone called `set_summary` over the control surface. */
export type SummarySource = "osc" | "mcp";

/** One run WITH its tail (`getRecordRuns`): `tail` holds strings for
 *  `tail_kind: "text"` and AgentEventDto-shaped objects for `"events"`. */
export interface RunDto {
  run_uuid: string;
  status: string;
  started_at_ms: number;
  ended_at_ms?: number | null;
  exit_code?: number | null;
  success?: boolean | null;
  tail_kind: TailKind;
  tail?: unknown[];
  summary?: string | null;
  summary_source?: SummarySource | null;
  session?: SessionDto | null;
  program_missing?: boolean;
}

/** One stored record with its live binding (`listRecords`). `status` is
 *  the attached terminal's while one is live, else the last run's outcome
 *  (exited / failed) or stopped. `agent` / `terminal` carry the kind's
 *  durable facts; a command record's facts are its process row. */
export interface RecordDto {
  record_id: string;
  kind: RecordKind;
  name: string;
  project_id: number | null;
  status: string;
  term_id: number | null;
  last_run: RunHeadDto | null;
  /** Agents only: what a resume would continue. */
  resume_session?: SavedSessionDto | null;
  agent?: {
    tool_id: number;
    /** The RECORD id of the agent that spawned this one; the stopped-row
     *  forest nests by it. */
    parent_record_id: string | null;
    favorite: boolean;
    disable_auto_rename: boolean;
    notification_level: string | null;
    extra_args: string[];
    /** Kept for display; starting the record never replays it. */
    prompt: string | null;
  };
  terminal?: {
    shell_profile: string | null;
    cwd: string | null;
  };
  job?: JobFactsDto;
}

/** What `startRecord` answers: the new terminal and run (a project command
 *  started from the control surface may still be `pending`). */
export interface StartRecordDto {
  record_id: string;
  kind: RecordKind;
  term_id: number | null;
  run_uuid: string | null;
  pending: boolean;
}

export interface RemoveRecordDto {
  record_id: string;
  kind: RecordKind;
  removed: boolean;
  runs_deleted: number;
}

/** One session a tool knows for an agent's folder. */
export interface KnownSession {
  session_id: string;
  modified_ms: number;
  /** The conversation's first prompt, shortened; empty when unknown. */
  preview: string;
}

/** What the session list answers for one record. */
export interface AgentSessionsDto {
  /** False when the app cannot read this tool's sessions (another tool
   *  type, an agent in a container or under another account). */
  listable: boolean;
  /** Newest first. */
  sessions: KnownSession[];
  /** The id the record's last run saved, if any. */
  saved: string | null;
}

/** The sessions an agent record's tool keeps for the folder it works in,
 *  with the id its last run saved. */
export function agentSessions(recordId: string): Promise<AgentSessionsDto> {
  return call("agent_sessions", { recordId });
}

/** Every stored record (project ones first) with its live binding. */
export function listRecords(): Promise<RecordDto[]> {
  return call("list_records");
}

/** A record's run history, newest first, each run with its tail. */
export function getRecordRuns(recordId: string, limit?: number): Promise<RunDto[]> {
  return call("get_record_runs", { recordId, limit });
}

/** Start a stopped record into this webview: a fresh terminal on `frames`
 *  and a new run. An agent gets a NEW session (no prompt replay). The
 *  `term://created` broadcast that follows carries the record id, so the
 *  row that already shows the record binds the terminal in place. */
export function startRecord(
  recordId: string,
  frames: Channel<ArrayBuffer | number[]>,
): Promise<StartRecordDto> {
  return call("start_record", { recordId, frames });
}

/** Remove a record and its run history (its terminal is closed first). For
 *  a command record this deletes the command definition. */
export function removeRecord(recordId: string): Promise<RemoveRecordDto> {
  return call("remove_record", { recordId });
}

/** What `resumeRecord` answers: the new run continuing `session_id`, and
 *  what the acceptance rested on. `quiet` / `ready_by_timeout` / `silent` =
 *  the child was watched through the ready gate and is alive; `deferred` =
 *  a per-turn CLI (opencode json) that can only refuse on its first
 *  message — that send's error is where a refusal shows. */
export interface ResumeRecordDto {
  record_id: string;
  kind: RecordKind;
  term_id: number;
  run_uuid: string;
  session_id: string;
  check: "quiet" | "ready_by_timeout" | "silent" | "deferred";
}

/** Why `resumeRecord` rejected (the rejection value of its promise):
 *  `no_session` = nothing saved to resume — fall through to a plain
 *  `startRecord`; `resume_rejected` = the PROVIDER refused (the child exited
 *  before it was ready) and `provider_text` is what it printed — show
 *  "Resume failed: <provider_text>" and offer "Start new session", never a
 *  silent fresh start; `program_missing` = the agent's program did not
 *  exist, so nothing was asked of the provider (it may be updating: worth
 *  one more try in a moment); `resume_unavailable` = running already, not an
 *  agent, tool gone, or the tool has no resume command. */
export type ResumeFailureDto =
  | { kind: "no_session"; record_id: string; message: string }
  | {
      kind: "resume_rejected";
      record_id: string;
      run_uuid: string;
      term_id: number;
      exit_code: number | null;
      provider_text: string;
      message: string;
    }
  | { kind: "program_missing"; record_id: string; run_uuid?: string; term_id?: number; message: string }
  | { kind: "resume_unavailable"; record_id: string; message: string }
  | { kind: "not_found"; record_id: string; message: string }
  | { kind: "internal"; message: string };

/** Whether an `invoke` rejection is a typed resume failure (anything else
 *  is a plain error string). */
export function isResumeFailure(err: unknown): err is ResumeFailureDto {
  return typeof err === "object" && err !== null && typeof (err as { kind?: unknown }).kind === "string";
}

/** Resume an agent record into this webview: the PROVIDER continues the
 *  saved session (default the record's `resume_session`; `sessionId`
 *  picks an earlier run's id from `getRecordRuns`), so the agent comes back
 *  with its complete prior conversation — nothing is replayed. The
 *  `term://created` broadcast that follows carries the record id, and the
 *  new run's `last_run.session` says what it was resumed from. Rejects with
 *  a `ResumeFailureDto`. */
export function resumeRecord(
  recordId: string,
  frames: Channel<ArrayBuffer | number[]>,
  sessionId?: string,
): Promise<ResumeRecordDto> {
  return call("resume_record", { recordId, sessionId, frames });
}

/** An edit of an agent record's own row state. Every key is optional and
 *  an absent key is left alone; `notification_level: null` CLEARS the level
 *  (the row inherits its project's), a literal sets it. */
export interface AgentRecordPatchDto {
  name?: string;
  favorite?: boolean;
  disable_auto_rename?: boolean;
  notification_level?: string | null;
}

/** Edit an agent record (live or stopped). A rename also renames the
 *  attached terminal. Answers the record as `listRecords` shows it. */
export function updateAgentRecord(recordId: string, patch: AgentRecordPatchDto): Promise<RecordDto> {
  return call("update_agent_record", { recordId, patch });
}

// --- rail / multi-terminal ----------------------------------------

/** One live terminal's rail row (list_terminals snapshot). `status` uses
 *  the status vocabulary: starting | running | stopped | exited | failed. */
export interface TerminalInfoDto {
  id: number;
  name: string;
  status: string;
  exit_code: number | null;
  cols: number;
  rows: number;
  seq: number;
  /** Placement facts every spawn kind carries: where an adopted row
   *  belongs (project AGENTS / workspace agents / workspace TERMINALS). */
  kind?: "terminal" | "agent" | "process";
  project_id?: number | null;
  agent_tool_id?: number | null;
  /** An agent row's account, when it is not you. */
  run_as?: string | null;
  /** The spawning process's registry id — the rail nests this row
   *  under it; null for a root. */
  parent_process_id?: number | null;
  /** The durable record this row runs for, and its current run minus the
   *  tail. Both null for an ephemeral row (control spawn_terminal, an
   *  opted-out agent). */
  record_id?: string | null;
  last_run?: RunHeadDto | null;
  /** What the running program last reported about itself
   *  (`OSC 777;status`); null when it never did or the run ended. */
  program_status?: ProgramStatus | null;
  /** A clean stop of the run is under way (`term://stopping`). */
  stopping?: boolean;
}

export function listTerminals(): Promise<TerminalInfoDto[]> {
  return call("list_terminals");
}

/** A `term://created` broadcast payload: every successful spawn
 *  path (frontend spawn, MCP/control spawn_terminal, spawn_agent, project
 *  process start/respawn) announces a live terminal so a webview that did
 *  NOT initiate it can adopt it into a rail row. Deliberately NOT a
 *  `term://*` JsonEvent envelope — it is a plain spawn announcement, not a
 *  per-terminal event stream (there is no seq cursor for it). */
export interface TerminalCreatedEvent {
  term_id: number;
  name: string;
  kind: "terminal" | "agent" | "process";
  project_id: number | null;
  agent_tool_id: number | null;
  /** An agent row's account, when it is not you. */
  run_as?: string | null;
  /** The spawning process's registry id — the rail nests this row
   *  under it; null for a root. */
  parent_process_id: number | null;
  /** The record this spawn belongs to: a row already shown as a stopped
   *  record binds the new terminal to it instead of adding a second row.
   *  Null for an ephemeral spawn. Always sent by Rust; optional only so
   *  older fixtures still type. */
  record_id?: string | null;
  last_run?: RunHeadDto | null;
  /** Sent only when the row kind does not say it: a source job's pane is a
   *  `terminal` row whose record is a `job`. */
  record_kind?: RecordKind;
}

/** A `term://session` payload: a run learned (or changed) the provider
 *  session it is having — the json adapter, a regex match, an
 *  `OSC 777;session` announcement or `set_session`. `record_id` /
 *  `run_uuid` are null for an ephemeral row. The record card's session line
 *  updates off this without a round-trip. */
export interface TerminalSessionEvent {
  event: string;
  term_id: number;
  seq: number;
  record_id: string | null;
  run_uuid: string | null;
  session: SessionDto;
}

/** A `term://summary` payload: a run's summary was posted or replaced
 *  (`OSC 777;summary` from the process, or `set_summary`). Always the
 *  current run's (a finished run takes no more). `record_id` / `run_uuid`
 *  are null for an ephemeral row. The record card and the frozen strip
 *  update off this without a reload. */
export interface TerminalSummaryEvent {
  event: string;
  term_id: number;
  seq: number;
  record_id: string | null;
  run_uuid: string | null;
  summary: string;
  summary_source: SummarySource;
}

/** What a running program says it is doing (`OSC 777;status;<state>`):
 *  `blocked` = waiting on a person, `done` / `failed` = a unit of work
 *  ended while the process lives on. */
export type ProgramStatus = "working" | "blocked" | "done" | "failed" | "idle";

/** A `term://program_status` payload: the program reported a different
 *  status. The backend clears it when the run exits (no event; the dead
 *  status drops it here too). */
export interface TerminalProgramStatusEvent {
  event: string;
  term_id: number;
  seq: number;
  status: ProgramStatus;
}

/** A `term://closed` broadcast payload: `{term_id, reason}` where
 *  `reason` is `"closed"` (a manual/MCP close, project stop) or
 *  `"close_on_exit"` (the row reaped itself because its child exited with the
 *  spawn's flag). The frontend drops the entry on receipt, so a backend-side
 *  close (MCP `close_terminal`, `close_on_exit`) never leaves a stale row. */
export interface TerminalClosedEvent {
  term_id: number;
  reason: "closed" | "close_on_exit";
}

/** A `term://*` global event payload (registry::JsonEvent flattened): the
 *  event name + per-terminal seq are always present; the rest is the
 *  event-kind-specific data (status/exit_code/title…). */
export interface TerminalEventDto {
  event: string;
  term_id: number;
  seq: number;
  status?: string;
  exit_code?: number | null;
  title?: string;
  /** `term://notify` only: the OSC 9/777/99 message body (OSC 9 sends an
   *  empty `title` and the message as `body`). */
  body?: string;
  [key: string]: unknown;
}

/**
 * A `term://stats` payload: one terminal's process-tree cost, at
 * most once per 2s tick and only on a material change. `cpu_pct` is already
 * normalized 0–100 across all cores Rust-side, so a busy process reads
 * 100 rather than "300%"; `subproc_count` excludes the shell itself.
 *
 * Carries the same `event`/`term_id`/`seq` envelope every other `term://*`
 * event has — the backend could have written the key as `id`, but a second spelling
 * of "which terminal" across the event surface is exactly the kind of split
 * the frontend decodes wrong once and forever.
 */
export interface TerminalStatsEvent {
  event: string;
  term_id: number;
  seq: number;
  cpu_pct: number;
  mem_bytes: number;
  subproc_count: number;
}

/** Subscribe to an app-wide `term://*` event. Resolves to the unlisten fn. */
export function listenEvent<T = TerminalEventDto>(
  event: string,
  handler: (payload: T) => void,
): Promise<UnlistenFn> {
  return listen<T>(event, (e) => handler(e.payload));
}

// --- projects / chappa.yml ---------------------------------------

/** One stored project row (the switcher dropdown entries). */
export interface ProjectInfoDto {
  id: number;
  name: string;
  path: string;
  icon: string | null;
  /** The badge overrides — up to three letters and a palette colour key —
   *  or null/absent when the badge derives from the name. */
  initials?: string | null;
  color?: string | null;
  /** The project's secret-scan override (true / false), or null when it
   *  follows the app setting. */
  secretScan?: boolean | null;
  /** RAW project-default notification level: "all" | "important" |
   *  "none", or null meaning "never set" — which resolves to 'all'. Kept raw
   *  (a plain string) so an unknown value from a hand-edited store degrades
   *  through `notifications.resolveLevel` instead of failing to decode. */
  notificationLevel: string | null;
}

/** One process row of an open project. `status` uses the status vocabulary. */
/** What the command editor sends for a masked value it did not replace:
 *  Rust keeps the stored original, which never reaches the webview. */
export const UNCHANGED = "\u0001chappa:unchanged";

export interface ProjectProcessDto {
  name: string;
  /** Secrets masked (`postgresql://app:••••@db/x`); the real line stays in Rust. */
  command: string;
  /** The masked fields, `command` and `env.<KEY>`: the editor shows them
   *  read-only with a Replace field. Optional so older fixtures still type. */
  masked?: string[];
  status: string;
  autoStart: boolean;
  autoRestart: boolean;
  restartWhenChanged: string[];
  termId: number | null;
  exitCode: number | null;
  /** RAW per-process notification-level OVERRIDE; null = inherit the
   *  project default. See `ProjectInfoDto.notificationLevel` on why it's raw. */
  notificationLevel: string | null;
  /** The rest of the yml definition (pre-fills `Edit command…`).
   *  `workingDir` as written in the file, null = project root; `env` in file
   *  order. */
  workingDir: string | null;
  env: Record<string, string>;
  /** Chappa-side toggles (projects.json, never the yml). */
  favorite: boolean;
  disableAutoRename: boolean;
  /** The command's `notify:` as written in chappa.yml; null/absent = the
   *  app's setting (`commandActivityNotice`). */
  notify?: ActivityNotice | null;
  /** The command's durable record (assigned when the project opens) and
   *  the stored head of its run ledger. The head keeps the shared
   *  snake_case `RunHeadDto` shape inside this camelCase row. Always sent
   *  by Rust; optional only so older fixtures still type. */
  recordId?: string | null;
  lastRun?: RunHeadDto | null;
  /** A clean stop is under way (see `ProjectProcessStatusEvent.stopping`). */
  stopping?: boolean;
}

/** The `open_project` answer: header + process rows + trust-gate state. */
export interface OpenProjectResult {
  project: ProjectInfoDto;
  trustPending: boolean;
  /** What the trust prompt shows; null when nothing in the content would
   *  run without a click (the content is then trusted without a prompt). */
  trustPrompt: TrustPromptData | null;
  /** The content hash the trust prompt describes; pass it back to
   *  `confirmProjectTrust` so Run trusts exactly that content. */
  trustHash: string;
  /** Why the project's folder cannot be used (it is not there), or
   *  null/absent. While set, `processes` are the stored commands, read-only:
   *  Rust refuses to start or edit them with this reason. */
  folderUnavailable?: string | null;
  processes: ProjectProcessDto[];
}


/** A `project://process_status` event payload (the process-row lifecycle
 *  source; the registry's `term://status` stays the per-terminal source). */
export interface ProjectProcessStatusEvent {
  project_id: number;
  name: string;
  status: string;
  exit_code: number | null;
  term_id: number | null;
  /** A clean stop is under way: the row reads "Stopping…" until an event
   *  without it. Optional so older payloads still type. */
  stopping?: boolean;
}

/** A `project://start_requested` event payload: the control
 *  surface (agents via chappa-ai-mcp, or curl) asked for a chappa.yml process
 *  start. The spawn needs THIS webview's frames channel, so Rust routes the
 *  request here and the app runs the same start path a rail click takes. */
export interface ProjectStartRequestedEvent {
  project_id: number;
  name: string;
}

// --- settings -----------------------------------------------------

/** One named shell entry offered by the new-terminal flow. `command` is a
 *  full command line (e.g. `powershell.exe -NoLogo`); `enabled` false hides it
 *  from the menu without deleting it. */
export interface ShellProfileDto {
  name: string;
  command: string;
  enabled: boolean;
}

/**
 * The whole settings struct. camelCase on the wire (the Rust struct derives
 * `#[serde(rename_all = "camelCase")]`, like the project DTOs).
 * Units/ranges are the contract — Rust clamps, so the value a `set_settings`
 * RETURNS is the canonical one, never the optimistic patch.
 */
/** The automation limits (ranges mirror `project_model::automation_limits`). */
export interface AutomationLimitsDto {
  /** Automation agents running at once, 1..=16 (default 2). */
  maxAgents: number;
  /** Free memory in MB below which nothing new starts, 0..=262144; 0 = off
   *  (default 1024). */
  minFreeMemoryMb: number;
  /** How long one visit may run, in minutes (default 60). */
  visitMinutes: number;
  /** How long one automation run's steps may run in all, in minutes
   *  (default 240). */
  runMinutes: number;
  /** What one run may spend where its tools report cost, in US cents
   *  (default 500). */
  runSpendCents: number;
  /** What every run together may spend in a day, in US cents (default
   *  2000). */
  daySpendCents: number;
  /** The app's own outbound calls automation makes to one service in an
   *  hour (default 60). */
  requestsPerHour: number;
  /** Keep the machine from idle sleep while automation has work (default
   *  off). */
  keepAwake: boolean;
}

export interface SettingsDto {
  /** Selection-finished → clipboard. Default false. */
  copyOnSelect: boolean;
  /** Ctrl+V (no alt/shift/meta) pastes the clipboard through the
   *  existing paste path instead of sending 0x16 to the terminal (not
   *  applied on macOS, where Cmd+V pastes). Default
   *  TRUE — deliberately, so existing settings.json files gain the behavior
   *  on upgrade. Frontend-only consumer (term/input.ts reads it live). */
  ctrlVPastes: boolean;
  /** Ctrl+C is ALWAYS an app shortcut — with a selection it copies,
   *  without one it is a no-op — so 0x03 never reaches the pty (stop a
   *  process from its rail row, not with a reflexive ^C). Default TRUE for
   *  the same deliberate-upgrade reason. Not applied on macOS, where Cmd
   *  copies and Ctrl+C always reaches the terminal; this setting is about
   *  the Windows/Linux Ctrl reflex. Frontend-only consumer. */
  ctrlCCopyOnly: boolean;
  /** macOS only: Option+<key> sends Meta (ESC + the key), as Alt does on
   *  other systems, instead of the character Option types on the layout.
   *  Default false. Frontend-only consumer (term/input.ts reads it live). */
  optionAsMeta: boolean;
  /** A stack job's pane closes a few seconds after the job ended `done`,
   *  unless the person typed or scrolled in it or is looking at it; a job
   *  that did not succeed keeps its pane. Default true. Frontend-only. */
  closeSuccessfulJobPanes: boolean;
  /** How many rows the sidebar's ACTIVE list shows before it scrolls
   *  (2..=20, default 5). Frontend-only consumer. */
  activeRows: number;
  /** What hidden output of a command earns a notice when its chappa.yml
   *  entry names none. Default "prompts". Frontend-only consumer. */
  commandActivityNotice: ActivityNotice;
  /** Which parts the sidebar shows: the projects part and the Workspace
   *  part (default "both"), or one of them alone. Hiding a part stops and
   *  closes nothing. FRONTEND-ONLY consumer. */
  sidebarShows: SidebarShows;
  /** Which sidebar part sits on top while both show (default
   *  "projects-first"). FRONTEND-ONLY consumer. */
  sidebarOrder: SidebarOrder;
  /** The projects part lists only open projects with something running or
   *  needing attention, plus the selected one; the rest fold behind an
   *  "N idle projects" line. Default true. FRONTEND-ONLY consumer. */
  sidebarHideIdleProjects: boolean;
  /** Which window edge the icon bar sits on (default "left"); at the top
   *  or bottom its tabs run in a row. FRONTEND-ONLY consumer. */
  navBarPosition: NavBarPosition;
  /** Which side of the terminals the sidebar sits on (default "left").
   *  FRONTEND-ONLY consumer. */
  sidebarSide: SidebarSide;
  /** The sidebar's width in CSS px (200..=2000, default 260; the webview
   *  also keeps it to half the window). FRONTEND-ONLY consumer. */
  sidebarWidth: number;
  /** The sidebar's sections in the order they were dragged into, as
   *  section ids; empty = the built-in order. FRONTEND-ONLY consumer. */
  sidebarSectionOrder: string[];
  /** The automation limits and keep-awake. Plain settings: they bound how
   *  much time, memory and money approved automations use. */
  automation: AutomationLimitsDto;
  /** TUI wheel multiplier, 1..=6 (default 3). Applied Rust-side (term-core
   *  `keys.rs::alt_screen_wheel`); normal scrollback stays at system speed. */
  scrollWheelSpeed: number;
  /** Terminal font size in CSS px, 10..=18 (default 14). Real pixels, not a
   *  percentage. */
  fontSize: number;
  /** BARE bundled face name ("Geist Mono" | "JetBrains Mono") — the fallback
   *  STACK is built frontend-side (settings.ts `terminalFontStack`). */
  fontFamily: string;
  /** Cell-height multiplier, 1.0..=1.8 in 0.1 steps (default 1.2). Cell height
   *  in CSS px = fontSize × lineHeight. */
  lineHeight: number;
  /** How hard the GPU renderer sharpens glyph coverage (default "medium";
   *  "strong" is the sharpest step). */
  textContrast: TextContrast;
  /** The contrast ratio terminal text keeps against its background, 1..=21
   *  (1 = off, default 4.5). */
  minimumContrast: number;
  /** Plant a prompt mark on every unmodified Enter outside the alt screen.
   *  Default FALSE — deliberately opt-in, it guesses. */
  syntheticPromptMarks: boolean;
  shellProfiles: ShellProfileDto[];
  /** Which shell runs chappa.yml command lines: the builtin "cmd"/"sh", or a
   *  shell-profile name. */
  defaultExecProfile: string;
  /** Quiet window (ms, 250..=5000, default 750) after an agent's
   *  first output before a queued `prompt` is written. */
  agentReadyQuietMs: number;
  /** The ready gate's fallback (ms, 1000..=20000, default
   *  5000) — continuous output since the first byte for this long counts as
   *  ready (`prompt_receipt.reason = ready-by-timeout`). */
  agentReadyMaxWaitMs: number;
  /** Seconds of silence (30..=86400, default 900) before a docker-
   *  exec agent whose winsize poke also produces nothing is `stale`. */
  agentStaleAfterS: number;
  /** Byte-stream silence (ms, 1000..=3600000, default 120000) before
   *  an idle timer counts a process as idle. The "trust idle only past 120 s"
   *  rule, made server-side; per-timer `idle_ms` overrides it. */
  idleThresholdMs: number;
  /** The fire-time re-validation window (ms, 0..=600000, default
   *  5000). A byte in this window re-arms the timer instead of firing it. */
  timerConfirmMs: number;
  /** How long a firing waits on the ready gate (ms, 1000..=300000,
   *  default 30000) before recording `delivered: false`. */
  timerDeliveryTimeoutMs: number;
  /** Duplicate-body coalescing window (ms, 0..=600000, default
   *  5000); 0 disables coalescing. */
  timerDedupeMs: number;
  /** How long fired timers stay listable (hours, 1..=720, default
   *  24). */
  timerRetentionHours: number;
  /** Sweep docker containers for marker-bearing orphan processes no
   *  live row owns, at app start and on each bridge probe tick. Default
   *  TRUE. The explicit `reap_orphans` control route is NOT gated by this. */
  agentReapOrphans: boolean;
  /** Agents started from the app get its MCP server (each tool may opt
   *  out). Default TRUE. */
  agentMcp: boolean;
  /** The groups of MCP tools agents do not get, by id; the app refuses
   *  their calls. Empty by default. */
  mcpGroupsOff: string[];
  /** What an OSC 52 clipboard store from terminal output does: dropped
   *  ("off"), confirmed once per terminal ("ask", the default), or applied
   *  ("allow"). Frontend-only consumer (clipboard_gate.ts); any other value
   *  loads as "ask". */
  clipboardWrites: ClipboardWritesMode;
  /** What the app does with the project expanded when it last closed:
   *  nothing (the default), show it without starting anything, or open it
   *  as a click on its tile would. Frontend-only consumer; any other value
   *  loads as "nothing". */
  atLaunch: AtLaunchMode;
  /** How a ctrl+clicked file path opens: a command template with `{path}`,
   *  `{line}` and `{col}` placeholders (`code --goto {path}:{line}:{col}`),
   *  split into words before the path is substituted and run without a
   *  shell. Empty (the default) = the OS default handler. */
  editorCommand: string;
  /** Scan an agent's working tree for secrets before it launches: true,
   *  false, or null = automatic (on when gitleaks is installed). A project
   *  may override it (`ProjectInfoDto.secretScan`). */
  secretScanBeforeAgents: boolean | null;
  /** What a finding does: `warn` launches and notifies, `block-agents`
   *  (the default) refuses until fixed or acknowledged. */
  secretScanPolicy: SecretScanPolicy;
  /** Path of the gitleaks executable; empty = the one on PATH. */
  secretScanProgram: string;
  /** Path of a gitleaks config to scan with; empty = the app's own
   *  (gitleaks' rules plus rules for credentials written inline). A config
   *  inside a scanned folder is never used. */
  secretScanConfig: string;
  /** The app's colours: built-in Dark, Light, or whichever the OS is set
   *  to (switching live). FRONTEND-ONLY consumer. Default "dark". */
  theme: ThemeChoice;
  /** Row heights, paddings and type sizes: "comfortable" or "compact".
   *  FRONTEND-ONLY consumer. Default "comfortable". */
  density: Density;
  /** Which theme file draws the app: "" = the build's default theme if it
   *  has one, else `theme`; "builtin" = `theme`; "app" = the build's
   *  default; "user:<name>" = `<app-config>/themes/<name>.json`.
   *  FRONTEND-ONLY consumer. Default "". */
  themeName: string;
  /** Seconds a command gets to stop on its own after Stop (0..=60, default
   *  3; 0 = at once, no Ctrl+C). A command's `stop_grace` overrides it. */
  commandStopGraceS: number;
  /** Seconds a stack job's pane gets to stop on its own when it is closed
   *  or its job cancelled (0..=60, default 10). */
  jobStopGraceS: number;
  /** Seconds the run a restart (a file change, an auto-restart) replaces
   *  gets to stop (0..=60, default 1). */
  restartStopGraceS: number;
  /** The folder a work item's own project is created in, as
   *  `<folder>/<KEY>` (a full path; "" = not chosen yet, asked for on
   *  first use). */
  workItemFolder: string;
}

export type ThemeChoice = "dark" | "light" | "system";
export type Density = "comfortable" | "compact";
export type SidebarShows = "both" | "projects" | "workspace";
export type SidebarOrder = "projects-first" | "workspace-first";
export type NavBarPosition = "left" | "right" | "top" | "bottom";
export type SidebarSide = "left" | "right";

// --- appearance -------------------------------------------------------------

/** The build's branding (all null = the app's own identity). */
export interface BrandingDto {
  name: string | null;
  accent: string | null;
  /** A `data:` URL of the logo, checked and embedded at build time. */
  logo: string | null;
}

/** One file of the themes folder: its text, or why it was not read. */
export interface ThemeFileDto {
  id: string;
  file: string;
  text: string | null;
  error: string | null;
}

export interface AppearanceDto {
  branding: BrandingDto;
  /** The build's default theme file, if it has one. */
  appTheme: string | null;
  userThemes: ThemeFileDto[];
  themesDir: string;
}

/** A colour-scheme file picked for import: its name and text. */
export interface SchemeFileDto {
  name: string;
  text: string;
}

export function getAppearance(): Promise<AppearanceDto> {
  return call("get_appearance");
}

/** The active theme's terminal colours (null = the built-in palette) and
 *  whether it is dark; every open terminal repaints. */
export function setTerminalTheme(
  colors: { ansi: string[]; foreground: string; background: string; cursor: string } | null,
  dark: boolean,
): Promise<void> {
  const plain = colors
    ? { ansi: [...colors.ansi], foreground: colors.foreground, background: colors.background, cursor: colors.cursor }
    : null;
  return call("set_terminal_theme", { colors: plain, dark });
}

/** Save an imported theme into the themes folder; its id. */
export function saveTheme(name: string, text: string): Promise<string> {
  return call<string>("save_theme", { name, text });
}

/** Pick a colour-scheme file to import (null = cancelled). */
export function pickColorScheme(): Promise<SchemeFileDto | null> {
  return call<SchemeFileDto | null>("pick_color_scheme");
}

export function openThemesFolder(): Promise<void> {
  return call("open_themes_folder");
}

/** `appearance://themes-changed`: a file in the themes folder changed. */
export function onThemesChanged(handler: () => void): Promise<UnlistenFn> {
  return listen("appearance://themes-changed", () => handler());
}

export type ClipboardWritesMode = "off" | "ask" | "allow";
export type AtLaunchMode = "nothing" | "select-last" | "reopen-last";
export type SecretScanPolicy = "warn" | "block-agents";

/** `secret_scan_info`: whether a scanner was found and the switch's
 *  effective app-wide value. */
export interface ScannerInfoDto {
  found: boolean;
  program: string | null;
  effectiveEnabled: boolean;
  /** Why the gitleaks config set here is not used (it lies inside an open
   *  project folder), when it is not. */
  configRefused?: string;
  /** The gitleaks configs in effect, bottom layer first. */
  configs?: ConfigInEffectDto[];
}

/** One layer of the gitleaks configs every scan is made of. */
export interface ConfigInEffectDto {
  layer: "built-in" | "settings" | "workspace" | "projects";
  path: string | null;
  state: "used" | "not-trusted" | "not-used";
  detail: string;
}

export function secretScanInfo(): Promise<ScannerInfoDto> {
  return call("secret_scan_info");
}

/** One secret finding as shown: file, rule, line — never the value. */
export interface SecretFindingDto {
  file: string;
  rule: string;
  line?: number | null;
  /** An older version's baseline in the project's work folder listed it:
   *  still a finding until it is acknowledged again. */
  ackedBefore?: boolean;
}

/** The JSON behind a `secret-scan-blocked:` spawn refusal. */
export interface SecretScanBlockDto {
  projectRoot: string;
  cwd: string;
  findings: SecretFindingDto[];
  skipped: number;
  /** Set when the scan did not finish: why. The dialog then offers
   *  "Launch anyway" (there are no findings to acknowledge). */
  incomplete?: string | null;
  /** Set while the project's own gitleaks config (chappa.yml
   *  `secretScan.config`) is not what the scan used: why, and that it needs
   *  review. */
  configReview?: string | null;
}

/** An `agent://secret-scan` payload: a launch that went ahead with
 *  something to say (findings under the warn policy, or a scan that could
 *  not finish). */
export interface SecretScanNoticeEvent {
  term_id: number;
  notice:
    | { kind: "warn"; cwd: string; findings: SecretFindingDto[]; skipped: number; configReview?: string }
    | { kind: "launched-anyway"; cwd: string; reason: string; note: string; configReview?: string }
    | { kind: "config-review"; cwd: string; reason: string };
}

/** Acknowledge findings into the project's local baseline; answers how
 *  many were new. */
export function acknowledgeSecretFindings(projectId: number, findings: SecretFindingDto[], note: string | null): Promise<number> {
  return gatedCall("acknowledge_secret_findings", { projectId, findings, note });
}

/** One agent settings file git would commit (see `agent://agent-settings`). */
export interface AgentSettingsFileDto {
  path: string;
  /** The `.gitignore` line that ignores it; null when it is outside the project. */
  ignoreLine: string | null;
  exposure: "not-ignored" | "tracked";
  message: string;
}

/** One standing agent settings warning: kept by the app until the file is
 *  ignored or gone, across restarts. */
export interface AgentSettingsWarningDto {
  projectRoot: string;
  file: AgentSettingsFileDto;
}

/** An `agent://agent-settings` payload: a check (a project opened, an agent
 *  launched or exited) found agent settings files git would commit, or a
 *  warning was resolved. `files` are the ones new to this check (notify
 *  about them); `all` is every standing warning. Never a block. */
export interface AgentSettingsEvent {
  /** The agent the check ran for; null for a project open or a recheck. */
  term_id: number | null;
  projectRoot: string;
  files: AgentSettingsFileDto[];
  all: AgentSettingsWarningDto[];
}

/** Every standing agent settings warning (for the Needs you rows at boot). */
export function agentSettingsWarnings(): Promise<AgentSettingsWarningDto[]> {
  return call("agent_settings_warnings");
}

/** "Add to .gitignore": append the line to the project's root .gitignore
 *  (created when missing, never twice). Answers whether it was added. */
export function addAgentSettingsIgnore(projectRoot: string, line: string): Promise<boolean> {
  return call("add_agent_settings_ignore", { projectRoot, line });
}

/** The project's secret-scan override: true / false, or null to follow
 *  the app setting. */
export function setProjectSecretScan(projectId: number, enabled: boolean | null): Promise<void> {
  return call("set_project_secret_scan", { projectId, enabled });
}

export function getSettings(): Promise<SettingsDto> {
  return call<SettingsDto>("get_settings");
}

/** Full-struct set. Rust validates/clamps and returns the canonical result —
 *  always adopt the RETURNED value, never the value you sent. */
export function setSettings(settings: SettingsDto): Promise<SettingsDto> {
  return call<SettingsDto>("set_settings", { settings });
}

// --- opening file paths -------------------------------------------

/** `resolve_path`'s answer: the absolute path and what is there. */
export interface ResolvedPathDto {
  path: string;
  exists: boolean;
  kind: "file" | "dir" | null;
}

/** The user's home directory (null when the OS reports none). */
export function homeDir(): Promise<string | null> {
  return call("home_dir");
}

/** Click-time existence check; `base` joins a relative `text`. */
export function resolvePath(base: string | null, text: string): Promise<ResolvedPathDto> {
  return call("resolve_path", { base, text });
}

/** Open a file in the configured editor at `line`/`col` (a directory opens
 *  in the file manager). Rejects with the reason it could not; resolves to a
 *  note when the file was shown in its folder instead (a type with no Edit
 *  action under System default), else null. */
export function openInEditor(path: string, line?: number, col?: number): Promise<string | null> {
  return call("open_in_editor", { path, line: line ?? null, col: col ?? null });
}

// --- projects / chappa.yml, continued -----------------------------

export function listProjects(): Promise<ProjectInfoDto[]> {
  return call("list_projects");
}

/**
 * Register a directory as a project. `name` is the user's explicit
 * choice from the add modal; null/omitted/blank means "derive it" — the Rust
 * side falls back to the project file's name, then the folder name. Null (the
 * modal's untouched-field answer) serializes to `None`, so it IS the derive-it
 * case on the wire.
 */
export function addProject(
  path: string,
  name?: string | null,
): Promise<ProjectInfoDto> {
  return call("add_project", { path, name });
}

/** Rename a STORED project (✎). Store-only: nothing touches the
 *  project file. */
export function renameProject(id: number, name: string): Promise<void> {
  return call("rename_project", { id, name });
}

/** Set a project's badge identity; a null half clears that override. */
export function setProjectIdentity(id: number, initials: string | null, color: string | null): Promise<void> {
  return call("set_project_identity", { id, initials, color });
}

/**
 * Open the OS folder picker and resolve the chosen directory as a
 * plain path, or null when the user cancelled.
 *
 * The `inTauri()` guard is the rule: the picker must never be reachable
 * outside Tauri; the plain-browser dev page falls back to the typed-path
 * field only. Outside Tauri this resolves null instead of throwing, so a
 * caller needs no second guard.
 *
 * `title`/`start` are already single lowercase words, so the camelCase binding
 * Tauri v2 applies to bare `#[tauri::command]` args (the `skipWhitespaceOnly`
 * precedent above) is a no-op for them.
 */
export function pickDirectory(title?: string, start?: string): Promise<string | null> {
  if (!inTauri()) return Promise.resolve(null);
  return call<string | null>("pick_directory", { title, start });
}

/** What a work item's project entry does now (`work_item_project`):
 *  `unset` = no folder for work item projects is chosen yet; `refused` =
 *  the entry cannot work for this item (`reason`); `open` = a project has
 *  the item's folder already; `add` = the folder exists and is no project;
 *  `create` = the folder does not exist yet. */
export type WorkItemProjectDto =
  | { state: "unset" }
  | { state: "refused"; reason: string }
  | { state: "open"; folder: string; project: ProjectInfoDto }
  | { state: "add"; folder: string }
  | { state: "create"; folder: string };

/** What the item `key`'s project entry would do. Rust turns the key into
 *  a folder name, or refuses it with the reason. */
export function workItemProject(key: string): Promise<WorkItemProjectDto> {
  return call("work_item_project", { key });
}

/** Create the item `key`'s folder when missing and add it as a project
 *  named after the key; the project that already has the folder when one
 *  does. Nothing is written into the folder and nothing runs. */
export function createWorkItemProject(key: string): Promise<ProjectInfoDto> {
  return call("create_work_item_project", { key });
}

export function removeProject(id: number): Promise<void> {
  return call("remove_project", { id });
}

export function openProject(id: number): Promise<OpenProjectResult> {
  return call("open_project", { id });
}

/** The trust-gate answer. `run = true` trusts the chappa.yml content `hash`
 *  names (the hash the prompt was built from) and the caller proceeds to
 *  start the auto-start processes; it rejects, trusting nothing, when the
 *  file changed after the prompt was shown. `false` declines (the gate
 *  re-arms on the next open). */
export function confirmProjectTrust(id: number, run: boolean, hash?: string): Promise<void> {
  return gatedCall("confirm_project_trust", { id, run, hash: hash ?? null });
}

/** The trust prompt for an open project's loaded content (every command,
 *  not only the auto-start ones), asked when a start was refused because
 *  that content is not trusted. Answer through `confirmProjectTrust` with
 *  `hash`. */
export interface TrustPromptDto {
  hash: string;
  prompt: TrustPromptData;
}

/** When a trust prompt card's command runs. */
export type RunWhen = "auto" | "wasRunning" | "unattended" | "click" | "setting";

/** One variable a card's command gets; `credential` says what the value
 *  looks like when it looks like a credential written inline. */
export interface PromptEnvDto {
  name: string;
  value: string;
  credential?: string;
}

/** One thing a trust covers that runs (or shapes what runs), exactly as the
 *  definition writes it. */
export interface PromptCommandDto {
  /** Stable across versions: what the "what changed" list compares by. */
  key: string;
  name: string;
  /** Where it comes from when not the file's own list (`stack app · db`). */
  group?: string;
  runs: RunWhen;
  /** The author's own `description:`. */
  description?: string;
  /** A list command: the program and its arguments, no shell. */
  argv?: string[];
  /** A command line run through the platform shell. */
  shell?: string;
  workingDir?: string;
  env?: PromptEnvDto[];
  credential?: string;
  details?: string[];
  source?: boolean;
  /** For a source: how it will be held to what is trusted. */
  hold?: string;
  /** Where it sits, outermost first (`stack app`, `db`, `job build`);
   *  absent for a file's own command. */
  path?: string[];
  /** How and when it runs, in a few words beside its path. */
  qualifier?: string;
  /** Its single-valued settings by name, values as written. */
  fields?: PromptFieldDto[];
}

/** One named setting of a trust card. */
export interface PromptFieldDto {
  name: string;
  value: string;
}

/** How a covered path changed since it was trusted. */
export type FileChangeKind = "changed" | "added" | "removed" | "newlyNamed" | "noLongerNamed";

/** One group of files a trust covers by content (or only lists). */
export interface FilesSummaryDto {
  what: string;
  partOfTrust: boolean;
  total: number;
  /** What changed since it was last trusted; a changed file outside an
   *  installed package carries its line diff. */
  changes?: {
    text: string;
    files?: string[];
    diff?: FileDiffDto;
    /** The change as data (absent for a package's row): the path as the
     *  file list keys it, the kind of change, and its line counts. */
    change?: { path: string; kind: FileChangeKind; added?: number; removed?: number };
  }[];
  files?: string[];
  packages?: string[];
  refusal?: string;
}

/** A changed file's line changes. Every text is the file's own, raw. */
export interface FileDiffDto {
  hunks?: { lines: DiffLineDto[] }[];
  /** Only the added lines are known: no usable copy of the trusted text. */
  addedOnly?: boolean;
  /** Changed lines not shown (past the caps). */
  hidden?: number;
  /** Why the diff is partial or absent. */
  notes?: string[];
}

export interface DiffLineDto {
  kind: "context" | "added" | "removed";
  /** Its number in the trusted text. */
  old?: number;
  /** Its number in the current text. */
  new?: number;
  text: string;
  /** Characters of the line not sent. */
  cut?: number;
}

/** A note a trust prompt shows as it is (`warn` for a refusal). A note
 *  about a file the trust covers by content carries the file's text apart
 *  from its explanation: every line added when nothing was trusted before
 *  (`new`), the changed lines (`changed`), or the text as trusted (`same`). */
export interface PromptNoteDto {
  warn: boolean;
  text: string;
  /** `collapsed`: drawn folded behind an expand (a lockfile, a long
   *  text), the note's own text saying what matters in it. */
  file?: { kind: "new" | "changed" | "same"; diff: FileDiffDto; collapsed?: boolean };
}

/** A stack runner of a file and the definition it serves. */
export interface StackRunnerDto {
  name: string;
  folder: string;
  file?: string;
  state: "loaded" | "none" | "unreadable";
  error?: string;
}

/** What a prompt knows about what was trusted before. */
export type PreviousDto<T> = { state: "first" } | { state: "unrecorded" } | { state: "recorded"; content: T };

/** A project file's or the workspace file's trust prompt. */
export interface TrustPromptData {
  kind: "project" | "workspace" | "agentFiles";
  /** The folder the file belongs to. */
  root: string;
  commands: PromptCommandDto[];
  stacks?: StackRunnerDto[];
  files?: FilesSummaryDto[];
  notes?: PromptNoteDto[];
  previous: PreviousDto<PromptContentDto>;
  /** The file's own line changes since it was last trusted, or why they
   *  cannot be shown (absent at a first trust or when the file itself is
   *  the text that was trusted). */
  fileText?: { file: string; diff: FileDiffDto };
  /** Several files' texts: each in full at a first trust (or when it cannot
   *  be read for what it runs), else its changed lines. */
  fileTexts?: { file: string; diff: FileDiffDto; group?: string }[];
}

/** What was kept when a file's content was last trusted. `stacks` and
 *  `files` are absent in a record kept before they were. */
export interface PromptContentDto {
  commands: PromptCommandDto[];
  stacks?: StackRunnerDto[];
  files?: { what: string; partOfTrust: boolean; files: string[] }[];
}

export function projectTrustPrompt(id: number): Promise<TrustPromptDto> {
  return call("project_trust_prompt", { id });
}

/** What a start refused for untrusted content begins with. */
export const UNTRUSTED_START = "not trusted";

export function listProjectProcesses(id: number): Promise<ProjectProcessDto[]> {
  return call("list_project_processes", { id });
}

/** Start one project process. `frames` is the per-terminal channel the
 *  registry needs; the Rust side spawns the chappa.yml command through the
 *  platform execution profile. */
export function startProjectProcess(
  id: number,
  name: string,
  frames: Channel<ArrayBuffer | number[]>,
): Promise<number> {
  return call("start_project_process", { id, name, frames });
}

/** The answer to a stop: `stopping` while a running command gets its grace
 *  period (its `project://process_status` events say when it is over). */
export interface StopAnswer {
  stopping: boolean;
}

/** Stop one process; `force` (Force stop) skips the grace period. */
export function stopProjectProcess(
  id: number,
  name: string,
  force?: boolean,
): Promise<StopAnswer | void> {
  return call("stop_project_process", force ? { id, name, force } : { id, name });
}

// --- notification levels ------------------------------------------

/**
 * Persist a notification level. `processName` null/omitted targets the PROJECT
 * DEFAULT; a name targets that command's override. `level` null CLEARS — the
 * override is removed (back to inherit) or the project default is reset (back
 * to 'all'). camelCase args, like `copy_selection`'s `skipWhitespaceOnly`.
 */
export function setNotificationLevel(
  projectId: number,
  processName: string | null,
  level: string | null,
): Promise<void> {
  return call("set_notification_level", { projectId, processName, level });
}

/**
 * Fire an OS notification. NO decision logic Rust-side — the
 * pump stopped notifying on its own, so if the UI does not call this, nothing
 * toasts. `notifications.decide` is the only thing that may call it.
 */
export function osNotify(title: string, body: string): Promise<void> {
  return call("os_notify", { title, body });
}

export function restartProjectProcess(
  id: number,
  name: string,
  frames: Channel<ArrayBuffer | number[]>,
): Promise<number> {
  return call("restart_project_process", { id, name, frames });
}

// --- chappa.yml write-back + chappa-side toggles -------------------

/** The `Edit command…` / `+ Add command` form on the wire (camelCase; the
 *  Rust `ProcessDefDto`). `workingDir` null/blank = project root; `env` is an
 *  ORDERED list of `[key, value]` pairs — an object would be alphabetized by
 *  serde_json on the Rust side and reorder the file's env block on every save
 *. */
export interface ProcessDefDto {
  name: string;
  command: string;
  workingDir: string | null;
  autoStart: boolean;
  autoRestart: boolean;
  restartWhenChanged: string[];
  env: Array<[string, string]>;
  /** The command's `notify:`; null removes the key (the app's setting
   *  applies). */
  notify?: ActivityNotice | null;
  /** Makes the command a source (Add source): the shipped source it is,
   *  if one, and its needs. Left out, an edit keeps `source:` as it is. */
  source?: { shipped?: string; needs: string[] };
}

/** What hidden output of a command earns a notice: `output` = any output,
 *  `prompts` = only a bell, a notification, a `blocked` report or an exit
 *  with an error. */
export type ActivityNotice = "output" | "prompts";

/** Glyph coverage sharpening steps, weakest first. */
export type TextContrast = "none" | "light" | "medium" | "strong";

/** A `project://yml_reloaded` event: the project's chappa.yml was re-read
 *  (external edit, or our own write-back). `error` null = reloaded, re-fetch
 *  the rows; a string = the file no longer parses — show it, and every
 *  mutation stays disabled until a reload succeeds. */
export interface ProjectYmlReloadedEvent {
  project_id: number;
  error: string | null;
  /** The same failure, described (null while it loads). */
  problem?: FileProblemDto | null;
  /** The reloaded content's hash is not the trusted one (the gate is
   *  per content hash): Rust stopped any running process whose definition
   *  changed instead of executing the new command, and lists here what Run
   *  would execute. Answer through `confirmProjectTrust`. */
  trust_pending?: boolean;
  trust_prompt?: TrustPromptData | null;
  /** The reloaded content's hash, for `confirmProjectTrust`. */
  trust_hash?: string;
}

/**
 * Edit (`originalName` set) or add (`originalName` null) one chappa.yml command.
 * Rust validates (blank name/command, name clash, working_dir containment),
 * backs the file up once, writes atomically, reloads, and answers the
 * project's rows after the reload (empty when the project is not open).
 */
export function saveProjectProcess(
  id: number,
  originalName: string | null,
  def: ProcessDefDto,
): Promise<ProjectProcessDto[]> {
  return call("save_project_process", { id, originalName, def });
}

/** Delete one command. A running process is stopped first (Rust-side). */
export function deleteProjectProcess(id: number, name: string): Promise<ProjectProcessDto[]> {
  return call("delete_project_process", { id, name });
}

/** Copy `names` from project `sourceId` into `targetId`'s chappa.yml (only the
 *  target file is written; a clash gets a ` copy` suffix). Answers the
 *  TARGET's rows when it is open. */
export function duplicateProjectProcesses(
  sourceId: number,
  names: string[],
  targetId: number,
): Promise<ProjectProcessDto[]> {
  return call("duplicate_project_processes", { sourceId, names, targetId });
}

/** `Add to favorites` — projects.json only, never the yml. */
export function setProcessFavorite(
  projectId: number,
  processName: string,
  favorite: boolean,
): Promise<void> {
  return call("set_process_favorite", { projectId, processName, favorite });
}

/** `Disable automatic renaming` — projects.json only, never the yml. */
export function setProcessAutoRename(
  projectId: number,
  processName: string,
  disabled: boolean,
): Promise<void> {
  return call("set_process_auto_rename", { projectId, processName, disabled });
}

/** The frames Channel for a project-process spawn (start/restart). Real in
 *  Tauri; outside it (jsdom tests) a benign stub object — the injected api
 *  mock supplies the actual channel behavior, and constructing the real
 *  `Channel` would throw (it needs `__TAURI_INTERNALS__` to register its
 *  callback). */
export function makeProjectFramesChannel(
  onFrame: (data: ArrayBuffer | number[]) => void,
): Channel<ArrayBuffer | number[]> {
  if (!inTauri()) {
    return { onmessage: onFrame, id: -1 } as unknown as Channel<ArrayBuffer | number[]>;
  }
  const ch = new Channel<ArrayBuffer | number[]>();
  ch.onmessage = (data) => onFrame(data);
  return ch;
}

// --- workspace commands -------------------------------------------

/** One workspace-command row: a stored definition + runtime status. There is
 *  no project; rows are addressed by the command NAME (the workspace scope). */
export interface WorkspaceCommandDto {
  name: string;
  /** Secrets masked, as on project rows. */
  command: string;
  /** The masked fields (`command`, `env.<KEY>`); see `UNCHANGED`. */
  masked?: string[];
  status: string;
  autoStart: boolean;
  autoRestart: boolean;
  restartWhenChanged: string[];
  termId: number | null;
  exitCode: number | null;
  /** Absolute path, or null = the user's home dir (empty in the editor). */
  workingDir: string | null;
  env: Record<string, string>;
  /** The command's durable record and the stored head of its run ledger
   *  (the same pair the project rows carry). Always sent by Rust; optional
   *  only so older fixtures still type. */
  recordId?: string | null;
  lastRun?: RunHeadDto | null;
  /** `app`: an app-only command (workspace.json, edited in the app).
   *  `file`: a command of the workspace file. Absent in older fixtures =
   *  `app`. */
  group?: "app" | "file";
  /** The command is a source (feeds views). */
  source?: boolean;
  /** May start now: always for an app-only command; a file command only
   *  while the workspace file is trusted and the command has no problem. */
  runnable?: boolean;
  /** Why a file command cannot run (a path outside the file's folder). */
  problem?: string | null;
  /** The command's `notify:`; null/absent = the app's setting. */
  notify?: ActivityNotice | null;
}

/** The workspace file as Settings ▸ Workspace shows it. */
/** A project's chappa.yml or the workspace file that does not load: nothing
 *  new from it runs until it is fixed. */
export interface FileProblemDto {
  kind: "project" | "workspace";
  /** The file's full path. */
  file: string;
  /** Why it does not load, as the loader says it. */
  message: string;
  /** How to fix it, when the app knows. */
  hint: string | null;
  /** The key at fault, when one is. */
  key: string | null;
  /** The 1-based line the problem is on, when known. */
  line: number | null;
  /** The content hash of the bytes that failed (null: unreadable). A
   *  problem is announced once per content. */
  contentHash: string | null;
}

/** The gitleaks config the workspace file names (`secretScan.config`). */
export interface WorkspaceScanConfigDto {
  rel: string;
  path: string | null;
  /** `used` by the file's stack runner, `not-trusted` (the file is not), or
   *  `not-used` (it breaks a rule or cannot be read: `reason`). */
  state: "used" | "not-trusted" | "not-used";
  reason: string | null;
}

export interface WorkspaceFileStatusDto {
  /** What the setting holds (null = none). */
  setting: string | null;
  /** The linked file's canonical path. */
  path: string | null;
  /** The file's `name:`. */
  name: string | null;
  /** Why the file is not loaded. */
  error: string | null;
  /** The same, described (absent from older answers). */
  problem?: FileProblemDto | null;
  /** The gitleaks config the file names. */
  scanConfig?: WorkspaceScanConfigDto | null;
  trusted: boolean;
  /** The hash a trust answer must name. */
  trustHash: string | null;
  /** While untrusted: every command and what its stack runs, exactly as the
   *  trust covers it. */
  prompt: TrustPromptData | null;
  /** File commands not run because an app-only command has their name. */
  clashes: string[];
  /** The file is still named chappa.yml: offer to move it to its own name
   *  (absent from older answers). */
  renameOffer?: boolean;
}

/** What a trust answer starts. */
export interface WorkspaceTrustDto {
  /** The auto-start commands to start now. */
  start: string[];
  rows: WorkspaceCommandDto[];
}

export function workspaceFileStatus(): Promise<WorkspaceFileStatusDto> {
  return call("workspace_file_status", {});
}

/** Choose or change the workspace file: the old one's commands stop and its
 *  sources disconnect; nothing of the new one starts until it is trusted. */
export function linkWorkspaceFile(path: string): Promise<WorkspaceFileStatusDto> {
  return call("link_workspace_file", { path });
}

/** Unlink the workspace file (confirm first): its commands stop and its
 *  sources disconnect. */
export function unlinkWorkspaceFile(): Promise<void> {
  return call("unlink_workspace_file", {});
}

/** Move the linked workspace file, still named chappa.yml, to
 *  chappa.workspace.yml (its stacks to chappa.stack.yml beside it), freeing
 *  chappa.yml for a project. The new content asks for trust again. */
export function renameWorkspaceFile(): Promise<WorkspaceFileStatusDto> {
  return call("rename_workspace_file", {});
}

/** Trust the workspace file's content as its prompt showed it (`hash`).
 *  Gated: the person's security key approves it. */
export function trustWorkspaceFile(hash: string): Promise<WorkspaceTrustDto> {
  return gatedCall("trust_workspace_file", { hash });
}

/** The native file picker for the workspace file; null when cancelled. */
export function pickWorkspaceFile(): Promise<string | null> {
  return call("pick_workspace_file", {});
}

/** Which stacks project `id` uses: its own or the workspace file's. */
export interface StackChoiceDto {
  source: "own" | "workspace" | "none";
  stacks: string[];
  overridden: string[];
  workspaceFile: string | null;
  error: string | null;
}

export function projectStackChoice(id: number): Promise<StackChoiceDto> {
  return call("project_stack_choice", { id });
}

/** The project settings line for a stack choice. */
export function stackChoiceLine(c: StackChoiceDto): string {
  const list = (v: string[]): string => v.join(", ");
  let line =
    c.source === "own"
      ? `Stacks: its own (${list(c.stacks)})`
      : c.source === "workspace"
        ? `Stacks: the workspace file's (${list(c.stacks)})`
        : "Stacks: none";
  if (c.overridden.length > 0) line += `; its own replace the workspace's ${list(c.overridden)}`;
  if (c.error) line += ` (${c.error})`;
  return line;
}

/** A `workspace://status` event payload (the card-status source for the
 *  COMMANDS section; the appointed terminal still emits `term://status`). */
export interface WorkspaceStatusEvent {
  name: string;
  status: string;
  exit_code: number | null;
  term_id: number | null;
  /** A clean stop is under way (see `ProjectProcessStatusEvent.stopping`). */
  stopping?: boolean;
}

/** The COMMANDS rows, in stored order. */
export function listWorkspaceCommands(): Promise<WorkspaceCommandDto[]> {
  return call("list_workspace_commands", {});
}

/** Edit (`originalName` set) or add (null) one workspace command. Rust
 *  validates (blank name/command, name clash, working_dir absolute-or-empty),
 *  writes workspace.json atomically, and answers the rows. */
export function saveWorkspaceCommand(
  originalName: string | null,
  def: ProcessDefDto,
): Promise<WorkspaceCommandDto[]> {
  return call("save_workspace_command", { originalName, def });
}

/** Delete one workspace command. A running one is stopped first (Rust-side). */
export function deleteWorkspaceCommand(name: string): Promise<WorkspaceCommandDto[]> {
  return call("delete_workspace_command", { name });
}

/** Start one command. `frames` is the per-terminal channel the
 *  registry needs. */
export function startWorkspaceCommand(
  name: string,
  frames: Channel<ArrayBuffer | number[]>,
): Promise<number> {
  return call("start_workspace_command", { name, frames });
}

/** Stop one workspace command; `force` (Force stop) skips the grace period. */
export function stopWorkspaceCommand(name: string, force?: boolean): Promise<StopAnswer | void> {
  return call("stop_workspace_command", force ? { name, force } : { name });
}

export function restartWorkspaceCommand(
  name: string,
  frames: Channel<ArrayBuffer | number[]>,
): Promise<number> {
  return call("restart_workspace_command", { name, frames });
}

/** The frames Channel for a workspace-command spawn (start/restart). Same
 *  stub-in-jsdom discipline as `makeProjectFramesChannel`. */
export function makeWorkspaceFramesChannel(
  onFrame: (data: ArrayBuffer | number[]) => void,
): Channel<ArrayBuffer | number[]> {
  if (!inTauri()) {
    return { onmessage: onFrame, id: -1 } as unknown as Channel<ArrayBuffer | number[]>;
  }
  const ch = new Channel<ArrayBuffer | number[]>();
  ch.onmessage = (data) => onFrame(data);
  return ch;
}

// --- scratchpads (read-only rail list + modal) --------------------

/** One row of `list_scratchpads` (no content). Mirrors the control surface's
 *  `GET /scratchpads` row. */
export interface ScratchpadSummaryDto {
  scratchpad_id: number;
  project_id: number | null;
  name: string;
  revision: number;
  tags: string[];
  archived: boolean;
  created_at: number;
  updated_at: number;
  updated_by: string;
  line_count: number;
  bytes: number;
}

/** The full row (`read_scratchpad`). */
export interface ScratchpadDto {
  scratchpad_id: number;
  project_id: number | null;
  name: string;
  content: string;
  revision: number;
  tags: string[];
  archived: boolean;
  created_at: number;
  updated_at: number;
  updated_by: string;
}

/** Unarchived pads of one project (null = the global pads), newest first;
 *  `includeGlobal` adds the global pads to a project scope (a plain Claude
 *  Code session without CHAPPA_AI_PROJECT_ID writes exactly those). */
export function listScratchpads(projectId: number | null, includeGlobal = false): Promise<ScratchpadSummaryDto[]> {
  return call<ScratchpadSummaryDto[]>("list_scratchpads", { projectId, includeGlobal });
}

export function readScratchpad(id: number): Promise<ScratchpadDto> {
  return call<ScratchpadDto>("read_scratchpad", { id });
}

// --- sources (local processes feeding the Work / PRs / Needs you / Environment views) ---
//
// Every source call is a Tauri command answered from Rust's cache: the
// webview never fetches a source URL and never sees a token. Rust also
// refuses these commands from any window but the main one.

export type SourceStatusDto = "starting" | "needs_review" | "needs_update" | "up" | "down";

/** Where a source comes from: a `source:` command of a project (or of the
 *  workspace file: `project_id` null), or a server started elsewhere that
 *  was attached in Settings. */
export type SourceOriginDto =
  | { kind: "launched"; project_id: number | null; project_path: string; command: string }
  | { kind: "attached"; addr: string; token_file: string };

/** What the trust dialog shows. Trust covers exactly `hash`. */
export interface SourceTrustDto {
  id: string;
  label: string;
  linkHosts: string[];
  roots: string[];
  views: string[];
  /** The actions the source offers on OTHER sources' rows, sorted by id.
   *  Absent from listings of older builds. */
  itemActions?: SourceItemActionDto[];
  /** It is sent the rows of other sources' items it adds to, when they
   *  change. Absent from listings of older builds. */
  ownerUpdates?: boolean;
  /** It may raise notices (a toast and an entry in the notices tray).
   *  Absent from listings of older builds. */
  notices?: boolean;
  /** The issue keys it links in other rows' text: the pattern that finds
   *  them and the host they open on. Absent when it declares none. */
  issueKeys?: { pattern: string; url: string; host: string };
  /** The actions its views' page headers offer. */
  actions?: SourceActionSummaryDto[];
  /** For a launched source, the files it runs by content (changed ones
   *  first). Absent for an attached source. */
  files?: FilesSummaryDto[];
  /** For a launched source, how it is held to what is trusted. */
  hold?: SourceHoldDto;
  /** What was trusted for it last. Absent from older builds. */
  previous?: PreviousDto<SourceContentDto>;
  hash: string;
}

/** One action a view's page header offers. */
export interface SourceActionSummaryDto {
  id: string;
  label: string;
  view: string;
  kind: "agent" | "terminal" | "endpoint" | "link" | "panel" | string;
  mutates: boolean;
  confirm?: string | null;
}

/** How a launched source is held: `node` (Node limits it to what is
 *  listed), `folder` (trusted by every file of a folder) or `runner`. */
export interface SourceHoldDto {
  kind: "node" | "folder" | "runner" | string;
  tag: string;
  nodeVersion?: string;
  reads: string[];
  writes: string[];
  /** Files outside those folders it may read (`fs_read:`). */
  readFiles?: string[];
  workers: boolean;
  folder?: string;
  wholeFolder: string;
  why?: string;
  needs: string[];
  refusal?: string;
  /** The whole explanation as text, for the exact details. */
  exact: string;
  /** `folder`: build output folders left out of the trust (a Cargo
   *  `target` beside its `Cargo.toml`). Absent from older builds. */
  skippedBuildOutput?: string[];
  /** Declared services whose base is plain http to a server on the
   *  person's network, each `service host:port`. */
  plainHttp?: string[];
  /** The shipped source it is (`forgejo`, `github`), when what it runs is
   *  exactly the files shipped with the app. */
  shipped?: string;
}

/** What was kept of a source's prompt when it was trusted. */
export interface SourceContentDto {
  label: string;
  views: string[];
  linkHosts: string[];
  roots: string[];
  actions?: SourceActionSummaryDto[];
  itemActions?: SourceItemActionDto[];
  ownerUpdates?: boolean;
  notices?: boolean;
  issueKeys?: { pattern: string; url: string; host: string } | null;
  hold?: string | null;
}

/** One `itemActions` entry as the trust dialog lists it: where it is
 *  offered (`sources`: manifest ids, or `*` for every other source). */
export interface SourceItemActionDto {
  id: string;
  label: string;
  view: "work" | "prs" | string;
  sources: string[];
  mutates: boolean;
  confirm: string | null;
}

/** Whether a source's work item keys join PRs that mention them, and the
 *  pattern that finds them (null = the default). */
export interface SourceKeyMatchDto {
  enabled: boolean;
  pattern: string | null;
}

/** One cached view (or the `workflows` list) of a source. */
export interface SourceViewInfoDto {
  name: string;
  pollSeconds: number;
  asOf: string | null;
  nextUtc: string | null;
  refreshing: boolean;
  lastError: string | null;
  hasPayload: boolean;
  /** Ids of the actions the view's page header draws (the view's own
   *  actions, asked for with `key` null). Absent from older builds. */
  headerActions?: string[];
  /** How the view draws its rows, as its manifest declared it (read
   *  leniently by the view). Absent from older builds: the list. */
  layout?: SourceViewLayoutDto;
}

/** A view's declared layout: `table` draws `columns`; `primary` names up
 *  to two item actions drawn on every row. */
export interface SourceViewLayoutDto {
  table: boolean;
  columns: unknown[];
  sort: { key: string; dir: string } | null;
  primary: string[];
}

export interface SourceDto {
  /** Opaque, stable per source; what every other source command takes. */
  id: string;
  label: string;
  origin: SourceOriginDto;
  status: SourceStatusDto;
  lastError: string | null;
  trusted: boolean;
  trust: SourceTrustDto | null;
  manifestId: string | null;
  version: string | null;
  views: SourceViewInfoDto[];
  /** A platform caveat about an attached token file. */
  warning: string | null;
  /** When this source's agent prompts are shown before a run. */
  promptPolicy: SourcePromptPolicy;
  /** Launch digests (`promptHash`) accepted once already. */
  promptsShown: string[];
  /** Jobs started from this source, oldest first. */
  jobs: SourceJobDto[];
  /** Whether its work item keys join PRs that mention them (absent from
   *  listings of older builds: on, with the default pattern). */
  keyMatch?: SourceKeyMatchDto;
  /** For a launched source, the folder its trust is tied to, as one line
   *  ("Trusted by the folder tools/status"). Absent or null when that is
   *  not a folder, and from listings of older builds. */
  trustFolder?: string | null;
  /** The manifest's checked `issueKeys`: where this source's keys found in
   *  other rows' text link. Absent or null when it declares none, and from
   *  listings of older builds. */
  issueKeys?: SourceIssueKeysDto | null;
  /** While a launched source is starting and has not answered its identity
   *  check: since when (epoch ms). Absent from older builds. */
  waitingSinceMs?: number | null;
}

/** A source's issue-key rule: a pattern in the small key grammar and the
 *  URL a key opens (one `{key}`, on one of the source's link hosts). */
export interface SourceIssueKeysDto {
  pattern: string;
  url: string;
}

export type SourcePromptPolicy = "first_time" | "always";

/** One job a source started with a 202 reply. */
export interface SourceJobDto {
  jobId: string;
  /** Its pane's title ("stack: bring up"); absent from older builds. */
  label?: string | null;
  actionId: string;
  view: string;
  key: string | null;
  startedUtc: string;
  /** `warnings`: done, but something its source named did not apply (a
   *  data seed that failed); the stack is as asked. Never shown as a plain
   *  success. */
  state: "running" | "done" | "warnings" | "failed" | "lost" | string;
  /** True when the job's CLI runs in a pane of this app. */
  run: boolean;
  termId: number | null;
  exitCode: number | null;
  endedUtc: string | null;
  log: string | null;
  /** What a done job came to, when its source says more than "done"
   *  ("Activated in slot 0; the stack is stopped — press Up"). */
  summary?: string | null;
}

/** An action out of a cached payload with Rust's verdict on it. */
export interface SourceActionDto {
  action: SourceActionShape;
  verdict: ActionVerdictDto;
  /** An `agent` action whose prompt must be shown before this run. */
  needsPrompt: boolean;
  /** An `agent` action's launch digest (prompt, resolved folder, tool,
   *  env). Sent back with the run: Rust refuses it when the action changed
   *  after this entry was drawn. Absent for other kinds. */
  promptHash?: string;
}

/** The Rust-parsed action: the contract's `Action` with `env` always
 *  present on agent / terminal and `command` always a list on terminal. */
export type SourceActionShape =
  | { kind: "agent"; id: string; label: string; cwd: string; prompt: string; tool: string | null; title: string | null; env: Record<string, string> }
  | { kind: "terminal"; id: string; label: string; cwd: string; command: string[]; env: Record<string, string> }
  | {
      kind: "endpoint";
      id: string;
      label: string;
      mutates: boolean;
      confirm: string | null;
      params: Record<string, unknown> | null;
      note: "optional" | "required" | null;
      /** What the confirm dialog asks for (absent when nothing). */
      inputs?: EndpointInputDto[];
      /** Why the source will not take it now (absent when it will). */
      disabled?: string;
      /** The source writes the question when it is clicked
       *  (`sourcePreviewAction`); `confirm` is only its stand-in. */
      preview?: boolean;
    }
  | { kind: "link"; id: string; label: string; url: string }
  | { kind: "panel"; id: string; label: string; endpoint: string };

/** One endpoint input as Rust parsed and checked it. */
export interface EndpointInputDto {
  name: string;
  label: string;
  kind: "choice" | "multi" | "text" | "number";
  /** choice / multi only. */
  options?: { value: string; label: string }[];
  required: boolean;
  default: unknown;
  /** text: the most characters (default 200); number: the largest value. */
  max: number | null;
}

export interface ActionVerdictDto {
  enabled: boolean;
  /** Why the button is disabled (its tooltip). */
  reason: string | null;
  /** Never drawn (a mutating endpoint without a confirm). */
  hidden: boolean;
  /** The resolved folder of an agent / terminal action. */
  cwd: string | null;
  /** The resolved agent tool `[id, name]` of an agent action. */
  tool: [number, string] | null;
}

/** What `source_run_action` answers. */
export type ActionOutcomeDto =
  | { kind: "done"; message: string | null }
  | { kind: "job"; job_id: string }
  | { kind: "run"; job_id: string; term_id: number }
  | { kind: "uncertain"; message: string }
  | { kind: "opened"; url: string }
  | { kind: "panel"; payload: unknown }
  | { kind: "launched"; term_id: number; what: "agent" | "terminal" };

/** The judged actions of a row. With `owner`: the item actions `sourceId`
 *  offers on the row `key` of that OTHER source. */
export function sourceActions(sourceId: string, view: string, key: string | null, owner?: string): Promise<SourceActionDto[]> {
  return call("source_actions", owner ? { sourceId, view, key, owner } : { sourceId, view, key });
}

/** Run one action; with `owner`, one of `sourceId`'s item actions on the
 *  row `key` of that other source; with `values`, what the dialog asked
 *  for (Rust checks them against the action's inputs); with `promptHash`,
 *  the launch digest of the agent prompt that was shown. */
export function sourceRunAction(
  sourceId: string,
  view: string,
  key: string | null,
  actionId: string,
  confirmed: boolean,
  note: string | null,
  owner?: string,
  values?: Record<string, unknown>,
  promptHash?: string,
): Promise<ActionOutcomeDto> {
  const args: Record<string, unknown> = { sourceId, view, key, actionId, confirmed, note };
  if (owner) args.owner = owner;
  if (values) args.values = values;
  if (promptHash) args.promptHash = promptHash;
  return gatedCall("source_run_action", args);
}

/** The question an action with `preview` asks now, and its inputs: what
 *  `source_preview_action` answers (Rust keeps the rest for the run). */
export interface PreviewDto {
  confirm: string;
  inputs?: EndpointInputDto[];
}

/** Ask the source for the question of an action that declares `preview`. */
export function sourcePreviewAction(sourceId: string, view: string, key: string | null, actionId: string, owner?: string): Promise<PreviewDto> {
  const args: Record<string, unknown> = { sourceId, view, key, actionId };
  if (owner) args.owner = owner;
  return call("source_preview_action", args);
}

export function sourceJob(sourceId: string, jobId: string): Promise<SourceJobDto> {
  return call("source_job", { sourceId, jobId });
}

/** What `source_cancel_job` answers: whether the source took the request. */
export interface CancelOutcomeDto {
  accepted: boolean;
  message: string;
}

/** Ask a source to stop one of its jobs (its pane ends once it stopped). */
export function sourceCancelJob(sourceId: string, jobId: string): Promise<CancelOutcomeDto> {
  return call("source_cancel_job", { sourceId, jobId });
}

/** The quit the app held because jobs run in its panes. */
export interface QuitBlockedDto {
  jobs: { label: string; startedUtc: string }[];
}

/** Rust holds a quit while a job runs in a pane and emits this. */
export const QUIT_BLOCKED_EVENT = "app://quit-blocked";

/** "Quit anyway": the next exit goes through. */
export function confirmQuit(): Promise<void> {
  return call("confirm_quit", {});
}

/** A panel's page (re-call while it is open). `path` must be a panel
 *  endpoint the source's payload named. */
export function sourcePanel(sourceId: string, path: string): Promise<unknown> {
  return call("source_panel", { sourceId, path });
}

/** Open a link from a source, after Rust's trusted-host check (https, or
 *  plain http to this machine). */
export function openSourceLink(sourceId: string, url: string): Promise<void> {
  return call("open_source_link", { sourceId, url });
}

export function setSourcePromptPolicy(sourceId: string, policy: SourcePromptPolicy): Promise<SourcesListingDto> {
  return call("set_source_prompt_policy", { sourceId, policy });
}

/** Switch a source's key matching on or off; a blank pattern is the default. */
export function setSourceKeyMatch(sourceId: string, enabled: boolean, pattern: string | null): Promise<SourcesListingDto> {
  return call("set_source_key_match", { sourceId, enabled, pattern });
}

export interface SourcesListingDto {
  sources: SourceDto[];
  /** Rail views switched off in Settings (data and trust kept). */
  hiddenViews: string[];
}

/** A `source_view` answer: the raw payload as the source sent it (null until
 *  the first successful poll) and the app's own freshness bookkeeping. */
export interface SourceViewDto {
  payload: unknown | null;
  freshness: Freshness;
}

/** A `term://sources` payload. */
export type SourcesEvent =
  | { event: "sources" }
  | { event: "view"; source_id: string; view: string }
  | { event: "job"; source_id: string; job_id: string }
  | { event: "notices" };

/** One active notice (`list_notices`): raised by a trusted source, or the
 *  app's own. Rust has cleaned it (plain text, capped) and decided whether
 *  this revision may raise a toast (a source over its rate may not). */
export interface NoticeDto {
  /** Unique across holders: `source:<source id>:<id>` or `app:<id>`. */
  uid: string;
  origin: "source" | "app";
  /** The source, for its action; null for the app's own. */
  sourceId: string | null;
  /** Who raised it, as the app names the source everywhere else; empty for
   *  the app's own. */
  sourceLabel: string;
  id: string;
  level: "info" | "warn" | "error";
  title: string;
  detail: string | null;
  /** Its one action, asked for and run as a source action on the
   *  `notices` view with the notice id as the key. */
  action: { id: string; label: string; kind: "endpoint" | "link" } | null;
  /** The app's settings page it points to; Rust keeps only these names. */
  settings?: "credentials" | "sources" | null;
  /** Changes whenever what it says or offers changes. */
  revision: string;
  /** This revision may raise a toast. */
  toast: boolean;
  sinceMs: number;
}

export function listNotices(): Promise<NoticeDto[]> {
  return call("list_notices");
}

export function listSources(): Promise<SourcesListingDto> {
  return call("list_sources");
}

/** `trust = true` records `hash` (the hash the dialog showed) and polling
 *  starts; Rust refuses when the manifest moved on since. `false` records
 *  nothing. */
export function sourceTrustAnswer(sourceId: string, trust: boolean, hash: string): Promise<SourcesListingDto> {
  return gatedCall("source_trust_answer", { sourceId, trust, hash });
}

export function sourceView(sourceId: string, view: string): Promise<SourceViewDto> {
  return call("source_view", { sourceId, view });
}

export function setSourceViewHidden(view: string, hidden: boolean): Promise<SourcesListingDto> {
  return call("set_source_view_hidden", { view, hidden });
}

export function attachSource(addr: string, tokenFile: string): Promise<SourcesListingDto> {
  return call("attach_source", { addr, tokenFile });
}

export function detachSource(sourceId: string): Promise<SourcesListingDto> {
  return call("detach_source", { sourceId });
}

/** What a manual refresh did to one view: polled now, joined a poll that
 *  was running, or left alone because its poll started a moment ago. */
export type RefreshOutcomeDto = "queued" | "refreshing" | "just_refreshed";

export interface RefreshReportDto {
  views: { sourceId: string; view: string; outcome: RefreshOutcomeDto }[];
}

/** Poll one source now: its view `view`, or all its views. */
export function refreshSource(sourceId: string, view: string | null): Promise<RefreshReportDto> {
  return call("refresh_source", { sourceId, view });
}

/** Poll the views `views` (all with null) of one source, or of every source
 *  polling now (null). */
export function refreshSourceViews(views: string[] | null, sourceId: string | null): Promise<RefreshReportDto> {
  return call("refresh_source_views", { views, sourceId });
}

// ---- data safety --------------------------------------------------------------

/** A stack source's data-safety block that keeps agents out, as Rust
 *  enforces it (`data_safety.rs`). */
/** Which check a block is: a stack's data safety, or its secret scan. */
export type AgentBlockKind = "dataSafety" | "secretScan";

export interface DataSafetyBlockDto {
  /** Which check keeps agents out (absent = data safety). */
  kind?: AgentBlockKind;
  /** The source's registry id. */
  sourceId: string;
  sourceLabel: string;
  /** `<stack>/<slot>`. */
  instance: string;
  state: string;
  /** False: the last block the source sent before it stopped answering. */
  current: boolean;
  /** What was found and where to deal with it ("db: 3 findings (…) —
   *  acknowledge in Environment"), prefixed "last known:" when not current. */
  reason: string;
  /** The folders it covers. */
  folders: string[];
  /** The work item it is bound to: its owner's manifest id and key. */
  bound: { source: string | null; key: string } | null;
  /** The Environment component the first reason is about. */
  component: string | null;
  ackActionId: string | null;
}

/** A running agent inside a blocked folder. */
export interface DataSafetyAgentDto {
  kind?: AgentBlockKind;
  termId: number;
  name: string;
  sourceId: string;
  instance: string;
  reason: string;
  cwd: string;
}

/** `data_safety_state` and the `term://data-safety` broadcast. */
export interface DataSafetyStateDto {
  blocks: DataSafetyBlockDto[];
  agents: DataSafetyAgentDto[];
  /** Deliveries held per pane (panes with none left out). */
  held: { termId: number; count: number }[];
  /** Every held delivery, oldest first per pane. */
  heldItems?: HeldEntryDto[];
}

/** One delivery held for a pane: by data safety, by text the person typed
 *  into the pane and has not sent, or (for what an agent
 *  sent) by a question on the pane's screen. */
export interface HeldEntryDto {
  id: number;
  pane: number;
  /** Who sent it: `user`, `agent:<id>`, `timer <id>`, … */
  from: string;
  queuedMs: number;
  firstLine: string;
  kind: "data-safety" | "screen" | "draft";
  reason: string;
}

/** The person lets one held delivery go now. */
export function releaseHeldDelivery(entryId: number): Promise<boolean> {
  return call("release_held_delivery", { entryId });
}

/** The person drops one held delivery unsent. */
export function dropHeldDelivery(entryId: number): Promise<boolean> {
  return call("drop_held_delivery", { entryId });
}

/** The macOS menu bar's File ▸ Close Pane (Cmd+W), emitted by the app's
 *  menu (app_menu.rs) instead of closing the window. */
export const MENU_CLOSE_PANE_EVENT = "menu://close-pane";

export const DATA_SAFETY_EVENT = "term://data-safety";

export function dataSafetyState(): Promise<DataSafetyStateDto> {
  return call("data_safety_state");
}

// --- The security key gate -----------------------------------------------------

/** How a gated command fails when it needs the person's touch: this, then
 *  the waiting request as JSON. */
export const TOUCH_REQUIRED = "touch-required:";

/** A request waiting for the person's touch (`touch_gate::PendingDto`). */
export interface GatePendingDto {
  id: string;
  kind: string;
  verb: string;
  target: string;
  description: string;
  requester: string;
  /** Not started in the app's window: it waits for Approve. */
  waitsForApprove: boolean;
  ageSecs: number;
  /** The in-app text while the system dialog for this request is open:
   *  only what can answer it, and the PIN when it asks for one. Absent from
   *  an older backend: the status's prompt stands in. */
  prompt?: string;
}

export interface GateKeyDto {
  id: string;
  label: string;
  /** `platform`: Windows Hello or Touch ID. */
  kind: "security-key" | "platform";
  added: number;
  /** No hardware proof: counts only while an administrator's policy on
   *  this machine allows it. */
  unattested?: boolean;
}

export interface GateStatusDto {
  /** `unprotected`: an administrator turned the gate off for this machine
   *  with the machine-wide policy file. */
  state: "setup-required" | "on" | "off" | "unprotected";
  detail: string | null;
  authenticator: string | null;
  since: number | null;
  keys: GateKeyDto[];
  touchWindowMinutes: number;
  requireSecurityKey: boolean;
  /** Every approval asks for the key's PIN, not only security changes.
   *  Absent from an older backend: read as false. */
  pinAlways?: boolean;
  windowSecsLeft: number | null;
  pending: GatePendingDto[];
  /** Which platform's options and words apply. */
  platform: "windows" | "macos" | "linux" | "other";
  /** The in-app text while the system dialog is open for an everyday
   *  approval, naming only the registered keys that can answer. */
  prompt: string;
  /** The same for a change of the gate (keys, settings, off), which asks a
   *  security key for its PIN too. Absent from an older backend. */
  changePrompt?: string;
  /** The administrator's command that turns the gate off for this machine
   *  (shown to the person, never run by the app). */
  adminCommand: string;
  /** Where that policy file lives. */
  policyPath: string | null;
  /** Set while a registered key without hardware proof counts (an
   *  administrator allows it): shown permanently. */
  unattestedNotice?: string | null;
  /** Registered keys that do not count now (a key without hardware proof
   *  once the administrator's policy that allowed it is gone). */
  uncountedKeys?: string[];
}

export type GateAttachment = "any" | "platform" | "cross-platform";

/** The request a gated command's error carries, or null for any other error. */
export function touchRequest(err: unknown): GatePendingDto | null {
  const text = typeof err === "string" ? err : err instanceof Error ? err.message : "";
  if (!text.startsWith(TOUCH_REQUIRED)) return null;
  try {
    return JSON.parse(text.slice(TOUCH_REQUIRED.length)) as GatePendingDto;
  } catch {
    return null;
  }
}

/** Answers a touch request: resolves once approved, rejects when cancelled. */
export type TouchHandler = (request: GatePendingDto) => Promise<void>;
let touchHandler: TouchHandler | null = null;

/** Set by the gate's UI at startup. */
export function setTouchHandler(handler: TouchHandler | null): void {
  touchHandler = handler;
}

/** A gated command: when it answers that it needs the person's touch, the
 *  handler shows the request and asks for the touch, and the command is
 *  sent once more. Without a handler the error goes to the caller. */
/** Which stack jobs agents may ask for (Settings ▸ Agents). */
export type AgentJobsPolicy = "container-only" | "host-with-approval";

export interface AgentJobsPolicyDto {
  /** As stored. */
  policy: AgentJobsPolicy;
  /** What counts: a wider setting only with the person's signed grant. */
  effective: AgentJobsPolicy;
}

export function agentJobsPolicy(): Promise<AgentJobsPolicyDto> {
  return call("agent_jobs_policy");
}

/** Changing it asks for the security key (gate permitting). */
export function setAgentJobsPolicy(policy: AgentJobsPolicy): Promise<AgentJobsPolicyDto> {
  return gatedCall("set_agent_jobs_policy", { policy });
}

/** The host folders stack jobs may read (Settings ▸ Agents). Only a list
 *  approved with the person's key counts. */
export interface JobMountsDto {
  folders: string[];
  approved: boolean;
}

export function jobMounts(): Promise<JobMountsDto> {
  return call("job_mounts");
}

/** Changing it asks for the security key (gate permitting). */
export function setJobMounts(folders: string[]): Promise<JobMountsDto> {
  return gatedCall("set_job_mounts", { folders });
}

/** The hosts a stack job on the registries network may reach (Settings ▸
 *  Agents). Only a list approved with the person's key counts; without one
 *  the public package registries (`defaults`) do. */
export interface JobRegistriesDto {
  hosts: string[];
  approved: boolean;
  defaults: string[];
}

export function jobRegistries(): Promise<JobRegistriesDto> {
  return call("job_registries");
}

/** Changing it asks for the security key (gate permitting). */
export function setJobRegistries(hosts: string[]): Promise<JobRegistriesDto> {
  return gatedCall("set_job_registries", { hosts });
}

/** One model server on the person's network a contained tool may reach. */
export interface ModelEndpointDto {
  /** Reached inside the container as `<name>.chappa`. */
  name: string;
  host: string;
  port: number;
  /** The class of address it was approved for. */
  class: "private" | "public";
}

/** A tool's model servers as stored, and whether the person's key covers
 *  them (an unapproved list reaches nothing). */
export interface ModelEndpointsDto {
  endpoints: ModelEndpointDto[];
  approved: boolean;
}

/** A model server as the person asks for it. */
export interface ModelServerAsk {
  name: string;
  host: string;
  port: number;
}

export function modelEndpoints(toolId: number): Promise<ModelEndpointsDto> {
  return call("model_endpoints", { toolId });
}

/** Changing the list (adding or removing) asks for the security key. */
export function setModelEndpoints(toolId: number, endpoints: ModelServerAsk[]): Promise<ModelEndpointsDto> {
  return gatedCall("set_model_endpoints", { toolId, endpoints });
}

/** The optional change reviewer's settings (Settings > Security). The API
 *  key itself never comes back to the window: only whether one is kept. */
export interface ChangeReviewerDto {
  enabled: boolean;
  baseUrl: string;
  model: string;
  /** The stored endpoint is covered by the person's key; an unapproved one
   *  reviews nothing. */
  approved: boolean;
  /** Requests go unencrypted (allowed on the local network only). */
  plainHttp: boolean;
  hasKey: boolean;
  /** The policy text to edit: the person's own when one is stored, else
   *  the default. */
  policy: string;
  /** No policy of the person's own is stored. */
  policyIsDefault: boolean;
  /** The stored policy of the person's own is approved with their key;
   *  when it is not, reviews use the shipped default. */
  policyApproved: boolean;
  defaultPolicy: string;
}

export type ReviewSeverity = "info" | "warn" | "high";

export interface ReviewConcernDto {
  file: string | null;
  line: number | null;
  severity: ReviewSeverity;
  why: string;
}

/** What of a change the reviewer did not see. */
export interface ReviewTruncationDto {
  shownLines: number;
  totalLines: number;
  omittedBytes: number;
  omittedFiles: number;
  contextCut: boolean;
}

export type NotReviewedReason =
  | "off"
  | "not-approved"
  | "not-configured"
  | "timeout"
  | "unreachable"
  | "http-error"
  | "refusal"
  | "invalid-output";

/** A review, or why there is none. "Not reviewed" is never a clean review. */
export type ReviewOutcomeDto =
  | {
      status: "reviewed";
      summary: string;
      concerns: ReviewConcernDto[];
      overall: "no-concerns" | "concerns" | "serious";
      droppedReferences: number;
      droppedConcerns: number;
      truncation: ReviewTruncationDto | null;
    }
  | {
      status: "not-reviewed";
      reason: NotReviewedReason;
      detail: string;
      truncation: ReviewTruncationDto | null;
    };

export function changeReviewer(): Promise<ChangeReviewerDto> {
  return call("change_reviewer");
}

/** Setting or changing the endpoint, or turning the reviewer on, asks for
 *  the security key (the diffs leave the computer for it). */
export function setChangeReviewer(enabled: boolean, baseUrl: string, model: string): Promise<ChangeReviewerDto> {
  return gatedCall("set_change_reviewer", { enabled, baseUrl, model });
}

/** Kept in the OS keychain for the endpoint's origin only. */
export function setChangeReviewerKey(key: string): Promise<ChangeReviewerDto> {
  return call("set_change_reviewer_key", { key });
}

export function clearChangeReviewerKey(): Promise<ChangeReviewerDto> {
  return call("clear_change_reviewer_key");
}

/** `null` returns to the default policy, which asks nothing; a policy of
 *  the person's own asks for the security key over exactly its text. */
export function setChangeReviewerPolicy(policy: string | null): Promise<ChangeReviewerDto> {
  return gatedCall("set_change_reviewer_policy", { policy });
}

/** A tiny canned change, reviewed by the stored endpoint. */
export function testChangeReviewer(): Promise<ReviewOutcomeDto> {
  return call("test_change_reviewer");
}

/** One job a component declares, as the stack view lists it. */
export interface StackJobDefDto {
  stack: string;
  component: string;
  job: string;
  engine: string;
  os: string;
  image: string;
  pinned: boolean;
  network: string;
  memoryMb: number | null;
  cpus: number | null;
  steps: number;
  /** Why it may not run, when the definition asks for too much. */
  refused?: string[];
}

export interface StackJobFileDto {
  path: string;
  bytes: number;
}

/** What a job's network let through. */
export interface StackJobNetworkLogDto {
  /** `host:port (connections)`. */
  reached: string[];
  /** One line per feed request. */
  feeds: string[];
  refused: string[];
}

/** How a job's restore ran. */
export interface StackJobRestoreDto {
  image: { name: string; pinned: boolean; id?: string; digests?: string[] };
  network: string;
  feeds?: string[];
  packagesAt: string;
  status: string;
  steps: { argv: string[]; exit?: number; timedOut: boolean; cancelled: boolean; millis: number }[];
  files: number;
  bytes: number;
  networkLog?: StackJobNetworkLogDto;
  notes?: string[];
  error?: string;
}

/** One job's record. */
export interface StackJobDto {
  id: string;
  projectId: number;
  stack: string;
  slot: number;
  instance: string;
  component: string;
  job: string;
  requester: { kind: "person" } | { kind: "agent"; processId: number; label?: string };
  reason?: string;
  status: string;
  queuedUtc: string;
  startedUtc?: string;
  endedUtc?: string;
  snapshot: { head?: string; patchHash: string; added: number; changed: number; deleted: number; files: number; bytes: number; notes?: string[] };
  image: { name: string; pinned: boolean; id?: string; digests?: string[] };
  engine: string;
  os: string;
  network: string;
  /** The private feeds it reached through the app. */
  feeds?: string[];
  caps: { memoryMb: number; cpus: number; pidsLimit: number; stepTimeoutsSecs: number[] };
  /** The restore that ran first, when the job has one. */
  restore?: StackJobRestoreDto;
  /** What its own network let through (`registries` only). */
  networkLog?: StackJobNetworkLogDto;
  steps: { argv: string[]; exit?: number; timedOut: boolean; cancelled: boolean; millis: number }[];
  reports: StackJobFileDto[];
  artifacts: StackJobFileDto[];
  notes?: string[];
  error?: string;
  /** 0 = running now, 1 = next … (while it waits or runs). */
  position?: number;
}

export interface StackJobsListDto {
  project: number;
  definitions: StackJobDefDto[];
  jobs: StackJobDto[];
  /** Why no job may run now (the definition is not trusted, …). */
  refusal: string | null;
}

export function stackJobsList(project: number): Promise<StackJobsListDto> {
  return call("stack_jobs_list", { project });
}

export function stackJobRun(args: { project: number; stack: string | null; slot: number | null; component: string; job: string; path: string | null }): Promise<{ id: string; position: number }> {
  return call("stack_job_run", args);
}

export function stackJobLog(id: string, offset: number): Promise<{ text: string; offset: number; done: boolean }> {
  return call("stack_job_log", { id, offset });
}

export function stackJobCancel(id: string): Promise<StackJobDto> {
  return call("stack_job_cancel", { id });
}

/** The folder a job's reports and artifacts were brought back to. */
export function stackJobFolder(id: string): Promise<string> {
  return call("stack_job_folder", { id });
}

/** Show that folder in the file manager. */
export function stackJobOpenFolder(id: string): Promise<void> {
  return call("stack_job_open_folder", { id });
}

/** Podman's state for contained tools (Settings ▸ Agents). */
export interface ContainedEngineStateDto {
  state: "ready" | "missing" | "error" | "no-machine" | "stopped" | "starting" | "rootful" | "unsupported";
  /** One sentence for the person. */
  say: string;
  /** The podman machine (Windows), when there is one. */
  machine: string | null;
  /** A stopped machine the app can start. */
  can_start: boolean;
}

export function containedEngineState(): Promise<ContainedEngineStateDto> {
  return call("contained_engine_state");
}

/** Starts the stopped machine the state names; answers the new state. */
export function startPodmanMachine(): Promise<ContainedEngineStateDto> {
  return call("start_podman_machine");
}

export async function gatedCall<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await call<T>(cmd, args);
  } catch (err) {
    const request = touchRequest(err);
    if (!request || !touchHandler) throw err;
    await touchHandler(request);
    return call<T>(cmd, args);
  }
}

export function gateStatus(): Promise<GateStatusDto> {
  return call("gate_status");
}

export function gateSetup(label: string, attachment: GateAttachment): Promise<GateStatusDto> {
  return call("gate_setup", { label, attachment });
}

export function gateAddKey(label: string, attachment: GateAttachment): Promise<GateStatusDto> {
  return call("gate_add_key", { label, attachment });
}

export function gateRemoveKey(id: string): Promise<GateStatusDto> {
  return call("gate_remove_key", { id });
}

export function gateSetSettings(
  touchWindowMinutes: number,
  requireSecurityKey: boolean,
  pinAlways: boolean,
): Promise<GateStatusDto> {
  return call("gate_set_settings", { touchWindowMinutes, requireSecurityKey, pinAlways });
}

export function gateDisable(): Promise<GateStatusDto> {
  return call("gate_disable");
}

/** Opens the system dialog for the waiting request `id`. */
export function gateApprove(id: string): Promise<void> {
  return call("gate_approve", { id });
}

export function gateDismiss(id: string): Promise<void> {
  return call("gate_dismiss", { id });
}

/** Cancels the open system dialog and a running hold. */
export function gateCancel(): Promise<void> {
  return call("gate_cancel");
}

export function gateCloseWindow(): Promise<void> {
  return call("gate_close_window");
}

/** `gate://changed`: the gate's state or its waiting list changed. */
export function onGateChanged(handler: () => void): Promise<UnlistenFn> {
  return listen("gate://changed", () => handler());
}

// --- The credential broker -------------------------------------------------------
//
// Agents and scripts reach outside services only through the broker: it holds
// the credentials (tokens in the OS keychain, CLI logins in a profile folder
// of its own) and runs a call only when the policy allows it, or when the
// person approves it. Everything below that comes from the broker or from the
// asking agent is drawn as text.

/** Which policy layer a service, a rule or a call's outcome comes from. */
export type BrokerServiceLayer = "baseline" | "personal";
export type BrokerCallLayer = "builtin" | "baseline" | "override" | "unknown";
export type BrokerTransport = "http" | "cli";
export type BrokerKind = "read" | "change" | "delete";
export type BrokerEffect = "allow" | "gate" | "deny";
/** "exact": this one call; "shape": calls of the same rule with its
 *  captures as wildcards. */
export type BrokerScope = "exact" | "shape";
export type BrokerDecision = "deny" | "once" | "window" | "always-allow" | "always-deny";

export interface BrokerServiceDto {
  /** Empty for the entry that stands for a project whose broker section
   *  cannot be used (its `problem` says why, `projects` names it). */
  name: string;
  layer: BrokerServiceLayer;
  /** The token itself never crosses the wire: only whether one is stored. */
  /** `networkHost`: the `host:port` on the person's network a plain-http
   *  base reaches (absent for https and for this computer); the token goes
   *  there only while `networkAllowed`. */
  http?: { base: string; tokenSet: boolean; networkHost?: string; networkAllowed?: boolean };
  /** `loggedIn` null: the broker cannot tell. */
  cli?: { program: string; loggedIn: boolean | null };
  /** Git fetch/push through the broker, for this host. */
  git?: { host: string };
  /** The service acts as a GitHub App. The private key itself never
   *  crosses the wire: only whether one is kept and its fingerprint. */
  githubApp?: BrokerGithubAppDto;
  /** The projects whose files declare it; empty for a personal one. */
  projects: string[];
  /** Why it is not used: a section that does not parse or is not trusted,
   *  or a personal service whose key approval does not verify. */
  problem?: string;
}

export interface BrokerGithubAppDto {
  host: string;
  /** "auto" or the installation id the project file names. */
  installation: string;
  /** The app the project file pins, if it does. */
  configAppId?: number;
  /** The app the imported key belongs to. */
  appId?: number;
  keySet: boolean;
  keyFingerprint?: string;
  /** The last successful test. */
  tested?: { appName?: string; accounts: string[]; installation: number; testedUtc: string };
}

/** What a test of a GitHub App found. Never a token. */
export interface BrokerGithubAppReport {
  appId: number;
  appName?: string;
  appSlug?: string;
  accounts: string[];
  installation: number;
  testedUtc: number;
}

export interface BrokerOverrideDto {
  id: string;
  service: string;
  effect: BrokerEffect;
  rule: string;
  say?: string;
  scope: BrokerScope;
  /** RFC 3339 UTC. */
  createdUtc: string;
  /** The ask it was made from ("always" in the approval window). */
  fromAsk?: string;
  /** False for an allow whose key approval does not verify: it counts for
   *  nothing. */
  active: boolean;
}

export interface BrokerStateDto {
  services: BrokerServiceDto[];
  overrides: BrokerOverrideDto[];
  options: BrokerOptions;
  /** An administrator turned the security-key gate off on this machine:
   *  approvals are a plain confirmation. */
  gateOff: boolean;
}

export interface BrokerActorDto {
  kind: "person" | "agent" | "source";
  label: string;
  project?: string;
}

export type BrokerExactDto = { argv: string[] } | { method: string; path: string };

/** A call waiting for the person. */
export interface BrokerPendingDto {
  id: string;
  service: string;
  transport: BrokerTransport;
  kind: BrokerKind;
  /** The plain sentence: the rule's `say:`, the app's catalog, or a guess. */
  say: string;
  /** Not in the policy: `say` is a best-effort reading. */
  guess: boolean;
  /** Delete, force, merge or admin: drawn with the warning tone. */
  highlight: boolean;
  layer: BrokerCallLayer;
  actor: BrokerActorDto;
  /** What the asking agent says about why. Unverified. */
  agentReason?: string;
  exact: BrokerExactDto;
  ageSecs: number;
  expiresSecs: number;
}

export interface BrokerPreviewDto {
  rule: string;
  say: string;
}

/** A refusal (a "touch required" request, a call no longer waiting, the
 *  window not in front) rejects with its text, like every gated command. */
export type BrokerDecideResult = { ok: true };

/** A personal service as Settings ▸ Credentials declares it. Rules come
 *  later, from "always" answers or a service pack. */
export interface BrokerServiceDef {
  name: string;
  http?: { base: string; auth?: "bearer" | "basic" | "header" | "token" };
  /** The service's rules, as `chappa.yml` writes them. */
  rules?: Array<{ allow?: string; gate?: string; deny?: string; say?: string }>;
  cli?: { program: string; login: string[] };
  git?: { host: string };
}

export interface BrokerAuditQuery {
  /** RFC 3339 UTC: only entries at or after it. */
  since?: string;
  service?: string;
  limit: number;
}

export interface BrokerAuditEntryDto {
  utc: string;
  actor: string;
  service: string;
  transport: BrokerTransport;
  rule: string;
  /** "one-time": an unknown call approved once; "window": a read under a
   *  rule approved for a while. */
  layer: BrokerCallLayer | "one-time" | "window";
  call: string;
  /** allowed | approved | denied | expired | failed */
  outcome: string;
  /** The exit code or HTTP status, when the call ran. */
  status: number | null;
  bytes: number;
}

export interface BrokerOptions {
  /** Ask once about calls the policy does not know (turning it on needs
   *  the key). */
  oneTimeUnknown: boolean;
  /** How long a call waits for the person before it is refused (1..60). */
  waitMinutes: number;
}

export type BrokerOptionName = keyof BrokerOptions;

export function brokerState(): Promise<BrokerStateDto> {
  return call("broker_state");
}

export function brokerPending(): Promise<BrokerPendingDto[]> {
  return call("broker_pending");
}

export function brokerPreviewAlways(id: string, scope: BrokerScope): Promise<BrokerPreviewDto> {
  return call("broker_preview_always", { id, scope });
}

/** Gated: a decision that needs the person's key asks for it through the
 *  gate (the person pressed the button in this window). */
export function brokerDecide(id: string, decision: BrokerDecision, scope?: BrokerScope): Promise<BrokerDecideResult> {
  return gatedCall("broker_decide", scope ? { id, decision, scope } : { id, decision });
}

export function brokerSetToken(service: string, token: string): Promise<void> {
  return gatedCall("broker_set_token", { service, token });
}

export function brokerClearToken(service: string): Promise<void> {
  return gatedCall("broker_clear_token", { service });
}

/** Let a service send its token over plain http to one exact host and port
 *  on the person's network (key-gated: it weakens a protection). */
/** Settings ▸ Sources ▸ Add source ▸ Test: the fixed reads of `kind`
 *  through the service, as the person; never a body back. */
export interface AddSourceTestReport {
  ok: boolean;
  user?: string;
  lines: string[];
}

export function addSourceTest(kind: string, service: string, repos: string[]): Promise<AddSourceTestReport> {
  return call("add_source_test", { kind, service, repos });
}

/** The Node on PATH can run the shipped sources: its version; rejects with
 *  what to install when it cannot. */
export function addSourceNodeCheck(): Promise<string> {
  return call("add_source_node_check");
}

export function brokerAllowPlainHttp(service: string, host: string): Promise<void> {
  return gatedCall("broker_allow_plain_http", { service, host });
}

/** Stop that; needs no key. */
export function brokerRemovePlainHttp(service: string): Promise<void> {
  return call("broker_remove_plain_http", { service });
}

/** Import a GitHub App's private key (the .pem text) and id for a service.
 *  A credential change: the gate asks for the security key. */
export function brokerSetGithubApp(service: string, appId: number, key: string): Promise<void> {
  return gatedCall("broker_set_github_app", { service, appId, key });
}

export function brokerClearGithubApp(service: string): Promise<void> {
  return gatedCall("broker_clear_github_app", { service });
}

/** Mints a token for the app and reports the app and where it is
 *  installed. Never the token. */
export function brokerTestGithubApp(service: string): Promise<BrokerGithubAppReport> {
  return call("broker_test_github_app", { service });
}

/** Opens a terminal pane running the service's CLI login with the broker's
 *  own profile; resolves with that terminal's id. */
export function brokerLogin(service: string): Promise<number> {
  return call("broker_login", { service });
}

export function brokerAddService(def: BrokerServiceDef): Promise<void> {
  return gatedCall("broker_add_service", { def });
}

export function brokerRemoveService(name: string): Promise<void> {
  return gatedCall("broker_remove_service", { name });
}

export function brokerRemoveOverride(id: string): Promise<void> {
  return gatedCall("broker_remove_override", { id });
}

export function brokerSetOption<K extends BrokerOptionName>(name: K, value: BrokerOptions[K]): Promise<void> {
  return gatedCall("broker_set_option", { name, value });
}

export function brokerAudit(query: BrokerAuditQuery): Promise<BrokerAuditEntryDto[]> {
  const args: Record<string, unknown> = { limit: query.limit };
  if (query.since !== undefined) args.since = query.since;
  if (query.service !== undefined) args.service = query.service;
  return call("broker_audit", args);
}

/** `broker-pending-changed`: a call started or stopped waiting. */
export function onBrokerPendingChanged(handler: () => void): Promise<UnlistenFn> {
  return listen("broker-pending-changed", () => handler());
}

// --- Review and push ---------------------------------------------------------------
//
// A contained agent cannot commit or push from its container. It asks the
// app (its ask waits in Needs you), the person reads the whole change on the
// review page and commits and pushes it as themselves, approving exactly that
// change and message with the security key; or refuses, or asks for changes
// with a note the agent reads.

/** One ask waiting for the person. Text from the agent and the clone is shown
 *  through `visibleText`. */
export interface PushReviewAskDto {
  id: string;
  processId: number;
  projectId: number | null;
  agent: string;
  branch: string;
  remote: string;
  message: string;
  /** The agent's own words, unverified. */
  reason: string | null;
  ageSecs: number;
}

/** One changed path. `added` / `deleted` are null for a binary file. */
export interface PushReviewFileDto {
  path: string;
  status: string;
  added: number | null;
  deleted: number | null;
  binary: boolean;
}

export interface PushReviewDto {
  reviewId: string;
  processId: number;
  agent: string;
  worktree: string;
  branch: string;
  remote: string;
  remoteName: string;
  base: string;
  /** The message the agent proposed ("" when it asked for nothing). */
  message: string;
  reason: string | null;
  files: PushReviewFileDto[];
  /** Changed paths that run on their own once the change lands (agent or
   *  editor auto-run settings and rules, CI workflows and actions). */
  autorun?: string[];
  /** Approving the push also trusts the agent files the change holds, for
   *  agents started in the worktree. */
  trustsAgentFiles?: boolean;
  /** The worktree's git config files that trust covers too, though the
   *  change does not hold them (credentials masked). */
  trustsGitFiles?: { file: string; text: string }[];
  patchLines: number;
  pageLines: number;
}

export interface PushReviewPageDto {
  page: number;
  pages: number;
  lines: string[];
}

export interface PushedDto {
  commit: string;
  branch: string;
  remoteUrl: string;
  /** What did not follow on this computer after the push. */
  notes: string[];
}

export function pushReviewWaiting(): Promise<PushReviewAskDto[]> {
  return call("push_review_waiting");
}

export function pushReviewOpen(termId: number): Promise<PushReviewDto> {
  return call("push_review_open", { termId });
}

export function pushReviewPage(reviewId: string, page: number): Promise<PushReviewPageDto> {
  return call("push_review_page", { reviewId, page });
}

export function pushReviewClose(reviewId: string): Promise<void> {
  return call("push_review_close", { reviewId });
}

/** Asks for the security key for exactly this change and message (gate
 *  permitting). */
export function pushReviewPush(reviewId: string, message: string): Promise<PushedDto> {
  return gatedCall("push_review_push", { reviewId, message });
}

export function pushReviewDecide(termId: number, decision: "refuse" | "changes", note: string): Promise<void> {
  return call("push_review_decide", { termId, decision, note });
}

// --- agent tools proposed by an agent ----------------------------------------

/** One proposal waiting for the person, as Needs you lists it. */
export interface ToolProposalAskDto {
  id: string;
  agent: string;
  processId: number | null;
  /** The proposed tools' names. */
  tools: string[];
  /** The agent's own words, unverified. */
  reason: string;
  ageSecs: number;
}

/** One field of a proposed tool, each value on a line of its own. */
export interface ToolProposalFieldDto {
  key: string;
  label: string;
  value: string[];
  /** For a change of a saved tool: what is stored now. */
  before: string[] | null;
}

export type ToolCalloutKind =
  | "new-program"
  | "bypass"
  | "agent-args"
  | "outside"
  | "network"
  | "secret"
  | "environment"
  | "hidden";

export interface ToolProposalItemDto {
  index: number;
  /** The saved tool it would replace; null for a new one. */
  base: AgentToolDto | null;
  /** The tool as it would be stored. */
  tool: AgentToolDto;
  included: boolean;
  /** The person changed it here. */
  edited: boolean;
  /** Why it cannot be saved as it is. */
  problem: string | null;
  callouts: { kind: ToolCalloutKind; text: string }[];
  fields: ToolProposalFieldDto[];
  /** What a proposal never sets, for the person to do after saving. */
  leftToDo: string[];
}

/** A proposal as its review page shows it. */
export interface ToolProposalDto {
  id: string;
  agent: string;
  processId: number | null;
  reason: string;
  items: ToolProposalItemDto[];
  /** Over everything above, computed by the app. */
  hash: string;
}

export interface SavedToolDto {
  id: number;
  name: string;
}

export function toolProposalsWaiting(): Promise<ToolProposalAskDto[]> {
  return call("tool_proposals_waiting");
}

export function toolProposalOpen(id: string): Promise<ToolProposalDto> {
  return call("tool_proposal_open", { id });
}

export function toolProposalEdit(id: string, index: number, tool: AgentToolDto): Promise<ToolProposalDto> {
  return call("tool_proposal_edit", { id, index, tool });
}

export function toolProposalInclude(id: string, index: number, included: boolean): Promise<ToolProposalDto> {
  return call("tool_proposal_include", { id, index, included });
}

/** Asks for the security key for exactly the page `hash` names (gate
 *  permitting). */
export function toolProposalSave(id: string, hash: string): Promise<SavedToolDto[]> {
  return gatedCall("tool_proposal_save", { id, hash });
}

export function toolProposalDecline(id: string, note: string): Promise<void> {
  return call("tool_proposal_decline", { id, note });
}

// --- automations: approval with the security key, agents' proposals ------------

/** How an automation in the person's store stands. */
export type AutomationStanding = "approved" | "changed" | "new" | "problem";

export interface AutomationListedDto {
  id: string;
  label: string | null;
  /** The store file it is defined in. */
  file: string;
  standing: AutomationStanding;
  problems: string[];
}

/** A document the approval screen draws: canonical bytes and their hash. */
export interface AutomationShownDto {
  bytes: string;
  hash: string;
}

export interface AutomationReviewDto {
  id: string;
  label: string | null;
  file: string;
  /** Exactly what Approve approves. */
  shown: AutomationShownDto;
  /** The previously approved version, for a change. */
  previous: AutomationShownDto | null;
  /** `shown` is the approved version already. */
  approved: boolean;
  /** Blocking: Approve is refused while any is here. */
  problems: string[];
  warnings: string[];
  roles: { role: string; tool: number | null }[];
  toolChoices: { id: number; name: string }[];
  proposal: { id: string; agent: string; reason: string; replacesUnapproved: boolean } | null;
}

export interface AutomationProposalAskDto {
  id: string;
  agent: string;
  automationId: string;
  label: string | null;
  /** The agent's own words, unverified. */
  reason: string;
  ageSecs: number;
}

/** The event the app emits when what waits for approval changes. */
export const AUTOMATIONS_CHANGED_EVENT = "automations-changed";

export function automationsList(): Promise<AutomationListedDto[]> {
  return call("automations_list");
}

export function automationReview(id: string): Promise<AutomationReviewDto> {
  return call("automation_review", { id });
}

/** Asks for the security key for exactly the document `hash` names. */
export function automationApprove(id: string, hash: string): Promise<void> {
  return gatedCall("automation_approve", { id, hash });
}

export function automationRevoke(id: string): Promise<void> {
  return call("automation_revoke", { id });
}

/** Automatic posting of one automation: off by default; on, the app posts
 *  and pushes what the automation's publishing steps drafted without
 *  asking, as the automation run, for exactly the document shown. */
export interface AutomationAutoPostDto {
  id: string;
  /** It stands for the document shown. */
  on: boolean;
  /** It was turned on for an earlier document, which no longer matches:
   *  everything waits for the person again. */
  changed: boolean;
  /** What turning it on covers, and its hash; null with `problem`. */
  shown: AutomationShownDto | null;
  problem: string | null;
}

export function automationAutoPost(id: string): Promise<AutomationAutoPostDto> {
  return call("automation_auto_post", { id });
}

/** Asks for the security key for exactly the document `hash` names. */
export function automationAutoPostOn(id: string, hash: string): Promise<void> {
  return gatedCall("automation_auto_post_on", { id, hash });
}

export function automationAutoPostOff(id: string): Promise<void> {
  return call("automation_auto_post_off", { id });
}

/** What posting a draft would do. */
export type AutomationDraftPreviewDto =
  | { kind: "write"; preview: { title: string; call: string; text: string; digest: string } }
  | {
      kind: "push";
      branch: string;
      remote: string;
      files: { path: string; status: string; added: number | null; deleted: number | null; binary: boolean }[];
      /** Why it would be refused (the remote's default branch). */
      refused: string | null;
    };

export function automationDraftEdit(id: number, title: string | null, body: string): Promise<void> {
  return call("automation_draft_edit", { id, title, body });
}

export function automationDraftDiscard(id: number): Promise<void> {
  return call("automation_draft_discard", { id });
}

export function automationDraftPreview(id: number): Promise<AutomationDraftPreviewDto> {
  return call("automation_draft_preview", { id });
}

/** Post a draft as the person: a forge write names the digest of the
 *  preview they confirmed; a push asks for the security key. */
export function automationDraftPost(id: number, digest: string | null, olderOk: boolean): Promise<string | null> {
  return gatedCall("automation_draft_post", { id, digest, olderOk });
}

export function automationDraftRerun(id: number): Promise<void> {
  return call("automation_draft_rerun", { id });
}

export function automationMapRole(role: string, tool: number | null): Promise<void> {
  return call("automation_map_role", { role, tool });
}

export function automationProposalsWaiting(): Promise<AutomationProposalAskDto[]> {
  return call("automation_proposals_waiting");
}

export function automationProposalOpen(id: string): Promise<AutomationReviewDto> {
  return call("automation_proposal_open", { id });
}

/** Asks for the security key for exactly the document `hash` names. */
export function automationProposalApprove(id: string, hash: string): Promise<void> {
  return gatedCall("automation_proposal_approve", { id, hash });
}

export function automationProposalDecline(id: string, note: string): Promise<void> {
  return call("automation_proposal_decline", { id, note });
}

// --- automation setup: roles and templates -----------------------------------

/** One role, as the setup screen maps it to an agent tool. */
export interface AutomationRoleRowDto {
  role: string;
  /** What it does, for the roles templates name. */
  about: string | null;
  tool: number | null;
  /** Why the mapping does not work now. */
  problem: string | null;
  /** The automations in the store that name it. */
  usedBy: string[];
}

/** A template on offer: shipped with the app, or from a trusted project. */
export interface AutomationTemplateDto {
  /** Where it comes from, as the app keys it. */
  from: string;
  fromLabel: string;
  id: string;
  version: number;
  label: string | null;
  description: string | null;
  roles: string[];
  /** Roles not mapped yet: a copy cannot be approved until they are. */
  unmapped: string[];
  /** It cannot be used while any is here. */
  problems: string[];
  /** The automations copied from it. */
  copies: string[];
  suggestedId: string;
}

/** An automation copied from a template. */
export interface AutomationCopyDto {
  id: string;
  label: string | null;
  fromLabel: string;
  template: string;
  /** The version copied (or last taken). */
  version: number;
  /** The template's version on offer now, or null when it is gone. */
  latest: number | null;
  /** A version to review is on offer. */
  update: boolean;
}

export interface AutomationSetupDto {
  roles: AutomationRoleRowDto[];
  toolChoices: { id: number; name: string }[];
  templates: AutomationTemplateDto[];
  /** Projects whose templates are not offered, and why. */
  held: { project: string; reason: string }[];
  copies: AutomationCopyDto[];
}

export function automationSetup(): Promise<AutomationSetupDto> {
  return call("automation_setup");
}

/** Copy a template into the store as automation `id`; inert until approved. */
export function automationTemplateUse(from: string, template: string, id: string): Promise<void> {
  return call("automation_template_use", { from, template, id });
}

/** Offer a template's new version for `id` as a proposal; its id. */
export function automationTemplateUpdate(id: string): Promise<string> {
  return call("automation_template_update", { id });
}

/** Keep `id` over its template's current version. */
export function automationTemplateKeep(id: string): Promise<void> {
  return call("automation_template_keep", { id });
}

// --- the app's MCP server (Settings ▸ MCP) ------------------------------------

export interface McpGroupDto {
  id: string;
  label: string;
  /** It cannot be switched off. */
  always: boolean;
  tools: { name: string; say: string }[];
}

export interface McpStatusDto {
  /** The server's program; null: found nowhere. */
  server: string | null;
  /** The control surface's address; null: it is down. */
  surface: string | null;
  groups: McpGroupDto[];
}

export interface McpTestDto {
  ok: boolean;
  say: string;
  tools: string[];
}

export type McpAct = "register" | "update" | "remove";

/** One agent CLI found on this computer. */
export interface McpOutsideRowDto {
  id: string;
  label: string;
  program: string;
  state: "none" | "current" | "outdated" | "unknown";
  say: string;
  /** What can be done, each with the exact commands it runs. */
  offers: { act: McpAct; commands: string[]; key: boolean }[];
  /** Lines to paste, for a CLI without a command of its own. */
  snippet: string | null;
  config: string;
}

export interface McpOutsideDto {
  rows: McpOutsideRowDto[];
  /** Lines most other clients read. */
  snippet: string | null;
  /** Why nothing can be registered here. */
  refusal: string | null;
}

export function mcpStatus(): Promise<McpStatusDto> {
  return call("mcp_status");
}

/** Starts the server and asks for its tools. */
export function mcpTest(): Promise<McpTestDto> {
  return call("mcp_test");
}

export function mcpOutside(): Promise<McpOutsideDto> {
  return call("mcp_outside");
}

/** Runs exactly the commands `shown`; registering and updating ask for the
 *  security key (gate permitting). */
export function mcpOutsideApply(id: string, act: McpAct, shown: string[]): Promise<McpOutsideRowDto> {
  return gatedCall("mcp_outside_apply", { id, act, shown });
}

/** What a spawn refused for untrusted agent settings begins with; the JSON
 *  after it is an `AgentFilesRefusalDto`. */
export const AGENT_FILES_REFUSAL = "agent-files-untrusted:";

export interface AgentFilesRefusalDto {
  folder: string;
  hash: string;
  agentStarted: boolean;
  message: string;
  /** A contained agent's launch: its prompt and trust read the folder as
   *  the agent's container sees it (the folders above it left out). */
  contained: boolean;
}

/** A folder's agent settings prompt and the hash a Trust answers with. */
export interface AgentFilesPromptDto {
  folder: string;
  hash: string;
  prompt: TrustPromptData;
  /** When the check ran out of time: the largest folders it saw. */
  largest?: AgentFilesLargeFolderDto[];
}

/** A folder the agent files check looked through before it ran out of time. */
export interface AgentFilesLargeFolderDto {
  path: string;
  entries: number;
  repository: boolean;
}

/** A folder an agent's spawn was refused in, waiting for the person. */
export interface AgentFilesAskDto {
  id: string;
  folder: string;
  processId: number;
  ageSecs: number;
  /** A contained agent's spawn (see `AgentFilesRefusalDto.contained`). */
  contained?: boolean;
}

export function agentFilesPrompt(folder: string, contained = false): Promise<AgentFilesPromptDto> {
  return call("agent_files_prompt", { folder, contained });
}

/** Trusts exactly `hash`, through the security key gate. */
export function confirmAgentFilesTrust(folder: string, hash: string, contained = false): Promise<void> {
  return gatedCall("confirm_agent_files_trust", { folder, hash, contained });
}

export function agentFilesWaiting(): Promise<AgentFilesAskDto[]> {
  return call("agent_files_waiting");
}

export function agentFilesDismiss(id: string): Promise<void> {
  return call("agent_files_dismiss", { id });
}

/** The exceptions to the agent files trust: each lets a kind of change
 *  start agents without asking. All off by default. */
export interface AgentFilesExemptionsDto {
  /** The permission lists of an untracked local agent settings file are
   *  left out. */
  untrackedLocalLists: boolean;
  /** A git config that only describes the repository is left out. */
  plainGitConfig: boolean;
}

export interface AgentFilesExemptionsStateDto {
  /** As stored. */
  stored: AgentFilesExemptionsDto;
  /** What counts: an exception only with the person's signed grant. */
  effective: AgentFilesExemptionsDto;
}

export function agentFilesExemptions(): Promise<AgentFilesExemptionsStateDto> {
  return call("agent_files_exemptions");
}

/** Turning an exception on asks for the security key (gate permitting);
 *  turning one off does not. */
export function setAgentFilesExemptions(exemptions: AgentFilesExemptionsDto): Promise<AgentFilesExemptionsStateDto> {
  return gatedCall("set_agent_files_exemptions", { exemptions });
}

/** How long the agent files check may look for instruction files.
 *  `budgetSecs` null: the built-in limit. */
export interface AgentFilesWalkSettingsDto {
  budgetSecs: number | null;
}

export interface AgentFilesWalkStateDto {
  stored: AgentFilesWalkSettingsDto;
  /** What counts: a stored limit only with the person's signed grant. */
  effective: AgentFilesWalkSettingsDto;
  defaultSecs: number;
}

export function agentFilesWalkSettings(): Promise<AgentFilesWalkStateDto> {
  return call("agent_files_walk_settings");
}

/** Any limit but the built-in one asks for the security key (gate
 *  permitting). */
export function setAgentFilesWalkSettings(settings: AgentFilesWalkSettingsDto): Promise<AgentFilesWalkStateDto> {
  return gatedCall("set_agent_files_walk_settings", { settings });
}

/** One host on the person's network whose plain http links open. */
export interface LanLinkDto {
  /** `host:port`, the port always written. */
  host: string;
  /** It counts only with the person's signed grant. */
  effective: boolean;
}

export function lanLinks(): Promise<LanLinkDto[]> {
  return call("lan_links");
}

/** Allow plain http links to exactly this host and port; asks for the
 *  security key (gate permitting). */
export function allowLanLink(host: string): Promise<LanLinkDto[]> {
  return gatedCall("allow_lan_link", { host });
}

/** Stop allowing it; asks nothing. */
export function removeLanLink(host: string): Promise<LanLinkDto[]> {
  return call("remove_lan_link", { host });
}

/** A running agent files check, as the backend reports it. */
export interface AgentFilesWalkEventDto {
  folder: string;
  entries: number;
  phase: "started" | "running" | "finished";
}

export const AGENT_FILES_WALK_EVENT = "agent-files-walk";

/** Cancel the running check of `folder`: the start waiting on it is refused. */
export function agentFilesCancelWalk(folder: string): Promise<boolean> {
  return call("agent_files_cancel_walk", { folder });
}

/** `agent-files-changed`: a folder started or stopped waiting. */
export function onAgentFilesChanged(handler: () => void): Promise<UnlistenFn> {
  return listen("agent-files-changed", () => handler());
}

// --- agent setup posture ----------------------------------------------------

/** One fact of a setup: known, or not known (which counts as unsafe). */
export type PostureFact<T> = { state: "known"; value: T } | { state: "unknown"; why: string };

export type PostureRunsAs =
  | { kind: "you" }
  | { kind: "account"; name: string }
  | { kind: "container"; name: string }
  | { kind: "contained"; readOnly: boolean };

export type PostureNetwork = { kind: "anywhere" } | { kind: "only"; hosts: string[] };

export type PostureWrites = { kind: "anywhere" } | { kind: "account"; name: string } | { kind: "worktree" } | { kind: "nothing" };

export interface PostureServer {
  name: string;
  kind: "mcp" | "plugin";
  /** The settings file that names it, relative to the start folder. */
  file: string;
  /** Its calls go through a proxy the app watches (none exists yet). */
  watched: boolean;
  pinned: PostureFact<boolean>;
}

/** What an agent started with one setup could do if hijacked. */
export interface AgentPostureDto {
  runsAs: PostureRunsAs;
  network: PostureFact<PostureNetwork>;
  writes: PostureFact<PostureWrites>;
  commands: PostureFact<{ withoutAsking: boolean; because: string[] }>;
  tools: PostureFact<PostureServer[]>;
  accountSettings: PostureFact<PostureServer[]>;
  onItsOwn: PostureFact<string[]>;
  credentials: { env: string[]; wholeEnvironment: boolean; broker: PostureFact<string[]> };
}

export type PostureUnsafe = "runs-as-you" | "network-anywhere" | "commands-without-asking";

/** An agent tool's card: its setup with the folder of its last start. */
export interface AgentPostureCardDto {
  tool: number;
  toolName: string;
  posture: AgentPostureDto;
  unsafeReasons: PostureUnsafe[];
  /** The folder the folder facts come from; null before its first start. */
  folder: string | null;
  startedAtMs: number | null;
}

/** A setup whose posture changed between two starts. */
export interface AgentPostureWarningDto {
  id: string;
  tool: number;
  toolName: string;
  folder: string;
  changes: string[];
  atMs: number;
}

export function agentPosture(toolId: number): Promise<AgentPostureCardDto> {
  return call("agent_posture", { toolId });
}

export function agentPostureWarnings(): Promise<AgentPostureWarningDto[]> {
  return call("agent_posture_warnings");
}

export function agentPostureDismiss(id: string): Promise<void> {
  return call("agent_posture_dismiss", { id });
}

/** `agent-posture-changed`: a start found its setup changed (the warning),
 *  or a warning was dismissed (null). */
export function onAgentPostureChanged(handler: (w: AgentPostureWarningDto | null) => void): Promise<UnlistenFn> {
  return listen<AgentPostureWarningDto | null>("agent-posture-changed", (e) => handler(e.payload ?? null));
}

/** `push-reviews-changed`: an ask started or stopped waiting. */
export function onPushReviewsChanged(handler: () => void): Promise<UnlistenFn> {
  return listen("push-reviews-changed", () => handler());
}

// --- Project environments ----------------------------------------------------

export interface EnvCommandDto {
  field: string;
  line: string;
}

export interface EnvNeedDto {
  name: string;
  /** Why the credential broker cannot serve it, null when it can. */
  problem: string | null;
}

export interface EnvHookDto {
  line: string;
  when: string | null;
  /** An agent prompt: shown, not run by the app. */
  agent: boolean;
}

export interface EnvVerifyDto {
  ok: boolean;
  atUtc: string;
  output: string;
}

export interface EnvDraftDto {
  id: number;
  title: string;
  /** The proposed description, as YAML. */
  body: string;
  createdUtc: string;
  /** Drafted against the description there is now. */
  current: boolean;
}

export interface EnvironmentDto {
  name: string;
  kind: "local" | "shared" | "ephemeral";
  origin: "file" | "overlay";
  description: string | null;
  commands: EnvCommandDto[];
  ports: number[];
  exclusive: boolean;
  needs: EnvNeedDto[];
  useGate: "none" | "person";
  staleAfter: string | null;
  verify: EnvHookDto | null;
  draft: EnvHookDto | null;
  derivedFrom: string[];
  status: "fresh" | "stale" | "needs-you" | "verifying";
  reasons: string[];
  needsYou: string[];
  verifiedUtc: string | null;
  renewedBy: string | null;
  lastVerify: EnvVerifyDto | null;
  verifying: boolean;
  heldBy: string[];
  drafts: EnvDraftDto[];
}

export interface EnvOverlayDto {
  path: string;
  exists: boolean;
  problem: string | null;
  trusted: boolean;
  hash: string | null;
  lines: string[];
  hooksRefusal: string | null;
}

export interface EnvironmentsDto {
  projectId: number;
  project: string;
  environments: EnvironmentDto[];
  problem: string | null;
  untrusted: string | null;
  hooksRefusal: string | null;
  overlay: EnvOverlayDto;
}

export interface EnvWaitingDto {
  projectId: number;
  project: string;
  environment: string | null;
  why: string;
  draftId: number | null;
}

export const PROJECT_ENVIRONMENTS_EVENT = "project-environments-changed";

export function projectEnvironments(id: number): Promise<EnvironmentsDto> {
  return call("project_environments", { id });
}

export function projectEnvironmentsWaiting(): Promise<EnvWaitingDto[]> {
  return call("project_environments_waiting");
}

export function projectEnvironmentVerify(id: number, name: string): Promise<void> {
  return call("project_environment_verify", { id, name });
}

export function projectEnvironmentMarkVerified(id: number, name: string): Promise<void> {
  return call("project_environment_mark_verified", { id, name });
}

/** Apply (true) or set aside (false) a drafted update. */
export function projectEnvironmentDraft(draftId: number, apply: boolean): Promise<void> {
  return call("project_environment_draft", { draftId, apply });
}

/** Trust the overlay as shown (its hash), with the security key. */
export function projectEnvironmentTrustOverlay(id: number, hash: string): Promise<void> {
  return gatedCall("project_environment_trust_overlay", { id, hash });
}

/** `project-environments-changed`: anything shown about environments changed. */
export function onProjectEnvironmentsChanged(handler: () => void): Promise<UnlistenFn> {
  return listen(PROJECT_ENVIRONMENTS_EVENT, () => handler());
}
