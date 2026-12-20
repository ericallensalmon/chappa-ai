// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { ChannelSection, type ChannelApi } from "./channel_section";
import type { ChannelInfo } from "./ipc";

const FLUSH = async (): Promise<void> => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};

function info(over: Partial<ChannelInfo>): ChannelInfo {
  return {
    channel: "test",
    stateFolder: "/state/test",
    installedFolder: "/state/installed",
    canSplit: true,
    splitPending: false,
    ...over,
  };
}

async function mount(i: ChannelInfo, split: ChannelApi["split"] = () => Promise.reject(new Error("no"))) {
  const calls: string[] = [];
  const api: ChannelApi = {
    info: () => Promise.resolve(i),
    split: () => {
      calls.push("split");
      return split();
    },
  };
  const s = new ChannelSection((el) => document.body.appendChild(el), api);
  await FLUSH();
  return { s, calls };
}

describe("Channel section", () => {
  it("adds nothing where the app does not answer", async () => {
    let placed = false;
    new ChannelSection(() => (placed = true), { info: () => Promise.reject(new Error("no app")), split: () => Promise.reject(new Error("x")) });
    await FLUSH();
    expect(placed).toBe(false);
  });

  it("the installed app shows its channel and offers no copy", async () => {
    const { s } = await mount(info({ channel: "installed", stateFolder: null, canSplit: false }));
    expect(s.element.isConnected).toBe(true);
    expect(s.element.querySelector('[data-role="channel"]')!.textContent).toBe("Installed app");
    expect(s.element.querySelector('[data-action="splitTestState"]')).toBeNull();
  });

  it("a test build outside its own folder offers no copy", async () => {
    const { s } = await mount(info({ canSplit: false }));
    expect(s.element.querySelector('[data-role="channel"]')!.textContent).toBe("Test build");
    expect(s.element.querySelector('[data-action="splitTestState"]')).toBeNull();
  });

  it("start test from my settings goes through the gated command and says what happens next", async () => {
    const { s, calls } = await mount(info({}), () =>
      Promise.resolve({ files: 12, skipped: [], info: info({ splitPending: true }) }),
    );
    s.element.querySelector<HTMLButtonElement>('[data-action="splitTestState"]')!.click();
    await FLUSH();
    expect(calls).toEqual(["split"]);
    expect(s.element.querySelector('[data-role="splitNote"]')!.textContent).toMatch(/Copied 12 files.*Restart/);
  });

  it("a refused copy shows the reason", async () => {
    const { s } = await mount(info({}), () => Promise.reject(new Error("touch-required: cancelled")));
    s.element.querySelector<HTMLButtonElement>('[data-action="splitTestState"]')!.click();
    await FLUSH();
    expect(s.element.querySelector('[data-role="splitNote"]')!.textContent).toContain("cancelled");
  });
});
