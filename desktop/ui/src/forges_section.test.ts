// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type { ForgeHostDto, ForgeHostRowDto } from "./forge_ipc";
import { ForgesSection, defaultApiBase, signInText, type ForgesApi } from "./forges_section";

const FLUSH = () => new Promise((r) => setTimeout(r, 0));

function fakeApi(rows: ForgeHostRowDto[]): ForgesApi & { saved: ForgeHostDto[]; tokens: string[] } {
  const saved: ForgeHostDto[] = [];
  const tokens: string[] = [];
  return {
    saved,
    tokens,
    hosts: vi.fn(async () => rows.map((r) => ({ ...r }))),
    save: vi.fn(async (h: ForgeHostDto) => void saved.push(h)),
    remove: vi.fn(async () => undefined),
    setToken: vi.fn(async (_k, _h, t: string) => {
      tokens.push(t);
      rows[0].tokenKept = true;
    }),
    clearToken: vi.fn(async () => undefined),
    test: vi.fn(async () => ({ who: "octocat", host: "github.com" })),
  };
}

const github = (over: Partial<ForgeHostRowDto> = {}): ForgeHostRowDto => ({
  kind: "github",
  host: "github.com",
  apiBase: "https://api.github.com",
  signIn: "token",
  organization: null,
  tokenKept: false,
  ...over,
});

describe("Settings: forges", () => {
  it("fills the API base for a host", () => {
    expect(defaultApiBase("github", "github.com")).toBe("https://api.github.com");
    expect(defaultApiBase("github", "git.example.com")).toBe("https://git.example.com/api/v3");
    expect(defaultApiBase("ado", "dev.azure.com")).toBe("https://dev.azure.com");
    expect(signInText(github({ tokenKept: true }))).toBe("Personal access token: set");
    expect(signInText(github({ signIn: "cli" }))).toBe("Command-line login (gh / az)");
  });

  it("a token field is write-only: handed over, emptied, and never shown back", async () => {
    const api = fakeApi([github()]);
    const s = new ForgesSection({ api });
    document.body.appendChild(s.element);
    await s.refresh();
    const field = s.element.querySelector<HTMLInputElement>('[data-action="forgeToken"]')!;
    expect(field.type).toBe("password");
    field.value = "ghp_secret_value";
    s.element.querySelector<HTMLButtonElement>('[data-action="forgeKeepToken"]')!.click();
    expect(field.value).toBe("");
    await FLUSH();
    await FLUSH();
    expect(api.tokens).toEqual(["ghp_secret_value"]);
    expect(s.element.querySelector('[data-role="signInState"]')?.textContent).toBe("Personal access token: set");
    const fresh = s.element.querySelector<HTMLInputElement>('[data-action="forgeToken"]')!;
    expect(fresh.value).toBe("");
    expect(s.element.textContent).not.toContain("ghp_secret_value");
  });

  it("adds a host with its API base filled in, and tests a sign-in", async () => {
    const api = fakeApi([github({ signIn: "cli" })]);
    const s = new ForgesSection({ api });
    await s.refresh();
    s.element.querySelector<HTMLInputElement>('[data-action="forgeAddHost"]')!.value = "Git.Example.com";
    s.element.querySelector<HTMLButtonElement>('[data-action="forgeAdd"]')!.click();
    await FLUSH();
    expect(api.saved).toEqual([{ kind: "github", host: "git.example.com", apiBase: "https://git.example.com/api/v3", signIn: "cli", organization: null }]);
    s.element.querySelector<HTMLButtonElement>('[data-action="forgeTest"]')!.click();
    await FLUSH();
    expect(s.element.querySelector('[data-role="testResult"]')?.textContent).toBe("Signed in to github.com as octocat.");
  });

  it("shows why a save was refused", async () => {
    const api = fakeApi([github({ signIn: "cli" })]);
    api.save = vi.fn(async () => Promise.reject("The API base must be on the host itself."));
    const s = new ForgesSection({ api });
    await s.refresh();
    s.element.querySelector<HTMLInputElement>('[data-action="forgeAddHost"]')!.value = "example.com";
    s.element.querySelector<HTMLButtonElement>('[data-action="forgeAdd"]')!.click();
    await FLUSH();
    await FLUSH();
    expect(s.element.querySelector('[data-role="forgeStatus"]')?.textContent).toBe("The API base must be on the host itself.");
  });
});
