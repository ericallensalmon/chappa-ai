// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type { WorkspaceCommandDto, WorkspaceFileStatusDto } from "./ipc";
import { WorkspaceSection, fileStateLine, type WorkspaceSettingsApi } from "./workspace_section";

const FLUSH = async (): Promise<void> => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

const NONE: WorkspaceFileStatusDto = {
  setting: null,
  path: null,
  name: null,
  error: null,
  trusted: false,
  trustHash: null,
  prompt: null,
  clashes: [],
};

const UNTRUSTED: WorkspaceFileStatusDto = {
  setting: "/w/team.yml",
  path: "/w/team.yml",
  name: "team",
  error: null,
  trusted: false,
  trustHash: "h1",
  prompt: {
    kind: "workspace",
    root: "/w",
    commands: [{ key: "feed", name: "feed", runs: "auto", shell: "node feed.mjs", source: true }],
    previous: { state: "first" },
  },
  clashes: [],
};

function row(name: string, group: "app" | "file", over: Partial<WorkspaceCommandDto> = {}): WorkspaceCommandDto {
  return {
    name,
    command: `run ${name}`,
    status: "stopped",
    autoStart: true,
    autoRestart: false,
    restartWhenChanged: [],
    termId: null,
    exitCode: null,
    workingDir: null,
    env: {},
    group,
    ...over,
  };
}

function fakeApi(status: WorkspaceFileStatusDto, rows: WorkspaceCommandDto[] = []) {
  let current = status;
  const api = {
    status: vi.fn(async () => current),
    rows: vi.fn(async () => rows),
    pick: vi.fn(async (): Promise<string | null> => "/w/team.yml"),
    link: vi.fn(async (path: string) => {
      current = { ...UNTRUSTED, path, setting: path };
      return current;
    }),
    unlink: vi.fn(async () => {
      current = NONE;
    }),
    trust: vi.fn(async () => {
      current = { ...current, trusted: true, prompt: null };
      return { start: ["feed"], rows };
    }),
    confirmTrust: vi.fn(async () => true),
    confirmUnlink: vi.fn(async () => true),
    changed: vi.fn(async (_start: string[]) => {}),
  } satisfies WorkspaceSettingsApi;
  return api;
}

const action = (s: WorkspaceSection, name: string): HTMLButtonElement | null =>
  s.element.querySelector<HTMLButtonElement>(`[data-action="${name}"]`);

describe("Workspace settings section", () => {
  it("says what an untrusted file does and does not do", () => {
    expect(fileStateLine(NONE)).toBe("No workspace file is linked.");
    expect(fileStateLine(UNTRUSTED)).toMatch(/nothing in it starts/);
    expect(fileStateLine({ ...UNTRUSTED, trusted: true })).toMatch(/start at launch/);
    expect(fileStateLine({ ...UNTRUSTED, error: "bad key" })).toBe("Not loaded: bad key");
  });

  it("chooses a file, links it and tells the app", async () => {
    const api = fakeApi(NONE);
    const s = new WorkspaceSection(api);
    await FLUSH();
    expect(action(s, "unlinkWorkspaceFile")).toBeNull();
    action(s, "chooseWorkspaceFile")!.click();
    await FLUSH();
    expect(api.link).toHaveBeenCalledWith("/w/team.yml");
    expect(api.changed).toHaveBeenCalledWith([]);
    expect(s.element.querySelector('[data-role="workspacePath"]')?.textContent).toBe("/w/team.yml");
    expect(action(s, "trustWorkspaceFile")).not.toBeNull();
  });

  it("a cancelled pick links nothing", async () => {
    const api = fakeApi(NONE);
    api.pick.mockResolvedValue(null);
    const s = new WorkspaceSection(api);
    await FLUSH();
    action(s, "chooseWorkspaceFile")!.click();
    await FLUSH();
    expect(api.link).not.toHaveBeenCalled();
  });

  it("trusts only after the prompt and starts what the answer names", async () => {
    const api = fakeApi(UNTRUSTED);
    const s = new WorkspaceSection(api);
    await FLUSH();
    api.confirmTrust.mockResolvedValueOnce(false);
    action(s, "trustWorkspaceFile")!.click();
    await FLUSH();
    expect(api.confirmTrust).toHaveBeenCalledWith(UNTRUSTED.prompt);
    expect(api.trust).not.toHaveBeenCalled();
    action(s, "trustWorkspaceFile")!.click();
    await FLUSH();
    expect(api.trust).toHaveBeenCalledWith("h1");
    expect(api.changed).toHaveBeenCalledWith(["feed"]);
    expect(action(s, "trustWorkspaceFile")).toBeNull();
  });

  it("unlinks only after the confirm", async () => {
    const api = fakeApi(UNTRUSTED);
    const s = new WorkspaceSection(api);
    await FLUSH();
    api.confirmUnlink.mockResolvedValueOnce(false);
    action(s, "unlinkWorkspaceFile")!.click();
    await FLUSH();
    expect(api.unlink).not.toHaveBeenCalled();
    action(s, "unlinkWorkspaceFile")!.click();
    await FLUSH();
    expect(api.confirmUnlink).toHaveBeenCalledWith("/w/team.yml");
    expect(api.unlink).toHaveBeenCalled();
    expect(s.element.querySelector('[data-role="workspacePath"]')?.textContent).toBe("None");
  });

  it("lists the file's commands and the app-only ones in their own groups, with why one cannot run", async () => {
    const api = fakeApi({ ...UNTRUSTED, trusted: true, clashes: ["dup"] }, [
      row("feed", "file", { source: true }),
      row("out", "file", { problem: "working_dir leaves the folder" }),
      row("build", "app"),
    ]);
    const s = new WorkspaceSection(api);
    await FLUSH();
    const names = [...s.element.querySelectorAll<HTMLElement>("[data-command]")].map((r) => r.dataset.command);
    expect(names).toEqual(["feed", "out", "build"]);
    const text = s.element.textContent ?? "";
    expect(text).toContain("cannot run: working_dir leaves the folder");
    expect(text).toContain("Not run: dup");
    expect(text).toContain("a script changed after you trusted the file starts nothing until you review it again");
  });
});
