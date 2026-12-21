// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type * as ipc from "./ipc";
import { LanLinksSettings } from "./lan_links_settings";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

describe("links on your network", () => {
  it("a network host stored without the key's approval is shown as opening nothing", async () => {
    const view = new LanLinksSettings({
      get: async () => [
        { host: "192.168.1.20:3000", effective: true },
        { host: "192.168.1.20:8080", effective: false },
      ],
      allow: async () => [],
      remove: async () => [],
    });
    expect(view.element.querySelectorAll("[data-host]")).toHaveLength(0);
    expect(view.element.textContent).toContain("anyone on that network can read or change what is shown");
    await view.refresh();
    const states = [...view.element.querySelectorAll('[data-role="lanLinkState"]')].map((e) => e.textContent);
    expect(states).toEqual([
      "Plain http links open, unencrypted.",
      "Not approved with your security key, so its links do not open.",
    ]);
  });

  it("adds and removes one host, and shows why one was refused", async () => {
    let hosts: ipc.LanLinkDto[] = [];
    const asked: string[] = [];
    const view = new LanLinksSettings({
      get: async () => hosts,
      allow: async (host) => {
        asked.push(host);
        if (host.startsWith("192.0.2.")) throw new Error("only a server on a private network can be allowed");
        return (hosts = [{ host, effective: true }]);
      },
      remove: async (host) => (hosts = hosts.filter((h) => h.host !== host)),
    });
    const input = view.element.querySelector<HTMLInputElement>('[data-role="lanLinkHost"]')!;
    const add = view.element.querySelector<HTMLButtonElement>('[data-action="allowLanLink"]')!;
    const note = view.element.querySelector<HTMLElement>('[data-role="lanLinksNote"]')!;
    add.click();
    await FLUSH();
    expect(asked).toEqual([]);
    input.value = "192.0.2.7:80";
    add.click();
    await FLUSH();
    expect(note.textContent).toContain("private network");
    expect(input.value).toBe("192.0.2.7:80");
    input.value = " 192.168.1.20:3000 ";
    add.click();
    await FLUSH();
    expect(asked).toEqual(["192.0.2.7:80", "192.168.1.20:3000"]);
    expect(note.textContent).toBe("");
    expect(input.value).toBe("");
    view.element.querySelector<HTMLButtonElement>('[data-host="192.168.1.20:3000"] [data-action="removeLanLink"]')!.click();
    await FLUSH();
    expect(view.element.querySelectorAll("[data-host]")).toHaveLength(0);
  });
});
