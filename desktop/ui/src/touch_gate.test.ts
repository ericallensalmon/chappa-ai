// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a), Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import * as ipc from "./ipc";
import {
  GateIndicators,
  MIN_PASSPHRASE,
  TOUCH_PROMPT,
  TYPED_SECRET_TEXT,
  askSecret,
  askTouch,
  formatCountdown,
  offerSetup,
  setupChoices,
  waitingLabel,
} from "./touch_gate";
import { RESIDUAL_TEXT, REQUIRE_TEXT, keyLine, requireLabel, statusLine } from "./gate_section";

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

describe("platforms without Windows Hello", () => {
  it("offers a passphrase only on Linux, labelled weaker, and never as the first choice", () => {
    const linux = setupChoices("linux");
    expect(linux[0].attachment).toBe("cross-platform");
    expect(linux.filter((c) => c.attachment === "passphrase")).toEqual([
      { label: "Use a passphrase instead (weaker)", attachment: "passphrase", weaker: true },
    ]);
    for (const p of ["windows", "macos", "other"] as const) {
      expect(setupChoices(p).some((c) => c.attachment === "passphrase")).toBe(false);
    }
    expect(setupChoices("macos")).toEqual([{ label: "Set up Touch ID", attachment: "platform", weaker: false }]);
    expect(keyLine({ id: "a", label: "Passphrase", kind: "passphrase", added: 1_700_000_000 })).toContain(
      "passphrase (weaker)",
    );
    expect(keyLine({ id: "a", label: "This Mac", kind: "platform", added: 1_700_000_000 }, "macos")).toContain(
      "Touch ID",
    );
    expect(requireLabel("linux")).toBe("Require a security key (passphrase not accepted)");
    expect(requireLabel("macos")).toBe("Require a security key (Touch ID not accepted)");
  });

  it("the Linux setup dialog says the passphrase is weaker and sets up the chosen kind", async () => {
    invoke.mockResolvedValue(status());
    const done = offerSetup(status({ state: "setup-required", platform: "linux", prompt: "Touch your security key" }));
    expect(document.body.textContent).toContain("weaker fallback");
    const weaker = document.querySelector<HTMLButtonElement>('[data-role="gateSetUpWeaker"]')!;
    weaker.click();
    await done;
    expect(invoke).toHaveBeenCalledWith("gate_setup", { label: "Passphrase", attachment: "passphrase" });
  });

  it("a new passphrase must be long enough and typed twice the same before anything is sent", async () => {
    const { done } = askSecret({ id: 3, kind: "new-passphrase", message: "Choose a passphrase" });
    expect(document.body.textContent).toContain(TYPED_SECRET_TEXT);
    const [first, again] = [
      document.querySelector<HTMLInputElement>('[data-role="gateSecretInput"]')!,
      document.querySelector<HTMLInputElement>('[data-role="gateSecretAgain"]')!,
    ];
    const ok = document.querySelector<HTMLButtonElement>('[data-role="gateSecretOk"]')!;
    first.value = "x".repeat(MIN_PASSPHRASE - 1);
    again.value = first.value;
    ok.click();
    expect(document.body.textContent).toContain(`At least ${MIN_PASSPHRASE} characters`);
    first.value = "correct horse battery staple";
    again.value = "correct horse battery stapler";
    ok.click();
    expect(document.body.textContent).toContain("differ");
    again.value = first.value;
    ok.click();
    await expect(done).resolves.toEqual({ secret: "correct horse battery staple", useKey: false });
  });

  it("a passphrase prompt can switch to the security key, and Cancel sends nothing typed", async () => {
    const a = askSecret({ id: 4, kind: "passphrase-or-key", message: "Enter your passphrase" });
    document.querySelector<HTMLButtonElement>('[data-role="gateSecretUseKey"]')!.click();
    await expect(a.done).resolves.toEqual({ secret: null, useKey: true });
    const b = askSecret({ id: 5, kind: "pin", message: "PIN" });
    document.querySelector<HTMLInputElement>('[data-role="gateSecretInput"]')!.value = "1234";
    document.querySelector<HTMLButtonElement>('[data-role="gateSecretCancel"]')!.click();
    await expect(b.done).resolves.toEqual({ secret: null, useKey: false });
  });
});
