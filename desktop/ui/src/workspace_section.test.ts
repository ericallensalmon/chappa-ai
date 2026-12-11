// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type { FileProblemDto, WorkspaceCommandDto, WorkspaceFileStatusDto } from "./ipc";
import {
  WorkspaceSection,
  fileStateLine,
  isWorkspaceFileClash,
  renameText,
  scanConfigLine,
  statusProblem,
  type WorkspaceSettingsApi,
} from "./workspace_section";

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
    rename: vi.fn(async () => {
      current = {
        ...current,
        path: "/w/chappa.workspace.yml",
        setting: "/w/chappa.workspace.yml",
        trusted: false,
        renameOffer: false,
      };
      return current;
    }),
    confirmRename: vi.fn(async (_path: string) => true),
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
    expect(fileStateLine({ ...UNTRUSTED, error: "bad key" })).toBe("Not loaded.");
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
    expect(api.confirmTrust).toHaveBeenCalledWith(UNTRUSTED.prompt, UNTRUSTED.trustHash);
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
    expect(text).toContain("any of them changed after you trusted the file starts nothing until you review it again");
  });

  it("shows a file that is not loaded as an error with its meaning, the fix, the line and Open file", async () => {
    const problem: FileProblemDto = {
      kind: "workspace",
      file: "/w/team.yml",
      message: "team.yml: a workspace file holds only name, processes, secretScan, stacks; `icon` is not allowed here",
      hint: "`icon` belongs in a project's chappa.yml, not in a workspace file: move it there or remove it.",
      key: "icon",
      line: 5,
      contentHash: "c1",
    };
    const api = { ...fakeApi({ ...UNTRUSTED, error: problem.message, problem, trustHash: null, prompt: null }), openFile: vi.fn() };
    const s = new WorkspaceSection(api);
    await FLUSH();
    const block = s.element.querySelector<HTMLElement>(".chappa-file-problem")!;
    expect(block).not.toBeNull();
    expect(block.getAttribute("role")).toBe("alert");
    expect(block.style.cssText).toContain("var(--ui-danger-bg)");
    expect(block.querySelector('[data-role="problemTitle"]')?.textContent).toBe(
      "This file is not loaded: nothing from it runs until it is fixed.",
    );
    expect(block.querySelector('[data-role="problemHint"]')?.textContent).toContain("belongs in a project's chappa.yml");
    expect(block.querySelector('[data-role="problemWhere"]')?.textContent).toContain("/w/team.yml:5");
    block.querySelector<HTMLButtonElement>('[data-action="openProblemFile"]')!.click();
    expect(api.openFile).toHaveBeenCalledWith(problem);
    // No muted state line restating it, and no trust button for a file that does not load.
    expect(s.element.querySelector('[data-role="workspaceState"]')).toBeNull();
    expect(action(s, "trustWorkspaceFile")).toBeNull();
  });

  it("an old answer with only the reason still shows the error block", async () => {
    const s = new WorkspaceSection(fakeApi({ ...UNTRUSTED, error: "team.yml: bad", trustHash: null, prompt: null }));
    await FLUSH();
    expect(statusProblem({ ...UNTRUSTED, error: "team.yml: bad" })?.message).toBe("team.yml: bad");
    expect(statusProblem(UNTRUSTED)).toBeNull();
    expect(statusProblem(undefined)).toBeNull();
    expect(s.element.querySelector(".chappa-file-problem")?.textContent).toContain("team.yml: bad");
    expect(s.element.querySelector('[data-action="openProblemFile"]')).toBeNull();
  });

  it("says where the file's gitleaks config applies and whether it is used", async () => {
    const used = { ...UNTRUSTED, trusted: true, scanConfig: { rel: "tools/g.toml", path: "/w/tools/g.toml", state: "used" as const, reason: null } };
    expect(scanConfigLine(used)).toContain("used by the stack runner this file starts");
    expect(scanConfigLine({ ...used, scanConfig: { ...used.scanConfig, state: "not-trusted" } })).toContain("not used until you trust the file");
    expect(scanConfigLine({ ...used, scanConfig: { ...used.scanConfig, state: "not-used", reason: "it must keep gitleaks' default rules" } })).toContain(
      "not used: it must keep gitleaks' default rules",
    );
    expect(scanConfigLine(UNTRUSTED)).toBeNull();
    const s = new WorkspaceSection(fakeApi(used));
    await FLUSH();
    expect(s.element.querySelector('[data-role="workspaceScanConfig"]')?.textContent).toContain("secretScan.config: tools/g.toml");
  });

  it("offers to rename a file still named chappa.yml, and renames only after the confirm", async () => {
    const legacy = { ...UNTRUSTED, path: "/w/chappa.yml", setting: "/w/chappa.yml", trusted: true, renameOffer: true };
    const api = fakeApi(legacy);
    const s = new WorkspaceSection(api);
    await FLUSH();
    expect(s.element.querySelector('[data-role="workspaceRenameOffer"]')?.textContent).toContain(
      "keeps its folder from being a project",
    );
    const button = action(s, "renameWorkspaceFile")!;
    expect(button.textContent).toBe("Rename to chappa.workspace.yml…");
    api.confirmRename.mockResolvedValueOnce(false);
    button.click();
    await FLUSH();
    expect(api.confirmRename).toHaveBeenCalledWith("/w/chappa.yml");
    expect(api.rename).not.toHaveBeenCalled();
    action(s, "renameWorkspaceFile")!.click();
    await FLUSH();
    expect(api.rename).toHaveBeenCalledTimes(1);
    expect(api.changed).toHaveBeenCalledWith([]);
    // The renamed file is not trusted yet and offers no second rename.
    expect(s.element.querySelector('[data-role="workspacePath"]')?.textContent).toBe("/w/chappa.workspace.yml");
    expect(action(s, "renameWorkspaceFile")).toBeNull();
    expect(s.element.querySelector('[data-role="workspaceRenameOffer"]')).toBeNull();
    expect(action(s, "trustWorkspaceFile")).not.toBeNull();
  });

  it("a file under its own name offers no rename", async () => {
    const s = new WorkspaceSection(fakeApi({ ...UNTRUSTED, renameOffer: false }));
    await FLUSH();
    expect(action(s, "renameWorkspaceFile")).toBeNull();
    // An older answer without the flag offers none either.
    const old = new WorkspaceSection(fakeApi(UNTRUSTED));
    await FLUSH();
    expect(action(old, "renameWorkspaceFile")).toBeNull();
  });

  it("recognises the add-project clash and says what the rename does", () => {
    const clash = "this folder's chappa.yml is the linked workspace file (/w/chappa.yml); rename it";
    expect(isWorkspaceFileClash(clash)).toBe(true);
    expect(isWorkspaceFileClash(new Error(clash))).toBe(true);
    expect(isWorkspaceFileClash("a project named x already exists")).toBe(false);
    const text = renameText("/w/chappa.yml");
    expect(text).toContain("Rename the workspace file /w/chappa.yml to chappa.workspace.yml?");
    expect(text).toContain("chappa.stack.yml");
    expect(text).toContain("nothing in it starts until you review and trust it");
  });

  it("suggests the workspace file's own name for a new file", async () => {
    const s = new WorkspaceSection(fakeApi(NONE));
    await FLUSH();
    expect(s.element.textContent).toContain("Name a new one chappa.workspace.yml");
  });
});
