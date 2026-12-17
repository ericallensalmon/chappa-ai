// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { FakeBroker, fakeState } from "./broker_fake";
import { CredentialsSection, appIdProblem, githubAppText } from "./credentials_section";
import type * as ipc from "./ipc";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const KEY_TEXT = "pasted-app-key-text-0123456789";

function appState(app: Partial<ipc.BrokerGithubAppDto> = {}): ipc.BrokerStateDto {
  return fakeState({
    services: [
      {
        name: "github",
        layer: "baseline",
        cli: { program: "gh", loggedIn: false },
        githubApp: { host: "github.com", installation: "auto", keySet: false, ...app },
        projects: ["chappa-ai"],
      },
    ],
  });
}

async function mounted(
  api: FakeBroker,
  confirm: (message: string, okLabel: string) => Promise<boolean> = async () => true,
): Promise<CredentialsSection> {
  const section = new CredentialsSection({ api, confirm, now: () => 0 });
  document.body.appendChild(section.element);
  section.activate();
  await FLUSH();
  await FLUSH();
  return section;
}

function within<T extends HTMLElement = HTMLElement>(root: ParentNode, sel: string): T {
  return root.querySelector<T>(sel)!;
}

function row(): HTMLElement {
  return within(document, `[data-role=brokerService][data-service="github"]`);
}

function status(): string {
  return within(document, "[data-role=brokerStatus]").textContent ?? "";
}

afterEach(() => {
  document.body.replaceChildren();
});

describe("Settings ▸ Credentials: a GitHub App", () => {
  it("a GitHub App key is write-only: the field is emptied when sent, the key never reaches the page, and the app id goes with it", async () => {
    const api = new FakeBroker(appState());
    const section = await mounted(api);
    expect(within(row(), "[data-role=brokerGithubAppState]").textContent).toBe("GitHub App: no key imported");
    // The program needs no login of its own.
    expect(within(row(), "[data-role=brokerLoginState]").textContent).toContain("not needed");
    expect(row().querySelector("[data-action=brokerLogin]")).toBeNull();
    const id = within<HTMLInputElement>(row(), "[data-role=brokerGithubAppId]");
    const key = within<HTMLInputElement>(row(), "[data-role=brokerGithubAppKey]");
    expect(key.type).toBe("password");
    expect(key.value).toBe("");
    id.value = "42";
    key.value = KEY_TEXT;
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppImport]").click();
    expect(key.value).toBe("");
    await FLUSH();
    await FLUSH();
    expect(api.called("setGithubApp")).toEqual([{ cmd: "setGithubApp", args: ["github", 42, KEY_TEXT] }]);
    expect(within(row(), "[data-role=brokerGithubAppState]").textContent).toBe(
      "GitHub App: app 42 (key 0011223344556677), not tested yet",
    );
    expect(within<HTMLInputElement>(row(), "[data-role=brokerGithubAppKey]").value).toBe("");
    expect(section.element.outerHTML).not.toContain(KEY_TEXT);
    expect(within(row(), "[data-action=brokerGithubAppImport]").textContent).toBe("Replace key");
  });

  it("an app id that is not a number, or no key, sends nothing", async () => {
    const api = new FakeBroker(appState());
    await mounted(api);
    const id = within<HTMLInputElement>(row(), "[data-role=brokerGithubAppId]");
    const key = within<HTMLInputElement>(row(), "[data-role=brokerGithubAppKey]");
    id.value = "my-app";
    key.value = KEY_TEXT;
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppImport]").click();
    await FLUSH();
    expect(key.value).toBe("");
    expect(status()).toContain("App ID");
    id.value = "42";
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppImport]").click();
    await FLUSH();
    expect(api.called("setGithubApp")).toEqual([]);
    expect(appIdProblem("42")).toBeNull();
    for (const bad of ["", "0", "-3", "4.2", "1e3", "042"]) expect(appIdProblem(bad), bad).not.toBeNull();
  });

  it("Test reports the app and where it is installed, never a token, and the row then says it", async () => {
    const api = new FakeBroker(appState({ keySet: true, appId: 42, keyFingerprint: "0011223344556677" }));
    await mounted(api);
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppTest]").click();
    await FLUSH();
    await FLUSH();
    await FLUSH();
    expect(api.called("testGithubApp")).toEqual([{ cmd: "testGithubApp", args: ["github"] }]);
    expect(status()).toContain("Test passed: Test Bot, installed on octo");
    expect(within(row(), "[data-role=brokerGithubAppState]").textContent).toBe("GitHub App: Test Bot, installed on octo");
    // A refusal is shown as it came.
    api.appReport = () => {
      throw new Error("GitHub did not accept the app's signed request");
    };
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppTest]").click();
    await FLUSH();
    await FLUSH();
    expect(status()).toContain("Test failed: GitHub did not accept");
  });

  it("removing a GitHub App key asks first and does nothing when cancelled", async () => {
    const api = new FakeBroker(appState({ keySet: true, appId: 42 }));
    let answer = false;
    const asked: string[] = [];
    await mounted(api, async (message) => {
      asked.push(message);
      return answer;
    });
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppRemove]").click();
    await FLUSH();
    expect(asked[0]).toContain("Remove the GitHub App key of github");
    expect(api.called("clearGithubApp")).toEqual([]);
    answer = true;
    within<HTMLButtonElement>(row(), "[data-action=brokerGithubAppRemove]").click();
    await FLUSH();
    await FLUSH();
    expect(api.called("clearGithubApp")).toEqual([{ cmd: "clearGithubApp", args: ["github"] }]);
    expect(within(row(), "[data-role=brokerGithubAppState]").textContent).toBe("GitHub App: no key imported");
    expect(row().querySelector("[data-action=brokerGithubAppTest]")).toBeNull();
  });

  it("a key for another app than the project file names is shown as refusing calls", async () => {
    await mounted(new FakeBroker(appState({ keySet: true, appId: 42, configAppId: 99 })));
    expect(within(row(), "[data-role=brokerGithubAppMismatch]").textContent).toContain("names app 99");
    expect(within<HTMLInputElement>(row(), "[data-role=brokerGithubAppId]").value).toBe("42");
  });

  it("the app's state reads from what the broker says, as text", () => {
    expect(githubAppText({ host: "github.com", installation: "auto", keySet: false })).toBe(
      "GitHub App: no key imported",
    );
    expect(
      githubAppText({
        host: "github.com",
        installation: "auto",
        keySet: true,
        appId: 42,
        tested: { appName: "<b>bot</b>", accounts: ["a", "b"], installation: 7, testedUtc: "2027-01-01T00:00:00Z" },
      }),
    ).toBe("GitHub App: <b>bot</b>, installed on a, b");
  });
});
