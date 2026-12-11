// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a), Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import * as ipc from "./ipc";
import {
  GateIndicators,
  TOUCH_PROMPT,
  UNATTESTED_DISMISSED_KEY,
  UNATTESTED_TEXT,
  UNPROTECTED_TEXT,
  askTouch,
  changePromptOf,
  formatCountdown,
  offerSetup,
  setupChoice,
  setupChoices,
  waitingLabel,
} from "./touch_gate";
import { GateSection, RESIDUAL_TEXT, REQUIRE_TEXT, keyLine, pinText, requireLabel, statusLine, unattestedLine } from "./gate_section";

function request(over: Partial<ipc.GatePendingDto> = {}): ipc.GatePendingDto {
  return {
    id: "r1",
    kind: "destructive-stack",
    verb: "Run a destructive stack action",
    target: "stack",
    description: "Remove the data volumes of app/0",
    requester: "you, in the app",
    waitsForApprove: false,
    ageSecs: 0,
    ...over,
  };
}

function status(over: Partial<ipc.GateStatusDto> = {}): ipc.GateStatusDto {
  return {
    state: "on",
    detail: null,
    authenticator: "Windows Hello or a security key",
    since: 1_700_000_000,
    keys: [],
    touchWindowMinutes: 0,
    requireSecurityKey: false,
    windowSecsLeft: null,
    pending: [],
    platform: "windows",
    prompt: TOUCH_PROMPT,
    adminCommand: "admin command",
    policyPath: "C:\\ProgramData\\Chappa AI\\gate-policy",
    ...over,
  };
}

afterEach(() => {
  document.body.replaceChildren();
  ipc.setTouchHandler(null);
  invoke.mockReset();
});

describe("gated commands", () => {
  it("a touch request shows the action, asks for the touch, and sends the command once more", async () => {
    const req = request();
    let sent = 0;
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "confirm_project_trust") {
        sent += 1;
        if (sent === 1) throw `${ipc.TOUCH_REQUIRED}${JSON.stringify(req)}`;
        return null;
      }
      return null;
    });
    const seen: ipc.GatePendingDto[] = [];
    ipc.setTouchHandler(async (r) => {
      seen.push(r);
    });
    await ipc.confirmProjectTrust(1, true, "h");
    expect(sent).toBe(2);
    expect(seen.map((r) => r.id)).toEqual(["r1"]);
  });

  it("without a touch nothing is sent again, and other errors pass through", async () => {
    invoke.mockImplementation(async () => {
      throw "Set up a security key or Windows Hello to trust projects";
    });
    const handler = vi.fn(async () => undefined);
    ipc.setTouchHandler(handler);
    await expect(ipc.confirmProjectTrust(1, true, "h")).rejects.toContain("Set up a security key");
    expect(handler).not.toHaveBeenCalled();
  });
});

describe("the touch prompt", () => {
  it("names the action and the touch, and Cancel cancels instead of falling back to a click", async () => {
    let reject: (e: unknown) => void = () => undefined;
    const deps = {
      approve: vi.fn(() => new Promise<void>((_, r) => (reject = r))),
      cancel: vi.fn(async () => {
        reject("cancelled");
      }),
      dismiss: vi.fn(async () => undefined),
    };
    const done = askTouch(request(), deps);
    const box = document.querySelector<HTMLElement>("[data-role=touchPrompt]")!;
    expect(box.textContent).toContain("Remove the data volumes of app/0");
    expect(box.textContent).toContain(TOUCH_PROMPT);
    const buttons = [...box.querySelectorAll("button")].map((b) => b.textContent);
    expect(buttons).toEqual(["Cancel"]);
    box.querySelector<HTMLButtonElement>("[data-role=touchCancel]")!.click();
    await expect(done).rejects.toThrow("cancelled");
    expect(deps.cancel).toHaveBeenCalled();
    expect(deps.dismiss).toHaveBeenCalledWith("r1");
    expect(document.querySelector("[data-role=touchPrompt]")).toBeNull();
  });
});

describe("the waiting list", () => {
  it("a request from outside the window waits for Approve before the dialog opens", async () => {
    const deps = {
      approve: vi.fn(async () => undefined),
      cancel: vi.fn(async () => undefined),
      dismiss: vi.fn(async () => undefined),
    };
    const ind = new GateIndicators(deps);
    const waiting = request({ id: "w1", waitsForApprove: true, requester: "agent 7 (claude)" });
    ind.render(status({ pending: [waiting] }));
    const pill = document.querySelector<HTMLButtonElement>("[data-role=gateWaiting]")!;
    expect(pill.style.display).toBe("");
    expect(pill.textContent).toBe(waitingLabel(1));
    expect(deps.approve).not.toHaveBeenCalled();
    await ind.openList();
    const item = document.querySelector<HTMLElement>("[data-role=gatePending]")!;
    expect(item.textContent).toContain("Asked by agent 7 (claude)");
    expect(deps.approve).not.toHaveBeenCalled();
    item.querySelector<HTMLButtonElement>("[data-role=gateApprove]")!.click();
    await Promise.resolve();
    expect(deps.approve).toHaveBeenCalledWith("w1");
  });

  it("shows the touch window as a countdown", () => {
    const ind = new GateIndicators();
    ind.render(status({ windowSecsLeft: 299 }));
    const pill = document.querySelector<HTMLButtonElement>("[data-role=gateWindow]")!;
    expect(pill.style.display).toBe("");
    expect(pill.textContent).toContain(formatCountdown(299));
  });
});

describe("the Settings copy", () => {
  it("says when the gate is off since, and what it does not stop", () => {
    expect(statusLine(status({ state: "off" }))).toMatch(/^Gate off since /);
    expect(statusLine(status({ state: "setup-required", detail: "no security key is set up" }))).toContain("locked");
    expect(RESIDUAL_TEXT).toContain("per-user install");
    expect(RESIDUAL_TEXT).toContain("inject");
    expect(RESIDUAL_TEXT).toContain("press Approve");
    expect(REQUIRE_TEXT).toContain("face recognition needs no deliberate act");
  });
});

describe("no typed secrets, and the administrator's way out", () => {
  it("offers only a touch on every platform: never a passphrase or a PIN field", () => {
    expect(setupChoice("linux")).toEqual({ label: "Use a security key", attachment: "cross-platform" });
    expect(setupChoice("macos")).toEqual({ label: "Set up Touch ID", attachment: "platform" });
    expect(setupChoice("windows")).toEqual({ label: "Set up Windows Hello", attachment: "platform" });
    expect(setupChoices("windows")[1]).toEqual({ label: "Use a security key", attachment: "cross-platform" });
    void offerSetup(status({ state: "setup-required", platform: "linux", prompt: "Touch your security key" }));
    expect(document.querySelectorAll('input[type="password"]').length).toBe(0);
    expect(document.body.textContent).not.toMatch(/passphrase field|enter your PIN/i);
    expect(keyLine({ id: "a", label: "This Mac", kind: "platform", added: 1_700_000_000 }, "macos")).toContain(
      "Touch ID",
    );
    expect(requireLabel("macos")).toBe("Require a security key (Touch ID not accepted)");
  });

  it("on Windows, setup offers Windows Hello and a security key as separate prompts", async () => {
    invoke.mockResolvedValue(undefined);
    void offerSetup(status({ state: "setup-required", platform: "windows", authenticator: "Windows Hello or a security key" }));
    const hello = document.querySelector<HTMLButtonElement>('[data-role="gateSetUp"]')!;
    const key = document.querySelector<HTMLButtonElement>('[data-role="gateSetUpAlt"]')!;
    expect(hello.textContent).toBe("Set up Windows Hello");
    expect(key.textContent).toBe("Use a security key");
    hello.click();
    await Promise.resolve();
    expect(invoke).toHaveBeenCalledWith("gate_setup", { label: "Windows Hello", attachment: "platform" });
    expect(key.disabled).toBe(true);
  });

  it("with no authenticator, setup shows the admin command as text and offers no button that runs it", async () => {
    invoke.mockResolvedValue(status());
    void offerSetup(
      status({ state: "setup-required", authenticator: null, detail: "No security key", adminCommand: "sudo tee x" }),
    );
    const cmd = document.querySelector('[data-role="gateAdminCommand"]')!;
    expect(cmd.textContent).toBe("sudo tee x");
    expect(document.querySelector<HTMLButtonElement>('[data-role="gateSetUp"]')!.disabled).toBe(true);
    for (const b of Array.from(document.querySelectorAll("button"))) b.click();
    await Promise.resolve();
    expect(invoke).not.toHaveBeenCalledWith("gate_setup", expect.anything());
  });

  it("with the administrator's policy, a banner stays up and Settings says the gate is off for the machine", () => {
    const ind = new GateIndicators();
    ind.render(status({ state: "unprotected", detail: UNPROTECTED_TEXT }));
    const banner = document.querySelector<HTMLElement>('[data-role="gateUnprotected"]')!;
    expect(banner.style.display).toBe("");
    expect(banner.textContent).toBe(UNPROTECTED_TEXT);
    expect(statusLine(status({ state: "unprotected" }))).toContain(UNPROTECTED_TEXT);
    ind.render(status({ state: "on" }));
    expect(banner.style.display).toBe("none");
  });

  it("the window line about a key without hardware proof can be dismissed but the Unprotected banner cannot", () => {
    window.localStorage.removeItem(UNATTESTED_DISMISSED_KEY);
    const key: ipc.GateKeyDto = { id: "k", label: "Windows Hello", kind: "platform", added: 1_700_000_000, unattested: true };
    const allowed = status({ state: "on", keys: [key], unattestedNotice: UNATTESTED_TEXT });
    const ind = new GateIndicators();
    ind.render(allowed);
    const banner = () => [...document.querySelectorAll<HTMLElement>('[data-role="gateUnprotected"]')].at(-1)!;
    const close = banner().querySelector<HTMLButtonElement>('[data-role="gateBannerDismiss"]')!;
    expect(close).not.toBeNull();
    close.click();
    expect(banner().style.display).toBe("none");
    // It stays dismissed on the next status and in a new window.
    ind.render(allowed);
    expect(banner().style.display).toBe("none");
    const again = new GateIndicators();
    again.render(allowed);
    expect(banner().style.display).toBe("none");
    // Settings still shows it.
    const section = new GateSection();
    document.body.appendChild(section.element);
    section.render(allowed);
    expect(section.element.querySelector<HTMLElement>('[data-role="gateUnattested"]')!.style.display).toBe("");
    // Another key without hardware proof brings it back.
    const second: ipc.GateKeyDto = { ...key, id: "k2" };
    again.render(status({ state: "on", keys: [key, second], unattestedNotice: UNATTESTED_TEXT }));
    expect(banner().style.display).toBe("");
    // The gate turned off for the machine has no dismiss and shows whatever was dismissed.
    again.render(status({ state: "unprotected", keys: [key], unattestedNotice: UNATTESTED_TEXT }));
    expect(banner().style.display).toBe("");
    expect(banner().textContent).toBe(UNPROTECTED_TEXT);
    expect(banner().querySelector('[data-role="gateBannerDismiss"]')).toBeNull();
    window.localStorage.removeItem(UNATTESTED_DISMISSED_KEY);
  });

  it("a Hello key without hardware proof allowed by an administrator shows a permanent line in the window and Settings", () => {
    const key: ipc.GateKeyDto = { id: "k", label: "Windows Hello", kind: "platform", added: 1_700_000_000, unattested: true };
    const allowed = status({ state: "on", keys: [key], unattestedNotice: UNATTESTED_TEXT });
    const ind = new GateIndicators();
    ind.render(allowed);
    const banner = document.querySelector<HTMLElement>('[data-role="gateUnprotected"]')!;
    expect(banner.style.display).toBe("");
    expect(banner.textContent).toContain(UNATTESTED_TEXT);
    const section = new GateSection();
    document.body.appendChild(section.element);
    section.render(allowed);
    const line = section.element.querySelector<HTMLElement>('[data-role="gateUnattested"]')!;
    expect(line.style.display).toBe("");
    expect(line.textContent).toContain(UNATTESTED_TEXT);
    expect(keyLine(key, "windows")).toContain("no hardware proof");
    // The administrator's policy wins the banner while it turns the gate off.
    ind.render(status({ state: "unprotected", unattestedNotice: UNATTESTED_TEXT }));
    expect(banner.textContent).toBe(UNPROTECTED_TEXT);
    // Without the notice, nothing claims an administrator allowed anything.
    ind.render(status({ state: "on" }));
    section.render(status({ state: "on" }));
    expect(banner.style.display).toBe("none");
    expect(line.style.display).toBe("none");
    expect(unattestedLine(status({ state: "setup-required", unattestedNotice: UNATTESTED_TEXT }))).toBeNull();
    // A key that stopped counting is named.
    section.render(status({ state: "on", uncountedKeys: ["Windows Hello"] }));
    expect(line.style.display).toBe("");
    expect(line.textContent).toContain("Not counted: Windows Hello");
  });
});

describe("asking for the PIN", () => {
  it("shows the PIN setting, sends it with the other settings, and says Windows Hello always verifies", async () => {
    const section = new GateSection();
    document.body.appendChild(section.element);
    section.render(status({ state: "on", touchWindowMinutes: 5, platform: "windows" }));
    const select = section.element.querySelector<HTMLSelectElement>('[data-role="gatePin"]')!;
    expect(select.value).toBe("security-changes");
    expect([...select.options].map((o) => o.textContent)).toEqual(["Only for security changes", "Always"]);
    const text = section.element.querySelector<HTMLElement>("[data-pin-text]")!;
    expect(text.textContent).toContain("Windows Hello always verifies");
    expect(text.textContent).toContain("is itself a security change");
    expect(pinText("linux")).toContain("touch only");
    expect(pinText("macos")).toContain("Touch ID always verifies");

    invoke.mockResolvedValue(status({ state: "on", touchWindowMinutes: 5, pinAlways: true }));
    select.value = "always";
    select.dispatchEvent(new Event("change"));
    await new Promise((r) => setTimeout(r, 0));
    expect(invoke).toHaveBeenCalledWith("gate_set_settings", {
      touchWindowMinutes: 5,
      requireSecurityKey: false,
      pinAlways: true,
    });
    await new Promise((r) => setTimeout(r, 0));
    expect(select.value).toBe("always");

    // Other settings keep the PIN setting as it is.
    invoke.mockClear();
    invoke.mockResolvedValue(status({ state: "on", touchWindowMinutes: 1, pinAlways: true }));
    const win = section.element.querySelector<HTMLSelectElement>('[data-role="gateWindow"]')!;
    win.value = "1";
    win.dispatchEvent(new Event("change"));
    await new Promise((r) => setTimeout(r, 0));
    expect(invoke).toHaveBeenCalledWith("gate_set_settings", {
      touchWindowMinutes: 1,
      requireSecurityKey: false,
      pinAlways: true,
    });
  });

  it("an older status without the field reads as only for security changes", () => {
    const section = new GateSection();
    document.body.appendChild(section.element);
    section.render(status({ state: "on" }));
    expect(section.element.querySelector<HTMLSelectElement>('[data-role="gatePin"]')!.value).toBe("security-changes");
  });
});

describe("what the touch prompt names", () => {
  const never = () => ({
    approve: vi.fn(() => new Promise<void>(() => undefined)),
    cancel: vi.fn(async () => undefined),
    dismiss: vi.fn(async () => undefined),
  });
  const line = (text: string) =>
    [...document.querySelectorAll<HTMLElement>("div, p")].find((e) => e.textContent === text) ?? null;

  it("shows the words the backend chose for the request, and the general wording from an older backend", () => {
    void askTouch(request({ prompt: "Wait for the Windows Security prompt, then enter your security key's PIN and touch it" }), never());
    const box = document.querySelector<HTMLElement>("[data-role=touchPrompt]")!;
    expect(box.textContent).toContain("Wait for the Windows Security prompt, then enter your security key's PIN and touch it.");
    expect(box.textContent).not.toContain("..");
    expect(box.textContent).not.toContain("Windows Hello");
    document.body.replaceChildren();

    void askTouch(request({ prompt: "Confirm with Windows Hello when its prompt appears" }), never());
    expect(document.querySelector("[data-role=touchPrompt]")!.textContent).not.toContain("security key");
    document.body.replaceChildren();

    // A request without its own words (an older backend): the general wording.
    void askTouch(request(), never());
    expect(document.querySelector("[data-role=touchPrompt]")!.textContent).toContain(`${TOUCH_PROMPT}.`);
  });

  it("a change of the gate shows the change prompt, falling back to the everyday one, then the general wording", () => {
    const pin = "Wait for the Windows Security prompt, then enter your security key's PIN and touch it";
    expect(changePromptOf(status({ prompt: "Wait for the Windows Security prompt, then touch your security key", changePrompt: pin }))).toBe(pin);
    expect(changePromptOf(status({ prompt: "Confirm with Windows Hello when its prompt appears" }))).toBe("Confirm with Windows Hello when its prompt appears");
    expect(changePromptOf(status({ prompt: "" }))).toBe(TOUCH_PROMPT);
    expect(changePromptOf(null)).toBe(TOUCH_PROMPT);

    invoke.mockImplementation(() => new Promise(() => undefined));
    const section = new GateSection();
    document.body.appendChild(section.element);
    section.render(status({ state: "on", prompt: "Wait for the Windows Security prompt, then touch your security key", changePrompt: pin }));
    // A change of the touch window is a change of the gate: the PIN too.
    const win = section.element.querySelector<HTMLSelectElement>('[data-role="gateWindow"]')!;
    win.value = "5";
    win.dispatchEvent(new Event("change"));
    expect(line(`${pin}.`)).not.toBeNull();
    // Only turning "ask for the PIN always" on takes a touch.
    section.render(status({ state: "on", prompt: "Wait for the Windows Security prompt, then touch your security key", changePrompt: pin }));
    const select = section.element.querySelector<HTMLSelectElement>('[data-role="gatePin"]')!;
    select.value = "always";
    select.dispatchEvent(new Event("change"));
    expect(line("Wait for the Windows Security prompt, then touch your security key.")).not.toBeNull();
    // An older status without either: the general wording.
    section.render(status({ state: "on", prompt: undefined as unknown as string }));
    win.value = "1";
    win.dispatchEvent(new Event("change"));
    expect(line(`${TOUCH_PROMPT}.`)).not.toBeNull();
  });
});
